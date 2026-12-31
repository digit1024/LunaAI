#!/usr/bin/env bash
# Builds the phone app for Google Play (an .aab file). Uploads nothing.
set -euo pipefail

usage() {
    cat <<USAGE
Usage: PRIVACY_URL=https://... [REPORT_URL=https://...] $0 [--unsigned-check]

  PRIVACY_URL        Privacy policy, opened from Settings (docs/privacy.html)
  REPORT_URL         Optional: receives reports about AI content
                     (docs/report_api.md). Without it the app has no reporting.
  --unsigned-check   Try the build without an upload key. The result is signed
                     with the debug key or not at all: it can't be published.

The upload key comes from mobile_app/android/key.properties, see
key.properties.example. Don't upload a bundle made in any other way, such as
"flutter build appbundle": this script also sets the options for Google Play and
checks the manifest. Raise the build number in pubspec.yaml for every upload.
USAGE
}

fail() { echo "Error: $*" >&2; exit 1; }

check_only=false
case "${1:-}" in
    "") ;;
    --unsigned-check) check_only=true ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
android="$root/mobile_app/android"
app_id="io.github.digit1024.luna"

for name in PRIVACY_URL REPORT_URL; do
    value="${!name:-}"
    if [[ $name == REPORT_URL && -z "$value" ]]; then
        echo "Warning: REPORT_URL is not set, so users can't report AI content from the app; Google Play asks for that." >&2
        continue
    fi
    [[ "$value" =~ ^https://[^/[:space:]]+[^[:space:]]*$ ]] \
        || fail "$name must be an https:// address."
    if ! $check_only && [[ "$value" == *example.* || "$value" == *TODO* ]]; then
        fail "$name is still a placeholder: $value"
    fi
done

if ! $check_only; then
    [[ -f "$android/key.properties" ]] \
        || fail "mobile_app/android/key.properties is missing, see key.properties.example."
fi

java_bin="${JAVA_HOME:+$JAVA_HOME/bin/}"
for tool in flutter unzip python3 "${java_bin}jarsigner" "${java_bin}keytool"; do
    command -v "$tool" >/dev/null || fail "$tool was not found."
done

built="$root/mobile_app/build/app/outputs/bundle/release/app-release.aab"
check_result="$(dirname "$built")/luna-CHECK-ONLY-do-not-upload.aab"
rm -f "$built" "$check_result"
(
    cd "$root/mobile_app"
    flutter build appbundle --release --target lib/main.dart \
        --dart-define=WATCH_SYNC=false \
        --dart-define="PRIVACY_URL=$PRIVACY_URL" \
        --dart-define="REPORT_URL=${REPORT_URL:-}"
)
[[ -f "$built" ]] || fail "The build made no $built"

# The manifest is binary; its strings are readable.
manifest="$(unzip -p "$built" base/manifest/AndroidManifest.xml | tr -d '\0')"
[[ "$manifest" == *"$app_id"* ]] || fail "The application id is not $app_id."
[[ "$manifest" != *android.hardware.type.watch* ]] \
    || fail "The bundle is marked as a watch app: phones could not install it."
# Everything the app asks for and lets others open. Plugins add to it unasked;
# what is not wanted is removed in src/phone/AndroidManifest.xml.
# AssistActivity is the call for the phone's assistant, NotificationReader (which
# only Android can bind) the READ_ and the
# location permissions belong to phone control.
expected="exported activity com.linusu.flutter_web_auth_2.CallbackActivity android.intent.action.VIEW
exported activity com.luna.mobile.AssistActivity android.intent.action.ASSIST
exported activity com.luna.mobile.MainActivity android.intent.action.MAIN
exported service com.luna.mobile.NotificationReader android.service.notification.NotificationListenerService
exported receiver androidx.profileinstaller.ProfileInstallReceiver androidx.profileinstaller.action.INSTALL_PROFILE,androidx.profileinstaller.action.SKIP_FILE,androidx.profileinstaller.action.SAVE_PROFILE,androidx.profileinstaller.action.BENCHMARK_OPERATION
feature android.hardware.camera optional
feature android.hardware.camera.any optional
feature android.hardware.camera.autofocus optional
feature android.hardware.location optional
feature android.hardware.location.gps optional
feature android.hardware.location.network optional
permission $app_id.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION
permission android.permission.ACCESS_COARSE_LOCATION
permission android.permission.ACCESS_FINE_LOCATION
permission android.permission.ACCESS_NETWORK_STATE
permission android.permission.CAMERA
permission android.permission.FOREGROUND_SERVICE
permission android.permission.FOREGROUND_SERVICE_DATA_SYNC
permission android.permission.FOREGROUND_SERVICE_MICROPHONE
permission android.permission.INTERNET
permission android.permission.MODIFY_AUDIO_SETTINGS
permission android.permission.POST_NOTIFICATIONS
permission android.permission.READ_CALENDAR
permission android.permission.READ_CONTACTS
permission android.permission.RECORD_AUDIO
permission android.permission.VIBRATE
permission android.permission.WAKE_LOCK
permission com.android.alarm.permission.SET_ALARM"
found="$(python3 "$root/scripts/bundle_manifest.py" "$built")"
if ! difference="$(diff <(LC_ALL=C sort <<<"$expected") <(LC_ALL=C sort <<<"$found"))"; then
    echo "$difference" >&2
    fail "The manifest is not what was decided (< expected, > in the bundle)."
fi
# The scan of the pairing code must not bring in a library that reports to Google.
[[ "$manifest" != *com.google.mlkit* ]] || fail "The bundle contains ML Kit."

if $check_only; then
    mv "$built" "$check_result"
    echo "Check build finished: $check_result"
    echo "The signature was not checked. Do not upload this file."
    exit 0
fi

signature="$("${java_bin}jarsigner" -J-Duser.language=en -verify "$built" 2>&1 || true)"
[[ "$signature" == *"jar verified."* ]] || fail "The bundle is not signed."
certificate="$("${java_bin}keytool" -J-Duser.language=en -printcert -jarfile "$built")"
[[ "$certificate" == *"Owner:"* ]] || fail "Can't read the signing certificate."
[[ "$certificate" != *"CN=Android Debug"* ]] \
    || fail "The bundle is signed with the Android debug key."

echo "Ready to upload: $built"
grep -E "Owner:|SHA256:" <<<"$certificate"
