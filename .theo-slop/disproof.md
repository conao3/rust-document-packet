# Independent disproof

Stage 1 commit `fc93f0ef57ad8a33195e7f752c8faf1e7cfb24c7` on base `0d02ecc0e406495c662cad657c6fb29201296240`.

**All items**  12 survived, 7 disproved, 0 vetoed.

**Audit IDs alone**  11 survived, 6 disproved, 0 vetoed.

Reviewed all six Stage 1 files, source, callers, exports, tests and workflow definitions. Recomputed recorded timings. Rust and Cargo were unavailable, so no new binary runs or prototype edits were made.

Keep every src/lib.rs export, public field, trait implementation and CLI contract. Preserve both schema golden digests and downstream manifests. No API removal is authorized.

Victim-sleep veto applies to tests/cli.rs:1999. The 60-second child must outlast the one-second timeout and 30-second assertion. The 10 ms poll in render.rs:141 checks a live child. Neither was proposed for change, so neither adds a verdict.

Counts include the 17 audit IDs plus one performance and one CI lead. The possible hosted cache saving was explicitly excluded by Stage 1. Workflow actions lock needed: no.

## S01 | survived | File-backed output format

src/cli.rs:109,343

README.md:132 covers every value. VALUE_OPTIONS recognizes --output for help rewriting only. Both the global ValueEnum and requested_format parse raw strings, bypassing read_value. The CRLF and stdin tests use other options. Resolve split and equals forms once for parsing and errors. Preserve the shared stdin limit, redaction and literal format behavior.

## S02 | survived | Extent minimum

src/manifest.rs:228 and src/manifest.schema.json:148,154,199

For unit scale, 0.00006 formats to 0.0001 and passes both validation and the scaled checks at packet.rs:436,465. All three schema minima reject it. The 0.00004 rejection test covers only the other side. Align the published schema with accepted inputs and test the rounding boundary without changing PDF formatting.

## S03 | survived | Explicit null in schema 1

src/manifest.rs:78,151,251 and src/manifest.schema.json:80-98

The false subschemas forbid presence, even for null. Serde maps null to None before the Some and is_some checks. Existing tests use display and a real path string. This is a contract mismatch only. Preserve public Option fields and accepted null inputs. Any stricter rejection needs a separate compatibility decision.

## S04 | survived | Table output reads parameters twice

src/cli.rs:562-566

run parses and executes before table_title builds fresh matches. ignore_errors suppresses parse failures but still invokes parse_path and can block reopening a FIFO. Ordinary files hide the problem. Capture the PascalCase leaf during the first parse and check table output with a single writer.

## S05 | disproved | Reference traversal

src/packet.rs:693-715 and src/pdf.rs:303-322

resolve_object serves box, content and dictionary readers that need only a value. Canonicalization also needs the final ID for ancestor cycles and depth limits. The MediaBox cycle test exercises chain rejection, not ancestor encoding. Sharing requires another return contract with no demonstrated defect or speed benefit.

## S06 | survived | Other page resources

src/packet.rs:803-812,1183-1192

The snapshot and verification loops are identical, including fresh ancestor state per value, both excluded keys and canonical null omission. A single private projection removes two definitions of the preservation rule. Keep the independent comparison and the ExtGState injection failure at tests/cli.rs:975.

## S07 | survived | Font and XObject preservation

src/packet.rs:1205-1247

Both blocks apply the same presence guard, added-name exclusion and non-null comparison. Only category, expected map, presence bit and error label differ. Use the same check in Font then XObject order. Preserve the asymmetric guard against introducing an empty dictionary and keep per-overlay validation separate.

## S08 | disproved | Bounded reads

src/manifest.rs:101, src/font.rs:121 and src/picture.rs:73

The shared take(limit + 1) idiom is live in three distinct parsers. Limits are 16, 64 and 128 MiB with different diagnostics. Schema 1 uses load_rgb and decoder limits separately. A new cross-module helper has no demonstrated correctness or performance gain.

## S09 | disproved | Property test generators

src/pdf.rs:329, src/render.rs:342 and src/packet.rs:1379

The shifts match, but the PDF and renderer tests pass mutable state while the overlay test captures it. Local seed and draw order define independent reproducible cases. A shared test utility adds coupling without more coverage or a measured win.

## S10 | survived | Target failure assertion

tests/cli.rs:261,1392

Substituting 254 for expected makes the two bodies identical, including both diagnostic messages and empty stdout. Delegate to the existing assert_code and retain the named assert_target entry point and its callers.

## S11 | survived | Manifest error fixtures

src/manifest.rs:294-326,358

Both cases write manifest.json in a temporary directory and use the same load_manifest error path as validation_error. Neither uses the directory afterward. Keep both test names, original JSON and distinct substring checks while reusing the existing helper.

## S12 | survived | First clean PDF rewrite

tests/cli.rs:811

After APPLY the fixture reads the bytes and calls VERIFY. verify_manifest loads and compares without persisting, so the first write restores no changed data. Remove only that write. Subsequent mutations require the resets. No timing claim.

## S13 | disproved | Path accessor

src/cli.rs:230

The private accessor gives inspect_pdf, render_pdf and load_manifest a borrowed Path while keeping the reference for conceal. Replacing four calls with field access exposes storage details for no demonstrated gain. Keep the parameter secrecy tests.

## S14 | disproved | Geometry captions

tests/cli.rs:1101,1111,1121

The captions mark separate fixture resets in a long boundary test and distinguish a disjoint box from invalid coordinates. They are accurate. Deleting them changes no behavior or coverage.

## S15 | disproved | Table padding arithmetic

src/cli.rs:651-653

The repeated sum is algebraically redundant, but only traverses column widths after the cell scan. No measured 1.5x improvement or incorrect output supports this micro-optimization.

## S16 | survived | PNG test accepts unrelated errors

tests/cli.rs:717-721

minimal_png_header ends after the IHDR CRC. With dimension checks removed, missing image data can still cause load_rgb to prefix a decode failure with bomb.png and satisfy assert_target. Use a valid narrow 16385 by 1 PNG and a 16384 by 1 control to isolate the width limit without a large allocation.

## S17 | survived | Broken pipe test can miss the error

tests/cli.rs:1306-1327

The child may write and flush the small table before the parent drops stdout. Normal success and handled BrokenPipe both satisfy the assertions. Close the read end before spawn and pass only the writer as stdout. Retain the status and panic checks.

## 10WH | survived | Repeated image verification

10wh.md and src/packet.rs:1146-1151

Schema 2 reuses asset indices and installed object IDs (packet.rs:268-278,913-923 and tests/cli.rs:1789-1791). Each placement still calls canonical_asset and recursively inflates Flate streams. Recomputing all 12 logged A/B ratios gives 10.102242x geometric mean, 7.987187x lower 95% endpoint and 4.484092x minimum. Fixed AB order and 100 placements of one 1024-square RGB stamp limit the claim to heavy reuse. Cache only successful (expected index, full indirect ObjectId) pairs per immutable page. Check every command and name, fully compare direct objects and new pairs. Test a later redirected name and different expected assets sharing one ID. Preserve pixel, JPEG and dictionary tamper failures.

## CI | disproved | Post-test debug build removal

ci-wins.md, .github/workflows/ci.yml and Makefile:7-9

Integration tests require the debug binary via CARGO_BIN_EXE_document-packet. The middle two of ten build times are 0.111403 and 0.119620 seconds, giving 0.1155115 seconds, not the reported 0.108254. Against the verified 3.844145-second warm test median this implies only about 1.03x for tests plus build. Hosted Nix and cache effects are unknown. Keep Makefile parity, package build and smoke test. No workflow change.
