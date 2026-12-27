# CLI Reference, Manifest Schema, and Verification

## Installation Details

For `pdf render-pages`, install Poppler so `pdftoppm` is available on `PATH`. The Nix package wraps `document-packet` with `poppler-utils` automatically:

```sh
nix run github:conao3/rust-document-packet -- pdf describe-pdf --pdf-file contract.pdf
nix profile install github:conao3/rust-document-packet
```

You can also build from a local checkout with `cargo build --release`.

## Command Reference

```sh
document-packet pdf describe-pdf --pdf-file contract.pdf --page-geometry
document-packet manifest check-manifest --manifest-file document-packet.json
document-packet manifest apply-manifest --manifest-file document-packet.json
document-packet manifest verify-manifest --manifest-file document-packet.json
document-packet pdf render-pages --pdf-file out/contract-signed.pdf --output-dir pages --dpi 144
```

| Command | Subcommand | Parameters | Output keys |
| --- | --- | --- | --- |
| `pdf` | `describe-pdf` | `--pdf-file`, `--page-geometry` / `--no-page-geometry` (optional) | `PdfFile`, `Sha256`, `Bytes`, `PageCount`, `Pages[].{Page, WidthPoints, HeightPoints, Rotation, Geometry}` |
| `pdf` | `render-pages` | `--pdf-file`, `--output-dir`, `--prefix` (default `page`), `--dpi` (default `144`, range `72` to `600`), `--timeout-seconds` (optional, range `1` to `86400`) | `OutputDir`, `PageCount`, `Sha256`, `Pages[].{Page, ImageFile}` |
| `manifest` | `apply-manifest` | `--manifest-file` | `SourceFile`, `SourceSha256`, `OutputFile`, `OutputSha256`, `OutputBytes`, `PageCount`, `OperationCount`, `SourceShaPinned`, `OutputShaPinned`, `Warnings` |
| `manifest` | `verify-manifest` | `--manifest-file` | Same as `apply-manifest` |
| `manifest` | `check-manifest` | `--manifest-file` | Same as `apply-manifest` |
| `manifest` | `describe-schema` | None | JSON Schema (draft 2020-12) of manifest files |

### Page Geometry and Rendering

Pass `--page-geometry` to `describe-pdf` to include `Pages[].Geometry` (`--no-page-geometry` omits it). `MediaBox`, `CropBox`, and `VisibleBox` are `[left, bottom, right, top]` in unrotated PDF user space. `VisibleBox` is the intersection of the inherited `MediaBox` and `CropBox` (defaulting to `MediaBox` when `CropBox` is absent). `DisplayWidthPoints` and `DisplayHeightPoints` apply cropping, rotation, and `UserUnit` (default `1`), while `WidthPoints` and `HeightPoints` report unscaled `MediaBox` extents. Encrypted PDFs are rejected with exit code `254`.

`render-pages` runs `pdftoppm` into a temporary staging directory under `--output-dir` and moves `<prefix>-NNN.png` files into place only after a complete page set is produced (zero-padding expands automatically at 1000+ pages). It renders a private copy of the PDF and reports its digest as `Sha256`. With `--timeout-seconds`, it stops `pdftoppm` and exits with `254` on timeout.

`render-pages` records written files and digests in `<prefix>.manifest.json`. Subsequent renders with the same prefix remove unreplaced pages recorded in that manifest only if they are regular files with unchanged contents. An unrelated `<prefix>.manifest.json` causes the command to fail with `254` before rendering.

### Common Options and Exit Codes

- Global options `--output json|text|table` (default `json`), `--debug` / `--no-debug`, and `--version` can appear anywhere on the command line.
- Trailing `help` works at every level (`document-packet help`, `document-packet pdf help`, `document-packet pdf describe-pdf help`).
- Parameters use `--kebab-case`. A value starting with `file://` reads parameter text from that file path (up to 1 MiB, stripping a single trailing `\n` or `\r\n`). `file:///dev/stdin` reads from stdin once per invocation. Errors naming a path read from a `file://` parameter refer to the parameter file rather than its content.
- Errors go to stderr. With `--output json`, the last line of stderr is a JSON object with `Code` set to `Usage` (`252`), `Target` (`254`), or `Environment` (`255`).

| Exit code | Meaning |
| --- | --- |
| `0` | Success |
| `252` | Invalid command syntax or parameter values, including `file://` read errors, oversized parameter files, or duplicate stdin reads |
| `254` | Target PDF or manifest failure: unreadable or encrypted PDF, invalid manifest schema or bounds, unaccepted digital signatures, unusable image or font, digest/geometry/content/resource/pixel/size mismatch, output symlink or input alias, or `pdftoppm` error or timeout |
| `255` | Environment or unexpected I/O failure, such as an unwritable output directory or missing `pdftoppm` executable |

## Manifest Schema

Manifest keys use `snake_case`, and relative paths resolve from the manifest file's directory (max manifest size: 16 MiB). Unknown keys are rejected.

| Field | Required | Description |
| --- | --- | --- |
| `schema` | Yes | Manifest schema version, `1` or `2`; use `2` for new manifests |
| `source` | Yes | Source PDF path |
| `output` | Yes | Output PDF path; must be a regular file path distinct from `source`, the manifest, and all overlay images and fonts (symlinks are rejected) |
| `expected_source_sha256` | In schema `2` | 64-digit hexadecimal SHA-256 checked against `source` (case-insensitive) |
| `expected_output_sha256` | No | 64-digit hexadecimal SHA-256 checked against `output` (case-insensitive) |
| `expected_page_count` | No | Positive page count checked against `source` |
| `min_output_bytes` | No | Minimum allowed byte size of `output` |
| `max_output_bytes` | No | Maximum allowed byte size of `output` (must be `>= min_output_bytes`) |
| `allow_invalidating_signatures` | No | Set to `true` to accept a digitally signed `source`; rewriting invalidates existing signatures (default `false`) |
| `coordinate_space` | No | Schema `2` only: `user` (default) or `display` |
| `operations` | Yes | Non-empty array of `image` and `text` overlay operations |

Overlay coordinates are positive right and up, capped at magnitude `1000000`, and rounded to 4 decimal places. By default they use unrotated PDF user space; with `"coordinate_space": "display"`, they are points from the lower-left corner of the displayed page within `DisplayWidthPoints` and `DisplayHeightPoints`, keeping overlays upright on rotated pages:

- **`type: "image"`**: `page` (1-based), `path` (PNG or JPEG by header bytes, up to `16384x16384` and 128 MiB decoded), `x`, `y` (lower-left corner), `width`, `height`.
- **`type: "text"`**: `page` (1-based), `text` (non-empty single-line printable ASCII `0x20` to `0x7E` with built-in `Helvetica`), `x`, `y` (baseline start), optional `size` (default `10`). In schema `2`, optional `font` names a TrueType font file (up to 64 MiB) for Unicode text.

`Warnings` reports overlays outside `VisibleBox`, unbalanced graphics state operators in the original content, and invalidated signatures.

### Schema 1 vs Schema 2

Both schemas produce deterministic bytes for identical inputs so `expected_output_sha256` remains stable.

| Aspect | Schema `1` | Schema `2` |
| --- | --- | --- |
| Source digest | Optional | `expected_source_sha256` required |
| `Helvetica` text | Font program encoding | `WinAnsiEncoding` |
| Text state | Inherits page defaults | Black, inside its own `q` and `Q` |
| Unbalanced `q` and `Q` in original content | Overlays can be misplaced | Compensated |
| JPEG images | Stored as decoded RGB | Original JPEG data without metadata; CMYK/unusual JPEGs stored as decoded samples |
| Grayscale images | Stored as `DeviceRGB` | Stored as `DeviceGray` |
| EXIF orientation | Ignored | Applied |
| Repeated images | Stored once per operation | Stored once |
| `font` and `coordinate_space` | Rejected | Supported |

Schema `2` subsets embedded TrueType fonts to only the glyphs used by the manifest (first face of collections, default instance of variable fonts; direct character-to-glyph mapping without ligatures or RTL reordering).

## Verification Guarantees

`apply-manifest` writes to a temporary file in the destination directory and runs full verification before atomically replacing `output`. Both `apply-manifest` and `verify-manifest` confirm:

- `source` and `output` digests, page counts, and output byte bounds match manifest constraints.
- Every page retains its exact `MediaBox`, `CropBox`, `VisibleBox`, `Rotation`, `UserUnit`, and display dimensions.
- Original content streams and page `Resources` remain intact on overlaid and untouched pages.
- Appended overlay streams appear in manifest order with exact markers, and embedded images (`SMask` alpha bytes included) and fonts match the manifest files.

## Release

Maintainers publish releases from `master` via GitHub Actions OIDC Trusted Publishing:

```sh
gh workflow run release.yml --repo conao3/rust-document-packet --ref master -f version_bump=patch
```

Pass `minor` or `major` for larger version bumps.
