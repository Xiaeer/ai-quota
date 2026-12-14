#!/bin/bash
# Build the native host and its sibling CLI. Run with Bash on a Mac.
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
    echo "请在 macOS 上运行此脚本，需要 Xcode 和 Metal 工具链。" >&2
    exit 1
fi
case "$(uname -m)" in
    arm64) arch=arm64; target=aarch64-apple-darwin ;;
    x86_64) arch=x86_64; target=x86_64-apple-darwin ;;
    *) echo "不支持当前 Mac 的处理器架构。" >&2; exit 1 ;;
esac

cd "$(dirname "$0")/.."
root="$(pwd -P)"
for tool in cargo node xcrun sips iconutil plutil codesign hdiutil lipo; do
    command -v "$tool" >/dev/null || { echo "找不到 $tool" >&2; exit 1; }
done
xcrun --sdk macosx metal --version >/dev/null
if [[ ! -f ui/node_modules/vite/bin/vite.js ]]; then
    echo '请先运行 npm --prefix ui ci' >&2
    exit 1
fi

version="$(cargo metadata --format-version 1 --no-deps --locked |
    node -pe 'JSON.parse(require("fs").readFileSync(0)).packages.find(p => p.name === "quota-gpui").version')"
export MACOSX_DEPLOYMENT_TARGET=13.0
export CARGO_TARGET_DIR="$root/target/public-macos"
out="$CARGO_TARGET_DIR/$arch"
release="$CARGO_TARGET_DIR/$target/release"
mkdir -p "$out"
work="$(mktemp -d "$out/stage.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT

# Use Cargo's unit separator so spaces in checkout and home paths are safe.
flags=("--remap-path-prefix=$HOME=/home/builder"
       "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
       "--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup"
       "--remap-path-prefix=$root=/ai-quota")
export CARGO_ENCODED_RUSTFLAGS="$(IFS=$'\x1f'; printf '%s' "${flags[*]}")"

iconset="$work/AppIcon.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
    for scale in 1 2; do
        suffix=""
        if [[ $scale == 2 ]]; then suffix="@2x"; fi
        pixels=$((size * scale))
        sips -s format png -z "$pixels" "$pixels" crates/quota-desktop/icons/ai-quota.png \
            --out "$iconset/icon_${size}x${size}${suffix}.png" >/dev/null
    done
done
iconutil -c icns "$iconset" -o "$work/AppIcon.icns"

sign_identity="${MACOS_SIGN_IDENTITY:--}"
sign_flags=(--force --sign "$sign_identity")
if [[ "$sign_identity" != "-" ]]; then
    sign_flags+=(--options runtime --timestamp)
fi

runtime_shaders=0
build_binaries() {
    if [[ "$runtime_shaders" == 1 ]]; then
        set -- "$@" --features gpui/runtime_shaders
    fi
    cargo build --locked --release --target "$target" -p quota-gpui "$@"
}

build_edition() {
    local edition="$1"
    shift
    local disk="$work/$edition"
    local app="$disk/AI Quota.app"
    local bin="$app/Contents/MacOS"
    local image="AI Quota_${version}_${arch}_${edition}.dmg"
    build_binaries "$@"
    # GPUI embeds a metallib built with -gline-tables-only. rustc's remap
    # flags cannot rewrite paths recorded by the separate Metal compiler.
    # Only a host-only path finding is eligible for one source-shader retry.
    node scripts/check-macos-paths.mjs "$release" || {
        local status=$?
        if [[ "$status" != 2 || "$runtime_shaders" == 1 ]]; then
            return "$status"
        fi
        printf '将使用 GPUI 运行时着色器重建 %s，并重新检查路径。\n' "$edition" >&2
        runtime_shaders=1
        build_binaries "$@"
        node scripts/check-macos-paths.mjs "$release"
    }
    mkdir -p "$bin" "$app/Contents/Resources"
    cp "$release/ai-quota-gpui" "$release/ai-quota-cli" "$bin/"
    cp "$work/AppIcon.icns" "$app/Contents/Resources/"
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>ai-quota-gpui</string>
    <key>CFBundleIdentifier</key><string>dev.aiquota.desktop</string>
    <key>CFBundleName</key><string>AI Quota</string>
    <key>CFBundleDisplayName</key><string>AI Quota</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleIconFile</key><string>AppIcon.icns</string>
    <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
    plutil -lint "$app/Contents/Info.plist"
    codesign "${sign_flags[@]}" "$bin/ai-quota-cli"
    codesign "${sign_flags[@]}" "$app"
    codesign --verify --deep --strict "$app"
    lipo "$bin/ai-quota-cli" -verify_arch "$arch"
    lipo "$bin/ai-quota-gpui" -verify_arch "$arch"
    [[ "$("$bin/ai-quota-cli" --version)" == "ai-quota-cli $version" ]]
    node scripts/check-macos-paths.mjs "$bin"
    node - "$edition" "$bin" <<'NODE'
const fs = require("node:fs");
const path = require("node:path");
const [edition, bin] = process.argv.slice(2);
const full = edition === "full";
const web = fs.readFileSync("ui/dist/index.html");
const host = fs.readFileSync(path.join(bin, "ai-quota-gpui"));
if (host.includes(web) !== full || host.includes("AI Quota · 主面板") !== full ||
    !host.includes("ai-quota-popover-root") || !host.includes("ai-quota-pill-root")) {
  throw new Error("桌面组件校验失败 " + edition);
}
NODE

    if [[ "${AI_QUOTA_SMOKE:-0}" == 1 ]]; then
        node scripts/smoke-macos.mjs "$bin/ai-quota-gpui"
    fi
    ln -s /Applications "$disk/Applications"
    hdiutil create -quiet -volname "AI Quota $edition" -srcfolder "$disk" \
        -format UDZO "$work/$image"
    hdiutil verify "$work/$image"
    if [[ "$sign_identity" != "-" ]]; then
        codesign --timestamp --sign "$sign_identity" "$work/$image"
        codesign --verify "$work/$image"
    fi
    mv -f "$work/$image" "$out/$image"
    echo "已生成 $out/$image"
}

# Full prepares ui/dist for both package checks and builds the shared CLI.
# Build Lite separately so CLI features do not re-enable online pricing.
build_edition full -p quota-cli
build_edition lite --no-default-features
