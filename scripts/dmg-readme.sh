#!/bin/bash
# Puts an installation guide into the Mac dmg, next to the app: the app is not signed, so a command
# must be run after dragging it to Applications.
# Usage: bash scripts/dmg-readme.sh <dmg made by Tauri> <app name> <finished dmg>
set -euo pipefail

SRC="$1"; NAME="$2"; OUT="$3"
FILE="READ ME FIRST - Olvass el.txt"
TMP="$(mktemp -d)"; MNT="$TMP/mnt"; mkdir "$MNT"
cleanup() { hdiutil detach "$MNT" -force -quiet 2>/dev/null || true; rm -rf "$TMP"; }
trap cleanup EXIT

# a writable copy with a little free space
hdiutil convert "$SRC" -format UDRW -o "$TMP/rw.dmg" -quiet
hdiutil resize -size "$(( $(stat -f %z "$TMP/rw.dmg") / 1048576 + 8 ))m" "$TMP/rw.dmg"
hdiutil attach "$TMP/rw.dmg" -nobrowse -noautoopen -mountpoint "$MNT" -quiet

# starts with a BOM: without it TextEdit may garble the accented letters
{
  printf '\xef\xbb\xbf'
  cat <<TXT
$NAME - Installation on Mac
(Magyarul lejjebb)

1. Drag "$NAME" onto the Applications folder.

2. Open Terminal (press Cmd+Space, type Terminal, press Enter), paste this line and press Enter:

xattr -cr "/Applications/$NAME.app"

3. Start the app from Applications.

Why is step 2 needed? The app is not signed with a paid Apple certificate, so macOS blocks it after
downloading, often saying that it is "damaged". It is not damaged: the command removes the
"downloaded from the internet" mark from this one app. Repeat it after every update.


----------------------------------------------------------------


$NAME - Telepítés Macre

1. Húzd a(z) "$NAME" ikont az Applications (Alkalmazások) mappára.

2. Nyisd meg a Terminált (Cmd+szóköz, írd be: Terminal, majd Enter), másold be ezt a sort, és nyomj Entert:

xattr -cr "/Applications/$NAME.app"

3. Indítsd el az appot az Alkalmazások közül.

Miért kell a 2. lépés? Az app nincs fizetős Apple-tanúsítvánnyal aláírva, ezért a macOS letöltés
után letiltja, gyakran azt írva, hogy "sérült". Nem sérült: a parancs erről az egy appról leveszi
az "internetről letöltött" jelölést. Minden frissítés után ismételd meg.
TXT
} > "$MNT/$FILE"

# ready-made window layout: smaller icons, so the guide is visible right away (on the GitHub runner
# Tauri does not arrange the window)
cp "$(dirname "$0")/dmg-layout.ds_store" "$MNT/.DS_Store"

# detaching sometimes reports busy at first
for i in 1 2 3 4 5; do
  hdiutil detach "$MNT" -quiet && break
  [ "$i" -lt 5 ] || { echo "the dmg could not be detached"; exit 1; }
  sleep 2
done
rm -f "$OUT"
hdiutil convert "$TMP/rw.dmg" -format UDZO -imagekey zlib-level=9 -o "$OUT" -quiet
echo "dmg: $OUT (+ $FILE)"
