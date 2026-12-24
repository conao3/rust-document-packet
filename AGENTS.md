# AGENTS.md

## Overview

`document-packet` is a Unix (Linux and macOS) Rust CLI and library for inspecting PDFs, applying declarative image and text overlays from a JSON manifest onto a new copy, rendering pages to PNG via Poppler (`pdftoppm`), and verifying output integrity.

## Module Layout

Dependencies flow strictly in one direction (`error` -> `sha256` -> `pdf`, `manifest` -> `content`, `font`, `picture`, `geometry` -> `packet`, `render` -> `lib` -> `cli` -> `main`). `cli` belongs to the binary and uses only the public API of the library:

- `src/lib.rs`: Public API re-exports and the `compile_error!` that fixes the crate to Unix targets.
- `src/error.rs`: Public `Error` (`Target`, `Other`), `Result`, and explicit constructors (`Error::target`, `Error::other`). Do not introduce implicit `From<String> for Error`.
- `src/sha256.rs`: `Sha256Hex`, a digest that is valid by construction.
- `src/pdf.rs`: PDF loading, encryption rejection, digital signature detection, chained indirect reference resolution with cycle detection, inherited page attributes (`MediaBox`, `CropBox`, `Rotate`), `UserUnit` scaling, and `PdfInspection` serialization.
- `src/manifest.rs`: `Manifest` and `Operation` (`image`, `text`) serde types that reject unknown keys, `ValidatedManifest`, schema `1` and `2` field rules, 16 MiB manifest read bound, relative path resolution from the manifest directory, and coordinate/extent validation (`<= 1_000_000.0`, nonzero at four decimal places).
- `src/manifest.schema.json`: JSON Schema printed by `manifest describe-schema`. Keep it in step with the serde types; a unit test compares the keys.
- `src/content.rs`: Tokenizer that counts unmatched `q` and `Q` operators.
- `src/geometry.rs`: Mapping from `user` and `display` coordinates to unrotated user space, EXIF orientation matrices, `VisibleBox` checks, and number formatting.
- `src/picture.rs`: Bounded PNG/JPEG decoding (`16384x16384`, 128 MiB decode limit), JPEG metadata removal and passthrough, and image XObjects.
- `src/font.rs`: Built-in Helvetica and its widths, and TrueType subset embedding with `ToUnicode`.
- `src/packet.rs`: Input alias and symlink protection, overlay planning and stream generation for both schemas, in-memory dry run, staged atomic output persistence with `umask`/existing-mode preservation, and full verification of original page contents, existing `Resources`, overlay markers, and embedded images and fonts.
- `src/render.rs`: Staged `pdftoppm` rendering of a private copy with captured stderr and an optional timeout, dynamic zero-padded page filenames (`3` digits up to `999` pages, `4+` digits from `1000` pages), input-overwrite protection, and cleanup of unchanged stale files recorded in `<prefix>.manifest.json`.
- `src/cli.rs`: `CliError` with exit-code mapping and JSON errors, `clap` derive command tree, `file://` parameter value loading, concealment of parameter file contents in errors, `help` argument rewriting, `--output json|text|table` formatters, and `BrokenPipe`-safe stdout writes.
- `src/main.rs`: Exit-code handoff.
- `tests/cli.rs`: End-to-end CLI integration, tamper detection, boundary, rendered pixel, and byte-stability golden SHA-256 tests.
- `tests/fixtures/boxes.ttf`: Purpose-made font with rectangular glyphs for space, `A`, `O`, `U+7F72`, and `U+540D`.

## CLI Contract

Follow the AWS CLI command style across all commands and flags:

- Syntax: `document-packet [global options] <command> <subcommand> [--parameter value ...]`.
- Named `--kebab-case` flags only; do not add positional parameters.
- Boolean flags provide `--no-*` counterparts (`--debug` / `--no-debug`, `--page-geometry` / `--no-page-geometry`).
- Any parameter value starting with `file://` loads its string value from that file (1 MiB limit, stripping one trailing `\n` or `\r\n`). `file:///dev/stdin` reads from the inherited stdin descriptor without reopening `/dev/stdin` and may be used at most once per invocation.
- JSON output keys use `PascalCase`, including errors, which are one JSON line on stderr with `--output json`.
- Add every new value option to `VALUE_OPTIONS`.
- Support `help` at every level (`document-packet help`, `document-packet pdf help`, `document-packet pdf describe-pdf help`).
- Exit codes:
  - `0`: Success.
  - `252`: Command syntax or parameter validation error (including `file://` read failures).
  - `254`: Target PDF or manifest validation/processing error.
  - `255`: Environment or unexpected I/O failure.

## Output Byte Stability Policy

Manifests can pin exact output bytes via `expected_output_sha256` (tested by `golden_packet_output_sha256_is_byte_stable` for schema `1` and `golden_schema_2_output_sha256_is_byte_stable` for schema `2` in `tests/cli.rs`). Treat any change that alters generated PDF bytes for existing manifests of either schema (such as changing content stream formatting, font dictionary entries, XObject encoding, or object allocation order) as a breaking change requiring explicit user approval and version/schema planning.

Updates of `lopdf`, `subsetter`, or the zlib implementation can also change output bytes. Verification compares decoded Flate streams, so outputs that do not pin their digest stay verifiable.

## Verification Policy

Geometry and manifest validation are pure Rust, checked by unit, property, and rendered pixel tests. Dependency updates come from an external routine, so do not add Dependabot.

## Verification and Development Notes

Run the full check suite with a single command:

```sh
make check
```

`make check` runs `nix fmt -- --ci`, `cargo fmt --all --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo deny --locked check`, `DOCUMENT_PACKET_REQUIRE_POPPLER=1 cargo test --locked`, `cargo build --locked`, and `nix build`.

- Always run `git add` on newly created files before running `nix fmt` or `nix build`, because Nix flakes only see Git-tracked files.
- `rust-version` in `Cargo.toml` is the highest `rust-version` among the locked dependencies.
- Integration tests generate PDF and image fixtures dynamically using `lopdf` and `image`. Poppler (`pdftoppm` and `pdftotext`) is required by default; set `DOCUMENT_PACKET_SKIP_POPPLER=1` only when running `cargo test` outside an environment with Poppler installed.
- Write all code, comments, error messages, commit messages, and documentation in natural English. Never use middle dots (`U+00B7`, `U+30FB`) or em dashes (`U+2014`).

## Release

Maintainers trigger crates.io Trusted Publishing and GitHub Release creation from `master`:

```sh
gh workflow run release.yml --repo conao3/rust-document-packet --ref master -f version_bump=patch
```
