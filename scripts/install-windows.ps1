<#
.SYNOPSIS
Installs the Gigabyte Monitor Control tray app and starts it at logon as administrator,
without a UAC prompt at each login.

.DESCRIPTION
CPU temperature and fan speed come through the PawnIO driver, which only administrators may use, so the tray
app has to run elevated. A UAC prompt at every login would be annoying, so this script:

1. Copies the app to "C:\Program Files\Gigabyte Monitor Control". An elevated task must only run
   files that normal programs can't overwrite; Program Files is writable by administrators only.
2. Registers a scheduled task "Gigabyte Monitor Control" that starts it at your logon with
   highest privileges ("--background": tray icon only, panel closed).
3. Starts it now.

Creating the task needs administrator rights once; the script asks for them (one UAC prompt).
Run with -Uninstall to remove the task and the installed files.

.PARAMETER Source
The tray exe to install. Default: target\release\gigabyte-monitor-control-tray.exe in this repo.

.PARAMETER User
The account whose logon starts the app. Default: the user running the script.

.PARAMETER Uninstall
Remove the task and the installed files.

.PARAMETER Log
Where the elevated run writes its log. Default: %TEMP%\gigabyte-monitor-control-install.log.
#>
param(
    [string]$Source,
    [string]$User = "$env:USERDOMAIN\$env:USERNAME",
    [switch]$Uninstall,
    [string]$Log = (Join-Path $env:TEMP 'gigabyte-monitor-control-install.log')
)
$ErrorActionPreference = 'Stop'

$TaskName = 'Gigabyte Monitor Control'
$Dir = Join-Path $env:ProgramFiles 'Gigabyte Monitor Control'
$ExeName = 'gigabyte-monitor-control-tray.exe'
$Exe = Join-Path $Dir $ExeName

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)

if (-not $isAdmin) {
    # Relaunch elevated. Pass the user along so the task is created for them, and resolve the
    # source path now, while relative paths still mean what the caller meant.
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"",
        '-User', "`"$User`"", '-Log', "`"$Log`"")
    if ($Source) { $argList += @('-Source', "`"$((Resolve-Path $Source).Path)`"") }
    if ($Uninstall) { $argList += '-Uninstall' }
    Remove-Item $Log -ErrorAction SilentlyContinue
    $p = Start-Process powershell.exe -Verb RunAs -ArgumentList $argList -WindowStyle Hidden -Wait -PassThru
    if (Test-Path $Log) { Get-Content $Log }
    exit $p.ExitCode
}

Start-Transcript -Path $Log -Force | Out-Null
try {
    # Stop a running copy (from an earlier install or a manual start) so its files can be replaced.
    Get-Process ($ExeName -replace '\.exe$') -ErrorAction SilentlyContinue | ForEach-Object {
        Write-Output "Stopping running copy (pid $($_.Id))"
        Stop-Process -Id $_.Id -Force
        $_.WaitForExit(5000) | Out-Null
    }

    if ($Uninstall) {
        if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
            Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
            Write-Output "Removed task '$TaskName'"
        }
        if (Test-Path $Dir) {
            Remove-Item $Dir -Recurse -Force
            Write-Output "Removed $Dir"
        }
        exit 0
    }

    if (-not $Source) { $Source = Join-Path $PSScriptRoot "..\target\release\$ExeName" }
    if (-not (Test-Path $Source)) { throw "Not found: $Source (build with: cargo build --release -p gigabyte-monitor-control-tray)" }

    New-Item -ItemType Directory -Force $Dir | Out-Null
    Copy-Item $Source $Exe -Force
    Write-Output "Installed $Exe"

    $action = New-ScheduledTaskAction -Execute $Exe -Argument '--background' -WorkingDirectory $Dir
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $User
    $trigger.Delay = 'PT10S' # let the taskbar come up first
    $principal = New-ScheduledTaskPrincipal -UserId $User -LogonType Interactive -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) `
        -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew
    $settings.Priority = 5 # normal process priority (the default, 7, runs below normal)
    Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Principal $principal `
        -Settings $settings -Force `
        -Description 'Starts the Gigabyte Monitor Control tray app at logon, elevated so it can read CPU temperature through PawnIO.' | Out-Null
    Write-Output "Registered task '$TaskName' for $User (at logon, highest privileges)"

    Start-ScheduledTask -TaskName $TaskName
    Write-Output 'Started'
    exit 0
}
catch {
    Write-Output "ERROR: $_"
    exit 1
}
finally {
    Stop-Transcript | Out-Null
}
