## pdf-extract

<!-- [![Build Status](https://github.com/bbqsrc/pdf-extract/actions/workflows/rust.yml/badge.svg)](https://github.com/bbqsrc/pdf-strings/actions) -->
[![crates.io](https://img.shields.io/crates/v/pdf-strings.svg)](https://crates.io/crates/pdf-strings)
[![Documentation](https://docs.rs/pdf-extract/badge.svg)](https://docs.rs/pdf-strings)

Extract text from PDFs with position data.

## Usage

```rust
// Simple extraction
let output = pdf_strings::from_path("file.pdf")?;
println!("{}", output);  // Plain text

// With password
let output = pdf_strings::PdfExtractor::builder()
    .password("secret")
    .build()
    .from_path("encrypted.pdf")?;

// Preserve spatial layout
println!("{}", output.to_string_pretty());

// Compact positioned spans for LLM input
println!("{}", output.to_string_spans());

// Access structured data with bounding boxes
for line in output.lines() {
    for span in line {
        println!("{} at {:?}", span.text, span.bbox);
    }
}
```

## Features

- Plain text extraction
- Spatial layout preservation
- Bounding box coordinates for every text span
- Font encoding resolution (ToUnicode, Type1, TrueType, CID, Type3)
- Password-protected PDF support
- Handles complex fonts, rotated text, and multi-column layouts

## API

Output methods:
- `to_string()` - Plain text
- `to_string_pretty()` - Character grid rendering that preserves spatial layout
- `to_string_spans()` - Compact text with one extracted line per output row
- `lines()` - Structured data with `TextSpan` objects containing text, bounding boxes, and font sizes
- `source_lines()` - Text lines in PDF content-stream order, before page-layout sorting
- `pages()` - One `TextOutput` per page with its page number; for PDFs, pages without text are included as empty output

## CLI

```sh
pdf-strings invoice.pdf -f spans
```

The `spans` format preserves PDF content-stream order, so consecutive text in
a source block stays together instead of being interleaved with neighboring
columns by a global vertical sort. PDF viewers may use their own selection
heuristics; this format retains the document's emitted text sequence.
Only consecutive spans on the same baseline share an output row, and their
horizontal order is preserved as emitted. The `pretty`, `plain`, and `debug`
formats retain spatial ordering.

The `spans` format puts each source text line on one output row. It shares
the vertical range across the row and retains each span's horizontal range:

```text
# Coordinates from top-left; y=(line top, line bottom), x=(span left, span right); font=size in points, carried forward until changed within each page.
Page 1:
y=(47.2, 59.2) font=12 x=(36, 71.3) "Datum" x=(118.5, 157.2) "Kundnr"
y=(59.2, 71.2) x=(36, 76) "240101" x=(118.5, 165.2) "1234567"
```

Page numbers start at 1. Text is quoted with escaped control characters.
Each `y` pair covers the visible spans in that text line; each `x` pair gives
one span's left and right edges. A `font` declaration precedes the first span
on each page and any span where the font size changes. It applies to subsequent
spans, including on later lines, until another declaration or page boundary.
Coordinates increase rightwards and downwards from the displayed page's
top-left corner after page rotation. The `font` value includes scaling from
the text and graphics matrices. PDF coordinates and font sizes use points
(1/72 inch).
Numbers use at most one decimal place; whole numbers have no decimal suffix.
For PostScript input, coordinates retain the extractor's native dvips units.
Boxes approximate glyph advances and font height, rather than exact ink bounds.
Whitespace-only spans and blank lines are omitted. Large gaps, including
padding spaces inside PDF strings, separate spans; ordinary word spaces stay
within a span. The `plain`, `pretty`, and `debug` formats are also available.

To write one file per page instead of printing to stdout, pass a directory:

```sh
pdf-strings book.pdf --split-pages book/
```

Files are named by page number, zero-padded to at least four digits
(`0001.txt`, `0002.txt`, …), and use the selected `--format`. Every page gets
a file; pages without text produce an empty one.

## First-page rendering

Enable the optional `render` feature to generate one image for a classifier.
Hayro renders the first PDF page on white with its rotation and aspect ratio
preserved. Rendering and encoding run in Rust without external commands or OCR.

```sh
cargo install --locked --path cli --features render
pdf-strings --render invoice.pdf > page.img
```

The CLI writes binary PNG or JPEG to stdout. Check the image signature to
choose a file extension. In Rust, use `pdf_strings::render_first_page(pdf_bytes)?`
or `render_first_page_with_password(pdf_bytes, password)?`. The returned
`RenderedPage` includes `bytes`, `mime_type`, `width` and `height`.

The long edge is 1600 pixels unless that would exceed 2,000,000 pixels.
In that case the renderer targets 1,995,000 pixels before rounding, in one
pass. If the PNG exceeds 4 MiB, the encoder tries JPEG at quality 92 and
returns an error if that still exceeds 4 MiB. These limits apply to the
encoded output and page dimensions. Processing complex PDFs can use more
memory, so set worker resource limits for untrusted input.

## Acknowledgements

This is a fork of [pdf-extract](https://github.com/jrmuizel/pdf-extract). Thanks for laying the groundwork, PDFs are ... something else.
