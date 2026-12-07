#!/usr/bin/env bash
# 在 macOS 上构建励联 LiLink（Rust + Slint）Universal 应用。
# 产出 gui-slint/dist/LiLink-mac-<ver>.zip（自动更新包，顶层为 LiLink.app）
# 以及 LiLink-<ver>-macOS-universal.zip（同名安装分发副本）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PROJECT="$ROOT/gui-slint"
DIST="$PROJECT/dist"
VERSION="${1:-$(sed -n 's/^version = "\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"/\1/p' "$PROJECT/Cargo.toml" | head -n1)}"

if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "版本号不正确：$VERSION" >&2
  exit 1
fi
if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "此脚本必须在 macOS 上运行。" >&2
  exit 1
fi
for tool in cargo lipo codesign iconutil sips plutil zip; do
  command -v "$tool" >/dev/null || { echo "缺少 macOS 构建工具：$tool" >&2; exit 1; }
done

# 自动更新器按 CARGO_PKG_VERSION 判断版本；发布时不允许静默漂移。
if ! grep -q "app-version: \"$VERSION\"" "$PROJECT/ui/app.slint"; then
  echo "ui/app.slint 的默认版本未同步为 $VERSION" >&2
  exit 1
fi

mkdir -p "$DIST"
WORK="$DIST/macos-build"
APP="$WORK/LiLink.app"
rm -rf "$WORK"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
cd "$PROJECT"
for ARCH in x86_64 aarch64; do
  TARGET="$ARCH-apple-darwin"
  echo "[1/5] 构建客户端 $TARGET ..."
  rustup target add "$TARGET"
  CARGO_TARGET_DIR="$PROJECT/target" \
    cargo build --release --bin lilink-slint --target "$TARGET"
done

lipo -create -output "$APP/Contents/MacOS/LiYouP2P" \
  "$PROJECT/target/x86_64-apple-darwin/release/lilink-slint" \
  "$PROJECT/target/aarch64-apple-darwin/release/lilink-slint"
chmod 755 "$APP/Contents/MacOS/LiYouP2P"

echo "[2/5] 构建通用连接内核 ..."
cd "$ROOT/agent-go"
for ARCH in amd64 arm64; do
  GOOS=darwin GOARCH="$ARCH" CGO_ENABLED=0 \
    go build -trimpath -ldflags '-s -w' -o "$WORK/agent-$ARCH" ./cmd/agent
done
lipo -create -output "$APP/Contents/MacOS/liyou-agent" \
  "$WORK/agent-amd64" "$WORK/agent-arm64"
chmod 755 "$APP/Contents/MacOS/liyou-agent"
rm -f "$WORK/agent-amd64" "$WORK/agent-arm64"

echo "[3/5] 生成应用信息和图标 ..."
sed "s/@VERSION@/$VERSION/g" "$PROJECT/macos/Info.plist.in" > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"

ICONSET="$WORK/AppIcon.iconset"
mkdir -p "$ICONSET"
SOURCE="$ROOT/gui-wails/build/appicon.png"
# 复用现有 512×512 原图，生成 macOS 所需的全部标准尺寸（含 1024 高清层）。
sips -z 16 16     "$SOURCE" --out "$ICONSET/icon_16x16.png" >/dev/null
sips -z 32 32     "$SOURCE" --out "$ICONSET/icon_16x16@2x.png" >/dev/null
sips -z 32 32     "$SOURCE" --out "$ICONSET/icon_32x32.png" >/dev/null
sips -z 64 64     "$SOURCE" --out "$ICONSET/icon_32x32@2x.png" >/dev/null
sips -z 128 128   "$SOURCE" --out "$ICONSET/icon_128x128.png" >/dev/null
sips -z 256 256   "$SOURCE" --out "$ICONSET/icon_128x128@2x.png" >/dev/null
sips -z 256 256   "$SOURCE" --out "$ICONSET/icon_256x256.png" >/dev/null
sips -z 512 512   "$SOURCE" --out "$ICONSET/icon_256x256@2x.png" >/dev/null
sips -z 512 512   "$SOURCE" --out "$ICONSET/icon_512x512.png" >/dev/null
sips -z 1024 1024 "$SOURCE" --out "$ICONSET/icon_512x512@2x.png" >/dev/null
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET"

echo "[4/5] 校验并签名 ..."
lipo -info "$APP/Contents/MacOS/LiYouP2P"
lipo -info "$APP/Contents/MacOS/liyou-agent"
# macOS 要求由内向外签名：先签连接内核，再签主程序，最后签整个应用。
for BIN in "$APP/Contents/MacOS/liyou-agent" "$APP/Contents/MacOS/LiYouP2P"; do
  lipo "$BIN" -verify_arch x86_64 arm64
  codesign --force --sign - --timestamp=none "$BIN"
done
codesign --force --sign - --timestamp=none "$APP"
codesign --verify --deep --strict "$APP"

echo "[5/5] 生成 zip ..."
ZIP="$DIST/LiLink-mac-$VERSION.zip"
rm -f "$ZIP"
# 保留 Unix 执行权限和符号链接；更新器会解压并校验这些权限。
cd "$WORK"
zip -qry "$ZIP" LiLink.app
cp "$ZIP" "$DIST/LiLink-$VERSION-macOS-universal.zip"
SHA256="$(shasum -a 256 "$ZIP" | awk '{print $1}')"
echo "[OK] $ZIP"
echo "SHA256 $SHA256"
unzip -l "$ZIP" | grep -E 'LiLink.app/Contents/(MacOS/|Info.plist|Resources/AppIcon.icns)' | head -20
