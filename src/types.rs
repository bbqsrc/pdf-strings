use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write};

use euclid::Transform2D;

use crate::utils::{detect_right_aligned_columns, nearest_column};

pub struct Space;
pub type Transform = Transform2D<f32, Space, Space>;

#[derive(Debug, Clone, Copy)]
pub struct MediaBox {
    pub llx: f32,
    pub lly: f32,
    pub urx: f32,
    pub ury: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// Axis-aligned bounds in page coordinates, with the origin at the top left
/// and Y increasing downwards. `t <= b` and `l <= r`.
#[derive(Debug, Clone)]
pub struct BoundingBox {
    pub t: f32,
    pub r: f32,
    pub b: f32,
    pub l: f32,
}

impl BoundingBox {
    pub fn top_left(&self) -> Point {
        Point {
            x: self.l,
            y: self.t,
        }
    }

    pub fn top_right(&self) -> Point {
        Point {
            x: self.r,
            y: self.t,
        }
    }

    pub fn bottom_left(&self) -> Point {
        Point {
            x: self.l,
            y: self.b,
        }
    }

    pub fn bottom_right(&self) -> Point {
        Point {
            x: self.r,
            y: self.b,
        }
    }
}

impl fmt::Display for BoundingBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(t: {:.1}, r: {:.1}, b: {:.1}, l: {:.1})",
            self.t, self.r, self.b, self.l
        )
    }
}

#[derive(Debug, Clone)]
pub struct TextSpan {
    pub text: String,
    pub bbox: BoundingBox,
    pub font_name: String,
    pub font_size: f32,
    pub page_num: u32,
}

impl TextSpan {
    // Standard monospace character width in PDF points.
    // This maps PDF coordinates to a character grid for terminal output.
    // Adjust this constant if the output spacing doesn't match your terminal.
    pub const MONOSPACE_CHAR_WIDTH_POINTS: f32 = 4.0;

    /// Convert a PDF x-coordinate (in points) to a character grid column number.
    /// The grid starts at column 0 for x=0.
    pub fn x_to_col(x: f32) -> usize {
        (x / Self::MONOSPACE_CHAR_WIDTH_POINTS).round() as usize
    }

    /// Get the starting column position for this span in the character grid.
    pub fn start_col(&self) -> usize {
        Self::x_to_col(self.bbox.l)
    }

    /// Get the ending column position for this span in the character grid.
    pub fn end_col(&self) -> usize {
        Self::x_to_col(self.bbox.r)
    }

    /// Get the width of this span in character grid cells.
    /// Returns at least the length of the text to avoid truncation.
    pub fn grid_width(&self) -> usize {
        let bbox_width = self.end_col().saturating_sub(self.start_col());
        bbox_width.max(self.text.chars().count())
    }

    /// Check if this span belongs to a right-aligned column.
    /// Returns true if the span's right edge is close to any of the detected right-aligned positions.
    pub fn is_right_aligned(&self, right_aligned_positions: &[f32], threshold: f32) -> bool {
        let right_x = self.bbox.r;
        right_aligned_positions
            .iter()
            .any(|&pos_x| (right_x - pos_x).abs() < threshold)
    }
}

pub type TextLine = Vec<TextSpan>;
pub type TextPage = Vec<TextLine>;

/// Output of PDF text extraction.
/// Contains structured text data (lines with positioned spans) that can be
/// converted to plain text or formatted text.
#[derive(Debug, Clone)]
pub struct TextOutput {
    lines: Vec<Vec<TextSpan>>,
    source_lines: Option<Vec<Vec<TextSpan>>>,
    page_count: Option<u32>,
}

/// Group lines by page number. Empty lines carry no page number, so each
/// one belongs to the page of the text line before it; empty lines at the
/// start or end of a page are dropped.
fn group_by_page(lines: &[Vec<TextSpan>]) -> BTreeMap<u32, Vec<Vec<TextSpan>>> {
    let mut pages: BTreeMap<u32, Vec<Vec<TextSpan>>> = BTreeMap::new();
    let mut current = None;
    for line in lines {
        if let Some(first) = line.first() {
            current = Some(first.page_num);
        }
        if let Some(page) = current {
            let page_lines = pages.entry(page).or_default();
            if !line.is_empty() || !page_lines.is_empty() {
                page_lines.push(line.clone());
            }
        }
    }
    for page_lines in pages.values_mut() {
        while page_lines.last().is_some_and(|line| line.is_empty()) {
            page_lines.pop();
        }
    }
    pages
}

/// Join per-page lines in page order, separated by one empty line — the
/// same page separator the layout pass emits.
fn join_pages(pages: BTreeMap<u32, Vec<Vec<TextSpan>>>) -> Vec<Vec<TextSpan>> {
    let mut lines = Vec::new();
    for (i, page_lines) in pages.into_values().enumerate() {
        if i > 0 {
            lines.push(Vec::new());
        }
        lines.extend(page_lines);
    }
    lines
}

impl TextOutput {
    /// Get a reference to the lines of text spans.
    pub fn lines(&self) -> &[Vec<TextSpan>] {
        &self.lines
    }

    /// Consume self and return the lines of text spans.
    pub fn into_lines(self) -> Vec<Vec<TextSpan>> {
        self.lines
    }

    /// Text lines in PDF content-stream order, before spatial sorting.
    /// For OCR, PostScript, and manually constructed output, this uses the
    /// order provided by that extractor.
    pub fn source_lines(&self) -> &[Vec<TextSpan>] {
        self.source_lines.as_deref().unwrap_or(&self.lines)
    }

    pub(crate) fn with_source_lines(
        lines: Vec<Vec<TextSpan>>,
        source_lines: Vec<Vec<TextSpan>>,
    ) -> Self {
        Self {
            lines,
            source_lines: Some(source_lines),
            page_count: None,
        }
    }

    pub(crate) fn with_page_count(mut self, page_count: u32) -> Self {
        self.page_count = Some(page_count);
        self
    }

    /// Add lines for pages that produced no text of their own, such as
    /// OCR results for image-only pages, keeping every page in order.
    /// Laid-out lines within each added page are ordered top to bottom;
    /// source order keeps the order the lines were given in.
    pub(crate) fn insert_pages(self, page_lines: Vec<Vec<TextSpan>>) -> Self {
        let mut lines = group_by_page(&self.lines);
        let mut source_lines = group_by_page(self.source_lines());
        let mut added: BTreeMap<u32, Vec<Vec<TextSpan>>> = BTreeMap::new();
        for line in page_lines {
            if let Some(first) = line.first() {
                added.entry(first.page_num).or_default().push(line);
            }
        }
        for (page, page_lines) in added {
            source_lines
                .entry(page)
                .or_default()
                .extend(page_lines.iter().cloned());
            let mut sorted = page_lines;
            sorted.sort_by(|a, b| a[0].bbox.t.total_cmp(&b[0].bbox.t));
            lines.entry(page).or_default().extend(sorted);
        }
        Self {
            lines: join_pages(lines),
            source_lines: Some(source_lines.into_values().flatten().collect()),
            page_count: self.page_count,
        }
    }

    /// Number of pages in the source document. For output that wasn't
    /// extracted from a PDF, this is the highest page number with text.
    pub fn page_count(&self) -> u32 {
        self.page_count.unwrap_or_else(|| {
            self.lines
                .iter()
                .chain(self.source_lines())
                .flatten()
                .map(|span| span.page_num)
                .max()
                .unwrap_or(0)
        })
    }

    /// Split the output into one `TextOutput` per page, in page order,
    /// paired with its one-based page number.
    ///
    /// For PDFs, every page from 1 to [`page_count`](Self::page_count) is
    /// included, even when it has no text, so there is exactly one entry
    /// per page. PostScript and manually constructed output only include
    /// pages that have text.
    pub fn pages(&self) -> Vec<(u32, TextOutput)> {
        let mut lines = group_by_page(&self.lines);
        let mut source_lines = group_by_page(self.source_lines());
        let mut page_nums: BTreeSet<u32> = lines.keys().chain(source_lines.keys()).copied().collect();
        if let Some(page_count) = self.page_count {
            page_nums.extend(1..=page_count);
        }
        page_nums
            .into_iter()
            .map(|page| {
                let page_lines = lines.remove(&page).unwrap_or_default();
                let page_source = source_lines.remove(&page).unwrap_or_default();
                let output = TextOutput {
                    lines: page_lines,
                    source_lines: self.source_lines.is_some().then_some(page_source),
                    page_count: None,
                };
                (page, output)
            })
            .collect()
    }

    /// Compact, one-text-line-per-row output for document understanding.
    ///
    /// Page numbers are one-based. Each row has a shared `y=(top, bottom)`
    /// covering its visible spans, followed by `x=(left, right)` and quoted
    /// text for each span. Text is escaped so it cannot create extra rows.
    /// `font` is the font size in points, emitted at the start of each page and
    /// whenever it changes. Numbers use at most one decimal place.
    /// Empty lines and whitespace-only spans are omitted.
    /// PDF lines and spans retain content-stream order, keeping consecutive
    /// text in its source blocks rather than sorting it across the page.
    pub fn to_string_spans(&self) -> String {
        fn number(value: f32) -> String {
            let mut text = format!("{value:.1}");
            if text.ends_with(".0") {
                text.truncate(text.len() - 2);
            }
            if text == "-0" {
                text.remove(0);
            }
            text
        }

        let mut output = String::new();
        let mut page = None;
        let mut font = None;
        for line in self.source_lines() {
            for spans in line.chunk_by(|a, b| a.page_num == b.page_num) {
                let visible: Vec<_> = spans
                    .iter()
                    .filter(|span| !span.text.trim().is_empty())
                    .collect();
                let Some(first) = visible.first() else {
                    continue;
                };
                if page != Some(first.page_num) {
                    if page.is_none() {
                        output.push_str("# Coordinates from top-left; y=(line top, line bottom), x=(span left, span right); font=size in points, carried forward until changed within each page.\n");
                    }
                    writeln!(output, "Page {}:", first.page_num).unwrap();
                    page = Some(first.page_num);
                    font = None;
                }
                let top = visible
                    .iter()
                    .map(|span| span.bbox.t)
                    .fold(f32::INFINITY, f32::min);
                let bottom = visible
                    .iter()
                    .map(|span| span.bbox.b)
                    .fold(f32::NEG_INFINITY, f32::max);
                write!(output, "y=({}, {})", number(top), number(bottom)).unwrap();
                for span in visible {
                    let span_font = number(span.font_size);
                    if font.as_ref() != Some(&span_font) {
                        write!(output, " font={span_font}").unwrap();
                        font = Some(span_font);
                    }
                    write!(
                        output,
                        " x=({}, {}) {:?}",
                        number(span.bbox.l),
                        number(span.bbox.r),
                        span.text,
                    )
                    .unwrap();
                }
                output.push('\n');
            }
        }
        output
    }

    /// Convert to a pretty-formatted string using character grid positioning.
    /// Right-aligned columns are detected independently on each page.
    pub fn to_string_pretty(&self) -> String {
        const ALIGNMENT_THRESHOLD: f32 = 16.0;
        let columns = detect_right_aligned_columns(&self.lines);
        let mut output = String::new();

        for line in &self.lines {
            let mut cursor_col = 0;
            for span in line {
                let text_len = span.text.chars().count();
                let positions = &columns[&span.page_num];
                let start =
                    nearest_column(positions.iter().copied(), span.bbox.r, ALIGNMENT_THRESHOLD)
                        .map(|(_, x)| TextSpan::x_to_col(x).saturating_sub(text_len))
                        .unwrap_or_else(|| span.start_col());

                // Keep at least one space between spans when their grid cells overlap.
                let padding = start
                    .saturating_sub(cursor_col)
                    .max(usize::from(cursor_col > 0));
                output.extend(std::iter::repeat_n(' ', padding));
                output.push_str(&span.text);
                cursor_col += padding + text_len;
            }
            output.push('\n');
        }
        output
    }
}

impl fmt::Display for TextOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for line in &self.lines {
            for (i, span) in line.iter().enumerate() {
                if i > 0 {
                    write!(f, " ")?;
                }
                write!(f, "{}", span.text)?;
            }
            writeln!(f)?;
        }
        Ok(())
    }
}

impl From<Vec<Vec<TextSpan>>> for TextOutput {
    fn from(lines: Vec<Vec<TextSpan>>) -> Self {
        TextOutput {
            lines,
            source_lines: None,
            page_count: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, page_num: u32) -> TextSpan {
        TextSpan {
            text: text.to_string(),
            bbox: BoundingBox {
                l: 30.0,
                t: 90.0,
                r: 60.0,
                b: 100.0,
            },
            font_name: "test".to_string(),
            font_size: 10.0,
            page_num,
        }
    }

    #[test]
    fn nearest_column_ties_go_left_and_threshold_is_exclusive() {
        for positions in [[456.0, 468.0], [468.0, 456.0]] {
            let nearest =
                |x, limit| nearest_column(positions.into_iter(), x, limit).map(|(_, right)| right);
            assert_eq!(nearest(462.0, 8.0), Some(456.0));
            assert_eq!(nearest(462.0, 16.0), Some(456.0));
            assert_eq!(nearest(463.0, 8.0), Some(468.0));
            assert_eq!(nearest(448.0, 8.0), None);
            assert_eq!(nearest(484.0, 16.0), None);
        }
    }

    fn column_row(page: u32, left: f32, right: f32) -> TextLine {
        let mut cell = span("123", page);
        cell.bbox.l = left;
        cell.bbox.r = right;
        vec![cell]
    }

    #[test]
    fn pretty_columns_are_page_local_and_preserve_blank_lines() {
        let output = TextOutput::from(vec![
            column_row(1, 410.0, 456.0),
            vec![],
            column_row(1, 420.0, 456.0),
            column_row(1, 430.0, 456.0),
            vec![],
            column_row(2, 400.0, 466.0),
        ]);
        let pretty = output.to_string_pretty();
        let widths: Vec<_> = pretty.lines().map(str::len).collect();
        // The single span on page 2 keeps its original left edge.
        assert_eq!(widths, [114, 0, 114, 114, 0, 103]);
        let pages = output.pages();
        assert_eq!(
            pretty,
            format!(
                "{}\n{}",
                pages[0].1.to_string_pretty(),
                pages[1].1.to_string_pretty()
            )
        );
    }

    #[test]
    fn pretty_keeps_nearby_columns_distinct_in_either_order() {
        for (first, second) in [(468.0, 456.0), (456.0, 468.0)] {
            let mut rows = Vec::new();
            for right in [first, second] {
                for left in [410.0, 420.0, 430.0] {
                    rows.push(column_row(1, left, right));
                }
            }
            let pretty = TextOutput::from(rows).to_string_pretty();
            let widths: Vec<_> = pretty.lines().map(str::len).collect();
            let a = TextSpan::x_to_col(first);
            let b = TextSpan::x_to_col(second);
            assert_eq!(widths, [a, a, a, b, b, b]);
        }
    }

    #[test]
    fn compact_spans_preserve_page_edges_and_escape_text() {
        let output = TextOutput::from(vec![
            vec![],
            vec![span("  ", 1), span("Faktura \"å\"\n\t\\", 1)],
            vec![],
            vec![span("98,75", 2)],
        ]);
        let rendered = output.to_string_spans();
        assert_eq!(rendered.lines().count(), 5);
        assert!(rendered.contains(
            "Page 1:\ny=(90, 100) font=10 x=(30, 60) \"Faktura \\\"å\\\"\\n\\t\\\\\"\nPage 2:\n"
        ));
        assert!(rendered.ends_with("y=(90, 100) font=10 x=(30, 60) \"98,75\"\n"));
    }

    #[test]
    fn compact_numbers_keep_fractional_precision_without_redundant_zeros() {
        let mut span = span("Datum", 1);
        span.bbox = BoundingBox {
            l: -0.04,
            r: 71.3,
            t: 47.2,
            b: 59.0,
        };
        span.font_size = 8.25;
        let rendered = TextOutput::from(vec![vec![span]]).to_string_spans();
        assert!(rendered.ends_with("y=(47.2, 59) font=8.2 x=(0, 71.3) \"Datum\"\n"));
    }

    #[test]
    fn each_extracted_line_shares_y_and_preserves_all_visible_spans() {
        let a = span("A", 1);
        let mut b = span("B", 1);
        b.bbox = BoundingBox {
            l: 90.0,
            r: 110.0,
            t: 80.0,
            b: 100.0,
        };
        b.font_size = 20.0;
        let mut whitespace = span(" ", 1);
        whitespace.bbox.t = -100.0;
        let mut c = span("C", 1);
        c.bbox.t = 110.0;
        c.bbox.b = 120.0;
        let rendered =
            TextOutput::from(vec![vec![a, b, whitespace], vec![], vec![c]]).to_string_spans();
        assert_eq!(rendered.lines().count(), 4);
        assert!(rendered.ends_with("y=(80, 100) font=10 x=(30, 60) \"A\" font=20 x=(90, 110) \"B\"\ny=(110, 120) font=10 x=(30, 60) \"C\"\n"));
    }

    #[test]
    fn font_is_inherited_across_spans_and_lines_and_reset_on_each_page() {
        let mut whitespace = span(" ", 1);
        whitespace.font_size = 20.0;
        let mut equivalent_font = span("D", 1);
        equivalent_font.font_size = 10.04;
        let rendered = TextOutput::from(vec![
            vec![span("A", 1), span("B", 1)],
            vec![whitespace],
            vec![span("C", 1), equivalent_font],
            vec![span("E", 2)],
        ])
        .to_string_spans();
        assert!(rendered.ends_with("Page 1:\ny=(90, 100) font=10 x=(30, 60) \"A\" x=(30, 60) \"B\"\ny=(90, 100) x=(30, 60) \"C\" x=(30, 60) \"D\"\nPage 2:\ny=(90, 100) font=10 x=(30, 60) \"E\"\n"));
        assert_eq!(rendered.matches(" font=10 ").count(), 2);
    }

    fn at(text: &str, page_num: u32, t: f32) -> TextSpan {
        let mut span = span(text, page_num);
        span.bbox.t = t;
        span.bbox.b = t + 10.0;
        span
    }

    #[test]
    fn inserted_pages_keep_blank_lines_within_their_pages() {
        let native = TextOutput::from(vec![
            vec![span("a", 2)],
            vec![],
            vec![span("b", 2)],
            vec![],
            vec![span("c", 3)],
        ])
        .with_page_count(4);
        let merged = native.insert_pages(vec![
            vec![at("y2", 4, 50.0)],
            vec![at("x2", 1, 50.0)],
            vec![at("y1", 4, 10.0)],
            vec![at("x1", 1, 10.0)],
        ]);
        assert_eq!(merged.to_string(), "x1\nx2\n\na\n\nb\n\nc\n\ny1\ny2\n");
        let source: Vec<_> = merged
            .source_lines()
            .iter()
            .filter_map(|line| line.first())
            .map(|span| span.text.as_str())
            .collect();
        assert_eq!(source, ["x2", "x1", "a", "b", "c", "y2", "y1"]);
        assert_eq!(merged.page_count(), 4);
    }

    #[test]
    fn pages_cover_every_pdf_page_and_drop_page_separators() {
        let output = TextOutput::from(vec![
            vec![],
            vec![span("a", 2)],
            vec![],
            vec![span("b", 2)],
            vec![],
            vec![],
            vec![span("c", 4)],
            vec![],
        ])
        .with_page_count(5);
        let pages: Vec<_> = output
            .pages()
            .into_iter()
            .map(|(page, output)| (page, output.to_string()))
            .collect();
        assert_eq!(
            pages,
            [
                (1, String::new()),
                (2, "a\n\nb\n".to_string()),
                (3, String::new()),
                (4, "c\n".to_string()),
                (5, String::new()),
            ]
        );
    }

    #[test]
    fn pages_without_page_count_only_include_pages_with_text() {
        let output = TextOutput::from(vec![vec![span("a", 3)], vec![], vec![span("b", 7)]]);
        let page_nums: Vec<_> = output.pages().into_iter().map(|(page, _)| page).collect();
        assert_eq!(page_nums, [3, 7]);
        assert_eq!(output.page_count(), 7);
    }

    #[test]
    fn empty_spans_output_is_empty() {
        assert_eq!(
            TextOutput::from(vec![vec![], vec![span(" ", 1)]]).to_string_spans(),
            ""
        );
    }
}
