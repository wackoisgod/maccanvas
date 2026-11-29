use std::{ptr, ptr::NonNull, sync::Arc};

use native_hevc::FfmpegD3d11Decoder;

use crate::error::{Error, Result};

use super::{
    mf::{Converter, conversion_error, nhg_converter_frame, nhg_converter_new},
    nvdec::Frame,
};

pub struct Decoder {
    converter: Converter,
    decoder: FfmpegD3d11Decoder,
}

fn failed(error: native_hevc::Error) -> Error {
    Error::Display(format!("HEVC 4:2:0 hardware decode: {error}"))
}

impl Decoder {
    pub(super) fn new(adapter: u32) -> Result<Self> {
        let decoder = FfmpegD3d11Decoder::new(adapter).map_err(failed)?;
        let mut error = [0; 512];
        let converter =
            unsafe { nhg_converter_new(decoder.device(), 1, error.as_mut_ptr(), error.len()) };
        let converter = Converter(NonNull::new(converter).ok_or_else(|| conversion_error(&error))?);
        Ok(Self { converter, decoder })
    }

    pub(super) fn push(&mut self, data: &[u8], timestamp: i64) -> Result<Vec<Arc<Frame>>> {
        let mut frames = Vec::new();
        self.decoder
            .decode(data, timestamp, |surface| {
                let mut error = [0; 512];
                // Both the decode and the GPU copy use the same device's immediate context.
                // Commands are ordered before FFmpeg can reuse this surface for another picture.
                let frame = unsafe {
                    nhg_converter_frame(
                        self.converter.0.as_ptr(),
                        surface.texture(),
                        surface.subresource,
                        surface.width,
                        surface.height,
                        i32::from(surface.full_range()),
                        ptr::null_mut(),
                        error.as_mut_ptr(),
                        error.len(),
                    )
                };
                if let Some(frame) = NonNull::new(frame) {
                    frames.push(
                        unsafe { Frame::from_native(frame) }
                            .map_err(|error| native_hevc::Error::Ffmpeg(error.to_string()))?,
                    );
                } else if error[0] != 0 {
                    return Err(native_hevc::Error::Ffmpeg(
                        conversion_error(&error).to_string(),
                    ));
                }
                Ok(())
            })
            .map_err(failed)?;
        Ok(frames)
    }

    pub(super) fn reset(&mut self) {
        self.decoder.reset();
    }
}
