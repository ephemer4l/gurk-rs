//! The first page of a PDF file
//!
//! This is the top of the page in a readable size, or the whole page if it is wide, like a slide.

use std::io::Read;

use anyhow::{Context, anyhow, ensure};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use image::RgbaImage;

use super::PreviewSize;

/// Height of a line in the terminal, in points of the page
///
/// Text of the usual size is about as large as the text of the terminal then.
const POINTS_PER_LINE: f32 = 14.0;
/// Limit for the width and the height of the page in pixels
const MAX_PIXELS: f32 = 4000.0;
/// Blank space that is kept around the content of the page, in pixels
const MARGIN: u32 = 8;

pub(super) fn render(mut file: impl Read, size: PreviewSize) -> anyhow::Result<RgbaImage> {
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let pdf = Pdf::new(data).map_err(|error| anyhow!("invalid PDF file: {error:?}"))?;
    let page = pdf.pages().first().context("the PDF file has no pages")?;

    let (width, height) = page.render_dimensions();
    let is_wide = height < width;
    let scale = if is_wide {
        size.max_height as f32 / height
    } else {
        size.line_height as f32 / POINTS_PER_LINE
    };
    let scale = scale.min(MAX_PIXELS / width).min(MAX_PIXELS / height);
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
    Ok(if is_wide {
        page
    } else {
        crop_to_top(&page, size.max_height)
    })
}

/// The top of the page without its blank margins
fn crop_to_top(page: &RgbaImage, max_height: u32) -> RgbaImage {
    let is_blank = |x, y| page.get_pixel(x, y).0.iter().all(|&value| 245 < value);
    let (width, height) = page.dimensions();

    let first_row = (0..height).find(|&y| (0..width).any(|x| !is_blank(x, y)));
    let top = first_row.unwrap_or(0).saturating_sub(MARGIN);
    let bottom = (top + max_height).min(height);

    let has_content = |&x: &u32| (top..bottom).any(|y| !is_blank(x, y));
    let left = (0..width).find(has_content).unwrap_or(0);
    let right = (0..width).rfind(has_content).unwrap_or(width - 1);
    let left = left.saturating_sub(MARGIN);
    let right = (right + 1 + MARGIN).min(width);
    image::imageops::crop_imm(page, left, top, right - left, bottom - top).to_image()
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    const WHITE: Rgba<u8> = Rgba([255; 4]);
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);

    #[test]
    fn test_crop_to_top() {
        let mut page = RgbaImage::from_pixel(200, 300, WHITE);
        page.put_pixel(50, 100, BLACK);
        page.put_pixel(120, 130, BLACK);
        // below the part that is shown
        page.put_pixel(10, 250, BLACK);
        let top = crop_to_top(&page, 60);
        assert_eq!(top.dimensions(), (120 - 50 + 1 + 2 * MARGIN, 60));
        assert_eq!(*top.get_pixel(MARGIN, MARGIN), BLACK);

        // the page ends before
        page.put_pixel(50, 100, WHITE);
        page.put_pixel(120, 130, WHITE);
        assert_eq!(
            crop_to_top(&page, 100).dimensions(),
            (1 + 2 * MARGIN, 50 + MARGIN)
        );

        let blank = RgbaImage::from_pixel(200, 300, WHITE);
        assert_eq!(crop_to_top(&blank, 100).dimensions(), (200, 100));
    }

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
        let size = PreviewSize {
            line_height: 28, // 2 pixels per point
            max_height: 200,
        };
        // portrait: the content without the margins
        let file = pdf((600, 800), (100, 150, 300, 50));
        let page = render(file.as_slice(), size).unwrap();
        assert_eq!(page.dimensions(), (600 + 2 * MARGIN, 200));
        assert_eq!(*page.get_pixel(0, 0), WHITE);
        assert_eq!(*page.get_pixel(MARGIN + 2, MARGIN + 2), BLACK);
        assert_eq!(*page.get_pixel(MARGIN + 2, MARGIN + 102), WHITE);

        // landscape: the whole page
        let file = pdf((400, 300), (100, 150, 300, 50));
        let slide = render(file.as_slice(), size).unwrap();
        assert_eq!(slide.dimensions(), (266, 200));

        // a huge page is not rendered in its full size
        let file = pdf((14_000, 14_400), (0, 0, 14_000, 14_400));
        let poster = render(file.as_slice(), size).unwrap();
        assert!(poster.width() <= MAX_PIXELS as u32);

        assert!(render(&b"not a PDF"[..], size).is_err());
        assert!(render(&b""[..], size).is_err());
    }
}
