#!/usr/bin/env bash
# Packages ZenForge.app — a standalone, double-clickable macOS desktop bundle
# wrapping the built React UI + release zf-server inside a native WKWebView shell.
#
# Usage:
#   ./scripts/package-macos-app.sh [--skip-ui] [--skip-rust] [--install]
#
#   --skip-ui     reuse existing apps/desktop/dist (skip npm run build)
#   --skip-rust   reuse existing target/release/zf-server (skip cargo build)
#   --install     copy the finished bundle to /Applications/ZenForge.app
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

SKIP_UI=0
SKIP_RUST=0
INSTALL=0
for arg in "$@"; do
  case "$arg" in
    --skip-ui) SKIP_UI=1 ;;
    --skip-rust) SKIP_RUST=1 ;;
    --install) INSTALL=1 ;;
    -h|--help)
      sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "error: unknown argument '$arg'" >&2
      exit 2
      ;;
  esac
done

log() { printf '\033[1;32m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

command -v swiftc >/dev/null 2>&1 || die "swiftc not found (install Xcode Command Line Tools)"
command -v iconutil >/dev/null 2>&1 || die "iconutil not found (part of macOS)"
command -v codesign >/dev/null 2>&1 || die "codesign not found (part of macOS)"

# 1. Build the React desktop UI
if [ "$SKIP_UI" -eq 0 ]; then
  log "Building desktop UI (apps/desktop/dist)"
  [ -d apps/desktop/node_modules ] || die "apps/desktop/node_modules missing — run 'npm install' in apps/desktop first"
  (cd apps/desktop && npm run build) || die "desktop UI build failed"
else
  log "Skipping UI build (--skip-ui)"
fi
[ -f apps/desktop/dist/index.html ] || die "apps/desktop/dist/index.html not found — build the UI first or drop --skip-ui"

# 2. Build release zf-server
if [ "$SKIP_RUST" -eq 0 ]; then
  log "Building release zf-server (cargo --offline)"
  cargo build --offline --release --bin zf-server || die "zf-server release build failed"
else
  log "Skipping Rust build (--skip-rust)"
fi
[ -x target/release/zf-server ] || die "target/release/zf-server not found — build it first or drop --skip-rust"

BUNDLE="$ROOT/dist/ZenForge.app"
BUILD_TMP="$(mktemp -d "${TMPDIR:-/tmp}/zf-app-build.XXXXXX")"
trap 'rm -rf "$BUILD_TMP"' EXIT

# 3. Compile the native launcher
log "Compiling ZenForge launcher (swiftc -O)"
swiftc -O \
  apps/macos-shell/ZenForgeLauncher.swift \
  -o "$BUILD_TMP/ZenForge" \
  -framework Cocoa -framework WebKit -framework AVFoundation -framework Speech || die "Swift launcher compile failed"

# 4. Generate AppIcon.icns
log "Generating AppIcon.icns"
swiftc -O apps/macos-shell/make_icon.swift -o "$BUILD_TMP/make_icon" -framework AppKit \
  || die "icon generator compile failed"

# 4b. Compile the native ScreenCaptureKit helper
log "Compiling zf-screencap (swiftc -O)"
swiftc -O \
  apps/macos-shell/ScreenCapHelper.swift \
  -o "$BUILD_TMP/zf-screencap" \
  -framework ScreenCaptureKit -framework CoreMedia -framework CoreImage -framework CoreGraphics -framework AppKit \
  || die "zf-screencap compile failed"
"$BUILD_TMP/make_icon" "$BUILD_TMP/AppIcon.icns" || die "icon generation failed"

# 5. Assemble dist/ZenForge.app
log "Assembling dist/ZenForge.app"
rm -rf "$BUNDLE"
APP_CONTENTS="$BUNDLE/Contents"
mkdir -p "$APP_CONTENTS/MacOS" "$APP_CONTENTS/Resources/bin" "$APP_CONTENTS/Resources/ui" "$APP_CONTENTS/Resources/workers"

cp "$BUILD_TMP/ZenForge" "$APP_CONTENTS/MacOS/ZenForge"
chmod 755 "$APP_CONTENTS/MacOS/ZenForge"

cp target/release/zf-server "$APP_CONTENTS/Resources/bin/zf-server"
chmod 755 "$APP_CONTENTS/Resources/bin/zf-server"

cp "$BUILD_TMP/zf-screencap" "$APP_CONTENTS/Resources/bin/zf-screencap"
chmod 755 "$APP_CONTENTS/Resources/bin/zf-screencap"

# Managed local VLA worker: zf-server locates it at Resources/workers/vla-worker.
if [ -d workers/vla-worker ]; then
  log "Bundling workers/vla-worker (excluding __pycache__ and .venv)"
  rsync -a --delete \
    --exclude '__pycache__/' \
    --exclude '*.pyc' \
    --exclude '.venv/' \
    workers/vla-worker/ "$APP_CONTENTS/Resources/workers/vla-worker/"
else
  die "workers/vla-worker directory not found — cannot bundle the managed VLA worker"
fi

# Managed local VLM worker: zf-server locates it at Resources/workers/vlm-worker.
if [ -d workers/vlm-worker ]; then
  log "Bundling workers/vlm-worker (excluding __pycache__ and .venv)"
  rsync -a --delete \
    --exclude '__pycache__/' \
    --exclude '*.pyc' \
    --exclude '.venv/' \
    workers/vlm-worker/ "$APP_CONTENTS/Resources/workers/vlm-worker/"
else
  die "workers/vlm-worker directory not found — cannot bundle the managed VLM worker"
fi

# Managed local ASR worker: zf-server locates it at Resources/workers/asr-worker.
# Model weights are downloaded on demand, never bundled.
if [ -d workers/asr-worker ]; then
  log "Bundling workers/asr-worker (excluding __pycache__ and .venv)"
  rsync -a --delete \
    --exclude '__pycache__/' \
    --exclude '*.pyc' \
    --exclude '.venv/' \
    workers/asr-worker/ "$APP_CONTENTS/Resources/workers/asr-worker/"
else
  die "workers/asr-worker directory not found — cannot bundle the managed ASR worker"
fi

cp -R apps/desktop/dist/. "$APP_CONTENTS/Resources/ui/"
cp "$BUILD_TMP/AppIcon.icns" "$APP_CONTENTS/Resources/AppIcon.icns"
printf 'APPL????' > "$APP_CONTENTS/PkgInfo"

cat > "$APP_CONTENTS/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>ZenForge</string>
  <key>CFBundleExecutable</key>
  <string>ZenForge</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>com.zenforge.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>ZenForge</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
  <key>NSScreenCaptureUsageDescription</key>
  <string>ZenForge captures the screen so its desktop computer-use tools can see what you are working on.</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>ZenForge sends Apple Events to automate applications when its desktop computer-use tools are enabled.</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>ZenForge uses the microphone for on-device voice input.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>ZenForge transcribes your speech on-device so you can dictate prompts.</string>
</dict>
</plist>
PLIST

# Verify the plist parses
plutil -lint "$APP_CONTENTS/Info.plist" >/dev/null || die "Info.plist failed lint"

# 6. Code sign (prefer explicit env, then Developer ID, then local dev cert, else ad-hoc)
SIGN_ID="${ZENFORGE_SIGN_IDENTITY:-}"
if [ -z "$SIGN_ID" ]; then
  SIGN_ID="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application:[^"]*\)".*/\1/p' | head -n 1 || true)"
fi
if [ -z "$SIGN_ID" ]; then
  SIGN_ID="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(ZenForge Local Dev\)".*/\1/p' | head -n 1 || true)"
fi

if [ -n "$SIGN_ID" ]; then
  SIGN_ARGS=(--force --sign "$SIGN_ID")
  if [[ "$SIGN_ID" == Developer\ ID\ Application:* ]]; then
    SIGN_ARGS+=(--options runtime --timestamp)
  fi
  log "Signing dist/ZenForge.app with identity: $SIGN_ID"
  codesign "${SIGN_ARGS[@]}" "$APP_CONTENTS/Resources/bin/zf-server" || die "codesign zf-server failed"
  codesign "${SIGN_ARGS[@]}" "$APP_CONTENTS/Resources/bin/zf-screencap" || die "codesign zf-screencap failed"
  codesign "${SIGN_ARGS[@]}" "$APP_CONTENTS/MacOS/ZenForge" || die "codesign launcher failed"
  codesign "${SIGN_ARGS[@]}" "$BUNDLE" || die "codesign bundle failed"
else
  log "Ad-hoc signing dist/ZenForge.app (tip: run ./scripts/setup-local-signing-cert.sh so macOS TCC permissions persist across rebuilds)"
  codesign --force --sign - "$APP_CONTENTS/Resources/bin/zf-server" || die "codesign zf-server failed"
  codesign --force --sign - "$APP_CONTENTS/Resources/bin/zf-screencap" || die "codesign zf-screencap failed"
  codesign --force --sign - "$APP_CONTENTS/MacOS/ZenForge" || die "codesign launcher failed"
  codesign --force --sign - "$BUNDLE" || die "codesign failed"
fi
codesign --verify --deep --strict "$BUNDLE" || die "codesign verification failed"

# 7. Optional install into /Applications
if [ "$INSTALL" -eq 1 ]; then
  log "Installing to /Applications/ZenForge.app"
  rm -rf "/Applications/ZenForge.app"
  cp -R "$BUNDLE" "/Applications/ZenForge.app"
  codesign --verify --deep --strict "/Applications/ZenForge.app" || die "installed bundle failed verification"
  log "Installed: /Applications/ZenForge.app"
fi

log "Done: $BUNDLE"
du -sh "$BUNDLE" | awk '{print "    bundle size: " $1}'
