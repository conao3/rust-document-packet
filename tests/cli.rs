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

    if Command::new("pdftotext").arg("-v").output().is_ok() {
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

#[test]
fn renders_pages_replaces_stale_files_and_protects_input() {
    if Command::new("pdftoppm").arg("-v").output().is_err() {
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
