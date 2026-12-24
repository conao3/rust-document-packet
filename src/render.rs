use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    str::FromStr,
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    pdf::Pdf,
    sha256::Sha256Hex,
};

const MAX_TRACKING_BYTES: u64 = 16 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// The result of rendering a PDF.
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct RenderReport {
    pub output_dir: PathBuf,
    pub page_count: usize,
    /// Digest of the PDF bytes that were rendered.
    pub sha256: Sha256Hex,
    pub pages: Vec<RenderedPage>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct RenderedPage {
    pub page: u32,
    pub image_file: PathBuf,
}

/// A file name prefix of ASCII letters, digits, `-` and `_`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePrefix(String);

impl FromStr for FilePrefix {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        if value.is_empty()
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(Error::target(
                "may contain only ASCII letters, digits, '-' and '_'",
            ));
        }
        Ok(Self(value.to_string()))
    }
}

impl fmt::Display for FilePrefix {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A resolution of 72 to 600 dots per inch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dpi(u32);

impl FromStr for Dpi {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        value
            .parse()
            .ok()
            .filter(|dpi| (72..=600).contains(dpi))
            .map(Self)
            .ok_or_else(|| Error::target("must be an integer between 72 and 600"))
    }
}

/// How to render a PDF.
#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub prefix: FilePrefix,
    pub dpi: Dpi,
    /// Stops `pdftoppm` and fails when rendering takes longer.
    pub timeout: Option<Duration>,
    /// Copies the diagnostics of `pdftoppm` to standard error.
    pub debug: bool,
}

/// The files of a render, recorded next to them as `<prefix>.manifest.json`.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Tracking {
    rendered_files: Vec<TrackedFile>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct TrackedFile {
    name: String,
    sha256: String,
}

fn load_tracking(path: &Path) -> Result<Tracking> {
    let describe = |error: &dyn fmt::Display| Error::target(format!("{}: {error}", path.display()));
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_TRACKING_BYTES => (),
        Ok(_) => return Err(describe(&"not a render tracking file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Tracking::default()),
        Err(error) => return Err(Error::other(format!("{}: {error}", path.display()))),
    }
    let bytes =
        fs::read(path).map_err(|error| Error::other(format!("{}: {error}", path.display())))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| describe(&format_args!("not a render tracking file: {error}")))
}

/// Runs a command to completion, or kills it after the timeout and returns `None`.
fn wait_with_timeout(
    command: &mut Command,
    timeout: Option<Duration>,
) -> io::Result<Option<ExitStatus>> {
    let mut child = command.spawn()?;
    let Some(timeout) = timeout else {
        return child.wait().map(Some);
    };
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if started.elapsed() >= timeout {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn run_pdftoppm(staging: &Path, options: &RenderOptions) -> Result<()> {
    let stderr_path = staging.join("stderr.txt");
    let stderr_file = fs::File::create(&stderr_path).map_err(Error::other)?;
    let status = wait_with_timeout(
        Command::new("pdftoppm")
            .arg("-png")
            .arg("-r")
            .arg(options.dpi.0.to_string())
            .arg(staging.join("input.pdf"))
            .arg(staging.join("page"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr_file),
        options.timeout,
    )
    .map_err(|error| Error::other(format!("failed to run pdftoppm: {error}")))?;
    let stderr = fs::read(&stderr_path).map_err(Error::other)?;
    let stderr = String::from_utf8_lossy(&stderr);
    if options.debug && !stderr.trim().is_empty() {
        eprintln!("debug: pdftoppm stderr: {}", stderr.trim());
    }
    let Some(status) = status else {
        return Err(Error::target(format!(
            "pdftoppm did not finish within {} seconds",
            options.timeout.unwrap_or_default().as_secs_f64()
        )));
    };
    if !status.success() {
        let summary = summarize_stderr(&stderr);
        return Err(Error::target(if summary.is_empty() {
            format!("pdftoppm exited with {status}")
        } else {
            format!("pdftoppm exited with {status}: {summary}")
        }));
    }
    Ok(())
}

/// Removes the files of the previous render that this render did not replace and nobody changed.
fn remove_stale_files(
    output_dir: &Path,
    prefix: &str,
    previous: &Tracking,
    current: &Tracking,
    is_input: impl Fn(&str) -> bool,
) -> Result<()> {
    for stale in &previous.rendered_files {
        if rendered_page_number(&stale.name, prefix).is_none()
            || current
                .rendered_files
                .iter()
                .any(|file| file.name == stale.name)
            || is_input(&stale.name)
        {
            continue;
        }
        let path = output_dir.join(&stale.name);
        if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            continue;
        }
        let describe = |error| Error::other(format!("{}: {error}", path.display()));
        if Sha256Hex::digest(&fs::read(&path).map_err(describe)?).as_str() == stale.sha256 {
            fs::remove_file(&path).map_err(describe)?;
        }
    }
    Ok(())
}

/// Renders every page of a PDF to `<prefix>-NNN.png` in `output_dir` with `pdftoppm`.
pub fn render_pdf(pdf: &Path, output_dir: &Path, options: &RenderOptions) -> Result<RenderReport> {
    let prefix = options.prefix.0.as_str();
    let bytes =
        fs::read(pdf).map_err(|error| Error::target(format!("{}: {error}", pdf.display())))?;
    let inspection = Pdf::parse(pdf, &bytes)?.inspection;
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
    let is_input = |name: &str| {
        let destination = output_root.join(name);
        destination == input || named_input.as_ref() == Some(&destination)
    };
    let tracking_name = format!("{prefix}.manifest.json");
    if is_input(&tracking_name)
        || (1..=inspection.page_count as u32)
            .any(|page| is_input(&format_page_filename(prefix, page, inspection.page_count)))
    {
        return Err(Error::target(
            "rendered pages would overwrite the input PDF",
        ));
    }
    let tracking_path = output_dir.join(&tracking_name);
    let previous = load_tracking(&tracking_path)?;

    let staging = tempfile::tempdir_in(&output_root)
        .map_err(|error| Error::other(format!("{}: {error}", output_dir.display())))?;
    // Rendering a copy guarantees that the reported digest is that of the rendered bytes.
    fs::write(staging.path().join("input.pdf"), &bytes).map_err(Error::other)?;
    drop(bytes);
    run_pdftoppm(staging.path(), options)?;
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
    let mut pages = Vec::with_capacity(rendered.len());
    let mut current = Tracking::default();
    for (page, source) in rendered {
        let name = format_page_filename(prefix, page, inspection.page_count);
        let destination = output_dir.join(&name);
        let sha256 = Sha256Hex::digest(&fs::read(&source).map_err(Error::other)?).to_string();
        fs::rename(source, &destination)
            .map_err(|error| Error::other(format!("{}: {error}", destination.display())))?;
        current.rendered_files.push(TrackedFile { name, sha256 });
        pages.push(RenderedPage {
            page,
            image_file: destination,
        });
    }
    remove_stale_files(output_dir, prefix, &previous, &current, is_input)?;
    let staged_tracking = staging.path().join(&tracking_name);
    let mut tracking = serde_json::to_vec_pretty(&current).map_err(Error::other)?;
    tracking.push(b'\n');
    fs::write(&staged_tracking, tracking)
        .and_then(|()| fs::rename(&staged_tracking, &tracking_path))
        .map_err(|error| Error::other(format!("{}: {error}", tracking_path.display())))?;
    Ok(RenderReport {
        output_dir: output_dir.to_path_buf(),
        page_count: pages.len(),
        sha256: inspection.sha256,
        pages,
    })
}

fn format_page_filename(prefix: &str, page: u32, page_count: usize) -> String {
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
