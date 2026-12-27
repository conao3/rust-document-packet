<p align="center">
  <img src="docs/assets/banner.png" alt="document-packet: reproducible PDF inspection, overlays, rendering and verification via JSON manifests" width="880">
</p>

<p align="center"><strong>Overlay images and text on a PDF from a JSON manifest, then verify the output</strong></p>

<p align="center">
  <a href="https://crates.io/crates/document-packet"><img src="https://img.shields.io/crates/v/document-packet" alt="crates.io"></a>
  <a href="https://github.com/conao3/rust-document-packet/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-document-packet/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-document-packet" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-2024_edition-orange?logo=rust" alt="Rust 2024 edition"></a>
  <a href="https://github.com/conao3/rust-document-packet/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-document-packet?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> |
  <a href="#before-and-after">Before and after</a> |
  <a href="#commands">Commands</a> |
  <a href="#library">Library</a> |
  <a href="#documentation">Docs</a> |
  <a href="#development">Development</a>
</p>

# document-packet

Stamping a signature image or date onto a PDF in an automated workflow often relies on manual GUI edits or ad-hoc scripts that risk overwriting the original file, misplacing overlays on cropped or rotated pages, or leaving no audit trail of what changed. **document-packet** bundles a source PDF, a declarative JSON overlay manifest, and deterministic post-write verification into one reproducible CLI and Rust library.

## Quick start

Install from crates.io (Unix: Linux and macOS; requires Rust 1.89+) or run with Nix (which bundles `poppler-utils` for page rendering):

```sh
cargo install document-packet
# or: nix profile install github:conao3/rust-document-packet
```

Apply a manifest and verify the resulting PDF in one command:

```sh
document-packet manifest apply-manifest --manifest-file document-packet.json
```

## Before and after

Input (`document-packet.json` alongside untouched `contract.pdf` and `signature.png`):

```json
{
  "schema": 2,
  "source": "contract.pdf",
  "output": "out/contract-signed.pdf",
  "expected_source_sha256": "cff899c7023c7cbc93399c55d6c756e115769e058c85c4580d1a80e1a0a36ff4",
  "expected_page_count": 1,
  "coordinate_space": "display",
  "operations": [
    { "type": "image", "page": 1, "path": "signature.png", "x": 100, "y": 200, "width": 120, "height": 60 },
    { "type": "text", "page": 1, "text": "Date: 2026/08/28", "x": 100, "y": 180, "size": 9 }
  ]
}
```

Output (`out/contract-signed.pdf` is verified in staging before atomic replacement, `contract.pdf` stays byte-identical, and stdout reports verified digests):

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

## Commands

All commands use the layout `document-packet [global options] <command> <subcommand> [--parameter value ...]` with `--output json|text|table` (default `json`) and `file://` parameter loading.

| Command | Subcommand | Purpose |
| --- | --- | --- |
| `pdf` | `describe-pdf` | Inspect SHA-256, byte size, page count, and optional `--page-geometry` (`MediaBox`, `CropBox`, `VisibleBox`, `Rotation`). |
| `pdf` | `render-pages` | Render pages to PNG via Poppler (`pdftoppm`) with atomic staging, `--dpi` (`72` to `600`), and manifest-tracked cleanup. |
| `manifest` | `apply-manifest` | Build overlaid PDF in staging, verify digests/streams/pixels, and atomically write `output`. |
| `manifest` | `check-manifest` | Dry-run manifest validation and in-memory digest calculation without writing files. |
| `manifest` | `verify-manifest` | Re-verify an existing output PDF against its source PDF and manifest constraints. |
| `manifest` | `describe-schema` | Emit the JSON Schema (draft 2020-12) for manifest validation. |

## Key capabilities

- **Deterministic verification**: Confirms source and output SHA-256 digests, page boxes, preserved original content streams and resources, exact overlay commands, and embedded image/alpha bytes before replacing `output`.
- **Schema 2 Unicode and display coordinates**: Supports TrueType font subsetting for Unicode text (such as Japanese), `coordinate_space: "display"` for upright overlays on rotated pages, EXIF orientation, and image deduplication.
- **Safety guards**: Rejects encrypted PDFs, output symlinks, input/output path aliases, and digitally signed sources unless `allow_invalidating_signatures: true` is set.
- **Poppler page rendering**: Renders a private copy of the PDF into staging and tracks generated PNG digests in `<prefix>.manifest.json`.

## Library

```rust
use std::path::Path;

fn main() -> document_packet::Result<()> {
    let manifest = document_packet::load_manifest(Path::new("document-packet.json"))?;
    let report = document_packet::apply_manifest(&manifest)?;
    println!("{}", report.output_sha256);
    Ok(())
}
```

`check_manifest`, `verify_manifest`, `inspect_pdf`, and `render_pdf` mirror the remaining CLI subcommands.

## Documentation

- [CLI options, exit codes, manifest schema v1/v2, verification rules, and release guide](docs/reference.md)

## Development

```sh
make check
```

`make check` runs `nix fmt -- --ci`, `cargo fmt`, `cargo clippy`, `cargo deny`, unit and CLI integration tests (requiring Poppler), `cargo build`, and `nix build`.

## License

Apache-2.0. See [LICENSE](LICENSE).
