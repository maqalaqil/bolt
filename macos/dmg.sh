#!/usr/bin/env bash
# Create a local drag-to-Applications image. This does not submit a build to Apple.
set -euo pipefail
app=${1:?Usage: bash macos/dmg.sh /absolute/path/Bolt.app /absolute/path/Bolt.dmg}
dest=${2:?Specify an unused disk image destination}
[[ $app = /*.app && -d $app && $dest = /*.dmg && ! -e $dest && ! -L $dest &&
   ! -e $dest.sha256 && ! -L $dest.sha256 ]] || { echo "Expected an app and unused absolute .dmg path." >&2; exit 2; }
codesign --verify --deep --strict "$app"
for asset in store.seed store-64.seed guest.img vmlinuz initramfs; do
    test -s "$app/Contents/Resources/$asset"
done
# Reject local build paths in the app and its Linux engine before distribution.
if LC_ALL=C grep -aFq -- "$HOME/" "$app/Contents/MacOS/Bolt" "$app/Contents/Resources/guest.img"; then
    echo "Found a local home directory in the Mac or guest executable. Rebuild with macos/package.sh." >&2
    exit 1
fi
work=$(mktemp -d)
mounted=false
cleanup() {
    if "$mounted"; then hdiutil detach "$work/mount" -quiet || return; fi
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir "$work/content" "$work/mount"
ditto "$app" "$work/content/Bolt.app"
ln -s /Applications "$work/content/Applications"
# Sparse guest images can expand when hdiutil copies them to HFS+. Size the
# volume from the apparent file lengths and reserve room for filesystem data.
size_kib=$(du -Aks "$work/content" | awk '{print $1}')
size_mib=$((size_kib / 1024 + 128))
if (( size_mib < 512 )); then size_mib=512; fi
# macOS sometimes reports "Resource busy" here while it indexes the new volume.
# Show the reason and try again. The finished image is checked in full below.
for attempt in 1 2 3; do
    rm -f "$work/Bolt.dmg"
    hdiutil create -size "${size_mib}m" -fs HFS+ -volname Bolt -srcfolder "$work/content" -format UDZO "$work/Bolt.dmg" && break
    [[ $attempt != 3 ]] || { echo 'hdiutil could not create the disk image.' >&2; exit 1; }
    sleep 5
done
hdiutil verify -quiet "$work/Bolt.dmg"
hdiutil attach -readonly -nobrowse -quiet -mountpoint "$work/mount" "$work/Bolt.dmg"
mounted=true
codesign --verify --deep --strict "$work/mount/Bolt.app"
test "$(readlink "$work/mount/Applications")" = /Applications
for program in Bolt BoltGuest bolt-mcp bolt-mesh bolt-import; do
    cmp "$app/Contents/MacOS/$program" "$work/mount/Bolt.app/Contents/MacOS/$program"
done
hdiutil detach "$work/mount" -quiet
mounted=false
mkdir -p "$(dirname "$dest")"
mv -n "$work/Bolt.dmg" "$dest"
test ! -e "$work/Bolt.dmg"
(cd "$(dirname "$dest")" && shasum -a 256 "$(basename "$dest")" > "$(basename "$dest").sha256")
echo "Created and verified $dest"
