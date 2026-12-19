//! H.264 decoding with VideoToolbox, on macOS and iOS.
//!
//! The graphics pipeline hands over each picture's NAL units, as an Annex B
//! byte stream (or with 4-byte lengths, from servers that followed IronRDP's
//! earlier documentation). VideoToolbox wants the parameter sets once, in a
//! format description, and the rest of each picture with 4-byte lengths in a
//! sample buffer. Pictures are decoded synchronously, one in, one out: Remote
//! Desktop's encoders send no B-frames, so nothing waits to be reordered.
//!
//! The picture goes back as YUV 4:2:0 planes, as coded, and IronRDP converts
//! them with the colour transform MS-RDPEGFX specifies -- which is also what
//! lets AVC444 work, as it recombines two pictures' planes. VideoToolbox's
//! own output format is the decoder's native one (bi-planar 4:2:0), so the
//! samples are the coded values, not a conversion of them.

use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use std::sync::Mutex;

use ironrdp_egfx::annex_b::NalUnits;
use ironrdp_egfx::decode::{DecodedFrame, DecoderError, DecoderResult, H264Decoder, Yuv420Frame};
use objc2_core_foundation::{kCFAllocatorNull, CFRetained};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
};
use objc2_core_video::{
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_420YpCbCr8Planar,
    CVImageBuffer, CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession,
};

/// What the output callback leaves for the call that decoded.
type Output = Mutex<Option<Result<Yuv420Frame, String>>>;

pub(crate) struct VideoToolboxDecoder {
    session: Option<CFRetained<VTDecompressionSession>>,
    format: Option<CFRetained<CMFormatDescription>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    /// Boxed so the callback's pointer to it stays put.
    output: Box<Output>,
}

// The session and format description are used from one thread at a time,
// the graphics pipeline's; VideoToolbox's objects may move between threads.
unsafe impl Send for VideoToolboxDecoder {}

impl VideoToolboxDecoder {
    pub(crate) fn new() -> DecoderResult<Self> {
        Ok(Self {
            session: None,
            format: None,
            sps: None,
            pps: None,
            output: Box::new(Mutex::new(None)),
        })
    }

    /// Make the session for the current parameter sets.
    fn start(&mut self) -> DecoderResult<()> {
        self.stop();
        let (Some(sps), Some(pps)) = (&self.sps, &self.pps) else {
            return Err(DecoderError::msg("no H.264 parameter sets yet"));
        };
        let pointers = [NonNull::from(&sps[0]), NonNull::from(&pps[0])];
        let sizes = [sps.len(), pps.len()];
        let mut format: *const CMFormatDescription = ptr::null();
        let status = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                None,
                2,
                NonNull::from(&pointers[0]),
                NonNull::from(&sizes[0]),
                4 as c_int,
                NonNull::from(&mut format),
            )
        };
        let format = NonNull::new(format.cast_mut())
            .filter(|_| status == 0)
            .ok_or_else(|| {
                DecoderError::msg(format!(
                    "VideoToolbox refused the parameter sets ({status})"
                ))
            })?;
        let format = unsafe { CFRetained::from_raw(format) };

        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(decoded),
            decompressionOutputRefCon: ptr::from_ref::<Output>(&self.output).cast_mut().cast(),
        };
        let mut session: *mut VTDecompressionSession = ptr::null_mut();
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                None,
                None,
                &callback,
                NonNull::from(&mut session),
            )
        };
        let session = NonNull::new(session)
            .filter(|_| status == 0)
            .ok_or_else(|| {
                DecoderError::msg(format!("VideoToolbox would not start a decoder ({status})"))
            })?;
        self.session = Some(unsafe { CFRetained::from_raw(session) });
        self.format = Some(format);
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(session) = self.session.take() {
            unsafe { session.invalidate() };
        }
        self.format = None;
    }

    fn decode_planes(&mut self, data: &[u8]) -> DecoderResult<Yuv420Frame> {
        // The picture's NAL units with 4-byte lengths, as VideoToolbox takes
        // them; parameter sets go to the format description instead.
        let mut sample = Vec::with_capacity(data.len() + 16);
        let mut parameters_changed = false;
        for unit in nal_units(data) {
            match unit[0] & 0x1f {
                7 => {
                    if self.sps.as_deref() != Some(unit) {
                        self.sps = Some(unit.to_vec());
                        parameters_changed = true;
                    }
                }
                8 => {
                    if self.pps.as_deref() != Some(unit) {
                        self.pps = Some(unit.to_vec());
                        parameters_changed = true;
                    }
                }
                // An access unit delimiter tells VideoToolbox nothing.
                9 => {}
                _ => {
                    let length = u32::try_from(unit.len())
                        .map_err(|_| DecoderError::msg("NAL unit too long"))?;
                    sample.extend_from_slice(&length.to_be_bytes());
                    sample.extend_from_slice(unit);
                }
            }
        }
        if parameters_changed || self.session.is_none() {
            self.start()?;
        }
        if sample.is_empty() {
            return Err(DecoderError::msg("an H.264 update with no picture in it"));
        }
        let (Some(session), Some(format)) = (&self.session, &self.format) else {
            return Err(DecoderError::msg("no H.264 decoder"));
        };

        // The block buffer borrows `sample`, which outlives the synchronous
        // decode below.
        let mut block: *mut CMBlockBuffer = ptr::null_mut();
        let status = unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                sample.as_mut_ptr().cast(),
                sample.len(),
                kCFAllocatorNull,
                ptr::null(),
                0,
                sample.len(),
                // Nothing to assure: the memory is ours, and there.
                0,
                NonNull::from(&mut block),
            )
        };
        let block = NonNull::new(block)
            .filter(|_| status == 0)
            .ok_or_else(|| DecoderError::msg(format!("no block buffer ({status})")))?;
        let block = unsafe { CFRetained::from_raw(block) };
        let size = sample.len();
        let mut buffer: *mut CMSampleBuffer = ptr::null_mut();
        let status = unsafe {
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(format),
                1,
                0,
                ptr::null(),
                1,
                &size,
                NonNull::from(&mut buffer),
            )
        };
        let buffer = NonNull::new(buffer)
            .filter(|_| status == 0)
            .ok_or_else(|| DecoderError::msg(format!("no sample buffer ({status})")))?;
        let buffer = unsafe { CFRetained::from_raw(buffer) };

        *self.output.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut info = VTDecodeInfoFlags::empty();
        let status = unsafe {
            session.decode_frame(
                &buffer,
                VTDecodeFrameFlags::empty(),
                ptr::null_mut(),
                &mut info,
            )
        };
        unsafe { session.wait_for_asynchronous_frames() };
        if status != 0 {
            // The session may be unusable now; the next picture starts anew.
            self.stop();
            return Err(DecoderError::msg(format!(
                "VideoToolbox could not decode the picture ({status})"
            )));
        }
        drop(sample);
        match self.output.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(Ok(frame)) => Ok(frame),
            Some(Err(why)) => Err(DecoderError::msg(why)),
            None => Err(DecoderError::msg("VideoToolbox decoded no picture")),
        }
    }
}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        self.stop();
    }
}

impl H264Decoder for VideoToolboxDecoder {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        Ok(self.decode_planes(data)?.to_rgba())
    }

    fn decode_yuv420(&mut self, data: &[u8]) -> DecoderResult<Yuv420Frame> {
        self.decode_planes(data)
    }

    fn supports_yuv420(&self) -> bool {
        true
    }

    fn reset(&mut self) {
        self.stop();
        self.sps = None;
        self.pps = None;
    }
}

/// The NAL units of `data`: Annex B when it starts with a start code, else
/// 4-byte big-endian lengths.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    if data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]) {
        return NalUnits::new(data)
            .filter(|unit| !unit.is_empty())
            .collect();
    }
    let mut units = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        let length = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let Some(unit) = rest.get(4..4 + length) else {
            break;
        };
        if !unit.is_empty() {
            units.push(unit);
        }
        rest = &rest[4 + length..];
    }
    units
}

/// VideoToolbox's output callback: copy the picture's planes out.
unsafe extern "C-unwind" fn decoded(
    refcon: *mut c_void,
    _source: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _presentation: CMTime,
    _duration: CMTime,
) {
    let output = unsafe { &*refcon.cast::<Output>() };
    let result = match NonNull::new(image) {
        Some(image) if status == 0 => planes(unsafe { image.as_ref() }),
        _ => Err(format!(
            "VideoToolbox could not decode the picture ({status})"
        )),
    };
    *output.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
}

/// The planes of a decoded picture, tightly packed.
fn planes(buffer: &CVPixelBuffer) -> Result<Yuv420Frame, String> {
    let width = CVPixelBufferGetWidth(buffer);
    let height = CVPixelBufferGetHeight(buffer);
    let (w16, h16) = (
        u16::try_from(width).map_err(|_| "picture too wide")?,
        u16::try_from(height).map_err(|_| "picture too tall")?,
    );
    let chroma_width = width.div_ceil(2);
    let chroma_height = height.div_ceil(2);
    let format = CVPixelBufferGetPixelFormatType(buffer);
    if unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) } != 0 {
        return Err(String::from("the decoded picture could not be read"));
    }
    let plane = |index: usize| -> (*const u8, usize) {
        (
            CVPixelBufferGetBaseAddressOfPlane(buffer, index)
                .cast::<u8>()
                .cast_const(),
            CVPixelBufferGetBytesPerRowOfPlane(buffer, index),
        )
    };
    let copy = |(base, stride): (*const u8, usize), row_bytes: usize, rows: usize| -> Vec<u8> {
        let mut out = Vec::with_capacity(row_bytes * rows);
        for row in 0..rows {
            let line = unsafe { core::slice::from_raw_parts(base.add(row * stride), row_bytes) };
            out.extend_from_slice(line);
        }
        out
    };
    let result = match format {
        f if f == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            || f == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange =>
        {
            let (luma, chroma) = (plane(0), plane(1));
            if luma.0.is_null() || chroma.0.is_null() {
                Err(String::from("the decoded picture has no planes"))
            } else {
                let y = copy(luma, width, height);
                let interleaved = copy(chroma, chroma_width * 2, chroma_height);
                let (mut u, mut v) = (
                    Vec::with_capacity(interleaved.len() / 2),
                    Vec::with_capacity(interleaved.len() / 2),
                );
                for pair in interleaved.as_chunks::<2>().0 {
                    u.push(pair[0]);
                    v.push(pair[1]);
                }
                Ok((y, u, v))
            }
        }
        f if f == kCVPixelFormatType_420YpCbCr8Planar => {
            let (luma, cb, cr) = (plane(0), plane(1), plane(2));
            if luma.0.is_null() || cb.0.is_null() || cr.0.is_null() {
                Err(String::from("the decoded picture has no planes"))
            } else {
                Ok((
                    copy(luma, width, height),
                    copy(cb, chroma_width, chroma_height),
                    copy(cr, chroma_width, chroma_height),
                ))
            }
        }
        other => Err(format!(
            "VideoToolbox returned pixel format {other:#x}, not 4:2:0"
        )),
    };
    unsafe { CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) };
    let (y, u, v) = result?;
    Yuv420Frame::new(w16, h16, y, width, u, v, chroma_width).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_units_are_found_in_either_framing() {
        let annex_b = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 4, 5, 6,
        ];
        let units = nal_units(&annex_b);
        assert_eq!(
            units,
            vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4, 5, 6][..]]
        );
        let avc = [0, 0, 0, 3, 0x67, 1, 2, 0, 0, 0, 2, 0x68, 3, 0, 0, 0, 9];
        let units = nal_units(&avc);
        assert_eq!(
            units,
            vec![&[0x67, 1, 2][..], &[0x68, 3][..]],
            "a truncated unit is dropped"
        );
    }

    #[test]
    fn garbage_is_an_error_not_a_crash() {
        let mut decoder = VideoToolboxDecoder::new().unwrap();
        assert!(
            decoder.decode_yuv420(&[0, 0, 1, 0x65, 1, 2, 3]).is_err(),
            "no parameter sets"
        );
        assert!(decoder
            .decode_yuv420(&[0, 0, 1, 0x67, 0xff, 0, 0, 1, 0x68, 0xff, 0, 0, 1, 0x65, 1])
            .is_err());
        assert!(decoder.decode_yuv420(&[]).is_err());
    }
}
