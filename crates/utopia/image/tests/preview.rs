//! The reference preview paths: the sizes the PHP fixtures pin, and the
//! formats and errors the storage and avatar endpoints turn into responses.

use utopia_image::{Canvas, Error, Format, Gravity, Image, Limits, OutputFormat, Transform};

const RESOURCES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../packages/image/tests/resources");

fn resource(name: &str) -> Vec<u8> {
    std::fs::read(format!("{RESOURCES}/{name}")).unwrap()
}

fn decoded(data: &[u8]) -> (u32, u32) {
    let image = Image::new(data).unwrap();
    (image.width() as u32, image.height() as u32)
}

fn preview(source: &str, transform: Transform, format: OutputFormat) -> Vec<u8> {
    Canvas::decode(&resource(source), Limits::default())
        .unwrap()
        .apply(transform)
        .unwrap()
        .encode(format, None)
        .unwrap()
}

#[test]
fn every_input_format_reports_its_header_size_and_type() {
    for (name, width, height, format) in [
        ("resize/100x100.png", 100, 100, Format::Png),
        ("resize/100x100.webp", 100, 100, Format::Webp),
        ("disk-a/kitten-1.jpg", 1837, 1920, Format::Jpeg),
        ("disk-a/kitten-3.gif", 320, 320, Format::Gif),
    ] {
        let data = resource(name);
        assert_eq!(Format::detect(&data).unwrap(), format, "{name}");
        let canvas = Canvas::decode(&data, Limits::default()).unwrap();
        assert_eq!((canvas.width(), canvas.height()), (width, height), "{name}");
        assert_eq!(canvas.format(), Some(format), "{name}");
        assert_eq!(canvas.orientation(), 1, "{name}");
        assert_eq!(Canvas::source_dimensions(&data).unwrap(), (width, height), "{name}");
    }
}

#[test]
fn the_reference_crops_come_out_at_the_recorded_sizes() {
    // `packages/image/tests/resources/resize` holds what ImageMagick produced
    // for the PHP tests; a size mismatch is a visible crop/gravity regression.
    for (source, width, height, gravity, expected) in [
        ("disk-a/kitten-1.jpg", 50, 200, Gravity::TopLeft, (50, 200)),
        ("disk-a/kitten-3.gif", 100, 50, Gravity::Top, (100, 50)),
        ("disk-a/kitten-1.jpg", 50, 200, Gravity::TopRight, (50, 200)),
        ("disk-a/kitten-1.jpg", 50, 200, Gravity::BottomLeft, (50, 200)),
        ("disk-a/kitten-3.gif", 100, 50, Gravity::Bottom, (100, 50)),
        ("disk-a/kitten-1.jpg", 50, 200, Gravity::BottomRight, (50, 200)),
        ("disk-a/kitten-1.jpg", 150, 200, Gravity::Center, (150, 200)),
        ("disk-a/kitten-3.gif", 50, 100, Gravity::Left, (50, 100)),
        ("disk-a/kitten-1.jpg", 50, 200, Gravity::Right, (50, 200)),
        ("disk-a/kitten-1.jpg", 100, 400, Gravity::Center, (100, 400)),
        ("disk-a/kitten-1.jpg", 400, 100, Gravity::Center, (400, 100)),
    ] {
        let output = preview(source, Transform { width, height, gravity, ..Default::default() }, OutputFormat::Png);
        assert_eq!(decoded(&output), expected, "{source} {width}x{height} {gravity:?}");
    }
}

#[test]
fn the_reference_border_and_rotation_come_out_at_the_recorded_sizes() {
    // 1837x1920 plus a 5px border on each side.
    let bordered = preview(
        "disk-a/kitten-1.jpg",
        Transform { border: Some((5, "#ff0000".into())), ..Default::default() },
        OutputFormat::Png,
    );
    assert_eq!(decoded(&bordered), (1847, 1930));

    // ImageMagick's 45 degree best fit, as `resize/rotate_45.jpg` records it.
    let rotated = preview("disk-a/kitten-1.jpg", Transform { rotation: 45, ..Default::default() }, OutputFormat::Png);
    assert_eq!(decoded(&rotated), (2659, 2658));
}

#[test]
fn every_output_format_has_the_magic_its_content_type_promises() {
    let canvas = Canvas::decode(&resource("resize/100x100.png"), Limits::default()).unwrap();
    for (format, magic) in [
        (OutputFormat::Jpeg, b"\xFF\xD8\xFF".as_slice()),
        (OutputFormat::Png, b"\x89PNG".as_slice()),
        (OutputFormat::Gif, b"GIF89a".as_slice()),
    ] {
        let output = canvas.encode(format, Some(80)).unwrap();
        assert!(output.starts_with(magic), "{format:?}");
        assert_eq!(decoded(&output), (100, 100), "{format:?}");
    }
    let webp = canvas.encode(OutputFormat::Webp, Some(80)).unwrap();
    assert_eq!(&webp[..4], b"RIFF");
    assert_eq!(&webp[8..12], b"WEBP");
    assert_eq!(decoded(&webp), (100, 100));

    #[cfg(feature = "ravif")]
    {
        let avif = canvas.encode(OutputFormat::Avif, Some(80)).unwrap();
        assert_eq!(&avif[4..8], b"ftyp");
        assert!(avif[8..].windows(4).any(|brand| brand == b"avif"));
    }
}

#[test]
fn a_heic_preview_is_a_typed_unsupported_format_without_libheif() {
    let data = resource("resize/100x100.heic");
    assert_eq!(Format::detect(&data).unwrap(), Format::Heic);
    #[cfg(not(feature = "libheif"))]
    assert_eq!(
        Canvas::decode(&data, Limits::default()).unwrap_err(),
        Error::UnsupportedFormat("HEIC input is not available".into())
    );
    #[cfg(feature = "libheif")]
    assert_eq!(Canvas::decode(&data, Limits::default()).unwrap().width(), 100);
}

#[test]
fn a_preview_of_a_corrupt_or_vector_file_is_rejected_before_it_is_decoded() {
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1000000000\" height=\"1000000000\"/>";
    assert!(matches!(Canvas::decode(svg, Limits::default()), Err(Error::UnsupportedFormat(_))));
    assert!(matches!(Canvas::decode(b"%!PS-Adobe-3.0\nshowpage\n", Limits::default()), Err(Error::UnsupportedFormat(_))));

    let png = resource("resize/100x100.png");
    let canvas = Canvas::decode(&png[..200], Limits::default()).unwrap();
    assert!(matches!(canvas.encode(OutputFormat::Png, None), Err(Error::Corrupt(_))));
}

#[test]
fn a_canvas_is_immutable_and_encodes_the_same_bytes_twice() {
    let canvas = Canvas::decode(&resource("resize/100x100.png"), Limits::default()).unwrap();
    let square = canvas.apply(Transform { width: 50, height: 50, ..Default::default() }).unwrap();
    let first = square.encode(OutputFormat::Png, None).unwrap();
    let second = square.encode(OutputFormat::Png, None).unwrap();
    assert_eq!(first, second);
    assert_eq!(decoded(&first), (50, 50));
    assert_eq!((canvas.width(), canvas.height()), (100, 100), "the source is untouched");
    assert_eq!(decoded(&canvas.encode(OutputFormat::Png, None).unwrap()), (100, 100));
}

#[test]
fn limits_refuse_an_oversized_source_or_target() {
    let data = resource("resize/100x100.png");
    assert!(matches!(
        Canvas::decode(&data, Limits { width: 99, ..Limits::default() }),
        Err(Error::LimitExceeded)
    ));
    assert!(matches!(
        Canvas::decode(&data, Limits { memory: 39_999, ..Limits::default() }),
        Err(Error::LimitExceeded)
    ));
    let canvas = Canvas::decode(&data, Limits::default()).unwrap();
    assert!(matches!(
        canvas.apply(Transform { width: 16_001, ..Default::default() }),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(Canvas::source_dimensions(&data).unwrap(), (100, 100));
}