# avif-converter

Converts images to AVIF, shows what the encoder did to them, and keeps their
metadata. Still images only.

- Reads JPEG, PNG, WebP, BMP and AVIF. Exif, XMP, ICC profiles and rotation
  carry over.
- A terminal interface that shows each image as it encodes, or plain text and
  JSON for scripts.
- A window that compares an image with its AVIF: slider, flip, difference, and
  a map of where the quality is lost.
- [SSIMULACRA 2](https://github.com/cloudinary/ssimulacra2) scores.
- Splits big images into a grid, which phones with a size limit can open.
- Understands ComfyUI images: the workflow still loads from the AVIF, and photo
  managers get a description, camera and tags.

## Building

Needs Rust, `nasm`, `pkg-config` and libdav1d with its headers
(`libdav1d-devel` on Fedora, `libdav1d-dev` on Debian, `dav1d` on Arch).

```sh
cargo install --path .
```

`--no-default-features --features cli` leaves the window out.

On Fedora, `packaging/fedora/build-rpm.sh --install` builds an RPM from the last
commit and installs it, with completions and manual pages; `sudo dnf remove
avif-converter` takes it all out. It builds in `/mnt/ram` if there is one. There
is a `PKGBUILD` for Arch.

## Converting

```sh
avif-converter photo.png                 # photo.avif, beside it
avif-converter -q 85 -s 6 pictures/      # every image in a directory
avif-converter -o out/ --score *.jpg     # elsewhere, with a score for each
avif-converter --dry-run pictures/       # only say what would happen
avif-converter --view photo.png          # watch it encode in a window
```

Originals stay, and existing files are not written over. `--replace` deletes
each original once its AVIF is saved, and `--overwrite` allows writing over.

In a terminal this opens the interface; `--no-tui` prints text instead, and
`--json` one object per line:

```json
{"event":"done","source":"a.png","output":"/tmp/a.avif","original_size":633390,"encoded_size":98143,"seconds":0.16,"score":null}
```

`event` is `done`, `error` or `finished`, or `planned` with `--dry-run`. The
exit code is 1 if any file fails.

### Presets

Options used often can have a name, in `~/.config/avif-converter/config.toml`:

```toml
[presets.phone]
quality = 60
speed = 4
grid = "auto"
```

`avif-converter --preset phone photo.png` uses them; options typed as well win.
A preset takes `quality`, `speed`, `bit-depth`, `grid`, `name-type`,
`remove-alpha`, `threads` and `priority`.

## Other commands

| Command | |
| --- | --- |
| `compare ORIGINAL AVIF` | Compare the two in a window |
| `inspect FILE...` | Show how an AVIF is coded, its metadata and its ComfyUI settings |
| `watch DIR` | Convert new images as they appear |
| `retag PATH...` | Give AVIFs of older ComfyUI images current metadata, without re-encoding |
| `completions SHELL` | Print a completion script |
| `manpages DIR` | Write the manual pages |

`inspect --extract workflow image.avif > workflow.json` takes the workflow out
of a ComfyUI image; `prompt`, `exif`, `xmp` and `icc` work too. `--boxes` shows
the container's structure and `--json` is for scripts.

In the window, keys 1 to 4 pick the slider, flip, difference and error map;
Space flips, F fits. The error map colours each place by the score the image
would have if all of it were as damaged. It is our own reading of the metric,
not an official SSIMULACRA 2 visualisation.

## As a library

With `default-features = false` the crate is just the encoder and the ComfyUI
metadata. `python/` wraps it as a Python module, built with maturin.

## Licence

GPL-3.0-only. `vendor/rav1e` and `vendor/ssimulacra2` are modified copies under
BSD-2-Clause; parts of `src/encoders/avif` come from ravif and avif-serialize
(BSD-3-Clause, licences beside them).
