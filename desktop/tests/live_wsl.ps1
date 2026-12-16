#Requires -Version 7.2
# This hosted VM is discarded as a whole. Never unregister a distribution.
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
$registry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
$previousDefault = (Get-ItemProperty -LiteralPath $registry -ErrorAction SilentlyContinue).DefaultDistribution

$python = (Get-Command python).Source
$code = Invoke-Bounded $python @('-u', "`"$PSScriptRoot/live_wsl.py`"", "`"$folder`"") 360
if ($code -ne 0) {
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows setup or WSL 2 acceptance failed.** See the step log.'
    throw "Windows desktop acceptance failed with exit code $code."
}
if ($previousDefault -and (Get-ItemProperty -LiteralPath $registry).DefaultDistribution -ne $previousDefault) {
    throw 'The existing default distribution changed.'
}
$runtime = Join-Path $env:LOCALAPPDATA 'Bolt\Runtime'
Write-Host 'Checking data preservation on uninstall'
# The uninstaller copies itself to a temporary folder and returns early, so
# wait for its last file instead of a process tree.
$code = Invoke-Bounded "$folder\unins000.exe" @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART') 60
for ($i = 0; $i -lt 60 -and (Test-Path -LiteralPath "$folder\unins000.exe"); $i++) { Start-Sleep -Milliseconds 500 }
if ($code -ne 0 -or (Test-Path -LiteralPath "$folder\Bolt.exe") -or
    -not (Test-Path -LiteralPath "$runtime\runtime.json") -or -not (Test-Path -LiteralPath "$runtime\distro\ext4.vhdx")) {
    throw 'The uninstaller failed or removed managed runtime data.'
}
Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows WSL 2 acceptance passed.** The per-user installer, packaged first launch, offline starter, Qt reconnect, four scripts, service controls and data-preserving uninstall all ran.'
