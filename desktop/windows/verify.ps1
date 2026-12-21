#Requires -Version 7.2
# Read-only acceptance on a Windows test PC. Never run a file from either
# directory. Obtain the expected hashes and certificate from a trusted source.
[CmdletBinding(DefaultParameterSetName='Installed')]
param(
    [Parameter(Mandatory)][string]$ReleaseDirectory,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}\z')][string]$SigningThumbprint,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}\z')][string]$InstallerSha256,
    [Parameter(ParameterSetName='Setup', Mandatory)][switch]$InstallerOnly,
    [Parameter(ParameterSetName='Installed', Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}\z')][string]$ZipSha256,
    [Parameter(ParameterSetName='Installed')][string]$InstallDirectory
)

$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'Verify the Windows release on Windows.' }
if (-not $InstallerOnly -and -not $ZipSha256) { throw 'An installed check requires the expected ZIP digest.' }
$failed = [Collections.Generic.List[string]]::new()
function Check-File([string]$Path, [string]$Expected) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw 'file missing' }
    $item = Get-Item -LiteralPath $Path
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'unexpected file link' }
    if ($Expected -and (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $Expected) {
        throw 'SHA256 mismatch'
    }
}

function Check-Signature([string]$Path) {
    $result = Microsoft.PowerShell.Security\Get-AuthenticodeSignature -LiteralPath $Path
    if ($result.Status -ne 'Valid' -or $result.SignatureType -ne 'Authenticode') {
        throw "no valid embedded signature (status $($result.Status))"
    }
    if ($result.SignerCertificate.Thumbprint -ne $SigningThumbprint) { throw 'unexpected signing certificate' }
    if (-not $result.TimeStamperCertificate) { throw 'missing timestamp certificate' }
}

$base = 'Bolt-windows-x86_64'
$setup = Join-Path $ReleaseDirectory "$base-Setup.exe"
try {
    Check-File $setup $InstallerSha256
    Check-Signature $setup
    Write-Output 'PASS Setup checksum, publisher and timestamp'
} catch { $failed.Add("Setup - $($_.Exception.Message)") }

if (-not $InstallerOnly) {
    if (-not $InstallDirectory) { $InstallDirectory = Join-Path $env:LOCALAPPDATA 'Programs/Bolt' }
    $zip = Join-Path $ReleaseDirectory "$base.zip"
    $archive = $null
    try {
        Check-File $zip $ZipSha256
        $archive = [IO.Compression.ZipFile]::OpenRead((Get-Item -LiteralPath $zip).FullName)
        Write-Output 'PASS ZIP checksum'
    } catch { $failed.Add("ZIP - $($_.Exception.Message)") }

    $programs = @('Bolt.exe', 'bolt-engine.exe', 'bolt-mcp.exe', 'bolt-mesh.exe')
    $guest = @('bolt-idmap', 'engine/bolt', 'engine/alpine.tar.gz', 'engine/SHA256SUMS')
    try {
        foreach ($name in ($programs + $guest + 'unins000.exe')) {
            try {
                $path = Join-Path $InstallDirectory $name
                Check-File $path
                if ($name -notin $guest) { Check-Signature $path }
                # Inno builds the uninstaller separately. Everything else
                # must match the exact payload in the approved portable ZIP.
                if ($name -ne 'unins000.exe') {
                    if (-not $archive) { throw 'cannot compare without verified ZIP' }
                    $matchesInZip = @($archive.Entries | Where-Object { $_.FullName.Replace('\', '/') -eq "Bolt/$name" })
                    if ($matchesInZip.Count -ne 1) { throw 'missing or ambiguous ZIP entry' }
                    if ($matchesInZip[0].Length -ne (Get-Item -LiteralPath $path).Length) { throw 'ZIP length mismatch' }
                    $stream = $matchesInZip[0].Open()
                    try { $expected = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash }
                    finally { $stream.Dispose() }
                    if (-not $expected) { throw 'unable to hash ZIP entry' }
                    Check-File $path $expected
                }
                Write-Output "PASS $name"
            } catch { $failed.Add("$name - $($_.Exception.Message)") }
        }
    } finally { if ($archive) { $archive.Dispose() } }
}

if ($failed.Count) { throw ("Windows verification failed:`n" + ($failed -join "`n")) }
if ($InstallerOnly) { Write-Output 'PENDING Installed files have not been checked.' }
Write-Output 'MANUAL Check WSL elevation, reboot, first launch, repair and upgrade on physical Windows hardware.'
