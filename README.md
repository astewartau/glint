<img src="assets/glint.svg" width="96" align="right" alt="">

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
- The photo you're looking at always loads first, in full, and thumbnails wait
  for it. A spinner shows while it (or a thumbnail) is still loading.
- Canon CR3 files are read directly, touching only the small parts needed: the
  160 px thumbnail for the strip, and the full-size JPEG for the view.
- On network folders (NAS shares, rclone, sshfs, NFS), glint reads one image at
  a time, starts with each CR3's 1620 px preview before the full image, preloads
  only one photo either side, and thumbnails only what's on screen.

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
| Esc / Q | Quit (Esc closes the settings window first) |

Click a thumbnail to jump to it; scroll over the strip to browse it.
Right-click for a menu with **Open with** (the apps that handle this file's
type, such as darktable for RAW files, with every other image app under More
apps), fit, actual size, fullscreen, the strip and **Settings**.

## Settings

Right-click → Settings: zoom per wheel step, wheel direction, animation
snappiness, glide after a flick (and how far), background opacity, the photo
strip, enlarging small images, and wrapping around at the end of the folder.
They are saved in `~/.config/glint/settings.conf`.

## Building

Needs Rust, and the system libraries libjpeg-turbo, libheif, libraw and dav1d
(all in Arch's official repos).

```bash
cargo install --path . --root ~/.local
cp assets/glint.desktop ~/.local/share/applications/
install -Dm644 assets/glint.svg ~/.local/share/icons/hicolor/scalable/apps/glint.svg
```

`glint --check FILE...` decodes files without opening a window and prints how
long each took. `glint --apps FILE...` lists what Open with would offer. `GLINT_TIMING=1 glint FILE` prints the time to the first image.
