//! The first frame of an MP4 video with the codec H.264
//!
//! This is the usual format of videos in Signal, and also of the GIFs that its apps search for.

use std::io::{Read, Seek, SeekFrom};

use anyhow::{Context, anyhow};
use image::metadata::Orientation;
use image::{Rgb, RgbImage, RgbaImage};
use rusty_h264_decoder::Decoder;

use super::PreviewSize;

const MAX_WIDTH: u32 = 4000;

pub(super) fn render(mut file: impl Read + Seek, size: PreviewSize) -> anyhow::Result<RgbaImage> {
    let index = read_index(&mut file)?;
    let first = FirstFrame::find(&index).context("not an MP4 video with the codec H.264")?;
    let mut data = Vec::new();
    file.seek(SeekFrom::Start(first.offset))?;
    file.take(first.size).read_to_end(&mut data)?;
    let stream = first.to_stream(&data).context("invalid first frame")?;

    let mut decoder = Decoder::new();
    let frame = decoder
        .decode(&stream)
        .map_err(|error| anyhow!("invalid first frame: {error:?}"))?
        .or_else(|| decoder.flush())
        .context("no first frame")?;
    let image = to_rgb(frame.width, frame.height, &frame.y, &frame.u, &frame.v)
        .context("incomplete first frame")?;
    let image = crate::images::shrink(image.into(), first.orientation, MAX_WIDTH, size.max_height);
    let mut image = image.into_rgba8();
    draw_play_sign(&mut image);
    Ok(image)
}

/// Contents of the box `moov`, which describes the tracks and where their data is in the file
///
/// The rest of the file, which can be large, is skipped.
fn read_index(file: &mut (impl Read + Seek)) -> anyhow::Result<Vec<u8>> {
    loop {
        let mut header = [0; 16];
        file.read_exact(&mut header[..8])
            .context("the MP4 file has no index")?;
        let (header_size, size) = match u32_at(&header, 0).unwrap_or_default() {
            0 => (8, u64::MAX), // until the end of the file
            1 => {
                file.read_exact(&mut header[8..])?;
                (16, u64_at(&header, 8).unwrap_or_default())
            }
            size => (8, size.into()),
        };
        let content = size.checked_sub(header_size).context("invalid MP4 file")?;
        if &header[4..8] == b"moov" {
            let mut index = Vec::new();
            file.take(content).read_to_end(&mut index)?;
            return Ok(index);
        }
        let content = content.try_into().context("the MP4 file has no index")?;
        file.seek(SeekFrom::Current(content))?;
    }
}

struct FirstFrame {
    /// Position in the file
    offset: u64,
    size: u64,
    /// Parameters for the decoder, as part of the stream
    parameters: Vec<u8>,
    /// Number of bytes that give the length of a unit of the frame
    length_size: usize,
    orientation: Orientation,
}

/// Precedes each unit in the stream for the decoder
const START_CODE: [u8; 4] = [0, 0, 0, 1];

impl FirstFrame {
    fn find(index: &[u8]) -> Option<Self> {
        let track = boxes(index)
            .filter(|(kind, _)| *kind == b"trak")
            .map(|(_, track)| track)
            .find(|track| {
                let handler = find_box(track, &[b"mdia", b"hdlr"]);
                handler.and_then(|handler| handler.get(8..12)) == Some(b"vide")
            })?;

        let header = find_box(track, &[b"tkhd"])?;
        let matrix = if *header.first()? == 1 { 52 } else { 40 };
        let number = |at: usize| Some(u32_at(header, matrix + at)?.cast_signed().signum());
        let orientation = match (number(0)?, number(4)?, number(12)?, number(16)?) {
            (0, 1, -1, 0) => Orientation::Rotate90,
            (-1, 0, 0, -1) => Orientation::Rotate180,
            (0, -1, 1, 0) => Orientation::Rotate270,
            _ => Orientation::NoTransforms,
        };

        let samples = find_box(track, &[b"mdia", b"minf", b"stbl"])?;
        let (_, format) = boxes(find_box(samples, &[b"stsd"])?.get(8..)?).next()?;
        let config = find_box(format.get(78..)?, &[b"avcC"])?;
        let length_size = usize::from(config.get(4)? & 0b11) + 1;
        let mut parameters = Vec::new();
        let mut rest = config.get(5..)?;
        for count_mask in [0b1_1111, 0b1111_1111] {
            let count;
            (count, rest) = rest.split_first()?;
            for _ in 0..count & count_mask {
                let unit;
                (unit, rest) = split_unit(rest, 2)?;
                parameters.extend(START_CODE);
                parameters.extend(unit);
            }
        }

        let sizes = find_box(samples, &[b"stsz"])?;
        let size = match u32_at(sizes, 4)? {
            0 => u32_at(sizes, 12)?,
            size => size, // the same for all
        };
        let offset = match find_box(samples, &[b"stco"]) {
            Some(offsets) => u32_at(offsets, 8)?.into(),
            None => u64_at(find_box(samples, &[b"co64"])?, 8)?,
        };
        Some(Self {
            offset,
            size: size.into(),
            parameters,
            length_size,
            orientation,
        })
    }

    /// The stream for the decoder
    fn to_stream(&self, mut data: &[u8]) -> Option<Vec<u8>> {
        let mut stream = self.parameters.clone();
        while !data.is_empty() {
            let unit;
            (unit, data) = split_unit(data, self.length_size)?;
            stream.extend(START_CODE);
            stream.extend(unit);
        }
        Some(stream)
    }
}

/// The boxes in the contents of a box, with their kinds and contents
fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = match u32_at(data, 0)? {
            0 => data.len(),
            size => size.try_into().ok()?,
        };
        let (current, rest) = data.split_at_checked(size)?;
        data = rest;
        Some((current.get(4..8)?, current.get(8..)?))
    })
}

/// Contents of the first box at `path`
fn find_box<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, name| {
        let (_, content) = boxes(data).find(|(kind, _)| kind == name)?;
        Some(content)
    })
}

/// Splits off the first unit, which is preceded by its length in `length_size` bytes
fn split_unit(data: &[u8], length_size: usize) -> Option<(&[u8], &[u8])> {
    let (length, rest) = data.split_at_checked(length_size)?;
    let length = length
        .iter()
        .fold(0, |length, byte| length << 8 | usize::from(*byte));
    rest.split_at_checked(length)
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

/// Converts a frame, whose colors `u` and `v` have half of the resolution
fn to_rgb(width: usize, height: usize, y: &[u8], u: &[u8], v: &[u8]) -> Option<RgbImage> {
    let half_width = width.div_ceil(2);
    let is_complete =
        width * height <= y.len() && half_width * height.div_ceil(2) <= u.len().min(v.len());
    if !is_complete {
        return None;
    }
    // the usual standards for the colors of HD and SD videos
    let [red_v, green_u, green_v, blue_u] = if 720 <= width.min(height) {
        [1.793, -0.213, -0.533, 2.112]
    } else {
        [1.596, -0.392, -0.813, 2.017]
    };
    Some(RgbImage::from_fn(
        width as u32,
        height as u32,
        |column, row| {
            let (column, row) = (column as usize, row as usize);
            let half = row / 2 * half_width + column / 2;
            let luma = 1.164 * (f32::from(y[row * width + column]) - 16.0);
            let u = f32::from(u[half]) - 128.0;
            let v = f32::from(v[half]) - 128.0;
            let red = luma + red_v * v;
            let green = luma + green_u * u + green_v * v;
            let blue = luma + blue_u * u;
            Rgb([red, green, blue].map(|value| value.round() as u8))
        },
    ))
}

/// Shows that the image is a video
fn draw_play_sign(image: &mut RgbaImage) {
    let (width, height) = image.dimensions();
    let radius = width.min(height) as f32 / 6.0;
    let coverage = |distance: f32| (distance * radius + 0.5).clamp(0.0, 1.0);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        // relative to the center, in units of the radius
        let x = (x as f32 + 0.5 - width as f32 / 2.0) / radius;
        let y = (y as f32 + 0.5 - height as f32 / 2.0) / radius;
        let circle = coverage(1.0 - x.hypot(y));
        let triangle = coverage(f32::min(x + 0.35, 0.58 * (0.6 - x) - y.abs()));
        for value in &mut pixel.0[..3] {
            let darkened = f32::from(*value) * (1.0 - 0.6 * circle);
            *value = (darkened + (255.0 - darkened) * triangle) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// 128x96 pixels with four colors, to be shown rotated by 90 degrees
    const VIDEO: &[u8] = include_bytes!("test_data/video.mp4");

    fn render(file: &[u8], max_height: u32) -> anyhow::Result<RgbaImage> {
        let size = PreviewSize {
            line_height: 20,
            max_height,
        };
        super::render(Cursor::new(file), size)
    }

    #[test]
    fn test_render() {
        let image = render(VIDEO, 200).unwrap();
        assert_eq!(image.dimensions(), (96, 128));
        let is_color = |x, y, color: [u8; 3]| {
            let pixel = image.get_pixel(x, y).0;
            (0..3).all(|i| pixel[i].abs_diff(color[i]) < 5)
        };
        assert!(is_color(8, 8, [0, 0, 255]));
        assert!(is_color(88, 8, [255, 0, 0]));
        assert!(is_color(8, 120, [255, 255, 255]));
        assert!(is_color(88, 120, [0, 255, 0]));
        // the sign in the center
        assert!(is_color(48, 64, [255, 255, 255]));

        assert_eq!(render(VIDEO, 64).unwrap().dimensions(), (48, 64));
    }

    #[test]
    fn test_damaged_video() {
        assert!(render(b"", 200).is_err());
        assert!(render(b"not a video", 200).is_err());
        for position in (0..VIDEO.len()).step_by(11) {
            // must not panic, whatever the result is
            let _ = render(&VIDEO[..position], 200);
            let mut video = VIDEO.to_vec();
            video[position] ^= 0xff;
            let _ = render(&video, 200);
        }
    }
}
