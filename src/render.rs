use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Serialize;

use crate::{
    error::{Error, Result},
    pdf::inspect_pdf,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct RenderReport {
    pub(crate) output_dir: PathBuf,
    pub(crate) page_count: usize,
    pub(crate) pages: Vec<RenderedPage>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct RenderedPage {
    pub(crate) page: u32,
    pub(crate) image_file: PathBuf,
}

pub(crate) fn render_pdf(
    pdf: &Path,
    output_dir: &Path,
    prefix: &str,
    dpi: u32,
    debug: bool,
) -> Result<RenderReport> {
    let inspection = inspect_pdf(pdf, false)?;
    let input = fs::canonicalize(pdf)
        .map_err(|error| Error::target(format!("{}: {error}", pdf.display())))?;
    fs::create_dir_all(output_dir)
        .map_err(|error| Error::other(format!("{}: {error}", output_dir.display())))?;
    let output_root = fs::canonicalize(output_dir)
        .map_err(|error| Error::other(format!("{}: {error}", output_dir.display())))?;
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
        .map_err(|error| Error::other(format!("{}: {error}", output_dir.display())))?;
    let output = Command::new("pdftoppm")
        .arg("-png")
        .arg("-r")
        .arg(dpi.to_string())
        .arg(&input)
        .arg(staging.path().join("page"))
        .output()
        .map_err(|error| Error::other(format!("failed to run pdftoppm: {error}")))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if debug && !stderr.trim().is_empty() {
        eprintln!("debug: pdftoppm stderr: {}", stderr.trim());
    }
    if !output.status.success() {
        let summary = summarize_stderr(&stderr);
        return if summary.is_empty() {
            Err(Error::target(format!(
                "pdftoppm exited with {}",
                output.status
            )))
        } else {
            Err(Error::target(format!(
                "pdftoppm exited with {}: {summary}",
                output.status
            )))
        };
    }
    let mut rendered = Vec::new();
    for entry in fs::read_dir(staging.path()).map_err(Error::other)? {
        let entry = entry.map_err(Error::other)?;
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
        return Err(Error::target(format!(
            "pdftoppm did not produce all {} expected PNG pages",
            inspection.page_count
        )));
    }
    if rendered.iter().any(|(page, _)| {
        replaces_input(&format_page_filename(prefix, *page, inspection.page_count))
    }) {
        return Err(Error::target(
            "rendered pages would overwrite the input PDF",
        ));
    }
    let mut pages = Vec::with_capacity(rendered.len());
    let mut retained = BTreeSet::new();
    for (page, source) in rendered {
        let name = format_page_filename(prefix, page, inspection.page_count);
        let destination = output_dir.join(&name);
        fs::rename(source, &destination)
            .map_err(|error| Error::other(format!("{}: {error}", destination.display())))?;
        retained.insert(name);
        pages.push(RenderedPage {
            page,
            image_file: destination,
        });
    }
    for entry in fs::read_dir(output_dir).map_err(Error::other)? {
        let entry = entry.map_err(Error::other)?;
        let name = entry.file_name();
        if let Some(name) = name.to_str() {
            if rendered_page_number(name, prefix).is_some()
                && !retained.contains(name)
                && !replaces_input(name)
                && entry.file_type().map_err(Error::other)?.is_file()
            {
                fs::remove_file(entry.path()).map_err(Error::other)?;
            }
        }
    }
    Ok(RenderReport {
        output_dir: output_dir.to_path_buf(),
        page_count: pages.len(),
        pages,
    })
}

pub(crate) fn format_page_filename(prefix: &str, page: u32, page_count: usize) -> String {
    let width = page_count.to_string().len().max(3);
    format!("{prefix}-{page:0width$}.png")
}

fn summarize_stderr(stderr: &str) -> String {
    let lines = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let start = lines.len().saturating_sub(3);
    let mut summary = lines[start..].join("; ");
    if summary.chars().count() > 512 {
        summary = summary.chars().take(512).collect::<String>() + "...";
    }
    summary
}

pub(crate) fn rendered_page_number(name: &str, prefix: &str) -> Option<u32> {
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

    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn formats_four_or_more_digits_when_page_count_reaches_1000() {
        assert_eq!(format_page_filename("page", 1, 999), "page-001.png");
        assert_eq!(format_page_filename("page", 999, 999), "page-999.png");
        assert_eq!(format_page_filename("page", 1, 1000), "page-0001.png");
        assert_eq!(format_page_filename("page", 1000, 1000), "page-1000.png");
        assert_eq!(format_page_filename("page", 7, 12_345), "page-00007.png");
    }

    #[test]
    fn property_rendered_page_number_round_trips_for_valid_prefixes() {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..512 {
            let len = (next_u64(&mut seed) % 20 + 1) as usize;
            let prefix = (0..len)
                .map(|_| ALPHABET[(next_u64(&mut seed) as usize) % ALPHABET.len()] as char)
                .collect::<String>();
            let page = (next_u64(&mut seed) % 25_000 + 1) as u32;
            let extra = (next_u64(&mut seed) % 25_000) as usize;
            let total = page as usize + extra;
            let filename = format_page_filename(&prefix, page, total);
            assert_eq!(rendered_page_number(&filename, &prefix), Some(page));
        }
    }
}
