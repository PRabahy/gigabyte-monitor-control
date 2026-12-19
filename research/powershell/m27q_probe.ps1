# Read-only DDC/CI probe of a Gigabyte M27Q through its VIA hub (2109:8883) using libusb-win32.
# Only sends DDC "Get VCP" (opcode 0x01) requests. Must run in 32-bit PowerShell (libusb0.dll is x86).
param([string]$LibUsb = 'C:\Program Files (x86)\Gigabyte\OSDSidekick\Gigabyte\libusb0.dll')
if ([IntPtr]::Size -ne 4) { throw 'Run this in 32-bit PowerShell (SysWOW64).' }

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
  [DllImport("libusb0.dll", CallingConvention=CallingConvention.Cdecl)] public static extern IntPtr usb_strerror();
}
'@

if ([LU]::LoadLibrary($LibUsb) -eq [IntPtr]::Zero) { throw "Cannot load $LibUsb" }
[LU]::usb_init(); [void][LU]::usb_find_busses(); [void][LU]::usb_find_devices()

# Walk libusb-win32 bus/device lists (32-bit layout: next@0, prev@4, name[512]@8, bus/devices@520, descriptor@524)
$dev = [IntPtr]::Zero; $readReq = 0xA2
$bus = [LU]::usb_get_busses()
while ($bus -ne [IntPtr]::Zero -and $dev -eq [IntPtr]::Zero) {
  $d = [Runtime.InteropServices.Marshal]::ReadIntPtr($bus, 520)
  while ($d -ne [IntPtr]::Zero) {
    $vid = [Runtime.InteropServices.Marshal]::ReadInt16($d, 524 + 8) -band 0xFFFF
    $pidv = [Runtime.InteropServices.Marshal]::ReadInt16($d, 524 + 10) -band 0xFFFF
    if ($vid -eq 0x2109 -and ($pidv -eq 0x8883 -or $pidv -eq 0x8886)) {
      $dev = $d; if ($pidv -eq 0x8886) { $readReq = 0xA3 }
      "Found {0:X4}:{1:X4}  {2}" -f $vid, $pidv, [Runtime.InteropServices.Marshal]::PtrToStringAnsi([IntPtr]($d.ToInt32() + 8))
      break
    }
    $d = [Runtime.InteropServices.Marshal]::ReadIntPtr($d, 0)
  }
  $bus = [Runtime.InteropServices.Marshal]::ReadIntPtr($bus, 0)
}
if ($dev -eq [IntPtr]::Zero) { throw 'No 2109:8883/8886 device found' }
$h = [LU]::usb_open($dev)
if ($h -eq [IntPtr]::Zero) { throw ('usb_open failed: ' + [Runtime.InteropServices.Marshal]::PtrToStringAnsi([LU]::usb_strerror())) }

function Get-Vcp([byte[]]$code, [int]$len, [int]$label) {
  # DDC/CI Get VCP: 6E 51 (80|n) 01 <code...>   (no checksum on the VIA path, as Sidekick does)
  [byte[]]$req = @(0x6E, 0x51, [byte](0x81 + $code.Length), 0x01) + $code
  $w = [LU]::usb_control_msg($h, 0x40, 0xB2, 0, 0, $req, $req.Length, 1000)
  Start-Sleep -Milliseconds 100
  $buf = New-Object byte[] $len
  $r = [LU]::usb_control_msg($h, 0xC0, $readReq, 0, 0x6F, $buf, $len, 1000)
  Start-Sleep -Milliseconds 400
  [pscustomobject]@{ Req = (($req | ForEach-Object { '{0:X2}' -f $_ }) -join ' '); WriteRc = $w; ReadRc = $r; Reply = (($buf | ForEach-Object { '{0:X2}' -f $_ }) -join ' '); Bytes = $buf }
}

try {
  foreach ($pass in 1, 2) {
    "--- pass $pass"
    $m = Get-Vcp ([byte[]](0xE0, 0x5E)) 36
    "model    req [$($m.Req)] w=$($m.WriteRc) r=$($m.ReadRc)`n         reply $($m.Reply)`n         ascii '" + (-join ($m.Bytes | ForEach-Object { if ($_ -ge 32 -and $_ -lt 127) { [char]$_ } else { '.' } })) + "'"
    $f = Get-Vcp ([byte[]](0xE0, 0x38)) 12
    "firmware req [$($f.Req)] w=$($f.WriteRc) r=$($f.ReadRc)`n         reply $($f.Reply)"
    $b = Get-Vcp ([byte[]](0x10, 0x00)) 12
    "bright   req [$($b.Req)] w=$($b.WriteRc) r=$($b.ReadRc)`n         reply $($b.Reply)"
  }
} finally { [void][LU]::usb_close($h) }
