<p align="center">
  <img src="docs/assets/banner.png" alt="document-packet: reproducible PDF inspection, overlays, rendering and verification via JSON manifests" width="880">
</p>

<p align="center"><strong>Overlay images and text on a PDF from a JSON manifest, then verify the output</strong></p>

<p align="center">
  <a href="https://crates.io/crates/document-packet"><img src="https://img.shields.io/crates/v/document-packet" alt="crates.io"></a>
  <a href="https://github.com/conao3/rust-document-packet/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-document-packet/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-document-packet" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-2024_edition-orange?logo=rust" alt="Rust 2024 edition"></a>
  <a href="https://github.com/conao3/rust-document-packet/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-document-packet?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#install">Install</a> |
  <a href="#commands">Commands</a> |
  <a href="#manifest">Manifest</a> |
  <a href="#development">Development</a>
</p>

# document-packet

Stamping a signature image or date onto a PDF in an automated workflow often relies on manual GUI edits or ad-hoc scripts that risk overwriting the original file, placing overlays in the wrong coordinate space, or leaving no audit trail of what changed. The name `document-packet` refers to bundling a source PDF, a declarative JSON overlay manifest, and deterministic verification checks into one reproducible unit.

Apply a manifest and verify the resulting PDF in one command:

```sh
document-packet manifest apply-manifest --manifest-file document-packet.json
```

**Before** (`document-packet.json` alongside an untouched `contract.pdf` and `signature.png`):

```json
{
  "schema": 1,
  "source": "contract.pdf",
  "output": "out/contract-signed.pdf",
  "expected_source_sha256": "cff899c7023c7cbc93399c55d6c756e115769e058c85c4580d1a80e1a0a36ff4",
  "expected_page_count": 1,
  "operations": [
    {
      "type": "image",
      "page": 1,
      "path": "signature.png",
      "x": 100,
      "y": 200,
      "width": 120,
      "height": 60
    },
    {
      "type": "text",
      "page": 1,
      "text": "Date: 2026/08/28",
      "x": 100,
      "y": 180,
      "size": 9
    }
  ]
}
```

**After** (`out/contract-signed.pdf` is verified in staging before atomic write, `contract.pdf` remains byte-identical, and `document-packet` reports the verified digests):

```json
{
  "SourceFile": "contract.pdf",
  "SourceSha256": "cff899c7023c7cbc93399c55d6c756e115769e058c85c4580d1a80e1a0a36ff4",
  "OutputFile": "out/contract-signed.pdf",
  "OutputSha256": "2b993e119cd67a990aacd4091d7e381a5d54a82c7f4279d671167db4c14b84e5",
  "OutputBytes": 1334,
  "PageCount": 1,
  "OperationCount": 2,
  "SourceShaPinned": true,
  "OutputShaPinned": false,
  "Warnings": []
}
```

## Install

`document-packet` supports Unix systems (Linux and macOS); other targets fail to compile. Building from source requires Rust 1.89 or later.

```sh
cargo install document-packet
```

For `pdf render-pages`, install Poppler so `pdftoppm` is available on `PATH`. The Nix package wraps `document-packet` with `poppler-utils` automatically:

```sh
nix run github:conao3/rust-document-packet -- pdf describe-pdf --pdf-file contract.pdf
nix profile install github:conao3/rust-document-packet
```

You can also build from a local checkout with `cargo build --release`.

## Commands

All commands follow the AWS CLI layout `document-packet [global options] <command> <subcommand> [--parameter value ...]`.

```sh
document-packet pdf describe-pdf --pdf-file contract.pdf --page-geometry
document-packet manifest check-manifest --manifest-file document-packet.json
document-packet manifest apply-manifest --manifest-file document-packet.json
document-packet manifest verify-manifest --manifest-file document-packet.json
document-packet pdf render-pages --pdf-file out/contract-signed.pdf --output-dir pages --dpi 144
```

| Command | Subcommand | Parameters | Output keys |
|---|---|---|---|
| `pdf` | `describe-pdf` | `--pdf-file`, `--page-geometry` / `--no-page-geometry` (optional) | `PdfFile`, `Sha256`, `Bytes`, `PageCount`, `Pages[].{Page, WidthPoints, HeightPoints, Rotation, Geometry}` |
| `pdf` | `render-pages` | `--pdf-file`, `--output-dir`, `--prefix` (default `page`), `--dpi` (default `144`, range `72` to `600`), `--timeout-seconds` (optional, range `1` to `86400`) | `OutputDir`, `PageCount`, `Sha256`, `Pages[].{Page, ImageFile}` |
| `manifest` | `apply-manifest` | `--manifest-file` | `SourceFile`, `SourceSha256`, `OutputFile`, `OutputSha256`, `OutputBytes`, `PageCount`, `OperationCount`, `SourceShaPinned`, `OutputShaPinned`, `Warnings` |
| `manifest` | `verify-manifest` | `--manifest-file` | Same as `apply-manifest` |
| `manifest` | `check-manifest` | `--manifest-file` | Same as `apply-manifest` |
| `manifest` | `describe-schema` | None | JSON Schema (draft 2020-12) of manifest files |

`check-manifest` is a dry run: it builds and verifies the output in memory and reports the digest that `apply-manifest` would produce, without writing any file.

### Page geometry and rendering

Pass `--page-geometry` to `describe-pdf` to include `Pages[].Geometry` (`--no-page-geometry` omits it). `MediaBox`, `CropBox`, and `VisibleBox` are `[left, bottom, right, top]` in unrotated PDF user space. `VisibleBox` is the intersection of the inherited `MediaBox` and `CropBox` (when `CropBox` is absent, it defaults to `MediaBox`). `DisplayWidthPoints` and `DisplayHeightPoints` apply cropping, rotation, and `UserUnit` (default `1`), while `WidthPoints` and `HeightPoints` report unscaled `MediaBox` extents. Encrypted PDFs are rejected with exit code `254`.

`render-pages` runs Poppler (`pdftoppm`) into a temporary staging directory under `--output-dir` and moves `<prefix>-NNN.png` files into place only after a complete page set is produced (zero-padding expands automatically to four or more digits at 1000+ pages). It renders a private copy of the PDF, whose digest it reports as `Sha256`. With `--timeout-seconds`, it stops `pdftoppm` and exits with `254` when rendering takes longer.

`render-pages` records the files it wrote and their digests in `<prefix>.manifest.json`. The next render with the same prefix removes the recorded pages that it did not replace, as long as they are regular files with unchanged contents. Every other file is left untouched, and an unrelated file named `<prefix>.manifest.json` makes the command fail with `254` before rendering.

### Common options and exit codes

- Global options `--output json|text|table` (default `json`), `--debug` / `--no-debug`, and `--version` can appear anywhere on the command line.
- Run `document-packet help`, `document-packet pdf help`, or `document-packet pdf describe-pdf help` for help at any level.
- Every parameter uses `--kebab-case`. A parameter value starting with `file://` reads the parameter text from that file path (up to 1 MiB, stripping a single trailing `\n` or `\r\n`), rather than passing a URL to the PDF reader. For example, `--pdf-file file://target-path.txt` reads the path string stored inside `target-path.txt`. `file:///dev/stdin` reads from the inherited stdin descriptor once per invocation.
- Errors that concern a path read from a `file://` parameter name the parameter file instead of its content.
- JSON output keys use `PascalCase`, so individual fields can be queried directly with `jq` (for example, `document-packet pdf describe-pdf --pdf-file contract.pdf | jq -r .Sha256`).

- Errors go to stderr. With `--output json`, the last line of stderr is a JSON object; with `text` and `table`, it is `error: <message>`. `Code` is `Usage` (`252`), `Target` (`254`), or `Environment` (`255`).

```json
{"Error":{"Code":"Target","ExitCode":254,"Message":"missing.pdf: No such file or directory (os error 2)"}}
```

| Exit code | Meaning |
|---|---|
| `0` | Success |
| `252` | Invalid command syntax or parameter values, including `file://` parameter read errors, oversized parameter files, or duplicate stdin parameter reads |
| `254` | Target PDF or manifest failure: unreadable or encrypted PDF, invalid manifest schema or bounds, unaccepted digital signatures, unusable image or font, digest/geometry/content/resource/pixel/size mismatch, output symlink or input alias, or `pdftoppm` error or timeout |
| `255` | Environment or unexpected I/O failure, such as an unwritable output directory or missing `pdftoppm` executable |

## Manifest

Manifest keys use `snake_case`, and relative paths inside a manifest resolve from the directory containing the manifest file (maximum manifest file size: 16 MiB). Unknown keys are rejected. Pass the output of `manifest describe-schema` to an editor or validator to check manifests while writing them.

| Field | Required | Description |
|---|---|---|
| `schema` | Yes | Manifest schema version, `1` or `2`; use `2` for new manifests |
| `source` | Yes | Source PDF path |
| `output` | Yes | Output PDF path; must be a regular file path distinct from `source`, the manifest, and all overlay images and fonts (symlinks are rejected) |
| `expected_source_sha256` | In schema `2` | 64-digit hexadecimal SHA-256 checked against `source` (case-insensitive) |
| `expected_output_sha256` | No | 64-digit hexadecimal SHA-256 checked against `output` (case-insensitive) |
| `expected_page_count` | No | Positive page count checked against `source` |
| `min_output_bytes` | No | Minimum allowed byte size of `output` |
| `max_output_bytes` | No | Maximum allowed byte size of `output` (must be `>= min_output_bytes`) |
| `allow_invalidating_signatures` | No | Set to `true` to accept a digitally signed `source`. The output is a full rewrite, so existing signatures are invalid in it (default `false`, which rejects signed sources) |
| `coordinate_space` | No | Schema `2` only: `user` (default) or `display` |
| `operations` | Yes | Non-empty array of `image` and `text` overlay operations |

Overlay coordinates are positive right and up, have a maximum magnitude of `1000000`, and are rounded to four decimal places. By default, they use unrotated PDF user space, which is not shifted by `CropBox` or `Rotate`; use `pdf describe-pdf --page-geometry` to inspect visible bounds first. With `"coordinate_space": "display"`, they are points from the lower-left corner of the page as displayed, within `DisplayWidthPoints` and `DisplayHeightPoints`, and overlays appear upright on rotated pages:

- **`type: "image"`**: Requires `page` (1-based), `path` (PNG or JPEG detected from file header bytes, up to `16384x16384` and 128 MiB decoded), `x`, `y` (lower-left corner), `width`, and `height`.
- **`type: "text"`**: Requires `page` (1-based), `text` (non-empty single-line printable ASCII `0x20` to `0x7E` rendered with built-in `Helvetica`), `x`, `y` (baseline start), and optional `size` (font size in points, default `10`). In schema `2`, optional `font` names a TrueType font file (up to 64 MiB) for Unicode text such as Japanese.

`Warnings` in the report lists overlays that lie outside or extend beyond the `VisibleBox`, unbalanced graphics state operators in the original content, and invalidated signatures.

```json
{
  "schema": 1,
  "source": "contract.pdf",
  "output": "contract-signed.pdf",
  "expected_source_sha256": "<Sha256 from document-packet pdf describe-pdf>",
  "expected_page_count": 12,
  "min_output_bytes": 1000,
  "max_output_bytes": 20000000,
  "operations": [
    {
      "type": "image",
      "page": 12,
      "path": "signature.png",
      "x": 344,
      "y": 215,
      "width": 180,
      "height": 33.88
    },
    {
      "type": "text",
      "page": 12,
      "text": "Date: 2026/08/28",
      "x": 347,
      "y": 196,
      "size": 9
    }
  ]
}
```

### Schema versions

Both schemas are supported, and each one produces stable output bytes for the same inputs, so `expected_output_sha256` stays valid.

| Aspect | Schema `1` | Schema `2` |
|---|---|---|
| Source digest | Optional | `expected_source_sha256` is required |
| `Helvetica` text | Encoding of the font program, so `'` and `` ` `` can appear as curly quotes | `WinAnsiEncoding` |
| Text state | Inherits the page defaults | Black, inside its own `q` and `Q` |
| Unbalanced `q` and `Q` in the original content | Overlays can be misplaced | Compensated |
| JPEG images | Stored as decoded RGB | Original JPEG data without metadata; CMYK and unusual JPEG files are stored as decoded samples |
| Grayscale images | Stored as `DeviceRGB` | Stored as `DeviceGray` |
| EXIF orientation | Ignored | Applied |
| Repeated images | Stored once per operation | Stored once |
| `font` and `coordinate_space` | Rejected | Supported |

Schema `2` embeds only the glyphs that the manifest uses. The font must have TrueType outlines and license flags that permit subset embedding; the first face of a collection and the default instance of a variable font are used. Characters map directly to glyphs, without ligatures, contextual shaping, or right-to-left reordering.

### Verify a packet

`apply-manifest` writes to a temporary file in the destination directory and runs full verification before atomically replacing `output` (preserving existing file permissions or applying the active `umask` for new files). Any failed check leaves an existing output file untouched.

Both `apply-manifest` and `verify-manifest` confirm that:

- `source` and `output` digests, page counts, and output byte bounds match all configured manifest constraints.
- Every page keeps its exact `MediaBox`, `CropBox`, `VisibleBox`, `Rotation`, `UserUnit`, and display dimensions.
- Original page content streams and existing page `Resources` (`Font`, `XObject`, and other resource dictionaries) remain intact on both overlaid pages and untouched pages.
- Appended overlay streams appear in manifest order with exact markers and commands, and every embedded image and font matches the files that the manifest names, including image samples and `SMask` alpha channel bytes.

To lock a reviewed packet to its exact bytes, copy `OutputSha256` into `expected_output_sha256`. Re-saving an output PDF in an external PDF editor or changing inputs will alter streams or digests and cause verification to fail. Obtain permission before applying a signature image, and inspect rendered pages before distributing the finished PDF.

## Library

The crate also exposes its operations as a Rust library:

```rust
use std::path::Path;

fn main() -> document_packet::Result<()> {
    let manifest = document_packet::load_manifest(Path::new("document-packet.json"))?;
    let report = document_packet::apply_manifest(&manifest)?;
    println!("{}", report.output_sha256);
    Ok(())
}
```

`load_manifest` returns a `ValidatedManifest`, whose fields are valid and whose paths are resolved. `check_manifest`, `verify_manifest`, `inspect_pdf`, and `render_pdf` match the other subcommands.

## Development

```sh
make check
```

`make check` verifies treefmt (`nix fmt -- --ci`), `cargo fmt`, `cargo clippy`, `cargo deny`, unit and CLI integration tests (with Poppler required), `cargo build`, and `nix build`. Run `nix fmt` to format Nix and Rust files.

## Release

Maintainers publish releases from `master` through GitHub Actions OIDC Trusted Publishing:

```sh
gh workflow run release.yml --repo conao3/rust-document-packet --ref master -f version_bump=patch
```

Pass `minor` or `major` for larger version bumps. The workflow updates `Cargo.toml`, `Cargo.lock`, and `flake.nix`, pushes the commit and annotated tag atomically, publishes `document-packet` to crates.io, and creates a GitHub Release.

## License

Apache-2.0. See [LICENSE](LICENSE).
