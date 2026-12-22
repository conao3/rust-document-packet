use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use image::GenericImageView;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    error::{Error, Result},
    manifest::{Manifest, Operation, ResolvedManifest, resolve_path},
    pdf::{Pdf, PdfInspection, inherited_optional, resolve_object},
};

const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const MAX_RESOURCE_DEPTH: usize = 64;

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PacketReport {
    pub(crate) source_file: PathBuf,
    pub(crate) source_sha256: String,
    pub(crate) output_file: PathBuf,
    pub(crate) output_sha256: String,
    pub(crate) output_bytes: u64,
    pub(crate) page_count: usize,
    pub(crate) operation_count: usize,
}

pub(crate) struct Overlay<'a> {
    pub(crate) number: usize,
    pub(crate) operation: &'a Operation,
    pub(crate) resource: String,
}

impl Overlay<'_> {
    pub(crate) fn content(&self) -> Vec<u8> {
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

    pub(crate) fn image_path(&self, resolved: &ResolvedManifest) -> Option<PathBuf> {
        let Operation::Image { path, .. } = self.operation else {
            return None;
        };
        Some(resolve_path(
            resolved.manifest_file.parent().unwrap_or(Path::new(".")),
            path,
        ))
    }
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.update(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn sha256(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
    let mut writer = HashWriter(Sha256::new());
    io::copy(&mut file, &mut writer)
        .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
    Ok(hex::encode(writer.0.finalize()))
}

fn cloned_page_resources(document: &Document, page: ObjectId) -> Result<Dictionary> {
    match inherited_optional(document, page, b"Resources")? {
        Some(Object::Dictionary(dictionary)) => Ok(dictionary.clone()),
        Some(_) => Err(Error::target("page Resources is not a dictionary")),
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
            other => Err(Error::target(format!(
                "{} resource is not a dictionary: {other:?}",
                String::from_utf8_lossy(key)
            ))),
        },
        Err(_) => Ok(Dictionary::new()),
    }
}

fn page_contents(document: &Document, page: ObjectId) -> Result<Vec<Object>> {
    let dictionary = document.get_dictionary(page).map_err(Error::target)?;
    let Ok(contents) = dictionary.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let items = match resolve_object(document, contents)? {
        Object::Null => return Ok(Vec::new()),
        Object::Array(items) => items.as_slice(),
        Object::Stream(_) => std::slice::from_ref(contents),
        _ => {
            return Err(Error::target(
                "page Contents must be a stream or array of streams",
            ));
        }
    };
    let mut streams = Vec::with_capacity(items.len());
    for item in items {
        match resolve_object(document, item)? {
            Object::Null => (),
            Object::Stream(_) => streams.push(item.clone()),
            _ => {
                return Err(Error::target(
                    "page Contents array contains a non-stream object",
                ));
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
        .map_err(Error::target)?
        .as_dict_mut()
        .map_err(Error::target)?;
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

pub(crate) struct EncodedImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgb: Vec<u8>,
    pub(crate) alpha: Option<Vec<u8>>,
}

pub(crate) fn decode_overlay_image(image_path: &Path) -> Result<EncodedImage> {
    let mut reader = image::ImageReader::open(image_path)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(|error| Error::target(format!("{}: {error}", image_path.display())))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|error| Error::target(format!("{}: {error}", image_path.display())))?;
    let (width, height) = image.dimensions();
    let (rgb, alpha) = if image.color().has_alpha() {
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
        (rgb, has_alpha.then_some(alpha))
    } else {
        (image.into_rgb8().into_raw(), None)
    };
    Ok(EncodedImage {
        width,
        height,
        rgb,
        alpha,
    })
}

fn decode_overlay_images(
    resolved: &ResolvedManifest,
    plan: &BTreeMap<u32, Vec<Overlay<'_>>>,
) -> Result<BTreeMap<usize, EncodedImage>> {
    let mut encoded = BTreeMap::new();
    for (&page, overlays) in plan {
        for overlay in overlays {
            if let Some(image_path) = overlay.image_path(resolved) {
                let image = decode_overlay_image(&image_path).map_err(|error| {
                    Error::target(format!(
                        "page {page}: operation {}: {error}",
                        overlay.number
                    ))
                })?;
                encoded.insert(overlay.number, image);
            }
        }
    }
    Ok(encoded)
}

pub(crate) fn install_image(document: &mut Document, encoded: &EncodedImage) -> Result<ObjectId> {
    let smask = if let Some(alpha) = &encoded.alpha {
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => encoded.width as i64,
                "Height" => encoded.height as i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            alpha.clone(),
        );
        stream.compress().map_err(Error::target)?;
        Some(document.add_object(stream))
    } else {
        None
    };

    let mut image_dictionary = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => encoded.width as i64,
        "Height" => encoded.height as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8,
    };
    if let Some(smask) = smask {
        image_dictionary.set("SMask", Object::Reference(smask));
    }
    let mut stream = Stream::new(image_dictionary, encoded.rgb.clone());
    stream.compress().map_err(Error::target)?;
    Ok(document.add_object(stream))
}

pub(crate) fn install_helvetica(document: &mut Document) -> ObjectId {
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

pub(crate) fn overlay_plan<'a>(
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
            return Err(Error::target(format!(
                "operation {number}: page {page} does not exist"
            )));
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

pub(crate) fn check_source(resolved: &ResolvedManifest, source: &Pdf) -> Result<()> {
    if let Some(expected) = &resolved.manifest.expected_source_sha256 {
        if !source.inspection.sha256.eq_ignore_ascii_case(expected) {
            return Err(Error::target(format!(
                "source sha256 mismatch: expected {expected}, got {}",
                source.inspection.sha256
            )));
        }
    }
    if let Some(expected) = resolved.manifest.expected_page_count {
        if source.inspection.page_count != expected {
            return Err(Error::target(format!(
                "source page count mismatch: expected {expected}, got {}",
                source.inspection.page_count
            )));
        }
    }
    Ok(())
}

fn normalize_target_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| Error::other(format!("{}: {error}", path.display())))?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::RootDir => normalized.push(Path::new("/")),
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::CurDir => (),
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(segment) => {
                normalized.push(segment);
                if fs::symlink_metadata(&normalized)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
                {
                    if let Ok(canonical) = fs::canonicalize(&normalized) {
                        normalized = canonical;
                    }
                }
            }
        }
    }
    Ok(normalized)
}

fn default_file_permissions(parent: &Path) -> Result<fs::Permissions> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for attempt in 0..64 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let probe = parent.join(format!(".document-packet-perm-{pid}-{seq}-{attempt}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                let permissions = file.metadata().map(|metadata| metadata.permissions());
                let _ = fs::remove_file(&probe);
                return permissions
                    .map_err(|error| Error::other(format!("{}: {error}", parent.display())));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::other(format!("{}: {error}", parent.display()))),
        }
    }
    Err(Error::other(format!(
        "{}: failed to probe default file permissions",
        parent.display()
    )))
}

pub(crate) fn protect_inputs(
    resolved: &ResolvedManifest,
    plan: &BTreeMap<u32, Vec<Overlay<'_>>>,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let inputs = [
        (resolved.source.clone(), false),
        (resolved.manifest_file.clone(), true),
    ]
    .into_iter()
    .chain(
        plan.values()
            .flatten()
            .filter_map(|overlay| overlay.image_path(resolved))
            .map(|path| (path, false)),
    )
    .collect::<Vec<_>>();

    let output = match fs::symlink_metadata(&resolved.output) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if let Ok(target) = fs::canonicalize(&resolved.output) {
                for (input, _) in &inputs {
                    if fs::canonicalize(input).ok().as_ref() == Some(&target) {
                        return Err(Error::target(format!(
                            "output must not refer to input file {}",
                            input.display()
                        )));
                    }
                }
            }
            return Err(Error::target(format!(
                "{}: output must not be a symlink",
                resolved.output.display()
            )));
        }
        Ok(metadata) if metadata.is_file() => Some(metadata),
        Ok(_) => {
            return Err(Error::other(format!(
                "{}: output must be a regular file",
                resolved.output.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(Error::other(format!(
                "{}: {error}",
                resolved.output.display()
            )));
        }
    };

    let normalized_output = normalize_target_path(&resolved.output)?;
    for (input, allow_missing) in inputs {
        match fs::metadata(&input) {
            Ok(metadata) => {
                if let Some(output) = &output {
                    if (output.dev(), output.ino()) == (metadata.dev(), metadata.ino()) {
                        return Err(Error::target(format!(
                            "output must not refer to input file {}",
                            input.display()
                        )));
                    }
                }
                let canonical_input = fs::canonicalize(&input)
                    .map_err(|error| Error::target(format!("{}: {error}", input.display())))?;
                if normalized_output == canonical_input {
                    return Err(Error::target(format!(
                        "output must not refer to input file {}",
                        input.display()
                    )));
                }
            }
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                if let Ok(normalized_input) = normalize_target_path(&input) {
                    if normalized_output == normalized_input {
                        return Err(Error::target(format!(
                            "output must not refer to input file {}",
                            input.display()
                        )));
                    }
                }
            }
            Err(error) => {
                return Err(Error::target(format!("{}: {error}", input.display())));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CanonicalObject {
    Null,
    Boolean(bool),
    Integer(i64),
    Real(u64),
    Name(Vec<u8>),
    String(Vec<u8>),
    Array(Vec<CanonicalObject>),
    Dictionary(BTreeMap<Vec<u8>, CanonicalObject>),
    Stream {
        dict: BTreeMap<Vec<u8>, CanonicalObject>,
        content: Vec<u8>,
    },
    Cycle(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamSnapshot {
    dict: BTreeMap<Vec<u8>, CanonicalObject>,
    content: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct PageSnapshot {
    contents: Vec<StreamSnapshot>,
    other_resources: BTreeMap<Vec<u8>, CanonicalObject>,
    had_font_dict: bool,
    fonts: BTreeMap<Vec<u8>, CanonicalObject>,
    had_xobject_dict: bool,
    xobjects: BTreeMap<Vec<u8>, CanonicalObject>,
}

fn canonicalize_object(
    document: &Document,
    object: &Object,
    active: &mut Vec<ObjectId>,
) -> Result<CanonicalObject> {
    let mut current = object;
    let mut target_id = None;
    let mut seen = BTreeSet::new();
    while let Object::Reference(id) = current {
        if !seen.insert(*id) {
            return Err(Error::target(format!(
                "cycle while resolving indirect reference {} {}",
                id.0, id.1
            )));
        }
        target_id = Some(*id);
        current = document
            .objects
            .get(id)
            .ok_or_else(|| Error::target(format!("missing indirect object {} {}", id.0, id.1)))?;
    }
    if let Some(id) = target_id {
        if let Some(depth) = active.iter().position(|&ancestor| ancestor == id) {
            return Ok(CanonicalObject::Cycle(depth));
        }
        if active.len() >= MAX_RESOURCE_DEPTH {
            return Err(Error::target("PDF resource nesting exceeds limit"));
        }
        active.push(id);
        let result = canonicalize_direct_object(document, current, active);
        active.pop();
        return result;
    }
    canonicalize_direct_object(document, current, active)
}

fn canonicalize_direct_object(
    document: &Document,
    object: &Object,
    active: &mut Vec<ObjectId>,
) -> Result<CanonicalObject> {
    match object {
        Object::Null => Ok(CanonicalObject::Null),
        Object::Boolean(value) => Ok(CanonicalObject::Boolean(*value)),
        Object::Integer(value) => Ok(CanonicalObject::Integer(*value)),
        Object::Real(value) => Ok(CanonicalObject::Real(if *value == 0.0 {
            0.0_f64.to_bits()
        } else {
            value.to_bits()
        })),
        Object::Name(value) => Ok(CanonicalObject::Name(value.clone())),
        Object::String(value, _) => Ok(CanonicalObject::String(value.clone())),
        Object::Array(items) => items
            .iter()
            .map(|item| canonicalize_object(document, item, active))
            .collect::<Result<Vec<_>>>()
            .map(CanonicalObject::Array),
        Object::Dictionary(dictionary) => Ok(CanonicalObject::Dictionary(canonicalize_dictionary(
            document, dictionary, None, active,
        )?)),
        Object::Stream(stream) => Ok(CanonicalObject::Stream {
            dict: canonicalize_dictionary(document, &stream.dict, Some(b"Length"), active)?,
            content: stream.content.clone(),
        }),
        Object::Reference(_) => unreachable!("indirect references are resolved before dispatch"),
    }
}

fn canonicalize_dictionary(
    document: &Document,
    dictionary: &Dictionary,
    skip_key: Option<&[u8]>,
    active: &mut Vec<ObjectId>,
) -> Result<BTreeMap<Vec<u8>, CanonicalObject>> {
    let mut entries = BTreeMap::new();
    for (key, value) in dictionary {
        if skip_key == Some(key.as_slice()) {
            continue;
        }
        let canonical = canonicalize_object(document, value, active)?;
        if canonical != CanonicalObject::Null {
            entries.insert(key.clone(), canonical);
        }
    }
    Ok(entries)
}

fn snapshot_stream(document: &Document, object: &Object) -> Result<StreamSnapshot> {
    let stream = resolve_object(document, object)?
        .as_stream()
        .map_err(Error::target)?;
    Ok(StreamSnapshot {
        dict: canonicalize_dictionary(document, &stream.dict, Some(b"Length"), &mut Vec::new())?,
        content: stream.content.clone(),
    })
}

fn has_non_null_entry(document: &Document, dictionary: &Dictionary, key: &[u8]) -> Result<bool> {
    match dictionary.get(key) {
        Ok(value) => Ok(!matches!(resolve_object(document, value)?, Object::Null)),
        Err(_) => Ok(false),
    }
}

fn snapshot_page(document: &Document, page_id: ObjectId) -> Result<PageSnapshot> {
    let contents = page_contents(document, page_id)?
        .iter()
        .map(|object| snapshot_stream(document, object))
        .collect::<Result<Vec<_>>>()?;
    let resources = cloned_page_resources(document, page_id)?;
    let mut other_resources = BTreeMap::new();
    for (key, value) in &resources {
        if key == b"Font" || key == b"XObject" {
            continue;
        }
        let canonical = canonicalize_object(document, value, &mut Vec::new())?;
        if canonical != CanonicalObject::Null {
            other_resources.insert(key.clone(), canonical);
        }
    }
    let had_font_dict = has_non_null_entry(document, &resources, b"Font")?;
    let font_dict = nested_dictionary(document, &resources, b"Font")?;
    let fonts = canonicalize_dictionary(document, &font_dict, None, &mut Vec::new())?;
    let had_xobject_dict = has_non_null_entry(document, &resources, b"XObject")?;
    let xobject_dict = nested_dictionary(document, &resources, b"XObject")?;
    let xobjects = canonicalize_dictionary(document, &xobject_dict, None, &mut Vec::new())?;
    Ok(PageSnapshot {
        contents,
        other_resources,
        had_font_dict,
        fonts,
        had_xobject_dict,
        xobjects,
    })
}

fn snapshot_pages(pdf: &Pdf) -> Result<BTreeMap<u32, PageSnapshot>> {
    pdf.page_ids
        .iter()
        .map(|(&page, &id)| {
            snapshot_page(&pdf.document, id)
                .map(|snapshot| (page, snapshot))
                .map_err(|error| Error::target(format!("page {page}: {error}")))
        })
        .collect()
}

fn stream_decoded_bytes(stream: &Stream) -> Result<Vec<u8>> {
    if stream.dict.has(b"Filter") {
        stream.decompressed_content().map_err(Error::target)
    } else {
        Ok(stream.content.clone())
    }
}

fn dict_name<'a>(
    document: &'a Document,
    dictionary: &'a Dictionary,
    key: &[u8],
) -> Option<&'a [u8]> {
    dictionary
        .get(key)
        .ok()
        .and_then(|value| resolve_object(document, value).ok())
        .and_then(|value| value.as_name().ok())
}

fn dict_i64(document: &Document, dictionary: &Dictionary, key: &[u8]) -> Option<i64> {
    dictionary
        .get(key)
        .ok()
        .and_then(|value| resolve_object(document, value).ok())
        .and_then(|value| value.as_i64().ok())
}

fn has_only_allowed_image_keys(dictionary: &Dictionary, allow_smask: bool) -> bool {
    dictionary.iter().all(|(key, _)| {
        matches!(
            key.as_slice(),
            b"Type"
                | b"Subtype"
                | b"Width"
                | b"Height"
                | b"ColorSpace"
                | b"BitsPerComponent"
                | b"Filter"
                | b"Length"
        ) || (allow_smask && key.as_slice() == b"SMask")
    })
}

fn verify_image_xobject(
    document: &Document,
    stream: &Stream,
    encoded: &EncodedImage,
) -> Result<bool> {
    let dict = &stream.dict;
    if !has_only_allowed_image_keys(dict, true)
        || dict_name(document, dict, b"Type") != Some(b"XObject")
        || dict_name(document, dict, b"Subtype") != Some(b"Image")
        || dict_i64(document, dict, b"Width") != Some(encoded.width as i64)
        || dict_i64(document, dict, b"Height") != Some(encoded.height as i64)
        || dict_name(document, dict, b"ColorSpace") != Some(b"DeviceRGB")
        || dict_i64(document, dict, b"BitsPerComponent") != Some(8)
    {
        return Ok(false);
    }
    if stream_decoded_bytes(stream)? != encoded.rgb {
        return Ok(false);
    }
    match (&encoded.alpha, dict.get(b"SMask")) {
        (Some(expected_alpha), Ok(smask_ref)) => {
            let Object::Stream(smask) = resolve_object(document, smask_ref)? else {
                return Ok(false);
            };
            let smask_dict = &smask.dict;
            if !has_only_allowed_image_keys(smask_dict, false)
                || dict_name(document, smask_dict, b"Type") != Some(b"XObject")
                || dict_name(document, smask_dict, b"Subtype") != Some(b"Image")
                || dict_i64(document, smask_dict, b"Width") != Some(encoded.width as i64)
                || dict_i64(document, smask_dict, b"Height") != Some(encoded.height as i64)
                || dict_name(document, smask_dict, b"ColorSpace") != Some(b"DeviceGray")
                || dict_i64(document, smask_dict, b"BitsPerComponent") != Some(8)
            {
                return Ok(false);
            }
            Ok(stream_decoded_bytes(smask)? == *expected_alpha)
        }
        (Some(_), Err(_)) => Ok(false),
        (None, Ok(smask_ref)) => Ok(matches!(resolve_object(document, smask_ref)?, Object::Null)),
        (None, Err(_)) => Ok(true),
    }
}

pub(crate) fn overlay_page(
    document: &mut Document,
    page: ObjectId,
    overlays: &[Overlay<'_>],
    encoded_images: &BTreeMap<usize, EncodedImage>,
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
        if matches!(overlay.operation, Operation::Image { .. }) {
            if images.is_none() {
                images = Some(nested_dictionary(document, &resources, b"XObject")?);
            }
            let encoded = encoded_images
                .get(&overlay.number)
                .expect("decoded overlay image");
            let id = install_image(document, encoded)
                .map_err(|error| Error::target(format!("operation {}: {error}", overlay.number)))?;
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

pub(crate) fn apply_manifest(resolved: &ResolvedManifest) -> Result<PacketReport> {
    let source = Pdf::load(&resolved.source)?;
    check_source(resolved, &source)?;
    let plan = overlay_plan(&resolved.manifest, &source)?;
    protect_inputs(resolved, &plan)?;
    let source_snapshots = snapshot_pages(&source)?;
    let encoded_images = decode_overlay_images(resolved, &plan)?;
    let Pdf {
        mut document,
        inspection,
        page_ids,
    } = source;
    for (&page, overlays) in &plan {
        overlay_page(&mut document, page_ids[&page], overlays, &encoded_images)
            .map_err(|error| Error::target(format!("page {page}: {error}")))?;
    }
    let parent = resolved
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| Error::other(format!("{}: {error}", parent.display())))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| Error::other(format!("{}: {error}", parent.display())))?;
    document
        .save_to(temporary.as_file_mut())
        .map_err(Error::other)?;
    drop(document);
    temporary.as_file_mut().flush().map_err(Error::other)?;
    temporary.as_file().sync_all().map_err(Error::other)?;
    let candidate = Pdf::load(temporary.path())?;
    let report = verify_output(
        resolved,
        &inspection,
        &source_snapshots,
        &candidate,
        &plan,
        &encoded_images,
    )?;
    if sha256(&resolved.source)? != report.source_sha256 {
        return Err(Error::target("source PDF changed while applying manifest"));
    }
    protect_inputs(resolved, &plan)?;
    let permissions = match fs::metadata(&resolved.output) {
        Ok(metadata) => metadata.permissions(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => default_file_permissions(parent)?,
        Err(error) => {
            return Err(Error::other(format!(
                "{}: {error}",
                resolved.output.display()
            )));
        }
    };
    temporary
        .as_file()
        .set_permissions(permissions)
        .map_err(|error| Error::other(format!("{}: {error}", resolved.output.display())))?;
    temporary
        .persist(&resolved.output)
        .map_err(|error| Error::other(format!("{}: {}", resolved.output.display(), error.error)))?;
    fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| Error::other(format!("{}: {error}", parent.display())))?;
    Ok(report)
}

pub(crate) fn verify_manifest(resolved: &ResolvedManifest) -> Result<PacketReport> {
    let source = Pdf::load(&resolved.source)?;
    check_source(resolved, &source)?;
    let plan = overlay_plan(&resolved.manifest, &source)?;
    let output = Pdf::load(&resolved.output)?;
    let source_snapshots = snapshot_pages(&source)?;
    let encoded_images = decode_overlay_images(resolved, &plan)?;
    verify_output(
        resolved,
        &source.inspection,
        &source_snapshots,
        &output,
        &plan,
        &encoded_images,
    )
}

pub(crate) fn verify_output(
    resolved: &ResolvedManifest,
    source: &PdfInspection,
    source_snapshots: &BTreeMap<u32, PageSnapshot>,
    output: &Pdf,
    plan: &BTreeMap<u32, Vec<Overlay<'_>>>,
    encoded_images: &BTreeMap<usize, EncodedImage>,
) -> Result<PacketReport> {
    let inspection = &output.inspection;
    if let Some(expected) = &resolved.manifest.expected_output_sha256 {
        if !inspection.sha256.eq_ignore_ascii_case(expected) {
            return Err(Error::target(format!(
                "output sha256 mismatch: expected {expected}, got {}",
                inspection.sha256
            )));
        }
    }
    if source.page_count != inspection.page_count {
        return Err(Error::target(format!(
            "page count changed: source {}, output {}",
            source.page_count, inspection.page_count
        )));
    }
    for (source_page, output_page) in source.pages.iter().zip(&inspection.pages) {
        if source_page != output_page {
            return Err(Error::target(format!(
                "page {} geometry changed",
                source_page.page
            )));
        }
    }
    if let Some(minimum) = resolved.manifest.min_output_bytes {
        if inspection.bytes < minimum {
            return Err(Error::target(format!(
                "output is too small: {} < {minimum} bytes",
                inspection.bytes
            )));
        }
    }
    if let Some(maximum) = resolved.manifest.max_output_bytes {
        if inspection.bytes > maximum {
            return Err(Error::target(format!(
                "output is too large: {} > {maximum} bytes",
                inspection.bytes
            )));
        }
    }
    for (&page, &page_id) in &output.page_ids {
        let overlays = plan.get(&page).map_or(&[][..], Vec::as_slice);
        let snapshot = source_snapshots
            .get(&page)
            .ok_or_else(|| Error::target(format!("page {page}: missing source snapshot")))?;
        verify_page(
            &output.document,
            page_id,
            snapshot,
            overlays,
            encoded_images,
        )
        .map_err(|error| Error::target(format!("page {page}: {error}")))?;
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

pub(crate) fn verify_page(
    document: &Document,
    page: ObjectId,
    snapshot: &PageSnapshot,
    overlays: &[Overlay<'_>],
    encoded_images: &BTreeMap<usize, EncodedImage>,
) -> Result<()> {
    let contents = page_contents(document, page)?;
    let start = contents
        .len()
        .checked_sub(overlays.len())
        .ok_or_else(|| Error::target("missing overlay content streams"))?;
    let resources = cloned_page_resources(document, page)?;

    for (overlay, object) in overlays.iter().zip(&contents[start..]) {
        let stream = resolve_object(document, object)?
            .as_stream()
            .map_err(Error::target)?;
        // The exact commands and marker must match, in manifest order, after original content.
        // Generated overlay streams are uncompressed.
        if stream.dict.has(b"Filter") || stream.content != overlay.content() {
            return Err(Error::target(format!(
                "operation {} content does not match the manifest",
                overlay.number
            )));
        }
        let matches = match overlay.operation {
            Operation::Image { .. } => {
                let encoded = encoded_images
                    .get(&overlay.number)
                    .ok_or_else(|| Error::target("missing decoded overlay image"))?;
                let xobjects = nested_dictionary(document, &resources, b"XObject")?;
                match xobjects
                    .get(overlay.resource.as_bytes())
                    .ok()
                    .and_then(|value| resolve_object(document, value).ok())
                {
                    Some(Object::Stream(stream)) => {
                        verify_image_xobject(document, stream, encoded)?
                    }
                    _ => false,
                }
            }
            Operation::Text { .. } => {
                let fonts = nested_dictionary(document, &resources, b"Font")?;
                fonts
                    .get(overlay.resource.as_bytes())
                    .ok()
                    .and_then(|value| resolve_object(document, value).ok())
                    .and_then(|value| value.as_dict().ok())
                    .is_some_and(|dictionary| {
                        dictionary.len() == 3
                            && dict_name(document, dictionary, b"Type") == Some(b"Font")
                            && dict_name(document, dictionary, b"Subtype") == Some(b"Type1")
                            && dict_name(document, dictionary, b"BaseFont") == Some(b"Helvetica")
                    })
            }
        };
        if !matches {
            return Err(Error::target(format!(
                "operation {} resource {} is missing or invalid",
                overlay.number, overlay.resource
            )));
        }
    }

    let prefix = &contents[..start];
    if overlays.is_empty() || snapshot.contents.is_empty() {
        if prefix.len() != snapshot.contents.len() {
            return Err(Error::target("original content streams were modified"));
        }
        for (object, expected) in prefix.iter().zip(&snapshot.contents) {
            if snapshot_stream(document, object)? != *expected {
                return Err(Error::target("original content streams were modified"));
            }
        }
    } else {
        if prefix.len() != snapshot.contents.len() + 2 {
            return Err(Error::target("original content streams were modified"));
        }
        let open = snapshot_stream(document, &prefix[0])?;
        let close = snapshot_stream(document, &prefix[prefix.len() - 1])?;
        if !open.dict.is_empty()
            || open.content != b"q\n"
            || !close.dict.is_empty()
            || close.content != b"\nQ\n"
        {
            return Err(Error::target("original content streams were modified"));
        }
        for (object, expected) in prefix[1..prefix.len() - 1].iter().zip(&snapshot.contents) {
            if snapshot_stream(document, object)? != *expected {
                return Err(Error::target("original content streams were modified"));
            }
        }
    }

    let mut other_resources = BTreeMap::new();
    for (key, value) in &resources {
        if key == b"Font" || key == b"XObject" {
            continue;
        }
        let canonical = canonicalize_object(document, value, &mut Vec::new())?;
        if canonical != CanonicalObject::Null {
            other_resources.insert(key.clone(), canonical);
        }
    }
    if other_resources != snapshot.other_resources {
        return Err(Error::target("page Resources were modified"));
    }

    let added_fonts = overlays
        .iter()
        .filter(|overlay| matches!(overlay.operation, Operation::Text { .. }))
        .map(|overlay| overlay.resource.as_bytes())
        .collect::<BTreeSet<_>>();
    let added_xobjects = overlays
        .iter()
        .filter(|overlay| matches!(overlay.operation, Operation::Image { .. }))
        .map(|overlay| overlay.resource.as_bytes())
        .collect::<BTreeSet<_>>();

    if added_fonts.is_empty()
        && !snapshot.had_font_dict
        && has_non_null_entry(document, &resources, b"Font")?
    {
        return Err(Error::target("page Font resources were modified"));
    }
    let out_font_dict = nested_dictionary(document, &resources, b"Font")?;
    let mut preserved_fonts = BTreeMap::new();
    for (key, value) in &out_font_dict {
        if added_fonts.contains(key.as_slice()) {
            continue;
        }
        let canonical = canonicalize_object(document, value, &mut Vec::new())?;
        if canonical != CanonicalObject::Null {
            preserved_fonts.insert(key.clone(), canonical);
        }
    }
    if preserved_fonts != snapshot.fonts {
        return Err(Error::target("page Font resources were modified"));
    }

    if added_xobjects.is_empty()
        && !snapshot.had_xobject_dict
        && has_non_null_entry(document, &resources, b"XObject")?
    {
        return Err(Error::target("page XObject resources were modified"));
    }
    let out_xobject_dict = nested_dictionary(document, &resources, b"XObject")?;
    let mut preserved_xobjects = BTreeMap::new();
    for (key, value) in &out_xobject_dict {
        if added_xobjects.contains(key.as_slice()) {
            continue;
        }
        let canonical = canonicalize_object(document, value, &mut Vec::new())?;
        if canonical != CanonicalObject::Null {
            preserved_xobjects.insert(key.clone(), canonical);
        }
    }
    if preserved_xobjects != snapshot.xobjects {
        return Err(Error::target("page XObject resources were modified"));
    }

    Ok(())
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
    fn property_overlay_text_content_round_trips_through_pdf_parser() {
        let mut seed = 0x243f_6a88_85a3_08d3_u64;
        let mut next_u64 = || {
            let mut x = seed;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            seed = x;
            x
        };

        for index in 1..=256 {
            let len = (next_u64() % 80 + 1) as usize;
            let text = (0..len)
                .map(|_| (b' ' + (next_u64() % 95) as u8) as char)
                .collect::<String>();
            let x = ((next_u64() % 200_000) as f64 - 100_000.0) / 100.0;
            let y = ((next_u64() % 200_000) as f64 - 100_000.0) / 100.0;
            let size = ((next_u64() % 7200) + 1) as f64 / 100.0;
            let operation = Operation::Text {
                page: 1,
                text: text.clone(),
                x,
                y,
                size,
            };
            let overlay = Overlay {
                number: index,
                operation: &operation,
                resource: "DPFont".to_string(),
            };
            let bytes = overlay.content();
            let decoded = lopdf::content::Content::decode(&bytes).unwrap();
            assert_eq!(decoded.operations.len(), 5);
            assert_eq!(decoded.operations[0].operator, "BT");
            assert_eq!(decoded.operations[1].operator, "Tf");
            assert_eq!(decoded.operations[2].operator, "Td");
            assert_eq!(decoded.operations[3].operator, "Tj");
            assert_eq!(decoded.operations[4].operator, "ET");
            assert_eq!(
                decoded.operations[3].operands[0].as_str().unwrap(),
                text.as_bytes()
            );
        }
    }
}
