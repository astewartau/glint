# glint

A minimal image viewer for Linux that opens instantly: a translucent window,
smooth zoom and pan, the folder's photos in a strip along the bottom, and
almost any image format.

## Speed

- Decoding starts before the window exists, so the first photo is usually on
  screen 40–60 ms after launch.
- JPEGs, and the JPEG previews inside camera RAW files, are decoded by
  libjpeg-turbo at the size the screen needs. Full resolution loads only once
  you zoom in past it.
- The photos either side of the current one are loaded ahead, in the direction
  you are moving, so stepping through a folder doesn't wait.
- Thumbnails come from the shared freedesktop cache (`~/.cache/thumbnails`), so
  folders already opened in Dolphin fill the strip at once. New thumbnails are
  saved there too.

## Formats

JPEG, PNG, APNG, GIF, WebP, AVIF, HEIC/HEIF, JPEG XL, TIFF, BMP, ICO, TGA, DDS,
HDR, OpenEXR, QOI, PNM, farbfeld, SVG, and camera RAW through libraw (CR2, CR3,
NEF, ARW, DNG, RAF, ORF, RW2, PEF and more). EXIF orientation is honoured.
Animated images show their first frame.

## Keys and mouse

| | |
|---|---|
| → ↓ Space PgDn L J | Next image |
| ← ↑ Backspace PgUp H K | Previous image |
| Home / End | First / last image |
| Wheel, pinch, + / − | Zoom (around the pointer) |
| Drag | Pan (flick to glide) |
| Double-click | Toggle fit and 100% |
| 0 or Z / 1 | Fit / 100% |
| T | Show or hide the photo strip |
| F or F11 | Fullscreen |
| Esc / Q | Leave fullscreen, or quit |

Click a thumbnail to jump to it; scroll over the strip to browse it.

## Building

Needs Rust, and the system libraries libjpeg-turbo, libheif, libraw and dav1d
(all in Arch's official repos).

```bash
cargo install --path . --root ~/.local
cp assets/glint.desktop ~/.local/share/applications/
```

`glint --check FILE...` decodes files without opening a window and prints how
long each took. `GLINT_TIMING=1 glint FILE` prints the time to the first image.
