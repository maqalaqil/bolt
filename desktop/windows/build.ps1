#Requires -Version 7.2
# Wrap exactly the checked ZIP from desktop/package.py in a per-user installer.
param(
    [switch]$InstallCompiler,
    [switch]$StableRelease,
    [string]$SigningThumbprint,
    [string]$TimestampUrl
)

$ErrorActionPreference = 'Stop'
if ($StableRelease) {
    if ($InstallCompiler) { throw 'Use a provisioned Windows signing host for release builds.' }
    if ($SigningThumbprint -notmatch '^[0-9A-Fa-f]{40}\z' -or
        $TimestampUrl -notmatch '^https://[a-z0-9.-]+(/[a-z0-9./_-]*)?\z') {
        throw 'Release builds require a certificate thumbprint and an HTTPS timestamp server.'
    }
} elseif ($SigningThumbprint -or $TimestampUrl) {
    throw 'Use -StableRelease to create a signed package.'
}
if (-not $IsWindows) { throw 'Build the Windows installer on Windows x64.' }
$root = (Resolve-Path "$PSScriptRoot/../..").Path
$out = Join-Path $root 'target/desktop'
$zip = Join-Path $out 'Bolt-windows-x86_64.zip'
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash
if ((Get-Content -Raw -LiteralPath "$zip.sha256").Trim() -ne "$sha  Bolt-windows-x86_64.zip") {
    throw 'Windows package checksum mismatch.'
}
$version = (Select-String -LiteralPath "$root/Cargo.toml" -Pattern '^version = "([0-9][0-9a-zA-Z.+-]*)"$' |
    Select-Object -First 1).Matches.Groups[1].Value
if (-not $version) { throw 'Missing Cargo package version.' }
if ($StableRelease) {
    $signed = Join-Path $out "signed-$version"
    if (Test-Path -LiteralPath $signed) { throw "Refusing to overwrite $signed." }
    $cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$SigningThumbprint"
    if (-not $cert.HasPrivateKey -or $cert.NotAfter -le (Get-Date)) {
        throw 'An unexpired code signing certificate with a private key is required.'
    }
    $signTool = (Get-Command signtool.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    if ($signTool.Contains('$')) { throw 'Use a Windows SDK path without dollar signs.' }
}
function Assert-Signed([string]$Path) {
    & $signTool verify /pa /all /tw $Path
    if ($LASTEXITCODE) { throw "Signature verification failed for $Path." }
    $result = Microsoft.PowerShell.Security\Get-AuthenticodeSignature -LiteralPath $Path
    if ($result.Status -ne 'Valid' -or $result.SignatureType -ne 'Authenticode' -or
        $result.SignerCertificate.Thumbprint -ne $SigningThumbprint -or -not $result.TimeStamperCertificate) {
        throw "Missing or invalid embedded signature, publisher or timestamp on $Path."
    }
}
function Write-Checksum([string]$Path) {
    $digest = (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
    $name = Split-Path -Leaf $Path
    [IO.File]::WriteAllText("$Path.sha256", "$digest  $name`n", [Text.Encoding]::ASCII)
    Write-Output "Built $name $digest"
}
if ($InstallCompiler) {
    if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
        throw 'Automatic compiler installation is restricted to disposable GitHub-hosted runners.'
    }
    # SHA-256 checked against microsoft/winget-pkgs JRSoftware.InnoSetup 6.7.3.
    $setup = Join-Path $env:RUNNER_TEMP 'innosetup-6.7.3.exe'
    $tools = Join-Path $env:RUNNER_TEMP 'Bolt-InnoSetup-6.7.3'
    $url = 'https://github.com/jrsoftware/issrc/releases/download/is-6_7_3/innosetup-6.7.3.exe'
    Invoke-WebRequest -Uri $url -OutFile $setup
    $expected = '9c73c3bae7ed48d44112a0f48e66742c00090bdb5bef71d9d3c056c66e97b732'
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $setup).Hash -ne $expected) {
        throw 'Inno Setup compiler checksum mismatch.'
    }
    $switches = @('/CURRENTUSER','/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/SP-',('/DIR="{0}"' -f $tools))
    $install = Start-Process -FilePath $setup -ArgumentList $switches -Wait -PassThru
    if ($install.ExitCode -ne 0) { throw "Compiler installation failed with status $($install.ExitCode)." }
    $iscc = Join-Path $tools 'ISCC.exe'
} else {
    $iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (-not $iscc) {
        $iscc = Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'
        if (-not (Test-Path -LiteralPath $iscc)) {
            $iscc = Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'
        }
    }
}
if (-not (Test-Path -LiteralPath $iscc -PathType Leaf)) { throw 'Install Inno Setup 6.3 or later to build Bolt Setup.' }

$work = Join-Path $out ([guid]::NewGuid().ToString('N'))
try {
    Expand-Archive -LiteralPath $zip -DestinationPath $work
    $package = Join-Path $work 'Bolt'
    $executables = @('Bolt.exe', 'bolt-engine.exe', 'bolt-mcp.exe', 'bolt-mesh.exe')
    $required = @(
        'bolt-idmap', 'bolt.ico', 'engine/bolt', 'engine/alpine.tar.gz', 'engine/SHA256SUMS',
        'mesh/GO-LICENSE', 'mesh/README.md', 'mesh/internal/builtin/LICENSE',
        'mesh/docs/pairing.md', 'mesh/docs/sharding.md', 'mesh/docs/gpu.md'
    )
    foreach ($file in ($required + $executables)) {
        if (-not (Test-Path -LiteralPath (Join-Path $package $file) -PathType Leaf)) {
            throw "Missing $file from Windows package."
        }
    }
    if (Test-Path -LiteralPath (Join-Path $package 'Open Bolt Mesh.cmd')) {
        throw 'The Desktop bundle must not include a standalone Mesh launcher.'
    }
    if ($env:GITHUB_ACTIONS -eq 'true' -and $env:RUNNER_ENVIRONMENT -eq 'github-hosted') {
        # Exercise the extracted native helper from Qt before touching WSL.
        & python "$root/desktop/tests/test_mesh_windows.py" --package $package
        if ($LASTEXITCODE) { throw 'The Windows Mesh helper failed its Qt integration check.' }
    }
    $options = @('/Qp', "/DBoltVersion=$version", "/DPackage=$package", "/DBuildOutput=$work")
    if ($StableRelease) {
        $publish = New-Item -ItemType Directory -Path "$work/publish"
        # Sign one staging tree for both the ZIP and Setup. Inno must sign
        # its own temporary binaries and uninstaller during compilation.
        $signArgs = @('sign', '/fd', 'SHA256', '/sha1', $SigningThumbprint, '/tr', $TimestampUrl, '/td', 'SHA256')
        foreach ($binary in $executables) {
            $path = Join-Path $package $binary
            & $signTool @signArgs $path
            if ($LASTEXITCODE) { throw "Signing failed for $binary." }
            Assert-Signed $path
        }
        $options += '/DBoltSigned'
        $options += '/SBoltAuth=$q' + $signTool + '$q ' + ($signArgs -join ' ') + ' $f'
        $archive = Join-Path $publish.FullName (Split-Path -Leaf $zip)
        [IO.Compression.ZipFile]::CreateFromDirectory($package, $archive, [IO.Compression.CompressionLevel]::Optimal, $true)
        Write-Checksum $archive
    }
    & $iscc @options "$PSScriptRoot/Bolt.iss"
    if ($LASTEXITCODE) { throw "Inno Setup exited with $LASTEXITCODE." }
    $name = 'Bolt-windows-x86_64-Setup.exe'
    $exe = Join-Path $work $name
    if ($StableRelease) {
        Assert-Signed $exe
        Move-Item -LiteralPath $exe -Destination $publish.FullName
        Write-Checksum (Join-Path $publish.FullName $name)
        [IO.Directory]::Move($publish.FullName, $signed)
        Write-Output "Verified signed release files in $signed"
    } else {
        $dest = Join-Path $out $name
        Move-Item -LiteralPath $exe -Destination $dest -Force
        Write-Checksum $dest
    }
} finally {
    if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
}
