//! The first page of a PDF file

use std::io::Read;

use anyhow::{Context, anyhow, ensure};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use image::RgbaImage;
use image::metadata::Orientation;

use super::renderer::MAX_WIDTH;

/// The page is drawn larger by this factor and then shrunk, because no line is drawn thinner than a
/// pixel
const OVERSIZE: f32 = 2.0;

pub(super) fn render(mut file: impl Read, max_height: u32) -> anyhow::Result<RgbaImage> {
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let pdf = Pdf::new(data).map_err(|error| anyhow!("invalid PDF file: {error:?}"))?;
    let page = pdf.pages().first().context("the PDF file has no pages")?;

    let (width, height) = page.render_dimensions();
    let scale = OVERSIZE * f32::min(max_height as f32 / height, MAX_WIDTH as f32 / width);
    ensure!(
        1.0 <= width * scale && 1.0 <= height * scale,
        "the page has an invalid size"
    );

    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    // nothing is transparent on the white background
    let pixels = pixmap.data_as_u8_slice().to_vec();
    let page = RgbaImage::from_raw(pixmap.width().into(), pixmap.height().into(), pixels)
        .context("incomplete page")?;
    let page = crate::images::shrink(
        page.into(),
        Orientation::NoTransforms,
        MAX_WIDTH,
        max_height,
    );
    Ok(page.into_rgba8())
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    const WHITE: Rgba<u8> = Rgba([255; 4]);
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);

    /// A PDF file with a black rectangle at the given position from the top left
    fn pdf(page: (u32, u32), rect: (u32, u32, u32, u32)) -> Vec<u8> {
        let (x, y, width, height) = rect;
        let content = format!("{x} {} {width} {height} re f", page.1 - y - height);
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
            format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {} {}]/Contents 4 0 R>>",
                page.0, page.1
            ),
            format!("<</Length {}>>stream\n{content}\nendstream", content.len()),
        ];
        let mut pdf = "%PDF-1.4\n".to_string();
        let mut offsets = Vec::new();
        for (number, object) in (1..).zip(objects) {
            offsets.push(format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{number} 0 obj\n{object}\nendobj\n"));
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 5\n0000000000 65535 f \n");
        pdf.push_str(&offsets.concat());
        pdf.push_str("trailer\n<</Size 5/Root 1 0 R>>\n");
        pdf.push_str(&format!("startxref\n{xref}\n%%EOF"));
        pdf.into_bytes()
    }

    #[test]
    fn test_render() {
        let file = pdf((600, 800), (100, 200, 400, 80));
        let page = render(file.as_slice(), 200).unwrap();
        assert_eq!(page.dimensions(), (150, 200));
        assert_eq!(*page.get_pixel(27, 52), BLACK);
        assert_eq!(*page.get_pixel(122, 67), BLACK);
        for (x, y) in [(0, 0), (149, 199), (22, 60), (127, 60), (75, 47), (75, 72)] {
            assert_eq!(*page.get_pixel(x, y), WHITE);
        }

        // neither a huge nor a very wide page is a large image
        let file = pdf((14_000, 14_400), (0, 0, 14_000, 14_400));
        assert_eq!(render(file.as_slice(), 200).unwrap().height(), 200);
        let file = pdf((14_400, 100), (0, 0, 14_400, 100));
        assert_eq!(render(file.as_slice(), 200).unwrap().width(), MAX_WIDTH);

        assert!(render(&b"not a PDF"[..], 200).is_err());
        assert!(render(&b""[..], 200).is_err());
    }
}
