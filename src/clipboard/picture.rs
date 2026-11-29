use std::io::Cursor;

use image::{
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits,
    codecs::{
        bmp::BmpDecoder,
        png::{CompressionType, FilterType, PngEncoder},
    },
};
use windows::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    Graphics::Imaging::{
        CLSID_WICTiffDecoder, GUID_WICPixelFormat32bppRGBA, IWICBitmapDecoder,
        WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
    },
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::Shell::SHCreateMemStream,
};
use zeroize::Zeroizing;

use super::MAX_PNG;

const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: usize = 16 * 1024 * 1024;
pub(super) const MAX_DIB: usize = MAX_PIXELS * 4 + 4096;
const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub(crate) fn png_bytes(bytes: &[u8]) -> Option<&[u8]> {
    if !bytes.starts_with(SIGNATURE) || bytes.get(8..16)? != b"\0\0\0\x0dIHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    pixels(width, height)?;
    let mut offset = SIGNATURE.len();
    while offset < bytes.len() {
        let header = bytes.get(offset..offset + 8)?;
        let size = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
        let end = offset.checked_add(size)?.checked_add(12)?;
        if end > bytes.len() || end > MAX_PNG {
            return None;
        }
        if &header[4..] == b"IEND" {
            return (size == 0 && bytes[end..].iter().all(|&byte| byte == 0))
                .then_some(&bytes[..end]);
        }
        offset = end;
    }
    None
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits
}

fn pixels(width: u32, height: u32) -> Option<usize> {
    let size = (width as usize).checked_mul(height as usize)?;
    (width <= MAX_SIDE && height <= MAX_SIDE && size > 0 && size <= MAX_PIXELS).then_some(size)
}

fn into_image(mut decoder: impl ImageDecoder) -> Option<DynamicImage> {
    let (width, height) = decoder.dimensions();
    pixels(width, height)?;
    decoder.set_limits(limits()).ok()?;
    DynamicImage::from_decoder(decoder).ok()
}

fn decode(bytes: &[u8], format: ImageFormat) -> Option<DynamicImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits());
    into_image(reader.into_decoder().ok()?)
}

fn encode(image: DynamicImage) -> Option<Zeroizing<Vec<u8>>> {
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let rgba = Zeroizing::new(rgba.into_raw());
    encode_rgba(width, height, &rgba)
}

fn encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut output = Zeroizing::new(Vec::new());
    PngEncoder::new_with_quality(&mut *output, CompressionType::Fast, FilterType::Adaptive)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .ok()?;
    (output.len() <= MAX_PNG).then_some(output)
}

pub(crate) fn tiff_to_png(bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    struct ComApartment;
    impl Drop for ComApartment {
        fn drop(&mut self) {
            // SAFETY: this guard balances a successful initialization on this thread.
            unsafe { CoUninitialize() };
        }
    }

    // SAFETY: all interfaces are confined to this call and are released before
    // the apartment. The stream owns a copy of the input and the WIC buffer is
    // sized for the validated dimensions and RGBA format.
    let (width, height, data) = unsafe {
        let status = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _apartment = if status == RPC_E_CHANGED_MODE {
            None
        } else {
            status.ok().ok()?;
            Some(ComApartment)
        };
        let stream = SHCreateMemStream(Some(bytes))?;
        let decoder: IWICBitmapDecoder =
            CoCreateInstance(&CLSID_WICTiffDecoder, None, CLSCTX_INPROC_SERVER).ok()?;
        decoder
            .Initialize(&stream, WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height).ok()?;
        let count = pixels(width, height)?;
        let rgba = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &frame).ok()?;
        let mut data = Zeroizing::new(vec![0; count * 4]);
        rgba.CopyPixels(std::ptr::null(), width * 4, &mut data)
            .ok()?;
        (width, height, data)
    };
    encode_rgba(width, height, &data)
}

pub(super) fn dib_to_png(bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let header = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let compression = bytes.get(16..20);
    if matches!(header, 108 | 124) && compression == Some(&3_u32.to_le_bytes()) {
        // V4/V5 bitfield masks are inside the header. Give the BMP decoder an
        // explicit pixel offset so it doesn't also skip a trailing mask table.
        let palette = u32::from_le_bytes(bytes.get(32..36)?.try_into().ok()?) as usize;
        let offset = header.checked_add(palette.checked_mul(4)?)?;
        if offset >= bytes.len() {
            return None;
        }
        let mut file = Zeroizing::new(Vec::with_capacity(14 + bytes.len()));
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&((14 + bytes.len()) as u32).to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        file.extend_from_slice(&((14 + offset) as u32).to_le_bytes());
        file.extend_from_slice(bytes);
        return encode(decode(&file, ImageFormat::Bmp)?);
    }
    let decoder = BmpDecoder::new_without_file_header(Cursor::new(bytes)).ok()?;
    encode(into_image(decoder)?)
}

pub(super) fn png_to_dib(bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let image = decode(png_bytes(bytes)?, ImageFormat::Png)?.into_rgba8();
    let (width, height) = image.dimensions();
    let image = Zeroizing::new(image.into_raw());
    const HEADER: usize = 124;
    let mut dib = Zeroizing::new(vec![0; HEADER + image.len()]);
    dib[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
    dib[4..8].copy_from_slice(&width.to_le_bytes());
    dib[8..12].copy_from_slice(&(-(height as i32)).to_le_bytes());
    dib[12..14].copy_from_slice(&1_u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32_u16.to_le_bytes());
    dib[16..20].copy_from_slice(&3_u32.to_le_bytes()); // BI_BITFIELDS.
    dib[20..24].copy_from_slice(&(image.len() as u32).to_le_bytes());
    for (offset, value) in [
        (40, 0x00ff_0000_u32),
        (44, 0x0000_ff00),
        (48, 0x0000_00ff),
        (52, 0xff00_0000),
        (56, 0x7352_4742),
        (108, 4),
    ] {
        // BGRA, sRGB, image intent.
        dib[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (out, pixel) in dib[HEADER..].chunks_exact_mut(4).zip(image.chunks_exact(4)) {
        out.copy_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
    }
    Some(dib)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tiff_fallback_preserves_pixels_and_alpha() {
        let ifd_entry_count = 11_u16;
        let bits_offset = 8 + 2 + 12 * u32::from(ifd_entry_count) + 4;
        let pixel = [17, 93, 210, 131];
        let mut tiff = b"II\x2a\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&ifd_entry_count.to_le_bytes());
        for (tag, kind, count, value) in [
            (256_u16, 4_u16, 1_u32, 1_u32), // ImageWidth
            (257, 4, 1, 1),                 // ImageLength
            (258, 3, 4, bits_offset),       // BitsPerSample
            (259, 3, 1, 1),                 // Compression: none
            (262, 3, 1, 2),                 // PhotometricInterpretation: RGB
            (273, 4, 1, bits_offset + 8),   // StripOffsets
            (277, 3, 1, 4),                 // SamplesPerPixel
            (278, 4, 1, 1),                 // RowsPerStrip
            (279, 4, 1, 4),                 // StripByteCounts
            (284, 3, 1, 1),                 // PlanarConfiguration: chunky
            (338, 3, 1, 2),                 // ExtraSamples: unassociated alpha
        ] {
            tiff.extend_from_slice(&tag.to_le_bytes());
            tiff.extend_from_slice(&kind.to_le_bytes());
            tiff.extend_from_slice(&count.to_le_bytes());
            tiff.extend_from_slice(&value.to_le_bytes());
        }
        tiff.extend_from_slice(&[0; 4]); // No second IFD.
        tiff.extend_from_slice(&[8, 0, 8, 0, 8, 0, 8, 0]);
        tiff.extend_from_slice(&pixel);

        let png = tiff_to_png(&tiff).unwrap();
        let image = decode(&png, ImageFormat::Png).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (1, 1));
        assert_eq!(image.into_raw(), pixel);
    }

    #[test]
    fn windows_bitmap_fallback_preserves_pixels_and_alpha() {
        let sample = include_bytes!("../../tests/data/clipboard.png");
        let dib = png_to_dib(sample).unwrap();
        let png = dib_to_png(&dib).unwrap();
        assert_eq!(
            decode(sample, ImageFormat::Png).unwrap().into_rgba8(),
            decode(&png, ImageFormat::Png).unwrap().into_rgba8()
        );
        let mut padded = sample.to_vec();
        padded.extend_from_slice(&[0; 12]);
        assert_eq!(png_bytes(&padded), Some(sample.as_slice()));
    }
}
