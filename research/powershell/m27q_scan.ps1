# Read-only survey of a Gigabyte M27Q over its VIA hub (2109:8883), libusb-win32. 32-bit PowerShell only.
# 1) DDC/CI Capabilities Request (opcode F3) loop.  2) Get VCP E0 <sub> for every sub 00..FF except a skip list
#    of action/handshake/firmware subs. Sends no Set commands. Results go to CSV + capabilities text file.
param(
  [string]$OutDir = $PSScriptRoot,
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


# Subs never read: action/handshake/flash commands whose side effects on a Get are unknown.
$Skip = @(0x26, 0x2A, 0x36, 0x49, 0x4C, 0x52, 0x54, 0x5F, 0x60, 0x61, 0x62, 0x63, 0x64)

function Invoke-Raw([byte[]]$req, [int]$len) {
  # One request/response with retries while the scaler returns the DDC/CI null message (6E 80 BE).
  for ($try = 1; $try -le 6; $try++) {
    [void][LU]::usb_control_msg($h, 0x40, 0xB2, 0, 0, $req, $req.Length, 1000)
    Start-Sleep -Milliseconds 150
    $buf = New-Object byte[] $len
    $r = [LU]::usb_control_msg($h, 0xC0, $readReq, 0, 0x6F, $buf, $len, 1000)
    Start-Sleep -Milliseconds 100
    if (-not ($buf[1] -eq 0x6E -and $buf[2] -eq 0x80)) { return [pscustomobject]@{ Rc = $r; Buf = $buf; Tries = $try } }
    Start-Sleep -Milliseconds 400
  }
  [pscustomobject]@{ Rc = $r; Buf = $buf; Tries = 99 }
}

try {
  # --- Capabilities string: 6E 51 83 F3 <offHi> <offLo>; reply 6F 6E (80|n) E3 <offHi> <offLo> <data n-3> chk
  $caps = New-Object System.Text.StringBuilder; $off = 0; $capLog = @()
  while ($off -lt 2048) {
    $x = Invoke-Raw ([byte[]](0x6E, 0x51, 0x83, 0xF3, [byte]($off -shr 8), [byte]($off -band 0xFF))) 40
    $b = $x.Buf; $capLog += ('off {0,4}: rc={1} {2}' -f $off, $x.Rc, (Hex $b))
    if ($b[3] -ne 0xE3) { $capLog += 'not a capabilities reply; stopping'; break }
    $n = ($b[2] -band 0x7F) - 3
    if ($n -le 0) { break }
    for ($i = 0; $i -lt $n; $i++) { [void]$caps.Append([char]$b[6 + $i]) }
    $off += $n
  }
  $capText = $caps.ToString()
  Set-Content -Path (Join-Path $OutDir 'm27q_capabilities.txt') -Value (@("CAPABILITIES ($($capText.Length) chars):", $capText, '', 'RAW:') + $capLog) -Encoding UTF8
  "Capabilities: $($capText.Length) chars"
  $capText

  # --- E0 sweep
  $rows = foreach ($s in 0..255) {
    if ($Skip -contains $s) { [pscustomobject]@{ Sub = ('{0:X2}' -f $s); Status = 'skipped'; Rc = ''; Vcp = ''; Type = ''; Max = ''; Cur = ''; Raw = '' }; continue }
    $x = Invoke-Raw ([byte[]](0x6E, 0x51, 0x83, 0x01, 0xE0, [byte]$s)) 12
    $b = $x.Buf
    $chk = 0x50; for ($i = 1; $i -le 10; $i++) { $chk = $chk -bxor $b[$i] }
    $status = if ($x.Tries -eq 99) { 'busy' } elseif ($b[2] -eq 0x88 -and $b[3] -eq 0x02 -and $chk -eq $b[11]) { if ($b[4] -eq 0) { 'ok' } else { 'rc-nonzero' } } else { 'other' }
    [pscustomobject]@{ Sub = ('{0:X2}' -f $s); Status = $status; Rc = $b[4]; Vcp = ('{0:X2}' -f $b[5]); Type = $b[6]
      Max = ($b[7] * 256 + $b[8]); Cur = ($b[9] * 256 + $b[10]); Raw = (Hex $b) }
  }
  $rows | Export-Csv -Path (Join-Path $OutDir 'm27q_e0_scan.csv') -NoTypeInformation -Encoding UTF8
  $rows | Group-Object Status | ForEach-Object { '{0}: {1}' -f $_.Name, $_.Count }
} finally { [void][LU]::usb_close($h) }
