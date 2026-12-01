//! H.264 decoding with the decoder that ships with Windows (Media Foundation).
//!
//! This is the decoder Windows' own players use. It was chosen over a bundled software
//! decoder after a recorded iPhone session showed that one producing smeared pictures
//! while reporting no error; this one decodes the same recording cleanly.

use std::mem::ManuallyDrop;

use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode, IMFMediaBuffer, IMFSample, IMFTransform,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_SUBTYPE, MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSTARTUP_LITE, MFShutdown, MFStartup, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264,
    MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};

/// One decoded picture: a full-resolution brightness plane, and a half-resolution plane
/// holding the two colour components side by side.
pub struct Nv12<'a> {
    pub width: usize,
    pub height: usize,
    /// Bytes from one row to the next, in both planes.
    pub stride: usize,
    pub y: &'a [u8],
    pub uv: &'a [u8],
}

/// How the decoder lays a picture out in its output buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    stride: usize,
    /// Rows in the brightness plane, which can be more than are shown.
    coded_height: usize,
    /// The part of the picture that is meant to be seen.
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

pub struct MfDecoder {
    transform: IMFTransform,
    layout: Layout,
    /// The sample the decoder writes each picture into, unless it brings its own.
    output: Option<(IMFSample, IMFMediaBuffer)>,
    /// A running clock for the frames, in the decoder's units of 100 nanoseconds.
    time: i64,
}

fn describe(error: windows::core::Error) -> String {
    format!("{} ({:#010x})", error.message(), error.code().0)
}

impl MfDecoder {
    pub fn new() -> Result<Self, String> {
        // SAFETY: plain Media Foundation calls with valid arguments; the transform is
        // created, configured and used on this thread only.
        unsafe {
            // Already initialised on this thread is fine, in whichever mode.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(describe)?;
            Self::create().inspect_err(|_| {
                let _ = MFShutdown();
            })
        }
    }

    unsafe fn create() -> Result<Self, String> {
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                    .map_err(|error| format!("no H.264 decoder: {}", describe(error)))?;
            // Hand each picture over as soon as it is decoded, without holding any back.
            if let Ok(attributes) = transform.GetAttributes() {
                let _ = attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            }

            let input = MFCreateMediaType().map_err(describe)?;
            input
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(describe)?;
            input
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(describe)?;
            transform
                .SetInputType(0, &input, 0)
                .map_err(|error| format!("input type refused: {}", describe(error)))?;

            let layout = choose_output(&transform)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(describe)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(describe)?;
            Ok(Self {
                transform,
                layout,
                output: None,
                time: 0,
            })
        }
    }

    /// Decodes one access unit (Annex-B), calling `on_picture` for each picture that
    /// comes out. Returns how many came out.
    pub fn decode(
        &mut self,
        data: &[u8],
        on_picture: &mut dyn FnMut(Nv12<'_>),
    ) -> Result<usize, String> {
        // SAFETY: the buffer is locked while it is written and for no longer, and the
        // copy stays inside the length it was created with.
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32).map_err(describe)?;
            let mut target = std::ptr::null_mut();
            buffer.Lock(&mut target, None, None).map_err(describe)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
            buffer.Unlock().map_err(describe)?;
            buffer.SetCurrentLength(data.len() as u32).map_err(describe)?;

            let sample = MFCreateSample().map_err(describe)?;
            sample.AddBuffer(&buffer).map_err(describe)?;
            // The decoder only needs times that increase; a sixtieth of a second apart.
            const FRAME: i64 = 166_667;
            sample.SetSampleTime(self.time).map_err(describe)?;
            sample.SetSampleDuration(FRAME).map_err(describe)?;
            self.time += FRAME;

            let mut pictures = 0;
            loop {
                match self.transform.ProcessInput(0, &sample, 0) {
                    Ok(()) => break,
                    Err(error) if error.code() == MF_E_NOTACCEPTING => {
                        // Full: take what it has finished, then offer the frame again.
                        let taken = self.drain(on_picture)?;
                        if taken == 0 {
                            return Err("the decoder accepts no input and has no output".into());
                        }
                        pictures += taken;
                    }
                    Err(error) => return Err(format!("input refused: {}", describe(error))),
                }
            }
            Ok(pictures + self.drain(on_picture)?)
        }
    }

    /// Takes every finished picture out of the decoder.
    unsafe fn drain(&mut self, on_picture: &mut dyn FnMut(Nv12<'_>)) -> Result<usize, String> {
        unsafe {
            let mut pictures = 0;
            loop {
                let info = self.transform.GetOutputStreamInfo(0).map_err(describe)?;
                let brings_samples =
                    info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                if !brings_samples && self.output.is_none() {
                    let sample = MFCreateSample().map_err(describe)?;
                    let buffer = MFCreateMemoryBuffer(info.cbSize.max(1)).map_err(describe)?;
                    sample.AddBuffer(&buffer).map_err(describe)?;
                    self.output = Some((sample, buffer));
                }
                let ours = match (&self.output, brings_samples) {
                    (Some((sample, buffer)), false) => {
                        buffer.SetCurrentLength(0).map_err(describe)?;
                        Some(sample.clone())
                    }
                    _ => None,
                };

                let mut slots = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(ours),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let result = self.transform.ProcessOutput(0, &mut slots, &mut status);
                let produced = ManuallyDrop::take(&mut slots[0].pSample);
                drop(ManuallyDrop::take(&mut slots[0].pEvents));

                match result {
                    Ok(()) => {
                        if let Some(sample) = produced {
                            self.deliver(&sample, on_picture)?;
                            pictures += 1;
                        }
                    }
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(pictures);
                    }
                    Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        // The picture size is known now, or has changed.
                        self.layout = choose_output(&self.transform)?;
                        self.output = None;
                    }
                    Err(error) => return Err(format!("decoding failed: {}", describe(error))),
                }
            }
        }
    }

    unsafe fn deliver(
        &self,
        sample: &IMFSample,
        on_picture: &mut dyn FnMut(Nv12<'_>),
    ) -> Result<(), String> {
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().map_err(describe)?;
            let mut start = std::ptr::null_mut();
            let mut length = 0u32;
            buffer
                .Lock(&mut start, None, Some(&mut length))
                .map_err(describe)?;
            let data = std::slice::from_raw_parts(start, length as usize);

            let layout = self.layout;
            let chroma_start = layout.stride * layout.coded_height;
            let y_first = layout.top * layout.stride + layout.left;
            let uv_first = chroma_start + (layout.top / 2) * layout.stride + (layout.left & !1);
            let rows = layout.height;
            let chroma_rows = rows.div_ceil(2);
            let y_needed = y_first + (rows - 1) * layout.stride + layout.width;
            let uv_needed = uv_first + (chroma_rows - 1) * layout.stride + layout.width;
            let fits = rows > 0
                && layout.width > 0
                && layout.width <= layout.stride
                && y_needed <= chroma_start
                && uv_needed <= data.len();
            if fits {
                on_picture(Nv12 {
                    width: layout.width,
                    height: layout.height,
                    stride: layout.stride,
                    y: &data[y_first..chroma_start],
                    uv: &data[uv_first..],
                });
            }
            let _ = buffer.Unlock();
            if fits {
                Ok(())
            } else {
                Err(format!(
                    "unexpected picture layout: {layout:?} in {} bytes",
                    data.len()
                ))
            }
        }
    }
}

impl Drop for MfDecoder {
    fn drop(&mut self) {
        // SAFETY: balances the startup in `new`.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            self.output = None;
            let _ = MFShutdown();
        }
    }
}

/// Asks the decoder for NV12 output and reads how it will lay pictures out.
unsafe fn choose_output(transform: &IMFTransform) -> Result<Layout, String> {
    unsafe {
        let mut index = 0;
        loop {
            let media_type = transform
                .GetOutputAvailableType(0, index)
                .map_err(|error| format!("no NV12 output: {}", describe(error)))?;
            index += 1;
            if media_type.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_NV12) {
                continue;
            }
            transform
                .SetOutputType(0, &media_type, 0)
                .map_err(|error| format!("output type refused: {}", describe(error)))?;

            let size = media_type.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let coded_width = (size >> 32) as usize;
            let coded_height = (size & 0xFFFF_FFFF) as usize;
            let stride = media_type
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .ok()
                .map(|stride| stride as i32)
                .filter(|stride| *stride > 0)
                .map_or(coded_width, |stride| stride as usize);

            // The visible part: two fixed-point offsets, then a width and a height.
            let mut area = [0u8; 16];
            let visible = media_type
                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)
                .is_ok();
            let layout = if visible {
                Layout {
                    stride,
                    coded_height,
                    left: i16::from_le_bytes([area[2], area[3]]).max(0) as usize,
                    top: i16::from_le_bytes([area[6], area[7]]).max(0) as usize,
                    width: i32::from_le_bytes([area[8], area[9], area[10], area[11]]).max(0)
                        as usize,
                    height: i32::from_le_bytes([area[12], area[13], area[14], area[15]]).max(0)
                        as usize,
                }
            } else {
                Layout {
                    stride,
                    coded_height,
                    left: 0,
                    top: 0,
                    width: coded_width,
                    height: coded_height,
                }
            };
            return Ok(layout);
        }
    }
}
