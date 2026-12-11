#!/usr/bin/env bash
# Regenerate the whole app icon set from one SVG.
#
#   ./scripts/make-icons.sh                       # src-tauri/icons/gemini-svg.svg
#   ./scripts/make-icons.sh path/to/art.svg       # something else
#   ./scripts/make-icons.sh --flat                # no macOS mask, edge-to-edge
#
# Writes into src-tauri/icons/: icon.icns, icon.ico, icon.png, the 32/64/128
# PNGs, the Square*Logo tiles and the android/ios sets — plus icon-master.png,
# the flat 1024 render kept as the source of record.
#
# Two renders, because the platforms want different geometry:
#
#   macOS  does NOT mask app icons (iOS does). A full-bleed square sits in the
#          Dock as a hard tile among rounded ones, so the artwork is inset to
#          Apple's grid — 824x824 with a ~185px corner radius, centred on a
#          1024 canvas with a transparent margin.
#   Windows tiles and taskbar icons are edge-to-edge, so icon.ico is rebuilt
#          from the flat render afterwards.
#
# Needs: rsvg-convert (brew install librsvg), python3 with Pillow, Tauri CLI.
set -euo pipefail
cd "$(dirname "$0")/.."

FLAT=0
SVG="src-tauri/icons/gemini-svg.svg"
for arg in "$@"; do
  case "$arg" in
    --flat) FLAT=1 ;;
    *) SVG="$arg" ;;
  esac
done

[[ -f "$SVG" ]] || { echo "no such file: $SVG" >&2; exit 1; }
command -v rsvg-convert >/dev/null || { echo "rsvg-convert missing — brew install librsvg" >&2; exit 1; }
python3 -c "import PIL" 2>/dev/null || { echo "Pillow missing — pip3 install Pillow" >&2; exit 1; }

ICONS="src-tauri/icons"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "Rendering ${SVG}…"

# The flat render: full-bleed, and the file to come back to if the art changes.
rsvg-convert -w 1024 -h 1024 "$SVG" -o "$WORK/flat.png"

# Keep the previous master rather than quietly destroying it.
if [[ -f "$ICONS/icon-master.png" ]] && ! cmp -s "$ICONS/icon-master.png" "$WORK/flat.png"; then
  mkdir -p "$ICONS/_previous"
  cp "$ICONS/icon-master.png" "$ICONS/_previous/icon-master.png"
  echo "  previous master kept at $ICONS/_previous/icon-master.png"
fi
cp "$WORK/flat.png" "$ICONS/icon-master.png"

if (( FLAT )); then
  cp "$WORK/flat.png" "$WORK/source.png"
  echo "  --flat: using the artwork edge-to-edge on every platform"
else
  rsvg-convert -w 824 -h 824 "$SVG" -o "$WORK/art.png"
  python3 - "$WORK" <<'PY'
import sys
from PIL import Image, ImageDraw
work = sys.argv[1]
S, BODY, R, PAD = 1024, 824, 185, 100   # Apple's macOS app-icon grid

art = Image.open(f"{work}/art.png").convert("RGBA")
# Drawn at 4x and downsampled: ImageDraw does not antialias, and a jagged
# corner is the one thing you cannot un-see on an app icon.
mask = Image.new("L", (BODY * 4, BODY * 4), 0)
ImageDraw.Draw(mask).rounded_rectangle([0, 0, BODY * 4 - 1, BODY * 4 - 1], radius=R * 4, fill=255)
art.putalpha(mask.resize((BODY, BODY), Image.LANCZOS))

out = Image.new("RGBA", (S, S), (0, 0, 0, 0))
out.paste(art, (PAD, PAD), art)
out.save(f"{work}/source.png")
PY
  echo "  macOS: inset to 824px with rounded corners on a transparent 1024 canvas"
fi

echo "Generating the icon set…"
(cd src-tauri && cargo tauri icon "$WORK/source.png" >/dev/null)

# Windows wants the tile filled, so icon.ico comes from the flat render.
python3 - "$WORK" "$ICONS" <<'PY'
import sys
from PIL import Image
work, icons = sys.argv[1], sys.argv[2]
flat = Image.open(f"{work}/flat.png").convert("RGBA")
sizes = [(s, s) for s in (16, 24, 32, 48, 64, 128, 256)]
flat.save(f"{icons}/icon.ico", format="ICO", sizes=sizes)
print("  icon.ico rebuilt full-bleed at", ", ".join(f"{w}" for w, _ in sizes))
PY

echo
echo "Done. Rebuild to see it:  ./scripts/build.sh"
