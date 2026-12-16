mod cli;
mod pdf;

use std::{
    collections::BTreeMap,
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use image::GenericImageView;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use pdf::{Pdf, digest, inherited_optional, resolve_object};
use serde::{Deserialize, Serialize};

#[derive(Debug)]
enum Error {
    Clap(clap::Error),
    Usage(String),
    Target(String),
    Other(String),
}

impl Error {
    fn exit_code(&self) -> i32 {
        match self {
            Error::Clap(_) | Error::Usage(_) => 252,
            Error::Target(_) => 254,
            Error::Other(_) => 255,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Clap(error) => write!(formatter, "{}", error.render()),
            Error::Usage(message) | Error::Target(message) | Error::Other(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Error::Target(message)
    }
}

fn other(error: impl fmt::Display) -> Error {
    Error::Other(error.to_string())
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Deserialize, Serialize)]
struct Manifest {
    schema: u32,
    source: PathBuf,
    output: PathBuf,
    #[serde(default)]
    expected_source_sha256: Option<String>,
    #[serde(default)]
    expected_output_sha256: Option<String>,
    #[serde(default)]
    expected_page_count: Option<usize>,
    #[serde(default)]
    min_output_bytes: Option<u64>,
    #[serde(default)]
    max_output_bytes: Option<u64>,
    operations: Vec<Operation>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Operation {
    Image {
        page: u32,
        path: PathBuf,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    Text {
        page: u32,
        text: String,
        x: f64,
        y: f64,
        #[serde(default = "default_font_size")]
        size: f64,
    },
}

fn default_font_size() -> f64 {
    10.0
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct RenderReport {
    output_dir: PathBuf,
    page_count: usize,
    pages: Vec<RenderedPage>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct RenderedPage {
    page: u32,
    image_file: PathBuf,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct PacketReport {
    source_file: PathBuf,
    source_sha256: String,
    output_file: PathBuf,
    output_sha256: String,
    output_bytes: u64,
    page_count: usize,
    operation_count: usize,
}

#[derive(Debug)]
struct ResolvedManifest {
    manifest: Manifest,
    source: PathBuf,
    output: PathBuf,
    manifest_file: PathBuf,
}

fn main() {
    std::process::exit(cli::main());
}

fn load_manifest(path: &Path) -> Result<ResolvedManifest> {
    let raw = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let manifest: Manifest =
        serde_json::from_str(&raw).map_err(|error| format!("{}: {error}", path.display()))?;
    if manifest.schema != 1 {
        return Err(format!(
            "unsupported manifest schema {}; expected 1",
            manifest.schema
        )
        .into());
    }
    if manifest.operations.is_empty() {
        return Err("manifest must contain at least one operation"
            .to_string()
            .into());
    }
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let source = resolve_path(base, &manifest.source);
    let output = resolve_path(base, &manifest.output);
    if source == output {
        return Err("source and output must be different files"
            .to_string()
            .into());
    }
    for (field, value) in [
        ("expected_source_sha256", &manifest.expected_source_sha256),
        ("expected_output_sha256", &manifest.expected_output_sha256),
    ] {
        if let Some(value) = value {
            if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(format!("{field} must be a 64-digit hexadecimal SHA-256").into());
            }
        }
    }
    if matches!((manifest.min_output_bytes, manifest.max_output_bytes), (Some(min), Some(max)) if min > max)
    {
        return Err("min_output_bytes must not exceed max_output_bytes"
            .to_string()
            .into());
    }
    if manifest.expected_page_count == Some(0) {
        return Err("expected_page_count must be positive".to_string().into());
    }
    for (index, operation) in manifest.operations.iter().enumerate() {
        let operation_number = index + 1;
        let (page, x, y, dimensions) = match operation {
            Operation::Image {
                page,
                x,
                y,
                width,
                height,
                ..
            } => (*page, *x, *y, vec![*width, *height]),
            Operation::Text {
                page,
                x,
                y,
                text,
                size,
            } => {
                if text.is_empty() || !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
                    return Err(format!("operation {operation_number} text must be nonempty printable ASCII when using the built-in Helvetica font").into());
                }
                (*page, *x, *y, vec![*size])
            }
        };
        if page == 0
            || !x.is_finite()
            || !y.is_finite()
            || dimensions.iter().any(|value| {
                !value.is_finite() || *value <= 0.0 || format!("{value:.4}") == "0.0000"
            })
        {
            return Err(format!("operation {operation_number} has invalid page, coordinates, size, or dimensions (rounded to four decimal places)").into());
        }
    }
    Ok(ResolvedManifest {
        manifest,
        source,
        output,
        manifest_file: path.to_path_buf(),
    })
}

fn resolve_path(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn sha256(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(digest(&bytes))
}

fn cloned_page_resources(document: &Document, page: ObjectId) -> Result<Dictionary> {
    match inherited_optional(document, page, b"Resources")? {
        Some(Object::Dictionary(dictionary)) => Ok(dictionary.clone()),
        Some(_) => Err("page Resources is not a dictionary".to_string().into()),
        None => Ok(Dictionary::new()),
    }
}

fn nested_dictionary(
    document: &Document,
    dictionary: &Dictionary,
    key: &[u8],
) -> Result<Dictionary> {
    match dictionary.get(key) {
        Ok(object) => match resolve_object(document, object)? {
            Object::Dictionary(dictionary) => Ok(dictionary.clone()),
            other => Err(format!(
                "{} resource is not a dictionary: {other:?}",
                String::from_utf8_lossy(key)
            )
            .into()),
        },
        Err(_) => Ok(Dictionary::new()),
    }
}

fn page_contents(document: &Document, page: ObjectId) -> Result<Vec<Object>> {
    let dictionary = document
        .get_dictionary(page)
        .map_err(|error| error.to_string())?;
    let Ok(contents) = dictionary.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let items = match resolve_object(document, contents)? {
        Object::Null => return Ok(Vec::new()),
        Object::Array(items) => items.as_slice(),
        Object::Stream(_) => std::slice::from_ref(contents),
        _ => {
            return Err("page Contents must be a stream or array of streams"
                .to_string()
                .into());
        }
    };
    let mut streams = Vec::with_capacity(items.len());
    for item in items {
        match resolve_object(document, item)? {
            Object::Null => (),
            Object::Stream(_) => streams.push(item.clone()),
            _ => {
                return Err("page Contents array contains a non-stream object"
                    .to_string()
                    .into());
            }
        }
    }
    Ok(streams)
}

fn set_page_field(
    document: &mut Document,
    page: ObjectId,
    key: &str,
    value: impl Into<Object>,
) -> Result<()> {
    let dictionary = document
        .get_object_mut(page)
        .map_err(|error| error.to_string())?
        .as_dict_mut()
        .map_err(|error| error.to_string())?;
    dictionary.set(key, value);
    Ok(())
}

fn content_stream(document: &mut Document, data: Vec<u8>) -> Object {
    Object::Reference(document.add_object(Stream::new(Dictionary::new(), data)))
}

fn unused_name(dictionary: &Dictionary, stem: &str) -> String {
    if !dictionary.has(stem.as_bytes()) {
        return stem.to_string();
    }
    (2..)
        .map(|suffix| format!("{stem}_{suffix}"))
        .find(|name| !dictionary.has(name.as_bytes()))
        .expect("resource names are finite")
}

fn install_image(document: &mut Document, image_path: &Path) -> Result<ObjectId> {
    let image =
        image::open(image_path).map_err(|error| format!("{}: {error}", image_path.display()))?;
    let (width, height) = image.dimensions();
    let rgba = image.to_rgba8();
    let pixels = rgba.len() / 4;
    let mut rgb = Vec::with_capacity(pixels * 3);
    let mut alpha = Vec::with_capacity(pixels);
    let mut has_alpha = false;
    for pixel in rgba.pixels() {
        rgb.extend_from_slice(&pixel.0[..3]);
        alpha.push(pixel.0[3]);
        has_alpha |= pixel.0[3] != 255;
    }

    let smask = if has_alpha {
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => width as i64,
                "Height" => height as i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            alpha,
        );
        stream.compress().map_err(|error| error.to_string())?;
        Some(document.add_object(stream))
    } else {
        None
    };

    let mut image_dictionary = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => width as i64,
        "Height" => height as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8,
    };
    if let Some(smask) = smask {
        image_dictionary.set("SMask", Object::Reference(smask));
    }
    let mut stream = Stream::new(image_dictionary, rgb);
    stream.compress().map_err(|error| error.to_string())?;
    Ok(document.add_object(stream))
}

fn install_helvetica(document: &mut Document) -> ObjectId {
    document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    })
}

fn escape_pdf_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

struct Overlay<'a> {
    number: usize,
    operation: &'a Operation,
    resource: String,
}

impl Overlay<'_> {
    fn content(&self) -> Vec<u8> {
        let marker = format!("% document-packet:op-{}\n", self.number);
        let resource = &self.resource;
        let body = match self.operation {
            Operation::Image {
                x,
                y,
                width,
                height,
                ..
            } => format!("q\n{width:.4} 0 0 {height:.4} {x:.4} {y:.4} cm\n/{resource} Do\nQ\n"),
            Operation::Text {
                text, x, y, size, ..
            } => format!(
                "BT\n/{resource} {size:.4} Tf\n{x:.4} {y:.4} Td\n({}) Tj\nET\n",
                escape_pdf_text(text)
            ),
        };
        (marker + &body).into_bytes()
    }

    fn image_path(&self, resolved: &ResolvedManifest) -> Option<PathBuf> {
        let Operation::Image { path, .. } = self.operation else {
            return None;
        };
        Some(resolve_path(
            resolved.manifest_file.parent().unwrap_or(Path::new(".")),
            path,
        ))
    }
}

fn overlay_plan<'a>(
    manifest: &'a Manifest,
    source: &Pdf,
) -> Result<BTreeMap<u32, Vec<Overlay<'a>>>> {
    let mut pages = BTreeMap::<_, Vec<_>>::new();
    for (index, operation) in manifest.operations.iter().enumerate() {
        let number = index + 1;
        let page = match operation {
            Operation::Image { page, .. } | Operation::Text { page, .. } => *page,
        };
        if !source.page_ids.contains_key(&page) {
            return Err(format!("operation {number}: page {page} does not exist").into());
        }
        pages.entry(page).or_default().push((number, operation));
    }

    pages
        .into_iter()
        .map(|(page, operations)| {
            let resources = cloned_page_resources(&source.document, source.page_ids[&page])?;
            let font = operations
                .iter()
                .any(|(_, operation)| matches!(operation, Operation::Text { .. }))
                .then(|| {
                    nested_dictionary(&source.document, &resources, b"Font")
                        .map(|fonts| unused_name(&fonts, "DPFont"))
                })
                .transpose()?;
            let images = operations
                .iter()
                .any(|(_, operation)| matches!(operation, Operation::Image { .. }))
                .then(|| nested_dictionary(&source.document, &resources, b"XObject"))
                .transpose()?;
            let overlays = operations
                .into_iter()
                .map(|(number, operation)| {
                    let resource = match operation {
                        Operation::Image { .. } => unused_name(
                            images.as_ref().expect("image resources"),
                            &format!("DPImg{number}"),
                        ),
                        Operation::Text { .. } => font.clone().expect("font resources"),
                    };
                    Overlay {
                        number,
                        operation,
                        resource,
                    }
                })
                .collect();
            Ok((page, overlays))
        })
        .collect()
}

fn check_source(resolved: &ResolvedManifest, source: &Pdf) -> Result<()> {
    if let Some(expected) = &resolved.manifest.expected_source_sha256 {
        if !source.inspection.sha256.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "source sha256 mismatch: expected {expected}, got {}",
                source.inspection.sha256
            )
            .into());
        }
    }
    if let Some(expected) = resolved.manifest.expected_page_count {
        if source.inspection.page_count != expected {
            return Err(format!(
                "source page count mismatch: expected {expected}, got {}",
                source.inspection.page_count
            )
            .into());
        }
    }
    Ok(())
}

fn protect_inputs(
    resolved: &ResolvedManifest,
    plan: &BTreeMap<u32, Vec<Overlay<'_>>>,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let output = match fs::metadata(&resolved.output) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            return Err(other(format!(
                "{}: output must be a regular file",
                resolved.output.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(other(format!("{}: {error}", resolved.output.display()))),
    };
    for input in [resolved.source.clone(), resolved.manifest_file.clone()]
        .into_iter()
        .chain(
            plan.values()
                .flatten()
                .filter_map(|overlay| overlay.image_path(resolved)),
        )
    {
        let metadata =
            fs::metadata(&input).map_err(|error| format!("{}: {error}", input.display()))?;
        if (output.dev(), output.ino()) == (metadata.dev(), metadata.ino()) {
            return Err(format!("output must not refer to input file {}", input.display()).into());
        }
    }
    Ok(())
}

fn overlay_page(
    document: &mut Document,
    page: ObjectId,
    overlays: &[Overlay<'_>],
    resolved: &ResolvedManifest,
) -> Result<()> {
    let original = page_contents(document, page)?;
    let mut contents = Vec::with_capacity(original.len() + overlays.len() + 2);
    if !original.is_empty() {
        contents.push(content_stream(document, b"q\n".to_vec()));
        contents.extend(original);
        contents.push(content_stream(document, b"\nQ\n".to_vec()));
    }
    let mut resources = cloned_page_resources(document, page)?;
    let mut fonts = None;
    let mut images = None;
    for overlay in overlays {
        if let Some(image_path) = overlay.image_path(resolved) {
            if images.is_none() {
                images = Some(nested_dictionary(document, &resources, b"XObject")?);
            }
            let id = install_image(document, &image_path)
                .map_err(|error| Error::Target(format!("operation {}: {error}", overlay.number)))?;
            images
                .as_mut()
                .expect("image resources")
                .set(overlay.resource.as_bytes(), id);
        } else if fonts.is_none() {
            let mut dictionary = nested_dictionary(document, &resources, b"Font")?;
            dictionary.set(overlay.resource.as_bytes(), install_helvetica(document));
            fonts = Some(dictionary);
        }
        contents.push(content_stream(document, overlay.content()));
    }
    if let Some(fonts) = fonts {
        resources.set("Font", fonts);
    }
    if let Some(images) = images {
        resources.set("XObject", images);
    }
    set_page_field(document, page, "Contents", contents)?;
    set_page_field(document, page, "Resources", resources)
}

fn apply_manifest(resolved: &ResolvedManifest) -> Result<PacketReport> {
    let source = Pdf::load(&resolved.source)?;
    check_source(resolved, &source)?;
    let plan = overlay_plan(&resolved.manifest, &source)?;
    protect_inputs(resolved, &plan)?;
    let Pdf {
        mut document,
        inspection,
        page_ids,
    } = source;
    for (&page, overlays) in &plan {
        overlay_page(&mut document, page_ids[&page], overlays, resolved)
            .map_err(|error| Error::Target(format!("page {page}: {error}")))?;
    }
    let parent = resolved
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|error| other(format!("{}: {error}", parent.display())))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| other(format!("{}: {error}", parent.display())))?;
    document.save_to(temporary.as_file_mut()).map_err(other)?;
    drop(document);
    temporary.as_file_mut().flush().map_err(other)?;
    temporary.as_file().sync_all().map_err(other)?;
    let candidate = Pdf::load(temporary.path())?;
    let report = verify_output(resolved, &inspection, &candidate, &plan)?;
    if sha256(&resolved.source)? != report.source_sha256 {
        return Err("source PDF changed while applying manifest"
            .to_string()
            .into());
    }
    protect_inputs(resolved, &plan)?;
    temporary
        .persist(&resolved.output)
        .map_err(|error| other(format!("{}: {}", resolved.output.display(), error.error)))?;
    Ok(report)
}

fn verify_manifest(resolved: &ResolvedManifest) -> Result<PacketReport> {
    let source = Pdf::load(&resolved.source)?;
    check_source(resolved, &source)?;
    let plan = overlay_plan(&resolved.manifest, &source)?;
    let output = Pdf::load(&resolved.output)?;
    verify_output(resolved, &source.inspection, &output, &plan)
}

fn verify_output(
    resolved: &ResolvedManifest,
    source: &pdf::PdfInspection,
    output: &Pdf,
    plan: &BTreeMap<u32, Vec<Overlay<'_>>>,
) -> Result<PacketReport> {
    let inspection = &output.inspection;
    if let Some(expected) = &resolved.manifest.expected_output_sha256 {
        if !inspection.sha256.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "output sha256 mismatch: expected {expected}, got {}",
                inspection.sha256
            )
            .into());
        }
    }
    if source.page_count != inspection.page_count {
        return Err(format!(
            "page count changed: source {}, output {}",
            source.page_count, inspection.page_count
        )
        .into());
    }
    for (source_page, output_page) in source.pages.iter().zip(&inspection.pages) {
        if source_page != output_page {
            return Err(format!("page {} geometry changed", source_page.page).into());
        }
    }
    if let Some(minimum) = resolved.manifest.min_output_bytes {
        if inspection.bytes < minimum {
            return Err(format!(
                "output is too small: {} < {minimum} bytes",
                inspection.bytes
            )
            .into());
        }
    }
    if let Some(maximum) = resolved.manifest.max_output_bytes {
        if inspection.bytes > maximum {
            return Err(format!(
                "output is too large: {} > {maximum} bytes",
                inspection.bytes
            )
            .into());
        }
    }
    for (&page, overlays) in plan {
        verify_page(&output.document, output.page_ids[&page], overlays)
            .map_err(|error| Error::Target(format!("page {page}: {error}")))?;
    }
    Ok(PacketReport {
        source_file: resolved.source.clone(),
        source_sha256: source.sha256.clone(),
        output_file: resolved.output.clone(),
        output_sha256: inspection.sha256.clone(),
        output_bytes: inspection.bytes,
        page_count: inspection.page_count,
        operation_count: resolved.manifest.operations.len(),
    })
}

fn verify_page(document: &Document, page: ObjectId, overlays: &[Overlay<'_>]) -> Result<()> {
    type ResourceNames = &'static [(&'static [u8], &'static [u8])];

    let contents = page_contents(document, page)?;
    let start = contents
        .len()
        .checked_sub(overlays.len())
        .ok_or_else(|| "missing overlay content streams".to_string())?;
    let resources = cloned_page_resources(document, page)?;
    for (overlay, object) in overlays.iter().zip(&contents[start..]) {
        let stream = resolve_object(document, object)?
            .as_stream()
            .map_err(|error| error.to_string())?;
        // The exact commands and marker must match, in manifest order, after original content.
        // Generated overlay streams are uncompressed.
        if stream.dict.has(b"Filter") || stream.content != overlay.content() {
            return Err(format!(
                "operation {} content does not match the manifest",
                overlay.number
            )
            .into());
        }
        let (category, names): (&[u8], ResourceNames) = match overlay.operation {
            Operation::Image { .. } => {
                (b"XObject", &[(b"Type", b"XObject"), (b"Subtype", b"Image")])
            }
            Operation::Text { .. } => (
                b"Font",
                &[
                    (b"Type", b"Font"),
                    (b"Subtype", b"Type1"),
                    (b"BaseFont", b"Helvetica"),
                ],
            ),
        };
        let category = nested_dictionary(document, &resources, category)?;
        let matches = category
            .get(overlay.resource.as_bytes())
            .ok()
            .and_then(|value| resolve_object(document, value).ok())
            .and_then(|value| match value {
                Object::Dictionary(dictionary)
                    if matches!(overlay.operation, Operation::Text { .. }) =>
                {
                    Some(dictionary)
                }
                Object::Stream(stream) if matches!(overlay.operation, Operation::Image { .. }) => {
                    Some(&stream.dict)
                }
                _ => None,
            })
            .is_some_and(|dictionary| {
                names.iter().all(|(key, name)| {
                    dictionary
                        .get(key)
                        .ok()
                        .and_then(|value| value.as_name().ok())
                        == Some(*name)
                })
            });
        if !matches {
            return Err(format!(
                "operation {} resource {} is missing or invalid",
                overlay.number, overlay.resource
            )
            .into());
        }
    }
    Ok(())
}

fn render_pdf(pdf: &Path, output_dir: &Path, prefix: &str, dpi: u32) -> Result<RenderReport> {
    let inspection = pdf::inspect_pdf(pdf, false)?;
    let input = fs::canonicalize(pdf).map_err(|error| format!("{}: {error}", pdf.display()))?;
    fs::create_dir_all(output_dir)
        .map_err(|error| other(format!("{}: {error}", output_dir.display())))?;
    let output_root = fs::canonicalize(output_dir)
        .map_err(|error| other(format!("{}: {error}", output_dir.display())))?;
    let named_input = pdf
        .parent()
        .zip(pdf.file_name())
        .and_then(|(parent, name)| {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            fs::canonicalize(parent)
                .ok()
                .map(|parent| parent.join(name))
        });
    let replaces_input = |name: &str| {
        let destination = output_root.join(name);
        destination == input || named_input.as_ref() == Some(&destination)
    };
    let staging = tempfile::tempdir_in(&output_root)
        .map_err(|error| other(format!("{}: {error}", output_dir.display())))?;
    let status = Command::new("pdftoppm")
        .arg("-png")
        .arg("-r")
        .arg(dpi.to_string())
        .arg(&input)
        .arg(staging.path().join("page"))
        .status()
        .map_err(|error| other(format!("failed to run pdftoppm: {error}")))?;
    if !status.success() {
        return Err(format!("pdftoppm exited with {status}").into());
    }
    let mut rendered = Vec::new();
    for entry in fs::read_dir(staging.path()).map_err(other)? {
        let entry = entry.map_err(other)?;
        if let Some(page) = rendered_page_number(&entry.file_name().to_string_lossy(), "page") {
            rendered.push((page, entry.path()));
        }
    }
    rendered.sort_by_key(|(page, _)| *page);
    if rendered.len() != inspection.page_count
        || rendered
            .iter()
            .enumerate()
            .any(|(index, (page, _))| *page as usize != index + 1)
    {
        return Err(format!(
            "pdftoppm did not produce all {} expected PNG pages",
            inspection.page_count
        )
        .into());
    }
    if rendered
        .iter()
        .any(|(page, _)| replaces_input(&format!("{prefix}-{page:03}.png")))
    {
        return Err("rendered pages would overwrite the input PDF"
            .to_string()
            .into());
    }
    let mut pages = Vec::with_capacity(rendered.len());
    let mut retained = std::collections::BTreeSet::new();
    for (page, source) in rendered {
        let name = format!("{prefix}-{page:03}.png");
        let destination = output_dir.join(&name);
        fs::rename(source, &destination)
            .map_err(|error| other(format!("{}: {error}", destination.display())))?;
        retained.insert(name);
        pages.push(RenderedPage {
            page,
            image_file: destination,
        });
    }
    for entry in fs::read_dir(output_dir).map_err(other)? {
        let entry = entry.map_err(other)?;
        let name = entry.file_name();
        if let Some(name) = name.to_str() {
            if rendered_page_number(name, prefix).is_some()
                && !retained.contains(name)
                && !replaces_input(name)
                && !entry.file_type().map_err(other)?.is_dir()
            {
                fs::remove_file(entry.path()).map_err(other)?;
            }
        }
    }
    Ok(RenderReport {
        output_dir: output_dir.to_path_buf(),
        page_count: pages.len(),
        pages,
    })
}

fn rendered_page_number(name: &str, prefix: &str) -> Option<u32> {
    let digits = name
        .strip_prefix(prefix)?
        .strip_prefix('-')?
        .strip_suffix(".png")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        document.compress();
        document.save(path).unwrap();
    }

    #[test]
    fn apply_and_verify_preserve_source_and_page_geometry() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.pdf");
        let output = directory.path().join("output.pdf");
        let signature = directory.path().join("signature.png");
        create_pdf(&source);
        image::RgbaImage::from_pixel(20, 10, image::Rgba([10, 20, 30, 200]))
            .save(&signature)
            .unwrap();
        let source_before = fs::read(&source).unwrap();
        let resolved = ResolvedManifest {
            manifest: Manifest {
                schema: 1,
                source: source.clone(),
                output: output.clone(),
                expected_source_sha256: Some(sha256(&source).unwrap()),
                expected_output_sha256: None,
                expected_page_count: Some(1),
                min_output_bytes: Some(100),
                max_output_bytes: None,
                operations: vec![
                    Operation::Image {
                        page: 1,
                        path: signature.clone(),
                        x: 100.0,
                        y: 200.0,
                        width: 120.0,
                        height: 60.0,
                    },
                    Operation::Text {
                        page: 1,
                        text: "Date: 2026/08/28".to_string(),
                        x: 100.0,
                        y: 180.0,
                        size: 9.0,
                    },
                ],
            },
            source,
            output,
            manifest_file: directory.path().join("manifest.json"),
        };
        let report = apply_manifest(&resolved).unwrap();
        assert_eq!(report.page_count, 1);
        assert_eq!(report.operation_count, 2);
        assert_eq!(fs::read(&resolved.source).unwrap(), source_before);
        verify_manifest(&resolved).unwrap();

        let output_document = Document::load(&resolved.output).unwrap();
        let output_page = output_document.get_pages()[&1];
        let contents = output_document
            .get_object(output_page)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap();
        let stream_data = |object: &Object| {
            let id = object.as_reference().unwrap();
            output_document
                .get_object(id)
                .unwrap()
                .as_stream()
                .unwrap()
                .content
                .clone()
        };
        assert_eq!(stream_data(&contents[0]), b"q\n");
        assert_eq!(stream_data(&contents[2]), b"\nQ\n");
        assert!(
            String::from_utf8_lossy(&stream_data(&contents[3])).contains("document-packet:op-1")
        );
        assert!(
            String::from_utf8_lossy(&stream_data(&contents[4])).contains("document-packet:op-2")
        );
    }

    #[test]
    fn rejects_source_output_alias_and_non_ascii_text() {
        let directory = tempfile::tempdir().unwrap();
        let manifest_path = directory.path().join("manifest.json");
        fs::write(
            &manifest_path,
            r#"{"schema":1,"source":"same.pdf","output":"same.pdf","operations":[{"type":"text","page":1,"text":"署名","x":1,"y":1}]}"#,
        )
        .unwrap();
        assert!(
            load_manifest(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("source and output")
        );
    }
}
