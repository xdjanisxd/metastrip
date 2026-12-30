# metastrip

A lightweight, fast, zero-dependency **TUI & CLI** bulk metadata inspector and cleaner written in Rust.

Inspect and strip privacy-sensitive metadata (GPS coordinates, camera serial numbers, author names, software history, embedded thumbnails/artwork, comments, and timestamps) from images, vectors, audio, video, PDFs, and office documents — completely offline, with no external tools (`exiftool`, `ffmpeg`, `qpdf`, etc.) required.

---

## Features

- **TUI-First Interactive Workflow:** Launch `metastrip` directly to browse directories, inspect metadata entries with a before/after diff preview, navigate both panes with Vim keys, and clean files selectively or in bulk.
- **Field-Level Selective Cleaning:** Preserve specific metadata keys while stripping everything else — toggle individual entries between `REMOVE (-)` and `KEEP (=)` with `Space` in the TUI Metadata Inspector, or pass repeatable `--keep <KEY>` flags in the CLI.
- **Scriptable CLI:** Headless `scan`, `inspect`, `clean`, and `verify` subcommands with `--json` output and CI/Git-hook-friendly exit codes.
- **Zero Runtime Dependencies:** Single native Rust binary. No `exiftool`, `ffmpeg`, Python, or system libraries required.
- **Lossless Processing:** Strips metadata segments/chunks/atoms without re-encoding image pixels, audio streams, or video frames (updating MP4 `stco`/`co64` and HEIF `iloc` offsets automatically).
- **Magic-Byte Detection:** Identifies file types from binary headers rather than trusting file extensions alone.
- **Privacy Risk Scoring:** Automatically categorizes findings into `HIGH`, `MEDIUM`, `LOW`, and `CLEAN`.
- **Safe-by-Default & Atomic Writes:** Defaults to writing cleaned copies into `./metastrip_clean/` without modifying originals. In-place overwrites require explicit confirmation (`m` in TUI or `--in-place` in CLI) and use atomic temp-file swaps (`write -> fsync -> rename`).
- **EXIF Orientation Preservation:** Keeps portrait/rotated JPEG photos upright by default (`Orient:Keep`) while removing all sensitive EXIF fields, with an option to strip everything (`Orient:Strip` / `--strip-orientation`).
- **PDF Incremental Update Detection:** Warns when a PDF contains multiple `%%EOF` markers indicating earlier revisions may still exist in raw bytes.

---

## Supported Formats

| Category         | Formats                | Inspected & Stripped Metadata                                                                                                                                                                         |
| :--------------- | :--------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Images**       | JPEG, PNG, WebP        | EXIF (GPS, camera/lens model, serial numbers, timestamps, thumbnails), XMP, IPTC (`APP13`), JPEG comments (`COM`), PNG `tEXt` / `iTXt` / `zTXt` / `tIME` / `eXIf` chunks, WebP `EXIF` / `XMP` chunks |
| **HEIF / AVIF**  | HEIC, AVIF             | ISOBMFF `meta` / `iinf` / `iloc` / `iref` `Exif` and `XMP` items (zeroes payload bytes in `mdat`/`idat` and preserves image item offsets)                                                             |
| **Vector**       | SVG                    | `<metadata>`, `rdf:RDF`, `dc:*`, Inkscape/Sodipodi (`inkscape:*`, `sodipodi:*`) elements & attributes, and XML comments                                                                               |
| **Audio**        | MP3, FLAC, OGG, WAV, M4A | ID3v1/v2, Vorbis Comments, APE, MP4 `ilst`, RIFF INFO tags, encoder software, comments, and embedded album artwork (`Picture`)                                                                      |
| **Video**        | MP4, MOV, M4V          | ISOBMFF `udta`, `meta`, `©xyz` (GPS), device/encoder atoms, `mvhd`/`tkhd`/`mdhd` timestamps, and XMP `uuid` boxes (streaming, memory-friendly, relocates `stco`/`co64` offsets)                       |
| **PDF**          | PDF                    | Trailer `/Info` dictionary (`/Author`, `/Creator`, `/Producer`, `/Title`, `/Subject`, `/Keywords`, dates, custom fields) and XMP `/Metadata` streams                                                  |
| **Office**       | DOCX, XLSX, PPTX       | `docProps/core.xml`, `docProps/app.xml`, `docProps/custom.xml`, and embedded `docProps/thumbnail.*`                                                                                                   |
| **OpenDocument** | ODT, ODS, ODP          | `meta.xml` and `Thumbnails/thumbnail.png` (preserves uncompressed `mimetype` per ODF spec)                                                                                                            |

---

## Requirements

- **Runtime:** None (standalone native binary).
- **Building from source:**
  - Linux (or macOS / Unix-like terminal)
  - [Rust toolchain](https://rustup.rs) (`rustc` & `cargo`, Rust 1.85+ recommended)

---

## Installation

### Option 1: Prebuilt Release Binaries (Recommended)

Download the latest release from [GitHub Releases](https://github.com/xdjanisxd/metastrip/releases/latest).

#### macOS (Apple Silicon / ARM64)

```bash
curl -LO https://github.com/xdjanisxd/metastrip/releases/download/v0.2.0/metastrip-v0.2.0-aarch64-apple-darwin.tar.gz
curl -LO https://github.com/xdjanisxd/metastrip/releases/download/v0.2.0/metastrip-v0.2.0-aarch64-apple-darwin.tar.gz.sha256
shasum -a 256 -c metastrip-v0.2.0-aarch64-apple-darwin.tar.gz.sha256
tar -xzf metastrip-v0.2.0-aarch64-apple-darwin.tar.gz
xattr -d com.apple.quarantine ./metastrip 2>/dev/null || true
sudo install -m 0755 ./metastrip /usr/local/bin/metastrip
```

#### Linux (`x86_64`)

```bash
curl -LO https://github.com/xdjanisxd/metastrip/releases/download/v0.2.0/metastrip-v0.2.0-x86_64-unknown-linux-gnu.tar.gz
curl -LO https://github.com/xdjanisxd/metastrip/releases/download/v0.2.0/metastrip-v0.2.0-x86_64-unknown-linux-gnu.tar.gz.sha256
sha256sum -c metastrip-v0.2.0-x86_64-unknown-linux-gnu.tar.gz.sha256
tar -xzf metastrip-v0.2.0-x86_64-unknown-linux-gnu.tar.gz
mkdir -p ~/.local/bin && install -m 0755 ./metastrip ~/.local/bin/metastrip
```

### Option 2: Linux Install Script (From Source)

```bash
git clone https://github.com/xdjanisxd/metastrip.git
cd metastrip

# Install for current user (~/.local/bin, no sudo required)
./install.sh
```

Additional script options:

```bash
./install.sh --system           # Install system-wide to /usr/local/bin (uses sudo)
./install.sh --prefix /opt/bin  # Install to a custom directory
./install.sh --no-build         # Skip cargo build if target/release/metastrip already exists
./install.sh --uninstall        # Remove the installed binary
```

### Option 3: Cargo

```bash
cargo install --path .
```

### Option 4: Manual Build

```bash
cargo build --release
# Binary will be at: ./target/release/metastrip
```

---

## Usage

### TUI Mode (Default)

Running `metastrip` without a subcommand opens the interactive terminal UI:

```bash
metastrip                  # Open current directory
metastrip ~/Pictures       # Open a specific directory or file
```

#### TUI Keybindings

| Key                                    | Action                                                            |
| :------------------------------------- | :---------------------------------------------------------------- |
| `h` / `l` or `←` / `→` or `Tab`        | Switch focus between **Scanned Files** and **Metadata Inspector** |
| `j` / `k` or `↑` / `↓`                 | Move selection (files or metadata rows in active pane)            |
| `g` / `G` or `Home` / `End`            | Jump to top / bottom of active pane                               |
| `PgUp` / `PgDn` or `Ctrl+u` / `Ctrl+d` | Page up / down in Metadata Inspector                              |
| `p`                                    | Change active directory or file path (supports `~`)               |
| `Space`                                | Mark/unmark file (in **Scanned Files**) or toggle `REMOVE (-)` / `KEEP (=)` per field (in **Metadata Inspector**) |
| `a`                                    | Toggle mark on all risky files in current view                    |
| `c`                                    | Clean marked files (or currently selected file) with confirmation |
| `m`                                    | Toggle clean mode (`SAFE COPY -> ./metastrip_clean` / `IN-PLACE`) |
| `o`                                    | Toggle EXIF Orientation handling (`Keep` / `Strip`)               |
| `f`                                    | Toggle risky-files-only filter                                    |
| `/`                                    | Live search filter by path, format, or risk level                 |
| `r`                                    | Rescan current path                                               |
| `Esc`                                  | Clear active filter / marks or close modal                        |
| `q` / `Ctrl+c`                         | Quit                                                              |

---

### CLI Mode

```bash
# Scan a directory and display a risk summary table
metastrip scan ./documents
metastrip scan ./documents --json

# Inspect all metadata entries in a single file
metastrip inspect ./photo.jpg
metastrip inspect ./report.pdf --json

# Clean files safely (writes cleaned copies to ./metastrip_clean/)
metastrip clean ./documents

# Clean into a custom output directory
metastrip clean ./documents --out-dir ./cleaned_docs

# Preview what would be removed without writing any files
metastrip clean ./documents --dry-run

# Selectively preserve specific metadata keys while stripping everything else
metastrip clean ./photos --keep EXIF:Make --keep JPEG:Comment

# Overwrite originals atomically in-place and strip EXIF Orientation too
metastrip clean ./documents --in-place --strip-orientation

# Verify no MEDIUM/HIGH risk metadata remains (exits with code 1 if leaks are found)
metastrip verify ./cleaned_docs
metastrip verify ./cleaned_docs --strict   # Also fail on LOW risk entries
```

Global flags available in all modes:

- `--include-hidden` — Include dotfiles and hidden directories when scanning.
- `--max-depth <N>` — Limit directory traversal depth.

---

## Privacy & Safety Design

- **Safe Copy by Default (No `.bak` Footguns):** Instead of leaving uncleaned `.bak` files next to cleaned outputs (which could accidentally be zipped or uploaded), `metastrip` writes cleaned files to a separate output directory (`./metastrip_clean/`) unless `--in-place` / `IN-PLACE` mode is explicitly chosen.
- **EXIF Orientation (`Keep` vs `Strip`):** Portrait photos taken on phones often store pixels horizontally and rely on a single EXIF `Orientation` tag (`1`–`8`). In `Keep` mode (default), all sensitive EXIF/XMP/IPTC/comment data is removed and only a minimal 26-byte `Orientation` tag is preserved when needed (values `2`–`8`). Use `Orient:Strip` (`o` / `--strip-orientation`) to remove 100% of EXIF data.
- **Post-Clean Verification:** Cleaned files are validated before/after atomic write to prevent corruption and verify that targeted metadata entries were removed.

---

## Development & Testing

Integration tests programmatically generate synthetic dirty JPEG, PNG, PDF (including PDF 1.5 Cross-Reference Streams and incremental updates), DOCX, ODT, MP3, FLAC, WAV, MP4/MOV (verifying `stco` chunk offset relocation), SVG, and HEIC/AVIF (verifying `iloc` image offset integrity) files in temporary directories and verify lossless cleaning, selective `--keep` preservation, and CLI exit codes:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

---

## License

MIT
