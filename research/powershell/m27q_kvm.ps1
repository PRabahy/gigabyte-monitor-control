# Gigabyte M27Q KVM over USB (VIA hub 2109:8883, libusb-win32). Must run in 32-bit PowerShell.
# Default: read-only KVM status. -Switch flips the active USB upstream (E0 69: 0 = USB-B, 1 = USB-C).
# WARNING: switching moves the monitor's USB hub, including this control channel, to the other
# computer. This host cannot switch it back; use the monitor's KVM button or the other computer.
param(
  [switch]$Switch,
  [string]$LibUsb = 'C:\Program Files (x86)\Gigabyte\OSDSidekick\Gigabyte\libusb0.dll'
)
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

function Get-E0([int]$s) {
  # Get: 6E 51 83 01 E0 <sub>. Reply: 6F 6E 88 02 rc FE type maxHi maxLo curHi curLo chk
  # The scaler answers "6E 80 BE" (DDC/CI null message = busy) for a while after an E0 set: retry.
  [byte[]]$req = 0x6E, 0x51, 0x83, 0x01, 0xE0, [byte]$s
  for ($try = 1; $try -le 8; $try++) {
    [void][LU]::usb_control_msg($h, 0x40, 0xB2, 0, 0, $req, $req.Length, 1000)
    Start-Sleep -Milliseconds 150
    $buf = New-Object byte[] 12
    $r = [LU]::usb_control_msg($h, 0xC0, $readReq, 0, 0x6F, $buf, 12, 1000)
    $chk = 0x50; for ($i = 1; $i -le 10; $i++) { $chk = $chk -bxor $buf[$i] }
    if ($r -eq 12 -and $buf[2] -eq 0x88 -and $buf[4] -eq 0 -and $chk -eq $buf[11]) {
      Start-Sleep -Milliseconds 200
      return [pscustomobject]@{ Value = ($buf[9] * 256 + $buf[10]); Max = ($buf[7] * 256 + $buf[8]); Reply = (Hex $buf); Tries = $try }
    }
    Write-Host ("  try {0}: not ready [{1}]" -f $try, (Hex $buf))
    Start-Sleep -Milliseconds 500
  }
  throw "No valid reply after 8 tries: $(Hex $buf)"
}

function Set-E0([int]$s, [int]$v) {
  # Set: 6E 51 84 03 E0 <sub> <val>, no checksum (as Sidekick sends it)
  [byte[]]$req = 0x6E, 0x51, 0x84, 0x03, 0xE0, [byte]$s, [byte]$v
  $w = [LU]::usb_control_msg($h, 0x40, 0xB2, 0, 0, $req, $req.Length, 1000)
  Start-Sleep -Milliseconds 1000
  "SET  [$(Hex $req)]  rc=$w"
}

$inputs = @{ 0 = 'HDMI1'; 1 = 'HDMI2'; 2 = 'DP'; 3 = 'USB-C' }
try {
  $en  = Get-E0 0x6A
  $cur = Get-E0 0x69
  $b   = Get-E0 0x6B
  $c   = Get-E0 0x6C
  $inp = Get-E0 0x2D
  "KVM enabled (E0 6A):     {0}   [{1}]" -f $en.Value, $en.Reply
  "Active upstream (E0 69): {0} = {1}   [{2}]" -f $cur.Value, @('USB-B', 'USB-C')[[math]::Min($cur.Value, 1)], $cur.Reply
  "USB-B paired input (6B): {0} = {1}   [{2}]" -f $b.Value, $inputs[[int]$b.Value], $b.Reply
  "USB-C paired input (6C): {0} = {1}   [{2}]" -f $c.Value, $inputs[[int]$c.Value], $c.Reply
  "Current input (E0 2D):   {0} = {1}   [{2}]" -f $inp.Value, $inputs[[int]$inp.Value], $inp.Reply
  if ($Switch) {
    if ($cur.Value -gt 1) { throw "Unexpected upstream value $($cur.Value); not switching" }
    $target = 1 - [int]$cur.Value
    "Switching upstream to {0} ({1}). This host will lose the hub." -f $target, @('USB-B', 'USB-C')[$target]
    Set-E0 0x69 $target
  }
} finally { [void][LU]::usb_close($h) }
