# AGENTS.md

## Overview

`document-packet` is a Unix (Linux and macOS) Rust CLI for inspecting PDFs, applying declarative image and text overlays from a JSON manifest onto a new copy, rendering pages to PNG via Poppler (`pdftoppm`), and verifying output integrity.

## Module Layout

Dependencies flow strictly in one direction (`error` -> `pdf`, `manifest` -> `packet`, `render` -> `cli` -> `main`):

- `src/error.rs`: `Error` (`Clap`, `Usage`, `Target`, `Other`), `Result`, exit-code mapping, and explicit constructors (`Error::usage`, `Error::target`, `Error::other`). Do not reintroduce implicit `From<String> for Error`.
- `src/pdf.rs`: PDF loading, encryption rejection, SHA-256 digesting, chained indirect reference resolution with cycle detection, inherited page attributes (`MediaBox`, `CropBox`, `Rotate`), `UserUnit` scaling, and `PdfInspection` serialization.
- `src/manifest.rs`: `Manifest` and `Operation` (`image`, `text`) serde types, 16 MiB manifest read bound, relative path resolution from the manifest directory, SHA-256 format checks, and coordinate/extent validation (`<= 1_000_000.0`, nonzero at four decimal places).
- `src/packet.rs`: Input alias and symlink protection, bounded PNG/JPEG decoding (`16384x16384`, 128 MiB decode limit), overlay stream generation, staged atomic output persistence with `umask`/existing-mode preservation, and full verification of original page contents, existing `Resources`, overlay markers, and embedded RGB/`SMask` pixels.
- `src/render.rs`: Staged `pdftoppm` rendering with captured stdout/stderr, dynamic zero-padded page filenames (`3` digits up to `999` pages, `4+` digits from `1000` pages), input-overwrite protection, and regular-file-only stale PNG cleanup.
- `src/cli.rs`: `clap` derive command tree, `file://` parameter value loading, `help` argument rewriting, `--output json|text|table` formatters, and `BrokenPipe`-safe stdout writes.
- `src/main.rs`: Module declarations and exit-code handoff.
- `tests/cli.rs`: End-to-end CLI integration, tamper detection, boundary, and byte-stability golden SHA-256 tests.

## CLI Contract

Follow the AWS CLI command style across all commands and flags:

- Syntax: `document-packet [global options] <command> <subcommand> [--parameter value ...]`.
- Named `--kebab-case` flags only; do not add positional parameters.
- Boolean flags provide `--no-*` counterparts (`--debug` / `--no-debug`, `--page-geometry` / `--no-page-geometry`).
- Any parameter value starting with `file://` loads its string value from that file (1 MiB limit, stripping one trailing `\n` or `\r\n`). `file:///dev/stdin` reads from the inherited stdin descriptor without reopening `/dev/stdin` and may be used at most once per invocation.
- JSON output keys use `PascalCase`.
- Support `help` at every level (`document-packet help`, `document-packet pdf help`, `document-packet pdf describe-pdf help`).
- Exit codes:
  - `0`: Success.
  - `252`: Command syntax or parameter validation error (including `file://` read failures).
  - `254`: Target PDF or manifest validation/processing error.
  - `255`: Environment or unexpected I/O failure.

## Output Byte Stability Policy

Manifests can pin exact output bytes via `expected_output_sha256` (tested by `golden_packet_output_sha256_is_byte_stable` in `tests/cli.rs`). Treat any change that alters generated PDF bytes for existing `schema: 1` manifests (such as changing content stream formatting, font dictionary entries, XObject encoding, or object allocation order) as a breaking change requiring explicit user approval and version/schema planning.

## Verification and Development Notes

Run the full check suite with a single command:

```sh
make check
```

`make check` runs `nix fmt -- --ci`, `cargo fmt --all --check`, `cargo clippy --locked --all-targets -- -D warnings`, `DOCUMENT_PACKET_REQUIRE_POPPLER=1 cargo test --locked`, `cargo build --locked`, and `nix build`.

- Always run `git add` on newly created files before running `nix fmt` or `nix build`, because Nix flakes only see Git-tracked files.
- Integration tests generate PDF and PNG fixtures dynamically using `lopdf` and `image`. Poppler (`pdftoppm` and `pdftotext`) is required by default; set `DOCUMENT_PACKET_SKIP_POPPLER=1` only when running `cargo test` outside an environment with Poppler installed.
- Write all code, comments, error messages, commit messages, and documentation in natural English. Never use middle dots (`U+00B7`, `U+30FB`) or em dashes (`U+2014`).

## Release

Maintainers trigger crates.io Trusted Publishing and GitHub Release creation from `master`:

```sh
gh workflow run release.yml --repo conao3/rust-document-packet --ref master -f version_bump=patch
```
