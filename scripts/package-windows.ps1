[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') {
    throw 'Run this script on Windows to build the NSIS installer.'
}

$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).ProviderPath
$targetTriple = 'x86_64-pc-windows-msvc'
$targetDir = Join-Path $repoRoot 'target\public-nsis'
$releaseDir = Join-Path $targetDir "$targetTriple\release"
$nsisDir = Join-Path $releaseDir 'bundle\nsis'
$nsisScript = Join-Path $PSScriptRoot 'native-windows.nsi'

if (-not (Test-Path -LiteralPath (Join-Path $repoRoot 'ui\node_modules\vite\bin\vite.js') -PathType Leaf)) {
    throw 'Install the WebUI dependencies from the repository root with npm.cmd --prefix ui ci.'
}

$makeNsis = (Get-Command makensis.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
if (-not $makeNsis) {
    # Reuse NSIS from a previous Tauri build if there is no standalone installation.
    $candidates = @(
        "$env:ProgramFiles\NSIS\makensis.exe"
        "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
        Get-ChildItem -Path "$env:LOCALAPPDATA\tauri\NSIS-3.*\makensis.exe" -File -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | ForEach-Object { $_.FullName }
    )
    $makeNsis = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
}
if (-not $makeNsis) {
    throw 'Install NSIS 3 and add makensis.exe to PATH.'
}

$node = (Get-Command node.exe -CommandType Application | Select-Object -First 1).Source
$sevenZip = (Get-Command 7z.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
if (-not $sevenZip) {
    $sevenZip = Join-Path $env:ProgramFiles '7-Zip\7z.exe'
}
if (-not (Test-Path -LiteralPath $sevenZip -PathType Leaf)) {
    throw 'Install 7-Zip or add 7z.exe to PATH so the completed installer can be checked.'
}

$pathMappings = @(
    @{ From = $env:USERPROFILE; To = '/build-user' }
    @{ From = $repoRoot; To = '/workspace' }
    @{ From = $env:CARGO_HOME; To = '/cargo' }
    @{ From = $env:RUSTUP_HOME; To = '/rustup' }
) | Where-Object { $_.From }

# rustc matches path prefixes as text. Cargo uses ASCII 31 to delimit flags.
$remapFlags = foreach ($mapping in $pathMappings) {
    $windowsPath = $mapping.From.Replace('/', '\')
    $slashPath = $mapping.From.Replace('\', '/')
    "--remap-path-prefix=$windowsPath=$($mapping.To)"
    "--remap-path-prefix=$slashPath=$($mapping.To)"
}
$localPaths = $pathMappings | ForEach-Object { $_.From }

$inspectInstaller = @'
const fs = require("node:fs");
const { spawnSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const path = require("node:path");
const [, , sevenZip, installer, releaseDir, ...localPaths] = process.argv;
const normalizePath = value => value.replace(/[\\/]+/g, "/").toLowerCase();
const localRoots = localPaths.map(normalizePath);
const genericProfiles = new Set(["public", "default", "default user", "all users"]);

function checkPaths(label, bytes) {
  const decoded = [
    bytes.toString("utf8"),
    bytes.toString("utf16le"),
    bytes.subarray(1).toString("utf16le"),
  ];
  for (const value of decoded) {
    const text = normalizePath(value);
    const profiles = text.matchAll(/\b[a-z]:\/users\/([\p{L}\p{N} ._()@-]+)\//gu);
    if (localRoots.some(root => text.includes(root))) {
      throw new Error(label + " contains a local build path.");
    }
    for (const profile of profiles) {
      if (!genericProfiles.has(profile[1])) {
        throw new Error(label + " contains a Windows user profile path.");
      }
    }
  }
}

function runArchiveCommand(args) {
  const result = spawnSync(sevenZip, args, { windowsHide: true, maxBuffer: 128 * 1024 * 1024 });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error("7-Zip could not read the NSIS installer.");
  return result.stdout;
}

const listing = runArchiveCommand(["l", "-slt", "-sccUTF-8", "--", installer]).toString("utf8");
const contents = listing.split(/\r?\n----------\r?\n/)[1] ?? "";
const entries = [...contents.matchAll(/^Path = (.+)\r?$/gm)].map(match => match[1].trimEnd());
const app = "ai-quota-gpui.exe";
const cli = "ai-quota-cli.exe";
const icon = fs.readFileSync(path.join("crates", "quota-desktop", "icons", "icon.ico"));
const iconName = "ai-quota-" + createHash("sha256").update(icon).digest("hex").slice(0, 8) + ".ico";
const payload = entries.filter(entry => !entry.startsWith("$PLUGINSDIR\\"));
if (payload.length !== 4 || payload.filter(file => file === app).length !== 2
    || !payload.includes(cli) || !payload.includes(iconName)) {
  throw new Error("Unexpected installer payload: " + payload.join(", "));
}
if (entries.some(entry => /webview2|ai-quota-desktop/i.test(entry))) {
  throw new Error("Legacy desktop or WebView2 component in the installer.");
}
checkPaths("NSIS installer", fs.readFileSync(installer));
checkPaths("NSIS entry names", Buffer.from(entries.join("\n")));

// 7-Zip streams duplicate names in archive order. Only one of these
// executables is extracted by NSIS, always under the same installed name.
const hosts = runArchiveCommand(["e", "-so", "-spd", "--", installer, app]);
const webIndex = fs.readFileSync(path.join("ui", "dist", "index.html"));
let offset = 0;
for (const edition of ["lite", "full"]) {
  const expected = fs.readFileSync(path.join(releaseDir, edition === "lite" ? "lite" : "", app));
  const bytes = hosts.subarray(offset, offset + expected.length);
  if (!bytes.equals(expected)) throw new Error("Wrong packaged desktop executable for " + edition);
  offset += bytes.length;
  const full = edition === "full";
  if (bytes.includes(webIndex) !== full || bytes.includes("AI Quota \u00b7 \u4e3b\u9762\u677f") !== full
      || !bytes.includes("ai-quota-popover-root") || !bytes.includes("ai-quota-pill-root")) {
    throw new Error("Unexpected UI content in " + edition + " desktop executable.");
  }
  checkPaths(edition + " " + app, bytes);
  console.log("Verified " + edition + " desktop: " + bytes.length + " bytes.");
}
if (offset !== hosts.length) throw new Error("Unexpected trailing desktop payload.");

for (const [index, entry] of entries.entries()) {
  if (entry === app) continue;
  const label = entry === cli ? entry : "NSIS resource " + (index + 1);
  const bytes = runArchiveCommand(["e", "-so", "-spd", "--", installer, entry]);
  if (!bytes.length || (/\.(exe|dll)$/i.test(entry) && bytes.subarray(0, 2).toString() !== "MZ")) {
    throw new Error("Could not inspect " + label + ".");
  }
  if (entry === iconName && !bytes.equals(icon)) {
    throw new Error("Packaged shortcut icon differs from the app icon.");
  }
  if (entry === cli && !bytes.equals(fs.readFileSync(path.join(releaseDir, cli)))) {
    throw new Error("Packaged CLI differs from the release build.");
  }
  checkPaths(label, bytes);
}
console.log("Local path check passed for the installer and all " + entries.length + " packaged files.");
'@

$previousTargetDir = $env:CARGO_TARGET_DIR
$previousRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
$buildLock = $null
Push-Location -LiteralPath $repoRoot
try {
    New-Item -Path $targetDir -ItemType Directory -Force | Out-Null
    $lockPath = Join-Path $targetDir 'package-windows.lock'
    $buildLock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'Write', 'None')
    $env:CARGO_TARGET_DIR = $targetDir
    # Both installed executables must run without a separate MSVC redistributable.
    $env:CARGO_ENCODED_RUSTFLAGS = ($remapFlags + '-Ctarget-feature=+crt-static') -join [char]31

    $metadata = & cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the workspace version.' }
    $version = ($metadata.packages | Where-Object { $_.name -eq 'quota-gpui' }).version
    if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "Invalid installer version: $version" }
    $installerPath = Join-Path $nsisDir "AI Quota_${version}_x64-setup.exe"

    $packages = @('-p', 'quota-gpui', '-p', 'quota-cli')
    $dependencies = & cargo tree --locked --target $targetTriple @packages --edges normal --prefix none
    if ($LASTEXITCODE -ne 0) { throw 'Could not check native runtime dependencies.' }
    $legacy = $dependencies -match '^(quota-desktop|tauri|tauri-runtime\S*|wry|webview2\S*) v'
    if ($legacy) { throw "Unexpected desktop runtime dependencies: $legacy" }

    # Stage the light build first. Restore the default full executable at the
    # normal Cargo output path so the published build and shortcuts stay stable.
    $liteDir = Join-Path $releaseDir 'lite'
    New-Item -ItemType Directory -Path $liteDir -Force | Out-Null
    & cargo build --release --locked --target $targetTriple -p quota-gpui --no-default-features
    if ($LASTEXITCODE -ne 0) { throw "Light build failed with exit code $LASTEXITCODE." }
    Copy-Item -LiteralPath (Join-Path $releaseDir 'ai-quota-gpui.exe') -Destination $liteDir -Force
    & cargo build --release --locked --target $targetTriple @packages
    if ($LASTEXITCODE -ne 0) { throw "Native build failed with exit code $LASTEXITCODE." }

    $app = Get-Item -LiteralPath (Join-Path $releaseDir 'ai-quota-gpui.exe')
    $liteApp = Get-Item -LiteralPath (Join-Path $liteDir 'ai-quota-gpui.exe')
    if ($liteApp.VersionInfo.ProductVersion -ne $version) { throw "Expected light build version $version." }
    $cliVersion = & (Join-Path $releaseDir 'ai-quota-cli.exe') --version
    if ($LASTEXITCODE -ne 0 -or $app.VersionInfo.ProductVersion -ne $version -or $cliVersion -ne "ai-quota-cli $version") {
        throw "Expected the native app and CLI to both be version $version."
    }

    New-Item -Path $nsisDir -ItemType Directory -Force | Out-Null
    $icon = Join-Path $repoRoot 'crates\quota-desktop\icons\icon.ico'
    $iconId = (Get-FileHash -LiteralPath $icon -Algorithm SHA256).Hash.Substring(0, 8).ToLowerInvariant()
    $defines = @(
        "/DICON_ID=$iconId"
        "/DVERSION=$version"
        "/DRELEASE_DIR=$releaseDir"
        "/DINSTALLER=$installerPath"
        "/DFULL_APP_KB=$([Math]::Ceiling($app.Length / 1KB))"
        "/DLITE_APP_KB=$([Math]::Ceiling($liteApp.Length / 1KB))"
    )
    & $makeNsis /V2 /WX /INPUTCHARSET UTF8 @defines $nsisScript
    if ($LASTEXITCODE -ne 0) { throw "NSIS build failed with exit code $LASTEXITCODE." }

    $installer = (Get-Item -LiteralPath $installerPath).FullName
    $inspectInstaller | & $node - $sevenZip $installer $releaseDir @localPaths
    if ($LASTEXITCODE -ne 0) {
        throw 'Installer verification failed. Rebuild and pass the check before publishing.'
    }

    Write-Output "Checked installer $installer"
}
finally {
    if ($buildLock) { $buildLock.Dispose() }
    $env:CARGO_TARGET_DIR = $previousTargetDir
    $env:CARGO_ENCODED_RUSTFLAGS = $previousRustFlags
    Pop-Location
}
