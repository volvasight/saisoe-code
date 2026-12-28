#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"
BUILD_TOOLS="$ANDROID_HOME/build-tools/35.0.0"
PLATFORM_JAR="$ANDROID_HOME/platforms/android-35/android.jar"

VERSION="$(python3 -c '
import re, pathlib
txt = pathlib.Path("Cargo.toml").read_text()
m = re.search(r"^version\s*=\s*\"([^\"]+)\"", txt, re.M)
if not m:
    raise SystemExit("version not found in Cargo.toml")
print(m.group(1))
')"

DEV_MODE=0
PKG_ID="id.volvasight.saisoecode"
APK_NAME="SaIsoECode-v${VERSION}-arm64.apk"
if [[ "${1:-}" == "--dev" ]]; then
  DEV_MODE=1
  PKG_ID="id.volvasight.saisoecode.dev"
  APK_NAME="SaIsoECode-v${VERSION}-dev-arm64.apk"
fi

echo "==> Building SaIsoE Code APK ($PKG_ID)"
bash "$ROOT/scripts/build-web.sh"
bash "$ROOT/scripts/build-rust-android.sh"

BUILD_DIR="$ROOT/build/apk"
rm -rf "$BUILD_DIR"
mkdir -p "$BUILD_DIR"/{compiled-res,gen,classes,dex,stage/lib/arm64-v8a,stage/assets/web} "$ROOT/dist" "$ROOT/keys"

# 1. Compile Android resources with aapt2
"$BUILD_TOOLS/aapt2" compile --dir "$ROOT/android/res" -o "$BUILD_DIR/compiled-res/res.zip"

# 2. Link resources + AndroidManifest.xml (support --dev package rename and distinct provider authority)
MANIFEST_PATH="$ROOT/android/AndroidManifest.xml"
AAPT_EXTRA=()
if [[ "$DEV_MODE" -eq 1 ]]; then
  MANIFEST_PATH="$BUILD_DIR/AndroidManifest.xml"
  sed "s/id\.volvasight\.saisoecode\.apkprovider/${PKG_ID}.apkprovider/g" "$ROOT/android/AndroidManifest.xml" > "$MANIFEST_PATH"
  AAPT_EXTRA+=(--rename-manifest-package "$PKG_ID")
fi

"$BUILD_TOOLS/aapt2" link \
  -I "$PLATFORM_JAR" \
  --manifest "$MANIFEST_PATH" \
  --java "$BUILD_DIR/gen" \
  "${AAPT_EXTRA[@]}" \
  -o "$BUILD_DIR/base.apk" \
  "$BUILD_DIR/compiled-res/res.zip"

# 3. Compile Java sources (including generated R.java)
JAVA_FILES=$(find "$ROOT/android/src" "$BUILD_DIR/gen" -name '*.java')
javac --release 11 -encoding UTF-8 -classpath "$PLATFORM_JAR" -d "$BUILD_DIR/classes" $JAVA_FILES

# 4. Dex bytecode targeting API 28+
CLASS_FILES=$(find "$BUILD_DIR/classes" -name '*.class')
"$BUILD_TOOLS/d8" --min-api 28 --lib "$PLATFORM_JAR" --output "$BUILD_DIR/dex" $CLASS_FILES

# 5. Stage DEX, ARM64 native ELF executables (named lib*.so for extractNativeLibs), and web assets
cp "$BUILD_DIR/base.apk" "$BUILD_DIR/unsigned.apk"
cp "$BUILD_DIR/dex/classes.dex" "$BUILD_DIR/stage/classes.dex"
cp "$ROOT/target/aarch64-linux-android/release/saisoe-daemon" "$BUILD_DIR/stage/lib/arm64-v8a/libsaisoe_daemon.so"
cp "$ROOT/target/aarch64-linux-android/release/saisoe-box" "$BUILD_DIR/stage/lib/arm64-v8a/libsaisoe_box.so"
cp "$ROOT/target/aarch64-linux-android/release/saisoe-ctl" "$BUILD_DIR/stage/lib/arm64-v8a/libsaisoe_ctl.so"
cp -r "$ROOT/web/dist/"* "$BUILD_DIR/stage/assets/web/"

# Add classes.dex and web assets compressed, and native .so stored uncompressed for page alignment.
(
  cd "$BUILD_DIR/stage"
  zip -q -u "$BUILD_DIR/unsigned.apk" classes.dex
  zip -q -r -u "$BUILD_DIR/unsigned.apk" assets/
  zip -q -0 -r -u "$BUILD_DIR/unsigned.apk" lib/
)

# 6. Page-align APK for Android 15/16 (16 KB compatible zipalign)
"$BUILD_TOOLS/zipalign" -p -f 4 "$BUILD_DIR/unsigned.apk" "$BUILD_DIR/aligned.apk"

# 7. Sign with CI-provided keystore env vars, or a local dev keystore whose
# random passwords live only in keys/dev-signing.env (never hardcoded).
KEYSTORE="${SAISOE_KEYSTORE:-$ROOT/keys/saisoe-dev.jks}"
KEY_ALIAS="${SAISOE_KEY_ALIAS:-saisoe-dev}"
KEYSTORE_PASS="${SAISOE_KEYSTORE_PASS:-}"
KEY_PASS="${SAISOE_KEY_PASS:-}"
if [[ -z "$KEYSTORE_PASS" || -z "$KEY_PASS" ]]; then
  DEV_ENV="$ROOT/keys/dev-signing.env"
  if [[ -f "$DEV_ENV" ]]; then
    # shellcheck disable=SC1090
    source "$DEV_ENV"
    KEYSTORE_PASS="${KEYSTORE_PASS:-$DEV_KEYSTORE_PASS}"
    KEY_PASS="${KEY_PASS:-$DEV_KEY_PASS}"
  else
    DEV_KEYSTORE_PASS="$(head -c 32 /dev/urandom | base64 | tr -d '\n')"
    DEV_KEY_PASS="$(head -c 32 /dev/urandom | base64 | tr -d '\n')"
    (umask 077; printf 'DEV_KEYSTORE_PASS=%q\nDEV_KEY_PASS=%q\n' "$DEV_KEYSTORE_PASS" "$DEV_KEY_PASS" > "$DEV_ENV")
    KEYSTORE_PASS="${KEYSTORE_PASS:-$DEV_KEYSTORE_PASS}"
    KEY_PASS="${KEY_PASS:-$DEV_KEY_PASS}"
  fi
fi
if [[ ! -f "$KEYSTORE" ]]; then
  if [[ "${SAISOE_REQUIRE_KEYSTORE:-0}" == "1" ]]; then
    echo "ERROR: Required signing keystore not found at $KEYSTORE. Configure SAISOE_KEYSTORE_BASE64 secret so in-place OTA updates remain compatible." >&2
    exit 1
  fi
  keytool -genkeypair -v \
    -keystore "$KEYSTORE" \
    -alias "$KEY_ALIAS" \
    -keyalg RSA -keysize 4096 -validity 10000 \
    -storepass "$KEYSTORE_PASS" -keypass "$KEY_PASS" \
    -dname "CN=SaIsoE Code Dev, O=SaIsoE Code, C=ID"
fi

OUT_APK="$ROOT/dist/$APK_NAME"
"$BUILD_TOOLS/apksigner" sign \
  --ks "$KEYSTORE" \
  --ks-key-alias "$KEY_ALIAS" \
  --ks-pass "pass:$KEYSTORE_PASS" \
  --key-pass "pass:$KEY_PASS" \
  --out "$OUT_APK" \
  "$BUILD_DIR/aligned.apk"

"$BUILD_TOOLS/apksigner" verify --verbose "$OUT_APK"
echo "==> Signed APK ready: $OUT_APK"
ls -lh "$OUT_APK"
sha256sum "$OUT_APK"
