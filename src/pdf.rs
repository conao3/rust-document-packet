use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use lopdf::{Document, Object, ObjectId};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{Error, Result};

pub(crate) struct Pdf {
    pub document: Document,
    pub inspection: PdfInspection,
    pub page_ids: BTreeMap<u32, ObjectId>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PdfInspection {
    pub pdf_file: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub page_count: usize,
    pub pages: Vec<PageInspection>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct PageInspection {
    pub page: u32,
    width_points: f64,
    height_points: f64,
    rotation: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    geometry: Option<PageGeometry>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct PageGeometry {
    media_box: [f64; 4],
    crop_box: [f64; 4],
    visible_box: [f64; 4],
    user_unit: f64,
    display_width_points: f64,
    display_height_points: f64,
}

impl Pdf {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let document =
            Document::load_mem(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
        let page_ids = document.get_pages();
        if page_ids.is_empty() {
            return Err(format!("{}: PDF has no pages", path.display()).into());
        }
        let pages = page_ids
            .iter()
            .map(|(&page, &id)| {
                inspect_page(&document, page, id).map_err(|error| {
                    Error::Target(format!("{}: page {page}: {error}", path.display()))
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let inspection = PdfInspection {
            pdf_file: path.to_path_buf(),
            sha256: digest(&bytes),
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
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn inspect_pdf(path: &Path, include_geometry: bool) -> Result<PdfInspection> {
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
        .ok_or_else(|| "missing MediaBox".to_string())?;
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
        return Err("CropBox does not intersect MediaBox".to_string().into());
    }
    let rotation = match inherited_optional(document, id, b"Rotate")? {
        Some(Object::Integer(rotation)) if rotation % 90 == 0 => *rotation,
        Some(_) => {
            return Err("Rotate must be an integer multiple of 90"
                .to_string()
                .into());
        }
        None => 0,
    };
    // Unlike the page boxes and rotation, UserUnit is not inherited.
    let dict = document
        .get_dictionary(id)
        .map_err(|error| error.to_string())?;
    let user_unit = match attribute(document, dict, b"UserUnit")? {
        Some(object) => number(object, "UserUnit")?,
        None => 1.0,
    };
    if user_unit <= 0.0 {
        return Err("UserUnit must be positive".to_string().into());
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
        return Err("page extents must be finite and positive"
            .to_string()
            .into());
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
        .map_err(|_| format!("{label} must be an array"))?;
    let [x0, y0, x1, y1] = values.as_slice() else {
        return Err(format!("{label} must contain four numbers").into());
    };
    let [x0, y0, x1, y1] = [x0, y0, x1, y1]
        .map(|value| resolve_object(document, value).and_then(|value| number(value, label)));
    let (x0, y0, x1, y1) = (x0?, y0?, x1?, y1?);
    if x0 == x1 || y0 == y1 {
        return Err(format!("{label} must have positive width and height").into());
    }
    Ok([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

fn number(object: &Object, label: &str) -> Result<f64> {
    match object {
        Object::Integer(value) => Ok(*value as f64),
        Object::Real(value) if value.is_finite() => Ok(*value),
        _ => Err(format!("{label} must contain finite PDF numbers").into()),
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
            return Err(format!(
                "cycle while resolving inherited {}",
                String::from_utf8_lossy(key)
            )
            .into());
        }
        let dictionary = document
            .get_dictionary(id)
            .map_err(|error| error.to_string())?;
        if let Some(value) = attribute(document, dictionary, key)? {
            return Ok(Some(value));
        }
        match dictionary.get(b"Parent") {
            Ok(Object::Null) | Err(_) => return Ok(None),
            Ok(Object::Reference(parent)) => id = *parent,
            Ok(_) => {
                return Err("page Parent must be an indirect reference"
                    .to_string()
                    .into());
            }
        }
    }
}

pub(crate) fn resolve_object<'a>(document: &'a Document, object: &'a Object) -> Result<&'a Object> {
    match object {
        Object::Reference(id) => document
            .get_object(*id)
            .map_err(|error| error.to_string().into()),
        other => Ok(other),
    }
}
