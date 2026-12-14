use euclid::{Transform2D, vec2};
use unicode_normalization::UnicodeNormalization;

use crate::error::OutputError;
use crate::types::{BoundingBox, MediaBox, TextOutput, TextSpan, Transform};

/// Map standalone spacing diacriticals to their combining equivalents.
fn standalone_to_combining(ch: char) -> Option<char> {
    match ch {
        '\u{00A8}' => Some('\u{0308}'), // diaeresis
        '\u{00B4}' => Some('\u{0301}'), // acute
        '\u{0060}' => Some('\u{0300}'), // grave
        '\u{02C6}' => Some('\u{0302}'), // circumflex
        '\u{02DC}' => Some('\u{0303}'), // tilde
        '\u{00B8}' => Some('\u{0327}'), // cedilla
        '\u{02C7}' => Some('\u{030C}'), // caron
        '\u{02D8}' => Some('\u{0306}'), // breve
        '\u{02D9}' => Some('\u{0307}'), // dot above
        '\u{02DA}' => Some('\u{030A}'), // ring above
        '\u{02DD}' => Some('\u{030B}'), // double acute
        '\u{02DB}' => Some('\u{0328}'), // ogonek
        '\u{00AF}' => Some('\u{0304}'), // macron
        _ => None,
    }
}

/// Check if a character is a diacritical mark (combining or standalone).
fn is_diacritical(ch: char) -> bool {
    matches!(ch,
        '\u{0300}'..='\u{036F}'   // Combining Diacritical Marks
        | '\u{1AB0}'..='\u{1AFF}' // Combining Diacritical Marks Extended
        | '\u{1DC0}'..='\u{1DFF}' // Combining Diacritical Marks Supplement
        | '\u{20D0}'..='\u{20FF}' // Combining Diacritical Marks for Symbols
        | '\u{FE20}'..='\u{FE2F}' // Combining Half Marks
    ) || standalone_to_combining(ch).is_some()
}

/// Check if a string consists entirely of diacritical characters.
fn is_all_diacritical(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_diacritical)
}

/// Convert all standalone diacriticals in a string to their combining forms.
fn to_combining_forms(s: &str) -> String {
    s.chars()
        .map(|ch| standalone_to_combining(ch).unwrap_or(ch))
        .collect()
}

/// Insert a combining mark into a string at the position matching the diacritical's
/// horizontal coordinate within the span. If the positionally-estimated character
/// doesn't compose with the mark, searches nearby for one that does (e.g. a vowel
/// that naturally takes an umlaut).
fn insert_combining_at_position(
    text: &str,
    span_left: f32,
    span_right: f32,
    combining: char,
    diac_x: f32,
) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return combining.to_string();
    }
    if chars.len() == 1 {
        let mut result = String::new();
        result.push(chars[0]);
        result.push(combining);
        return result;
    }

    // Estimate which character the diacritical sits over
    let span_width = span_right - span_left;
    let char_width = span_width / chars.len() as f32;
    let target_idx = if char_width > 0.0 {
        ((diac_x - span_left) / char_width) as usize
    } else {
        0
    };
    let target_idx = target_idx.min(chars.len() - 1);

    // Check if inserting the combining mark after a character produces a composed form
    let composes_with = |idx: usize| -> bool {
        let mut test = String::new();
        test.push(chars[idx]);
        test.push(combining);
        let composed: String = test.nfc().collect();
        composed.chars().count() == 1
    };

    let mut best_idx = target_idx;
    if !composes_with(target_idx) {
        // Search nearby (within 2 chars) for a character that composes
        for dist in 1..=2 {
            if target_idx >= dist && composes_with(target_idx - dist) {
                best_idx = target_idx - dist;
                break;
            }
            if target_idx + dist < chars.len() && composes_with(target_idx + dist) {
                best_idx = target_idx + dist;
                break;
            }
        }
    }

    let mut result = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        result.push(ch);
        if i == best_idx {
            result.push(combining);
        }
    }
    result
}

/// A marked-content replacement is one logical glyph even if the PDF
/// paints multiple glyphs using several separate text operators.
struct ActualText {
    text: String,
    first: Option<(Glyph, String)>,
}

struct Glyph {
    x: f32,
    y: f32,
    end_x: f32,
    font_size: f32,
    bbox: BoundingBox,
}

impl BoundingBox {
    fn include(&mut self, other: &Self) {
        self.t = self.t.min(other.t);
        self.r = self.r.max(other.r);
        self.b = self.b.max(other.b);
        self.l = self.l.min(other.l);
    }
}

pub(crate) struct BoundingBoxOutput {
    actual_text: Option<ActualText>,
    page_transform: Transform,
    buf_start_x: f32,
    buf_start_y: f32,
    buf_end_x: f32,
    last_x: f32,
    last_y: f32,
    buf_font_name: String,
    buf_font_size: f32,
    buf_bbox: Option<BoundingBox>,
    buf: String,
    pending_space: bool,
    first_char: bool,
    current_page: u32,
    spans: Vec<TextSpan>,
}

impl BoundingBoxOutput {
    // Threshold for inserting blank lines when Y-gap is larger than normal line spacing
    const BLANK_LINE_THRESHOLD_POINTS: f32 = 24.0;

    // Assumed vertical spacing per line in PDF points
    const POINTS_PER_LINE: f32 = 10.0;

    // Character spacing thresholds (as ratio of font size)
    // Gap > this ratio will create a new span (flush buffer)
    const CHAR_FLUSH_THRESHOLD_RATIO: f32 = 1.2;
    // Gap > this ratio will insert a space within the current span
    const CHAR_SPACE_THRESHOLD_RATIO: f32 = 0.15;

    pub(crate) fn new() -> BoundingBoxOutput {
        BoundingBoxOutput {
            actual_text: None,
            page_transform: Transform2D::identity(),
            buf_start_x: 0.,
            buf_start_y: 0.,
            buf_end_x: 0.,
            last_x: 0.,
            last_y: 0.,
            buf_font_name: String::new(),
            buf_font_size: 0.,
            buf_bbox: None,
            buf: String::new(),
            pending_space: false,
            first_char: false,
            current_page: 0,
            spans: Vec::new(),
        }
    }

    pub(crate) fn into_text_output(self) -> TextOutput {
        // Preserve the emitted sequence before the layout renderer sorts it.
        // Only consecutive spans can share a source row. A later block at the
        // same height must not be pulled back into an earlier block's row.
        let mut source_lines: Vec<Vec<TextSpan>> = Vec::new();
        for span in &self.spans {
            let same_row = source_lines
                .last()
                .and_then(|line| line.first())
                .is_some_and(|first| {
                    first.page_num == span.page_num && (first.bbox.b - span.bbox.b).abs() <= 5.0
                });
            if !same_row {
                source_lines.push(Vec::new());
            }
            source_lines.last_mut().unwrap().push(span.clone());
        }
        Self::merge_diacritics(&mut source_lines);
        TextOutput::with_source_lines(self.into_lines(), source_lines)
    }

    pub fn into_lines(mut self) -> Vec<Vec<TextSpan>> {
        if self.spans.is_empty() {
            return Vec::new();
        }

        // Sort by page and baseline, independent of font height. Comparing
        // baselines also keeps mixed-size text on the same row together.
        self.spans
            .sort_by(|a, b| match a.page_num.cmp(&b.page_num) {
                std::cmp::Ordering::Equal => a.bbox.b.total_cmp(&b.bbox.b),
                other => other,
            });

        let mut lines: Vec<Vec<TextSpan>> = Vec::new();
        let mut current_line: Vec<TextSpan> = Vec::new();
        let mut last_y: Option<f32> = None;
        let mut last_page: Option<u32> = None;

        for span in self.spans {
            // Compare against the row's first baseline rather than the previous
            // span, so small offsets cannot chain unrelated rows together.
            let span_y = span.bbox.b;
            let span_page = span.page_num;

            // Check if we've moved to a new page
            if let Some(prev_page) = last_page {
                if span_page != prev_page {
                    // Flush current line
                    if !current_line.is_empty() {
                        current_line.sort_by(|a, b| a.bbox.l.total_cmp(&b.bbox.l));
                        lines.push(current_line);
                        current_line = Vec::new();
                    }
                    // Insert a blank line as page separator
                    lines.push(Vec::new());
                    last_y = None;
                }
            }

            if let Some(prev_y) = last_y {
                let y_gap = (span_y - prev_y).abs();
                // Use absolute threshold - with baseline grouping, superscripts have ~0 gap
                // Footer rows and table rows have ~6-8pt gaps
                let line_break_threshold = 5.0;

                if y_gap > line_break_threshold {
                    // Start a new line
                    if !current_line.is_empty() {
                        // Sort spans in the line by X coordinate (left to right)
                        current_line.sort_by(|a, b| a.bbox.l.total_cmp(&b.bbox.l));
                        lines.push(current_line);
                        current_line = Vec::new();
                    }

                    // If the gap is significantly larger than normal, insert blank lines
                    if y_gap > Self::BLANK_LINE_THRESHOLD_POINTS {
                        // Calculate how many blank lines to insert based on the gap
                        let blank_lines = ((y_gap - Self::POINTS_PER_LINE) / Self::POINTS_PER_LINE)
                            .round() as usize;
                        // for _ in 0..blank_lines {
                        if blank_lines >= 1 {
                            lines.push(Vec::new());
                        }
                    }
                    last_y = Some(span_y);
                }
            } else {
                last_y = Some(span_y);
            }

            current_line.push(span);
            last_page = Some(span_page);
        }

        if !current_line.is_empty() {
            // Sort the last line
            current_line.sort_by(|a, b| a.bbox.l.total_cmp(&b.bbox.l));
            lines.push(current_line);
        }

        Self::merge_diacritics(&mut lines);
        lines
    }

    fn merge_diacritics(lines: &mut [Vec<TextSpan>]) {
        // Merge any remaining diacritical-only spans with their neighbors.
        for line in lines {
            let mut i = 0;
            while i < line.len() {
                if is_all_diacritical(&line[i].text) {
                    let diac_span = &line[i];
                    let diac_l = diac_span.bbox.l;
                    let diac_r = diac_span.bbox.r;

                    // Find a neighbor span whose horizontal extent overlaps
                    let mut merge_target = None;
                    for j in 0..line.len() {
                        if j == i {
                            continue;
                        }
                        let neighbor = &line[j];
                        if diac_l < neighbor.bbox.r && diac_r > neighbor.bbox.l {
                            merge_target = Some(j);
                            break;
                        }
                    }

                    if let Some(j) = merge_target {
                        let diac_center_x = (diac_l + diac_r) / 2.0;
                        let diac_chars: Vec<char> = line[i].text.chars().collect();
                        for ch in diac_chars {
                            let combining = standalone_to_combining(ch).unwrap_or(ch);
                            line[j].text = insert_combining_at_position(
                                &line[j].text,
                                line[j].bbox.l,
                                line[j].bbox.r,
                                combining,
                                diac_center_x,
                            );
                        }
                        line[j].text = line[j].text.nfc().collect();
                        line.remove(i);
                        // Don't increment i — the next element shifted into this position
                    } else {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
        }
    }

    fn flush_string(&mut self) -> Result<(), OutputError> {
        if !self.buf.is_empty() {
            let bbox = self
                .buf_bbox
                .take()
                .expect("buffered text has a bounding box");
            // An unmapped glyph must not leave an interior NUL in C strings.
            let normalized_text: String = self
                .buf
                .nfkc()
                .map(|c| {
                    if c == '\0' {
                        char::REPLACEMENT_CHARACTER
                    } else {
                        c
                    }
                })
                .collect();

            self.spans.push(TextSpan {
                text: normalized_text,
                bbox,
                font_name: self.buf_font_name.clone(),
                font_size: self.buf_font_size,
                page_num: self.current_page,
            });

            self.buf.clear();
        }
        self.pending_space = false;
        Ok(())
    }

    pub(crate) fn begin_page(
        &mut self,
        page_num: u32,
        media_box: &MediaBox,
        rotation: i64,
    ) -> Result<(), OutputError> {
        self.current_page = page_num;
        // Map PDF coordinates directly into the displayed page's top-left
        // coordinate system. Apply clockwise /Rotate before measuring gaps,
        // so glyphs on a visible line share a baseline when grouped.
        let MediaBox { llx, lly, urx, ury } = *media_box;
        self.page_transform = match rotation.rem_euclid(360) {
            90 => Transform::new(0., 1., 1., 0., -lly, -llx),
            180 => Transform::new(-1., 0., 0., 1., urx, -lly),
            270 => Transform::new(0., -1., -1., 0., ury, urx),
            _ => Transform::new(1., 0., 0., -1., -llx, ury),
        };
        Ok(())
    }

    pub(crate) fn end_page(&mut self) -> Result<(), OutputError> {
        self.flush_string()?;
        Ok(())
    }

    pub(crate) fn has_actual_text(&self) -> bool {
        self.actual_text.is_some()
    }

    pub(crate) fn begin_actual_text(&mut self, text: String) {
        self.actual_text = Some(ActualText { text, first: None });
    }

    pub(crate) fn end_actual_text(&mut self) -> Result<(), OutputError> {
        if let Some(ActualText {
            text,
            first: Some((glyph, font)),
        }) = self.actual_text.take()
        {
            self.emit_glyph(glyph, &font, &text)?;
        }
        Ok(())
    }

    pub(crate) fn output_character(
        &mut self,
        trm: &Transform,
        width: f32,
        _spacing: f32,
        font_name: &str,
        font_size: f32,
        char: &str,
    ) -> Result<(), OutputError> {
        let position = trm.then(&self.page_transform);
        let transformed_font_size = trm.transform_vector(vec2(0.0, font_size)).length();
        let (x, y) = (position.m31, position.m32);

        // Font metrics describe an advance rectangle rather than ink bounds.
        // Transform all four corners so scaled/rotated text has finite,
        // consistently ordered boxes in top-left page coordinates.
        let corners = [
            position.transform_point(euclid::point2(0.0, 0.0)),
            position.transform_point(euclid::point2(width * font_size, 0.0)),
            position.transform_point(euclid::point2(0.0, font_size)),
            position.transform_point(euclid::point2(width * font_size, font_size)),
        ];
        let glyph_bbox = BoundingBox {
            t: corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min),
            r: corners
                .iter()
                .map(|p| p.x)
                .fold(f32::NEG_INFINITY, f32::max),
            b: corners
                .iter()
                .map(|p| p.y)
                .fold(f32::NEG_INFINITY, f32::max),
            l: corners.iter().map(|p| p.x).fold(f32::INFINITY, f32::min),
        };

        let glyph = Glyph {
            x,
            y,
            end_x: corners[1].x,
            font_size: transformed_font_size,
            bbox: glyph_bbox,
        };
        if let Some(actual) = &mut self.actual_text {
            if let Some((first, _)) = &mut actual.first {
                first.bbox.include(&glyph.bbox);
                first.end_x = glyph.end_x;
            } else {
                actual.first = Some((glyph, font_name.to_owned()));
            }
            return Ok(());
        }
        self.emit_glyph(glyph, font_name, char)
    }

    fn emit_glyph(&mut self, glyph: Glyph, font_name: &str, char: &str) -> Result<(), OutputError> {
        let Glyph {
            x,
            y,
            end_x,
            font_size,
            bbox: glyph_bbox,
        } = glyph;
        let normalized_char = if char == "\t" { " " } else { char };
        if normalized_char.is_empty() {
            return Ok(());
        }
        // Defer whitespace until the next visible glyph. Measuring the gap from
        // the last visible glyph catches padding inside a single PDF string,
        // while excluding leading/trailing spaces from the text and its box.
        if normalized_char.chars().all(char::is_whitespace) {
            self.pending_space = !self.buf.is_empty();
            return Ok(());
        }

        // Check if the incoming character is a diacritical mark
        let incoming_is_diacritical = normalized_char.chars().count() == 1
            && is_diacritical(normalized_char.chars().next().unwrap());

        if self.buf.is_empty() {
            // First character of a new span (either very first, or after flush)
            self.buf_start_x = x;
            self.buf_start_y = y;
            self.buf_font_name = font_name.to_owned();
            self.buf_font_size = font_size;
            self.buf = normalized_char.to_owned();
        } else {
            // Have existing buffer - check if should flush or add to it

            // Fix buf_end_x if previous character had width=0 but actually occupies space
            // (PDF width metric is 0, but character visually extends to where next char starts)
            // Only do this for characters on the SAME line - don't merge across line breaks
            if self.buf_end_x == self.last_x
                && !self.pending_space
                && (y - self.last_y).abs() < font_size * 0.5
            {
                // Previous char had PDF width=0, we're on the same line
                // The actual visual end is where the current character starts
                self.buf_end_x = x;
                if let Some(bbox) = &mut self.buf_bbox {
                    bbox.l = bbox.l.min(x);
                    bbox.r = bbox.r.max(x);
                }
            }

            let gap = x - self.buf_end_x;
            // Calculate gap ratio normalized by font size
            let gap_ratio = gap / font_size.max(f32::EPSILON);

            let y_gap = (y - self.last_y).abs();
            let font_changed = font_name != self.buf_font_name || font_size != self.buf_font_size;
            let should_flush = font_changed
                || (y - self.buf_start_y).abs() > font_size * 0.5
                || (x < self.buf_end_x && y_gap > font_size * 0.5)
                || (gap_ratio.abs() > Self::CHAR_FLUSH_THRESHOLD_RATIO);

            if should_flush {
                // Before flushing, check if we can merge a diacritical with the buffer
                let tolerance = font_size * 0.3;
                let x_overlaps =
                    x >= self.buf_start_x - tolerance && x <= self.buf_end_x + tolerance;
                let y_close = y_gap <= font_size * 1.5;

                if incoming_is_diacritical && x_overlaps && y_close {
                    // Diacritical overlaps the current buffer — merge it in
                    let ch = normalized_char.chars().next().unwrap();
                    let combining = standalone_to_combining(ch).unwrap_or(ch);
                    self.buf = insert_combining_at_position(
                        &self.buf,
                        self.buf_start_x,
                        self.buf_end_x,
                        combining,
                        x,
                    );
                    self.include_bbox(&glyph_bbox);
                    // Don't update buf_end_x or last_x/last_y — diacritical has no width
                    return Ok(());
                }

                // Check the reverse: buffer is only diacritical(s), incoming is a base letter
                if is_all_diacritical(&self.buf)
                    && !incoming_is_diacritical
                    && x_overlaps
                    && y_close
                {
                    // Reorder: base letter first, then combining marks
                    let combining_marks = to_combining_forms(&self.buf);
                    self.buf.clear();
                    self.buf += normalized_char;
                    self.buf += &combining_marks;
                    // Update positions to the base letter's position
                    self.buf_start_x = x;
                    self.buf_start_y = y;
                    self.buf_font_name = font_name.to_owned();
                    self.buf_font_size = font_size;
                    self.include_bbox(&glyph_bbox);
                    self.pending_space = false;
                    self.first_char = false;
                    self.last_x = x;
                    self.last_y = y;
                    self.buf_end_x = end_x;
                    return Ok(());
                }

                self.flush_string()?;
                self.buf_start_x = x;
                self.buf_start_y = y;
                self.buf_font_name = font_name.to_owned();
                self.buf_font_size = font_size;
                self.buf = normalized_char.to_owned();
            } else {
                // Don't insert space if the previous character was already whitespace
                let prev_char_is_space =
                    self.buf.chars().last().map_or(false, |c| c.is_whitespace());
                let will_insert_space = !prev_char_is_space
                    && (self.pending_space || gap_ratio > Self::CHAR_SPACE_THRESHOLD_RATIO);

                if will_insert_space {
                    self.buf += " ";
                }
                self.buf += normalized_char;
            }
        }

        self.include_bbox(&glyph_bbox);
        self.pending_space = false;
        self.first_char = false;
        self.last_x = x;
        self.last_y = y;
        self.buf_end_x = end_x;

        Ok(())
    }

    fn include_bbox(&mut self, bbox: &BoundingBox) {
        if let Some(buffered) = &mut self.buf_bbox {
            buffered.include(bbox);
        } else {
            self.buf_bbox = Some(bbox.clone());
        }
    }

    pub(crate) fn begin_word(&mut self) -> Result<(), OutputError> {
        self.first_char = true;
        Ok(())
    }

    pub(crate) fn end_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    pub(crate) fn end_line(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> BoundingBoxOutput {
        let mut output = BoundingBoxOutput::new();
        output
            .begin_page(
                1,
                &MediaBox {
                    llx: 0.0,
                    lly: 0.0,
                    urx: 600.0,
                    ury: 800.0,
                },
                0,
            )
            .unwrap();
        output
    }

    fn text(output: &mut BoundingBoxOutput, value: &str, x: f32, y: f32, size: f32) {
        for (i, ch) in value.chars().enumerate() {
            output
                .output_character(
                    &Transform::translation(x + i as f32 * size * 0.6, 800.0 - y),
                    0.6,
                    0.0,
                    "test",
                    size,
                    &ch.to_string(),
                )
                .unwrap();
        }
    }

    #[test]
    fn padding_separates_columns_and_keeps_visible_bounds() {
        let mut output = page();
        text(
            &mut output,
            "   240101           SAMPLE AB    98,75  ",
            30.0,
            100.0,
            10.0,
        );
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            ["240101", "SAMPLE AB", "98,75"]
        );
        assert_eq!(lines[0][0].bbox.l, 48.0);
        assert_eq!(lines[0][0].bbox.r, 84.0);
        assert_eq!(lines[0][0].bbox.t, 90.0);
        assert_eq!(lines[0][0].bbox.b, 100.0);
        assert!(lines[0][1].bbox.l > lines[0][0].bbox.r + 60.0);
    }

    #[test]
    fn source_order_keeps_a_block_together_when_another_column_overlaps_its_rows() {
        let mut output = page();
        text(&mut output, "Pay to", 300.0, 100.0, 10.0);
        text(&mut output, "Account", 350.0, 112.0, 10.0);
        text(&mut output, "Bank", 300.0, 124.0, 10.0);
        text(&mut output, "Customer", 30.0, 100.0, 10.0);
        text(&mut output, "Due date", 30.0, 112.0, 10.0);
        output.end_page().unwrap();
        let output = output.into_text_output();
        assert_eq!(
            output
                .source_lines()
                .iter()
                .flatten()
                .map(|span| span.text.as_str())
                .collect::<Vec<_>>(),
            ["Pay to", "Account", "Bank", "Customer", "Due date"]
        );
        assert_eq!(
            output
                .lines()
                .iter()
                .flatten()
                .map(|span| span.text.as_str())
                .collect::<Vec<_>>(),
            ["Customer", "Pay to", "Due date", "Account", "Bank"]
        );
        let spans = output.to_string_spans();
        assert!(spans.find("\"Bank\"").unwrap() < spans.find("\"Customer\"").unwrap());
    }

    #[test]
    fn consecutive_spans_on_a_source_row_keep_their_emitted_horizontal_order() {
        let mut output = page();
        text(&mut output, "right", 300.0, 100.0, 10.0);
        text(&mut output, "left", 30.0, 100.0, 10.0);
        output.end_page().unwrap();
        let output = output.into_text_output();
        assert_eq!(output.source_lines().len(), 1);
        assert_eq!(output.source_lines()[0][0].text, "right");
        assert_eq!(output.lines()[0][0].text, "left");
        assert!(
            output
                .to_string_spans()
                .ends_with("y=(90, 100) font=10 x=(300, 330) \"right\" x=(30, 54) \"left\"\n")
        );
    }

    #[test]
    fn source_rows_do_not_chain_or_merge_across_pages() {
        let mut output = page();
        text(&mut output, "A", 30.0, 100.0, 12.0);
        text(&mut output, "B", 100.0, 104.0, 12.0);
        text(&mut output, "C", 170.0, 108.0, 12.0);
        output.end_page().unwrap();
        output
            .begin_page(
                2,
                &MediaBox {
                    llx: 0.0,
                    lly: 0.0,
                    urx: 600.0,
                    ury: 800.0,
                },
                0,
            )
            .unwrap();
        text(&mut output, "D", 200.0, 108.0, 12.0);
        output.end_page().unwrap();
        let output = output.into_text_output();
        assert_eq!(
            output
                .source_lines()
                .iter()
                .map(Vec::len)
                .collect::<Vec<_>>(),
            [2, 1, 1]
        );
        assert!(
            output
                .to_string_spans()
                .contains("Page 2:\ny=(96, 108) font=12")
        );
    }

    #[test]
    fn ordinary_word_spaces_stay_inside_a_span() {
        let mut output = page();
        text(&mut output, "First Card", 30.0, 100.0, 12.0);
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines[0].len(), 1);
        assert_eq!(lines[0][0].text, "First Card");
    }

    #[test]
    fn forward_moving_text_on_next_row_does_not_merge() {
        let mut output = page();
        text(&mut output, "A", 30.0, 100.0, 10.0);
        text(&mut output, "B", 40.0, 110.0, 10.0);
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0][0].text, "A");
        assert_eq!(lines[1][0].text, "B");
    }

    #[test]
    fn whitespace_does_not_cover_an_otherwise_empty_page() {
        let mut output = page();
        text(&mut output, "   ", 30.0, 100.0, 10.0);
        output.end_page().unwrap();
        assert!(output.into_lines().is_empty());
    }

    #[test]
    fn mixed_font_sizes_share_a_baseline() {
        let mut output = page();
        text(&mut output, "small", 30.0, 100.0, 8.0);
        text(&mut output, "large", 100.0, 100.0, 24.0);
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].len(), 2);
    }

    #[test]
    fn row_offsets_do_not_chain_across_baselines() {
        let mut output = page();
        text(&mut output, "A", 30.0, 100.0, 12.0);
        text(&mut output, "B", 100.0, 104.0, 12.0);
        text(&mut output, "C", 170.0, 108.0, 12.0);
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].len(), 2);
        assert_eq!(lines[1][0].text, "C");
    }

    #[test]
    fn rotated_scaled_and_reflected_bounds_are_finite_and_ordered() {
        for transform in [
            Transform::new(0.0, 1.0, -1.0, 0.0, 30.0, 700.0),
            Transform::new(2.0, 0.0, 0.0, 3.0, 30.0, 700.0),
            Transform::new(-1.0, 0.0, 0.0, 1.0, 30.0, 700.0),
        ] {
            let mut output = page();
            output
                .output_character(&transform, 0.6, 0.0, "test", 10.0, "A")
                .unwrap();
            output.end_page().unwrap();
            let lines = output.into_lines();
            let bbox = &lines[0][0].bbox;
            assert!(
                bbox.t.is_finite()
                    && bbox.r.is_finite()
                    && bbox.b.is_finite()
                    && bbox.l.is_finite()
            );
            assert!(bbox.t <= bbox.b && bbox.l <= bbox.r);
            assert!((bbox.r - bbox.l) * (bbox.b - bbox.t) >= 60.0);
        }
    }

    #[test]
    fn page_origin_is_relative_to_the_media_box() {
        let mut output = BoundingBoxOutput::new();
        output
            .begin_page(
                1,
                &MediaBox {
                    llx: 20.0,
                    lly: 40.0,
                    urx: 620.0,
                    ury: 840.0,
                },
                0,
            )
            .unwrap();
        output
            .output_character(
                &Transform::translation(50.0, 740.0),
                0.6,
                0.0,
                "test",
                10.0,
                "A",
            )
            .unwrap();
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines[0][0].bbox.l, 30.0);
        assert_eq!(lines[0][0].bbox.t, 90.0);
        assert_eq!(lines[0][0].bbox.b, 100.0);
    }

    #[test]
    fn separate_diacritic_keeps_composed_text() {
        let mut output = page();
        text(&mut output, "a", 30.0, 100.0, 10.0);
        output
            .output_character(
                &Transform::translation(30.0, 704.0),
                0.0,
                0.0,
                "accent",
                10.0,
                "\u{00a8}",
            )
            .unwrap();
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines[0][0].text, "ä");
    }

    #[test]
    fn pages_at_identical_positions_stay_separate() {
        let mut output = page();
        text(&mut output, "first", 30.0, 100.0, 10.0);
        output.end_page().unwrap();
        output
            .begin_page(
                2,
                &MediaBox {
                    llx: 0.0,
                    lly: 0.0,
                    urx: 600.0,
                    ury: 800.0,
                },
                0,
            )
            .unwrap();
        text(&mut output, "second", 30.0, 100.0, 10.0);
        output.end_page().unwrap();
        let lines = output.into_lines();
        assert_eq!(lines[0][0].page_num, 1);
        assert!(lines[1].is_empty());
        assert_eq!(lines[2][0].page_num, 2);
    }
}
