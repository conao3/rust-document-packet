use std::{
    cell::Cell,
    ffi::OsString,
    fmt, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use clap::{ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use document_packet::{
    Dpi, FilePrefix, MANIFEST_JSON_SCHEMA, PacketReport, RenderOptions, ValidatedManifest,
    apply_manifest, check_manifest, inspect_pdf, load_manifest, render_pdf, verify_manifest,
};
use serde::Serialize;
use serde_json::{Value, json};

const MAX_PARAMFILE_BYTES: u64 = 1024 * 1024;
const VALUE_OPTIONS: &[&str] = &[
    "--output",
    "--pdf-file",
    "--output-dir",
    "--prefix",
    "--dpi",
    "--timeout-seconds",
    "--manifest-file",
];

#[derive(Debug)]
enum CliError {
    Clap(clap::Error),
    Usage(String),
    Operation(document_packet::Error),
    Other(String),
}

type Result<T> = std::result::Result<T, CliError>;

impl CliError {
    fn code(&self) -> &'static str {
        match self {
            Self::Clap(_) | Self::Usage(_) => "Usage",
            Self::Operation(document_packet::Error::Target(_)) => "Target",
            Self::Operation(_) | Self::Other(_) => "Environment",
        }
    }

    fn exit_code(&self) -> i32 {
        match self.code() {
            "Usage" => 252,
            "Target" => 254,
            _ => 255,
        }
    }

    fn write_to_stderr(&self, format: OutputFormat) {
        let message = self.to_string();
        let text = match (self, format) {
            (_, OutputFormat::Json) => {
                let message = message.trim_end();
                json!({
                    "Error": {
                        "Code": self.code(),
                        "ExitCode": self.exit_code(),
                        "Message": message.strip_prefix("error: ").unwrap_or(message),
                    }
                })
                .to_string()
                    + "\n"
            }
            (Self::Clap(_), _) => message,
            _ => format!("error: {message}\n"),
        };
        // Nothing can report a failure to write to stderr.
        let _ = io::stderr().write_all(text.as_bytes());
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clap(error) => write!(formatter, "{}", error.render()),
            Self::Operation(error) => write!(formatter, "{error}"),
            Self::Usage(message) | Self::Other(message) => formatter.write_str(message),
        }
    }
}

impl From<document_packet::Error> for CliError {
    fn from(error: document_packet::Error) -> Self {
        Self::Operation(error)
    }
}

thread_local! {
    static STDIN_CONSUMED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Parser)]
#[command(
    name = "document-packet",
    version,
    about = "Reproducible PDF inspection, overlays, rendering, and verification via JSON manifests",
    disable_help_subcommand = true,
    after_help = "Run `document-packet <command> help` or `document-packet <command> <subcommand> help` for details."
)]
struct Cli {
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Json, help = "Output format")]
    output: OutputFormat,
    #[arg(
        long,
        global = true,
        overrides_with = "no_debug",
        help = "Print debug logs to stderr"
    )]
    debug: bool,
    #[arg(
        long,
        global = true,
        overrides_with = "debug",
        help = "Disable debug logs"
    )]
    no_debug: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum OutputFormat {
    Json,
    Text,
    Table,
}

#[derive(Subcommand)]
enum Commands {
    #[command(subcommand, about = "Inspect and render PDF files")]
    Pdf(PdfCommands),
    #[command(subcommand, about = "Apply and verify document-packet manifests")]
    Manifest(ManifestCommands),
}

#[derive(Subcommand)]
enum PdfCommands {
    #[command(about = "Report page count, MediaBox, rotation, size, and SHA-256 of a PDF")]
    DescribePdf(DescribePdfArgs),
    #[command(about = "Render every page of a PDF to PNG with Poppler (pdftoppm)")]
    RenderPages(RenderPagesArgs),
}

#[derive(Subcommand)]
enum ManifestCommands {
    #[command(about = "Write the output PDF described by a manifest and verify it")]
    ApplyManifest(ManifestArgs),
    #[command(about = "Verify an output PDF against its manifest")]
    VerifyManifest(ManifestArgs),
    #[command(about = "Validate a manifest and report its output without writing any file")]
    CheckManifest(ManifestArgs),
    #[command(about = "Print the JSON Schema of manifest files")]
    DescribeSchema,
}

#[derive(Args)]
struct DescribePdfArgs {
    #[arg(long, value_name = "PATH", value_parser = parse_path, help = "PDF to inspect")]
    pdf_file: PathArg,
    #[arg(
        long,
        overrides_with = "no_page_geometry",
        help = "Include page boxes and visible display dimensions"
    )]
    page_geometry: bool,
    #[arg(
        long,
        overrides_with = "page_geometry",
        help = "Omit page boxes and visible display dimensions"
    )]
    no_page_geometry: bool,
}

#[derive(Args)]
struct RenderPagesArgs {
    #[arg(long, value_name = "PATH", value_parser = parse_path, help = "PDF to render")]
    pdf_file: PathArg,
    #[arg(
        long,
        value_name = "PATH",
        value_parser = parse_path,
        help = "Directory that receives <prefix>-NNN.png"
    )]
    output_dir: PathArg,
    #[arg(
        long,
        default_value = "page",
        value_parser = parse_value::<FilePrefix>,
        help = "File name prefix (ASCII letters, digits, '-' and '_')"
    )]
    prefix: FilePrefix,
    #[arg(long, default_value = "144", value_parser = parse_value::<Dpi>, help = "Resolution, 72 to 600")]
    dpi: Dpi,
    #[arg(
        long,
        value_name = "SECONDS",
        value_parser = parse_timeout,
        help = "Stop pdftoppm and fail after this many seconds, 1 to 86400 [default: no limit]"
    )]
    timeout_seconds: Option<Duration>,
}

#[derive(Args)]
struct ManifestArgs {
    #[arg(
        long,
        value_name = "PATH",
        value_parser = parse_path,
        help = "Manifest JSON; relative paths inside it resolve from its directory"
    )]
    manifest_file: PathArg,
}

/// A path parameter that remembers which parameter file it was read from.
#[derive(Clone)]
struct PathArg {
    path: PathBuf,
    reference: Option<String>,
}

impl PathArg {
    fn path(&self) -> &Path {
        &self.path
    }

    /// Names the parameter file in an error about the path, because the content of a parameter
    /// file that was given by mistake may be secret.
    fn conceal(&self, error: document_packet::Error) -> document_packet::Error {
        use document_packet::Error;

        let Some(reference) = &self.reference else {
            return error;
        };
        let content = self.path.display().to_string();
        let replace = |message: String| match message.strip_prefix(&content) {
            Some(rest) if rest.starts_with([':', '/']) => format!("path in {reference}{rest}"),
            _ => message,
        };
        match error {
            Error::Target(message) => Error::Target(replace(message)),
            Error::Other(message) => Error::Other(replace(message)),
            error => error,
        }
    }
}

fn reset_stdin_state() {
    STDIN_CONSUMED.with(|consumed| consumed.set(false));
}

/// Reads a `file://` path; standard input is read from the inherited descriptor, because
/// reopening `/dev/stdin` fails with `Permission denied` when stdin is a pipe owned by sshd.
fn read_paramfile(path: &str) -> io::Result<String> {
    let mut bytes = Vec::new();
    if matches!(path, "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0") {
        let already_used = STDIN_CONSUMED.with(|consumed| consumed.replace(true));
        if already_used {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "stdin parameter file can only be used once",
            ));
        }
        io::stdin()
            .take(MAX_PARAMFILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
    } else {
        fs::File::open(path)?
            .take(MAX_PARAMFILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
    }
    if bytes.len() as u64 > MAX_PARAMFILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("parameter file exceeds maximum size of {MAX_PARAMFILE_BYTES} bytes"),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "parameter file is not UTF-8"))
}

fn read_value(raw: &str) -> std::result::Result<String, String> {
    match raw.strip_prefix("file://") {
        Some(path) => read_paramfile(path)
            .map(|content| {
                content
                    .strip_suffix("\r\n")
                    .or_else(|| content.strip_suffix('\n'))
                    .unwrap_or(&content)
                    .to_string()
            })
            .map_err(|error| format!("{path}: {error}")),
        None => Ok(raw.to_string()),
    }
}

fn parse_value<T>(raw: &str) -> std::result::Result<T, String>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    read_value(raw)?
        .parse()
        .map_err(|error: T::Err| error.to_string())
}

fn parse_path(raw: &str) -> std::result::Result<PathArg, String> {
    Ok(PathArg {
        path: parse_value(raw)?,
        reference: raw.starts_with("file://").then(|| raw.to_string()),
    })
}

fn parse_timeout(raw: &str) -> std::result::Result<Duration, String> {
    read_value(raw)?
        .parse()
        .ok()
        .filter(|seconds| (1..=86_400).contains(seconds))
        .map(Duration::from_secs)
        .ok_or_else(|| "must be an integer between 1 and 86400".to_string())
}

fn write_stdout(text: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    match stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(CliError::Other(format!("failed to write stdout: {error}"))),
    }
}

/// Resolves the `file://` values of `--output` before the command line is parsed, so that syntax
/// errors use the requested format too and each parameter file is read once.
fn resolve_output_format(argv: &mut [OsString]) -> (OutputFormat, Result<()>) {
    let mut format = OutputFormat::Json;
    let mut index = 1;
    while index < argv.len() {
        let prefix = match argv[index].to_str() {
            Some("--") => break,
            Some("--output") => {
                index += 1;
                ""
            }
            Some(argument) if argument.starts_with("--output=") => "--output=",
            _ => {
                index += 1;
                continue;
            }
        };
        let raw = argv
            .get(index)
            .and_then(|argument| argument.to_str())
            .and_then(|argument| argument.strip_prefix(prefix))
            .map(str::to_string);
        if let Some(raw) = raw {
            let is_reference = raw.starts_with("file://");
            match parse_output_format(&raw) {
                Ok(parsed) => {
                    format = parsed;
                    if is_reference && let Some(value) = parsed.to_possible_value() {
                        argv[index] = format!("{prefix}{}", value.get_name()).into();
                    }
                }
                Err(error) if is_reference => {
                    let message = format!("invalid value '{raw}' for '--output': {error}");
                    return (format, Err(CliError::Usage(message)));
                }
                // The parser reports invalid literal values.
                Err(_) => (),
            }
        }
        index += 1;
    }
    (format, Ok(()))
}

/// Omits the value from the error, because the content of a parameter file may be secret.
fn parse_output_format(raw: &str) -> std::result::Result<OutputFormat, String> {
    OutputFormat::from_str(&read_value(raw)?, false)
        .map_err(|_| "must be json, text, or table".to_string())
}

pub(crate) fn main() -> i32 {
    let argv = std::env::args_os().collect::<Vec<_>>();
    reset_stdin_state();
    let mut resolved = argv.clone();
    let (format, resolution) = resolve_output_format(&mut resolved);
    match resolution.and_then(|()| run(&argv, resolved)) {
        Ok(()) => 0,
        Err(error) => {
            error.write_to_stderr(format);
            error.exit_code()
        }
    }
}

fn run(original: &[OsString], argv: Vec<OsString>) -> Result<()> {
    let mut argv = argv
        .into_iter()
        .map(|argument| {
            argument
                .into_string()
                .map_err(|argument| CliError::Usage(format!("argument is not UTF-8: {argument:?}")))
        })
        .collect::<Result<Vec<_>>>()?;
    rewrite_help(&mut argv);
    let parsed = Cli::command()
        .try_get_matches_from(&argv)
        .and_then(|matches| {
            let title = table_title(&matches);
            Cli::from_arg_matches(&matches)
                .map(|cli| (cli, title))
                .map_err(|error| error.format(&mut Cli::command()))
        });
    let (cli, title) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => return clap_exit(error),
    };
    let debug = cli.debug && !cli.no_debug;
    if debug {
        eprintln!("debug: argv {original:?}");
    }
    let value = execute(cli.command, debug)?;
    match cli.output {
        OutputFormat::Json => print_json(&value),
        OutputFormat::Text => {
            let mut lines = Vec::new();
            text_lines(&value, None, &mut lines);
            let mut output = lines.join("\n");
            if !lines.is_empty() {
                output.push('\n');
            }
            write_stdout(&output)
        }
        OutputFormat::Table => write_stdout(&table(&value, &title)),
    }
}

fn rewrite_help(argv: &mut [String]) {
    if argv.iter().skip(1).any(|argument| argument == "--") {
        return;
    }
    let length = argv.len();
    if length >= 2
        && argv[length - 1] == "help"
        && !VALUE_OPTIONS.contains(&argv[length - 2].as_str())
    {
        argv[length - 1] = "--help".to_string();
    }
}

fn clap_exit(error: clap::Error) -> Result<()> {
    if error.exit_code() == 0 {
        return write_stdout(&error.to_string());
    }
    Err(CliError::Clap(error))
}

fn pascal_case(kebab: &str) -> String {
    kebab
        .split('-')
        .map(|word| {
            let mut characters = word.chars();
            match characters.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + characters.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn execute(command: Commands, debug: bool) -> Result<Value> {
    match command {
        Commands::Pdf(PdfCommands::DescribePdf(args)) => {
            let include_geometry = args.page_geometry && !args.no_page_geometry;
            let inspection = inspect_pdf(args.pdf_file.path(), include_geometry)
                .map_err(|error| args.pdf_file.conceal(error))?;
            to_value(&inspection)
        }
        Commands::Pdf(PdfCommands::RenderPages(args)) => {
            let options = RenderOptions {
                prefix: args.prefix,
                dpi: args.dpi,
                timeout: args.timeout_seconds,
                debug,
            };
            let report = render_pdf(args.pdf_file.path(), args.output_dir.path(), &options)
                .map_err(|error| args.output_dir.conceal(args.pdf_file.conceal(error)))?;
            to_value(&report)
        }
        Commands::Manifest(ManifestCommands::ApplyManifest(args)) => {
            run_manifest(&args, apply_manifest)
        }
        Commands::Manifest(ManifestCommands::VerifyManifest(args)) => {
            run_manifest(&args, verify_manifest)
        }
        Commands::Manifest(ManifestCommands::CheckManifest(args)) => {
            run_manifest(&args, check_manifest)
        }
        Commands::Manifest(ManifestCommands::DescribeSchema) => {
            serde_json::from_str(MANIFEST_JSON_SCHEMA)
                .map_err(|error| CliError::Other(error.to_string()))
        }
    }
}

fn run_manifest(
    args: &ManifestArgs,
    action: fn(&ValidatedManifest) -> document_packet::Result<PacketReport>,
) -> Result<Value> {
    let report = load_manifest(args.manifest_file.path())
        .and_then(|manifest| action(&manifest))
        .map_err(|error| args.manifest_file.conceal(error))?;
    to_value(&report)
}

fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|error| CliError::Other(error.to_string()))
}

fn print_json(value: &Value) -> Result<()> {
    let mut rendered =
        serde_json::to_string_pretty(value).map_err(|error| CliError::Other(error.to_string()))?;
    rendered.push('\n');
    write_stdout(&rendered)
}

fn is_scalar(value: &Value) -> bool {
    !matches!(value, Value::Array(_) | Value::Object(_))
}

fn escape_control_chars(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\t' => escaped.push_str("\\t"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn scalar_text(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::String(text) => escape_control_chars(text),
        other => other.to_string(),
    }
}

fn text_lines(value: &Value, label: Option<&str>, lines: &mut Vec<String>) {
    let prefixed = |fields: Vec<String>| match label {
        Some(label) => std::iter::once(label.to_uppercase())
            .chain(fields)
            .collect::<Vec<_>>()
            .join("\t"),
        None => fields.join("\t"),
    };
    match value {
        Value::Object(map) => {
            let fields = map
                .values()
                .filter(|value| is_scalar(value))
                .map(scalar_text)
                .collect::<Vec<_>>();
            if !fields.is_empty() {
                lines.push(prefixed(fields));
            }
            for (key, value) in map.iter().filter(|(_, value)| !is_scalar(value)) {
                text_lines(value, Some(key), lines);
            }
        }
        Value::Array(items) if items.is_empty() => (),
        Value::Array(items) if items.iter().all(is_scalar) => {
            lines.push(prefixed(items.iter().map(scalar_text).collect()));
        }
        Value::Array(items) => {
            for item in items {
                text_lines(item, label, lines);
            }
        }
        scalar => lines.push(prefixed(vec![scalar_text(scalar)])),
    }
}

fn table_title(matches: &ArgMatches) -> String {
    matches
        .subcommand()
        .and_then(|(_, matches)| matches.subcommand_name())
        .map(pascal_case)
        .unwrap_or_default()
}

fn table(value: &Value, title: &str) -> String {
    let mut output = String::new();
    table_section(value, title, &mut output);
    output
}

fn table_section(value: &Value, title: &str, output: &mut String) {
    match value {
        Value::Object(map) => {
            let rows = map
                .iter()
                .filter(|(_, value)| is_scalar(value))
                .map(|(key, value)| vec![key.clone(), scalar_text(value)])
                .collect::<Vec<_>>();
            if !rows.is_empty() {
                render_box(title, None, &rows, output);
            }
            for (key, value) in map.iter().filter(|(_, value)| !is_scalar(value)) {
                table_section(value, key, output);
            }
        }
        Value::Array(items) if items.is_empty() => (),
        Value::Array(items) if items.iter().all(|item| matches!(item, Value::Object(_))) => {
            let mut headers: Vec<String> = Vec::new();
            for item in items {
                if let Value::Object(map) = item {
                    for (key, value) in map {
                        if is_scalar(value) && !headers.contains(key) {
                            headers.push(key.clone());
                        }
                    }
                }
            }
            let rows = items
                .iter()
                .map(|item| {
                    headers
                        .iter()
                        .map(|header| item.get(header).map(scalar_text).unwrap_or_default())
                        .collect()
                })
                .collect::<Vec<_>>();
            if !headers.is_empty() {
                render_box(title, Some(&headers), &rows, output);
            }
            for item in items {
                if let Value::Object(map) = item {
                    for (key, value) in map.iter().filter(|(_, value)| !is_scalar(value)) {
                        let section_title = match map.get("Page").and_then(Value::as_u64) {
                            Some(page) => format!("{key} (Page {page})"),
                            None => key.clone(),
                        };
                        table_section(value, &section_title, output);
                    }
                }
            }
        }
        Value::Array(items) => {
            let rows = items
                .iter()
                .map(|item| vec![scalar_text(item)])
                .collect::<Vec<_>>();
            render_box(title, None, &rows, output);
        }
        scalar => render_box(title, None, &[vec![scalar_text(scalar)]], output),
    }
}

fn render_box(title: &str, headers: Option<&[String]>, rows: &[Vec<String>], output: &mut String) {
    let columns = headers
        .map(|headers| headers.len())
        .unwrap_or_else(|| rows.iter().map(Vec::len).max().unwrap_or(1));
    let mut widths = vec![0; columns];
    for row in headers
        .into_iter()
        .map(|headers| headers.to_vec())
        .chain(rows.iter().cloned())
    {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    let inner = widths.iter().map(|width| width + 2).sum::<usize>() + columns - 1;
    let inner = inner.max(title.chars().count() + 2);
    let extra = inner + 1 - (widths.iter().map(|width| width + 2).sum::<usize>() + columns);
    if let Some(last) = widths.last_mut() {
        *last += extra;
    }
    let border = |corner: char| {
        let mut line = String::from(corner);
        for width in &widths {
            line.push_str(&"-".repeat(width + 2));
            line.push(corner);
        }
        line.push('\n');
        line
    };
    let row_line = |cells: &[String]| {
        let mut line = String::from("|");
        for (index, width) in widths.iter().enumerate() {
            let cell = cells.get(index).map(String::as_str).unwrap_or("");
            line.push_str(&format!(" {cell:<width$} |"));
        }
        line.push('\n');
        line
    };
    output.push_str(&format!("{}\n", "-".repeat(inner + 2)));
    output.push_str(&format!("|{title:^inner$}|\n"));
    output.push_str(&border('+'));
    if let Some(headers) = headers {
        output.push_str(&row_line(headers));
        output.push_str(&border('+'));
    }
    for row in rows {
        output.push_str(&row_line(row));
    }
    output.push_str(&border('+'));
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rewrite_help_handles_flags_value_options_and_double_dash() {
        let mut args = vec![
            "document-packet".to_string(),
            "--debug".to_string(),
            "help".to_string(),
        ];
        rewrite_help(&mut args);
        assert_eq!(args[2], "--help");

        let mut value_arg = vec![
            "document-packet".to_string(),
            "pdf".to_string(),
            "render-pages".to_string(),
            "--prefix".to_string(),
            "help".to_string(),
        ];
        rewrite_help(&mut value_arg);
        assert_eq!(value_arg[4], "help");

        let mut separator_arg = vec![
            "document-packet".to_string(),
            "--".to_string(),
            "help".to_string(),
        ];
        rewrite_help(&mut separator_arg);
        assert_eq!(separator_arg[2], "help");
    }

    #[test]
    fn text_and_table_escape_control_characters_and_label_page_sections() {
        let value = json!({
            "PdfFile": "dir/a\tb\nc\r.pdf",
            "PageCount": 2,
            "Pages": [
                {
                    "Page": 1,
                    "WidthPoints": 612.0,
                    "Geometry": {"UserUnit": 1.0}
                },
                {
                    "Page": 2,
                    "WidthPoints": 595.0,
                    "Geometry": {"UserUnit": 2.0}
                }
            ]
        });
        let mut lines = Vec::new();
        text_lines(&value, None, &mut lines);
        assert_eq!(lines[0], r"dir/a\tb\nc\r.pdf	2");

        let rendered = table(&value, "DescribePdf");
        assert!(rendered.contains("Geometry (Page 1)"), "{rendered}");
        assert!(rendered.contains("Geometry (Page 2)"), "{rendered}");
        assert!(rendered.contains(r"dir/a\tb\nc\r.pdf"), "{rendered}");
    }
}
