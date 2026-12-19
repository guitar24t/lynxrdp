//! The computer's sound, played here (MS-RDPEA).
//!
//! Playback is IronRDP's `cpal` player, which decodes ADPCM and PCM, keeps a
//! steady buffer and follows the default output device. Windows prefers to
//! send AAC, which that player decodes only on Windows (with Media
//! Foundation); everywhere else AAC is decoded here, with symphonia, and the
//! player is handed plain PCM. Every format either can play is advertised,
//! in the server's order, and Windows picks by the bandwidth it measures:
//! PCM on a fast network, AAC on a slow one.
//!
//! Windows only redirects sound when the device redirection channel is open,
//! so it is opened too, with no devices (a lesson from WRHS).

use ironrdp_connector::ClientConnector;

use crate::target::RdpTarget;

/// Whether to ask Windows for sound.
pub(crate) fn enabled(target: &RdpTarget) -> bool {
    cfg!(feature = "sound") && target.sound
}

/// The channels sound needs.
#[cfg(feature = "sound")]
pub(crate) fn channels(connector: ClientConnector, target: &RdpTarget) -> ClientConnector {
    if !enabled(target) {
        return connector;
    }
    connector
        .with_static_channel(ironrdp_rdpsnd::client::Rdpsnd::new(Box::new(
            match &target.sound_probe {
                Some(probe) => player::Player::probe(std::sync::Arc::clone(probe)),
                None => player::Player::new(),
            },
        )))
        .with_static_channel(ironrdp_rdpdr::Rdpdr::new(
            Box::new(ironrdp_rdpdr::NoopRdpdrBackend),
            target.client_name.clone(),
        ))
}

#[cfg(not(feature = "sound"))]
pub(crate) fn channels(connector: ClientConnector, _target: &RdpTarget) -> ClientConnector {
    connector
}

#[cfg(feature = "sound")]
mod player {
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use ironrdp_rdpsnd::client::RdpsndClientHandler;
    use ironrdp_rdpsnd::pdu::{AudioFormat, AudioFormatFlags, PitchPdu, VolumePdu, WaveFormat};
    use ironrdp_rdpsnd_native::cpal::RdpsndBackend;

    use super::aac::AacDecoder;

    pub(crate) struct Player {
        inner: Box<dyn RdpsndClientHandler>,
        /// AAC is decoded here rather than by `inner`: everywhere but
        /// Windows, whose player has Media Foundation, and always when
        /// probing, whose stand-in player takes only PCM.
        aac_here: bool,
        /// The AAC stream being decoded here, with the format it arrives
        /// in and the PCM format it is played as.
        aac: Option<(AudioFormat, AacDecoder, AudioFormat)>,
    }

    impl std::fmt::Debug for Player {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Player")
        }
    }

    impl Player {
        pub(crate) fn new() -> Self {
            Self {
                inner: Box::new(RdpsndBackend::new()),
                aac_here: !cfg!(windows),
                aac: None,
            }
        }

        /// Decode, but count the samples instead of playing them.
        pub(crate) fn probe(samples: Arc<AtomicU64>) -> Self {
            Self {
                inner: Box::new(Probe { samples }),
                aac_here: true,
                aac: None,
            }
        }
    }

    /// A player that plays nothing: it takes 16-bit PCM and counts it.
    #[derive(Debug)]
    struct Probe {
        samples: Arc<AtomicU64>,
    }

    impl RdpsndClientHandler for Probe {
        fn get_formats(&self) -> &[AudioFormat] {
            &[]
        }

        fn choose_formats(&self, server_formats: &[AudioFormat]) -> Vec<AudioFormat> {
            server_formats
                .iter()
                .filter(|format| format.format == WaveFormat::PCM && format.bits_per_sample == 16)
                .cloned()
                .collect()
        }

        fn wave(&mut self, _format: &AudioFormat, _ts: u32, data: Cow<'_, [u8]>) {
            self.samples
                .fetch_add(data.len() as u64 / 2, Ordering::Relaxed);
        }

        fn set_volume(&mut self, _volume: VolumePdu) {}

        fn set_pitch(&mut self, _pitch: PitchPdu) {}

        fn close(&mut self) {}
    }

    impl Player {
        fn decoded_here(&self, format: &AudioFormat) -> bool {
            self.aac_here && format.format == WaveFormat::AAC_MS && AacDecoder::supports(format)
        }
    }

    impl RdpsndClientHandler for Player {
        fn get_flags(&self) -> AudioFormatFlags {
            self.inner.get_flags()
        }

        fn get_formats(&self) -> &[AudioFormat] {
            self.inner.get_formats()
        }

        fn choose_formats(&self, server_formats: &[AudioFormat]) -> Vec<AudioFormat> {
            let playable = self.inner.choose_formats(server_formats);
            server_formats
                .iter()
                .filter(|format| self.decoded_here(format) || playable.contains(format))
                .cloned()
                .collect()
        }

        fn wave(&mut self, format: &AudioFormat, ts: u32, data: Cow<'_, [u8]>) {
            if !self.decoded_here(format) {
                self.inner.wave(format, ts, data);
                return;
            }
            if self
                .aac
                .as_ref()
                .is_none_or(|(current, _, _)| current != format)
            {
                match AacDecoder::new(format) {
                    Ok(decoder) => {
                        let pcm = AudioFormat {
                            format: WaveFormat::PCM,
                            n_channels: format.n_channels,
                            n_samples_per_sec: format.n_samples_per_sec,
                            n_avg_bytes_per_sec: format.n_samples_per_sec
                                * u32::from(format.n_channels)
                                * 2,
                            n_block_align: format.n_channels * 2,
                            bits_per_sample: 16,
                            data: None,
                        };
                        self.aac = Some((format.clone(), decoder, pcm));
                    }
                    Err(error) => {
                        log::warn!("AAC sound could not be decoded: {error}");
                        return;
                    }
                }
            }
            let Some((_, decoder, pcm)) = self.aac.as_mut() else {
                return;
            };
            match decoder.decode(&data) {
                Ok(samples) if !samples.is_empty() => {
                    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                    let pcm = pcm.clone();
                    self.inner.wave(&pcm, ts, Cow::Owned(bytes));
                }
                Ok(_) => {}
                Err(error) => log::debug!("an AAC frame did not decode: {error}"),
            }
        }

        fn playback_latency(&self) -> Duration {
            self.inner.playback_latency()
        }

        fn set_volume(&mut self, volume: VolumePdu) {
            self.inner.set_volume(volume);
        }

        fn set_pitch(&mut self, pitch: PitchPdu) {
            self.inner.set_pitch(pitch);
        }

        fn close(&mut self) {
            self.aac = None;
            self.inner.close();
        }
    }
}

/// AAC-LC decoding, for platforms whose player does not.
#[cfg(feature = "sound")]
pub(crate) mod aac {
    use anyhow::{anyhow, bail, Result};
    use ironrdp_rdpsnd::pdu::AudioFormat;
    use symphonia_codec_aac::AacDecoder as Inner;
    use symphonia_core::audio::{Channels, SampleBuffer};
    use symphonia_core::codecs::{CodecParameters, Decoder as _, DecoderOptions, CODEC_TYPE_AAC};
    use symphonia_core::formats::Packet;

    pub(crate) struct AacDecoder {
        inner: Inner,
        samples: Option<SampleBuffer<i16>>,
    }

    /// The sampling frequencies an AudioSpecificConfig can name by index.
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];

    /// The AAC-LC AudioSpecificConfig (ISO 14496-3 1.6.2.1) for `rate` and
    /// `channels`. Windows offers AAC without one -- `WAVE_FORMAT_AAC_MS`
    /// with no extra bytes, sending raw frames -- so it is built from the
    /// format, as WRHS does for the browser.
    pub(crate) fn audio_specific_config(rate: u32, channels: u16) -> Option<[u8; 2]> {
        let index = RATES.iter().position(|&r| r == rate)? as u16;
        if !(1..=2).contains(&channels) {
            return None;
        }
        // audioObjectType 2 (AAC LC), 5 bits; samplingFrequencyIndex, 4;
        // channelConfiguration, 4; GASpecificConfig's three flags, 0.
        let bits = (2 << 11) | (index << 7) | (channels << 3);
        Some(bits.to_be_bytes())
    }

    impl AacDecoder {
        pub(crate) fn supports(format: &AudioFormat) -> bool {
            audio_specific_config(format.n_samples_per_sec, format.n_channels).is_some()
        }

        pub(crate) fn new(format: &AudioFormat) -> Result<Self> {
            // A format with HEAACWAVEINFO extra bytes carries its own
            // AudioSpecificConfig after the 12 bytes of those fields.
            let config = match format.data.as_deref() {
                Some(extra) if extra.len() > 12 => extra[12..].to_vec(),
                _ => audio_specific_config(format.n_samples_per_sec, format.n_channels)
                    .ok_or_else(|| anyhow!("unsupported AAC format: {format:?}"))?
                    .to_vec(),
            };
            let channels = if format.n_channels == 1 {
                Channels::FRONT_CENTRE
            } else {
                Channels::FRONT_LEFT | Channels::FRONT_RIGHT
            };
            let mut params = CodecParameters::new();
            params
                .for_codec(CODEC_TYPE_AAC)
                .with_sample_rate(format.n_samples_per_sec)
                .with_channels(channels)
                .with_extra_data(config.into_boxed_slice());
            let inner = Inner::try_new(&params, &DecoderOptions::default())?;
            Ok(Self {
                inner,
                samples: None,
            })
        }

        /// One frame -- raw, or behind an ADTS header -- to interleaved
        /// 16-bit samples.
        pub(crate) fn decode(&mut self, frame: &[u8]) -> Result<&[i16]> {
            let frame = strip_adts(frame)?;
            let packet = Packet::new_from_slice(0, 0, 1024, frame);
            let decoded = self.inner.decode(&packet)?;
            let spec = *decoded.spec();
            let capacity = decoded.capacity() as u64;
            let needed = decoded.capacity() * spec.channels.count();
            if self
                .samples
                .as_ref()
                .is_none_or(|buffer| buffer.capacity() < needed)
            {
                self.samples = Some(SampleBuffer::new(capacity, spec));
            }
            let Some(buffer) = self.samples.as_mut() else {
                unreachable!("made above")
            };
            buffer.copy_interleaved_ref(decoded);
            Ok(buffer.samples())
        }
    }

    /// The raw frame behind an ADTS header, if it has one.
    fn strip_adts(frame: &[u8]) -> Result<&[u8]> {
        if frame.len() >= 7 && frame[0] == 0xff && frame[1] & 0xf0 == 0xf0 {
            let protection_absent = frame[1] & 1 == 1;
            let header = if protection_absent { 7 } else { 9 };
            if frame.len() < header {
                bail!("a truncated ADTS frame");
            }
            return Ok(&frame[header..]);
        }
        Ok(frame)
    }
}

#[cfg(all(test, feature = "sound"))]
mod tests {
    use super::aac::{audio_specific_config, AacDecoder};
    use ironrdp_rdpsnd::pdu::{AudioFormat, WaveFormat};

    #[test]
    fn the_audio_specific_config_names_lc_rate_and_channels() {
        // AAC LC, 44.1 kHz (index 4), stereo: 0x1210, as every encoder writes it.
        assert_eq!(audio_specific_config(44_100, 2), Some([0x12, 0x10]));
        assert_eq!(audio_specific_config(48_000, 1), Some([0x11, 0x88]));
        assert_eq!(audio_specific_config(44_101, 2), None);
        assert_eq!(audio_specific_config(44_100, 6), None);
    }

    /// The test server's tone -- real AAC-LC frames of 440 Hz, as Windows
    /// sends them, raw -- decodes to a 440 Hz tone.
    #[test]
    fn windows_style_raw_aac_decodes_to_the_tone() {
        let format = AudioFormat {
            format: WaveFormat::AAC_MS,
            n_channels: 2,
            n_samples_per_sec: 44_100,
            n_avg_bytes_per_sec: 12_000,
            n_block_align: 4,
            bits_per_sample: 16,
            data: None,
        };
        let mut decoder = AacDecoder::new(&format).unwrap();
        let mut left = Vec::new();
        for frame in lynxrdp_rdp_testserver::aac_frames() {
            let samples = decoder.decode(&frame).unwrap();
            left.extend(samples.iter().step_by(2).copied());
        }
        // Skip the decoder's start-up, then count rising zero crossings.
        let steady = &left[4096..];
        let crossings = steady.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        let seconds = steady.len() as f64 / 44_100.0;
        let frequency = crossings as f64 / seconds;
        assert!((430.0..450.0).contains(&frequency), "{frequency} Hz");
        let peak = steady.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak > 5_000, "audible: peak {peak}");
    }
}
