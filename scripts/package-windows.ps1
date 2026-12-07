[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') {
    throw 'Run this script on Windows to build the NSIS installer.'
}

$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).ProviderPath
$targetTriple = 'x86_64-pc-windows-msvc'
$targetDir = Join-Path $repoRoot 'target\public-nsis'
$configPath = Join-Path $repoRoot 'crates\quota-desktop\tauri.conf.json'
$tauriConfig = Get-Content -LiteralPath $configPath -Raw -Encoding UTF8 | ConvertFrom-Json
$nsisDir = Join-Path $targetDir "$targetTriple\release\bundle\nsis"
$installerName = '{0}_{1}_x64-setup.exe' -f $tauriConfig.productName, $tauriConfig.version
$installerPath = Join-Path $nsisDir $installerName

if (-not (Test-Path -LiteralPath (Join-Path $repoRoot 'ui\node_modules\.bin\tauri.cmd') -PathType Leaf)) {
    throw 'Install the UI dependencies from the repository root with npm.cmd --prefix ui ci.'
}

$npx = (Get-Command npx.cmd -CommandType Application | Select-Object -First 1).Source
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
const [, , sevenZip, installer, ...localPaths] = process.argv;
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
const requiredExecutables = ["ai-quota-desktop.exe", "ai-quota-cli.exe"];
if (!requiredExecutables.every(file => entries.includes(file))) {
  throw new Error("The installer must contain the desktop app and CLI.");
}
checkPaths("NSIS installer", fs.readFileSync(installer));
checkPaths("NSIS entry names", Buffer.from(entries.join("\n")));

for (const [index, entry] of entries.entries()) {
  const label = requiredExecutables.includes(entry) ? entry : "NSIS resource " + (index + 1);
  const bytes = runArchiveCommand(["e", "-so", "-spd", "--", installer, entry]);
  if (!bytes.length || (/\.(exe|dll)$/i.test(entry) && bytes.subarray(0, 2).toString() !== "MZ")) {
    throw new Error("Could not inspect " + label + ".");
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
    $env:CARGO_ENCODED_RUSTFLAGS = $remapFlags -join [char]31

    & $npx --prefix ui tauri build --target $targetTriple --bundles nsis --ci -- --locked
    if ($LASTEXITCODE -ne 0) {
        throw "NSIS build failed with exit code $LASTEXITCODE."
    }

    $installer = (Get-Item -LiteralPath $installerPath).FullName
    $inspectInstaller | & $node - $sevenZip $installer @localPaths
    if ($LASTEXITCODE -ne 0) {
        throw 'Installer path check failed. Rebuild and pass the check before publishing.'
    }

    Write-Output "Checked installer $installer"
}
finally {
    if ($buildLock) { $buildLock.Dispose() }
    $env:CARGO_TARGET_DIR = $previousTargetDir
    $env:CARGO_ENCODED_RUSTFLAGS = $previousRustFlags
    Pop-Location
}
