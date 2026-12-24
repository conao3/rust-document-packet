use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use image::metadata::Orientation;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use serde::Serialize;

use crate::{
    content::{StateBalance, state_balance},
    error::{Error, Result},
    font::{Font, TrueTypeSubset},
    geometry::{Frame, matrix_operands, number},
    manifest::{Operation, ValidatedManifest, is_drawable_extent},
    pdf::{PageInspection, Pdf, PdfInspection, inherited_optional, resolve_object},
    picture::Picture,
    sha256::Sha256Hex,
};

const MAX_RESOURCE_DEPTH: usize = 64;
const MAX_DECODED_STREAM_BYTES: usize = 256 * 1024 * 1024;
/// Height of Helvetica capitals for a font size of one.
const TEXT_HEIGHT: f64 = 0.718;

/// The verified state of a packet.
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PacketReport {
    pub source_file: PathBuf,
    pub source_sha256: Sha256Hex,
    pub output_file: PathBuf,
    pub output_sha256: Sha256Hex,
    pub output_bytes: u64,
    pub page_count: usize,
    pub operation_count: usize,
    /// Whether the manifest pins the source digest.
    pub source_sha_pinned: bool,
    /// Whether the manifest pins the output digest.
    pub output_sha_pinned: bool,
    /// Suspicious but accepted conditions.
    pub warnings: Vec<String>,
}

/// An object that overlays draw with, shared by all overlays that name its index.
enum Asset {
    Picture(Picture),
    Font(Font),
}

impl Asset {
    fn install(&self, document: &mut Document) -> Result<ObjectId> {
        match self {
            Self::Picture(picture) => picture.install(document),
            Self::Font(font) => font.install(document),
        }
    }

    fn category(&self) -> &'static str {
        match self {
            Self::Picture(_) => "XObject",
            Self::Font(_) => "Font",
        }
    }
}

struct Overlay {
    number: usize,
    asset: usize,
    resource: String,
    content: Vec<u8>,
}

struct PagePlan {
    overlays: Vec<Overlay>,
    /// Streams around the original content that isolate its graphics state.
    open: Vec<u8>,
    close: Vec<u8>,
}

#[derive(Default)]
struct Plan {
    pages: BTreeMap<u32, PagePlan>,
    assets: Vec<Asset>,
    warnings: Vec<String>,
}

fn sha256(path: &Path) -> Result<Sha256Hex> {
    fs::read(path)
        .map(|bytes| Sha256Hex::digest(&bytes))
        .map_err(|error| Error::target(format!("{}: {error}", path.display())))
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

fn operation_page(operation: &Operation) -> u32 {
    match operation {
        Operation::Image { page, .. } | Operation::Text { page, .. } => *page,
    }
}

fn legacy_content(number: usize, resource: &str, operation: &Operation, font: &Font) -> String {
    match operation {
        Operation::Image {
            x,
            y,
            width,
            height,
            ..
        } => format!(
            "% document-packet:op-{number}\nq\n{width:.4} 0 0 {height:.4} {x:.4} {y:.4} cm\n/{resource} Do\nQ\n"
        ),
        Operation::Text {
            text, x, y, size, ..
        } => format!(
            "% document-packet:op-{number}\nBT\n/{resource} {size:.4} Tf\n{x:.4} {y:.4} Td\n{} Tj\nET\n",
            font.show_operand(text)
        ),
    }
}

fn picture_content(number: usize, resource: &str, matrix: [f64; 6]) -> String {
    format!(
        "% document-packet:op-{number}\nq\n{} cm\n/{resource} Do\nQ\n",
        matrix_operands(matrix)
    )
}

fn text_content(
    operation: usize,
    resource: &str,
    matrix: [f64; 6],
    size: f64,
    shown: &str,
) -> String {
    format!(
        "% document-packet:op-{operation}\nq\n0 g\nBT\n/{resource} {} Tf\n{} Tm\n{shown} Tj\nET\nQ\n",
        number(size),
        matrix_operands(matrix)
    )
}

/// Returns the balance of graphics state operators over all content streams of a page.
fn page_state_balance(document: &Document, page: ObjectId) -> Result<StateBalance> {
    let mut content = Vec::new();
    for object in page_contents(document, page)? {
        let stream = resolve_object(document, &object)?
            .as_stream()
            .map_err(Error::target)?;
        let decoded = stream
            .decompressed_content_with_limit(MAX_DECODED_STREAM_BYTES)
            .map_err(|error| Error::target(format!("cannot decode page Contents: {error}")))?;
        content.extend_from_slice(&decoded);
        content.push(b'\n');
    }
    Ok(state_balance(&content))
}

/// Loads overlay assets once per plan.
struct AssetLoader<'a> {
    manifest: &'a ValidatedManifest,
    assets: Vec<Asset>,
    pictures: BTreeMap<PathBuf, (usize, Orientation)>,
    fonts: BTreeMap<Option<PathBuf>, usize>,
}

impl AssetLoader<'_> {
    fn is_legacy(&self) -> bool {
        self.manifest.manifest().schema == 1
    }

    fn add(&mut self, asset: Asset) -> usize {
        self.assets.push(asset);
        self.assets.len() - 1
    }

    fn picture(&mut self, path: &Path) -> Result<(usize, Orientation)> {
        let path = self.manifest.resolve(path);
        if self.is_legacy() {
            let picture = Picture::load_rgb(&path)?;
            return Ok((self.add(Asset::Picture(picture)), Orientation::NoTransforms));
        }
        if let Some(&loaded) = self.pictures.get(&path) {
            return Ok(loaded);
        }
        let (picture, orientation) = Picture::load(&path)?;
        let index = self
            .assets
            .iter()
            .position(|asset| matches!(asset, Asset::Picture(loaded) if *loaded == picture))
            .unwrap_or_else(|| self.add(Asset::Picture(picture)));
        self.pictures.insert(path, (index, orientation));
        Ok((index, orientation))
    }

    fn font(&mut self, path: Option<&Path>) -> Result<usize> {
        let path = path.map(|path| self.manifest.resolve(path));
        if let Some(&index) = self.fonts.get(&path) {
            return Ok(index);
        }
        let font = match &path {
            None if self.is_legacy() => Font::Helvetica,
            None => Font::HelveticaWinAnsi,
            Some(path) => {
                let characters = self
                    .manifest
                    .manifest()
                    .operations
                    .iter()
                    .filter_map(|operation| match operation {
                        Operation::Text {
                            text,
                            font: Some(font),
                            ..
                        } if self.manifest.resolve(font) == *path => Some(text.chars()),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                Font::TrueType(TrueTypeSubset::load(path, &characters)?)
            }
        };
        let index = self.add(Asset::Font(font));
        self.fonts.insert(path, index);
        Ok(index)
    }

    fn loaded_font(&self, index: usize) -> &Font {
        match &self.assets[index] {
            Asset::Font(font) => font,
            Asset::Picture(_) => unreachable!("font indexes name fonts"),
        }
    }
}

fn build_plan(manifest: &ValidatedManifest, source: &Pdf) -> Result<Plan> {
    let mut plan = Plan::default();
    if source.is_signed() {
        if !manifest.manifest().allow_invalidating_signatures {
            return Err(Error::target(
                "source PDF is digitally signed and the output would invalidate its signatures; set allow_invalidating_signatures to true to accept this",
            ));
        }
        plan.warnings
            .push("digital signatures of the source are invalid in the output".to_string());
    }
    let mut pages = BTreeMap::<_, Vec<_>>::new();
    for (index, operation) in manifest.manifest().operations.iter().enumerate() {
        let number = index + 1;
        let page = operation_page(operation);
        if !source.page_ids.contains_key(&page) {
            return Err(Error::target(format!(
                "operation {number}: page {page} does not exist"
            )));
        }
        pages.entry(page).or_default().push((number, operation));
    }
    let mut loader = AssetLoader {
        manifest,
        assets: Vec::new(),
        pictures: BTreeMap::new(),
        fonts: BTreeMap::new(),
    };
    for (page, operations) in pages {
        if loader.is_legacy() {
            // Schema 1 embeds one font object per page.
            loader.fonts.clear();
        }
        let inspection = &source.inspection.pages[page as usize - 1];
        let page_plan = plan_page(
            &source.document,
            source.page_ids[&page],
            inspection,
            &operations,
            &mut loader,
            &mut plan.warnings,
        )
        .map_err(|error| Error::target(format!("page {page}: {error}")))?;
        plan.pages.insert(page, page_plan);
    }
    plan.assets = loader.assets;
    Ok(plan)
}

fn plan_page(
    document: &Document,
    page_id: ObjectId,
    page: &PageInspection,
    operations: &[(usize, &Operation)],
    loader: &mut AssetLoader<'_>,
    warnings: &mut Vec<String>,
) -> Result<PagePlan> {
    let legacy = loader.is_legacy();
    let balance = match page_state_balance(document, page_id) {
        Ok(balance) => balance,
        // Schema 1 does not depend on the balance.
        Err(_) if legacy => StateBalance::default(),
        Err(error) => return Err(error),
    };
    if !balance.is_balanced() {
        let consequence = if legacy {
            "overlays may be misplaced (schema 2 compensates)"
        } else {
            "the output compensates"
        };
        warnings.push(format!(
            "page {}: original content has {} unmatched q and {} unmatched Q operators; {consequence}",
            page.page, balance.unmatched_saves, balance.unmatched_restores
        ));
    }
    let (open, close) = if legacy {
        (b"q\n".to_vec(), b"\nQ\n".to_vec())
    } else {
        let saves = balance.unmatched_restores + 1;
        let restores = balance.unmatched_saves + 1;
        (
            "q\n".repeat(saves).into_bytes(),
            format!("\n{}", "Q\n".repeat(restores)).into_bytes(),
        )
    };

    let resources = cloned_page_resources(document, page_id)?;
    let mut fonts = nested_dictionary(document, &resources, b"Font")?;
    let images = nested_dictionary(document, &resources, b"XObject")?;
    let mut font_names = BTreeMap::new();
    let frame = Frame::new(
        loader
            .manifest
            .manifest()
            .coordinate_space
            .unwrap_or_default(),
        page,
    );
    let mut overlays = Vec::with_capacity(operations.len());
    for &(number, operation) in operations {
        let fail = |error| Error::target(format!("operation {number}: {error}"));
        let too_small = || Error::target(format!("operation {number}: too small to draw"));
        let (asset, resource, content, bounds) = match operation {
            Operation::Image {
                path,
                x,
                y,
                width,
                height,
                ..
            } => {
                let (asset, orientation) = loader.picture(path).map_err(fail)?;
                let resource = unused_name(&images, &format!("DPImg{number}"));
                if ![*width, *height]
                    .iter()
                    .all(|extent| is_drawable_extent(extent * frame.scale))
                {
                    return Err(too_small());
                }
                let bounds = [*x, *y, *width, *height];
                let content = if legacy {
                    legacy_content(number, &resource, operation, &Font::Helvetica)
                } else {
                    picture_content(number, &resource, frame.image_matrix(bounds, orientation))
                };
                (asset, resource, content, bounds)
            }
            Operation::Text {
                text,
                x,
                y,
                size,
                font,
                ..
            } => {
                let asset = loader.font(font.as_deref()).map_err(fail)?;
                let resource = font_names
                    .entry(asset)
                    .or_insert_with(|| {
                        let name = unused_name(&fonts, "DPFont");
                        fonts.set(name.as_bytes(), Object::Null);
                        name
                    })
                    .clone();
                if !is_drawable_extent(size * frame.scale) {
                    return Err(too_small());
                }
                let font = loader.loaded_font(asset);
                let bounds = [*x, *y, font.advance(text) * size, TEXT_HEIGHT * size];
                let content = if legacy {
                    legacy_content(number, &resource, operation, font)
                } else {
                    text_content(
                        number,
                        &resource,
                        frame.text_matrix([*x, *y]),
                        size * frame.scale,
                        &font.show_operand(text),
                    )
                };
                (asset, resource, content, bounds)
            }
        };
        if let Some(problem) = frame.visibility_problem(bounds, page) {
            warnings.push(format!("page {}: operation {number} {problem}", page.page));
        }
        overlays.push(Overlay {
            number,
            asset,
            resource,
            content: content.into_bytes(),
        });
    }
    Ok(PagePlan {
        overlays,
        open,
        close,
    })
}

fn check_source(manifest: &ValidatedManifest, source: &Pdf) -> Result<()> {
    if let Some(expected) = manifest.expected_source_sha256()
        && source.inspection.sha256 != *expected
    {
        return Err(Error::target(format!(
            "source sha256 mismatch: expected {expected}, got {}",
            source.inspection.sha256
        )));
    }
    if let Some(expected) = manifest.manifest().expected_page_count
        && source.inspection.page_count != expected
    {
        return Err(Error::target(format!(
            "source page count mismatch: expected {expected}, got {}",
            source.inspection.page_count
        )));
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
                    && let Ok(canonical) = fs::canonicalize(&normalized)
                {
                    normalized = canonical;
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

fn protect_inputs(manifest: &ValidatedManifest) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let inputs = [
        (manifest.source().to_path_buf(), false),
        (manifest.manifest_file().to_path_buf(), true),
    ]
    .into_iter()
    .chain(manifest.overlay_files().map(|path| (path, false)))
    .collect::<Vec<_>>();
    let output_path = manifest.output();

    let output = match fs::symlink_metadata(output_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if let Ok(target) = fs::canonicalize(output_path) {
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
                output_path.display()
            )));
        }
        Ok(metadata) if metadata.is_file() => Some(metadata),
        Ok(_) => {
            return Err(Error::other(format!(
                "{}: output must be a regular file",
                output_path.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(Error::other(format!("{}: {error}", output_path.display())));
        }
    };

    let normalized_output = normalize_target_path(output_path)?;
    for (input, allow_missing) in inputs {
        match fs::metadata(&input) {
            Ok(metadata) => {
                if let Some(output) = &output
                    && (output.dev(), output.ino()) == (metadata.dev(), metadata.ino())
                {
                    return Err(Error::target(format!(
                        "output must not refer to input file {}",
                        input.display()
                    )));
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
                if let Ok(normalized_input) = normalize_target_path(&input)
                    && normalized_output == normalized_input
                {
                    return Err(Error::target(format!(
                        "output must not refer to input file {}",
                        input.display()
                    )));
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
struct PageSnapshot {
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

/// Decodes the Flate streams that this crate compressed, so that verification does not depend on
/// the compressor.
fn decode_flate_streams(object: CanonicalObject) -> Result<CanonicalObject> {
    let decode_entries = |entries: BTreeMap<Vec<u8>, CanonicalObject>| {
        entries
            .into_iter()
            .map(|(key, value)| Ok((key, decode_flate_streams(value)?)))
            .collect::<Result<BTreeMap<_, _>>>()
    };
    match object {
        CanonicalObject::Array(items) => items
            .into_iter()
            .map(decode_flate_streams)
            .collect::<Result<Vec<_>>>()
            .map(CanonicalObject::Array),
        CanonicalObject::Dictionary(entries) => {
            decode_entries(entries).map(CanonicalObject::Dictionary)
        }
        CanonicalObject::Stream { dict, content } => {
            let mut dict = decode_entries(dict)?;
            let flate = CanonicalObject::Name(b"FlateDecode".to_vec());
            if dict.get(b"Filter".as_slice()) != Some(&flate)
                || dict.contains_key(b"DecodeParms".as_slice())
            {
                return Ok(CanonicalObject::Stream { dict, content });
            }
            dict.remove(b"Filter".as_slice());
            let mut stream = Stream::new(Dictionary::new(), content);
            stream.dict.set("Filter", "FlateDecode");
            let content = stream
                .decompressed_content_with_limit(MAX_DECODED_STREAM_BYTES)
                .map_err(Error::target)?;
            Ok(CanonicalObject::Stream { dict, content })
        }
        other => Ok(other),
    }
}

fn canonical_asset(document: &Document, object: &Object) -> Result<CanonicalObject> {
    canonicalize_object(document, object, &mut Vec::new()).and_then(decode_flate_streams)
}

/// The resource categories and canonical objects that the assets of a plan produce.
fn expected_assets(plan: &Plan) -> Result<Vec<(&'static str, CanonicalObject)>> {
    plan.assets
        .iter()
        .map(|asset| {
            let mut document = Document::new();
            let id = asset.install(&mut document)?;
            let object = canonical_asset(&document, &Object::Reference(id))?;
            Ok((asset.category(), object))
        })
        .collect()
}

fn overlay_page(
    document: &mut Document,
    page: ObjectId,
    plan: &PagePlan,
    assets: &[Asset],
    installed: &mut BTreeMap<usize, ObjectId>,
) -> Result<()> {
    let original = page_contents(document, page)?;
    let mut contents = Vec::with_capacity(original.len() + plan.overlays.len() + 2);
    if !original.is_empty() {
        contents.push(content_stream(document, plan.open.clone()));
        contents.extend(original);
        contents.push(content_stream(document, plan.close.clone()));
    }
    let mut resources = cloned_page_resources(document, page)?;
    let mut added = BTreeMap::<_, Dictionary>::new();
    for overlay in &plan.overlays {
        let asset = &assets[overlay.asset];
        let id = match installed.get(&overlay.asset) {
            Some(id) => *id,
            None => {
                let id = asset.install(document).map_err(|error| {
                    Error::target(format!("operation {}: {error}", overlay.number))
                })?;
                installed.insert(overlay.asset, id);
                id
            }
        };
        let category = asset.category();
        if !added.contains_key(category) {
            let existing = nested_dictionary(document, &resources, category.as_bytes())?;
            added.insert(category, existing);
        }
        added
            .get_mut(category)
            .expect("category was inserted")
            .set(overlay.resource.as_bytes(), id);
        contents.push(content_stream(document, overlay.content.clone()));
    }
    // Font precedes XObject.
    for (category, dictionary) in added {
        resources.set(category, dictionary);
    }
    set_page_field(document, page, "Contents", contents)?;
    set_page_field(document, page, "Resources", resources)
}

/// Everything about a source and a manifest that producing or verifying an output needs.
struct Prepared {
    document: Document,
    page_ids: BTreeMap<u32, ObjectId>,
    inspection: PdfInspection,
    snapshots: BTreeMap<u32, PageSnapshot>,
    plan: Plan,
}

impl Prepared {
    fn load(manifest: &ValidatedManifest) -> Result<Self> {
        let source = Pdf::load(manifest.source())?;
        check_source(manifest, &source)?;
        let plan = build_plan(manifest, &source)?;
        let snapshots = snapshot_pages(&source)?;
        Ok(Self {
            document: source.document,
            page_ids: source.page_ids,
            inspection: source.inspection,
            snapshots,
            plan,
        })
    }

    /// Consumes the source document and returns the bytes of the output.
    fn render_output(&mut self) -> Result<Vec<u8>> {
        let mut document = std::mem::take(&mut self.document);
        let mut installed = BTreeMap::new();
        for (page, page_plan) in &self.plan.pages {
            overlay_page(
                &mut document,
                self.page_ids[page],
                page_plan,
                &self.plan.assets,
                &mut installed,
            )
            .map_err(|error| Error::target(format!("page {page}: {error}")))?;
        }
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).map_err(Error::other)?;
        Ok(bytes)
    }
}

/// Produces and verifies the output in memory, without writing any file.
pub fn check_manifest(manifest: &ValidatedManifest) -> Result<PacketReport> {
    protect_inputs(manifest)?;
    let mut prepared = Prepared::load(manifest)?;
    let bytes = prepared.render_output()?;
    let candidate = Pdf::parse(manifest.output(), &bytes)?;
    verify_output(manifest, &prepared, &candidate)
}

/// Writes the output PDF after verifying it.
pub fn apply_manifest(manifest: &ValidatedManifest) -> Result<PacketReport> {
    protect_inputs(manifest)?;
    let mut prepared = Prepared::load(manifest)?;
    let bytes = prepared.render_output()?;
    let output = manifest.output();
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| Error::other(format!("{}: {error}", parent.display())))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| Error::other(format!("{}: {error}", parent.display())))?;
    temporary.write_all(&bytes).map_err(Error::other)?;
    drop(bytes);
    temporary.as_file().sync_all().map_err(Error::other)?;
    let candidate = Pdf::load(temporary.path())?;
    let report = verify_output(manifest, &prepared, &candidate)?;
    if sha256(manifest.source())? != report.source_sha256 {
        return Err(Error::target("source PDF changed while applying manifest"));
    }
    protect_inputs(manifest)?;
    let permissions = match fs::metadata(output) {
        Ok(metadata) => metadata.permissions(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => default_file_permissions(parent)?,
        Err(error) => {
            return Err(Error::other(format!("{}: {error}", output.display())));
        }
    };
    temporary
        .as_file()
        .set_permissions(permissions)
        .map_err(|error| Error::other(format!("{}: {error}", output.display())))?;
    temporary
        .persist(output)
        .map_err(|error| Error::other(format!("{}: {}", output.display(), error.error)))?;
    fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| Error::other(format!("{}: {error}", parent.display())))?;
    Ok(report)
}

/// Verifies an existing output PDF.
pub fn verify_manifest(manifest: &ValidatedManifest) -> Result<PacketReport> {
    let prepared = Prepared::load(manifest)?;
    let output = Pdf::load(manifest.output())?;
    verify_output(manifest, &prepared, &output)
}

fn verify_output(
    manifest: &ValidatedManifest,
    prepared: &Prepared,
    output: &Pdf,
) -> Result<PacketReport> {
    let source = &prepared.inspection;
    let inspection = &output.inspection;
    if let Some(expected) = manifest.expected_output_sha256()
        && inspection.sha256 != *expected
    {
        return Err(Error::target(format!(
            "output sha256 mismatch: expected {expected}, got {}",
            inspection.sha256
        )));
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
    if let Some(minimum) = manifest.manifest().min_output_bytes
        && inspection.bytes < minimum
    {
        return Err(Error::target(format!(
            "output is too small: {} < {minimum} bytes",
            inspection.bytes
        )));
    }
    if let Some(maximum) = manifest.manifest().max_output_bytes
        && inspection.bytes > maximum
    {
        return Err(Error::target(format!(
            "output is too large: {} > {maximum} bytes",
            inspection.bytes
        )));
    }
    let assets = expected_assets(&prepared.plan)?;
    for (page, &page_id) in &output.page_ids {
        let snapshot = prepared
            .snapshots
            .get(page)
            .ok_or_else(|| Error::target(format!("page {page}: missing source snapshot")))?;
        verify_page(
            &output.document,
            page_id,
            snapshot,
            prepared.plan.pages.get(page),
            &assets,
        )
        .map_err(|error| Error::target(format!("page {page}: {error}")))?;
    }
    Ok(PacketReport {
        source_file: manifest.source().to_path_buf(),
        source_sha256: source.sha256.clone(),
        output_file: manifest.output().to_path_buf(),
        output_sha256: inspection.sha256.clone(),
        output_bytes: inspection.bytes,
        page_count: inspection.page_count,
        operation_count: manifest.manifest().operations.len(),
        source_sha_pinned: manifest.expected_source_sha256().is_some(),
        output_sha_pinned: manifest.expected_output_sha256().is_some(),
        warnings: prepared.plan.warnings.clone(),
    })
}

fn verify_page(
    document: &Document,
    page: ObjectId,
    snapshot: &PageSnapshot,
    plan: Option<&PagePlan>,
    assets: &[(&str, CanonicalObject)],
) -> Result<()> {
    let overlays = plan.map_or(&[][..], |plan| plan.overlays.as_slice());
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
        if stream.dict.has(b"Filter") || stream.content != overlay.content {
            return Err(Error::target(format!(
                "operation {} content does not match the manifest",
                overlay.number
            )));
        }
        let (category, expected) = &assets[overlay.asset];
        let matches = nested_dictionary(document, &resources, category.as_bytes())?
            .get(overlay.resource.as_bytes())
            .is_ok_and(|object| {
                canonical_asset(document, object).is_ok_and(|asset| asset == *expected)
            });
        if !matches {
            return Err(Error::target(format!(
                "operation {} resource {} is missing or invalid",
                overlay.number, overlay.resource
            )));
        }
    }

    let modified = || Error::target("original content streams were modified");
    let mut original = &contents[..start];
    if let Some(plan) = plan.filter(|_| !snapshot.contents.is_empty()) {
        let [open, inner @ .., close] = original else {
            return Err(modified());
        };
        for (object, expected) in [(open, &plan.open), (close, &plan.close)] {
            let stream = snapshot_stream(document, object)?;
            if !stream.dict.is_empty() || stream.content != *expected {
                return Err(modified());
            }
        }
        original = inner;
    }
    if original.len() != snapshot.contents.len() {
        return Err(modified());
    }
    for (object, expected) in original.iter().zip(&snapshot.contents) {
        if snapshot_stream(document, object)? != *expected {
            return Err(modified());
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

    let added = |category| {
        overlays
            .iter()
            .filter(|overlay| assets[overlay.asset].0 == category)
            .map(|overlay| overlay.resource.as_bytes())
            .collect::<BTreeSet<_>>()
    };
    let added_fonts = added("Font");
    let added_xobjects = added("XObject");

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
    use lopdf::dictionary;

    use super::*;
    use crate::manifest::Manifest;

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
        let resolved = ValidatedManifest::new(
            Manifest {
                schema: 1,
                source: source.clone(),
                output: output.clone(),
                expected_source_sha256: Some(sha256(&source).unwrap().to_string()),
                expected_output_sha256: None,
                expected_page_count: Some(1),
                min_output_bytes: Some(100),
                max_output_bytes: None,
                allow_invalidating_signatures: false,
                coordinate_space: None,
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
                        font: None,
                    },
                ],
            },
            &directory.path().join("manifest.json"),
        )
        .unwrap();
        let checked = check_manifest(&resolved).unwrap();
        assert!(!output.exists());
        let report = apply_manifest(&resolved).unwrap();
        assert_eq!(checked.output_sha256, report.output_sha256);
        assert_eq!(report.page_count, 1);
        assert_eq!(report.operation_count, 2);
        assert_eq!(fs::read(&source).unwrap(), source_before);
        verify_manifest(&resolved).unwrap();

        let output_document = Document::load(&output).unwrap();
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
                font: None,
            };
            let content = legacy_content(index, "DPFont", &operation, &Font::Helvetica);
            let decoded = lopdf::content::Content::decode(content.as_bytes()).unwrap();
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
