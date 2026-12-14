#![cfg(feature = "render")]
#![forbid(unsafe_code)]

use lopdf::{Document, Stream, dictionary};
use pdf_strings::render_first_page;

fn two_pages(
    width: i32,
    height: i32,
    rotation: i32,
    content: &[u8],
    image: Option<Stream>,
) -> Vec<u8> {
    let mut doc = Document::new();
    let pages = doc.new_object_id();
    let mut resources = dictionary! {};
    if let Some(image) = image {
        resources.set("XObject", dictionary! { "Im" => doc.add_object(image) });
    }
    let contents = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let first = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => contents,
        "MediaBox" => vec![0.into(), 0.into(), width.into(), height.into()],
        "Rotate" => rotation, "Resources" => resources,
    });
    let second = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    });
    doc.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Count" => 2, "Kids" => vec![first.into(), second.into()],
        }
        .into(),
    );
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn renders_only_the_first_page_rotated_on_white() {
    let pdf = two_pages(400, 200, 90, b"1 0 0 rg 0 0 60 60 re f", None);
    let page = render_first_page(pdf).unwrap();
    assert_eq!(page.mime_type, "image/png");
    assert_eq!((page.width, page.height), (800, 1600));
    let image = image::load_from_memory_with_format(&page.bytes, image::ImageFormat::Png)
        .unwrap()
        .into_rgba8();
    assert_eq!(image.dimensions(), (800, 1600));
    assert_eq!(image.get_pixel(80, 80).0, [255, 0, 0, 255]);
    assert_eq!(image.get_pixel(400, 800).0, [255; 4]);
}

#[test]
fn square_scan_triggers_both_size_fallbacks() {
    // Deterministic noise keeps the PNG over 4 MiB even after the page is scaled down.
    let mut state = 1u32;
    let data = (0..1413 * 1413 * 3)
        .map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        })
        .collect();
    let scan = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1413, "Height" => 1413,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        data,
    );
    let pdf = two_pages(400, 400, 0, b"q 400 0 0 400 0 0 cm /Im Do Q", Some(scan));
    let page = render_first_page(pdf).unwrap();
    assert_eq!((page.width, page.height), (1413, 1413));
    assert_eq!(page.mime_type, "image/jpeg");
    assert!(page.bytes.len() <= 4 * 1024 * 1024);
    let image = image::load_from_memory_with_format(&page.bytes, image::ImageFormat::Jpeg).unwrap();
    assert_eq!((image.width(), image.height()), (page.width, page.height));
}

#[test]
fn rejects_invalid_input() {
    assert!(render_first_page(b"bad".as_slice()).is_err());
}
