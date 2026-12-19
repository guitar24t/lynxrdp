//! H.264 decoders for the graphics pipeline, one per platform.
//!
//! Windows sends video, and on recent versions most of the desktop, as
//! H.264 when the client can decode it, and RemoteFX Progressive, ClearCodec
//! or planar bitmaps when it cannot. Each platform decodes with what it has:
//!
//! * Windows: Media Foundation's decoder, through IronRDP's own wrapper.
//! * macOS and iOS: VideoToolbox (`vt.rs`).
//! * Linux and the rest: OpenH264, built from source into the client.
//!
//! A decoder that will not start leaves the pipeline without H.264, and
//! the graphics pipeline then advertises only what it can paint.

use ironrdp_egfx::decode::H264Decoder;

/// Makes a decoder for each stream the pipeline needs, or `None` when this
/// platform has none.
pub(crate) type Factory = std::sync::Arc<dyn Fn() -> Option<Box<dyn H264Decoder>> + Send + Sync>;

pub(crate) fn factory() -> Option<Factory> {
    platform()
}

/// Whether this machine can decode H.264 for the graphics pipeline: a
/// decoder of this platform's kind starts. Windows without Media Foundation
/// (Windows Server without its Media Foundation feature, the "N" editions
/// without the Media Feature Pack) cannot, and gets the other codecs.
pub fn available() -> bool {
    factory().and_then(|make| make()).is_some()
}

#[cfg(windows)]
fn platform() -> Option<Factory> {
    use ironrdp_egfx_native::{MediaFoundationH264Decoder, YuvMatrix};
    Some(std::sync::Arc::new(|| {
        start("Media Foundation", || {
            MediaFoundationH264Decoder::new(YuvMatrix::Bt601Limited)
        })
    }))
}

#[cfg(target_vendor = "apple")]
fn platform() -> Option<Factory> {
    Some(std::sync::Arc::new(|| {
        start("VideoToolbox", crate::vt::VideoToolboxDecoder::new)
    }))
}

#[cfg(not(any(windows, target_vendor = "apple")))]
fn platform() -> Option<Factory> {
    // OpenH264 hands the pipeline YUV planes, which it converts with the
    // transform MS-RDPEGFX specifies; the decoder's own default matrix,
    // BT.709 full range, is the graphics pipeline's for anything it converts.
    use ironrdp_egfx::decode::OpenH264Decoder;
    Some(std::sync::Arc::new(|| {
        start("OpenH264", OpenH264Decoder::new)
    }))
}

fn start<D: H264Decoder + 'static>(
    name: &str,
    make: impl FnOnce() -> ironrdp_egfx::decode::DecoderResult<D>,
) -> Option<Box<dyn H264Decoder>> {
    match make() {
        Ok(decoder) => Some(Box::new(decoder)),
        Err(error) => {
            log::warn!("the {name} H.264 decoder did not start, so the desktop is sent without it: {error}");
            None
        }
    }
}
