# Stage 1 audit

Full review of src/ and tests/ including the embedded schema and font fixture, plus flake.nix, Makefile and all three workflows. Findings require independent review.

Base `0d02ecc0e406495c662cad657c6fb29201296240`. 17 findings, including four reproduced discrepancies. No deletion proposed for any whole test.

- No unconditional pass or tautological test identified. Poppler checks ran with tools required.
- Schema 1 is live and covered by a byte-stability golden test. No dead legacy path identified.
- No slow fixed test waits. The fake renderer in tests/cli.rs:1999 is the timeout victim. The 10 ms interval in src/render.rs:141 polls a live child.

## Findings

### S01 | bug | src/cli.rs:109,343

The global `--output` option skips parameter file loading. With `text` and a newline in `format`, `--output file://format pdf describe-pdf --pdf-file source.pdf` exits 252. The literal `text` succeeds. README.md:132 promises file loading for every parameter. Resolve the format once for parsing and diagnostics, including stdin.

### S02 | bug | src/manifest.rs:228 and src/manifest.schema.json:148,154,199

A schema 1 text operation with size 0.00006 passes `check-manifest` (exit 0) because it rounds to 0.0001. The published minimum rejects it. Image dimensions use the same predicate. Test both sides of the rounding boundary and align the schema with the accepted input.

### S03 | bug | src/manifest.rs:78,151,251 and src/manifest.schema.json:80-98

Explicit null becomes None for optional fields. A schema 1 text operation with `font` set to null passes `check-manifest` (exit 0), though the schema prohibits the key. The same mismatch applies to null `coordinate_space`. Specify and test presence separately from value.

### S04 | bug | src/cli.rs:562-566

`table_title` parses argv again after execution. With `--output table pdf describe-pdf --pdf-file file://once` and a FIFO, writing `source.pdf` and closing it produced no stdout for 0.5 s. A second writer supplied the same path and the command exited 0. Derive the title from the parsed leaf before dispatch.

### S05 | duplicate | src/packet.rs:693-715 and src/pdf.rs:303-322

Both indirect object walks track visited IDs and report the same missing-object and cycle errors. A shared resolver must also return the final ID for resource ancestor tracking.

### S06 | duplicate | src/packet.rs:803-812,1183-1192

Snapshot and verification independently filter Font, XObject and canonical null entries from the other resources. Share the projection and retain the ExtGState tamper assertion.

### S07 | duplicate | src/packet.rs:1205-1247

Font and XObject preservation repeat the checks for dictionary presence, added names and canonical values. Parameterize the category while preserving the distinction between absent and empty dictionaries.

### S08 | duplicate | src/manifest.rs:101, src/font.rs:121 and src/picture.rs:73

Three loaders open a file, read at most limit plus one and reject excess bytes. Share the bounded read with distinct 16, 64 and 128 MiB limits and file-specific diagnostics.

### S09 | duplicate | src/pdf.rs:329, src/render.rs:342 and src/packet.rs:1379

Three property tests implement the same xorshift generator. A test-only helper can preserve the seeds and every generated case.

### S10 | duplicate | tests/cli.rs:261,1392

`assert_target` repeats `assert_code` with exit code 254. Delegate while keeping stdout and diagnostic checks.

### S11 | duplicate | src/manifest.rs:294-326,358

The alias and non-ASCII cases repeat temporary manifest setup and error extraction already provided by `validation_error`. Retain both diagnostic assertions.

### S12 | redundant setup | tests/cli.rs:811

The first mutation rewrites the clean bytes just read from the same file. Only a read-only verification intervenes. Later resets isolate independent mutations and are necessary.

### S13 | wrapper | src/cli.rs:230

Private `PathArg::path` only borrows the field. `PathBuf` already exposes `as_path`. Keep `PathArg` and its error concealment behavior.

### S14 | comment | tests/cli.rs:1101,1111,1121

The Rotate, CropBox and UserUnit captions restate the adjacent value changes and expected diagnostics. The chained-reference explanation supplies distinct context.

### S15 | duplicate | src/cli.rs:651-653

The same padded column widths are summed twice to compute title padding. Keep the original inner width and subtract it from the expanded width.

### S16 | test gap | tests/cli.rs:717-721

The oversized PNG consists of a signature and IHDR only. The assertion checks only the filename, so a truncation error also satisfies it. Require a dimension-limit diagnostic or use a valid oversized fixture.

### S17 | test gap | tests/cli.rs:1306-1327

The broken-pipe case closes the reader after spawn. A small table may already fit in the pipe by then. Use a pipe with no reader at spawn to exercise the error deterministically.

## Probe inputs

The CLI probes use a one-page 612 by 792 point PDF. Manifest probes use schema 1, distinct source and output paths and a single text operation with text `A` at (10, 10) on page 1. Each probe changes only the field under review.
