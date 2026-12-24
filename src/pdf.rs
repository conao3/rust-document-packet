use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use lopdf::{Document, Object, ObjectId};
use serde::Serialize;

use crate::{
    error::{Error, Result},
    sha256::Sha256Hex,
};

pub(crate) struct Pdf {
    pub document: Document,
    pub inspection: PdfInspection,
    pub page_ids: BTreeMap<u32, ObjectId>,
}

/// Identity and page attributes of a PDF.
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PdfInspection {
    pub pdf_file: PathBuf,
    pub sha256: Sha256Hex,
    pub bytes: u64,
    pub page_count: usize,
    pub pages: Vec<PageInspection>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct PageInspection {
    pub page: u32,
    pub width_points: f64,
    pub height_points: f64,
    pub rotation: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geometry: Option<PageGeometry>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct PageGeometry {
    pub media_box: [f64; 4],
    pub crop_box: [f64; 4],
    pub visible_box: [f64; 4],
    pub user_unit: f64,
    pub display_width_points: f64,
    pub display_height_points: f64,
}

impl PageInspection {
    fn loaded_geometry(&self) -> &PageGeometry {
        self.geometry
            .as_ref()
            .expect("loaded pages have a geometry")
    }

    pub(crate) fn visible_box(&self) -> [f64; 4] {
        self.loaded_geometry().visible_box
    }

    pub(crate) fn user_unit(&self) -> f64 {
        self.loaded_geometry().user_unit
    }
}

impl Pdf {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)
            .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
        Self::parse(path, &bytes)
    }

    /// Parses the bytes of the PDF at `path`.
    pub fn parse(path: &Path, bytes: &[u8]) -> Result<Self> {
        let document = Document::load_mem(bytes)
            .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
        if document.is_encrypted() || document.was_encrypted() || document.trailer.has(b"Encrypt") {
            return Err(Error::target(format!(
                "{}: encrypted PDFs are not supported",
                path.display()
            )));
        }
        let page_ids = document.get_pages();
        if page_ids.is_empty() {
            return Err(Error::target(format!(
                "{}: PDF has no pages",
                path.display()
            )));
        }
        let pages = page_ids
            .iter()
            .map(|(&page, &id)| {
                inspect_page(&document, page, id).map_err(|error| {
                    Error::target(format!("{}: page {page}: {error}", path.display()))
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let inspection = PdfInspection {
            pdf_file: path.to_path_buf(),
            sha256: Sha256Hex::digest(bytes),
            bytes: bytes.len() as u64,
            page_count: pages.len(),
            pages,
        };
        Ok(Self {
            document,
            inspection,
            page_ids,
        })
    }

    /// Whether the document has digital signatures, which any rewrite invalidates.
    pub fn is_signed(&self) -> bool {
        let signature_flags = self
            .document
            .catalog()
            .ok()
            .and_then(|catalog| attribute(&self.document, catalog, b"AcroForm").ok()?)
            .and_then(|form| form.as_dict().ok())
            .and_then(|form| attribute(&self.document, form, b"SigFlags").ok()?)
            .and_then(|flags| flags.as_i64().ok())
            .unwrap_or(0);
        // SignaturesExist and AppendOnly
        signature_flags & 0b11 != 0 || self.document.objects.values().any(contains_signature)
    }
}

fn contains_signature(object: &Object) -> bool {
    match object {
        Object::Array(items) => items.iter().any(contains_signature),
        Object::Dictionary(dictionary) => {
            dictionary.has_type(b"Sig")
                || dictionary.has_type(b"DocTimeStamp")
                || (dictionary.has(b"ByteRange") && dictionary.has(b"Contents"))
                || dictionary
                    .iter()
                    .any(|(_, value)| contains_signature(value))
        }
        _ => false,
    }
}

/// Inspects a PDF, optionally with the boxes and display dimensions of its pages.
pub fn inspect_pdf(path: &Path, include_geometry: bool) -> Result<PdfInspection> {
    let mut inspection = Pdf::load(path)?.inspection;
    if !include_geometry {
        for page in &mut inspection.pages {
            page.geometry = None;
        }
    }
    Ok(inspection)
}

fn inspect_page(document: &Document, page: u32, id: ObjectId) -> Result<PageInspection> {
    let media = inherited_optional(document, id, b"MediaBox")?
        .ok_or_else(|| Error::target("missing MediaBox"))?;
    let media_box = rectangle(document, media, "MediaBox")?;
    let crop_box = match inherited_optional(document, id, b"CropBox")? {
        Some(crop) => rectangle(document, crop, "CropBox")?,
        None => media_box,
    };
    let visible_box = [
        crop_box[0].max(media_box[0]),
        crop_box[1].max(media_box[1]),
        crop_box[2].min(media_box[2]),
        crop_box[3].min(media_box[3]),
    ];
    if visible_box[0] >= visible_box[2] || visible_box[1] >= visible_box[3] {
        return Err(Error::target("CropBox does not intersect MediaBox"));
    }
    let rotation = match inherited_optional(document, id, b"Rotate")? {
        Some(Object::Integer(rotation)) if rotation % 90 == 0 => *rotation,
        Some(Object::Real(rotation))
            if rotation.is_finite()
                && rotation.fract() == 0.0
                && *rotation >= i64::MIN as f64
                && *rotation < i64::MAX as f64
                && (*rotation as i64) % 90 == 0 =>
        {
            *rotation as i64
        }
        Some(_) => {
            return Err(Error::target("Rotate must be an integer multiple of 90"));
        }
        None => 0,
    };
    // Unlike the page boxes and rotation, UserUnit is not inherited.
    let dict = document.get_dictionary(id).map_err(Error::target)?;
    let user_unit = match attribute(document, dict, b"UserUnit")? {
        Some(object) => number(object, "UserUnit")?,
        None => 1.0,
    };
    if user_unit <= 0.0 {
        return Err(Error::target("UserUnit must be positive"));
    }
    let width_points = media_box[2] - media_box[0];
    let height_points = media_box[3] - media_box[1];
    let mut display_width_points = (visible_box[2] - visible_box[0]) * user_unit;
    let mut display_height_points = (visible_box[3] - visible_box[1]) * user_unit;
    if rotation.rem_euclid(180) == 90 {
        std::mem::swap(&mut display_width_points, &mut display_height_points);
    }
    if ![
        width_points,
        height_points,
        display_width_points,
        display_height_points,
    ]
    .into_iter()
    .all(|extent| extent.is_finite() && extent > 0.0)
    {
        return Err(Error::target("page extents must be finite and positive"));
    }
    Ok(PageInspection {
        page,
        width_points,
        height_points,
        rotation,
        geometry: Some(PageGeometry {
            media_box,
            crop_box,
            visible_box,
            user_unit,
            display_width_points,
            display_height_points,
        }),
    })
}

fn rectangle(document: &Document, object: &Object, label: &str) -> Result<[f64; 4]> {
    let values = object
        .as_array()
        .map_err(|_| Error::target(format!("{label} must be an array")))?;
    let [x0, y0, x1, y1] = values.as_slice() else {
        return Err(Error::target(format!("{label} must contain four numbers")));
    };
    let [x0, y0, x1, y1] = [x0, y0, x1, y1]
        .map(|value| resolve_object(document, value).and_then(|value| number(value, label)));
    let (x0, y0, x1, y1) = (x0?, y0?, x1?, y1?);
    if x0 == x1 || y0 == y1 {
        return Err(Error::target(format!(
            "{label} must have positive width and height"
        )));
    }
    Ok([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

fn number(object: &Object, label: &str) -> Result<f64> {
    match object {
        Object::Integer(value) => Ok(*value as f64),
        Object::Real(value) if value.is_finite() => Ok(*value),
        _ => Err(Error::target(format!(
            "{label} must contain finite PDF numbers"
        ))),
    }
}

fn attribute<'a>(
    document: &'a Document,
    dictionary: &'a lopdf::Dictionary,
    key: &[u8],
) -> Result<Option<&'a Object>> {
    match dictionary.get(key) {
        Ok(value) => match resolve_object(document, value)? {
            Object::Null => Ok(None),
            value => Ok(Some(value)),
        },
        Err(_) => Ok(None),
    }
}

pub(crate) fn inherited_optional<'a>(
    document: &'a Document,
    mut id: ObjectId,
    key: &[u8],
) -> Result<Option<&'a Object>> {
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(id) {
            return Err(Error::target(format!(
                "cycle while resolving inherited {}",
                String::from_utf8_lossy(key)
            )));
        }
        let dictionary = document.get_dictionary(id).map_err(Error::target)?;
        if let Some(value) = attribute(document, dictionary, key)? {
            return Ok(Some(value));
        }
        match dictionary.get(b"Parent") {
            Ok(Object::Null) | Err(_) => return Ok(None),
            Ok(Object::Reference(parent)) => id = *parent,
            Ok(_) => {
                return Err(Error::target("page Parent must be an indirect reference"));
            }
        }
    }
}

pub(crate) fn resolve_object<'a>(
    document: &'a Document,
    mut object: &'a Object,
) -> Result<&'a Object> {
    let mut seen = BTreeSet::new();
    while let Object::Reference(id) = object {
        if !seen.insert(*id) {
            return Err(Error::target(format!(
                "cycle while resolving indirect reference {} {}",
                id.0, id.1
            )));
        }
        object = document
            .objects
            .get(id)
            .ok_or_else(|| Error::target(format!("missing indirect object {} {}", id.0, id.1)))?;
    }
    Ok(object)
}

#[cfg(test)]
mod tests {
    use lopdf::{Dictionary, Stream, dictionary};

    use super::*;

    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn property_display_area_is_invariant_under_rotation_and_scaled_by_user_unit() {
        let mut seed = 0x517c_c1b7_2722_0a95_u64;
        for _ in 0..256 {
            let x0 = ((next_u64(&mut seed) % 20_000) as f64 - 10_000.0) / 10.0;
            let y0 = ((next_u64(&mut seed) % 20_000) as f64 - 10_000.0) / 10.0;
            let dx = ((next_u64(&mut seed) % 10_000) + 1) as f64 / 10.0;
            let dy = ((next_u64(&mut seed) % 10_000) + 1) as f64 / 10.0;
            let x1 = if next_u64(&mut seed) & 1 == 0 {
                x0 + dx
            } else {
                x0 - dx
            };
            let y1 = if next_u64(&mut seed) & 1 == 0 {
                y0 + dy
            } else {
                y0 - dy
            };
            let rotation = ((next_u64(&mut seed) % 17) as i64 - 8) * 90;
            let user_unit = ((next_u64(&mut seed) % 500) + 1) as f64 / 50.0;

            let mut document = Document::with_version("1.5");
            let pages_id = document.new_object_id();
            let page_id = document.new_object_id();
            let content_id = document.add_object(Stream::new(Dictionary::new(), Vec::new()));
            document.objects.insert(
                page_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![Object::Real(x0), Object::Real(y0), Object::Real(x1), Object::Real(y1)],
                    "Rotate" => rotation,
                    "UserUnit" => Object::Real(user_unit),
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
            let page = inspect_page(&document, 1, page_id).unwrap();
            let geometry = page.geometry.unwrap();
            let expected_area = dx * dy * user_unit * user_unit;
            let actual_area = geometry.display_width_points * geometry.display_height_points;
            let relative_error = (actual_area - expected_area).abs() / expected_area;
            assert!(
                relative_error < 1e-9,
                "expected {expected_area}, got {actual_area} (rel err {relative_error})"
            );
        }
    }
}
