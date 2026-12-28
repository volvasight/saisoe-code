#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
REPO=""
BASE_URL=""
NOTES="SaIsoE Code OTA release"
SKIP_APK=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo)
      REPO="${2:-}"
      shift 2
      ;;
    --base-url)
      BASE_URL="${2:-}"
      shift 2
      ;;
    --notes)
      NOTES="${2:-}"
      shift 2
      ;;
    --skip-apk)
      SKIP_APK=1
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

VERSION="$(python3 -c '
import re, pathlib
txt = pathlib.Path("Cargo.toml").read_text()
m = re.search(r"^version\s*=\s*\"([^\"]+)\"", txt, re.M)
if not m:
    raise SystemExit("version not found in Cargo.toml")
print(m.group(1))
')"

VERSION_CODE="$(python3 -c '
import re, pathlib
txt = pathlib.Path("android/AndroidManifest.xml").read_text()
m = re.search(r"android:versionCode=\"([0-9]+)\"", txt)
if not m:
    raise SystemExit("versionCode not found in AndroidManifest.xml")
print(m.group(1))
')"

mkdir -p "$ROOT/dist"

if [[ "$SKIP_APK" -eq 0 ]]; then
  bash "$ROOT/scripts/build-apk.sh"
else
  bash "$ROOT/scripts/build-web.sh"
fi

WEB_ARCHIVE="saisoe-web-v${VERSION}.tar.gz"
WEB_ARCHIVE_PATH="$ROOT/dist/$WEB_ARCHIVE"
tar -czf "$WEB_ARCHIVE_PATH" -C "$ROOT/web/dist" .

APK_NAME="SaIsoECode-v${VERSION}-arm64.apk"
APK_PATH="$ROOT/dist/$APK_NAME"

if [[ -n "$BASE_URL" ]]; then
  URL_PREFIX="${BASE_URL%/}/"
elif [[ -n "$REPO" ]]; then
  URL_PREFIX="https://github.com/${REPO}/releases/download/v${VERSION}/"
else
  URL_PREFIX=""
fi

MANIFEST_PATH="$ROOT/dist/manifest.json"
python3 - "$VERSION" "$VERSION_CODE" "$NOTES" "$URL_PREFIX" "$WEB_ARCHIVE" "$WEB_ARCHIVE_PATH" "$APK_NAME" "$APK_PATH" "$SKIP_APK" "$MANIFEST_PATH" <<'PY'
import datetime, hashlib, json, pathlib, sys

version, ver_code, notes, url_prefix, web_name, web_path, apk_name, apk_path, skip_apk, out_path = sys.argv[1:]

def sha256_and_size(p: pathlib.Path):
    h = hashlib.sha256()
    size = 0
    with p.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
            size += len(chunk)
    return h.hexdigest(), size

web_sha, web_size = sha256_and_size(pathlib.Path(web_path))

manifest = {
    "schema_version": 1,
    "published_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "notes": notes,
    "web": {
        "version": version,
        "bundle_url": f"{url_prefix}{web_name}",
        "bundle_sha256": web_sha,
        "bundle_size": web_size,
        "min_app_version": version if skip_apk == "0" else "1.2.0",
    },
}

if skip_apk == "0":
    ap = pathlib.Path(apk_path)
    if not ap.is_file():
        raise SystemExit(f"Expected APK missing: {ap}")
    apk_sha, apk_size = sha256_and_size(ap)
    manifest["app"] = {
        "version": version,
        "version_code": int(ver_code),
        "apk_url": f"{url_prefix}{apk_name}",
        "apk_sha256": apk_sha,
        "apk_size": apk_size,
    }

pathlib.Path(out_path).write_text(json.dumps(manifest, indent=2) + "\n")
print(f"==> OTA manifest ready: {out_path}")
print(json.dumps(manifest, indent=2))
PY

ls -lh "$WEB_ARCHIVE_PATH" "$MANIFEST_PATH"
if [[ "$SKIP_APK" -eq 0 ]]; then
  ls -lh "$APK_PATH"
fi
