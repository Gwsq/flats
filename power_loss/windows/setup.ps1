# Once, after install: at every later logon run E:\job.cmd from the disk labelled PLJOB.
New-Item -ItemType Directory -Force C:\pl | Out-Null
@'
$ErrorActionPreference = 'Continue'
$com = New-Object System.IO.Ports.SerialPort COM1,115200
$com.Open()
$com.WriteLine('PL BOOTED')
$v = $null
for ($i = 0; $i -lt 60 -and -not $v; $i++) { $v = Get-Volume | ? FileSystemLabel -eq 'PLJOB'; if (-not $v) { Start-Sleep 1 } }
if ($v) {
  $env:PLJOB = $v.DriveLetter + ':'
  & ($env:PLJOB + '\job.ps1') 2>&1 | % { $com.WriteLine([string]$_) }
}
$com.WriteLine('PL EXIT')
$com.Close()
Stop-Computer -Force
'@ | Set-Content C:\pl\agent.ps1
$a = New-ScheduledTaskAction -Execute powershell -Argument '-ExecutionPolicy Bypass -File C:\pl\agent.ps1'
Register-ScheduledTask -TaskName pl -Action $a -Trigger (New-ScheduledTaskTrigger -AtLogOn) -User Administrator -RunLevel Highest -Settings (New-ScheduledTaskSettingsSet -ExecutionTimeLimit 0) | Out-Null
Set-MpPreference -DisableRealtimeMonitoring $true
Set-Service wuauserv -StartupType Disabled
Uninstall-WindowsFeature Windows-Defender | Out-Null
powercfg /h off
$p = New-Object System.IO.Ports.SerialPort COM1,115200; $p.Open(); $p.WriteLine('PL INSTALLED'); $p.Close()
Stop-Computer -Force
