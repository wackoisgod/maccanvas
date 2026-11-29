use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, NonNull},
    sync::OnceLock,
};

use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
};

use crate::{
    DecodedFrame, Error, MAX_OUTPUT_FRAMES, Result, annex_b,
    color::{PlanarFrame, PlanarScaler, copy_planar_frame},
    validate_dimensions,
};

const BRIDGE: &str = "MacCanvas.FFmpeg.dll";

fn symbol<T: Copy>(library: &Library, name: &[u8]) -> Result<T> {
    // The function signatures are the versioned bridge contract in ffmpeg/bridge.c.
    unsafe { library.get::<T>(name) }
        .map(|symbol| *symbol)
        .map_err(|error| Error::Ffmpeg(format!("invalid decoder bridge: {error}")))
}

struct Api {
    create: unsafe extern "C" fn(*mut *mut c_void) -> i32,
    destroy: unsafe extern "C" fn(*mut c_void),
    send: unsafe extern "C" fn(*mut c_void, *const u8, i32, i64) -> i32,
    receive: unsafe extern "C" fn(*mut c_void, *mut PlanarFrame) -> i32,
    error: unsafe extern "C" fn(i32, *mut c_char, usize) -> i32,
    _library: Library,
}

impl Api {
    fn load() -> Result<Self> {
        let exe = std::env::current_exe().map_err(|error| Error::Ffmpeg(error.to_string()))?;
        let bridge = exe.with_file_name(BRIDGE);
        // Only load the application-adjacent bridge and its colocated or system dependencies.
        let library = unsafe {
            Library::load_with_flags(
                &bridge,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map_err(|error| Error::Ffmpeg(format!("could not load {BRIDGE}: {error}")))?;
        let abi: unsafe extern "C" fn() -> u32 = symbol(&library, b"mc_ffmpeg_abi\0")?;
        if unsafe { abi() } != 2 {
            return Err(Error::Ffmpeg("incompatible decoder bridge version".into()));
        }
        Ok(Self {
            create: symbol(&library, b"mc_ffmpeg_create\0")?,
            destroy: symbol(&library, b"mc_ffmpeg_destroy\0")?,
            send: symbol(&library, b"mc_ffmpeg_send\0")?,
            receive: symbol(&library, b"mc_ffmpeg_receive\0")?,
            error: symbol(&library, b"mc_ffmpeg_error\0")?,
            _library: library,
        })
    }

    fn check(&self, operation: &str, code: i32) -> Result<()> {
        if code >= 0 {
            return Ok(());
        }
        let mut message = [0; 160];
        let status = unsafe { (self.error)(code, message.as_mut_ptr(), message.len()) };
        let detail = if status < 0 {
            format!("error {code}")
        } else {
            unsafe { CStr::from_ptr(message.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        };
        Err(Error::Ffmpeg(format!("{operation}: {detail}")))
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Result<Api>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref().map_err(Clone::clone)
}

/// Optional, low-delay FFmpeg software decoder for complete Annex-B access units.
pub struct FfmpegDecoder {
    api: &'static Api,
    handle: NonNull<c_void>,
    has_sps: bool,
    poisoned: bool,
    scaler: PlanarScaler,
}

pub struct DisplayFrame {
    pub decoded: DecodedFrame,
    pub source: (u32, u32),
}

impl FfmpegDecoder {
    pub fn check_available() -> Result<()> {
        api().map(|_| ())
    }

    pub fn new() -> Result<Self> {
        let api = api()?;
        let mut handle = ptr::null_mut();
        api.check("initialize decoder", unsafe { (api.create)(&mut handle) })?;
        Ok(Self {
            api,
            handle: NonNull::new(handle)
                .ok_or_else(|| Error::Ffmpeg("decoder returned no context".into()))?,
            has_sps: false,
            poisoned: false,
            scaler: PlanarScaler::default(),
        })
    }

    /// Returns the number of decoded pictures and the newest RGBA picture if requested.
    pub fn decode(
        &mut self,
        unit: &[u8],
        pts: i64,
        convert: bool,
    ) -> Result<(u64, Option<DecodedFrame>)> {
        let (count, frame) = self.decode_for_display(unit, pts, convert, None)?;
        Ok((count, frame.map(|frame| frame.decoded)))
    }

    pub fn decode_for_display(
        &mut self,
        unit: &[u8],
        pts: i64,
        convert: bool,
        viewport: Option<(u32, u32)>,
    ) -> Result<(u64, Option<DisplayFrame>)> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        let validated = annex_b::validate(unit, self.has_sps)?;
        let handle = self.handle.as_ptr();
        let result = (|| {
            self.api.check("submit access unit", unsafe {
                (self.api.send)(handle, unit.as_ptr(), unit.len() as i32, pts)
            })?;

            let mut newest = None;
            for decoded in 0..=MAX_OUTPUT_FRAMES {
                let mut picture = PlanarFrame::default();
                let code = unsafe { (self.api.receive)(handle, &mut picture) };
                self.api.check("receive picture", code)?;
                if code == 0 {
                    return Ok((decoded as u64, newest));
                }
                if decoded == MAX_OUTPUT_FRAMES {
                    break;
                }
                validate_dimensions(picture.width, picture.height)?;
                if convert {
                    // The bridge owns the frame until the next receive call.
                    let fit = viewport.map(|size| (size, &mut self.scaler));
                    newest = Some(DisplayFrame {
                        decoded: unsafe { copy_planar_frame(&picture, fit)? },
                        source: (picture.width, picture.height),
                    });
                }
            }
            Err(Error::ResourceLimit(
                "more than 256 FFmpeg pictures in one access unit",
            ))
        })();
        self.has_sps = validated.has_sps;
        self.poisoned = result.is_err();
        result
    }
}

impl Drop for FfmpegDecoder {
    fn drop(&mut self) {
        unsafe { (self.api.destroy)(self.handle.as_ptr()) };
    }
}

#[repr(C)]
#[derive(Default)]
pub struct D3d11Surface {
    texture: *mut c_void,
    pub subresource: u32,
    pub width: u32,
    pub height: u32,
    full_range: u32,
}

impl D3d11Surface {
    /// Borrowed ID3D11Texture2D, valid for the duration of the decode callback.
    pub fn texture(&self) -> *mut c_void {
        self.texture
    }

    pub fn full_range(&self) -> bool {
        self.full_range != 0
    }
}

/// FFmpeg HEVC Main with D3D11VA output. Software fallback is disabled in the bridge.
pub struct FfmpegD3d11Decoder {
    api: &'static Api,
    handle: NonNull<c_void>,
    device: NonNull<c_void>,
    receive: unsafe extern "C" fn(*mut c_void, *mut D3d11Surface) -> i32,
    reset: unsafe extern "C" fn(*mut c_void),
    has_sps: bool,
}

impl FfmpegD3d11Decoder {
    pub fn new(adapter: u32) -> Result<Self> {
        let api = api()?;
        let create: unsafe extern "C" fn(*mut *mut c_void, *const c_char, *mut *mut c_void) -> i32 =
            symbol(&api._library, b"mc_ffmpeg_d3d11_create\0")?;
        let receive = symbol(&api._library, b"mc_ffmpeg_d3d11_receive\0")?;
        let reset = symbol(&api._library, b"mc_ffmpeg_d3d11_reset\0")?;
        let adapter = format!("{adapter}\0");
        let mut handle = ptr::null_mut();
        let mut device = ptr::null_mut();
        api.check("initialize D3D11VA", unsafe {
            create(&mut handle, adapter.as_ptr().cast(), &mut device)
        })?;
        let handle = NonNull::new(handle)
            .ok_or_else(|| Error::Ffmpeg("D3D11VA returned no context".into()))?;
        let Some(device) = NonNull::new(device) else {
            unsafe { (api.destroy)(handle.as_ptr()) };
            return Err(Error::Ffmpeg("D3D11VA returned no device".into()));
        };
        Ok(Self {
            api,
            handle,
            device,
            receive,
            reset,
            has_sps: false,
        })
    }

    /// Borrowed ID3D11Device, valid for the lifetime of this decoder.
    pub fn device(&self) -> *mut c_void {
        self.device.as_ptr()
    }

    pub fn decode<E: From<Error>>(
        &mut self,
        unit: &[u8],
        pts: i64,
        mut picture: impl FnMut(&D3d11Surface) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let validated = annex_b::validate(unit, self.has_sps)?;
        let handle = self.handle.as_ptr();
        self.api.check("submit D3D11VA access unit", unsafe {
            (self.api.send)(handle, unit.as_ptr(), unit.len() as i32, pts)
        })?;
        self.has_sps = validated.has_sps;
        for count in 0..=MAX_OUTPUT_FRAMES {
            let mut surface = D3d11Surface::default();
            let code = unsafe { (self.receive)(handle, &mut surface) };
            self.api.check("receive D3D11VA NV12 picture", code)?;
            if code == 0 {
                return Ok(());
            }
            if count == MAX_OUTPUT_FRAMES {
                break;
            }
            validate_dimensions(surface.width, surface.height)?;
            picture(&surface)?;
        }
        Err(Error::ResourceLimit("too many D3D11VA pictures in one access unit").into())
    }

    pub fn reset(&mut self) {
        unsafe { (self.reset)(self.handle.as_ptr()) };
        self.has_sps = false;
    }
}

impl Drop for FfmpegD3d11Decoder {
    fn drop(&mut self) {
        unsafe { (self.api.destroy)(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the FFmpeg bridge and shared SDK DLLs beside the test executable"]
    fn ffmpeg_decodes_full_range_4k_444_immediately() {
        let unit = include_bytes!("../tests/data/quadrants444_4k.hevc");
        let mut decoder = FfmpegDecoder::new().unwrap();
        let (count, frame) = decoder.decode(unit, 20, true).unwrap();
        assert_eq!(count, 1);
        let frame = frame.unwrap();
        assert_eq!((frame.width, frame.height, frame.pts), (3840, 2160, 20));
        let mut reference = crate::Decoder::new().unwrap();
        let expected = reference.push(unit, 20).unwrap().pop().unwrap();
        for (x, y) in [(100, 100), (2000, 100), (100, 1200), (2000, 1200)] {
            let offset = (y * 3840 + x) * 4;
            for component in 0..4 {
                assert!(
                    frame.rgba[offset + component].abs_diff(expected.rgba[offset + component]) <= 2
                );
            }
        }
        assert_eq!(decoder.decode(unit, 21, false).unwrap(), (1, None));
        assert_eq!(decoder.decode(unit, 22, true).unwrap().1.unwrap().pts, 22);
        let fitted = decoder
            .decode_for_display(unit, 23, true, Some((880, 495)))
            .unwrap()
            .1
            .unwrap();
        assert_eq!(fitted.source, (3840, 2160));
        assert_eq!(
            (
                fitted.decoded.width,
                fitted.decoded.height,
                fitted.decoded.pts
            ),
            (880, 495, 23)
        );
        assert_eq!(fitted.decoded.rgba.len(), 880 * 495 * 4);
        assert!(fitted.decoded.rgba[0].abs_diff(254) <= 2);
        let large = decoder
            .decode_for_display(unit, 24, true, Some((1824, 1026)))
            .unwrap()
            .1
            .unwrap();
        assert_eq!((large.decoded.width, large.decoded.height), large.source);
    }
}
