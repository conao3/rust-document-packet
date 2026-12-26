use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    sha256::Sha256Hex,
};

const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_COORDINATE_OR_EXTENT: f64 = 1_000_000.0;

/// The JSON Schema (draft 2020-12) of a manifest file.
pub const MANIFEST_JSON_SCHEMA: &str = include_str!("manifest.schema.json");

/// The contents of a manifest file.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    pub source: PathBuf,
    pub output: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_source_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_output_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_page_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_output_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u64>,
    /// Accepts a signed source, whose signatures are invalid in the output.
    #[serde(default)]
    pub allow_invalidating_signatures: bool,
    /// Requires `schema` 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_space: Option<CoordinateSpace>,
    pub operations: Vec<Operation>,
}

/// The space of overlay coordinates and extents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateSpace {
    /// Unrotated PDF user space.
    #[default]
    User,
    /// Points from the lower-left corner of the page as displayed.
    Display,
}

/// An overlay.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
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
        /// TrueType font file to embed. Requires `schema` 2.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font: Option<PathBuf>,
    },
}

fn default_font_size() -> f64 {
    10.0
}

/// A manifest whose fields are valid and whose paths are resolved.
///
/// The files it names are checked when it is applied or verified.
#[derive(Debug, Clone)]
pub struct ValidatedManifest {
    manifest: Manifest,
    manifest_file: PathBuf,
    source: PathBuf,
    output: PathBuf,
    expected_source_sha256: Option<Sha256Hex>,
    expected_output_sha256: Option<Sha256Hex>,
}

/// Reads and validates a manifest file.
pub fn load_manifest(path: &Path) -> Result<ValidatedManifest> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(Error::target(format!(
            "{}: manifest exceeds maximum size of {MAX_MANIFEST_BYTES} bytes",
            path.display()
        )));
    }
    let manifest = serde_json::from_slice(&bytes)
        .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
    ValidatedManifest::new(manifest, path)
}

fn parse_sha256(field: &str, value: Option<&str>) -> Result<Option<Sha256Hex>> {
    value
        .map(str::parse)
        .transpose()
        .map_err(|error| Error::target(format!("{field} {error}")))
}

impl ValidatedManifest {
    /// Validates a manifest whose relative paths resolve from the directory of `manifest_file`.
    pub fn new(manifest: Manifest, manifest_file: &Path) -> Result<Self> {
        if !matches!(manifest.schema, 1 | 2) {
            return Err(Error::target(format!(
                "unsupported manifest schema {}; expected 1 or 2",
                manifest.schema
            )));
        }
        if manifest.operations.is_empty() {
            return Err(Error::target(
                "manifest must contain at least one operation",
            ));
        }
        let base = manifest_file.parent().unwrap_or_else(|| Path::new("."));
        let source = base.join(&manifest.source);
        let output = base.join(&manifest.output);
        if source == output {
            return Err(Error::target("source and output must be different files"));
        }
        let expected_source_sha256 = parse_sha256(
            "expected_source_sha256",
            manifest.expected_source_sha256.as_deref(),
        )?;
        let expected_output_sha256 = parse_sha256(
            "expected_output_sha256",
            manifest.expected_output_sha256.as_deref(),
        )?;
        if manifest.schema == 1 && manifest.coordinate_space.is_some() {
            return Err(Error::target("coordinate_space requires schema 2"));
        }
        if manifest.schema == 2 && expected_source_sha256.is_none() {
            return Err(Error::target("schema 2 requires expected_source_sha256"));
        }
        if let (Some(min), Some(max)) = (manifest.min_output_bytes, manifest.max_output_bytes)
            && min > max
        {
            return Err(Error::target(
                "min_output_bytes must not exceed max_output_bytes",
            ));
        }
        if manifest.expected_page_count == Some(0) {
            return Err(Error::target("expected_page_count must be positive"));
        }
        for (index, operation) in manifest.operations.iter().enumerate() {
            validate_operation(manifest.schema, index + 1, operation)?;
        }
        Ok(Self {
            manifest_file: manifest_file.to_path_buf(),
            source,
            output,
            expected_source_sha256,
            expected_output_sha256,
            manifest,
        })
    }

    /// The manifest as written.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn manifest_file(&self) -> &Path {
        &self.manifest_file
    }

    /// The resolved path of the source PDF.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// The resolved path of the output PDF.
    pub fn output(&self) -> &Path {
        &self.output
    }

    pub fn expected_source_sha256(&self) -> Option<&Sha256Hex> {
        self.expected_source_sha256.as_ref()
    }

    pub fn expected_output_sha256(&self) -> Option<&Sha256Hex> {
        self.expected_output_sha256.as_ref()
    }

    pub(crate) fn resolve(&self, path: &Path) -> PathBuf {
        self.manifest_file
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
    }

    /// The resolved image and font files of the operations.
    pub(crate) fn overlay_files(&self) -> impl Iterator<Item = PathBuf> {
        self.manifest
            .operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::Image { path, .. } => Some(path),
                Operation::Text { font, .. } => font.as_ref(),
            })
            .map(|path| self.resolve(path))
    }
}

/// Whether a positive extent stays positive in PDF numbers, which have four decimal places.
pub(crate) fn is_drawable_extent(value: f64) -> bool {
    value.is_finite() && value > 0.0 && format!("{value:.4}") != "0.0000"
}

fn validate_operation(schema: u32, number: usize, operation: &Operation) -> Result<()> {
    let (page, x, y, extents) = match operation {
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
            font,
        } => {
            match font {
                Some(_) if schema == 1 => {
                    return Err(Error::target(format!(
                        "operation {number} font requires schema 2"
                    )));
                }
                Some(_) => {
                    if text.is_empty() || text.chars().any(char::is_control) {
                        return Err(Error::target(format!(
                            "operation {number} text must be nonempty without control characters"
                        )));
                    }
                }
                None => {
                    if text.is_empty() || !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
                        return Err(Error::target(format!(
                            "operation {number} text must be nonempty printable ASCII when using the built-in Helvetica font"
                        )));
                    }
                }
            }
            (*page, *x, *y, vec![*size])
        }
    };
    if page == 0
        || [x, y]
            .iter()
            .any(|value| !value.is_finite() || value.abs() > MAX_COORDINATE_OR_EXTENT)
        || extents
            .iter()
            .any(|&value| !is_drawable_extent(value) || value > MAX_COORDINATE_OR_EXTENT)
    {
        return Err(Error::target(format!(
            "operation {number} has invalid page, coordinates, size, or dimensions (rounded to four decimal places)"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_source_output_alias() {
        let error = validation_error(
            r#"{"schema":1,"source":"same.pdf","output":"same.pdf","operations":[{"type":"text","page":1,"text":"Approved","x":1,"y":1}]}"#,
        );
        assert!(error.contains("source and output"), "{error}");
    }

    #[test]
    fn rejects_non_ascii_text() {
        let error = validation_error(
            r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"署名","x":1,"y":1}]}"#,
        );
        assert!(error.contains("nonempty printable ASCII"), "{error}");
    }

    #[test]
    fn rejects_oversized_manifest_and_extreme_coordinates() {
        let directory = tempfile::tempdir().unwrap();
        let huge_path = directory.path().join("huge.json");
        let file = fs::File::create(&huge_path).unwrap();
        file.set_len(MAX_MANIFEST_BYTES + 1).unwrap();
        assert!(
            load_manifest(&huge_path)
                .unwrap_err()
                .to_string()
                .contains("exceeds maximum size")
        );

        for body in [
            r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"ok","x":1e300,"y":1}]}"#,
            r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":-1000001}]}"#,
            r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"image","page":1,"path":"a.png","x":1,"y":1,"width":1000001,"height":10}]}"#,
            r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1,"size":0.00004}]}"#,
        ] {
            let path = directory.path().join("bad.json");
            fs::write(&path, body).unwrap();
            assert!(
                load_manifest(&path)
                    .unwrap_err()
                    .to_string()
                    .contains("invalid page, coordinates, size, or dimensions"),
                "{body}"
            );
        }
    }

    fn validation_error(body: &str) -> String {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("manifest.json");
        fs::write(&path, body).unwrap();
        load_manifest(&path).unwrap_err().to_string()
    }

    #[test]
    fn rejects_unknown_keys_in_manifest_and_operations() {
        for (body, key) in [
            (
                r#"{"schema":1,"source":"in.pdf","output":"out.pdf","expected_source_sha":"0","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1}]}"#,
                "expected_source_sha",
            ),
            (
                r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1,"sise":9}]}"#,
                "sise",
            ),
            (
                r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"image","page":1,"path":"a.png","x":1,"y":1,"width":1,"height":1,"size":9}]}"#,
                "size",
            ),
        ] {
            let error = validation_error(body);
            assert!(error.contains(&format!("unknown field `{key}`")), "{error}");
        }
    }

    #[test]
    fn separates_schema_1_and_schema_2_fields() {
        for (body, expected) in [
            (
                r#"{"schema":3,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1}]}"#,
                "expected 1 or 2",
            ),
            (
                r#"{"schema":2,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1}]}"#,
                "schema 2 requires expected_source_sha256",
            ),
            (
                r#"{"schema":1,"source":"in.pdf","output":"out.pdf","coordinate_space":"display","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1}]}"#,
                "coordinate_space requires schema 2",
            ),
            (
                r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1,"font":"a.ttf"}]}"#,
                "operation 1 font requires schema 2",
            ),
        ] {
            let error = validation_error(body);
            assert!(error.contains(expected), "{error}");
        }
    }

    fn validate(body: &str) -> Result<ValidatedManifest> {
        ValidatedManifest::new(
            serde_json::from_str(body).unwrap(),
            Path::new("manifest.json"),
        )
    }

    #[test]
    fn json_schema_extent_minimum_matches_rounding() {
        let schema: serde_json::Value = serde_json::from_str(MANIFEST_JSON_SCHEMA).unwrap();
        for (kind, field) in [("image", "width"), ("image", "height"), ("text", "size")] {
            let minimum = schema["$defs"][kind]["properties"][field]["minimum"]
                .as_f64()
                .unwrap();
            for (extent, accepted) in [(0.0000499, false), (0.00005, true), (0.00006, true)] {
                assert_eq!(extent >= minimum, accepted, "{field} {extent:e}");
                let mut operation = match kind {
                    "image" => {
                        serde_json::json!({"type":"image","page":1,"path":"a.png","x":1,"y":1,"width":1,"height":1})
                    }
                    _ => serde_json::json!({"type":"text","page":1,"text":"ok","x":1,"y":1}),
                };
                operation[field] = extent.into();
                let body = serde_json::json!({
                    "schema": 1, "source": "in.pdf", "output": "out.pdf", "operations": [operation],
                });
                assert_eq!(
                    validate(&body.to_string()).is_ok(),
                    accepted,
                    "{field} {extent:e}"
                );
            }
        }
    }

    #[test]
    fn schema_1_accepts_null_for_schema_2_fields() {
        validate(
            r#"{"schema":1,"source":"in.pdf","output":"out.pdf","coordinate_space":null,"operations":[{"type":"text","page":1,"text":"ok","x":1,"y":1,"font":null}]}"#,
        )
        .unwrap();

        let schema: serde_json::Value = serde_json::from_str(MANIFEST_JSON_SCHEMA).unwrap();
        let null = serde_json::json!({"type": "null"});
        let schema_1 = &schema["then"]["properties"];
        assert_eq!(schema_1["coordinate_space"], null);
        assert_eq!(schema_1["operations"]["items"]["properties"]["font"], null);
        let nullable = serde_json::json!(["string", "null"]);
        assert_eq!(schema["properties"]["coordinate_space"]["type"], nullable);
        assert_eq!(
            schema["$defs"]["text"]["properties"]["font"]["type"],
            nullable
        );
    }

    #[test]
    fn json_schema_lists_exactly_the_accepted_keys() {
        let schema: serde_json::Value = serde_json::from_str(MANIFEST_JSON_SCHEMA).unwrap();
        let keys = |value: &serde_json::Value| {
            value
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
        };
        let manifest = Manifest {
            schema: 2,
            source: "in.pdf".into(),
            output: "out.pdf".into(),
            expected_source_sha256: Some("0".repeat(64)),
            expected_output_sha256: Some("0".repeat(64)),
            expected_page_count: Some(1),
            min_output_bytes: Some(1),
            max_output_bytes: Some(2),
            allow_invalidating_signatures: true,
            coordinate_space: Some(CoordinateSpace::Display),
            operations: vec![
                Operation::Image {
                    page: 1,
                    path: "a.png".into(),
                    x: 1.0,
                    y: 1.0,
                    width: 1.0,
                    height: 1.0,
                },
                Operation::Text {
                    page: 1,
                    text: "ok".to_string(),
                    x: 1.0,
                    y: 1.0,
                    size: 1.0,
                    font: Some("a.ttf".into()),
                },
            ],
        };
        let value = serde_json::to_value(manifest).unwrap();
        assert_eq!(keys(&schema["properties"]), keys(&value));
        for (index, name) in ["image", "text"].into_iter().enumerate() {
            assert_eq!(
                keys(&schema["$defs"][name]["properties"]),
                keys(&value["operations"][index]),
                "{name}"
            );
        }
    }
}
