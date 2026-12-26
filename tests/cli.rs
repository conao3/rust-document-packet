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
    assert!(stdout.ends_with("\t1\t2\ttrue\tfalse\n"), "{stdout}");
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
    assert_code(directory, args, 254, needle);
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
    let mut pinned_report = report.clone();
    pinned_report["OutputShaPinned"] = json!(true);
    assert_eq!(run_json(directory.path(), VERIFY), pinned_report);
    assert_eq!(run_json(directory.path(), APPLY), pinned_report);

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
fn renders_pages_keeps_untracked_files_and_protects_input() {
    if !has_poppler("pdftoppm") {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_pdf(&dir.join("-source.pdf"));
    fs::create_dir(dir.join("png")).unwrap();
    fs::write(dir.join("png/page-999.png"), b"keep").unwrap();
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
    let described = run_json(dir, &["pdf", "describe-pdf", "--pdf-file=-source.pdf"]);
    assert_eq!(report["Sha256"], described["Sha256"]);
    assert_eq!(fs::read(dir.join("png/page-999.png")).unwrap(), b"keep");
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

#[test]
fn rejects_symlink_and_dangling_symlink_outputs_and_preserves_render_symlinks() {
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

    // Both images are valid, so only the dimension limit can reject the wider one.
    for width in [16_384, 16_385] {
        image::RgbImage::new(width, 1)
            .save(dir.join(format!("{width}.png")))
            .unwrap();
    }
    change_manifest(dir, |manifest| {
        manifest["operations"][0]["path"] = json!("16384.png");
    });
    run_json(dir, APPLY);
    change_manifest(dir, |manifest| {
        manifest["operations"][0]["path"] = json!("16385.png");
    });
    assert_target(dir, APPLY, "16385.png: Image size exceeds limit");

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
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let pipe_output = Command::new(env!("CARGO_BIN_EXE_document-packet"))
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
        .stdout(writer)
        .output()
        .unwrap();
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
fn output_format_reads_parameter_files_once_and_conceals_their_content() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_pdf(&dir.join("source.pdf"));
    fs::write(dir.join("text.txt"), "text\r\n").unwrap();
    fs::write(dir.join("secret.txt"), "hunter2\n").unwrap();

    let literal = run(dir, &[&["--output", "text"], DESCRIBE].concat());
    assert_eq!(literal.0, 0, "{}", literal.2);
    for format in [
        &["--output", "file://text.txt"][..],
        &["--output=file://text.txt"],
    ] {
        assert_eq!(run(dir, &[format, DESCRIBE].concat()), literal);
        assert_eq!(run(dir, &[DESCRIBE, format].concat()), literal);
        // Syntax errors use the format of the parameter file.
        let (code, _, stderr) = run(dir, &[format, &["pdf", "describe-pdf"]].concat());
        assert_eq!(code, 252, "{stderr}");
        assert!(stderr.starts_with("error: "), "{stderr}");
    }

    for (format, needle) in [
        ("file://secret.txt", "must be json, text, or table"),
        ("file://missing.txt", "missing.txt: No such file"),
    ] {
        let args = [&["--debug", "--output", format], DESCRIBE].concat();
        let (code, stdout, stderr) = run(dir, &args);
        assert_eq!(code, 252, "{stderr}");
        assert!(stdout.is_empty(), "{stdout}");
        assert!(stderr.contains(needle), "{stderr}");
        assert!(!stderr.contains("hunter2"), "{stderr}");
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert_eq!(error["Error"]["Code"], "Usage");
    }

    let stdin_format = ["--output", "file:///dev/stdin"];
    let output = run_with_socket_stdin(dir, &[&stdin_format, DESCRIBE].concat(), "text\n");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), literal.1);
    let output = run_with_socket_stdin(
        dir,
        &[
            &stdin_format[..],
            &["pdf", "describe-pdf", "--pdf-file", "file:///dev/stdin"],
        ]
        .concat(),
        "text\n",
    );
    assert_eq!(output.status.code(), Some(252));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("stdin parameter file can only be used once")
    );
}

#[test]
fn table_output_reads_a_fifo_parameter_once() {
    use std::time::{Duration, Instant};

    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_pdf(&dir.join("source.pdf"));
    let fifo = dir.join("once");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_document-packet"))
        .current_dir(dir)
        .args(["--output", "table", "pdf", "describe-pdf"])
        .args(["--pdf-file", "file://once"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    fs::write(&fifo, "source.pdf\n").unwrap();
    // A second read of the FIFO would block forever.
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the parameter file was read again");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let table = String::from_utf8(output.stdout).unwrap();
    assert!(table.contains("DescribePdf"), "{table}");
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

fn assert_code(directory: &Path, args: &[&str], expected: i32, needle: &str) {
    let (code, stdout, stderr) = run(directory, args);
    assert_eq!(code, expected, "{args:?}: {stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains(needle), "missing {needle:?} in {stderr:?}");
}

/// Upgrades the manifest to schema 2, pins the current source, and replaces the operations.
fn use_schema_2(directory: &Path, operations: Value) {
    let source = run_json(directory, DESCRIBE);
    change_manifest(directory, |manifest| {
        manifest["schema"] = json!(2);
        manifest["expected_source_sha256"] = source["Sha256"].clone();
        manifest["operations"] = operations;
    });
}

fn resource<'a>(document: &'a Document, category: &str, name: &str) -> &'a Object {
    let page = document.get_pages()[&1];
    document
        .get_dictionary(page)
        .and_then(|page| page.get(b"Resources"))
        .and_then(Object::as_dict)
        .and_then(|resources| resources.get(category.as_bytes()))
        .and_then(Object::as_dict)
        .and_then(|category| category.get(name.as_bytes()))
        .unwrap()
}

/// Renders page 1 of the output at 72 dpi.
fn render_output(directory: &Path) -> image::RgbImage {
    run_json(
        directory,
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
    image::open(directory.join("rendered/page-001.png"))
        .unwrap()
        .into_rgb8()
}

fn assert_color(image: &image::RgbImage, x: u32, y: u32, expected: [u8; 3], context: &str) {
    let actual = image.get_pixel(x, y).0;
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(&actual, expected)| actual.abs_diff(expected) <= 12),
        "{context}: pixel ({x}, {y}) is {actual:?}, expected {expected:?}"
    );
}

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
const BLACK: [u8; 3] = [0, 0, 0];
const WHITE: [u8; 3] = [255, 255, 255];

/// Red, green, blue and yellow quadrants in reading order.
fn quadrants(width: u32, height: u32) -> image::RgbImage {
    image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb(match (x < width / 2, y < height / 2) {
            (true, true) => RED,
            (false, true) => GREEN,
            (true, false) => BLUE,
            (false, false) => YELLOW,
        })
    })
}

fn jpeg_with_orientation(image: &image::DynamicImage, orientation: u8) -> Vec<u8> {
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 95)
        .encode_image(image)
        .unwrap();
    let mut exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
    exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0]);
    let mut bytes = encoded[..2].to_vec();
    bytes.extend_from_slice(&[0xff, 0xe1]);
    bytes.extend_from_slice(&(exif.len() as u16 + 2).to_be_bytes());
    bytes.extend_from_slice(&exif);
    bytes.extend_from_slice(&encoded[2..]);
    bytes
}

#[test]
fn golden_schema_2_output_sha256_is_byte_stable() {
    const EXPECTED_OUTPUT_SHA256: &str =
        "3199cdeab19968ad79aef172870dcf594bdc957c4d509166688a9ed8ad08348c";

    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    fs::copy(font_fixture(), dir.join("boxes.ttf")).unwrap();
    use_schema_2(
        dir,
        json!([
            {"type": "image", "page": 1, "path": "signature.png", "x": 100, "y": 200, "width": 120, "height": 60},
            {"type": "text", "page": 1, "text": "Date: 2026/08/28", "x": 100, "y": 180, "size": 9},
            {"type": "text", "page": 1, "text": "署名 OA", "x": 100, "y": 160, "font": "boxes.ttf"}
        ]),
    );
    change_manifest(dir, |manifest| {
        manifest["expected_output_sha256"] = json!(EXPECTED_OUTPUT_SHA256);
    });
    let report = run_json(dir, APPLY);
    assert_eq!(report["OutputShaPinned"], true);
    assert_eq!(report["Warnings"], json!([]));
    assert_eq!(run_json(dir, VERIFY), report);
}

fn font_fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/boxes.ttf")
}

#[test]
fn check_manifest_predicts_the_output_without_writing() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    let check = &[
        "manifest",
        "check-manifest",
        "--manifest-file",
        "manifest.json",
    ];
    let checked = run_json(dir, check);
    assert!(!dir.join("out").exists());
    assert_eq!(checked["SourceShaPinned"], true);
    assert_eq!(checked["OutputShaPinned"], false);
    assert_eq!(run_json(dir, APPLY), checked);

    change_manifest(dir, |manifest| manifest["max_output_bytes"] = json!(200));
    assert_target(dir, check, "output is too large");
    change_manifest(dir, |manifest| manifest["expected_sha"] = json!("typo"));
    assert_target(dir, check, "unknown field `expected_sha`");
}

#[test]
fn describe_schema_prints_a_json_schema() {
    let directory = tempfile::tempdir().unwrap();
    let schema = run_json(directory.path(), &["manifest", "describe-schema"]);
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(schema["additionalProperties"], false);
}

#[test]
fn signed_sources_require_an_opt_in() {
    type Edit = fn(&mut Document, lopdf::ObjectId);
    let edits: [Edit; 3] = [
        |document, _| {
            let form = document.add_object(dictionary! { "SigFlags" => 3 });
            document.catalog_mut().unwrap().set("AcroForm", form);
        },
        |document, _| {
            document.add_object(dictionary! { "Type" => "Sig" });
        },
        |document, _| {
            document.add_object(dictionary! {
                "FT" => "Sig",
                "V" => dictionary! {
                    "ByteRange" => vec![0.into(), 1.into()],
                    "Contents" => Object::string_literal("x"),
                },
            });
        },
    ];
    for edit in edits {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        packet(dir);
        edit_pdf(&dir.join("source.pdf"), edit);
        let source = run_json(dir, DESCRIBE);
        change_manifest(dir, |manifest| {
            manifest["expected_source_sha256"] = source["Sha256"].clone();
        });
        assert_target(dir, APPLY, "digitally signed");
        assert!(!dir.join("out").exists());
        change_manifest(dir, |manifest| {
            manifest["allow_invalidating_signatures"] = json!(true);
        });
        let report = run_json(dir, APPLY);
        assert_eq!(
            report["Warnings"],
            json!(["digital signatures of the source are invalid in the output"])
        );
        assert_eq!(run_json(dir, VERIFY), report);
    }

    // An empty signature field is not a signature.
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    edit_pdf(&dir.join("source.pdf"), |document, _| {
        document.add_object(dictionary! { "FT" => "Sig", "T" => Object::string_literal("s") });
    });
    let source = run_json(dir, DESCRIBE);
    change_manifest(dir, |manifest| {
        manifest["expected_source_sha256"] = source["Sha256"].clone();
    });
    assert_eq!(run_json(dir, APPLY)["Warnings"], json!([]));
}

#[test]
fn warns_about_overlays_outside_the_visible_box() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    change_manifest(dir, |manifest| {
        manifest["operations"] = json!([
            {"type": "image", "page": 1, "path": "signature.png", "x": 0, "y": 0, "width": 612, "height": 792},
            {"type": "image", "page": 1, "path": "signature.png", "x": 600, "y": 0, "width": 20, "height": 20},
            {"type": "text", "page": 1, "text": "gone", "x": 10, "y": 800},
            {"type": "text", "page": 1, "text": "WWWWWWWWWW", "x": 550, "y": 100}
        ]);
    });
    let report = run_json(dir, APPLY);
    assert_eq!(
        report["Warnings"],
        json!([
            "page 1: operation 2 extends beyond the VisibleBox",
            "page 1: operation 3 lies outside the VisibleBox",
            "page 1: operation 4 extends beyond the VisibleBox"
        ])
    );
    let (code, stdout, _) = run(dir, &[&["--output", "text"], VERIFY].concat());
    assert_eq!(code, 0);
    assert!(
        stdout.contains("\nWARNINGS\tpage 1: operation 2"),
        "{stdout}"
    );
}

#[test]
fn schema_2_isolates_unbalanced_content_and_draws_black_text() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    fs::copy(font_fixture(), dir.join("boxes.ttf")).unwrap();
    edit_pdf(&dir.join("source.pdf"), |document, page| {
        let content = b"q Q Q q q 1 0 0 rg 0.1 0 0 0.1 0 0 cm";
        let id = document.add_object(Stream::new(Dictionary::new(), content.to_vec()));
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Contents", id);
    });
    use_schema_2(
        dir,
        json!([
            {"type": "text", "page": 1, "text": "署", "x": 100, "y": 100, "size": 100, "font": "boxes.ttf"},
            {"type": "text", "page": 1, "text": "O'Brien `q`", "x": 100, "y": 300, "size": 20}
        ]),
    );
    let report = run_json(dir, APPLY);
    assert_eq!(
        report["Warnings"],
        json!([
            "page 1: original content has 2 unmatched q and 1 unmatched Q operators; the output compensates"
        ])
    );
    let document = Document::load(dir.join("out/signed.pdf")).unwrap();
    let page = document.get_pages()[&1];
    let contents = String::from_utf8(document.get_page_content(page)).unwrap();
    assert!(
        contents.split_whitespace().take(3).eq(["q", "q", "q"]),
        "{contents}"
    );
    assert!(contents.contains("cm\n\nQ\nQ\nQ\n"), "{contents}");

    if has_poppler("pdftoppm") {
        // The box glyph covers 100x80 points above the baseline.
        let image = render_output(dir);
        assert_color(&image, 105, 792 - 105, BLACK, "glyph");
        assert_color(&image, 195, 792 - 175, BLACK, "glyph");
        assert_color(&image, 150, 792 - 185, WHITE, "above glyph");
    }
    if has_poppler("pdftotext") {
        let extracted = Command::new("pdftotext")
            .args(["-enc", "UTF-8", "out/signed.pdf", "-"])
            .current_dir(dir)
            .output()
            .unwrap();
        let text = String::from_utf8(extracted.stdout).unwrap();
        assert!(text.contains("O'Brien `q`"), "{text}");
        assert!(text.contains('署'), "{text}");
    }

    // A state operator that is injected into the isolating stream is detected.
    edit_pdf(&dir.join("out/signed.pdf"), |document, page| {
        let id = document
            .get_dictionary(page)
            .and_then(|page| page.get(b"Contents"))
            .and_then(Object::as_array)
            .unwrap()[0]
            .as_reference()
            .unwrap();
        document
            .get_object_mut(id)
            .and_then(Object::as_stream_mut)
            .unwrap()
            .set_plain_content(b"q\n".to_vec());
    });
    assert_target(dir, VERIFY, "original content streams were modified");
}

#[test]
fn schema_2_embeds_and_verifies_font_subsets() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    fs::copy(font_fixture(), dir.join("boxes.ttf")).unwrap();
    use_schema_2(
        dir,
        json!([
            {"type": "text", "page": 1, "text": "署名", "x": 50, "y": 50, "font": "boxes.ttf"},
            {"type": "text", "page": 1, "text": "plain", "x": 50, "y": 70},
            {"type": "text", "page": 1, "text": "A O", "x": 50, "y": 90, "font": "./boxes.ttf"}
        ]),
    );
    run_json(dir, APPLY);
    run_json(dir, VERIFY);
    let output = dir.join("out/signed.pdf");
    let document = Document::load(&output).unwrap();
    let font = document
        .get_dictionary(
            resource(&document, "Font", "DPFont")
                .as_reference()
                .unwrap(),
        )
        .unwrap();
    assert_eq!(font.get(b"Subtype").unwrap().as_name().unwrap(), b"Type0");
    let to_unicode = font.get(b"ToUnicode").unwrap().as_reference().unwrap();

    edit_pdf(&output, |document, _| {
        let stream = document
            .get_object_mut(to_unicode)
            .and_then(Object::as_stream_mut)
            .unwrap();
        let cmap = String::from_utf8(stream.get_plain_content().unwrap()).unwrap();
        assert!(cmap.contains("<7F72>"), "{cmap}");
        stream.set_plain_content(cmap.replace("<7F72>", "<0041>").into_bytes());
    });
    assert_target(
        dir,
        VERIFY,
        "operation 1 resource DPFont is missing or invalid",
    );

    change_manifest(dir, |manifest| {
        manifest["operations"][0]["text"] = json!("契約");
    });
    assert_target(dir, APPLY, "font has no glyph for U+5951");
    change_manifest(dir, |manifest| {
        manifest["operations"][0]["text"] = json!("署名");
        manifest["output"] = json!("boxes.ttf");
    });
    assert_target(dir, APPLY, "output must not refer to input file boxes.ttf");
}

#[test]
fn schema_2_shares_images_and_keeps_jpeg_and_gray_data() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    let photo = image::DynamicImage::ImageRgb8(quadrants(64, 64));
    fs::write(dir.join("photo.jpg"), jpeg_with_orientation(&photo, 1)).unwrap();
    fs::write(dir.join("copy.jpg"), jpeg_with_orientation(&photo, 3)).unwrap();
    image::GrayImage::from_pixel(8, 8, image::Luma([128]))
        .save(dir.join("gray.png"))
        .unwrap();
    let place = |path: &str, x: u32| json!({"type": "image", "page": 1, "path": path, "x": x, "y": 100, "width": 50, "height": 50});
    use_schema_2(
        dir,
        json!([
            place("photo.jpg", 0),
            place("photo.jpg", 100),
            place("copy.jpg", 200),
            place("gray.png", 300)
        ]),
    );
    run_json(dir, APPLY);
    run_json(dir, VERIFY);
    let output = dir.join("out/signed.pdf");
    let document = Document::load(&output).unwrap();
    let id = |name| resource(&document, "XObject", name).as_reference().unwrap();
    assert_eq!(id("DPImg1"), id("DPImg2"));
    assert_eq!(id("DPImg1"), id("DPImg3"));
    let stream = |name| document.get_object(id(name)).unwrap().as_stream().unwrap();
    assert_eq!(stream("DPImg1").filters().unwrap(), [b"DCTDecode"]);
    assert!(
        !stream("DPImg1")
            .content
            .windows(4)
            .any(|bytes| bytes == b"Exif")
    );
    let color_space = stream("DPImg4").dict.get(b"ColorSpace").unwrap();
    assert_eq!(color_space.as_name().unwrap(), b"DeviceGray");

    let jpeg = id("DPImg1");
    edit_pdf(&output, |document, _| {
        let stream = document
            .get_object_mut(jpeg)
            .and_then(Object::as_stream_mut)
            .unwrap();
        let last = stream.content.len() - 3;
        stream.content[last] ^= 1;
    });
    assert_target(
        dir,
        VERIFY,
        "operation 1 resource DPImg1 is missing or invalid",
    );
}

#[test]
fn verify_checks_every_placement_of_shared_images() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    for (name, value) in [("a.png", 10), ("b.png", 20)] {
        image::RgbImage::from_pixel(8, 8, image::Rgb([value; 3]))
            .save(dir.join(name))
            .unwrap();
    }
    let place = |path: &str, x: u32| json!({"type": "image", "page": 1, "path": path, "x": x, "y": 100, "width": 50, "height": 50});
    use_schema_2(
        dir,
        json!([
            place("a.png", 0),
            place("a.png", 100),
            place("b.png", 200),
            place("b.png", 300)
        ]),
    );
    run_json(dir, APPLY);
    run_json(dir, VERIFY);
    let output = dir.join("out/signed.pdf");
    let clean_output = fs::read(&output).unwrap();
    // Each redirected name points to an object that an earlier placement matched or will match.
    for (name, other, needle) in [
        ("DPImg2", "DPImg3", "operation 2 resource DPImg2"),
        ("DPImg3", "DPImg1", "operation 3 resource DPImg3"),
        ("DPImg4", "DPImg1", "operation 4 resource DPImg4"),
    ] {
        fs::write(&output, &clean_output).unwrap();
        edit_pdf(&output, |document, page| {
            let target = resource(document, "XObject", other).clone();
            document
                .get_dictionary_mut(page)
                .and_then(|page| page.get_mut(b"Resources"))
                .and_then(Object::as_dict_mut)
                .and_then(|resources| resources.get_mut(b"XObject"))
                .and_then(Object::as_dict_mut)
                .unwrap()
                .set(name, target);
        });
        assert_target(dir, VERIFY, needle);
    }
}

#[test]
fn schema_2_applies_exif_orientation() {
    if !has_poppler("pdftoppm") {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    packet(dir);
    let upright = image::DynamicImage::ImageRgb8(quadrants(64, 32));
    for orientation in 1..=8 {
        // Stores the image so that applying the orientation makes it upright.
        let stored = match orientation {
            1 => upright.clone(),
            2 => upright.fliph(),
            3 => upright.rotate180(),
            4 => upright.flipv(),
            5 => upright.rotate90().fliph(),
            6 => upright.rotate270(),
            7 => upright.rotate90().flipv(),
            _ => upright.rotate90(),
        };
        fs::write(
            dir.join("photo.jpg"),
            jpeg_with_orientation(&stored, orientation),
        )
        .unwrap();
        use_schema_2(
            dir,
            json!([{"type": "image", "page": 1, "path": "photo.jpg", "x": 100, "y": 392, "width": 200, "height": 100}]),
        );
        run_json(dir, APPLY);
        run_json(dir, VERIFY);
        let image = render_output(dir);
        let context = format!("orientation {orientation}");
        for (x, y, color) in [
            (150, 325, RED),
            (250, 325, GREEN),
            (150, 375, BLUE),
            (250, 375, YELLOW),
        ] {
            assert_color(&image, x, y, color, &context);
        }
        assert_color(&image, 90, 350, WHITE, &context);
        assert_color(&image, 200, 290, WHITE, &context);
    }
}

#[test]
fn display_coordinates_place_overlays_upright_on_rotated_pages() {
    if !has_poppler("pdftoppm") {
        return;
    }
    for rotation in [0, 90, 180, 270] {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        packet(dir);
        fs::copy(font_fixture(), dir.join("boxes.ttf")).unwrap();
        quadrants(40, 20).save(dir.join("quadrants.png")).unwrap();
        edit_pdf(&dir.join("source.pdf"), |document, page| {
            let dict = document.get_dictionary_mut(page).unwrap();
            dict.set("Rotate", rotation);
            dict.set("UserUnit", 2);
            dict.set(
                "CropBox",
                vec![50.into(), 60.into(), 250.into(), 360.into()],
            );
        });
        use_schema_2(
            dir,
            json!([
                {"type": "image", "page": 1, "path": "quadrants.png", "x": 40, "y": 20, "width": 200, "height": 100},
                {"type": "text", "page": 1, "text": "署", "x": 40, "y": 200, "size": 100, "font": "boxes.ttf"}
            ]),
        );
        change_manifest(dir, |manifest| {
            manifest["coordinate_space"] = json!("display");
        });
        assert_eq!(run_json(dir, APPLY)["Warnings"], json!([]));
        run_json(dir, VERIFY);
        run_json(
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
        let full = image::open(dir.join("rendered/page-001.png"))
            .unwrap()
            .into_rgb8();
        // pdftoppm draws the MediaBox, so the CropBox is located on the rotated page.
        let scale = full.width().max(full.height()) as f64 / 792.0;
        let (left, bottom, width, height) = match rotation {
            0 => (50.0, 60.0, 200.0, 300.0),
            90 => (60.0, 612.0 - 250.0, 300.0, 200.0),
            180 => (612.0 - 250.0, 792.0 - 360.0, 200.0, 300.0),
            _ => (792.0 - 360.0, 50.0, 300.0, 200.0),
        };
        let page_height = f64::from(full.height()) / scale;
        let context = format!("rotation {rotation} of {width}x{height}");
        for (x, y, color) in [
            (90.0, 95.0, RED),
            (190.0, 95.0, GREEN),
            (90.0, 45.0, BLUE),
            (190.0, 45.0, YELLOW),
            (30.0, 70.0, WHITE),
            (50.0, 210.0, BLACK),
            (130.0, 270.0, BLACK),
            (90.0, 290.0, WHITE),
        ] {
            // Two display points are one user space unit.
            let column = (left + x / 2.0) * scale;
            let row = (page_height - bottom - y / 2.0) * scale;
            assert_color(&full, column as u32, row as u32, color, &context);
        }
    }
}

#[test]
fn render_removes_only_unchanged_files_of_the_previous_render() {
    if !has_poppler("pdftoppm") {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_multi_page_pdf(&dir.join("long.pdf"), 4, true);
    create_multi_page_pdf(&dir.join("short.pdf"), 1, true);
    let render = |pdf| {
        [
            "pdf",
            "render-pages",
            "--pdf-file",
            pdf,
            "--output-dir",
            "png",
            "--dpi",
            "72",
        ]
    };
    run_json(dir, &render("long.pdf"));
    fs::write(dir.join("png/page-003.png"), b"edited").unwrap();
    fs::write(dir.join("png/page-009.png"), b"foreign").unwrap();
    run_json(dir, &render("short.pdf"));
    let mut names = fs::read_dir(dir.join("png"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        [
            "page-001.png",
            "page-003.png",
            "page-009.png",
            "page.manifest.json"
        ]
    );

    fs::write(dir.join("png/page.manifest.json"), b"{\"mine\": 1}").unwrap();
    assert_target(dir, &render("long.pdf"), "not a render tracking file");
    assert_eq!(
        fs::read(dir.join("png/page.manifest.json")).unwrap(),
        b"{\"mine\": 1}"
    );
}

#[test]
fn render_timeout_stops_pdftoppm() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_pdf(&dir.join("source.pdf"));
    fs::create_dir(dir.join("bin")).unwrap();
    let fake = dir.join("bin/pdftoppm");
    fs::write(&fake, "#!/bin/sh\nexec sleep 60\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let started = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_document-packet"))
        .current_dir(dir)
        .env(
            "PATH",
            format!(
                "{}:{}",
                dir.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .args([
            "pdf",
            "render-pages",
            "--pdf-file",
            "source.pdf",
            "--output-dir",
            "png",
            "--timeout-seconds",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(254));
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("did not finish within 1 seconds"),
        "{stderr}"
    );
    assert_eq!(fs::read_dir(dir.join("png")).unwrap().count(), 0);

    let args = |seconds| {
        [
            "pdf",
            "render-pages",
            "--pdf-file",
            "source.pdf",
            "--output-dir",
            "png",
            "--timeout-seconds",
            seconds,
        ]
    };
    assert_code(dir, &args("0"), 252, "between 1 and 86400");
}

#[test]
fn errors_follow_the_output_format() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    for (arguments, code, name, message) in [
        (
            &["pdf", "describe-pdf", "--pdf-file", "missing.pdf"][..],
            254,
            "Target",
            "missing.pdf: ",
        ),
        (
            &["pdf", "describe-pdf"],
            252,
            "Usage",
            "the following required arguments",
        ),
    ] {
        for output in [&[][..], &["--output", "json"], &["--output=json"]] {
            let (actual, stdout, stderr) = run(dir, &[arguments, output].concat());
            assert_eq!(actual, code);
            assert!(stdout.is_empty());
            let error: Value = serde_json::from_str(&stderr).unwrap();
            assert_eq!(error["Error"]["Code"], name);
            assert_eq!(error["Error"]["ExitCode"], code);
            assert!(
                error["Error"]["Message"]
                    .as_str()
                    .unwrap()
                    .starts_with(message),
                "{stderr}"
            );
        }
        let (actual, _, stderr) = run(dir, &[arguments, &["--output", "text"]].concat());
        assert_eq!(actual, code);
        assert!(stderr.starts_with(&format!("error: {message}")), "{stderr}");
    }
}

#[test]
fn errors_do_not_reveal_parameter_file_contents() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    create_pdf(&dir.join("source.pdf"));
    fs::write(dir.join("secret.txt"), "hunter2\nsecond line\n").unwrap();
    fs::write(dir.join("binary.txt"), b"hunter2\xff").unwrap();
    fs::write(dir.join("hunter2\nsecond line"), b"not a directory").unwrap();
    for (arguments, code) in [
        (
            &["pdf", "describe-pdf", "--pdf-file", "file://secret.txt"][..],
            254,
        ),
        (
            &["pdf", "describe-pdf", "--pdf-file", "file://binary.txt"],
            252,
        ),
        (
            &[
                "manifest",
                "apply-manifest",
                "--manifest-file",
                "file://secret.txt",
            ],
            254,
        ),
        (
            &[
                "pdf",
                "render-pages",
                "--pdf-file",
                "source.pdf",
                "--output-dir",
                "file://secret.txt",
            ],
            255,
        ),
        (
            &[
                "pdf",
                "render-pages",
                "--pdf-file",
                "source.pdf",
                "--output-dir",
                "png",
                "--prefix",
                "file://secret.txt",
            ],
            252,
        ),
        (
            &[
                "pdf",
                "render-pages",
                "--pdf-file",
                "source.pdf",
                "--output-dir",
                "png",
                "--dpi",
                "file://secret.txt",
            ],
            252,
        ),
    ] {
        let (actual, stdout, stderr) = run(dir, arguments);
        assert_eq!(actual, code, "{arguments:?}: {stderr}");
        assert!(stdout.is_empty(), "{stdout}");
        assert!(!stderr.contains("hunter2"), "{stderr}");
        assert!(stderr.contains("txt"), "{stderr}");
    }
}
