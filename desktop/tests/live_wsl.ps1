#Requires -Version 7.2
# This hosted VM is discarded as a whole. Keep Bolt's own distribution.
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or
    $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_ARCH -ne 'X64') {
    throw 'This check is restricted to GitHub-hosted Windows x64 runners.'
}
$env:QT_QPA_PLATFORM = 'offscreen'
# By default the WSL VM may use every CPU and half the memory. Leave room for
# the runner's own agent, which must keep answering GitHub during the check.
# No swap: Bolt limits memory but not yet swap, so a job over its limit could
# move to swap instead of being stopped.
[IO.File]::WriteAllText("$env:USERPROFILE\.wslconfig", "[wsl2]`nprocessors=2`nmemory=4GB`nswap=0`n", [Text.Encoding]::ASCII)

# Start-Process -Wait also waits for every descendant, including WSL services
# that outlive the installer. Wait for one process with a deadline instead.
function Invoke-Bounded([string]$Path, [string[]]$Arguments, [int]$Seconds) {
    $process = Start-Process -FilePath $Path -ArgumentList $Arguments -PassThru -NoNewWindow
    $null = $process.Handle # Keep the exit code available after the process ends.
    if (-not $process.WaitForExit($Seconds * 1000)) {
        Get-Process | Where-Object Name -match 'wsl|vmmem|vmcompute|Bolt|python|unins' |
            Format-Table Name, Id, CPU, WorkingSet64 | Out-String | Write-Host
        throw "$(Split-Path -Leaf $Path) did not finish within $Seconds seconds."
    }
    return $process.ExitCode
}
$out = (Resolve-Path "$PSScriptRoot/../../target/desktop").Path
$name = 'Bolt-windows-x86_64-Setup.exe'
$installer = Join-Path $out $name
$digest = (Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash
if ((Get-Content -Raw -LiteralPath "$installer.sha256").Trim() -ne "$digest  $name") {
    throw 'Installer checksum mismatch.'
}
$folder = Join-Path $env:RUNNER_TEMP ('Bolt live ' + [guid]::NewGuid().ToString('N'))
$arguments = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-', ('/DIR="{0}"' -f $folder))
Write-Host 'Installing Bolt in a clean user profile'
$code = Invoke-Bounded $installer $arguments 60
if ($code -ne 0) { throw "Bolt Setup failed with exit code $code." }
if (-not (Test-Path -LiteralPath (Join-Path $folder 'bolt-idmap') -PathType Leaf)) {
    throw 'Bolt Setup did not install the WSL user mapping helper.'
}
$registry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
$previousDefault = (Get-ItemProperty -LiteralPath $registry -ErrorAction SilentlyContinue).DefaultDistribution

$python = (Get-Command python).Source
function Assert-Payload {
    & $python "$PSScriptRoot/wsl_payload.py" $folder "$out/Bolt-windows-x86_64.zip"
    if ($LASTEXITCODE) { throw 'Installed Bolt does not match the Windows ZIP.' }
}
Assert-Payload
$code = Invoke-Bounded $python @('-u', "`"$PSScriptRoot/live_wsl.py`"", "`"$folder`"") 360
if ($code -ne 0) {
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows setup or WSL 2 acceptance failed.** See the step log.'
    throw "Windows desktop acceptance failed with exit code $code."
}
if ($previousDefault -and (Get-ItemProperty -LiteralPath $registry).DefaultDistribution -ne $previousDefault) {
    throw 'The existing default distribution changed.'
}
$runtime = Join-Path $env:LOCALAPPDATA 'Bolt\Runtime'
$record = Join-Path $runtime 'runtime.json'
$old = Get-Content -Raw -LiteralPath $record | ConvertFrom-Json
if ($old.ready -ne $false) { throw 'Expected an interrupted setup fixture.' }

function Assert-Guest {
    $now = Get-Content -Raw -LiteralPath $record | ConvertFrom-Json
    if ($now.name -cne $old.name -or $now.token -cne $old.token -or $now.ready -ne $true -or
        -not (Test-Path -LiteralPath "$runtime\distro\ext4.vhdx")) {
        throw 'The installed application lost the original guest or did not finish setup.'
    }
    if ($previousDefault -and (Get-ItemProperty -LiteralPath $registry).DefaultDistribution -ne $previousDefault) {
        throw 'The existing default distribution changed.'
    }
}
function Uninstall-Bolt {
    # Inno's uninstaller copies itself to a temporary folder and returns early.
    $exitCode = Invoke-Bounded "$folder\unins000.exe" @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART') 60
    for ($i = 0; $i -lt 60 -and (Test-Path -LiteralPath "$folder\unins000.exe"); $i++) { Start-Sleep -Milliseconds 500 }
    if ($exitCode -ne 0 -or (Test-Path -LiteralPath "$folder\Bolt.exe") -or
        (Test-Path -LiteralPath "$folder\unins000.exe")) { throw 'Bolt uninstall failed.' }
    Assert-Guest
}
Write-Host 'Testing in-place repair and recovery of interrupted first launch'
# Simulate a missing packaged file as well as an interrupted WSL setup.
Remove-Item -LiteralPath "$folder/MCP-NOTICES.txt"
$code = Invoke-Bounded $installer $arguments 60
if ($code -ne 0) { throw "In-place repair failed with exit code $code." }
Assert-Payload
$report = Join-Path $env:RUNNER_TEMP ('repair-' + [guid]::NewGuid().ToString('N'))
$code = Invoke-Bounded "$folder\Bolt.exe" @('--check-install', ('"{0}"' -f $report)) 90
if ($code -ne 0 -or (Get-Content -Raw -LiteralPath $report) -notmatch 'alpine:demo OK') {
    throw 'The installed app could not recover its guest.'
}
Assert-Guest
Uninstall-Bolt
Write-Host 'Reinstalling with the existing guest and reading the original volume'
$code = Invoke-Bounded $installer $arguments 60
if ($code -ne 0) { throw "Reinstall failed with exit code $code." }
Assert-Payload
$code = Invoke-Bounded $python @('-u', "`"$PSScriptRoot/live_wsl.py`"", "`"$folder`"", '--verify-reinstall') 150
if ($code -ne 0) { throw "Reinstall check failed with exit code $code." }
Uninstall-Bolt
Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows WSL 2 acceptance passed.** First launch, Qt, MCP services, Docker restart, in-place repair, interrupted import recovery, uninstall, reinstall and named volume data all passed.'
