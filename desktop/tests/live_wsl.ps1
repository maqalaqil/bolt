# Run explicitly after desktop/package.py on a GitHub-hosted windows-2025 runner.
# Never enable Windows features, install WSL, or change the default distribution.
#Requires -Version 7.2
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or
    $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_ARCH -ne 'X64') {
    throw 'This check is restricted to GitHub-hosted Windows x64 runners.'
}

$env:QT_QPA_PLATFORM = 'offscreen'
$PSNativeCommandUseErrorActionPreference = $false
python -u "$PSScriptRoot/live_wsl.py"
$code = $LASTEXITCODE
if ($code -eq 77) {
    # Python records the specific unavailable host feature before returning 77.
    throw "WSL 2 could not start on the Windows runner. No live test ran."
}
if ($code -ne 0) {
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows WSL 2 acceptance failed.** See the step log.'
    throw "Windows desktop acceptance failed with exit code $code."
}
Write-Output "Verified all four Windows desktop starters with the bundled engine in WSL 2."
Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value '**Windows WSL 2 acceptance passed.** The Qt workspace ran all four starter scripts with the packaged engine as a regular Linux user.'
