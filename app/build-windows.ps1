# Builds Agent Relay for Windows x64 on a Windows computer (see app/README.md): a per-user
# NSIS installer (no administrator) with the relay command inside, at bin\relay.exe. Not
# code-signed: Windows SmartScreen asks once before it runs (README.md).
#
#   $env:RELAY_UPDATER_PUBKEY = '<public key>'
#   powershell -ExecutionPolicy Bypass -File app\build-windows.ps1 [-NoBundle] [<out-dir>]
#
# Writes into <out-dir> (default target\windows-release):
#   agent-relay_<version>_x64-setup.exe   the download for people and the updater's file,
#                                         NOT signed for the updater yet
#   build.json                            version, file, size, SHA-256
# The installer is signed for the updater on the build machine that holds the key
# (app/release.sh --windows <out-dir>), never here: the private key does not come to Windows.
#
# Needs Rust (x86_64-pc-windows-msvc), Visual Studio Build Tools with the Windows SDK, and
# Node (for the Tauri CLI, a build tool only). Tauri fetches NSIS itself on the first build.
# -NoBundle builds the app (target\release\agent-relay.exe) and relay.exe only.
param([switch]$NoBundle, [string]$Out)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$root = Split-Path $here -Parent
if (-not $Out) { $Out = Join-Path $root 'target\windows-release' }
if ($env:TAURI_SIGNING_PRIVATE_KEY) {
    throw 'TAURI_SIGNING_PRIVATE_KEY is set: the updater key stays on the build machine. Unset it; app/release.sh --windows signs there.'
}

$version = $null
$section = ''
foreach ($line in Get-Content (Join-Path $root 'Cargo.toml')) {
    if ($line -match '^\[(.+)\]') { $section = $Matches[1] }
    elseif ($section -eq 'workspace.package' -and $line -match '^version = "(.+)"') { $version = $Matches[1] }
}
if (-not $version) { throw 'No version in Cargo.toml [workspace.package]' }

# A native program; stop on failure (its stderr is progress, not an error).
function Invoke-Native([string]$exe, [string[]]$arguments) {
    $saved = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    & $exe @arguments
    $code = $LASTEXITCODE
    $ErrorActionPreference = $saved
    if ($code -ne 0) { throw "$exe $($arguments -join ' ') failed ($code)" }
}

Push-Location $here
try {
    if (-not (Test-Path 'node_modules\.bin\tauri.cmd')) { Invoke-Native 'npm.cmd' @('ci', '--no-audit', '--no-fund') }

    # The relay command, which the bundle carries as a resource (tauri.windows.conf.json).
    Invoke-Native 'cargo' @('build', '--release', '--locked', '-p', 'relay-core', '--bin', 'relay',
        '--manifest-path', (Join-Path $root 'Cargo.toml'))

    # The build's own settings, in a file: PowerShell 5 mangles quotes in a JSON argument.
    $config = @{ build = @{ beforeBuildCommand = '' }; bundle = @{ createUpdaterArtifacts = $false } }
    if ($env:RELAY_UPDATER_PUBKEY) {
        $config.plugins = @{ updater = @{ pubkey = $env:RELAY_UPDATER_PUBKEY; requireSignedVersion = $true } }
    } else {
        Write-Host 'RELAY_UPDATER_PUBKEY is not set: this build has no updater.'
    }
    $configFile = Join-Path $root 'target\windows-build.conf.json'
    New-Item -ItemType Directory -Force (Split-Path $configFile) | Out-Null
    [IO.File]::WriteAllText($configFile, ($config | ConvertTo-Json -Depth 5 -Compress))
    # --locked for the app too (the Tauri CLI passes what follows `--` to cargo).
    if ($NoBundle) {
        Invoke-Native 'node_modules\.bin\tauri.cmd' @('build', '--no-bundle', '--config', $configFile, '--', '--locked')
        return
    }
    Invoke-Native 'node_modules\.bin\tauri.cmd' @('build', '--bundles', 'nsis', '--config', $configFile, '--', '--locked')
} finally {
    Pop-Location
}

$setup = Join-Path $root "target\release\bundle\nsis\Agent Relay_${version}_x64-setup.exe"
if (-not (Test-Path $setup)) { throw "Missing $setup" }
New-Item -ItemType Directory -Force $Out | Out-Null
$name = "agent-relay_${version}_x64-setup.exe"
$dest = Join-Path $Out $name
Copy-Item -Force $setup $dest
Remove-Item -Force -ErrorAction SilentlyContinue "$dest.sig"
$size = (Get-Item $dest).Length
$sha = (Get-FileHash -Algorithm SHA256 $dest).Hash.ToLowerInvariant()
$build = [ordered]@{ version = $version; files = [ordered]@{ nsis = [ordered]@{ file = $name; size = $size; sha256 = $sha } } }
[IO.File]::WriteAllText((Join-Path $Out 'build.json'), ($build | ConvertTo-Json -Depth 5) + "`n")
Write-Host "$name  $size bytes"
Write-Host "Copy $Out to the signing machine and run: app/release.sh --windows <that copy> <releases-dir>"
