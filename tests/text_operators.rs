use lopdf::{Document, Object, Stream, dictionary};
use pdf_strings::{OcrPolicy, PdfExtractor, TextOutput};

fn extract(ops: &[u8], setup: impl FnOnce(&mut Document, &mut lopdf::Dictionary)) -> TextOutput {
    let mut doc = Document::new();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
    });
    let mut resources = dictionary! { "Font" => dictionary! { "F1" => font } };
    setup(&mut doc, &mut resources);
    let pages = doc.new_object_id();
    let contents = doc.add_object(Stream::new(dictionary! {}, ops.to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => contents,
        "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
    });
    doc.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)],
        }
        .into(),
    );
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    PdfExtractor::builder()
        .ocr(OcrPolicy::Off)
        .build()
        .from_bytes(&bytes)
        .unwrap()
}

#[test]
fn actual_text_replaces_glyphs_once_and_preserves_advance_and_bounds() {
    let output = extract(
        br#"BT /F1 10 Tf 20 300 Td (2) Tj
          /Span << /ActualText <FEFF0034> >> BDC (X) Tj EMC
          /Span << /ActualText (1) >> BDC /Other BMC (Y) Tj EMC EMC
          (.) Tj /Span << /ActualText (00) >> BDC [(a) 0 (b)] TJ (c) Tj EMC
          (Z) Tj ET"#,
        |_, _| {},
    );
    assert_eq!(output.to_string(), "241.00Z\n");
    let span = &output.lines()[0][0];
    assert_eq!((span.bbox.l, span.bbox.r), (20., 68.));
    assert!(output.to_string_spans().contains("241.00Z"));
}

#[test]
fn named_actual_text_and_nested_replacements_keep_the_outer_value() {
    let output = extract(
        br#"BT /F1 10 Tf 20 300 Td /Span /Label BDC
          /Span << /ActualText (ignored) >> BDC (x) Tj EMC (y) Tj EMC
          /Span << /ActualText <EFBBBF6666> >> BDC (z) Tj EMC
          /Span << /ActualText () >> BDC (hide) Tj EMC ET"#,
        |doc, resources| {
            let text = doc.add_object(lopdf::text_string("ö"));
            let property = doc.add_object(dictionary! { "ActualText" => text });
            resources.set("Properties", dictionary! { "Label" => property });
        },
    );
    assert_eq!(output.to_string(), "öff\n");
    assert_eq!(output.lines()[0][0].bbox.r, 38.);
}

#[test]
fn nested_forms_apply_parent_and_local_transforms_without_leaking_state() {
    let output = extract(
        b"q 2 0 0 2 100 50 cm /Outer Do Q /Outer Do BT /F1 10 Tf 20 100 Td (P) Tj ET",
        |doc, resources| {
            let inner = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Form",
                    "BBox" => vec![0.into(),0.into(),50.into(),50.into()],
                    "Matrix" => vec![1.into(),0.into(),0.into(),1.into(),2.into(),5.into()],
                },
                b"BT /F1 10 Tf 5 10 Td (X) Tj ET".to_vec(),
            ));
            let outer = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Form",
                    "BBox" => vec![0.into(),0.into(),100.into(),100.into()],
                    "Matrix" => vec![1.into(),0.into(),0.into(),1.into(),7.into(),11.into()],
                },
                b"1 0 0 1 3 4 cm /Inner Do".to_vec(),
            ));
            resources.set(
                "XObject",
                dictionary! { "Outer" => outer, "Inner" => inner },
            );
        },
    );
    let spans: Vec<_> = output
        .source_lines()
        .iter()
        .flatten()
        .map(|s| (s.text.as_str(), s.bbox.l, s.bbox.b, s.font_size))
        .collect();
    assert_eq!(
        spans,
        [
            ("X", 134., 290., 20.),
            ("X", 17., 370., 10.),
            ("P", 20., 300., 10.)
        ]
    );
}

#[test]
fn image_pixels_are_never_interpreted_as_text_operators() {
    let output = extract(
        b"/Im Do BT /F1 10 Tf 20 300 Td (Text) Tj ET",
        |doc, resources| {
            let pixels = b"BT /F1 10 Tf (fake) Tj ET";
            let image = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => pixels.len() as i64, "Height" => 1,
                    "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                },
                pixels.to_vec(),
            ));
            resources.set("XObject", dictionary! { "Im" => image });
        },
    );
    assert_eq!(output.to_string(), "Text\n");
}

#[test]
fn font_sizes_include_text_and_graphics_scales() {
    let output = extract(
        b"0.5 0 0 0.5 0 0 cm BT /F1 10 Tf 1 0 0 1 40 600 Tm (A) Tj 1 0 0 2 46 600 Tm (B) Tj ET",
        |_, _| {},
    );
    let row = &output.lines()[0];
    assert_eq!(row.len(), 2);
    assert_eq!((row[0].font_size, row[1].font_size), (5., 10.));
    assert_eq!((row[0].bbox.t, row[1].bbox.t), (95., 90.));
    assert!(
        output
            .to_string_spans()
            .contains("font=5 x=(20, 23) \"A\" font=10 x=(23, 26) \"B\"")
    );
}

#[test]
fn quote_operators_move_to_next_line_and_persist_spacing() {
    let output = extract(
        br#"BT /F1 10 Tf 16 TL 20 300 Td (A) Tj (B) ' 4 1 (A B) " T* (C D) Tj ET"#,
        |_, _| {},
    );
    assert_eq!(output.to_string(), "A\nB\nA B\nC D\n");
    let bounds: Vec<_> = output
        .lines()
        .iter()
        .flatten()
        .map(|s| (s.bbox.l, s.bbox.r, s.bbox.b))
        .collect();
    assert_eq!(
        bounds,
        [
            (20., 26., 100.),
            (20., 26., 116.),
            (20., 44., 132.),
            (20., 44., 148.)
        ]
    );
}

#[test]
fn actual_text_recovers_type3_digits_mapped_to_nul() {
    let output = extract(
        br#"BT /Digits 10 Tf 20 300 Td
            /Span << /ActualText <FEFF0032> >> BDC <EF> Tj EMC
            /Span << /ActualText (4) >> BDC <EF> Tj EMC
            <EF> Tj ET"#,
        |doc, resources| {
            let cmap = doc.add_object(Stream::new(
                dictionary! {},
                b"1 beginbfchar\n<EF> <0000>\nendbfchar\n".to_vec(),
            ));
            let font = doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type3",
                "FirstChar" => 239, "LastChar" => 239, "Widths" => vec![600.into()],
                "ToUnicode" => cmap, "Encoding" => dictionary! {
                    "Differences" => vec![239.into(), Object::Name(b"g0".to_vec())]
                },
            });
            resources.set("Font", dictionary! { "Digits" => font });
        },
    );
    // The last glyph has no replacement. It must not invalidate an FFI string.
    assert_eq!(output.to_string(), "24\u{fffd}\n");
    assert!(std::ffi::CString::new(output.to_string_pretty()).is_ok());
}

#[test]
fn form_inherits_text_state_and_enclosing_actual_text() {
    let output = extract(
        b"BT /F1 10 Tf ET /Span << /ActualText (Paid) >> BDC /Label Do EMC",
        |doc, resources| {
            let form = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                },
                b"BT 15 40 Td /Span << /ActualText (inner) >> BDC (XXX) Tj EMC ET".to_vec(),
            ));
            resources.set("XObject", dictionary! { "Label" => form });
        },
    );
    assert_eq!(output.to_string(), "Paid\n");
    assert_eq!(output.lines()[0][0].bbox.r, 33.);
}
