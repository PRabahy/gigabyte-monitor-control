# OSD Sidekick: protocol breakdown

Reverse-engineered from OSD Sidekick build 220607 (`OSD_Sidekick220607.zip`), installed at
`C:\Program Files (x86)\Gigabyte\OSDSidekick` (`Gigabyte\OSDSidekick.exe` file version 22.01.27.1),
against an M27Q (EDID `GBT270D`).
Method: the main apps are .NET (WPF), so they were decompiled with ILSpy. The native USB wrapper
(`VIALib.dll`) was disassembled. Live tests against an M27Q on 2026-12-18 then confirmed the USB
layer, the reply layout, standard and `E0` sets, a KVM switch (§8), and a read-only scan of every
`E0` sub-command plus the capabilities string (§9). Every setting changed was restored.
Items marked *inferred* are still from static analysis only.

---

## 1. Big picture

**OSD Sidekick is a DDC/CI client that tunnels standard DDC/CI packets over USB**, not over the
video cable. The monitor's USB hub chip has a vendor-specific side channel to the scaler's I²C bus.
Sidekick hands the hub raw DDC/CI frames, and the hub forwards them to scaler address `0x6E`.

```
OSD_Sidekick.exe (launcher, .NET)
   └─ reads Monitor.xml + EDID ID (GBTxxxx) → picks AORUS\ or Gigabyte\ build
        └─ Gigabyte\OSDSidekick.exe (.NET WPF, namespace GOSD) ← all protocol logic is here
             ├─ VIALib.dll  → libusb0.dll → libusb0.sys   (VIA Labs hub)        ← M27Q uses this
             ├─ RtHIDlib.dll → HID                         (Realtek HID bridge)
             └─ GenLib.dll                                 (Genesys Logic hub)
```

The app supports three transports. Each monitor model is hard-coded to one, keyed on the EDID
product ID (`MainWindow.cs` ~line 2228):

| Transport | USB ID | Driver | Models (EDID ID) |
|---|---|---|---|
| **VIA Labs hub** | `2109:8883` (read req `0xA2`), `2109:8886` (read req `0xA3`, "MTK" variant) | libusb-win32 (`libusb0.sys`) bound to the hub's "USB 2.0 BILLBOARD" interface | `GBT270D` (M27Q), `GBT2402/2403/270C/2713/2708/271B/2709/3200/3206/2718` |
| Realtek HID→I²C | `0BDA:1100` | Windows HID | `GBT271A/2800/3203/2714/3402/3404/3204/3205/3209`; also the M27Q fallback if no VIA device is found |
| Genesys Logic hub | via `GenLib.dll` (+ `GLUSBFLT` filter driver) | Genesys filter driver | `GBT270B/270A/270F/2710/2716/2715` |

**On the test PC:** Device Manager shows `USB\VID_2109&PID_8883` ("USB 2.0 BILLBOARD") on the
libusb-win32 driver and no `0BDA:1100` HID device. So the M27Q uses the **VIA path, read request
`0xA2`**. **Confirmed live** (§8): libusb-win32 enumerates it as `\\.\libusb0-0006--0x2109-0x8883`.
A second billboard, `2109:0103`, is also on libusb-win32, but Sidekick never opens it. It is
probably the USB-C PD/alt-mode billboard.

---

## 2. USB layer (VIA path, which the M27Q uses)

`VIALib.dll`'s `G_usb_control_msg` is a bare `jmp` into libusb0's `usb_control_msg`. **The bytes the
C# builds go onto the wire unchanged.** VIALib imports only `usb_init / find_busses /
find_devices / get_busses / open / control_msg / close`, with no `claim_interface` or
`set_configuration`. Everything is **control transfers on endpoint 0**.

### Write (DDC/CI host→display)

| Field | Value |
|---|---|
| bmRequestType | `0x40` (vendor, host→device, recipient device) |
| bRequest | `0xB2` (178) |
| wValue | `0x0000` |
| wIndex | `0x0000` |
| data | DDC/CI frame **without checksum** (see §3) |
| timeout | 1000 ms |

### Read (DDC/CI display→host)

| Field | Value |
|---|---|
| bmRequestType | `0xC0` (vendor, device→host) |
| bRequest | `0xA2` (162) for PID `0x8883`, `0xA3` (163) for PID `0x8886` |
| wValue | `0x0000` |
| wIndex | `0x006F` (the DDC/CI read address, `0x6E | 1`) |
| wLength | 12 for a single value, 36 for strings and status blocks |

A read is always a write (the DDC "Get" request) followed by a read. The app sleeps between them,
and a reimplementation should too:

| Operation | Sleep after write | Sleep after read |
|---|---|---|
| `GetOSD` (single value) | 50 ms | 150 ms |
| status blocks / product ID | 80 ms | 350 ms |
| model string | 100 ms | 500 ms |
| every `SetOSD` | 150 ms (300 ms for crosshair) | n/a |

---

## 3. DDC/CI framing

Standard VESA DDC/CI: destination `0x6E`, source `0x51`, length byte `0x80 | n` (n = opcode + payload
byte count), opcode, payload, checksum. Opcode `0x03` = Set VCP, `0x01` = Get VCP.

### What actually goes on the wire

**VIA and Genesys paths: no checksum is sent.** `SetOSD` never computes one. `GetOSD` computes one
into `array[4+count]`, then copies only `count+4` bytes to the USB buffer, so it is dropped.
**Confirmed live:** gets sent without a checksum are answered normally (§8), so the hub or the
scaler does not need one. Whether the hub appends one or the scaler ignores it is unknown.

```
Set (Gigabyte cmd):   6E 51 84 03 E0 <sub> <val>              e.g. input→DP:   6E 51 84 03 E0 2D 02
Set (standard VCP):   6E 51 84 03 <vcp> 00 <val>              e.g. bright=50:  6E 51 84 03 10 00 32
Set (4-byte payload): 6E 51 85 03 E0 <sub> <a> <b>            e.g. timer 5:00: 6E 51 85 03 E0 26 05 00
Set (6-byte payload): 6E 51 87 03 E0 <sub> <a> <b> <c> <d>
Get (Gigabyte cmd):   6E 51 83 01 E0 <sub>                    e.g. HDR state:  6E 51 83 01 E0 53
Get (standard VCP):   6E 51 83 01 <vcp> 00                    (note the extra 00 byte, which is non-standard)
```

Gigabyte's own settings all go through **manufacturer VCP code `0xE0`**. The byte after `E0` is a
sub-command. In the 3-byte set form, `6E 51 84 03 E0 SS VV` is byte-identical to a *standard*
"Set VCP 0xE0 = (SS<<8)|VV". That matters for an open-source tool (§7).

**Realtek HID path, for comparison:** the frame starts at `0x51` because the slave address `0x6E`
is passed separately. A checksum **is** appended, computed as XOR over the buffer *without*
`0x6E`. The entire zero-padded 32/36-byte buffer is written. For `E0` commands the Realtek form is
`51 85 03 E0 SS 00 VV chk`, with an extra `00` before the value. Reads use `HID_i2cread(reg=0x51)`
and retry while `reply[3] == 0x50`, which is a busy/null indicator (*inferred*).

### Reply (VIA, PID 8883)

**Confirmed live.** The reply is the read address `0x6F` followed by a completely standard
11-byte DDC/CI "Get VCP Feature Reply", with a valid checksum:

```
idx:  0    1    2    3    4    5     6     7      8      9      10     11
      6F   6E   88   02   rc   vcp   type  maxHi  maxLo  curHi  curLo  chk
                               │
                               └─ standard VCP: the code you asked for (e.g. 10)
                                  Gigabyte E0 xx get: always FE (the sub-command is NOT echoed)
```

- **value = `reply[9] << 8 | reply[10]`**, max = `reply[7] << 8 | reply[8]`, `rc` 00 = no error.
- **checksum = XOR of `0x50` and `reply[1..10]`**, the standard DDC/CI host-side checksum. It
  matched on every reply.
- On PID 8886 Sidekick reads one byte earlier (`[8],[9]`), so that bridge presumably drops the
  `6F` prefix (*inferred*, not tested).
- Because `E0` replies don't echo the sub-command, the only way to match a reply to its request is
  ordering. Serialize everything.

**String replies** (model `E0 5E`, product ID `E0 16`): the ASCII starts at `reply[7]`, in the
max/cur slots. On the M27Q the length byte still says `0x88`, and `"M27Q"` exactly fills the four
value bytes. In a 36-byte read the checksum for those bytes (`0x52`) showed up at `reply[32]`, not
`reply[11]`, with `[11..31]` zero. So treat 36-byte reads as "string up to NUL", and don't
validate them by the length byte. Longer strings (`M27Q_1`, `GBT2708A`) have not been seen. Status blocks (`E0 50`, `E0 51`) are byte-packed fields from `reply[7]`.

---

## 4. Startup sequence

1. Single-instance check by process name.
2. `usb_init / find_busses / find_devices`. Collect every `2109:8883`, then every `2109:8886`
   (the latter switches the read request to `0xA3`). `Get_mutiHID(0x0BDA, 0x1100)`, `Gen_init()`.
3. Enumerate Windows displays (`EnumDisplayDevices`) and read the EDID PnP ID (`GBT270D` …). Map each
   to a transport handle using the table in §1. Matching is by **order**: the Nth VIA device is
   paired with the Nth VIA-type monitor. Multi-monitor setups can mis-pair here.
4. Per monitor (`Set_soc_num`):
   - Get model string: `6E 51 83 01 E0 5E`, then read 36 bytes. The M27Q returns `"M27Q"` or `"M27Q_1"`.
   - For G27Q/G27F, also get product ID: `E0 16` (e.g. `"GBT2708A"`).
   - Set `E0 64 <n>`, then get `E0 64`. Stored as `Soc_num`. Purpose unclear (*inferred*: selects
     or identifies the scaler instance).
5. `GetCurrent_Status`: set `E0 52 01`, set `E0 49 00` (an unexplained handshake), then read the two
   36-byte status blocks `E0 50` and `E0 51` (§6) to fill the UI in one go. Then get HDR `E0 53`.
6. A 1 s timer pushes hardware-monitor values (CPU/GPU temp etc.) to the monitor's Dashboard.

`SetOSD` silently drops sub-commands `0x1A–0x21` and `0x4A` (dashboard data pushes) while
`lock_flag` is set. That is an app-level mutex so the timer does not collide with UI reads.

---

## 5. Command table

**Standard MCCS VCP codes** (sent as `03 <vcp> 00 <val>`):

| VCP | Meaning | Range |
|---|---|---|
| `0x10` | Brightness | slider value, 0–100 per MCCS |
| `0x12` | Contrast | slider value, 0–100 per MCCS |
| `0x87` | Sharpness | slider value (range not checked) |
| `0x62` | Volume (get only, in this app) | |

**Gigabyte `E0 xx` sub-commands.** S = set, G = get. Values come from Sidekick's generic code path
unless marked M27Q. **"M27Q max N"** is the maximum the monitor itself reported in the read-only scan
(§9). **"not handled"** means the M27Q's get reply was the stale `E0`/type-0 form (§9), so this
firmware does not support reading it.

| Sub | S/G | Meaning | Values |
|---|---|---|---|
| `02` | S G | Black Equalizer | M27Q max 10 |
| `03` | S G | Color temperature | 0 Cool, 1 Normal, 2 Warm, 3 User; **M27Q max 5**, so 2 more modes exist on the monitor than Sidekick offers |
| `04` `05` `06` | S G | User color R / G / B | M27Q max 100 |
| `07` | S G | Gamma | 0 Off, 1–5 = Gamma1–5; M27Q max 5 |
| `08` | S G | Color vibrance | M27Q max 20 |
| `09` | S G | Overdrive | **M27Q max 2**: 3 levels, 0–2 (see note) |
| `0A` | S G | Aim Stabilizer (DyAc/backlight strobe) | 0/1; app forces `0C`=0 when enabling |
| `0B` | S G | Low Blue Light | M27Q max 10 |
| `0C` | S G | FreeSync / Adaptive-Sync | 0/1; app forces `0A`=0 when enabling |
| `0D` | S G | Super Resolution | M27Q max 4 |
| `0E` | S G | PIP/PBP mode | 0 off, 1 PIP, 2 PBP; app sets `0C`=0 (FreeSync off) first |
| `0F` | S G | PIP/PBP source | 0 HDMI1, 1 HDMI2, 2 DP (M27Q max 2) |
| `10` | S | PIP/PBP display swap | M27Q: get not handled |
| `11` | S | Audio switch (other models) | 1 |
| `13` | S G | **Audio switch (M27Q and GBT2716)** | 0/1 toggle |
| `14` | S G | PIP size | **0 Large, 1 Medium, 2 Small** (reverse of the dropdown order) |
| `15` | S G | PIP location | 0 LT, 1 RT, 2 LB, 3 RB |
| `16` | G | Product ID string (36-byte read) | e.g. `GBT2708A`; M27Q: not handled (G27Q/G27F only) |
| `18` | S G | Dashboard on/off | 0/1 |
| `19` | S G | Dashboard location | 0 up, 1 down |
| `1A`–`21` | S | Dashboard data push: CPU temp, CPU freq, CPU fan, CPU usage, GPU temp, GPU freq, GPU fan, GPU usage | 6-byte form: `E0 sub d2 d1 d0 sign`, value = d2·10000 + d1·100 + d0 (base-100 digits), sign 1 = negative |
| `4A` | S | Dashboard data push: mouse DPI | same encoding |
| `55`–`5D` | S | "Value unavailable" for DPI, CPU temp … GPU usage | `E0 sub 00 00 01 01` |
| `40`–`48` | S | Dashboard item title/visibility | 0/1 |
| `22` | S G | Refresh-rate overlay | 0/1 |
| `23` | S G | Game timer mode | 0 off, 1 count up, 2 count down |
| `25` | G | Game timer current value | hi = minutes, lo = seconds |
| `26` | S | Game timer set | 4-byte form: `E0 26 <min> <sec>` |
| `27` | S G | Game timer pause/continue | 0/1 |
| `28` | S G | Counter overlay on/off | 0/1 |
| `29` | G | Counter value | |
| `2A` | S | Counter set value | 0–255 |
| `2B` | S G | Overlay/info location | 4-byte form `E0 2B <side> <row>`: side 0 left / 1 right, row 0 top / 1 center / 2 bottom |
| `2C` | S G | Picture mode | 0 Standard, 1 FPS, 2 RTS/RPG, 3 Movie, 4 Reader, 5 sRGB (*sRGB=5 inferred*: the app locks gamma/color temp/overdrive when mode==5); **M27Q max 10**, so modes 6–10 exist that Sidekick never selects (probably HDR / Custom 1–3; untested) |
| `2D` | S G | **Input source** | 0 HDMI1, 1 HDMI2, 2 DP, 3 USB-C |
| `2E` | S G | Audio input | 0 HDMI/DP, 1 USB, 2 Auto |
| `2F` | S G | OSD transparency | Sidekick sends 0–4 (0/20/40/60/80 %); M27Q max 5 |
| `30` | S G | OSD display time | set: seconds/5 − 1; **get returns seconds** (M27Q read 30 with max 5) |
| `31` | S G | Power LED | 0 medium, 1 off, 2 high; **M27Q: not handled** |
| `32`–`35` | S G | Quick Switch assignment for joystick up / down / right / left | index into a model-specific list; M27Q max 7 |
| `36` | S | Custom crosshair bitmap row upload | see §6 |
| `37` | S G | Crosshair | 0 off, else a style index (built-ins first; custom upload slots shown with style+2); M27Q max 4 |
| `38` | G | Firmware version | M27Q: 8 (= F08), max 255 |
| `49` | S | Startup handshake (sent as `E0 49 00`) | unknown |
| `4C` | S | Picture reset | `E0 4C 01` |
| `50` `51` | G | Status block A / B (36-byte reads) | §6 |
| `52` | S | Startup handshake (sent as `E0 52 01`) | unknown |
| `53` | G | HDR active | 0/1. Follows the PC: 1 about 2 s after Windows turns HDR on, 0 after it turns it off. See "HDR mode locks" below |
| `54` | S | **Sent before firmware flash** (`E0 54 10`), probably enters ISP mode | **never send this** |
| `5E` | G | Model string (36-byte read) | `M27Q` / `M27Q_1` |
| `5F`–`63` | S | **Virtual OSD joystick**: center / up / down / right / left | value 1 = press |
| `64` | S G | Scaler instance select (*inferred*) | |
| `69` | S G | **KVM: active USB upstream** | **0 = USB-B, 1 = USB-C** |
| `6A` | G | KVM enabled | |
| `6B` | S G | Video input tied to USB-B upstream | input code |
| `6C` | S G | Video input tied to USB-C upstream | input code |

**Overdrive note (M27Q):** the dropdown is populated with 5 items (OFF, SMART OD, Picture Quality,
Balance, Speed) because `GBT270D` is in the list at `MainWindow.cs:2835`. The *send* handler at
`:6882` does not list `GBT270D`, so the M27Q falls to the else branch, which maps only indices 0–2.
**The monitor reports max 2**, so the send handler is right and the 5-item dropdown is Sidekick's
bug. The M27Q has 3 overdrive levels.

---

## 6. Block transfers

### Status blocks (`E0 50` / `E0 51`, 36-byte reply, fields start at `reply[7]`)

Block `0x50`, by offset from 7:
`+0` refresh overlay, `+1` counter on, `+2` game timer on, `+3..4` overlay location (combined as
`b3<<4 + b4`), `+5` audio input, `+6` black EQ, `+7` brightness, `+8` aim stabilizer, `+9` color
vibrance, `+10` color temp, `+11` contrast, `+12` counter up/down, `+13` counter value, `+14`
crosshair, `+15` dashboard location, `+16` FreeSync, `+17` FW version, `+18` gamma, `+19` mouse DPI,
`+20..23` CPU temp/freq/fan/usage.

Block `0x51`:
`+0` game timer, `+1` input, `+2` LED, `+3` low blue light, `+4` super resolution, `+5`
overdrive, `+6` OSD time, `+7` PIP/PBP, `+8` PBP source, `+9` PIP size, `+10` PIP location,
`+11..14` quick switch U/D/R/L, `+15` sharpness, `+16` transparency, `+17` dashboard on,
`+18..21` GPU temp/freq/fan/usage, `+22` FPS.

### Dashboard feed (`E0 18`, `1A`–`21`, `40`–`48`, `55`–`5D`)

The monitor cannot measure the PC: the host pushes each figure, and the OSD Dashboard shows the
last value it received. Turning the Dashboard on (`E0 18` = 1) only shows the overlay.

| Stat | Value sub | Unavailable sub | Show/hide sub | Unit |
|---|---|---|---|---|
| Mouse DPI | `4A` | `55` | `40` | DPI |
| CPU temperature | `1A` | `56` | `41` | °C, signed |
| CPU clock | `1B` | `57` | `42` | MHz |
| CPU fan | `1C` | `58` | `43` | RPM |
| CPU usage | `1D` | `59` | `44` | % |
| GPU temperature | `1E` | `5A` | `45` | °C, signed |
| GPU clock | `1F` | `5B` | `46` | MHz |
| GPU fan | `20` | `5C` | `47` | RPM |
| GPU usage | `21` | `5D` | `48` | % |

- **Value push:** `6E 51 87 03 E0 <sub> d2 d1 d0 sign`, with `|v| = d2·10000 + d1·100 + d0` and
  `sign` 1 for negative (only sent for temperatures).
- **Unavailable:** `6E 51 87 03 E0 <sub> 00 00 01 01`, sent instead of the value when the sensor
  read fails.
- **Show/hide:** a normal `E0` set, 0/1. Readable on the M27Q (`40`–`48` are in the handled list).
- **Confirmed live (2026-12-19, M27Q F08):** pushed test values appeared on the overlay as sent,
  the unavailable form showed for CPU fan, and the tray app's 1 s feed (300 ms between pushes)
  updated the overlay continuously. Hiding items with `41`–`48` read back correctly.
- **Timing in Sidekick:** a 1 s timer collects sensors (by running `UTHardwareMonitorCmd.exe` and
  parsing its XML) and pushes every selected stat, sleeping 300 ms after each push.

### Custom crosshair upload (`E0 36`)

24 packets, one per row, each 37 bytes, about 350 ms apart:

```
6E 51 A2 03 E0 36 <style> 18 <row 0..23> <color idx> <27 bytes = 216 bits of pixel data>
```

Before the upload: crosshair off (`E0 37 00`). After it: `E0 37 <style+2>` to show the custom
style. The bit packing differs between hub PIDs 8883 and 8886 (`PackBoolsInByteArray1/2` in
`Crosshair.cs`, regrouping 12-bit runs). It has not been fully decoded.

---

## 7. Notes for an open-source replacement

**Prior art** (found by web search; their code was not compared byte-for-byte with this spec):
[P403n1x87/m27q](https://github.com/P403n1x87/m27q) (Python, uses `2109:8883`),
[kelvie/gbmonctl](https://github.com/kelvie/gbmonctl),
[WildFireFlum/gbmonitor](https://github.com/WildFireFlum/gbmonitor), and gists by
[jaknas](https://gist.github.com/jaknas/82db1f3814a265b4399c1985394c29c1) (built from Wireshark
captures of Sidekick) and [wadimw](https://gist.github.com/wadimw/4ac972d07ed1f3b6f22a101375ecac41)
(brightness and KVM toggle). These cover brightness and KVM. The full `E0` table above, the status
blocks and the crosshair upload go well beyond them.


1. **Talk USB directly. No vendor DLLs are needed.** Everything for the M27Q is two vendor control
   transfers on endpoint 0 of `2109:8883`. On Linux, use libusb with no kernel driver (a udev rule for
   permissions). On Windows 11 the billboard interface gets WinUSB by itself unless Sidekick's libusb-win32
   package is installed (§11).
2. **Try the video cable first.** A 3-byte `E0` set (`6E 51 84 03 E0 SS VV`) is wire-identical to a
   standard "Set VCP 0xE0 = SS·256 + VV". Standard `SetVCPFeature(0xE0, …)` on Windows, or
   `ddcutil setvcp E0 …` on Linux, may drive input/KVM/picture-mode over HDMI/DP DDC with no USB or
   driver at all. That is untested. Gets are not standard (3-byte get), so they would need raw I²C
   (`ddcutil` raw or `/dev/i2c-*`).
3. **Implement the checksum yourself if you ever use a raw I²C path.** Over the VIA hub, send frames
   without one, exactly as Sidekick does.
4. **Serialize all traffic and keep the sleeps.** Sidekick has no request IDs. A get's reply is
   simply whatever the bridge holds next, so concurrent readers corrupt each other. Two apps on one
   monitor will collide, and that includes Sidekick itself.
5. **Treat a KVM switch (`E0 69`) as one-way from the host's side.** Switching the USB upstream
   moves the control channel itself to the other computer, so the host can't switch it back.
   An input switch (`E0 2D`) only blanks this host's screen, and the USB channel stays, so a client
   can switch back without seeing anything, unless the monitor's KVM pairing also moves USB.
   A client should confirm before sending either, and know which upstream it is on.
6. **Avoid** `E0 54` and the `MTKFlash` / `NovaFlash` / `fnNewFlashBIOS` exports. That is the
   firmware-flash path.
7. **Things Sidekick does badly that you can fix:** it ships debug MFC/CRT DLLs (`mfc110ud`,
   `msvcr110d`) and a vendor dev log, matches displays to USB devices by enumeration order, polls with
   fixed sleeps, discards every return code from `usb_control_msg`, and has the M27Q overdrive mismatch.

### Not examined at wire level

- `GenLib.dll` (Genesys transport) and `RtHIDlib.dll` (Realtek HID report format). Only their C#
  call signatures and payloads are known.
- The body of `VIALib!G_Check_Device` (VID/PID matching; assumed trivial).
- The meaning of `E0 49`, `E0 52` and `E0 64`.
- The `AORUS\` build of the app (not decompiled; AORUS monitors only).
- The installer's InstallShield payload was never unpacked. The installed copy is assumed to match
  the zip.

## 8. Live test results (2026-12-18)

Script: [`m27q_probe.ps1`](m27q_probe.ps1). It must run in 32-bit PowerShell
(`C:\Windows\SysWOW64\WindowsPowerShell\v1.0\powershell.exe`) because the only `libusb0.dll` on
the test PC was Sidekick's 32-bit copy. It sends only opcode-`01` gets and waits 100 ms after the write
and 400 ms after the read. OSD Sidekick was **still running** during the test. Each query ran
twice and both passes returned identical bytes, so there was no interference while it sat idle.

| Query | Sent (OUT `40 B2 0000 0000`) | Reply (IN `C0 A2 0000 006F`) | Decoded |
|---|---|---|---|
| Model | `6E 51 83 01 E0 5E` | `6F 6E 88 02 00 FE 01 4D 32 37 51 00 …(zeros)… 52 6E 88 02` (36 B) | `"M27Q"` |
| Firmware | `6E 51 83 01 E0 38` | `6F 6E 88 02 00 FE 01 00 FF 00 08 BC` | rc 0, max 255, **value 8** |
| Brightness | `6E 51 83 01 10 00` | `6F 6E 88 02 00 10 00 00 64 00 64 A4` | rc 0, max 100, **value 100** |

Both control transfers returned the full requested length (write 6, read 12 or 36). The
non-standard trailing `00` in the standard-VCP get (`… 10 00`) is accepted.

### Write test (same day)

Script: [`m27q_write_test.ps1`](m27q_write_test.ps1). It reads brightness, sets `-Target`, reads
back, waits 2 s, then restores the original value in a `finally` block.

| Step | Bytes | Result |
|---|---|---|
| Read original | `6E 51 83 01 10 00` | 100 |
| **Set 90** | OUT `40 B2`: `6E 51 84 03 10 00 5A` (7 bytes, **no checksum**) | rc 7; screen dimmed |
| Read back | reply `6F 6E 88 02 00 10 00 00 64 00 5A 9A` | **90**, checksum valid |
| Set 100 (restore) | `6E 51 84 03 10 00 64` | rc 7 |
| Read back | reply `6F 6E 88 02 00 10 00 00 64 00 64 A4` | 100 |

This confirms the **Set VCP path with no checksum** exactly as Sidekick sends it. A 300 ms pause
after the set was enough for the read-back to show the new value. `E0` sets use the same framing; see below.

### E0 write test (same day): refresh-rate overlay, `E0 22`

Script: [`m27q_e0_test.ps1`](m27q_e0_test.ps1). It accepts only a short list of harmless settings
(`22` refresh overlay, `28` counter, `2F` OSD transparency, `31` power LED). It has `-ReadOnly` and
`-SetOnly` modes, and otherwise toggles, reads back, holds and restores.

**Settings that were deliberately not tested:** input (`2D`) blanks the screen. KVM upstream
(`69`) hands the monitor's USB hub (keyboard, mouse **and this control channel**) to the
computer on the other upstream port. Once that happens the first computer cannot switch it back; only the
monitor's own button can.

**First attempt, with 300 ms after the set (failed partway):**

| Step | Bytes | Result |
|---|---|---|
| Get | `6E 51 83 01 E0 22` → `6F 6E 88 02 00 FE 01 00 01 00 00 4A` | 0 (max 1) |
| Set 1 | `6E 51 84 03 E0 22 01` | rc 7, overlay appeared |
| Get after 300 ms | `6F 6E 80 BE 6E 80 BE 6E 80 BE 6E 80` | **DDC/CI null message (`6E 80 BE`) = busy** |
| Set 0, sent at once | `6E 51 84 03 E0 22 00` | rc 7, but **silently dropped** |
| Get | `… 00 01 4B` | still 1 |

**Second run, with 1 s after every set and retries on null replies:** get 0, set 1, read back 1,
hold 4 s, set 0, read back 0. Every read succeeded on the first try. The final state was confirmed
as 0.

**What this shows:**
- `E0` sets work through the hub with the same no-checksum framing (`6E 51 84 03 E0 sub val`).
- `E0` get replies carry `FE` in the VCP slot, and max/current sit at `[7..10]`, as in §3.
- **After an `E0` set the scaler stays busy for somewhere between 300 ms and 1 s.** During that
  window gets return the null message, and **sets are dropped** while the USB transfer still
  reports success. A client must wait about 1 s after each `E0` set, or poll with gets until it
  stops seeing `6E 80 BE`, and then confirm every write by reading it back. Sidekick's fixed
  150 ms sleep after `SetOSD` explains its habit of re-reading values.

### KVM switch (same day)

Script: [`m27q_kvm.ps1`](m27q_kvm.ps1). With no switches it only reads the KVM status.
`-Switch` flips `E0 69`.

Status read before switching (all `E0` gets, valid checksums):

| Get | Reply value | Meaning |
|---|---|---|
| `E0 6A` | 1 (max 1) | KVM enabled |
| `E0 69` | 0 (max 1) | active upstream = USB-B (the test PC) |
| `E0 6B` | 1 (max 4) | USB-B paired with HDMI2 |
| `E0 6C` | 2 (max 4) | USB-C paired with DP (a second computer) |
| `E0 2D` | 1 (max 2) | current input HDMI2 |

These match the monitor's KVM Wizard settings, which confirms the `6B`/`6C` input codes
(0 HDMI1, 1 HDMI2, 2 DP). The `2D` max of 2 suggests the M27Q's input list stops at DP.

**Switch:** `6E 51 84 03 E0 69 01` returned rc 7. Within 6 s the test PC lost the monitor's USB 2.0 hub
(`2109:2817`) and both billboard devices (`2109:8883`, `2109:0103`). The SuperSpeed hub
(`2109:0817`) stayed enumerated, so the monitor apparently switches only the USB 2.0 side, or the
3.0 side lingers. The video input was not observable from the host.
**Switching back has to happen on the monitor (KVM button) or from the other computer.**

The monitor's KVM button was pressed about 5 s later. All four `2109` devices came back, and
the status read showed the original state again: upstream USB-B, input HDMI2, pairings unchanged.
The control channel works again right after reattaching, with no re-plug or driver step.

## 9. Read-only scan and firmware image (2026-12-18)

### Capabilities string (live, via `F3` over USB)

Script: [`m27q_scan.ps1`](m27q_scan.ps1). Output: [`m27q_capabilities.txt`](m27q_capabilities.txt).
The VIA bridge passes the standard Capabilities Request (`6E 51 83 F3 <offHi> <offLo>`). It returned
269 characters in 32-byte chunks, with replies of the form `6F 6E A3 E3 <off> <32 bytes> chk`:

```
(prot(monitor)type(lcd)model(M27Q)cmds(01 02 03 07 0C 4E F3 E3)vcp(02 04 05 08 0B 0C 10 12
14(04 05 08 0B) 16 18 1A 8D 62 6C 6E 70 AC AE B6 C0 C6 C8 C9 CA CC(01 02 03 04 06 07 08 09 0A 0D 0F)
D6(01 02 04) DF 60(11 12 0F) )mswhql(1)mccs_ver(2.0)asset_eep(32)mpu_ver(01))
```

**What it means for an open-source client:** these are standard MCCS codes, so they should also work
over the **video cable** (Windows `SetVCPFeature`, Linux `ddcutil`), with no USB at all:

- **`60` input source: `11` = HDMI1, `12` = HDMI2, `0F` = DP.** Input switching needs no vendor
  protocol (untested over the cable).
- `10` brightness, `12` contrast, `14` color preset (`04 05 08 0B`), `16/18/1A` RGB gain, `62` volume,
  `8D` mute, `D6` power mode (`01` on, `02` standby, `04` off), `CC` OSD language.
- `E0` is **not** advertised. Gigabyte's own settings are not in the capabilities string.

### E0 sweep (live, gets only)

Output: [`m27q_e0_scan.csv`](m27q_e0_scan.csv). Every sub `00`–`FF` was read once, except the
action, handshake and flash subs `26 2A 36 49 4C 52 54 5F–64`. All 243 reads returned rc 00. 240 had a
valid checksum; the other three (`50`, `51`, `5E`) are longer replies cut short by the 12-byte read.
**The replies fall into two clean classes:**

| Reply | Meaning |
|---|---|
| VCP byte `FE`, type `01` | **handled**: fresh max/current values for this sub |
| VCP byte `E0`, type `00` | **not handled**: max/current are **stale**, copied from whatever the previous reply held (sub `00` even returned "mp"/"u_" left over from the capabilities text) |

Handled on the M27Q: `02`–`0F`, `13`, `14`, `15`, `18`, `19`, `22`, `23`, `25`, `27`, `28`, `29`, `2B`–`30`,
`32`–`35`, `37`, `38`, `40`–`48`, `50`, `51`, `53`, `5E`, `69`–`6C`.
Everything else that was scanned is not handled for reads, including `10` `11` `12` `16` `17`, the
dashboard push subs `1A`–`21` `4A` `55`–`5D`, `31` (power LED), `39`–`3F` and `6D`–`FF`. Set-only
subs (dashboard pushes) can still work as sets. **A client must check the `FE` marker** rather than
trust any value that comes back.

Other values worth noting: `25` timer = `0x0500` (5:00) with max 0; `2B` = `0x0100` (side 1,
row 0), matching the 4-byte set form; `53` HDR = 1. `50`/`51` need the 36-byte read; a 12-byte read
truncates them.

### Firmware image (F08)

Source: `GIGABYTE_M27Q_F08.zip` (3,542,740 bytes, SHA-256
`8563b126…f45f3593`) from download.gigabyte.com, the official link on the M27Q support page. It holds
one 7-Zip self-extractor, `GIGABYTE_M27Q_F08.exe`. Nothing in it was run. Contents of its
`FWUPD\` folder:

| File | What it is |
|---|---|
| `upd.xml` | manifest: model **`M27Q` → `F08.bin`, flasher `nova`**; model **`M27Q_1` → `FA08.bin`, flasher `rtk`**; both fw_ver 8 |
| `F08.bin` (1 MiB) | **Novatek NT68390** scaler firmware ("NT68390 CoP Test program" string). Plain 8051 code (`02 xx xx` LJMP at 0), 16 × 64 KiB banks, not encrypted. **This is the image for this monitor.** |
| `FA08.bin` (1.25 MiB) | Realtek scaler firmware for the other M27Q build ("M27Q_1"). Also plain 8051. |
| `UpdFW_Nova.exe`, `UpdFW_RTK.exe`, `installer.exe`, `VLIV07.exe` | flashers and the libusb-win32 installer for the VIA billboard |
| `DDC_CMD_x64.dll`, `RTKCmd_x64.dll`, `RFlash.dll`, `RtHIDlib.dll`, `libusb0.dll` | vendor DDC/flash libraries |

So **the M27Q has shipped with two different scalers**, Novatek (model string `M27Q`) and Realtek
(`M27Q_1`), and the model string from `E0 5E` tells them apart. Sidekick's routing (§1) covers both:
VIA for one, Realtek HID as the fallback.

Found in `F08.bin`:
- Both capabilities strings (at `0x37012`, a variant without audio, and at `0x37129`, the one the
  monitor returned). A monitor without speakers would report the first.
- OSD text in several languages, including the KVM menu ("KVM Switch", "KVM Wizard", "KVM Reset").
- Novatek SDK build tags (`SRC\Matrix.c Version 3.0.00 Feb 05 2020`).

**Not found (stopped here):** the `E0` sub-command dispatcher. It is not a Keil `?C?CCASE` table,
not a subtract-and-branch chain, and not a data table of the max values. Finding it needs a proper
8051 disassembly with bank switching (e.g. Ghidra with an NT68390 memory map). That is the route to
the remaining unknowns (`E0 49`/`52`/`64`, the busy window, the crosshair format and the `54` ISP
entry).

---

### Rust CLI check (2026-12-19, screen awake)

`gigabyte-monitor-control` from this repo, talking to the driver directly with Sidekick still
running: `info` gave `M27Q` / `F08`; `get` read all 36 named settings in 9 s; `caps` returned the
same string as §9. `set brightness 70` read back 70 and was restored to 100. `set refresh-overlay
on` read back 1 in 1.6 s and was turned off again. Every value was confirmed back at its original.

### Monitor in standby (2026-12-19)

With the PC idle past its display timeout, the bridge still enumerated and accepted writes, and
each read still began `6F 6E 88 02`, but the rest of the reply came back mangled: runs of `FF` and
bit-shifted bytes, different on every read, for example `6F 6E 88 02 FF FF 00 10 00 FF E0 3F` for
brightness. Every such reply fails the checksum. Clients must check the checksum and treat a run of
failures as "monitor asleep", not as values. The known-good PowerShell probe saw the same thing at
the same time, so it is the monitor's state, not the client.

---

## 10. Windows: talking to the libusb-win32 driver without a DLL

Sidekick and Gigabyte's firmware tool bind the VIA billboard interface to the libusb-win32 kernel
driver (`libusb0.sys`), which creates `\\.\libusb0-0001` … `\\.\libusb0-0255`. Its user-mode
`libusb0.dll` is a thin wrapper, so a client can call the driver directly with `DeviceIoControl`
and keep Sidekick working. From disassembling `libusb0.dll!usb_control_msg`:

- **Request header:** 24 bytes, six little-endian `u32`s: `timeout_ms, type, recipient, request,
  value, index`, where `type = (bmRequestType >> 5) & 3` and `recipient = bmRequestType & 0x1F`.
- **Vendor/class OUT:** IOCTL `0x222030`. Input = header followed by the data. No output buffer.
- **Vendor/class IN:** IOCTL `0x222034`. Input = header. Output = the data buffer. Bytes returned =
  bytes transferred.
- **GET_DESCRIPTOR**, used to find the device: IOCTL `0x222024`. The header fields after `timeout`
  are `desc_type, desc_index, language_id, recipient`. The output is the descriptor (18 bytes for
  the device descriptor: VID at offset 8, PID at offset 10).

So a vendor write is `DeviceIoControl(h, 0x222030, [timeout, 2, 0, 0xB2, 0, 0] ++ frame, …)` and the
read is `DeviceIoControl(h, 0x222034, [timeout, 2, 0, 0xA2, 0, 0x6F], out, 12, …)`.

---

## 11. Windows: without Sidekick's driver (WinUSB)

`winusb.inf`, part of Windows, matches the USB Billboard class
(`USB\Class_11&SubClass_00&Prot_00`), so `2109:8883` gets WinUSB with nothing to install (seen on
Windows 11 build 26300, `winusb.inf` 10.0.26100.10248; older versions not checked). Sidekick's
package names the exact device ID, which outranks that match while it is installed.

- **Finding it:** the INF sets no device interface GUID for billboards. The hub driver registers
  `GUID_DEVINTERFACE_USB_DEVICE` (`{a5dcbf10-6530-11d2-901f-00c04fb951ed}`) for every USB device,
  and opening that path reaches WinUSB: `CreateFile` (overlapped), then `WinUsb_Initialize`.
- **Transfers:** `WinUsb_ControlTransfer` with the same setup packets as in §2.
- **Sharing:** Microsoft documents WinUSB as not supporting concurrent applications. Open the
  device for one exchange and close it again.

Checked on an M27Q by switching its driver from `oem*.inf` (libusb-win32) to `winusb.inf` and back
with `UpdateDriverForPlugAndPlayDevices`, no reboot either way: 13 settings read the same as
before, a brightness write was confirmed, two simultaneous readers had 0 wrong values of 26, it
answered after 12 s of idling, and the dashboard feed ran.

---

## Source references

Everything in this document came from interoperability analysis of the installed OSD Sidekick
(build 220607, `Gigabyte\OSDSidekick.exe` 22.01.27.1) and live tests against an M27Q. No Gigabyte
code or binaries are included in this repository. The .NET app can be inspected with ILSpy's CLI
(`dotnet tool install ilspycmd`). The relevant classes are `GOSD.MainWindow` (`SetOSD`, `GetOSD`,
`GetSocModel_VIA`, `GetCurrent_Status*`, KVM handlers), `GOSD.Crosshair`, `GOSD.KVMWindow` and
`GOSD.HW`. Line numbers quoted above refer to one ILSpy 8.2 decompilation and will differ between
builds.

## More than one program at a time

An `E0` reply doesn't name the sub-command it answers, and the bridge hands the latest reply to
whoever reads next. Two programs that interleave therefore get each other's values without any
error: in a test on an M27Q, 47 of 104 reads were wrong with two readers running at once. Hold a
system-wide lock from sending a request until its reply is read (this project uses the Windows
mutex `Global\gigabyte-monitor-control-<device>`); with it the same test gave 0 of 104.

## HDR mode locks

When the PC sends HDR, the monitor enters HDR mode (`E0 53` = 1) and its own menu greys out
contrast, black equalizer, low blue light, color vibrance, sharpness and gamma (seen on an M27Q
with F08). Picture mode, overdrive, crosshair and the refresh-rate overlay stay adjustable. OSD
Sidekick also disables Aim Stabilizer and the PIP/PBP settings in HDR.

The lock is only in the menu: DDC writes to these settings are still accepted and **read back
with the new value**, so a read-back can't detect it. Whether such a write changes the picture
while in HDR hasn't been checked. Tools should treat these settings as locked while `E0 53` = 1
(`features::HDR_LOCKED`). HDR itself is switched by the PC (Windows: "Use HDR"; the
display configuration API's `DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE`), not over DDC.
