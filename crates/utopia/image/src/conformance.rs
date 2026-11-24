//! Conformance tests for the pieces storage previews and avatars rely on.
//!
//! The reference fixtures under `packages/image/tests/resources` are the
//! pictures ImageMagick produced for the PHP library's tests, so their sizes
//! and (for synthetic sources) exact pixels pin the behaviour the Worker needs.

use image::{ExtendedColorType, ImageEncoder, Rgba, RgbaImage};

use crate::{Canvas, Drawing, Error, FocalPoint, Format, Gravity, Image, Limits, OutputFormat, Transform};

const RESOURCES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../packages/image/tests/resources");
const FONT: &[u8] = include_bytes!("../../../../app/assets/fonts/inter-v8-latin-regular.ttf");

fn resource(name: &str) -> Vec<u8> {
    std::fs::read(format!("{RESOURCES}/{name}")).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// A PNG of `pixels`.
fn png(pixels: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(pixels.as_raw(), pixels.width(), pixels.height(), ExtendedColorType::Rgba8)
        .expect("PNG encode");
    out
}

fn png_of(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut pixels = RgbaImage::new(width, height);
    for (x, y, out) in pixels.enumerate_pixels_mut() {
        *out = Rgba(pixel(x, y));
    }
    png(&pixels)
}

fn canvas(pixels: &RgbaImage) -> Canvas {
    Canvas::decode(&png(pixels), Limits::default()).expect("a PNG canvas")
}

/// Two 4x4 frames, red then blue, 30 hundredths of a second each.
fn animated_gif() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, 4, 4, &[]).expect("GIF encoder");
        for colour in [[255u8, 0, 0, 255], [0, 0, 255, 255]] {
            let mut rgba: Vec<u8> = colour.iter().copied().cycle().take(4 * 4 * 4).collect();
            let mut frame = gif::Frame::from_rgba_speed(4, 4, &mut rgba, 10);
            frame.delay = 30;
            encoder.write_frame(&frame).expect("GIF frame");
        }
    }
    out
}

/// The pixels of the first frame of `data`.
fn pixels(data: &[u8]) -> RgbaImage {
    Image::new(data).expect("an image").test_frame(0).clone()
}

fn png_pixels(canvas: &Canvas) -> RgbaImage {
    pixels(&canvas.encode(OutputFormat::Png, None).expect("PNG output"))
}

/// The red, green and blue thirds of a horizontal 6x2 image.
fn horizontal_strip() -> RgbaImage {
    RgbaImage::from_fn(6, 2, |x, _| match x {
        0 | 1 => Rgba([255, 0, 0, 255]),
        2 | 3 => Rgba([0, 128, 0, 255]),
        _ => Rgba([0, 0, 255, 255]),
    })
}

/// The red, green and blue thirds of a vertical 2x6 image.
fn vertical_strip() -> RgbaImage {
    RgbaImage::from_fn(2, 6, |_, y| match y {
        0 | 1 => Rgba([255, 0, 0, 255]),
        2 | 3 => Rgba([0, 128, 0, 255]),
        _ => Rgba([0, 0, 255, 255]),
    })
}

fn dominant([red, green, blue, _]: [u8; 4]) -> char {
    if red > green && red > blue {
        'r'
    } else if green > red && green > blue {
        'g'
    } else {
        'b'
    }
}

#[test]
fn the_format_matrix_matches_the_reference_headers() {
    let cases = [
        ("resize/100x100.png", 100, 100, Format::Png),
        ("disk-a/kitten-1.jpg", 1837, 1920, Format::Jpeg),
        ("disk-a/kitten-3.gif", 320, 320, Format::Gif),
        ("resize/100x100.webp", 100, 100, Format::Webp),
    ];
    for (name, width, height, format) in cases {
        let data = resource(name);
        assert_eq!(Format::detect(&data), Ok(format), "{name}");
        let canvas = Canvas::decode(&data, Limits::default()).unwrap();
        assert_eq!((canvas.width(), canvas.height()), (width, height), "{name}");
        assert_eq!(canvas.format(), Some(format), "{name}");
        assert_eq!(canvas.orientation(), 1, "{name}");
    }
    assert_eq!(Image::new(&resource("resize/100x100.png")).unwrap().frames(), 1);
    assert_eq!(Image::new(&resource("resize/100x100.webp")).unwrap().frames(), 1);

    // HEIC is recognised from its signature even in a build with no decoder.
    let heic = resource("resize/100x100.heic");
    assert_eq!(Format::detect(&heic), Ok(Format::Heic));
    #[cfg(feature = "libheif")]
    {
        let canvas = Canvas::decode(&heic, Limits::default()).unwrap();
        assert_eq!((canvas.width(), canvas.height()), (100, 100));
    }
    #[cfg(not(feature = "libheif"))]
    assert_eq!(
        Canvas::decode(&heic, Limits::default()).unwrap_err().to_string(),
        "HEIC input is not available"
    );

    // AVIF is an output-only format without libheif; the error is typed.
    #[cfg(not(feature = "libheif"))]
    assert_eq!(
        Canvas::decode(b"\0\0\0\x1cftypavif\0\0\0\0avifmif1", Limits::default())
            .unwrap_err()
            .to_string(),
        "AVIF input is not available"
    );
}

#[test]
fn cropping_keeps_the_gravity_the_reference_keeps() {
    let horizontal = canvas(&horizontal_strip());
    let vertical = canvas(&vertical_strip());
    for gravity in Gravity::ALL {
        use Gravity::*;
        let (source, expected) = match gravity {
            TopLeft | Left | BottomLeft => (&horizontal, 'r'),
            Top | Center | Bottom => (&horizontal, 'g'),
            TopRight | Right | BottomRight => (&horizontal, 'b'),
        };
        let output = source
            .apply(Transform { width: 2, height: 2, gravity, ..Default::default() })
            .expect("crop")
            .encode(OutputFormat::Png, None)
            .expect("PNG");
        assert_eq!(dominant(png_pixels(&Canvas::decode(&output, Limits::default()).unwrap()).get_pixel(1, 1).0), expected, "horizontal {gravity:?}");

        let (source, expected) = match gravity {
            TopLeft | Top | TopRight => (&vertical, 'r'),
            Left | Center | Right => (&vertical, 'g'),
            BottomLeft | Bottom | BottomRight => (&vertical, 'b'),
        };
        let output = source
            .apply(Transform { width: 2, height: 2, gravity, ..Default::default() })
            .expect("crop")
            .encode(OutputFormat::Png, None)
            .expect("PNG");
        assert_eq!(dominant(png_pixels(&Canvas::decode(&output, Limits::default()).unwrap()).get_pixel(1, 1).0), expected, "vertical {gravity:?}");
    }
}

#[test]
fn a_focal_point_overrides_the_gravity() {
    let source = canvas(&horizontal_strip());
    let output = source
        .apply(Transform {
            width: 2,
            height: 2,
            focus: Some(FocalPoint::new(0.75, 0.5).unwrap()),
            ..Default::default()
        })
        .expect("crop")
        .encode(OutputFormat::Png, None)
        .expect("PNG");
    let pixel = png_pixels(&Canvas::decode(&output, Limits::default()).unwrap()).get_pixel(1, 1).0;
    assert_eq!(dominant(pixel), 'b', "{pixel:?}");
}

#[test]
fn a_derived_side_never_collapses_to_zero() {
    let cases = [
        (6, 2, 1, 0, Gravity::TopLeft, (1, 1)),
        (6, 2, 1, 0, Gravity::Center, (1, 1)),
        (6, 2, 0, 1, Gravity::BottomRight, (3, 1)),
        (2, 6, 0, 1, Gravity::TopLeft, (1, 1)),
        (2, 6, 0, 1, Gravity::Center, (1, 1)),
        (2, 6, 1, 0, Gravity::Right, (1, 3)),
    ];
    for (width, height, target_width, target_height, gravity, expected) in cases {
        let source = canvas(&RgbaImage::from_pixel(width, height, Rgba([255, 0, 0, 255])));
        let output = source
            .apply(Transform { width: target_width, height: target_height, gravity, ..Default::default() })
            .expect("crop")
            .encode(OutputFormat::Png, None)
            .expect("PNG");
        let image = Image::new(&output).unwrap();
        assert_eq!((image.width() as u32, image.height() as u32), expected, "{width}x{height} to {target_width}x{target_height} {gravity:?}");
    }
}

#[test]
fn borders_grow_the_frame_and_keep_the_requested_colour() {
    let source = Canvas::blank(2, 2, "#ff0000", Limits::default()).unwrap();
    let output = source
        .apply(Transform { border: Some((1, "#0000ff".into())), ..Default::default() })
        .expect("border")
        .encode(OutputFormat::Png, None)
        .expect("PNG");
    let pixels = pixels(&output);
    assert_eq!(pixels.dimensions(), (4, 4));
    assert_eq!(pixels.get_pixel(0, 0).0, [0, 0, 255, 255]);
    assert_eq!(pixels.get_pixel(1, 1).0, [255, 0, 0, 255]);
    assert_eq!(pixels.get_pixel(3, 3).0, [0, 0, 255, 255]);
}

#[test]
fn opacity_sets_the_alpha_quantum_the_reference_sets() {
    // ImageMagick's evaluate alpha is a quantum division; the values the PHP
    // fixtures show are 128 at 0.5 and 51 at 0.2.
    for (opacity, expected) in [(0.5, 128), (0.2, 51), (0.0, 0), (1.0, 255)] {
        let source = Canvas::blank(4, 4, "#ff0000", Limits::default()).unwrap();
        let output = source
            .apply(Transform { opacity, ..Default::default() })
            .expect("opacity")
            .encode(OutputFormat::Png, None)
            .expect("PNG");
        let pixels = pixels(&output);
        assert_eq!(pixels.get_pixel(1, 1).0[3], expected, "opacity {opacity}");
        assert_eq!(pixels.get_pixel(1, 1).0[..3], [255, 0, 0], "opacity {opacity} keeps the colour");
    }
}

#[test]
fn rounded_corners_are_transparent_with_alpha_and_black_without() {
    let alpha = canvas(&RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 255])));
    let output = alpha
        .apply(Transform { radius: 3, ..Default::default() })
        .expect("radius")
        .encode(OutputFormat::Png, None)
        .expect("PNG");
    let rgba = pixels(&output);
    assert_eq!(rgba.dimensions(), (8, 8));
    assert_eq!(rgba.get_pixel(0, 0).0[3], 0);
    assert_eq!(rgba.get_pixel(7, 7).0[3], 0);
    assert_eq!(rgba.get_pixel(4, 4).0, [255, 0, 0, 255]);

    // A source without an alpha channel turns its corners black instead, as
    // ImageMagick's DSTIN composite does with no alpha to cut.
    let mut rgb = Vec::new();
    let raw = vec![255u8; 8 * 8 * 3];
    image::codecs::png::PngEncoder::new(&mut rgb)
        .write_image(&raw, 8, 8, ExtendedColorType::Rgb8)
        .unwrap();
    let no_alpha = Canvas::decode(&rgb, Limits::default()).unwrap();
    let output = no_alpha
        .apply(Transform { radius: 3, ..Default::default() })
        .expect("radius")
        .encode(OutputFormat::Png, None)
        .expect("PNG");
    let pixels = pixels(&output);
    assert_eq!(pixels.get_pixel(0, 0).0, [0, 0, 0, 255]);
    assert_eq!(pixels.get_pixel(4, 4).0, [255, 255, 255, 255]);
}

#[test]
fn a_zero_radius_is_a_plain_rectangle() {
    let source = Canvas::blank(8, 8, "#ff0000", Limits::default()).unwrap();
    let unchanged = source.encode(OutputFormat::Png, None).unwrap();
    let zero = source
        .apply(Transform { radius: 0, ..Default::default() })
        .unwrap()
        .encode(OutputFormat::Png, None)
        .unwrap();
    assert_eq!(zero, unchanged);

    // The direct operation agrees, which a `roundRectangle(..., 0, 0)` is.
    let mut image = Image::new(&unchanged).unwrap();
    image.set_border_radius(0).unwrap();
    let output = image.output(OutputFormat::Png, -1).unwrap();
    assert_eq!(pixels(&output).get_pixel(0, 0).0, [255, 0, 0, 255]);
}

#[test]
fn quarter_turns_map_pixels_exactly() {
    // A 3x2 image with one colour a pixel, so a wrong mapping cannot hide.
    let colours = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [0, 255, 255, 255],
        [255, 0, 255, 255],
    ];
    let source = RgbaImage::from_fn(3, 2, |x, y| Rgba(colours[(y * 3 + x) as usize]));
    let data = png(&source);
    // A = 0, B = 1, C = 2 / D = 3, E = 4, F = 5.
    let expected: [(i64, u32, u32, [usize; 6]); 3] = [
        (90, 2, 3, [3, 0, 4, 1, 5, 2]),
        (180, 3, 2, [5, 4, 3, 2, 1, 0]),
        (270, 2, 3, [2, 5, 1, 4, 0, 3]),
    ];
    for (rotation, width, height, order) in expected {
        let mut image = Image::new(&data).unwrap();
        image.set_rotation(rotation).unwrap();
        let pixels = image.test_current_pixels();
        assert_eq!(pixels.dimensions(), (width, height), "rotation {rotation}");
        for (index, colour) in order.into_iter().enumerate() {
            let (x, y) = (index as u32 % width, index as u32 / width);
            assert_eq!(pixels.get_pixel(x, y).0, colours[colour], "rotation {rotation} at {x},{y}");
        }
    }
}

/// A 20x10 JPEG, red on the left and blue on the right, tagged with `orientation`.
fn jpeg_with_orientation(orientation: u16) -> Vec<u8> {
    let pixels = RgbaImage::from_fn(20, 10, |x, _| {
        if x < 10 { Rgba([255, 0, 0, 255]) } else { Rgba([0, 0, 255, 255]) }
    });
    let rgb: Vec<u8> = pixels.pixels().flat_map(|pixel| pixel.0[..3].to_vec()).collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100)
        .write_image(&rgb, 20, 10, ExtendedColorType::Rgb8)
        .unwrap();

    let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend_from_slice(&orientation.to_le_bytes());
    exif.extend_from_slice(b"\0\0\0\0\0\0");
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    segment.extend_from_slice(&exif);

    let mut tagged = jpeg[..2].to_vec();
    tagged.extend_from_slice(&segment);
    tagged.extend_from_slice(&jpeg[2..]);
    tagged
}

#[test]
fn exif_orientation_is_applied_once_and_never_written_back() {
    // 6 and 8 are quarter turns; 3 is a half turn; 2 is a mirror, ignored.
    for (orientation, expected, top_colour, bottom_colour) in [
        (1, (20, 10), 'r', 'r'),
        (3, (20, 10), 'b', 'b'),
        (6, (10, 20), 'r', 'b'),
        (8, (10, 20), 'b', 'r'),
        (2, (20, 10), 'r', 'r'),
    ] {
        let data = jpeg_with_orientation(orientation);
        let canvas = Canvas::decode(&data, Limits::default()).unwrap();
        assert_eq!((canvas.width(), canvas.height()), (20, 10), "orientation {orientation}");
        assert_eq!(canvas.orientation(), u32::from(orientation));

        let output = canvas.encode(OutputFormat::Png, None).expect("PNG");
        let image = Image::new(&output).unwrap();
        assert_eq!((image.width() as u32, image.height() as u32), expected, "orientation {orientation}");
        assert_eq!(Image::new(&output).unwrap().orientation(), 1, "orientation {orientation} is not written");
        let pixels = image.test_frame(0);
        let sample = pixels.width() / 2 - 2;
        let top = pixels.get_pixel(sample, 2).0;
        let bottom = pixels.get_pixel(sample, pixels.height() - 3).0;
        assert_eq!(dominant(top), top_colour, "orientation {orientation}: {top:?}");
        assert_eq!(dominant(bottom), bottom_colour, "orientation {orientation}: {bottom:?}");

        // Encoding again applies nothing: the tag is gone and the pixels stay put.
        let again = canvas.encode(OutputFormat::Png, None).expect("PNG again");
        assert_eq!(again, output, "orientation {orientation} is deterministic");
    }
}

#[test]
fn a_jpeg_keeps_its_own_quality_when_none_is_asked_for() {
    let source = Canvas::blank(32, 32, "#336699", Limits::default()).unwrap();
    let jpeg = source.encode(OutputFormat::Jpeg, Some(80)).expect("JPEG");
    let canvas = Canvas::decode(&jpeg, Limits::default()).unwrap();
    let again = canvas.encode(OutputFormat::Jpeg, None).expect("JPEG");
    let quality = crate::jpeg_source::quality(&again).expect("a quality");
    assert!((70..=90).contains(&quality), "kept quality {quality}");
    assert!(canvas.encode(OutputFormat::Jpeg, Some(30)).expect("JPEG").len() < again.len());
}

#[test]
fn png_quality_is_the_fixed_reference_level_and_webp_is_lossless() {
    let source = Canvas::decode(
        &png_of(8, 8, |x, y| [x as u8 * 20, y as u8 * 20, 100, 255]),
        Limits::default(),
    )
    .unwrap();
    // ImageMagick's PNG coder reads its level from the wand, so a quality
    // passed per image changes nothing.
    assert_eq!(
        source.encode(OutputFormat::Png, Some(10)).unwrap(),
        source.encode(OutputFormat::Png, Some(90)).unwrap()
    );
    #[cfg(not(feature = "libwebp"))]
    {
        let webp = source.encode(OutputFormat::Webp, Some(10)).unwrap();
        assert_eq!(webp, source.encode(OutputFormat::Webp, Some(90)).unwrap());
        assert_eq!(&webp[8..12], b"WEBP");
        assert_eq!(&webp[12..16], b"VP8L", "no lossy VP8 encoder without libwebp");
    }
}

#[test]
fn avif_is_written_by_the_pure_rust_encoder() {
    #[cfg(feature = "ravif")]
    {
        let source = Canvas::blank(8, 8, "#336699", Limits::default()).unwrap();
        let avif = source.encode(OutputFormat::Avif, Some(50)).expect("AVIF");
        assert_eq!(&avif[4..8], b"ftyp");
        assert!(avif[8..].windows(4).any(|brand| brand == b"avif"));
    }
    #[cfg(not(feature = "ravif"))]
    assert_eq!(
        Canvas::blank(8, 8, "#336699", Limits::default())
            .unwrap()
            .encode(OutputFormat::Avif, Some(50))
            .unwrap_err()
            .to_string(),
        "AVIF output is not available"
    );
}

#[test]
fn heic_output_is_a_typed_unsupported_format() {
    #[cfg(not(feature = "libheif"))]
    assert_eq!(
        Canvas::blank(8, 8, "#336699", Limits::default())
            .unwrap()
            .encode(OutputFormat::Heic, None)
            .unwrap_err()
            .to_string(),
        "HEIC output is not available"
    );
    #[cfg(feature = "libheif")]
    {
        // The system's libheif may have no HEVC encoder; both are a typed result.
        let result = Canvas::blank(8, 8, "#336699", Limits::default()).unwrap().encode(OutputFormat::Heic, None);
        assert!(result.is_ok() || matches!(result, Err(Error::UnsupportedFormat(_))));
    }
}

#[test]
fn svg_is_rejected_from_its_signature_without_parsing_it() {
    // An SVG is never rasterised: no XML parser is involved, so an external
    // entity or a huge canvas in the document has nothing to reach.
    let svg = br#"<?xml version="1.0"?>
<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<svg xmlns="http://www.w3.org/2000/svg" width="1000000000" height="1000000000">
  <text>&xxe;</text>
</svg>"#;
    assert_eq!(Format::detect(svg).unwrap_err().to_string(), "Unsupported image format");
    assert_eq!(
        Canvas::decode(svg, Limits::default()).unwrap_err().to_string(),
        "Unsupported image format"
    );
    for data in [
        b"P3\n1 1\n255\n255 0 0\n".as_slice(),
        b"%PDF-1.7\n".as_slice(),
        b"# ImageMagick pixel enumeration: 1,1,255,srgb\n0,0: (255,0,0)  #FF0000  red\n",
        b"",
        b"not an image",
    ] {
        assert!(matches!(Canvas::decode(data, Limits::default()), Err(Error::UnsupportedFormat(_))));
    }
}

#[test]
fn corrupt_headers_and_pixel_data_are_typed() {
    let png = resource("resize/100x100.png");
    // The header is whole, so the size is known and the damage only shows when
    // the pixels are decoded.
    let canvas = Canvas::decode(&png[..200], Limits::default()).expect("a readable header");
    assert_eq!((canvas.width(), canvas.height()), (100, 100));
    assert!(matches!(canvas.encode(OutputFormat::Png, None), Err(Error::Corrupt(_))));

    let mut bad_header = b"\x89PNG\r\n\x1a\n".to_vec();
    bad_header.extend_from_slice(b"garbage");
    assert!(matches!(Canvas::decode(&bad_header, Limits::default()), Err(Error::Corrupt(_))));

    let mut jpeg = resource("disk-a/kitten-1.jpg");
    jpeg.truncate(900);
    let canvas = Canvas::decode(&jpeg, Limits::default()).expect("a readable JPEG header");
    assert!(matches!(canvas.encode(OutputFormat::Png, None), Err(Error::Corrupt(_))));
    jpeg.truncate(2);
    assert!(matches!(Canvas::decode(&jpeg, Limits::default()), Err(Error::Corrupt(_))));
}

#[test]
fn limits_bound_the_header_the_target_and_the_blank_canvas() {
    let png = png_of(100, 100, |_, _| [255, 0, 0, 255]);
    assert!(matches!(
        Canvas::decode(&png, Limits { width: 99, ..Limits::default() }),
        Err(Error::LimitExceeded)
    ));
    assert!(matches!(
        Canvas::decode(&png, Limits { memory: 39_999, ..Limits::default() }),
        Err(Error::LimitExceeded)
    ));
    // The source's dimensions are readable for the error message even when the
    // canvas refuses them.
    assert_eq!(Canvas::source_dimensions(&png).unwrap(), (100, 100));

    let canvas = Canvas::decode(&png, Limits::default()).unwrap();
    assert!(matches!(
        canvas.apply(Transform { width: 16_001, ..Default::default() }),
        Err(Error::LimitExceeded)
    ));
    assert!(matches!(Canvas::blank(16_001, 1, "#ffffff", Limits::default()), Err(Error::LimitExceeded)));
}

#[test]
fn quality_and_opacity_are_validated_before_any_work() {
    let canvas = Canvas::blank(4, 4, "#ffffff", Limits::default()).unwrap();
    assert_eq!(
        canvas.encode(OutputFormat::Jpeg, Some(101)).unwrap_err().to_string(),
        "Quality must be between 0 and 100"
    );
    assert_eq!(
        canvas.apply(Transform { opacity: 1.5, ..Default::default() }).unwrap_err().to_string(),
        "Opacity must be between 0 and 1"
    );
    assert_eq!(
        canvas.apply(Transform { opacity: f64::NAN, ..Default::default() }).unwrap_err().to_string(),
        "Opacity must be between 0 and 1"
    );
}

#[test]
fn a_hostile_path_is_refused_instead_of_panicking() {
    let canvas = Canvas::blank(8, 8, "#ffffff", Limits::default()).unwrap();
    let path = |data: &str, x: f64, y: f64, scale: f64| Drawing::Path {
        data: data.to_owned(),
        color: "#000000".into(),
        x,
        y,
        scale,
    };
    for drawing in [
        path("M0 0h4v4h-4Z", f64::NAN, 0.0, 1.0),
        path("M0 0h4v4h-4Z", 0.0, 0.0, f64::NAN),
        path("M0 0h4v4h-4Z", 0.0, 0.0, f64::INFINITY),
        path("M0 0h4v4h-4Z", 0.0, 0.0, 0.0),
    ] {
        assert_eq!(
            canvas.draw(drawing).unwrap_err().to_string(),
            "Scale must be positive, and the offset finite"
        );
    }
    // A finite but enormous path has a mask no limit allows; it fails rather
    // than overflows zeno's buffer size.
    let huge = canvas
        .draw(path("M0 0H1000000000V1000000000H0Z", 0.0, 0.0, 1.0))
        .expect("valid path data");
    assert!(matches!(huge.encode(OutputFormat::Png, None), Err(Error::LimitExceeded)));

    // Empty path data is valid and draws nothing.
    let empty = canvas.draw(path("", 0.0, 0.0, 1.0)).expect("empty path");
    assert_eq!(empty.encode(OutputFormat::Png, None).unwrap(), canvas.encode(OutputFormat::Png, None).unwrap());
}

#[test]
fn a_path_is_scaled_and_moved_before_it_is_clipped() {
    // QR codes are a square a module, scaled up, so exact module centres pin
    // both the scale and the origin of the path transform.
    let canvas = Canvas::blank(16, 16, "#ffffff", Limits::default()).unwrap();
    let drawn = canvas
        .draw(Drawing::Path {
            data: "M1 1h1v1h-1Z M3 1h1v1h-1Z".into(),
            color: "#000000".into(),
            x: 0.0,
            y: 0.0,
            scale: 4.0,
        })
        .expect("path")
        .encode(OutputFormat::Png, None)
        .expect("PNG");
    let pixels = pixels(&drawn);
    assert_eq!(pixels.get_pixel(5, 5).0, [0, 0, 0, 255]);
    assert_eq!(pixels.get_pixel(9, 5).0, [255, 255, 255, 255]);
    assert_eq!(pixels.get_pixel(13, 5).0, [0, 0, 0, 255]);
    assert_eq!(pixels.get_pixel(5, 9).0, [255, 255, 255, 255]);
}

#[test]
fn initials_are_drawn_centred_without_kerning() {
    let blank = Canvas::blank(64, 64, "#ffffff", Limits::default()).unwrap();
    let drawn = blank
        .draw(Drawing::Text {
            text: "II".into(),
            font: FONT.into(),
            size: 32.0,
            color: "#000000".into(),
            x: 32.0,
            y: 40.0,
        })
        .expect("text")
        .encode(OutputFormat::Png, None)
        .expect("PNG");
    let pixels = pixels(&drawn);
    let dark: Vec<(u32, u32)> = pixels
        .enumerate_pixels()
        .filter(|(_, _, pixel)| pixel.0[..3].iter().all(|channel| *channel < 128))
        .map(|(x, y, _)| (x, y))
        .collect();
    assert!(dark.len() > 30, "the glyphs were drawn: {} pixels", dark.len());
    let (left, right) = (dark.iter().map(|p| p.0).min().unwrap(), dark.iter().map(|p| p.0).max().unwrap());
    assert!((i64::from(left) + i64::from(right) - 64).abs() <= 2, "{left}..{right} is not centred");
    assert!(dark.iter().all(|p| p.1 <= 40), "nothing of a capital is below the baseline");

    // A missing glyph takes no space; the font must still be usable.
    let missing = blank
        .draw(Drawing::Text {
            text: "山".into(),
            font: FONT.into(),
            size: 32.0,
            color: "#000000".into(),
            x: 32.0,
            y: 40.0,
        })
        .expect("text")
        .encode(OutputFormat::Png, None)
        .expect("PNG");
    assert_eq!(missing, blank.encode(OutputFormat::Png, None).unwrap());
}

#[test]
fn an_animated_gif_is_written_in_the_requested_format() {
    let data = animated_gif();
    let canvas = Canvas::decode(&data, Limits::default()).unwrap();
    assert_eq!(Image::new(&data).unwrap().frames(), 2);
    let cropped = canvas.apply(Transform { width: 2, height: 2, ..Default::default() }).expect("crop");
    for (format, content_type) in [
        (OutputFormat::Png, "PNG"),
        (OutputFormat::Jpeg, "JPEG"),
        (OutputFormat::Webp, "WebP"),
        (OutputFormat::Gif, "GIF"),
    ] {
        let output = cropped.encode(format, Some(80)).unwrap_or_else(|error| panic!("{content_type}: {error}"));
        let found = match content_type {
            "PNG" => output.starts_with(b"\x89PNG"),
            "JPEG" => output.starts_with(b"\xFF\xD8\xFF"),
            "WebP" => &output[8..12] == b"WEBP",
            _ => output.starts_with(b"GIF89a"),
        };
        assert!(found, "{content_type} output is not {content_type}: {:?}", &output[..12]);
        let image = Image::new(&output).unwrap_or_else(|error| panic!("{content_type}: {error}"));
        assert_eq!((image.width(), image.height()), (2, 2), "{content_type}");
        if matches!(format, OutputFormat::Gif | OutputFormat::Webp) {
            assert_eq!(image.frames(), 2, "{content_type} keeps both frames");
            assert_eq!(image.test_delay(0), 30, "{content_type} keeps the delay");
        }
    }
}

#[test]
fn an_animated_webp_is_coalesced_before_it_is_cropped() {
    let data = resource("disk-a/anim-delta.webp");
    let output = Canvas::decode(&data, Limits::default())
        .unwrap()
        .apply(Transform { width: 32, height: 32, ..Default::default() })
        .unwrap()
        .encode(OutputFormat::Webp, Some(100))
        .unwrap();
    let image = Image::new(&output).unwrap();
    assert!(image.frames() > 1, "the animation survives");
    for index in 0..image.frames() {
        assert_eq!(image.test_frame(index).dimensions(), (32, 32));
    }
    // Frame 0 has a red square near the top-left; a delta frame decoded
    // without coalescing would blend it with later frames here.
    let first = image.test_frame(0).get_pixel(8, 8).0;
    assert!(first[0] > 200 && first[1] < 100 && first[2] < 100, "first frame {first:?}");
    let second = image.test_frame(1).get_pixel(8, 8).0;
    assert!(second[0] < 100 && second[1] > 180, "second frame {second:?}");
}

#[test]
fn a_saved_animation_takes_its_format_from_the_extension() {
    let data = animated_gif();
    let mut image = Image::new(&data).unwrap();
    image.crop(2, 2, Gravity::Center, None).unwrap();
    assert_eq!(image.test_current(), image.frames() - 1, "a crop leaves the last frame current");
    let directory = std::env::temp_dir().join(format!("utopia-image-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();

    // WebP adjoins, so the requested name holds the whole animation.
    let webp = directory.join("preview.webp");
    image.save(&webp, OutputFormat::Webp, 80).unwrap();
    let saved = std::fs::read(&webp).unwrap();
    assert_eq!(&saved[8..12], b"WEBP", "saved as WebP");

    // PNG does not: ImageMagick numbers the frames, and the requested name is
    // not written.
    let png = directory.join("preview.png");
    image.save(&png, OutputFormat::Png, 80).unwrap();
    assert!(!png.exists(), "a non-adjoining format writes numbered frames");
    let first = std::fs::read(directory.join("preview-0.png")).unwrap();
    assert!(first.starts_with(b"\x89PNG"), "saved as PNG: {:?}", &first[..8]);
    std::fs::remove_dir_all(&directory).unwrap();
}