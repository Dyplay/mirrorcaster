#!/bin/sh
# Makes every icon file in this folder from logo.png (1024x1024, transparent corners).
# Run on a Mac; it uses sips, iconutil and python3, which macOS brings along.
#
#   icon.png         256 px, edge to edge: the window icon on Windows and the picture
#                    on the idle screen
#   icon-macos.png   256 px with the margin macOS icons keep, for the Dock
#   icon.ico         the icon of mirrorcaster.exe
#   MirrorCaster.icns  the icon of MirrorCaster.app
set -eu
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

sips -z 256 256 logo.png --out icon.png >/dev/null

# macOS draws icons at about four fifths of their canvas; one that fills it looks
# oversized next to the others in the Dock.
sips -z 824 824 logo.png --out "$work/body.png" >/dev/null
sips --padToHeightWidth 1024 1024 "$work/body.png" --out "$work/padded.png" >/dev/null
sips -z 256 256 "$work/padded.png" --out icon-macos.png >/dev/null

set_dir="$work/MirrorCaster.iconset"
mkdir "$set_dir"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z $size $size "$work/padded.png" --out "$set_dir/icon_${size}x${size}.png" >/dev/null
    sips -z $double $double "$work/padded.png" --out "$set_dir/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o MirrorCaster.icns

for size in 16 24 32 48 64 256; do
    sips -z $size $size logo.png --out "$work/ico_$size.png" >/dev/null
done
python3 - "$work" <<'PY'
import struct, sys, zlib

def pixels(path):
    """The rows of an 8-bit RGBA PNG, top to bottom."""
    data = open(path, "rb").read()
    position, chunks, header = 8, b"", None
    while position < len(data):
        length, kind = struct.unpack(">I4s", data[position:position + 8])
        body = data[position + 8:position + 8 + length]
        if kind == b"IHDR":
            header = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            chunks += body
        position += 12 + length
    width, height, depth, colour, _, _, interlace = header
    assert (depth, colour, interlace) == (8, 6, 0), "expected plain 8-bit RGBA"
    raw, stride, rows, previous = zlib.decompress(chunks), width * 4, [], bytearray(width * 4)
    for y in range(height):
        kind = raw[y * (stride + 1)]
        row = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for x in range(stride):
            left = row[x - 4] if x >= 4 else 0
            up = previous[x]
            corner = previous[x - 4] if x >= 4 else 0
            if kind == 1:
                row[x] = (row[x] + left) & 255
            elif kind == 2:
                row[x] = (row[x] + up) & 255
            elif kind == 3:
                row[x] = (row[x] + (left + up) // 2) & 255
            elif kind == 4:
                guess = left + up - corner
                a, b, c = abs(guess - left), abs(guess - up), abs(guess - corner)
                row[x] = (row[x] + (left if a <= b and a <= c else up if b <= c else corner)) & 255
        rows.append(row)
        previous = row
    return width, height, rows

def bitmap(path):
    """An icon entry in the old bitmap form, which every resource compiler takes."""
    width, height, rows = pixels(path)
    out = struct.pack("<IiiHHIIiiII", 40, width, height * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    for row in reversed(rows):
        for x in range(0, len(row), 4):
            out += bytes((row[x + 2], row[x + 1], row[x], row[x + 3]))
    # The one-bit mask older programs look at; the alpha values above do the work.
    out += bytes(((width + 31) // 32 * 4) * height)
    return out

work = sys.argv[1]
entries = []
for size in (16, 24, 32, 48, 64, 256):
    path = f"{work}/ico_{size}.png"
    # 256 pixels are stored as a PNG, as Windows itself does; smaller ones as bitmaps.
    entries.append((size, open(path, "rb").read() if size == 256 else bitmap(path)))
out = struct.pack("<HHH", 0, 1, len(entries))
offset = 6 + 16 * len(entries)
for size, body in entries:
    out += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(body), offset)
    offset += len(body)
open("icon.ico", "wb").write(out + b"".join(body for _, body in entries))
PY
echo "icons written to $(pwd)"
