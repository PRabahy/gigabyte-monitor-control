# Reversible Gigabyte "E0" DDC/CI write test on an M27Q through its VIA hub (2109:8883), libusb-win32.
# Reads E0 <Sub>, sets it to $Value, reads back, holds for $HoldSeconds, then always restores the original.
# Only a short allowlist of harmless overlay/LED settings is accepted: NOT input (2D), KVM (69/6B/6C),
# firmware (54) or anything else that can cut the USB path or video.
# Must run in 32-bit PowerShell (libusb0.dll is x86).
param(
  [switch]$ReadOnly,                                         # just report the current value
  [switch]$SetOnly,                                          # set $Value and read back, no restore
  [ValidateSet(0x22, 0x28, 0x2F, 0x31)] [int]$Sub = 0x22,   # 22 refresh overlay, 28 counter, 2F OSD transparency, 31 power LED
  [int]$Value = -1,                                          # -1 = toggle 0<->1
  [int]$HoldSeconds = 4,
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

$orig = $null
try {
  $g = Get-E0 $Sub
  $orig = $g.Value
  if ($ReadOnly) { "E0 {0:X2} = {1} (max {2}, {3} tries)   [{4}]" -f $Sub, $g.Value, $g.Max, $g.Tries, $g.Reply; $orig = $null; return }
  "Original E0 {0:X2}: {1} (max {2})   [{3}]" -f $Sub, $orig, $g.Max, $g.Reply
  if ($orig -gt $g.Max -or $orig -gt 255) { $bad = $orig; $orig = $null; throw "Implausible current value $bad; not writing" }
  if ($Value -lt 0) { if ($orig -gt 1) { $orig = $null; throw 'Toggle needs a 0/1 setting' }; $Value = [int]($orig -eq 0) }
  if ($SetOnly) { if ($Value -lt 0) { $orig = $null; throw '-SetOnly needs -Value' }; $orig = $null }
  Set-E0 $Sub $Value
  $now = Get-E0 $Sub
  "Read back:      {0}   [{1}]" -f $now.Value, $now.Reply
  Start-Sleep -Seconds $HoldSeconds
} finally {
  if ($null -ne $orig) {
    Set-E0 $Sub $orig
    $back = Get-E0 $Sub
    "Restored:       {0}   [{1}]" -f $back.Value, $back.Reply
  }
  [void][LU]::usb_close($h)
}
