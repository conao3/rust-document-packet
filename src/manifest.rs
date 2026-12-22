use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_COORDINATE_OR_EXTENT: f64 = 1_000_000.0;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Manifest {
    pub(crate) schema: u32,
    pub(crate) source: PathBuf,
    pub(crate) output: PathBuf,
    #[serde(default)]
    pub(crate) expected_source_sha256: Option<String>,
    #[serde(default)]
    pub(crate) expected_output_sha256: Option<String>,
    #[serde(default)]
    pub(crate) expected_page_count: Option<usize>,
    #[serde(default)]
    pub(crate) min_output_bytes: Option<u64>,
    #[serde(default)]
    pub(crate) max_output_bytes: Option<u64>,
    pub(crate) operations: Vec<Operation>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Operation {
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

#[derive(Debug)]
pub(crate) struct ResolvedManifest {
    pub(crate) manifest: Manifest,
    pub(crate) source: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) manifest_file: PathBuf,
}

pub(crate) fn load_manifest(path: &Path) -> Result<ResolvedManifest> {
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
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|error| Error::target(format!("{}: {error}", path.display())))?;
    if manifest.schema != 1 {
        return Err(Error::target(format!(
            "unsupported manifest schema {}; expected 1",
            manifest.schema
        )));
    }
    if manifest.operations.is_empty() {
        return Err(Error::target(
            "manifest must contain at least one operation",
        ));
    }
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let source = resolve_path(base, &manifest.source);
    let output = resolve_path(base, &manifest.output);
    if source == output {
        return Err(Error::target("source and output must be different files"));
    }
    for (field, value) in [
        ("expected_source_sha256", &manifest.expected_source_sha256),
        ("expected_output_sha256", &manifest.expected_output_sha256),
    ] {
        if let Some(value) = value {
            if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(Error::target(format!(
                    "{field} must be a 64-digit hexadecimal SHA-256"
                )));
            }
        }
    }
    if matches!((manifest.min_output_bytes, manifest.max_output_bytes), (Some(min), Some(max)) if min > max)
    {
        return Err(Error::target(
            "min_output_bytes must not exceed max_output_bytes",
        ));
    }
    if manifest.expected_page_count == Some(0) {
        return Err(Error::target("expected_page_count must be positive"));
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
                    return Err(Error::target(format!(
                        "operation {operation_number} text must be nonempty printable ASCII when using the built-in Helvetica font"
                    )));
                }
                (*page, *x, *y, vec![*size])
            }
        };
        if page == 0
            || !x.is_finite()
            || !y.is_finite()
            || x.abs() > MAX_COORDINATE_OR_EXTENT
            || y.abs() > MAX_COORDINATE_OR_EXTENT
            || dimensions.iter().any(|value| {
                !value.is_finite()
                    || *value <= 0.0
                    || *value > MAX_COORDINATE_OR_EXTENT
                    || format!("{value:.4}") == "0.0000"
            })
        {
            return Err(Error::target(format!(
                "operation {operation_number} has invalid page, coordinates, size, or dimensions (rounded to four decimal places)"
            )));
        }
    }
    Ok(ResolvedManifest {
        manifest,
        source,
        output,
        manifest_file: path.to_path_buf(),
    })
}

pub(crate) fn resolve_path(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_source_output_alias() {
        let directory = tempfile::tempdir().unwrap();
        let manifest_path = directory.path().join("manifest.json");
        fs::write(
            &manifest_path,
            r#"{"schema":1,"source":"same.pdf","output":"same.pdf","operations":[{"type":"text","page":1,"text":"Approved","x":1,"y":1}]}"#,
        )
        .unwrap();
        assert!(
            load_manifest(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("source and output")
        );
    }

    #[test]
    fn rejects_non_ascii_text() {
        let directory = tempfile::tempdir().unwrap();
        let manifest_path = directory.path().join("manifest.json");
        fs::write(
            &manifest_path,
            r#"{"schema":1,"source":"in.pdf","output":"out.pdf","operations":[{"type":"text","page":1,"text":"署名","x":1,"y":1}]}"#,
        )
        .unwrap();
        assert!(
            load_manifest(&manifest_path)
                .unwrap_err()
                .to_string()
                .contains("nonempty printable ASCII")
        );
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
}
