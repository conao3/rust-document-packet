<p align="center">
  <img src="docs/assets/banner.png" alt="document-packet: reproducible PDF inspection, overlays, rendering and verification via JSON manifests" width="880">
</p>

<p align="center"><strong>Overlay images and text on a PDF from a JSON manifest, then verify the output</strong></p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-document-packet" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-2021_edition-orange?logo=rust" alt="Rust 2021 edition"></a>
  <a href="https://github.com/conao3/rust-document-packet/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-document-packet?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#install">Install</a> |
  <a href="#commands">Commands</a> |
  <a href="#manifest">Manifest</a> |
  <a href="#development">Development</a>
</p>

# document-packet

Use a JSON manifest to inspect a PDF, add images and text to a copy, and verify the result.
The CLI checks the source SHA-256 digest and rejects output paths that point to the source.

1. Run `pdf describe-pdf` to get the page count, dimensions and SHA-256 digest.
2. Record the digest and the positions of the signature image and date in the manifest.
3. Run `manifest apply-manifest` to write the overlays and run the same checks as `manifest verify-manifest`.
4. Run `pdf render-pages` to inspect each finished page as a PNG.

## Install

```sh
cargo install document-packet
```

For `render-pages`, install Poppler and put `pdftoppm` on your `PATH`.
The Nix package includes a wrapper that sets this up for you.

```sh
nix run github:conao3/rust-document-packet -- pdf describe-pdf --pdf-file input.pdf
nix profile install github:conao3/rust-document-packet
```

You can also build from source with `cargo build --release`.

## Commands

Use the AWS CLI command structure `document-packet [global options] <command> <subcommand> [--parameter value ...]`.

```sh
document-packet pdf describe-pdf --pdf-file input.pdf --page-geometry
document-packet pdf render-pages --pdf-file input.pdf --output-dir .claude-dev/task/pages --dpi 144
document-packet manifest apply-manifest --manifest-file .claude-dev/task/document-packet.json
document-packet manifest verify-manifest --manifest-file .claude-dev/task/document-packet.json
```

| command | subcommand | parameters | output |
|---|---|---|---|
| `pdf` | `describe-pdf` | `--pdf-file`, `--page-geometry` (optional) | `PdfFile`, `Sha256`, `Bytes`, `PageCount`, `Pages[].{Page, WidthPoints, HeightPoints, Rotation}` |
| `pdf` | `render-pages` | `--pdf-file`, `--output-dir`, `--prefix` (default `page`), `--dpi` (default 144, range 72–600) | `OutputDir`, `PageCount`, `Pages[].{Page, ImageFile}` |
| `manifest` | `apply-manifest` | `--manifest-file` | `SourceFile`, `SourceSha256`, `OutputFile`, `OutputSha256`, `OutputBytes`, `PageCount`, `OperationCount` |
| `manifest` | `verify-manifest` | `--manifest-file` | Same as `apply-manifest` |

### Page geometry

Add `--page-geometry` to `describe-pdf` to include `Pages[].Geometry`.
`MediaBox`, `CropBox`, and `VisibleBox` are `[left, bottom, right, top]` in
unrotated user space. `VisibleBox` is the intersection of the inherited
MediaBox and CropBox; a missing CropBox defaults to the MediaBox.
`DisplayWidthPoints` and `DisplayHeightPoints` account for cropping,
rotation, and `UserUnit` (default `1`). The existing `WidthPoints` and
`HeightPoints` still report the unscaled MediaBox extents.

`render-pages` uses Poppler (`pdftoppm`) to write `<prefix>-NNN.png`.
It keeps previous renders until Poppler has produced a complete page set.

### Common options

- Place `--output json|text|table` (default `json`), `--debug` or `--version` anywhere.
- Run `document-packet help`, `document-packet pdf help` or `document-packet pdf describe-pdf help` for help at each level.
- Use named `--kebab-case` parameters. A value starting with `file://` reads the file and strips one trailing newline.
- Output keys use PascalCase. For example, run `document-packet pdf describe-pdf --pdf-file input.pdf | jq -r '.Pages[0].WidthPoints'`.

| Exit code | Meaning |
|---|---|
| 0 | Success |
| 252 | Invalid command syntax or parameters |
| 254 | Unreadable PDF or manifest, digest, page layout or size mismatch, or failed `pdftoppm` command |
| 255 | Other errors, including failure to write output or start `pdftoppm` |

## Manifest

Manifest keys are snake_case and paths are relative to the manifest file.
Overlay coordinates use unrotated PDF user space (positive right and up).
Image coordinates mark the lower-left corner; text coordinates start at the
baseline. Coordinates are not offset by the CropBox or adjusted for rotation.
Use `describe-pdf --page-geometry` to locate the visible area. Text uses
single-line printable ASCII in Helvetica. Unicode and control characters are
rejected. Coordinates and sizes are rounded to four decimal places.

```json
{
  "schema": 1,
  "source": "../../projects/example/contract.pdf",
  "output": "../../projects/example/contract-signed.pdf",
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

### Verify a packet

Apply verifies a staged PDF before replacing the requested output. A failed
hash, geometry, operation, or size check leaves existing output in place.
Output must not alias the source PDF, manifest, or an overlay image.

Apply and verify check page count and geometry, and confirm the overlay
commands and resource types in manifest order. These checks do not prove the
original content or image pixels are unchanged. After reviewing a packet,
copy its `OutputSha256` into the optional `expected_output_sha256` field to
pin the exact approved bytes. Hash fields accept uppercase or lowercase hex.
Pins may need updating after a change to inputs or the writer. External PDF
editors can also rewrite overlay streams and cause verification to fail.

Obtain permission to use a signature image separately. Have the user review the manifest and finished PDF before sending either file.

## Development

```sh
nix develop -c cargo fmt --check
nix develop -c cargo clippy --all-targets -- -D warnings
nix develop -c cargo test
```

Run `nix fmt` to format the project with treefmt.

## Release

Once crates.io Trusted Publishing is configured for `release.yml`, maintainers can
publish a patch release from `master` with GitHub CLI.

```sh
gh workflow run release.yml --repo conao3/rust-document-packet --ref master -f version_bump=patch
```

Use `minor` or `major` for larger version bumps. The workflow updates Cargo and Nix,
pushes the commit and annotated tag together, publishes the crate and creates a GitHub Release.

## License

Apache-2.0. See [LICENSE](LICENSE).
