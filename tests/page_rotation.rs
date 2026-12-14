use lopdf::{Document, Object, Stream, dictionary};
use pdf_strings::{OcrPolicy, PdfExtractor};

#[test]
fn page_rotation_is_applied_before_grouping_glyphs() {
    // All pages display the same two lines at the same positions, despite
    // different page rotations and an offset, non-square MediaBox.
    let mut doc = Document::new();
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
    });
    let mut kids = Vec::new();
    for (rotation, matrix) in [
        (None, "0 1 -1 0 50 40"), // inherit 90 degrees
        (Some(0), "1 0 0 1 30 180"),
        (Some(180), "-1 0 0 -1 290 60"),
        (Some(270), "0 -1 1 0 270 200"),
        (Some(-90), "0 -1 1 0 270 200"),
        (Some(450), "0 1 -1 0 50 40"),
        (Some(45), "1 0 0 1 30 180"), // invalid rotation
    ] {
        let ops = format!("BT /F1 12 Tf {matrix} Tm (Invoice) Tj 0 -20 Td (Paid) Tj ET");
        let contents = doc.add_object(Stream::new(dictionary! {}, ops.into_bytes()));
        let mut page = dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => contents,
        };
        if let Some(degrees) = rotation {
            page.set("Rotate", degrees);
        }
        kids.push(Object::Reference(doc.add_object(page)));
    }
    let inherited = doc.add_object(90);
    let count = kids.len() as u32;
    doc.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => count, "Rotate" => inherited,
            "MediaBox" => vec![10.into(), 20.into(), 310.into(), 220.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        }
        .into(),
    );
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let result = PdfExtractor::builder()
        .ocr(OcrPolicy::Off)
        .build()
        .from_bytes(&bytes)
        .unwrap();
    assert_eq!(result.page_count(), count);
    for (num, page) in result.pages() {
        let pretty = page.to_string_pretty();
        let words: Vec<_> = pretty.split_whitespace().collect();
        assert_eq!(words, ["Invoice", "Paid"], "page {num}");
        let spans: Vec<_> = page.lines().iter().flatten().collect();
        assert_eq!(spans.len(), 2, "page {num}");
        for (span, baseline) in spans.iter().zip([40., 60.]) {
            assert_eq!(span.bbox.l, 20., "page {num}");
            assert_eq!(span.bbox.t, baseline - 12., "page {num}");
            assert_eq!(span.bbox.b, baseline, "page {num}");
        }
    }
}
