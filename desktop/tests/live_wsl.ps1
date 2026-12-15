#Requires -Version 7.2
# This hosted VM is discarded as a whole. Never unregister a distribution.
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or
    $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_ARCH -ne 'X64') {
    throw 'This check is restricted to GitHub-hosted Windows x64 runners.'
}
$env:QT_QPA_PLATFORM = 'offscreen'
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
$setup = Start-Process -FilePath $installer -ArgumentList $arguments -Wait -PassThru
if ($setup.ExitCode -ne 0) { throw "Bolt Setup failed with exit code $($setup.ExitCode)." }
$registry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
$previousDefault = (Get-ItemProperty -LiteralPath $registry -ErrorAction SilentlyContinue).DefaultDistribution

python -u "$PSScriptRoot/live_wsl.py" "$folder"
if ($LASTEXITCODE -ne 0) {
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows setup or WSL 2 acceptance failed.** See the step log.'
    throw "Windows desktop acceptance failed with exit code $LASTEXITCODE."
}
if ($previousDefault -and (Get-ItemProperty -LiteralPath $registry).DefaultDistribution -ne $previousDefault) {
    throw 'The existing default distribution changed.'
}
$runtime = Join-Path $env:LOCALAPPDATA 'Bolt\Runtime'
Write-Host 'Checking data preservation on uninstall'
$uninstall = Start-Process -FilePath "$folder\unins000.exe" -Wait -PassThru -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART'
if ($uninstall.ExitCode -ne 0 -or (Test-Path -LiteralPath "$folder\Bolt.exe") -or
    -not (Test-Path -LiteralPath "$runtime\runtime.json") -or -not (Test-Path -LiteralPath "$runtime\distro\ext4.vhdx")) {
    throw 'The uninstaller failed or removed managed runtime data.'
}
Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows WSL 2 acceptance passed.** The per-user installer, packaged first launch, offline starter, Qt reconnect, four scripts, service controls and data-preserving uninstall all ran.'
