#!/usr/bin/env bash
# Package and submit only an explicitly Developer ID signed build.
set -euo pipefail
app=${1:?Usage: bash macos/notarize.sh /absolute/path/Bolt.app OUTPUT.zip}
dest=${2:?Specify an unused destination ZIP}
profile=${BOLT_NOTARY_PROFILE:?Set BOLT_NOTARY_PROFILE to a notarytool keychain profile}
[[ $app == /*.app && -d $app && $dest == *.zip && ! -e $dest && ! -L $dest ]] || {
    echo 'Use an existing absolute .app path and an unused .zip path.' >&2
    exit 2
}
codesign --verify --deep --strict "$app"
for executable in "$app" "$app/Contents/MacOS/BoltGuest"; do
    identity=$(codesign -dvv "$executable" 2>&1)
    grep -q '^Authority=Developer ID Application:' <<<"$identity" || {
        echo "A Developer ID Application signature is required on $executable" >&2
        exit 1
    }
    grep -q 'flags=.*runtime' <<<"$identity" || { echo 'Hardened runtime required.' >&2; exit 1; }
done
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
ditto -c -k --keepParent "$app" "$work/submission.zip"
xcrun notarytool submit "$work/submission.zip" --keychain-profile "$profile" --wait --output-format json > "$work/result.json"
cat "$work/result.json"
[[ $(plutil -extract status raw -o - "$work/result.json") == Accepted ]] || exit 1
xcrun stapler staple "$app"
xcrun stapler validate "$app"
spctl --assess --type execute --verbose=2 "$app"
ditto -c -k --keepParent "$app" "$dest"
shasum -a 256 "$dest"
