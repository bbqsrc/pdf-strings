use std::collections::HashMap;
use std::rc::Rc;

use euclid::Transform2D;
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, Stream};
use tracing::{debug, warn};

use crate::error::OutputError;
use crate::fonts::{PdfFont, make_font};
use crate::output::BoundingBoxOutput;
use crate::types::Transform;
use crate::utils::*;

#[derive(Clone)]
pub(crate) struct TextState<'a> {
    pub(crate) font: Option<Rc<dyn PdfFont + 'a>>,
    pub(crate) font_size: f32,
    pub(crate) character_spacing: f32,
    pub(crate) word_spacing: f32,
    pub(crate) horizontal_scaling: f32,
    pub(crate) leading: f32,
    pub(crate) rise: f32,
    pub(crate) tm: Transform,
}

#[derive(Clone)]
pub(crate) struct GraphicsState<'a> {
    pub(crate) ctm: Transform,
    pub(crate) ts: TextState<'a>,
    pub(crate) smask: Option<Dictionary>,
    pub(crate) line_width: f32,
}

fn show_text(
    gs: &mut GraphicsState,
    s: &[u8],
    output: &mut BoundingBoxOutput,
) -> Result<(), OutputError> {
    let ts = &mut gs.ts;
    let font = ts
        .font
        .as_ref()
        .ok_or_else(|| OutputError::Other("Text shown without a font".into()))?;
    let replace = output.has_actual_text();
    if !replace {
        debug!("{:?}", font.decode(s));
    }
    debug!("{:?}", s);
    output.begin_word()?;

    for (c, length) in font.char_codes(s) {
        // 5.3.3 Text Space Details
        let tsm = Transform2D::new(ts.horizontal_scaling, 0., 0., 1.0, 0., ts.rise);
        // Trm = Tsm × Tm × CTM
        let trm = tsm.then(&ts.tm.then(&gs.ctm));

        let w0 = font.get_width(c) / 1000.;

        let mut spacing = ts.character_spacing;
        // "Word spacing is applied to every occurrence of the single-byte character code 32 in a
        //  string when using a simple font or a composite font that defines code 32 as a
        //  single-byte code. It does not apply to occurrences of the byte value 32 in
        //  multiple-byte codes."
        let is_space = c == 32 && length == 1;
        if is_space {
            spacing += ts.word_spacing
        }

        // ActualText overrides the encoding, but the original character codes
        // still determine advance, word spacing, and the replacement's extent.
        let decoded = if replace {
            String::new()
        } else {
            font.decode_char(c)
        };
        output.output_character(
            &trm,
            w0,
            spacing,
            font.get_font_name(),
            ts.font_size,
            &decoded,
        )?;
        let tx = ts.horizontal_scaling * (w0 * ts.font_size + spacing);
        debug!(
            "horizontal {} adjust {} {} {} {}",
            ts.horizontal_scaling, tx, w0, ts.font_size, spacing
        );
        ts.tm = Transform2D::translation(tx, 0.).then(&ts.tm);
    }
    output.end_word()?;
    Ok(())
}

fn apply_state(doc: &Document, gs: &mut GraphicsState, state: &Dictionary) {
    for (k, v) in state.iter() {
        let k: &[u8] = k.as_ref();
        match k {
            b"SMask" => match maybe_deref(doc, v) {
                &Object::Name(ref name) => {
                    if name == b"None" {
                        gs.smask = None;
                    } else {
                        panic!("unexpected smask name")
                    }
                }
                &Object::Dictionary(ref dict) => {
                    gs.smask = Some(dict.clone());
                }
                _ => {
                    panic!("unexpected smask type {:?}", v)
                }
            },
            b"Type" => match v {
                &Object::Name(ref name) => {
                    assert_eq!(name, b"ExtGState")
                }
                _ => {
                    panic!("unexpected type")
                }
            },
            _ => {
                debug!("unapplied state: {:?} {:?}", k, v);
            }
        }
    }
}

fn actual_text(doc: &Document, resources: &Dictionary, properties: &Object) -> Option<String> {
    let properties = match properties {
        Object::Name(name) => resources
            .get_deref(b"Properties", doc)
            .ok()?
            .as_dict()
            .ok()?
            .get_deref(name, doc)
            .ok()?
            .as_dict()
            .ok()?,
        Object::Dictionary(dict) => dict,
        _ => return None,
    };
    let value = properties.get_deref(b"ActualText", doc).ok()?;
    // lopdf decodes PDFDocEncoding and UTF-16BE, but retains the UTF-8 BOM.
    let bytes = value.as_str().ok()?;
    if let Some(utf8) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return std::str::from_utf8(utf8).ok().map(str::to_owned);
    }
    lopdf::decode_text_string(value).ok()
}

fn form_matrix(doc: &Document, form: &Stream) -> Option<Transform> {
    let matrix = form.dict.get_deref(b"Matrix", doc).ok()?.as_array().ok()?;
    let [a, b, c, d, e, f] = matrix.as_slice() else {
        return None;
    };
    let number = |n: &Object| doc.dereference(n).ok()?.1.as_float().ok();
    Some(Transform::new(
        number(a)?,
        number(b)?,
        number(c)?,
        number(d)?,
        number(e)?,
        number(f)?,
    ))
}

struct Processor<'a> {
    doc: &'a Document,
    page_num: u32,
    forms: Vec<&'a Stream>,
}

pub(crate) fn process_page(
    doc: &Document,
    content: Vec<u8>,
    resources: &Dictionary,
    output: &mut BoundingBoxOutput,
    page_num: u32,
) -> Result<(), OutputError> {
    let gs = GraphicsState {
        ts: TextState {
            font: None,
            font_size: f32::NAN,
            character_spacing: 0.,
            word_spacing: 0.,
            horizontal_scaling: 1.,
            leading: 0.,
            rise: 0.,
            tm: Transform2D::identity(),
        },
        line_width: 1.,
        ctm: Transform2D::identity(),
        smask: None,
    };
    Processor {
        doc,
        page_num,
        forms: Vec::new(),
    }
    .process_stream(content, resources, gs, output)
}

impl<'a> Processor<'a> {
    fn process_stream(
        &mut self,
        content: Vec<u8>,
        resources: &'a Dictionary,
        mut gs: GraphicsState<'a>,
        output: &mut BoundingBoxOutput,
    ) -> Result<(), OutputError> {
        let doc = self.doc;
        let page_num = self.page_num;
        let content = match Content::decode(&content) {
            Ok(content) => content,
            Err(e) => {
                warn!(
                    "Failed to decode content stream for page {}: {}. Skipping this content.",
                    page_num, e
                );
                return Ok(());
            }
        };
        let mut font_table = HashMap::new();
        let mut gs_stack = Vec::new();
        // A form has its own marked-content stack. An enclosing ActualText
        // still owns all glyphs drawn by that form, including nested spans.
        let mut mc_stack = Vec::new();
        let mut tlm = Transform2D::identity();
        for operation in &content.operations {
            match operation.operator.as_ref() {
                "BT" => {
                    tlm = Transform2D::identity();
                    gs.ts.tm = tlm;
                }
                "ET" => {
                    tlm = Transform2D::identity();
                    gs.ts.tm = tlm;
                }
                "cm" => {
                    assert!(operation.operands.len() == 6);
                    let m = Transform2D::new(
                        as_num(&operation.operands[0]),
                        as_num(&operation.operands[1]),
                        as_num(&operation.operands[2]),
                        as_num(&operation.operands[3]),
                        as_num(&operation.operands[4]),
                        as_num(&operation.operands[5]),
                    );
                    gs.ctm = m.then(&gs.ctm);
                    debug!("matrix {:?}", gs.ctm);
                }
                "TJ" => match operation.operands[0] {
                    Object::Array(ref array) => {
                        for e in array {
                            match e {
                                &Object::String(ref s, _) => {
                                    show_text(&mut gs, s, output)?;
                                }
                                &Object::Integer(i) => {
                                    let ts = &mut gs.ts;
                                    let w0 = 0.;
                                    let tj = i as f32;
                                    let ty = 0.;
                                    let tx =
                                        ts.horizontal_scaling * ((w0 - tj / 1000.) * ts.font_size);
                                    ts.tm = Transform2D::translation(tx, ty).then(&ts.tm);
                                    debug!("adjust text by: {} {:?}", i, ts.tm);
                                }
                                &Object::Real(i) => {
                                    let ts = &mut gs.ts;
                                    let w0 = 0.;
                                    let tj = i as f32;
                                    let ty = 0.;
                                    let tx =
                                        ts.horizontal_scaling * ((w0 - tj / 1000.) * ts.font_size);
                                    ts.tm = Transform2D::translation(tx, ty).then(&ts.tm);
                                    debug!("adjust text by: {} {:?}", i, ts.tm);
                                }
                                _ => {
                                    debug!("kind of {:?}", e);
                                }
                            }
                        }
                    }
                    _ => {}
                },
                "Tj" => match operation.operands[0] {
                    Object::String(ref s, _) => {
                        show_text(&mut gs, s, output)?;
                    }
                    _ => {
                        panic!("unexpected Tj operand {:?}", operation)
                    }
                },
                "Tc" => {
                    gs.ts.character_spacing = as_num(&operation.operands[0]);
                }
                "Tw" => {
                    gs.ts.word_spacing = as_num(&operation.operands[0]);
                }
                "Tz" => {
                    gs.ts.horizontal_scaling = as_num(&operation.operands[0]) / 100.;
                }
                "TL" => {
                    gs.ts.leading = as_num(&operation.operands[0]);
                }
                "Tf" => {
                    let fonts: &Dictionary = get(&doc, resources, b"Font");
                    let name = operation.operands[0].as_name().unwrap();
                    let font = font_table
                        .entry(name.to_owned())
                        .or_insert_with(|| make_font(doc, get::<&Dictionary>(doc, fonts, name)))
                        .clone();
                    gs.ts.font = Some(font);

                    gs.ts.font_size = as_num(&operation.operands[1]);
                    debug!(
                        "font {} size: {} {:?}",
                        pdf_to_utf8(name),
                        gs.ts.font_size,
                        operation
                    );
                }
                "Ts" => {
                    gs.ts.rise = as_num(&operation.operands[0]);
                }
                "Tm" => {
                    assert!(operation.operands.len() == 6);
                    tlm = Transform2D::new(
                        as_num(&operation.operands[0]),
                        as_num(&operation.operands[1]),
                        as_num(&operation.operands[2]),
                        as_num(&operation.operands[3]),
                        as_num(&operation.operands[4]),
                        as_num(&operation.operands[5]),
                    );
                    gs.ts.tm = tlm;
                    debug!("Tm: matrix {:?}", gs.ts.tm);
                    output.end_line()?;
                }
                "Td" => {
                    /* Move to the start of the next line, offset from the start of the current line by (tx , ty ).
                      tx and ty are numbers expressed in unscaled text space units.
                      More precisely, this operator performs the following assignments:
                    */
                    assert!(operation.operands.len() == 2);
                    let tx = as_num(&operation.operands[0]);
                    let ty = as_num(&operation.operands[1]);
                    debug!("translation: {} {}", tx, ty);

                    tlm = Transform2D::translation(tx, ty).then(&tlm);
                    gs.ts.tm = tlm;
                    debug!("Td matrix {:?}", gs.ts.tm);
                    output.end_line()?;
                }

                "TD" => {
                    /* Move to the start of the next line, offset from the start of the current line by (tx , ty ).
                      As a side effect, this operator sets the leading parameter in the text state.
                    */
                    assert!(operation.operands.len() == 2);
                    let tx = as_num(&operation.operands[0]);
                    let ty = as_num(&operation.operands[1]);
                    debug!("translation: {} {}", tx, ty);
                    gs.ts.leading = -ty;

                    tlm = Transform2D::translation(tx, ty).then(&tlm);
                    gs.ts.tm = tlm;
                    debug!("TD matrix {:?}", gs.ts.tm);
                    output.end_line()?;
                }

                "T*" | "'" | "\"" => {
                    // ' is T* followed by Tj. " also sets Tw and Tc, which
                    // remain part of the text state after showing the string.
                    let text = match (operation.operator.as_str(), operation.operands.as_slice()) {
                        ("T*", []) => None,
                        ("'", [text]) => Some(text.as_str()?),
                        ("\"", [word, character, text]) => {
                            gs.ts.word_spacing = word.as_float()?;
                            gs.ts.character_spacing = character.as_float()?;
                            Some(text.as_str()?)
                        }
                        _ => {
                            return Err(OutputError::Other(format!(
                                "Invalid {} operands",
                                operation.operator
                            )));
                        }
                    };
                    tlm = Transform2D::translation(0.0, -gs.ts.leading).then(&tlm);
                    gs.ts.tm = tlm;
                    output.end_line()?;
                    if let Some(text) = text {
                        show_text(&mut gs, text, output)?;
                    }
                }
                "q" => {
                    gs_stack.push(gs.clone());
                }
                "Q" => {
                    let s = gs_stack.pop();
                    if let Some(s) = s {
                        gs = s;
                    } else {
                        warn!("No state to pop");
                    }
                }
                "gs" => {
                    let ext_gstate: &Dictionary = get(doc, resources, b"ExtGState");
                    let name = operation.operands[0].as_name().unwrap();
                    let state: &Dictionary = get(doc, ext_gstate, name);
                    apply_state(doc, &mut gs, state);
                }
                "i" => {
                    debug!(
                        "unhandled graphics state flattness operator {:?}",
                        operation
                    );
                }
                "w" => {
                    gs.line_width = as_num(&operation.operands[0]);
                }
                "J" | "j" | "M" | "d" | "ri" | "m" | "l" | "c" | "v" | "y" | "h" | "re" | "s"
                | "f*" | "B" | "B*" | "b" | "S" | "F" | "f" | "W" | "w*" | "n" => {
                    // Path operations - ignored (no SVG/HTML output)
                }
                "BMC" | "BDC" => {
                    let replacement = if !output.has_actual_text() && operation.operator == "BDC" {
                        operation
                            .operands
                            .get(1)
                            .and_then(|props| actual_text(doc, resources, props))
                    } else {
                        None
                    };
                    mc_stack.push(replacement.is_some());
                    if let Some(text) = replacement {
                        output.begin_actual_text(text);
                    }
                }
                "EMC" => {
                    if mc_stack.pop() == Some(true) {
                        output.end_actual_text()?;
                    }
                }
                "Do" => {
                    let Some(Object::Name(name)) = operation.operands.first() else {
                        continue;
                    };
                    let Ok(form) = resources
                        .get_deref(b"XObject", doc)
                        .and_then(Object::as_dict)
                        .and_then(|objects| objects.get_deref(name, doc))
                        .and_then(Object::as_stream)
                    else {
                        continue;
                    };
                    if form
                        .dict
                        .get_deref(b"Subtype", doc)
                        .and_then(Object::as_name)
                        .ok()
                        != Some(b"Form")
                    {
                        continue;
                    }
                    // Stop recursive references, but allow the same form to be
                    // drawn repeatedly at different positions.
                    if self.forms.len() >= 64 || self.forms.iter().any(|f| std::ptr::eq(*f, form)) {
                        warn!("Skipping recursive or deeply nested form on page {page_num}");
                        continue;
                    }
                    let mut child = gs.clone();
                    if let Some(matrix) = form_matrix(doc, form) {
                        child.ctm = matrix.then(&gs.ctm);
                    }
                    let child_resources = form
                        .dict
                        .get_deref(b"Resources", doc)
                        .and_then(Object::as_dict)
                        .unwrap_or(resources);
                    self.forms.push(form);
                    self.process_stream(get_contents(form), child_resources, child, output)?;
                    self.forms.pop();
                }
                _ => {
                    debug!("unknown operation {:?}", operation);
                }
            }
        }
        // Do not leak an unterminated replacement into the parent stream or next page.
        if mc_stack.contains(&true) {
            output.end_actual_text()?;
        }
        Ok(())
    }
}
