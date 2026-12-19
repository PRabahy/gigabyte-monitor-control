# Reversible DDC/CI write test on a Gigabyte M27Q through its VIA hub (2109:8883) using libusb-win32.
# Reads brightness (VCP 0x10), sets it to $Target, reads back, then always restores the original value.
# Must run in 32-bit PowerShell (libusb0.dll is x86).
param(
  [int]$Target = 90,
  [string]$LibUsb = 'C:\Program Files (x86)\Gigabyte\OSDSidekick\Gigabyte\libusb0.dll'
)
if ([IntPtr]::Size -ne 4) { throw 'Run this in 32-bit PowerShell (SysWOW64).' }
if ($Target -lt 0 -or $Target -gt 100) { throw 'Target must be 0-100' }

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class LU {
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)] public static extern IntPtr LoadLibrary(string p);
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern void usb_init();
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern int usb_find_busses();
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern int usb_find_devices();
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern IntPtr usb_get_busses();
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern IntPtr usb_open(IntPtr dev);
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern int usb_close(IntPtr h);
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern int usb_control_msg(IntPtr h, int reqType, int req, int value, int index, byte[] bytes, int size, int timeout);
}
'@

if ([LU]::LoadLibrary($LibUsb) -eq [IntPtr]::Zero) { throw "Cannot load $LibUsb" }
[LU]::usb_init(); [void][LU]::usb_find_busses(); [void][LU]::usb_find_devices()

$dev = [IntPtr]::Zero; $readReq = 0xA2
$bus = [LU]::usb_get_busses()
while ($bus -ne [IntPtr]::Zero -and $dev -eq [IntPtr]::Zero) {
  $d = [Runtime.InteropServices.Marshal]::ReadIntPtr($bus, 520)
  while ($d -ne [IntPtr]::Zero) {
    $vid = [Runtime.InteropServices.Marshal]::ReadInt16($d, 532) -band 0xFFFF
    $pidv = [Runtime.InteropServices.Marshal]::ReadInt16($d, 534) -band 0xFFFF
    if ($vid -eq 0x2109 -and ($pidv -eq 0x8883 -or $pidv -eq 0x8886)) { $dev = $d; if ($pidv -eq 0x8886) { $readReq = 0xA3 }; break }
    $d = [Runtime.InteropServices.Marshal]::ReadIntPtr($d, 0)
  }
  $bus = [Runtime.InteropServices.Marshal]::ReadIntPtr($bus, 0)
}
if ($dev -eq [IntPtr]::Zero) { throw 'No 2109:8883/8886 device found' }
$h = [LU]::usb_open($dev)
if ($h -eq [IntPtr]::Zero) { throw 'usb_open failed' }

function Hex([byte[]]$b) { ($b | ForEach-Object { '{0:X2}' -f $_ }) -join ' ' }

function Get-Brightness {
  [byte[]]$req = 0x6E, 0x51, 0x83, 0x01, 0x10, 0x00
  [void][LU]::usb_control_msg($h, 0x40, 0xB2, 0, 0, $req, $req.Length, 1000)
  Start-Sleep -Milliseconds 100
  $buf = New-Object byte[] 12
  $r = [LU]::usb_control_msg($h, 0xC0, $readReq, 0, 0x6F, $buf, 12, 1000)
  Start-Sleep -Milliseconds 200
  $chk = 0x50; for ($i = 1; $i -le 10; $i++) { $chk = $chk -bxor $buf[$i] }
  if ($r -ne 12 -or $buf[5] -ne 0x10 -or $buf[4] -ne 0 -or $chk -ne $buf[11]) { throw "Bad reply: $(Hex $buf)" }
  [pscustomobject]@{ Value = ($buf[9] * 256 + $buf[10]); Reply = (Hex $buf) }
}

function Set-Brightness([int]$v) {
  # DDC/CI Set VCP 0x10: 6E 51 84 03 10 <hi> <lo>, no checksum (as Sidekick sends it)
  [byte[]]$req = 0x6E, 0x51, 0x84, 0x03, 0x10, 0x00, [byte]$v
  $w = [LU]::usb_control_msg($h, 0x40, 0xB2, 0, 0, $req, $req.Length, 1000)
  Start-Sleep -Milliseconds 300
  "SET  [$(Hex $req)]  rc=$w"
}

$orig = $null
try {
  $orig = (Get-Brightness).Value
  "Original brightness: $orig"
  Set-Brightness $Target
  $now = Get-Brightness
  "Read back:           $($now.Value)   [$($now.Reply)]"
  Start-Sleep -Seconds 2
} finally {
  if ($null -ne $orig) {
    Set-Brightness $orig
    $back = Get-Brightness
    "Restored:            $($back.Value)   [$($back.Reply)]"
  }
  [void][LU]::usb_close($h)
}
