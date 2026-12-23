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
    [Parameter(ParameterSetName='Installed')][string]$InstallDirectory,
    [Parameter(ParameterSetName='Installed')][ValidateSet('Scheduled','Cleared')][string]$ResumeState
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

function Read-Payload($Archive) {
    # Map only relative Windows file names beneath Bolt. Reject aliases
    # instead of letting two ZIP entries claim the same installed file.
    $files = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $Archive.Entries) {
        $path = $entry.FullName.Replace('\', '/')
        if ($path.EndsWith('/')) { continue }
        if (-not $path.StartsWith('Bolt/', [StringComparison]::Ordinal)) { throw 'unexpected ZIP root' }
        $name = $path.Substring(5)
        foreach ($part in $name.Split('/')) {
            if (-not $part -or $part -match '[<>:"|?*\x00-\x1f]|[. ]$|^(CON|PRN|AUX|NUL|COM\d|LPT\d)(\.|$)') {
                throw 'unsafe ZIP path'
            }
        }
        if ($name -eq 'unins000.exe' -or -not $files.TryAdd($name, $entry)) { throw 'ambiguous ZIP entry' }
    }
    return $files
}

function Check-Inventory([string]$Directory, [string]$Prefix, $Files) {
    if ((Get-Item -LiteralPath $Directory -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'unexpected directory link'
    }
    foreach ($item in Get-ChildItem -LiteralPath $Directory -Force) {
        $name = $Prefix + $item.Name
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "unexpected link at $name" }
        if ($item.PSIsContainer) {
            Check-Inventory $item.FullName "$name/" $Files
        } elseif ($name -notin @('unins000.exe', 'unins000.dat', 'unins000.msg') -and
                  -not $Files.ContainsKey($name)) {
            throw "unexpected installed file $name"
        }
    }
}

function Read-Resume {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\RunOnce')
    if ($null -eq $key) { return $null }
    try {
        return $key.GetValue('BoltDesktopCompleteSetup', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    } finally { $key.Dispose() }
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
    $payload = $null
    try {
        Check-File $zip $ZipSha256
        $archive = [IO.Compression.ZipFile]::OpenRead((Get-Item -LiteralPath $zip).FullName)
        $payload = Read-Payload $archive
        Write-Output 'PASS ZIP checksum'
    } catch { $failed.Add("ZIP - $($_.Exception.Message)") }

    if ($null -ne $payload) {
        try { Check-Inventory $InstallDirectory '' $payload }
        catch { $failed.Add("Installation - $($_.Exception.Message)") }
    }
    if ($ResumeState) {
        $command = Read-Resume
        if ($ResumeState -eq 'Scheduled') {
            $exe = (Get-Item -LiteralPath (Join-Path $InstallDirectory 'Bolt.exe')).FullName
            if ($command -isnot [string] -or $command -ne ('"' + $exe + '"')) {
                $failed.Add('Expected one-time setup for the installed Bolt.exe without arguments.')
            }
        } elseif ($null -ne $command) {
            $failed.Add('The one-time Bolt setup entry is still present.')
        }
    }
    $programs = @('Bolt.exe', 'bolt-engine.exe', 'bolt-mcp.exe', 'bolt-mesh.exe')
    $guest = @('bolt-idmap', 'engine/bolt', 'engine/alpine.tar.gz', 'engine/SHA256SUMS')
    $required = $programs + $guest + 'unins000.exe'
    $others = @(
        if ($null -ne $payload) {
            foreach ($entry in $payload.GetEnumerator()) {
                if ($entry.Key -notin $required) { $entry.Key }
            }
        }
    )
    $checked = 0
    try {
        foreach ($name in ($required + $others)) {
            try {
                $path = $InstallDirectory
                foreach ($component in $name.Split('/')) {
                    if ((Get-Item -LiteralPath $path).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                        throw 'unexpected directory link'
                    }
                    $path = Join-Path $path $component
                }
                Check-File $path
                if ($name -like '*.exe') { Check-Signature $path }
                # Inno builds the uninstaller separately. Everything else
                # must match the exact payload in the approved portable ZIP.
                if ($name -ne 'unins000.exe') {
                    if ($null -eq $payload) { throw 'cannot compare without verified ZIP' }
                    if (-not $payload.ContainsKey($name)) { throw 'missing ZIP entry' }
                    if ($payload[$name].Length -ne (Get-Item -LiteralPath $path).Length) { throw 'ZIP length mismatch' }
                    $stream = $payload[$name].Open()
                    try { $expected = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash }
                    finally { $stream.Dispose() }
                    if (-not $expected) { throw 'unable to hash ZIP entry' }
                    Check-File $path $expected
                    $checked++
                }
                if ($name -in $required) { Write-Output "PASS $name" }
            } catch { $failed.Add("$name - $($_.Exception.Message)") }
        }
        if (-not $failed.Count) { Write-Output "PASS $checked installed files matched the approved ZIP" }
    } finally { if ($archive) { $archive.Dispose() } }
}

if ($failed.Count) { throw ("Windows verification failed:`n" + ($failed -join "`n")) }
if ($ResumeState) { Write-Output "PASS Bolt RunOnce entry $ResumeState" }
if ($InstallerOnly) { Write-Output 'PENDING Installed files have not been checked.' }
Write-Output 'MANUAL Check WSL elevation, reboot, first launch, repair and upgrade on physical Windows hardware.'
