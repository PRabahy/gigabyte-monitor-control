# Gigabyte Monitor Control

Open-source alternative to Gigabyte's **OSD Sidekick** for Gigabyte and AORUS monitors (tested on
the **M27Q**). Control brightness, picture modes, overdrive, overlays, input switching, the KVM and
more from the command line, over the monitor's own USB hub.

**Status:** early. Tested on one **M27Q** (Novatek build, firmware F08) on Windows 11. Other
Gigabyte models that use the same VIA Labs USB bridge (`2109:8883`) will probably work. Linux and
macOS support compiles but is untested.

## How it works

Gigabyte monitors with a USB hub have a VIA Labs "billboard" device (`2109:8883`) that tunnels
standard DDC/CI frames to the monitor's scaler through USB vendor control transfers. OSD Sidekick
uses that channel, and so does this tool. It works over any video cable (no GPU DDC needed) as
long as the monitor's USB upstream cable goes to the computer.

The full reverse-engineered protocol, the live test log and the M27Q's supported settings are in
[docs/PROTOCOL.md](docs/PROTOCOL.md).

## Requirements

- **Windows 11** (checked on build 26300): nothing to install. Windows uses its own WinUSB driver for
  the monitor's bridge.
  Where OSD Sidekick has put its libusb-win32 driver on it, that works too, so Sidekick can stay
  installed or go. `gigactl` and the tray app can be used at the same time: they take turns
  through a shared lock. Sidekick doesn't know that lock, so close it while using this tool, or
  each may get the other's replies.
- **Older Windows versions** haven't been checked. If the tool says the bridge's driver is
  `none`, put WinUSB on USB device `2109:8883` with
  [Zadig](https://github.com/pbatard/libwdi/releases). Check the ID before you confirm: the
  monitor's hub (`2109:2817`, `2109:0817`) must keep its own driver.
- **Linux / macOS:** libusb-1.0 and permission to open the device (e.g. a udev rule for
  `2109:8883`). Untested.

## Build

```
cargo install --git https://github.com/PRabahy/gigabyte-monitor-control gigabyte-monitor-control
```

or clone and `cargo build --release`. Either way the command is `gigactl`.

## Usage

```
gigactl devices                          # list bridges
gigactl info                             # model and firmware
gigactl features                         # every setting it knows by name
gigactl get                              # read all of them
gigactl get brightness overdrive
gigactl set brightness 70
gigactl set picture-mode fps
gigactl set input dp --yes               # blanks the screen while switching
gigactl caps                             # DDC/CI capabilities string
gigactl scan --csv e0.csv                # which Gigabyte E0 sub-commands this firmware handles (read-only)
gigactl set dashboard on                 # show the OSD Dashboard overlay
gigactl dashboard items                  # which stats it shows
gigactl dashboard push gpu-temp 55       # send one figure (`na` = unavailable)
```

Every `set` reads the value back and reports what the monitor actually stored. If a write is
dropped, it is resent once.

### Tray app (Windows, early)

```
cargo run --release -p gigabyte-monitor-control-tray
```

Click the tray icon for a flyout with brightness, contrast, picture mode, black equalizer, low
blue light, overdrive, refresh-rate overlay, crosshair, input and the KVM, plus Windows' HDR,
refresh-rate and Night light settings. Values load in
the background when the panel opens; changes are written and read back as you move the controls.
Click elsewhere or press Esc to hide it; right-click the icon to quit. Switching input or the KVM
asks for a second click. `--background` starts it with the panel closed. Only one copy runs at a
time; starting it again opens the panel of the running one.

**Windows section: HDR and refresh rate.** These are Windows' own display settings for the
monitor (Settings → System → Display): "Use HDR" and the refresh rate. Refresh rates are shown
rounded, as Windows Settings does (this M27Q's "144 Hz" is really 143.856 Hz). While the monitor
is in HDR mode it locks contrast, black equalizer, low blue light and some other picture
settings, so the panel greys those out; hover one to see why, and turn HDR off to change them.
(The monitor's own menu greys them out too. It still accepts writes to them over USB; whether
those change the picture during HDR hasn't been checked.)
`--hdr [on|off]` and `--refresh [hz]` do the same from a command line. The section only ever
touches a display that Windows reports as a Gigabyte of the connected model.

**Windows section: Night light.** On/off, strength and schedule (sunset to sunrise, or set hours),
as in Settings → System → Display → Night light. It applies to all displays, not just the monitor.
Windows has no public way to change it, so the app edits the same registry values the Settings page
does (worked out on Windows 11 build 26300; the format is described in
[`tray/src/nightlight.rs`](tray/src/nightlight.rs)). If it finds anything there it can't reproduce
exactly, it leaves the values alone and hides these rows. From a command line:
`--night-light [on|off|strength <0-100>|schedule off|sunset|<21:00-7:00>]`.

**Start at logon, elevated, without a UAC prompt each time:**

```powershell
cargo build --release -p gigabyte-monitor-control-tray
.\scripts\install-windows.ps1            # one UAC prompt; -Uninstall removes it again
```

The script copies the app to `C:\Program Files\Gigabyte Monitor Control` and registers a
scheduled task that starts it with `--background` at your logon, with highest privileges. Windows
doesn't prompt for tasks, so you approve once, when the task is created. The app runs from
Program Files because an elevated task must never run a file that ordinary programs can replace.
For the same reason the app loads DLLs only from System32, its own folder and PawnIO's install
folder, never from `PATH`. Re-run the script after rebuilding to update the installed copy.

**PC stats on the monitor's Dashboard.** The OSD Dashboard can show CPU and GPU figures, but the
monitor can't measure them: the PC has to send them. Tick "PC stats on monitor" and the tray app
turns the overlay on and keeps it fed once a second, even while the panel is hidden. If the
overlay is already on when the app starts, it starts feeding by itself. Quitting turns the overlay
off, since its figures would freeze, and the next start turns it back on.

| Stat | Source |
|---|---|
| CPU usage, CPU clock | Windows performance counters (same as Task Manager) |
| GPU temperature, clock, fan, usage | Windows (as in Task Manager; needs a driver that reports a temperature) |
| CPU temperature (AMD Ryzen) | [PawnIO](https://github.com/namazso/PawnIO) driver, see below |
| CPU fan (some Gigabyte motherboards) | PawnIO as well, see below |

AMD and Intel GPUs should work the same way but haven't been tried. Intel CPU temperatures aren't
read yet. The overlay hides whatever this PC can't report.

**CPU temperature and fan speed need PawnIO and admin rights.** Windows only exposes these sensors
through a kernel driver. This app uses [PawnIO](https://github.com/namazso/PawnIO), the
open-source signed driver that LibreHardwareMonitor, Fan Control and OpenRGB moved to after
Windows Defender began blocking the old WinRing0 driver.

1. Install PawnIO from its GitHub releases:
   [namazso/PawnIO.Setup](https://github.com/namazso/PawnIO.Setup/releases) (`PawnIO_setup.exe`,
   signed by namazso.eu).
2. Run the tray app as administrator (the install script above does this at every logon).
   PawnIO only lets administrators use it.

Without either, everything else still works and the panel says why they are missing.
The app talks to PawnIO through its documented library and loads the official signed
`AMDFamily17` module (LGPL-2.1, bundled in [`tray/assets/pawnio`](tray/assets/pawnio)) to read
the Ryzen temperature register, the same one Linux's `k10temp` driver reads.

**CPU fan speed** comes from the motherboard's sensor chip, through PawnIO's `LpcIO` module. Only
Gigabyte boards with an ITE IT8686E chip are supported so far (tested on a B450M DS3H); it shows the
fan on the `CPU_FAN` header. That chip also controls the fans. The app never changes those settings:
it only writes what it takes to select what to read, and a test checks that. It takes turns with
other monitoring tools through the lock they share.

### Safety

- `set kvm` moves the monitor's USB hub (keyboard, mouse **and this tool's control channel**) to the
  other computer. This computer cannot switch it back; you have to use the monitor's KVM button.
  The tool asks for `--yes` before doing it.
- The tool never sends the firmware-update entry command (`E0 54`) or the other undocumented
  sub-commands listed in `features::E0_NEVER_TOUCH`.
- When the screen is in power-saving standby the monitor answers with corrupt data. The tool detects
  this from the checksum and reports it instead of guessing.

## Layout

| Path | What |
|---|---|
| `src/ddc.rs` | DDC/CI frame building and reply parsing |
| `src/usb.rs` | Control transfers: libusb-win32 driver (Windows), rusb (others) |
| `src/winusb.rs` | The same through WinUSB, the driver Windows comes with |
| `src/monitor.rs` | `Monitor`: busy retries, timing, verified writes, capabilities |
| `src/sync.rs` | The lock that keeps programs from mixing up each other's replies |
| `src/features.rs` | Named settings with codes, value names and safety classes |
| `src/main.rs` | The `gigactl` CLI |
| `tray/` | The Windows tray app (egui) |
| `scripts/install-windows.ps1` | Installs the tray app and its elevated logon task |
| `tray/assets/pawnio/` | The signed PawnIO modules (LGPL-2.1), with provenance |
| `docs/` | Protocol spec and raw research output |
| `research/powershell/` | The original PowerShell probes used to confirm the protocol |

## Prior art

[P403n1x87/m27q](https://github.com/P403n1x87/m27q), [kelvie/gbmonctl](https://github.com/kelvie/gbmonctl)
and [WildFireFlum/gbmonitor](https://github.com/WildFireFlum/gbmonitor) found the same USB channel
earlier. This project adds the full `E0` command map, the KVM, verified writes and Windows
support that doesn't need Gigabyte's DLLs.

## Legal

This is an independent project, not affiliated with or endorsed by GIGABYTE. It contains no
Gigabyte code or binaries. The protocol was worked out for interoperability.

MIT licensed, except `tray/assets/pawnio/AMDFamily17.bin`, an unmodified module from
[PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) under LGPL-2.1. PawnIO itself is not
included; users install it separately.
