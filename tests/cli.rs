use std::{fs, path::Path, process::Command};

use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use serde_json::{Value, json};

fn create_pdf(path: &Path) {
    let mut document = Document::with_version("1.5");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(Dictionary::new(), Vec::new()));
    document.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => Dictionary::new(),
            "Contents" => content_id,
        }),
    );
    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(path).unwrap();
}

fn run(directory: &Path, arguments: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_document-packet"))
        .current_dir(directory)
        .args(arguments)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn run_json(directory: &Path, arguments: &[&str]) -> Value {
    let (code, stdout, stderr) = run(directory, arguments);
    assert_eq!(code, 0, "{stderr}");
    serde_json::from_str(&stdout).unwrap()
}

fn packet(directory: &Path) -> String {
    create_pdf(&directory.join("source.pdf"));
    image::RgbaImage::from_pixel(20, 10, image::Rgba([10, 20, 30, 200]))
        .save(directory.join("signature.png"))
        .unwrap();
    let described = run_json(
        directory,
        &["pdf", "describe-pdf", "--pdf-file", "source.pdf"],
    );
    let sha256 = described["Sha256"].as_str().unwrap().to_string();
    let manifest = json!({
        "schema": 1,
        "source": "source.pdf",
        "output": "out/signed.pdf",
        "expected_source_sha256": sha256,
        "expected_page_count": 1,
        "min_output_bytes": 100,
        "operations": [
            {"type": "image", "page": 1, "path": "signature.png", "x": 100, "y": 200, "width": 120, "height": 60},
            {"type": "text", "page": 1, "text": "Date: 2026/08/28", "x": 100, "y": 180, "size": 9}
        ]
    });
    fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();
    sha256
}

#[test]
fn describe_pdf_prints_pascal_case_json() {
    let directory = tempfile::tempdir().unwrap();
    create_pdf(&directory.path().join("source.pdf"));
    let described = run_json(
        directory.path(),
        &["pdf", "describe-pdf", "--pdf-file", "source.pdf"],
    );
    assert_eq!(described["PdfFile"], "source.pdf");
    assert_eq!(described["PageCount"], 1);
    assert_eq!(described["Pages"][0]["WidthPoints"], 612.0);
    assert_eq!(described["Pages"][0]["Rotation"], 0);
}

#[test]
fn apply_and_verify_manifest_with_text_output() {
    let directory = tempfile::tempdir().unwrap();
    let sha256 = packet(directory.path());
    let applied = run_json(
        directory.path(),
        &[
            "manifest",
            "apply-manifest",
            "--manifest-file",
            "manifest.json",
        ],
    );
    assert_eq!(applied["SourceSha256"], sha256.as_str());
    assert_eq!(applied["OperationCount"], 2);
    assert!(directory.path().join("out/signed.pdf").exists());

    let (code, stdout, _) = run(
        directory.path(),
        &[
            "--output",
            "text",
            "manifest",
            "verify-manifest",
            "--manifest-file",
            "manifest.json",
        ],
    );
    assert_eq!(code, 0);
    assert!(
        stdout.starts_with(&format!("source.pdf\t{sha256}\tout/signed.pdf\t")),
        "{stdout}"
    );
    assert!(stdout.ends_with("\t1\t2\n"), "{stdout}");
}

#[test]
fn file_prefix_reads_parameter_values() {
    let directory = tempfile::tempdir().unwrap();
    create_pdf(&directory.path().join("source.pdf"));
    fs::write(directory.path().join("pdf-file.txt"), "source.pdf\n").unwrap();
    let described = run_json(
        directory.path(),
        &["pdf", "describe-pdf", "--pdf-file", "file://pdf-file.txt"],
    );
    assert_eq!(described["PdfFile"], "source.pdf");
}

#[test]
fn help_is_available_at_every_level() {
    let directory = tempfile::tempdir().unwrap();
    for arguments in [
        vec!["help"],
        vec!["pdf", "help"],
        vec!["manifest", "apply-manifest", "help"],
    ] {
        let (code, stdout, _) = run(directory.path(), &arguments);
        assert_eq!(code, 0);
        assert!(stdout.contains("Usage: document-packet"));
    }
}

#[test]
fn exit_codes_separate_syntax_and_target_errors() {
    let directory = tempfile::tempdir().unwrap();
    packet(directory.path());
    for arguments in [
        vec!["inspect", "--pdf", "source.pdf"],
        vec!["pdf", "describe-pdf"],
        vec![
            "pdf",
            "render-pages",
            "--pdf-file",
            "source.pdf",
            "--output-dir",
            "pages",
            "--dpi",
            "10",
        ],
    ] {
        let (code, _, stderr) = run(directory.path(), &arguments);
        assert_eq!(code, 252, "{arguments:?}: {stderr}");
    }
    let (code, _, _) = run(
        directory.path(),
        &[
            "manifest",
            "verify-manifest",
            "--manifest-file",
            "manifest.json",
        ],
    );
    assert_eq!(code, 254);
    let (code, _, _) = run(
        directory.path(),
        &["pdf", "describe-pdf", "--pdf-file", "missing.pdf"],
    );
    assert_eq!(code, 254);
}

/// Runs the CLI with a Unix socket as stdin. Reopening `/dev/stdin` fails for a socket, as it
/// does for a pipe owned by sshd, so this passes only when stdin is read from the descriptor.
fn run_with_socket_stdin(
    directory: &std::path::Path,
    args: &[&str],
    input: &str,
) -> std::process::Output {
    use std::io::Write;
    let (mut writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
    writer.write_all(input.as_bytes()).unwrap();
    writer.shutdown(std::net::Shutdown::Write).unwrap();
    std::process::Command::new(env!("CARGO_BIN_EXE_document-packet"))
        .current_dir(directory)
        .args(args)
        .stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
            reader,
        )))
        .output()
        .unwrap()
}

#[test]
fn file_dev_stdin_reads_a_socket_stdin() {
    let directory = tempfile::tempdir().unwrap();
    create_pdf(&directory.path().join("from-stdin.pdf"));
    let output = run_with_socket_stdin(
        directory.path(),
        &["pdf", "describe-pdf", "--pdf-file", "file:///dev/stdin"],
        "from-stdin.pdf\n",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn edit_pdf(path: &Path, edit: impl FnOnce(&mut Document, lopdf::ObjectId)) {
    let mut document = Document::load(path).unwrap();
    let page = document.get_pages()[&1];
    edit(&mut document, page);
    document.save(path).unwrap();
}

fn change_manifest(directory: &Path, change: impl FnOnce(&mut Value)) {
    let path = directory.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    change(&mut manifest);
    fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
}

const APPLY: &[&str] = &[
    "manifest",
    "apply-manifest",
    "--manifest-file",
    "manifest.json",
];
const VERIFY: &[&str] = &[
    "manifest",
    "verify-manifest",
    "--manifest-file",
    "manifest.json",
];
const DESCRIBE: &[&str] = &["pdf", "describe-pdf", "--pdf-file", "source.pdf"];

fn assert_target(directory: &Path, args: &[&str], needle: &str) {
    let (code, stdout, stderr) = run(directory, args);
    assert_eq!(code, 254, "{args:?}: {stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains(needle), "missing {needle:?} in {stderr:?}");
}

#[test]
fn page_geometry_reports_inherited_boxes_and_visible_rotated_dimensions() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.pdf");
    create_pdf(&source);
    edit_pdf(&source, |document, page| {
        let dict = document.get_dictionary_mut(page).unwrap();
        dict.remove(b"MediaBox");
        dict.set("UserUnit", 2);
        let parent = dict.get(b"Parent").unwrap().as_reference().unwrap();
        let crop_id = document.add_object(vec![290.into(), 350.into(), 10.into(), (-40).into()]);
        let dict = document.get_dictionary_mut(parent).unwrap();
        dict.set(
            "MediaBox",
            vec![(-20).into(), (-10).into(), 280.into(), 390.into()],
        );
        dict.set("CropBox", crop_id);
        dict.set("Rotate", -90);
    });
    let basic = run_json(directory.path(), DESCRIBE);
    assert_eq!(
        basic["Pages"][0],
        json!({"Page":1,"WidthPoints":300.0,"HeightPoints":400.0,"Rotation":-90})
    );
    let rich = run_json(directory.path(), &[DESCRIBE, &["--page-geometry"]].concat());
    assert_eq!(
        rich["Pages"][0]["Geometry"],
        json!({
            "MediaBox":[-20.0,-10.0,280.0,390.0],
            "CropBox":[10.0,-40.0,290.0,350.0],
            "VisibleBox":[10.0,-10.0,280.0,350.0],
            "UserUnit":2.0,
            "DisplayWidthPoints":720.0,
            "DisplayHeightPoints":540.0
        })
    );

    edit_pdf(&source, |document, page| {
        document.get_dictionary_mut(page).unwrap().set("Rotate", 45);
    });
    assert_target(directory.path(), DESCRIBE, "page 1: Rotate must");
}

#[test]
fn apply_keeps_original_content_and_inherited_resource_names() {
    let directory = tempfile::tempdir().unwrap();
    let sha = packet(directory.path());
    let source = directory.path().join("source.pdf");
    edit_pdf(&source, |document, page| {
        let original_font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
        });
        let existing_image = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1,
                "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            },
            vec![255, 0, 0],
        ));
        let resources = document.add_object(dictionary! {
            "Font" => dictionary! { "DPFont" => original_font },
            "XObject" => dictionary! { "DPImg1" => existing_image },
        });
        let first = document.add_object(Stream::new(
            Dictionary::new(),
            b"BT /DPFont 12 Tf 20 20 Td (Original text) Tj ET\n".to_vec(),
        ));
        let second =
            document.add_object(Stream::new(Dictionary::new(), b"% final comment".to_vec()));
        let indirect_array =
            document.add_object(vec![Object::Reference(first), Object::Reference(second)]);
        let dict = document.get_dictionary_mut(page).unwrap();
        let parent = dict.get(b"Parent").unwrap().as_reference().unwrap();
        dict.remove(b"Resources");
        dict.set("Contents", indirect_array);
        document
            .get_dictionary_mut(parent)
            .unwrap()
            .set("Resources", resources);
    });
    let updated = run_json(directory.path(), DESCRIBE);
    assert_ne!(updated["Sha256"], sha);
    change_manifest(directory.path(), |manifest| {
        manifest["expected_source_sha256"] =
            json!(updated["Sha256"].as_str().unwrap().to_uppercase());
        manifest["operations"][1]["text"] = json!(r"Overlay (test\value)");
    });
    run_json(directory.path(), APPLY);
    run_json(directory.path(), VERIFY);
    let document = Document::load(directory.path().join("out/signed.pdf")).unwrap();
    let page = document.get_pages()[&1];
    let operations = document.get_page_content(page);
    let operations = String::from_utf8(operations).unwrap();
    assert!(operations.contains("Original text"));
    assert!(operations.contains("/DPImg1_2 Do"));
    assert!(operations.contains("/DPFont_2 "));
    assert!(operations.contains(r"(Overlay \(test\\value\)) Tj"));
    let resources = document
        .get_dictionary(page)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap();
    let fonts = resources.get(b"Font").unwrap().as_dict().unwrap();
    let font_type = |key| {
        document
            .get_dictionary(fonts.get(key).unwrap().as_reference().unwrap())
            .unwrap()
            .get(b"BaseFont")
            .unwrap()
            .as_name()
            .unwrap()
    };
    assert_eq!(font_type(b"DPFont"), b"Courier");
    assert_eq!(font_type(b"DPFont_2"), b"Helvetica");

    if has_poppler("pdftotext") {
        let extracted = Command::new("pdftotext")
            .args(["out/signed.pdf", "-"])
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert!(
            extracted.status.success(),
            "{}",
            String::from_utf8_lossy(&extracted.stderr)
        );
        let text = String::from_utf8(extracted.stdout).unwrap();
        assert!(text.contains("Original text"), "{text}");
        assert!(text.contains(r"Overlay (test\value)"), "{text}");
    }
}

#[test]
fn apply_is_byte_stable_and_verifies_before_replacing_output() {
    let directory = tempfile::tempdir().unwrap();
    packet(directory.path());
    let report = run_json(directory.path(), APPLY);
    let path = directory.path().join("out/signed.pdf");
    let first = fs::read(&path).unwrap();
    assert_eq!(run_json(directory.path(), APPLY), report);
    assert_eq!(fs::read(&path).unwrap(), first);

    change_manifest(directory.path(), |manifest| {
        manifest["expected_output_sha256"] =
            json!(report["OutputSha256"].as_str().unwrap().to_uppercase());
    });
    assert_eq!(run_json(directory.path(), VERIFY), report);
    assert_eq!(run_json(directory.path(), APPLY), report);

    change_manifest(directory.path(), |manifest| {
        manifest["expected_output_sha256"] = json!("0".repeat(64));
    });
    assert_target(directory.path(), VERIFY, "output sha256 mismatch");
    assert_target(directory.path(), APPLY, "output sha256 mismatch");
    assert_eq!(fs::read(&path).unwrap(), first);
    change_manifest(directory.path(), |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("expected_output_sha256");
        manifest["min_output_bytes"] = json!(100_000);
    });
    assert_target(directory.path(), APPLY, "output is too small");
    assert_eq!(fs::read(path).unwrap(), first);
}

#[test]
fn verify_rejects_changed_operations_and_shifted_page_origin() {
    let directory = tempfile::tempdir().unwrap();
    packet(directory.path());
    run_json(directory.path(), APPLY);
    change_manifest(directory.path(), |manifest| {
        manifest["operations"][1]["text"] = json!("Different")
    });
    assert_target(
        directory.path(),
        VERIFY,
        "operation 2 content does not match",
    );
    change_manifest(directory.path(), |manifest| {
        manifest["operations"][1]["text"] = json!("Date: 2026/08/28")
    });
    let output = directory.path().join("out/signed.pdf");
    edit_pdf(&output, |document, page| {
        document.get_dictionary_mut(page).unwrap().set(
            "MediaBox",
            vec![10.into(), 0.into(), 622.into(), 792.into()],
        );
    });
    assert_target(directory.path(), VERIFY, "page 1 geometry changed");
}

#[test]
fn rejects_aliases_invalid_hashes_and_non_printing_text() {
    let directory = tempfile::tempdir().unwrap();
    packet(directory.path());
    let dir = directory.path();
    let original = fs::read(dir.join("source.pdf")).unwrap();
    fs::create_dir(dir.join("out")).unwrap();
    fs::hard_link(dir.join("source.pdf"), dir.join("out/signed.pdf")).unwrap();
    assert_target(dir, APPLY, "output must not refer to input file source.pdf");
    assert_eq!(fs::read(dir.join("source.pdf")).unwrap(), original);

    change_manifest(dir, |manifest| {
        manifest["expected_output_sha256"] = json!("bad")
    });
    assert_target(dir, VERIFY, "expected_output_sha256 must be a 64-digit");
    change_manifest(dir, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("expected_output_sha256");
        manifest["operations"][1]["text"] = json!("Two\nlines");
    });
    assert_target(
        dir,
        APPLY,
        "operation 2 text must be nonempty printable ASCII",
    );
}

fn has_poppler(tool: &str) -> bool {
    if Command::new(tool).arg("-v").output().is_ok() {
        return true;
    }
    let required = std::env::var("DOCUMENT_PACKET_REQUIRE_POPPLER").as_deref() == Ok("1");
    let skipped = std::env::var("DOCUMENT_PACKET_SKIP_POPPLER").as_deref() == Ok("1");
    if required || !skipped {
        panic!("{tool} must be available on PATH (set DOCUMENT_PACKET_SKIP_POPPLER=1 to skip)");
    }
    false
}

#[test]
fn renders_pages_replaces_stale_files_and_protects_input() {
    if !has_poppler("pdftoppm") {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_pdf(&dir.join("-source.pdf"));
    fs::create_dir(dir.join("png")).unwrap();
    fs::write(dir.join("png/page-999.png"), b"stale").unwrap();
    fs::write(dir.join("png/unrelated.png"), b"keep").unwrap();
    let report = run_json(
        dir,
        &[
            "pdf",
            "render-pages",
            "--pdf-file=-source.pdf",
            "--output-dir",
            "png",
            "--dpi",
            "72",
        ],
    );
    assert_eq!(
        report["Pages"],
        json!([{"Page":1,"ImageFile":"png/page-001.png"}])
    );
    assert_eq!(
        image::image_dimensions(dir.join("png/page-001.png")).unwrap(),
        (612, 792)
    );
    assert!(!dir.join("png/page-999.png").exists());
    assert_eq!(fs::read(dir.join("png/unrelated.png")).unwrap(), b"keep");

    let input_path = dir.join("png/page-001.png");
    create_pdf(&input_path);
    let original = fs::read(&input_path).unwrap();
    assert_target(
        dir,
        &[
            "pdf",
            "render-pages",
            "--pdf-file",
            "png/page-001.png",
            "--output-dir",
            "png",
            "--dpi",
            "72",
        ],
        "rendered pages would overwrite the input PDF",
    );
    assert_eq!(fs::read(input_path).unwrap(), original);
}

#[test]
fn output_environment_failures_use_exit_code_255() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    fs::write(dir.join("out"), b"block the output directory").unwrap();
    let (code, stdout, stderr) = run(dir, APPLY);
    assert_eq!(code, 255, "{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("out/signed.pdf"), "{stderr}");
}

fn create_multi_page_pdf(path: &Path, page_count: u32, shared_resources: bool) {
    let mut document = Document::with_version("1.5");
    let pages_id = document.new_object_id();
    let shared_res_id = shared_resources.then(|| {
        let courier = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Courier",
        });
        document.add_object(dictionary! {
            "Font" => dictionary! { "F1" => courier },
        })
    });
    let mut kids = Vec::new();
    for page_index in 1..=page_count {
        let page_id = document.new_object_id();
        let body = format!("BT /F1 12 Tf 40 700 Td (Original page {page_index}) Tj ET\n");
        let content_id = document.add_object(Stream::new(Dictionary::new(), body.into_bytes()));
        let resources: Object = match shared_res_id {
            Some(id) => Object::Reference(id),
            None => Object::Dictionary(Dictionary::new()),
        };
        document.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => resources,
                "Contents" => content_id,
            }),
        );
        kids.push(page_id.into());
    }
    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_count as i64,
        }),
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(path).unwrap();
}

fn minimal_png_header(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffff_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    let mut data = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = Vec::from(&b"IHDR"[..]);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    data.extend_from_slice(&13_u32.to_be_bytes());
    data.extend_from_slice(&ihdr);
    data.extend_from_slice(&crc32(&ihdr).to_be_bytes());
    data
}

#[test]
fn rejects_symlink_and_dangling_symlink_outputs_and_preserves_stale_render_symlinks() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    let original = fs::read(dir.join("source.pdf")).unwrap();
    fs::create_dir(dir.join("out")).unwrap();

    symlink("../source.pdf", dir.join("out/signed.pdf")).unwrap();
    assert_target(dir, APPLY, "output must not refer to input file source.pdf");
    assert_eq!(fs::read(dir.join("source.pdf")).unwrap(), original);
    fs::remove_file(dir.join("out/signed.pdf")).unwrap();

    symlink("/nonexistent/target.pdf", dir.join("out/signed.pdf")).unwrap();
    assert_target(dir, APPLY, "output must not be a symlink");
    assert_eq!(fs::read(dir.join("source.pdf")).unwrap(), original);
    fs::remove_file(dir.join("out/signed.pdf")).unwrap();

    symlink(".", dir.join("link_here")).unwrap();
    change_manifest(dir, |manifest| {
        manifest["output"] = json!("link_here/source.pdf");
    });
    assert_target(dir, APPLY, "output must not refer to input file source.pdf");
    assert_eq!(fs::read(dir.join("source.pdf")).unwrap(), original);

    if has_poppler("pdftoppm") {
        fs::create_dir(dir.join("png")).unwrap();
        fs::write(dir.join("keep-target.png"), b"important").unwrap();
        symlink("../keep-target.png", dir.join("png/page-998.png")).unwrap();
        fs::write(dir.join("png/page-999.png"), b"stale").unwrap();
        run_json(
            dir,
            &[
                "pdf",
                "render-pages",
                "--pdf-file",
                "source.pdf",
                "--output-dir",
                "png",
                "--dpi",
                "72",
            ],
        );
        assert!(!dir.join("png/page-999.png").exists());
        assert!(
            fs::symlink_metadata(dir.join("png/page-998.png"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(dir.join("keep-target.png")).unwrap(), b"important");
    }
}

#[test]
fn supports_extensionless_images_and_rejects_oversized_headers_and_encrypted_pdfs() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);

    fs::copy(dir.join("signature.png"), dir.join("signature_blob")).unwrap();
    change_manifest(dir, |manifest| {
        manifest["operations"][0]["path"] = json!("signature_blob");
    });
    run_json(dir, APPLY);
    run_json(dir, VERIFY);

    fs::write(dir.join("bomb.png"), minimal_png_header(20_000, 20_000)).unwrap();
    change_manifest(dir, |manifest| {
        manifest["operations"][0]["path"] = json!("bomb.png");
    });
    assert_target(dir, APPLY, "bomb.png");

    let oversized_param = dir.join("oversized.txt");
    fs::write(&oversized_param, vec![b'a'; 1024 * 1024 + 16]).unwrap();
    let (code, _, stderr) = run(
        dir,
        &["pdf", "describe-pdf", "--pdf-file", "file://oversized.txt"],
    );
    assert_eq!(code, 252, "{stderr}");
    assert!(stderr.contains("exceeds maximum size"), "{stderr}");

    for (filename, user_password) in [("enc-empty.pdf", ""), ("enc-user.pdf", "secret")] {
        let encrypted_path = dir.join(filename);
        create_pdf(&encrypted_path);
        let mut document = Document::load(&encrypted_path).unwrap();
        document.trailer.set(
            "ID",
            vec![
                Object::string_literal(b"0123456789abcdef".as_slice()),
                Object::string_literal(b"0123456789abcdef".as_slice()),
            ],
        );
        let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V1 {
            document: &document,
            owner_password: "owner-password",
            user_password,
            permissions: lopdf::Permissions::PRINTABLE,
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        document.save(&encrypted_path).unwrap();

        let (code, stdout, stderr) = run(dir, &["pdf", "describe-pdf", "--pdf-file", filename]);
        assert_eq!(code, 254, "{filename}: {stderr}");
        assert!(stdout.is_empty(), "{stdout}");
    }
}

#[test]
fn preserves_existing_output_permissions_and_applies_umask_for_new_files() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);

    let probe = dir.join("umask-probe");
    fs::File::create(&probe).unwrap();
    let expected_default_mode = fs::metadata(&probe).unwrap().permissions().mode() & 0o777;

    run_json(dir, APPLY);
    let output_path = dir.join("out/signed.pdf");
    let created_mode = fs::metadata(&output_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(created_mode, expected_default_mode);

    fs::set_permissions(&output_path, fs::Permissions::from_mode(0o640)).unwrap();
    run_json(dir, APPLY);
    let preserved_mode = fs::metadata(&output_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(preserved_mode, 0o640);
}

#[test]
fn verify_detects_original_content_resource_and_pixel_tampering() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_multi_page_pdf(&dir.join("source.pdf"), 1, true);
    image::RgbImage::from_pixel(4, 3, image::Rgb([30, 60, 90]))
        .save(dir.join("opaque.png"))
        .unwrap();
    image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 180]))
        .save(dir.join("translucent.png"))
        .unwrap();
    let described = run_json(dir, DESCRIBE);
    let manifest = json!({
        "schema": 1,
        "source": "source.pdf",
        "output": "out/signed.pdf",
        "expected_source_sha256": described["Sha256"],
        "operations": [
            {"type": "image", "page": 1, "path": "opaque.png", "x": 50, "y": 50, "width": 40, "height": 30},
            {"type": "image", "page": 1, "path": "translucent.png", "x": 120, "y": 50, "width": 40, "height": 30},
            {"type": "text", "page": 1, "text": "Approved", "x": 50, "y": 30, "size": 10}
        ]
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    run_json(dir, APPLY);
    let clean_output = fs::read(dir.join("out/signed.pdf")).unwrap();
    run_json(dir, VERIFY);

    // 1. Modify original content stream bytes
    fs::write(dir.join("out/signed.pdf"), &clean_output).unwrap();
    edit_pdf(&dir.join("out/signed.pdf"), |document, page| {
        let contents = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap();
        let original_id = contents[1].as_reference().unwrap();
        document
            .get_object_mut(original_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .content = b"BT /F1 12 Tf 40 700 Td (Tampered page 1) Tj ET\n".to_vec();
    });
    assert_target(dir, VERIFY, "original content streams were modified");

    // 2. Insert an extra content stream before overlays
    fs::write(dir.join("out/signed.pdf"), &clean_output).unwrap();
    edit_pdf(&dir.join("out/signed.pdf"), |document, page| {
        let extra = document.add_object(Stream::new(Dictionary::new(), b"% injected\n".to_vec()));
        let mut array = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        array.insert(0, Object::Reference(extra));
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Contents", array);
    });
    assert_target(dir, VERIFY, "original content streams were modified");

    // 3. Tamper opaque image RGB pixel bytes
    fs::write(dir.join("out/signed.pdf"), &clean_output).unwrap();
    edit_pdf(&dir.join("out/signed.pdf"), |document, page| {
        let img_id = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"DPImg1")
            .unwrap()
            .as_reference()
            .unwrap();
        let stream = document
            .get_object_mut(img_id)
            .unwrap()
            .as_stream_mut()
            .unwrap();
        let mut rgb = stream.decompressed_content().unwrap();
        rgb[0] ^= 0xff;
        stream.set_plain_content(rgb);
        stream.compress().unwrap();
    });
    assert_target(
        dir,
        VERIFY,
        "operation 1 resource DPImg1 is missing or invalid",
    );

    // 4. Tamper translucent image SMask alpha bytes
    fs::write(dir.join("out/signed.pdf"), &clean_output).unwrap();
    edit_pdf(&dir.join("out/signed.pdf"), |document, page| {
        let img_id = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"DPImg2")
            .unwrap()
            .as_reference()
            .unwrap();
        let smask_id = document
            .get_object(img_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .dict
            .get(b"SMask")
            .unwrap()
            .as_reference()
            .unwrap();
        let smask = document
            .get_object_mut(smask_id)
            .unwrap()
            .as_stream_mut()
            .unwrap();
        let mut alpha = smask.decompressed_content().unwrap();
        alpha[0] = 0;
        smask.set_plain_content(alpha);
        smask.compress().unwrap();
    });
    assert_target(
        dir,
        VERIFY,
        "operation 2 resource DPImg2 is missing or invalid",
    );

    // 5. Inject /Decode array into image XObject dictionary without changing pixel stream
    fs::write(dir.join("out/signed.pdf"), &clean_output).unwrap();
    edit_pdf(&dir.join("out/signed.pdf"), |document, page| {
        let img_id = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"DPImg1")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_object_mut(img_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set(
                "Decode",
                vec![1.into(), 0.into(), 1.into(), 0.into(), 1.into(), 0.into()],
            );
    });
    assert_target(
        dir,
        VERIFY,
        "operation 1 resource DPImg1 is missing or invalid",
    );

    // 6. Modify existing page Resources
    fs::write(dir.join("out/signed.pdf"), &clean_output).unwrap();
    edit_pdf(&dir.join("out/signed.pdf"), |document, page| {
        document
            .get_dictionary_mut(page)
            .unwrap()
            .get_mut(b"Resources")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("ExtGState", dictionary! { "GS0" => Dictionary::new() });
    });
    assert_target(dir, VERIFY, "page Resources were modified");
}

#[test]
fn multi_page_apply_verify_render_and_untouched_page_integrity() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_multi_page_pdf(&dir.join("source.pdf"), 3, true);
    image::RgbaImage::from_pixel(12, 8, image::Rgba([20, 40, 60, 255]))
        .save(dir.join("sig.png"))
        .unwrap();
    let described = run_json(dir, DESCRIBE);
    assert_eq!(described["PageCount"], 3);

    let manifest = json!({
        "schema": 1,
        "source": "source.pdf",
        "output": "out/signed.pdf",
        "expected_source_sha256": described["Sha256"],
        "expected_page_count": 3,
        "operations": [
            {"type": "text", "page": 1, "text": "Cover initialed", "x": 72, "y": 72, "size": 10},
            {"type": "image", "page": 3, "path": "sig.png", "x": 300, "y": 120, "width": 90, "height": 60}
        ]
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();

    let report = run_json(dir, APPLY);
    assert_eq!(report["PageCount"], 3);
    assert_eq!(report["OperationCount"], 2);
    run_json(dir, VERIFY);

    // Confirm shared Resources on untouched page 2 did not gain DPFont or DPImg2
    let out_doc = Document::load(dir.join("out/signed.pdf")).unwrap();
    let page2 = out_doc.get_pages()[&2];
    let res2_ref = out_doc
        .get_dictionary(page2)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .as_reference()
        .unwrap();
    let res2 = out_doc.get_dictionary(res2_ref).unwrap();
    assert!(!res2.has(b"XObject"));
    assert!(!res2.get(b"Font").unwrap().as_dict().unwrap().has(b"DPFont"));

    if has_poppler("pdftoppm") {
        let rendered = run_json(
            dir,
            &[
                "pdf",
                "render-pages",
                "--pdf-file",
                "out/signed.pdf",
                "--output-dir",
                "rendered",
                "--dpi",
                "72",
            ],
        );
        assert_eq!(rendered["PageCount"], 3);
        for name in ["page-001.png", "page-002.png", "page-003.png"] {
            assert!(dir.join("rendered").join(name).is_file(), "missing {name}");
        }
    }

    // Tamper untouched page 2 content stream and verify failure
    let mut doc = Document::load(dir.join("out/signed.pdf")).unwrap();
    let page2 = doc.get_pages()[&2];
    let content2 = doc
        .get_dictionary(page2)
        .unwrap()
        .get(b"Contents")
        .unwrap()
        .as_reference()
        .unwrap();
    doc.get_object_mut(content2)
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .content = b"BT /F1 12 Tf 40 700 Td (Altered page 2) Tj ET\n".to_vec();
    doc.save(dir.join("out/signed.pdf")).unwrap();
    assert_target(
        dir,
        VERIFY,
        "page 2: original content streams were modified",
    );
}

#[test]
fn pdf_boundary_cases_chained_references_real_rotate_and_precision_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let source = dir.join("source.pdf");
    create_pdf(&source);

    // Chained indirect reference MediaBox, high-precision A4 dimensions, UserUnit 4/3, Real Rotate 90.0
    edit_pdf(&source, |document, page| {
        let box_array = document.add_object(vec![
            Object::Real(0.0),
            Object::Real(0.0),
            Object::Real(595.2755905511812),
            Object::Real(841.8897637795276),
        ]);
        let box_hop = document.add_object(Object::Reference(box_array));
        let dict = document.get_dictionary_mut(page).unwrap();
        dict.set("MediaBox", Object::Reference(box_hop));
        dict.set("Rotate", Object::Real(90.0));
        dict.set("UserUnit", Object::Real(1.3333333333333333));
    });

    let described = run_json(dir, &[DESCRIBE, &["--page-geometry"]].concat());
    assert_eq!(described["Pages"][0]["Rotation"], 90);
    let manifest = json!({
        "schema": 1,
        "source": "source.pdf",
        "output": "out/signed.pdf",
        "expected_source_sha256": described["Sha256"],
        "operations": [
            {"type": "text", "page": 1, "text": "Precision OK", "x": 40, "y": 40, "size": 0.0001}
        ]
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    run_json(dir, APPLY);
    run_json(dir, VERIFY);

    // Non-integer Real Rotate
    create_pdf(&source);
    edit_pdf(&source, |document, page| {
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Rotate", Object::Real(90.5));
    });
    assert_target(dir, DESCRIBE, "Rotate must be an integer multiple of 90");

    // Disjoint CropBox
    create_pdf(&source);
    edit_pdf(&source, |document, page| {
        document.get_dictionary_mut(page).unwrap().set(
            "CropBox",
            vec![700.into(), 800.into(), 900.into(), 1000.into()],
        );
    });
    assert_target(dir, DESCRIBE, "CropBox does not intersect MediaBox");

    // Non-positive UserUnit
    create_pdf(&source);
    edit_pdf(&source, |document, page| {
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("UserUnit", 0);
    });
    assert_target(dir, DESCRIBE, "UserUnit must be positive");

    // Indirect reference cycle in MediaBox
    create_pdf(&source);
    edit_pdf(&source, |document, page| {
        let id_a = document.new_object_id();
        let id_b = document.new_object_id();
        document.objects.insert(id_a, Object::Reference(id_b));
        document.objects.insert(id_b, Object::Reference(id_a));
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("MediaBox", Object::Reference(id_a));
    });
    assert_target(dir, DESCRIBE, "cycle while resolving indirect reference");

    // Inherited Parent cycle
    create_pdf(&source);
    edit_pdf(&source, |document, page| {
        let parent_a = document.new_object_id();
        let parent_b = document.new_object_id();
        document.objects.insert(
            parent_a,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => parent_b,
            }),
        );
        document.objects.insert(
            parent_b,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => parent_a,
            }),
        );
        let dict = document.get_dictionary_mut(page).unwrap();
        dict.remove(b"MediaBox");
        dict.set("Parent", parent_a);
    });
    assert_target(dir, DESCRIBE, "cycle while resolving inherited MediaBox");
}

#[test]
fn cli_flags_crlf_single_stdin_broken_pipe_table_and_pdftoppm_stderr() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_multi_page_pdf(&dir.join("source.pdf"), 2, false);

    // Help after boolean flags
    for args in [
        vec!["--debug", "help"],
        vec!["pdf", "describe-pdf", "--page-geometry", "help"],
    ] {
        let (code, stdout, _) = run(dir, &args);
        assert_eq!(code, 0, "{args:?}");
        assert!(stdout.contains("Usage: document-packet"), "{stdout}");
    }

    // --no-page-geometry / --page-geometry override symmetry
    let omitted = run_json(
        dir,
        &[
            "pdf",
            "describe-pdf",
            "--pdf-file",
            "source.pdf",
            "--page-geometry",
            "--no-page-geometry",
        ],
    );
    assert!(omitted["Pages"][0].get("Geometry").is_none());

    let included = run_json(
        dir,
        &[
            "pdf",
            "describe-pdf",
            "--pdf-file",
            "source.pdf",
            "--no-page-geometry",
            "--page-geometry",
        ],
    );
    assert!(included["Pages"][0].get("Geometry").is_some());

    // --debug / --no-debug symmetry
    let (code, _, stderr_off) = run(
        dir,
        &[
            "--debug",
            "--no-debug",
            "pdf",
            "describe-pdf",
            "--pdf-file",
            "source.pdf",
        ],
    );
    assert_eq!(code, 0);
    assert!(!stderr_off.contains("debug: argv"), "{stderr_off}");

    let (code, _, stderr_on) = run(
        dir,
        &[
            "--no-debug",
            "--debug",
            "pdf",
            "describe-pdf",
            "--pdf-file",
            "source.pdf",
        ],
    );
    assert_eq!(code, 0);
    assert!(stderr_on.contains("debug: argv"), "{stderr_on}");

    // CRLF file:// parameter
    fs::write(dir.join("crlf.txt"), "source.pdf\r\n").unwrap();
    let crlf_described = run_json(
        dir,
        &["pdf", "describe-pdf", "--pdf-file", "file://crlf.txt"],
    );
    assert_eq!(crlf_described["PageCount"], 2);

    // Duplicate stdin parameter file rejected with exit 252
    let duplicate_stdin = run_with_socket_stdin(
        dir,
        &[
            "pdf",
            "render-pages",
            "--pdf-file",
            "file:///dev/stdin",
            "--output-dir",
            "file:///dev/stdin",
        ],
        "source.pdf\n",
    );
    assert_eq!(duplicate_stdin.status.code(), Some(252));
    assert!(
        String::from_utf8_lossy(&duplicate_stdin.stderr)
            .contains("stdin parameter file can only be used once")
    );

    // --output table structure with multi-page Geometry titles
    let (code, table_out, stderr) = run(
        dir,
        &[
            "--output",
            "table",
            "pdf",
            "describe-pdf",
            "--pdf-file",
            "source.pdf",
            "--page-geometry",
        ],
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(table_out.contains("DescribePdf"), "{table_out}");
    assert!(table_out.contains("Geometry (Page 1)"), "{table_out}");
    assert!(table_out.contains("Geometry (Page 2)"), "{table_out}");

    // --output text with multibyte and tab-containing filename
    fs::copy(dir.join("source.pdf"), dir.join("契約\t書.pdf")).unwrap();
    let (code, text_out, stderr) = run(
        dir,
        &[
            "--output",
            "text",
            "pdf",
            "describe-pdf",
            "--pdf-file",
            "契約\t書.pdf",
        ],
    );
    assert_eq!(code, 0, "{stderr}");
    let first_line = text_out.lines().next().unwrap();
    assert!(first_line.starts_with(r"契約\t書.pdf	"), "{first_line}");
    assert_eq!(first_line.split('\t').count(), 4, "{first_line}");

    // BrokenPipe on closed stdout exits 0 without panicking
    let mut child = Command::new(env!("CARGO_BIN_EXE_document-packet"))
        .current_dir(dir)
        .args([
            "--output",
            "table",
            "pdf",
            "describe-pdf",
            "--pdf-file",
            "source.pdf",
            "--page-geometry",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let pipe_output = child.wait_with_output().unwrap();
    let pipe_stderr = String::from_utf8_lossy(&pipe_output.stderr);
    assert_eq!(pipe_output.status.code(), Some(0), "{pipe_stderr}");
    assert!(!pipe_stderr.contains("panicked at"), "{pipe_stderr}");

    // pdftoppm failure keeps stdout clean and includes stderr summary
    use std::os::unix::fs::PermissionsExt;
    let fake_bin = dir.join("fake-bin");
    fs::create_dir(&fake_bin).unwrap();
    let fake_pdftoppm = fake_bin.join("pdftoppm");
    fs::write(
        &fake_pdftoppm,
        "#!/bin/sh\nprintf 'noisy stdout that must not leak\\n'\nprintf 'Syntax Error: broken xref\\nFatal render failure\\n' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&fake_pdftoppm, fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let failed_render = Command::new(env!("CARGO_BIN_EXE_document-packet"))
        .current_dir(dir)
        .env("PATH", path_env)
        .args([
            "pdf",
            "render-pages",
            "--pdf-file",
            "source.pdf",
            "--output-dir",
            "failed-pages",
        ])
        .output()
        .unwrap();
    assert_eq!(failed_render.status.code(), Some(254));
    assert!(
        failed_render.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&failed_render.stdout)
    );
    let failed_stderr = String::from_utf8_lossy(&failed_render.stderr);
    assert!(
        failed_stderr.contains("Syntax Error: broken xref; Fatal render failure"),
        "{failed_stderr}"
    );
}

#[test]
fn golden_packet_output_sha256_is_byte_stable() {
    const EXPECTED_SOURCE_SHA256: &str =
        "cff899c7023c7cbc93399c55d6c756e115769e058c85c4580d1a80e1a0a36ff4";
    const EXPECTED_OUTPUT_SHA256: &str =
        "2b993e119cd67a990aacd4091d7e381a5d54a82c7f4279d671167db4c14b84e5";

    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let source_sha = packet(dir);
    assert_eq!(source_sha, EXPECTED_SOURCE_SHA256);

    change_manifest(dir, |manifest| {
        manifest["expected_output_sha256"] = json!(EXPECTED_OUTPUT_SHA256);
    });
    let report = run_json(dir, APPLY);
    assert_eq!(report["SourceSha256"], EXPECTED_SOURCE_SHA256);
    assert_eq!(report["OutputSha256"], EXPECTED_OUTPUT_SHA256);
    assert_eq!(report["OutputBytes"], 1334);
    assert_eq!(run_json(dir, VERIFY), report);
}
