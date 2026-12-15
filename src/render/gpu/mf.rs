use std::{
    ffi::{CStr, c_char, c_void},
    marker::PhantomData,
    mem::ManuallyDrop,
    ptr::{self, NonNull},
    rc::Rc,
    sync::Arc,
};

use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1},
            Direct3D11::{
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device, ID3D11Texture2D,
            },
            Dxgi::{CreateDXGIFactory1, IDXGIFactory1},
        },
        Media::MediaFoundation::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    },
    core::Interface,
};

use crate::{
    error::{Error, Result},
    geometry::Extent,
};

use super::nvdec::Frame;

unsafe extern "C" {
    fn nhg_converter_new(
        device: *mut c_void,
        nv12: i32,
        error: *mut c_char,
        capacity: usize,
    ) -> *mut c_void;
    fn nhg_converter_free(converter: *mut c_void);
    fn nhg_converter_frame(
        converter: *mut c_void,
        texture: *mut c_void,
        subresource: u32,
        width: u32,
        height: u32,
        full_range: i32,
        sample: *mut c_void,
        error: *mut c_char,
        capacity: usize,
    ) -> *mut c_void;
}

fn native(error: windows::core::Error) -> Error {
    Error::Display(format!("D3D11 HEVC: {error}"))
}

fn conversion_error(error: &[c_char; 512]) -> Error {
    Error::Display(format!(
        "D3D11 HEVC: {}",
        unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy()
    ))
}

struct Runtime {
    _thread: PhantomData<Rc<()>>,
}

impl Runtime {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(native)?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(native(error));
            }
        }
        Ok(Self {
            _thread: PhantomData,
        })
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

struct Converter(NonNull<c_void>);

fn visible_size(coded: Extent, area: MFVideoArea) -> Result<Extent> {
    let visible = Extent::new(area.Area.cx as u32, area.Area.cy as u32)?;
    // The converter copies a rectangle from the top left of the decoder surface.
    if area.OffsetX != MFOffset::default()
        || area.OffsetY != MFOffset::default()
        || visible.width > coded.width
        || visible.height > coded.height
        || (visible.width | visible.height) & 1 != 0
    {
        return Err(Error::Display("Unsupported NV12 display aperture".into()));
    }
    Ok(visible)
}

fn nv12_size(output: &IMFMediaType, coded: Extent) -> Result<Extent> {
    // MF_MT_FRAME_SIZE can include padding to a coding-block boundary.
    for key in [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE] {
        let mut bytes = [0; size_of::<MFVideoArea>()];
        let mut length = 0;
        match unsafe { output.GetBlob(&key, &mut bytes, Some(&mut length)) } {
            Err(error) if error.code() == MF_E_ATTRIBUTENOTFOUND => continue,
            Err(error) => return Err(native(error)),
            Ok(()) if length as usize != bytes.len() => {
                return Err(Error::Display(
                    "Invalid NV12 display aperture length".into(),
                ));
            }
            Ok(()) => {
                // SAFETY: MFVideoArea is a C structure of integers. The exact-size
                // byte buffer may be unaligned, and every bit pattern is valid.
                let area = unsafe { bytes.as_ptr().cast::<MFVideoArea>().read_unaligned() };
                return visible_size(coded, area);
            }
        }
    }
    Ok(coded)
}

impl Drop for Converter {
    fn drop(&mut self) {
        unsafe { nhg_converter_free(self.0.as_ptr()) }
    }
}

pub struct Decoder {
    transform: IMFTransform,
    activation: IMFActivate,
    converter: Converter,
    _manager: IMFDXGIDeviceManager,
    _device: ID3D11Device,
    size: Extent,
    pub(super) main_420: bool,
    full_range: bool,
    verified: bool,
    _runtime: Runtime,
}

impl Decoder {
    pub fn new(adapter_index: u32, size: Extent) -> Result<Self> {
        Self::open(adapter_index, size, false)
    }

    pub(super) fn open(adapter_index: u32, size: Extent, main_420: bool) -> Result<Self> {
        let runtime = Runtime::new()?;
        let (transform, activation, manager, device, converter) = (|| -> Result<_> {
            unsafe {
                let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(native)?;
                let adapter = factory.EnumAdapters1(adapter_index).map_err(native)?;
                let mut device = None;
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
                .map_err(native)?;
                let device =
                    device.ok_or_else(|| Error::Display("D3D11 device was not created".into()))?;
                let mut error = [0; 512];
                let converter = NonNull::new(nhg_converter_new(
                    device.as_raw(),
                    i32::from(main_420),
                    error.as_mut_ptr(),
                    error.len(),
                ))
                .ok_or_else(|| conversion_error(&error))?;
                let converter = Converter(converter);
                let mut token = 0;
                let mut manager = None;
                MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(native)?;
                let manager = manager
                    .ok_or_else(|| Error::Display("DXGI device manager was not created".into()))?;
                manager.ResetDevice(&device, token).map_err(native)?;
                let filter = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_HEVC,
                };
                let mut activations = ptr::null_mut();
                let mut count = 0;
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_DECODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(&filter),
                    None,
                    &mut activations,
                    &mut count,
                )
                .map_err(native)?;
                if count > 128 {
                    CoTaskMemFree(Some(activations.cast()));
                    return Err(Error::Display(
                        "Too many installed HEVC decoder components".into(),
                    ));
                }
                let mut selected = None;
                if count != 0 {
                    for activation in std::slice::from_raw_parts_mut(activations, count as usize) {
                        if let Some(activation) = activation.take()
                            && selected.is_none()
                        {
                            selected = Some(activation);
                        }
                    }
                }
                CoTaskMemFree(Some(activations.cast()));
                let activation = selected.ok_or_else(|| {
                    Error::Display("The Windows HEVC decoder component is not installed".into())
                })?;
                let transform: IMFTransform = activation.ActivateObject().map_err(native)?;
                let attributes = transform.GetAttributes().map_err(native)?;
                if attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                    return Err(Error::Display(
                        "The installed HEVC decoder does not support D3D11 hardware surfaces"
                            .into(),
                    ));
                }
                attributes.SetUINT32(&MF_LOW_LATENCY, 1).map_err(native)?;
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                    .map_err(native)?;
                let input = MFCreateMediaType().map_err(native)?;
                input
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .map_err(native)?;
                input
                    .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_HEVC)
                    .map_err(native)?;
                input
                    .SetUINT64(
                        &MF_MT_FRAME_SIZE,
                        (u64::from(size.width) << 32) | u64::from(size.height),
                    )
                    .map_err(native)?;
                input
                    .SetUINT64(&MF_MT_FRAME_RATE, (60_u64 << 32) | 1)
                    .map_err(native)?;
                input
                    .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                    .map_err(native)?;
                // HEVC Main (1) or Range Extensions (4).
                input
                    .SetUINT32(&MF_MT_MPEG2_PROFILE, if main_420 { 1 } else { 4 })
                    .map_err(native)?;
                transform.SetInputType(0, &input, 0).map_err(native)?;
                let output = if main_420 {
                    Self::output_type(&transform, true)?
                } else {
                    transform.GetOutputAvailableType(0, 0).map_err(native)?
                };
                transform.SetOutputType(0, &output, 0).map_err(native)?;
                if let Ok(attributes) = transform.GetOutputStreamAttributes(0) {
                    let _ = attributes.SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, 6);
                }
                transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .map_err(native)?;
                transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                    .map_err(native)?;
                Ok((transform, activation, manager, device, converter))
            }
        })()?;
        Ok(Self {
            transform,
            activation,
            converter,
            _manager: manager,
            _device: device,
            size,
            main_420,
            full_range: true,
            verified: false,
            _runtime: runtime,
        })
    }

    pub fn push(&mut self, data: &[u8], timestamp: i64) -> Result<Vec<Arc<Frame>>> {
        if data.is_empty() || data.len() > native_hevc::MAX_INPUT_BYTES {
            return Err(Error::Display(
                "D3D11 HEVC input exceeds its size limit".into(),
            ));
        }
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32).map_err(native)?;
            let mut destination = ptr::null_mut();
            buffer.Lock(&mut destination, None, None).map_err(native)?;
            ptr::copy_nonoverlapping(data.as_ptr(), destination, data.len());
            buffer.Unlock().map_err(native)?;
            buffer.SetCurrentLength(data.len() as u32).map_err(native)?;
            let sample = MFCreateSample().map_err(native)?;
            sample.AddBuffer(&buffer).map_err(native)?;
            sample.SetSampleTime(timestamp).map_err(native)?;
            sample.SetSampleDuration(10_000_000 / 60).map_err(native)?;
            self.transform.ProcessInput(0, &sample, 0).map_err(native)?;
        }
        self.output()
    }

    pub fn drain(&mut self) -> Result<Vec<Arc<Frame>>> {
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(native)?;
        }
        self.output()
    }

    pub fn reset(&mut self) -> Result<()> {
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)
                .map_err(native)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(native)?;
        }
        Ok(())
    }

    fn output_type(transform: &IMFTransform, main_420: bool) -> Result<IMFMediaType> {
        let expected = if main_420 {
            MFVideoFormat_NV12
        } else {
            MFVideoFormat_AYUV
        };
        unsafe {
            for index in 0..64 {
                let output = match transform.GetOutputAvailableType(0, index) {
                    Ok(output) => output,
                    Err(_) => break,
                };
                if output.GetGUID(&MF_MT_SUBTYPE).map_err(native)? == expected {
                    return Ok(output);
                }
            }
        }
        let format = if main_420 { "4:2:0 NV12" } else { "4:4:4 AYUV" };
        Err(Error::Display(format!(
            "The Windows HEVC decoder cannot provide 8-bit {format} output on this adapter"
        )))
    }

    fn verify_output(&mut self, output: &IMFMediaType) -> Result<()> {
        unsafe {
            let dimensions = output.GetUINT64(&MF_MT_FRAME_SIZE).map_err(native)?;
            let coded = Extent::new((dimensions >> 32) as u32, dimensions as u32)?;
            self.size = if self.main_420 {
                nv12_size(output, coded)?
            } else {
                coded
            };
            self.full_range = output
                .GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE)
                .unwrap_or(MFNominalRange_0_255.0 as u32)
                == MFNominalRange_0_255.0 as u32;
            self.verified = true;
        }
        Ok(())
    }

    fn output(&mut self) -> Result<Vec<Arc<Frame>>> {
        let mut frames = Vec::new();
        for _ in 0..64 {
            let mut output = MFT_OUTPUT_DATA_BUFFER::default();
            let mut status = 0;
            let result = unsafe {
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut output), &mut status)
            };
            let sample = unsafe { ManuallyDrop::take(&mut output.pSample) };
            drop(unsafe { ManuallyDrop::take(&mut output.pEvents) });
            match result {
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(frames),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let media_type = Self::output_type(&self.transform, self.main_420)?;
                    unsafe {
                        self.transform
                            .SetOutputType(0, &media_type, 0)
                            .map_err(native)?;
                    }
                    self.verify_output(&media_type)?;
                    continue;
                }
                Err(error) => return Err(native(error)),
                Ok(()) => (),
            }
            if !self.verified {
                // Main can produce the requested NV12 format without a stream-change event.
                let current = unsafe { self.transform.GetOutputCurrentType(0) }.map_err(native)?;
                if !self.main_420
                    || unsafe { current.GetGUID(&MF_MT_SUBTYPE) }.map_err(native)?
                        != MFVideoFormat_NV12
                {
                    return Err(Error::Display(
                        "The hardware decoder did not verify its output format".into(),
                    ));
                }
                self.verify_output(&current)?;
            }
            let sample = sample.ok_or_else(|| {
                Error::Display("The hardware decoder returned no video surface".into())
            })?;
            unsafe {
                let dxgi: IMFDXGIBuffer = sample
                    .GetBufferByIndex(0)
                    .map_err(native)?
                    .cast()
                    .map_err(native)?;
                let mut resource = ptr::null_mut();
                dxgi.GetResource(&ID3D11Texture2D::IID, &mut resource)
                    .map_err(native)?;
                let texture = ID3D11Texture2D::from_raw(resource);
                let mut error = [0; 512];
                let frame = nhg_converter_frame(
                    self.converter.0.as_ptr(),
                    texture.as_raw(),
                    dxgi.GetSubresourceIndex().map_err(native)?,
                    self.size.width,
                    self.size.height,
                    i32::from(self.full_range),
                    sample.as_raw(),
                    error.as_mut_ptr(),
                    error.len(),
                );
                if let Some(frame) = NonNull::new(frame) {
                    frames.push(Frame::from_native(frame)?);
                } else if error[0] != 0 {
                    return Err(conversion_error(&error));
                }
            }
        }
        Err(Error::Display(
            "The hardware decoder exceeded its output-progress limit".into(),
        ))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.activation.ShutdownObject();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn nv12_crops_padding_without_accepting_invalid_rectangles() {
        let coded = super::Extent::new(4112, 2672).unwrap();
        let mut area = super::MFVideoArea::default();
        area.Area.cx = 4112;
        area.Area.cy = 2658;
        assert_eq!(
            super::visible_size(coded, area).unwrap(),
            super::Extent::new(4112, 2658).unwrap()
        );
        for height in [-2, 0, 2659, 2674] {
            area.Area.cy = height;
            assert!(super::visible_size(coded, area).is_err());
        }
        area.Area.cy = 2658;
        area.OffsetY.value = 2;
        assert!(super::visible_size(coded, area).is_err());
    }

    #[test]
    #[ignore = "requires a Windows HEVC decoder and an NV12-capable GPU"]
    fn main_420_gpu_pixels_and_recovery() {
        let size = crate::geometry::Extent::new(2560, 1440).unwrap();
        let (mut decoder, adapter) = super::super::Decoder::main_420(size).unwrap();
        let sample =
            include_bytes!("../../../crates/native-hevc/tests/data/quadrants420_1440p.hevc");
        let mut software = native_hevc::Decoder::new().unwrap();
        let reference = software.push(sample, 0).unwrap().remove(0);
        for timestamp in [0, 166_667] {
            let frames = decoder.push(sample, timestamp).unwrap();
            assert_eq!(
                frames.len(),
                1,
                "an independently decodable frame should display immediately"
            );
            let frame = &frames[0];
            assert_eq!(frame.size, size);
            let rgba = frame.read_rgba().unwrap();
            for (x, y) in [(100, 100), (1800, 100), (100, 1200), (1800, 1200)] {
                let i = (y * 2560 + x) * 4;
                for channel in i..i + 4 {
                    assert!(
                        rgba[channel].abs_diff(reference.rgba[channel]) <= 2,
                        "pixel at {x},{y}: GPU {:?}, CPU {:?}",
                        &rgba[i..i + 4],
                        &reference.rgba[i..i + 4]
                    );
                }
            }
            decoder.reset().unwrap();
        }
        println!("{adapter}: 2560x1440 decoder-bound NV12, pixels and reset verified");
    }

    #[test]
    #[ignore = "manual integrated GPU decode and pixel-conformance check"]
    fn integrated_gpu_preserves_real_444_pixels_and_recovery() {
        let adapter = super::super::adapters()
            .unwrap()
            .into_iter()
            .find(|adapter| matches!(adapter.vendor_id, 0x8086 | 0x1002))
            .expect("Intel or AMD adapter");
        let mut decoder = super::Decoder::new(
            adapter.index,
            crate::geometry::Extent::new(3840, 2160).unwrap(),
        )
        .unwrap();
        let sample = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/crates/native-hevc/tests/data/quadrants444_4k.hevc"
        ));
        let mut frames = decoder.push(sample, 17).unwrap();
        assert_eq!(
            frames.len(),
            1,
            "A complete integrated-GPU picture must not wait for another frame or EOS"
        );
        frames.extend(decoder.drain().unwrap());
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].size.width, frames[0].size.height), (3840, 2160));
        let rgba = frames[0].read_rgba().unwrap();
        let mut software = native_hevc::Decoder::new().unwrap();
        let reference = software.push(sample, 17).unwrap().remove(0);
        for (x, y) in [(100, 100), (3000, 100), (100, 1800), (3000, 1800)] {
            let offset = (y * 3840 + x) * 4;
            for channel in 0..4 {
                assert!(
                    rgba[offset + channel].abs_diff(reference.rgba[offset + channel]) <= 1,
                    "D3D11 pixel mismatch at {x},{y}, channel {channel}: {} vs {}",
                    rgba[offset + channel],
                    reference.rgba[offset + channel]
                );
            }
        }
        decoder.reset().unwrap();
        let mut replacement = decoder.push(sample, 18).unwrap();
        replacement.extend(decoder.drain().unwrap());
        assert_eq!(replacement.len(), 1);
        assert_eq!(frames[0].read_rgba().unwrap(), rgba);
        decoder.reset().unwrap();
        let started = std::time::Instant::now();
        let mut submitted = 0;
        let mut decoded = 0;
        while started.elapsed() < std::time::Duration::from_secs(3) {
            let output = decoder.push(sample, 19 + submitted).unwrap();
            decoded += output.len();
            for frame in output {
                std::hint::black_box(frame.read_rgba().unwrap());
            }
            submitted += 1;
        }
        decoded += decoder.drain().unwrap().len();
        assert_eq!(decoded, submitted as usize);
        println!(
            "Integrated GPU workload process {}: {} 4K frames in {:.3}s ({:.1} FPS including GPU conversion/readback)",
            std::process::id(),
            decoded,
            started.elapsed().as_secs_f64(),
            decoded as f64 / started.elapsed().as_secs_f64()
        );
        println!(
            "{}: actual D3D11 HEVC 4:4:4 decode, GPU color conversion, and recovery passed",
            adapter.name
        );
    }
}
