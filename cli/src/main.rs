use clap::{Parser, ValueEnum};
use std::fmt::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    /// Simple plain text output (concatenates text with spaces)
    Plain,
    /// Pretty formatted output preserving spatial layout
    Pretty,
    /// Compact positioned spans for document understanding
    Spans,
    /// Debug output showing structured data with bounding boxes
    Debug,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OcrMode {
    /// Run OCR on pages that produced no text from the content stream
    /// (scanned/image-only pages). Requires macOS.
    Auto,
    /// Never run OCR.
    Off,
}

impl From<OcrMode> for pdf_strings::OcrPolicy {
    fn from(m: OcrMode) -> Self {
        match m {
            OcrMode::Auto => pdf_strings::OcrPolicy::Auto,
            OcrMode::Off => pdf_strings::OcrPolicy::Off,
        }
    }
}

#[cfg(target_os = "macos")]
const DEFAULT_OCR: OcrMode = OcrMode::Auto;
#[cfg(not(target_os = "macos"))]
const DEFAULT_OCR: OcrMode = OcrMode::Off;

#[derive(Parser)]
#[command(name = "pdf-strings")]
#[command(about = "Extract text from PDF or dvips PostScript files", long_about = None)]
struct Args {
    /// Input file (.pdf or .ps). Dispatch is by extension.
    #[arg(value_name = "FILE")]
    file: PathBuf,

    /// Password for encrypted PDFs (ignored for .ps inputs)
    #[arg(short, long)]
    password: Option<String>,

    /// Write page one as binary PNG or JPEG to stdout (PDF only, up to 4 MiB).
    #[cfg(feature = "render")]
    #[arg(long, conflicts_with_all = ["format", "split_pages", "ocr", "lang", "deskew", "dump_images"])]
    render: bool,

    /// Output format
    #[arg(short, long, value_enum, default_value_t = OutputFormat::Plain)]
    format: OutputFormat,

    /// OCR fallback for scanned/image-only pages. Default `auto` on
    /// macOS (uses Apple Vision), `off` elsewhere.
    #[arg(long, value_enum, default_value_t = DEFAULT_OCR)]
    ocr: OcrMode,

    /// BCP-47 language tags for OCR (comma-separated, e.g. `en-US,da-DK`).
    /// Pass `auto` to let Vision detect the language. Macos only.
    #[arg(short = 'l', long, value_delimiter = ',', default_value = "en-US")]
    lang: Vec<String>,

    /// Enable deskewing of scanned pages before OCR. Uses Vision's
    /// document-segmentation to detect page rotation and re-renders
    /// straightened. Off by default — the detector follows the paper
    /// outline, not text baselines, so it misfires on scans with bent
    /// corners. macOS only.
    #[arg(long)]
    deskew: bool,

    /// Write the final grayscale bitmap Vision sees for every OCR'd page
    /// to this directory as `page-<N>.pgm`. macOS only.
    #[arg(long, value_name = "DIR")]
    dump_images: Option<PathBuf>,

    /// Write each page to its own file in this directory instead of
    /// stdout, named by page number (`0001.txt`, `0002.txt`, …) in the
    /// selected format. Pages without text get an empty file.
    #[arg(long, value_name = "DIR")]
    split_pages: Option<PathBuf>,
}

fn render(output: &pdf_strings::TextOutput, format: OutputFormat) -> String {
    match format {
        OutputFormat::Plain => output.to_string(),
        OutputFormat::Pretty => output.to_string_pretty(),
        OutputFormat::Spans => output.to_string_spans(),
        OutputFormat::Debug => {
            let mut text = String::new();
            for (line_idx, line) in output.lines().iter().enumerate() {
                if line.is_empty() {
                    writeln!(text, "Line {}: (empty)", line_idx).unwrap();
                    continue;
                }

                writeln!(text, "Line {}:", line_idx).unwrap();
                for (span_idx, span) in line.iter().enumerate() {
                    writeln!(text, "  Span {}: {:?}", span_idx, span.text).unwrap();
                    writeln!(text, "    BBox: {}", span.bbox).unwrap();
                    writeln!(text, "    Font size: {:.1}", span.font_size).unwrap();
                }
            }
            text
        }
    }
}

fn write_pages(
    output: &pdf_strings::TextOutput,
    format: OutputFormat,
    dir: &Path,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let pages = output.pages();
    let width = pages
        .last()
        .map(|(page, _)| page.to_string().len())
        .unwrap_or(0)
        .max(4);
    for (page, page_output) in &pages {
        let path = dir.join(format!("{page:0width$}.txt"));
        std::fs::write(&path, render(page_output, format))?;
    }
    Ok(())
}

#[cfg(feature = "render")]
#[forbid(unsafe_code)]
fn render_first_page(args: &Args) -> Result<(), pdf_strings::OutputError> {
    use std::io::Write;
    let page = pdf_strings::render_first_page_with_password(
        std::fs::read(&args.file)?,
        args.password.as_deref().unwrap_or_default(),
    )?;
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&page.bytes)?;
    stdout.flush()?;
    Ok(())
}

fn main() {
    let args = Args::parse();

    let is_ps = args
        .file
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("ps"))
        .unwrap_or(false);

    #[cfg(feature = "render")]
    if args.render {
        if is_ps {
            eprintln!("--render requires a PDF file");
            std::process::exit(2);
        }
        if let Err(e) = render_first_page(&args) {
            eprintln!("Error rendering {:?}: {}", args.file, e);
            std::process::exit(1);
        }
        return;
    }

    // Dispatch: .ps → PostScript path (password ignored),
    //          everything else → PDF path (honours password).
    let result = if is_ps {
        pdf_strings::from_ps_path(&args.file)
    } else {
        // `auto` is the sentinel that maps to empty-list = Vision
        // automatic language detection.
        let languages: Vec<String> = if args.lang.iter().any(|s| s.eq_ignore_ascii_case("auto")) {
            Vec::new()
        } else {
            args.lang.clone()
        };
        let mut builder = pdf_strings::PdfExtractor::builder()
            .ocr(args.ocr.into())
            .ocr_languages(languages)
            .deskew(args.deskew);
        if let Some(dir) = args.dump_images.clone() {
            builder = builder.ocr_dump_dir(dir);
        }
        if let Some(password) = args.password {
            builder = builder.password(password);
        }
        builder.build().from_path(&args.file)
    };

    let output = match result {
        Ok(output) => output,
        Err(e) => {
            eprintln!("Error extracting text from {:?}: {}", args.file, e);
            std::process::exit(1);
        }
    };

    match &args.split_pages {
        Some(dir) => {
            if let Err(e) = write_pages(&output, args.format, dir) {
                eprintln!("Error writing pages to {:?}: {}", dir, e);
                std::process::exit(1);
            }
        }
        None => print!("{}", render(&output, args.format)),
    }
}
