use std::io::{Cursor, ErrorKind};
use std::iter::from_fn;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use maki_lua_macro::{lua_class, lua_fn, lua_table};
use maki_providers::{AudioMediaType, AudioSource};
use mlua::{Buffer, Lua, Result as LuaResult};
use symphonia::core::codecs::audio::{
    CODEC_ID_NULL_AUDIO,
    well_known::{CODEC_ID_OPUS, CODEC_ID_VORBIS},
};
use symphonia::core::errors::Error;
use symphonia::core::formats::{
    FormatReader,
    well_known::{FORMAT_ID_ISOMP4, FORMAT_ID_MKV, FORMAT_ID_MP3, FORMAT_ID_OGG, FORMAT_ID_WAVE},
};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::units::TimeBase;
use symphonia::default::get_probe;
use tokio::task::spawn_blocking;

use super::util::pair::{Pair, pair, try_pair};

const MAX_DURATION_MS: u64 = 20 * 60 * 1000;
// More than twice the number of 2.5 ms Opus packets in twenty minutes.
const MAX_PACKETS: usize = 1_000_000;
const TOO_LONG: &str = "Audio exceeds the 20 minute limit";
const TOO_LARGE: &str = "Audio exceeds the 50 MiB data URL limit after Base64 encoding";
const INVALID: &str = "Invalid or truncated audio file";
const UNSUPPORTED: &str =
    "Expected WAV, MP3, M4A, WebM or Ogg audio. Wrap raw PCM in a WAV file first";
const NON_AUDIO: &str = "Expected audio only, found a video or unsupported track";
const UNKNOWN_DURATION: &str = "Cannot determine audio duration";

pub(crate) struct LuaAudio(pub(crate) AudioSource);

fn check_size(media_type: AudioMediaType, len: usize) -> Result<(), &'static str> {
    if len > media_type.max_raw_bytes() {
        Err(TOO_LARGE)
    } else {
        Ok(())
    }
}

fn milliseconds(base: TimeBase, ticks: u64) -> Result<u64, &'static str> {
    let ms = (u128::from(ticks) * u128::from(base.numer.get()) * 1000)
        .div_ceil(u128::from(base.denom.get()));
    if ms > u128::from(MAX_DURATION_MS) {
        return Err(TOO_LONG);
    }
    Ok(ms as u64)
}

// A live WebM segment has an unknown size. Symphonia reports UnexpectedEof even
// for complete live recordings, so check the element boundaries before accepting it.
fn webm_element<'a>(input: &mut &'a [u8]) -> Option<(&'a [u8], Option<&'a [u8]>)> {
    let id_len = input.first()?.leading_zeros() as usize + 1;
    let (id, rest) = input.split_at_checked(id_len)?;
    let size_len = rest.first()?.leading_zeros() as usize + 1;
    if id_len > 4 || size_len > 8 {
        return None;
    }
    let (size, rest) = rest.split_at_checked(size_len)?;
    let mask = (1u64 << (7 * size_len)) - 1;
    let len = size.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b)) & mask;
    if len == mask {
        *input = rest;
        return Some((id, None));
    }
    let (body, rest) = rest.split_at_checked(usize::try_from(len).ok()?)?;
    *input = rest;
    Some((id, Some(body)))
}

fn valid_webm(mut bytes: &[u8]) -> bool {
    const HEADER: &[u8] = b"\x1a\x45\xdf\xa3";
    const DOC_TYPE: &[u8] = b"\x42\x82";
    const SEGMENT: &[u8] = b"\x18\x53\x80\x67";
    const CLUSTER: &[u8] = b"\x1f\x43\xb6\x75";
    let Some((HEADER, Some(mut header))) = webm_element(&mut bytes) else {
        return false;
    };
    if !from_fn(|| webm_element(&mut header))
        .any(|(id, value)| id == DOC_TYPE && value == Some(b"webm"))
    {
        return false;
    }
    let Some((SEGMENT, segment)) = webm_element(&mut bytes) else {
        return false;
    };
    let mut elements = segment.unwrap_or(bytes);
    while !elements.is_empty() {
        match webm_element(&mut elements) {
            Some((CLUSTER, _) | (_, Some(_))) => (),
            _ => return false,
        }
    }
    true
}

fn container(reader: &dyn FormatReader, bytes: &[u8]) -> Result<AudioMediaType, &'static str> {
    match reader.format_info().format {
        FORMAT_ID_WAVE if bytes.starts_with(b"RIFF") => {
            let (_, rest) = bytes.split_first_chunk::<4>().ok_or(INVALID)?;
            let (size, _) = rest.split_first_chunk::<4>().ok_or(INVALID)?;
            let size = u32::from_le_bytes(*size);
            if u64::from(size) + 8 > bytes.len() as u64 {
                return Err(INVALID);
            }
            Ok(AudioMediaType::Wav)
        }
        FORMAT_ID_MP3 if bytes.starts_with(b"ID3") || bytes.starts_with(&[0xff]) => {
            Ok(AudioMediaType::Mp3)
        }
        FORMAT_ID_ISOMP4
            if bytes.get(4..8) == Some(b"ftyp") && bytes.get(8..12) != Some(b"qt  ") =>
        {
            Ok(AudioMediaType::M4a)
        }
        FORMAT_ID_MKV if valid_webm(bytes) => Ok(AudioMediaType::Webm),
        FORMAT_ID_OGG if bytes.starts_with(b"OggS") => Ok(AudioMediaType::Ogg),
        _ => Err(UNSUPPORTED),
    }
}

fn inspect(bytes: &[u8], max_packets: usize) -> Result<(AudioMediaType, u64), &'static str> {
    let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut reader = get_probe()
        .probe(
            &Default::default(),
            stream,
            Default::default(),
            Default::default(),
        )
        .map_err(|_| UNSUPPORTED)?;
    let media_type = container(reader.as_ref(), bytes)?;
    check_size(media_type, bytes.len())?;
    let mut tracks = Vec::new();
    for track in reader.tracks() {
        let audio = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .ok_or(NON_AUDIO)?;
        if audio.codec == CODEC_ID_NULL_AUDIO
            || audio.sample_rate.unwrap_or_default() == 0
            || (media_type == AudioMediaType::Webm
                && !matches!(audio.codec, CODEC_ID_OPUS | CODEC_ID_VORBIS))
        {
            return Err(NON_AUDIO);
        }
        tracks.push((track.id, track.time_base.ok_or(UNKNOWN_DURATION)?));
    }
    let info = reader.media_info();
    let declared = info
        .duration
        .zip(info.time_base)
        .filter(|(duration, _)| duration.get() > 0)
        .map(|(duration, base)| milliseconds(base, duration.get()))
        .transpose()?;
    let mut end_ms = 0;
    let mut remaining = bytes.len();
    let mut last_mp3 = None;
    for index in 0.. {
        let packet = match reader.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(Error::IoError(e))
                if media_type == AudioMediaType::Webm && e.kind() == ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(_) => return Err(INVALID),
        };
        if index == max_packets {
            return Err(UNKNOWN_DURATION);
        }
        if packet.data.is_empty() {
            return Err(INVALID);
        }
        remaining = remaining.checked_sub(packet.data.len()).ok_or(INVALID)?;
        let &(_, base) = tracks
            .iter()
            .find(|(id, _)| *id == packet.track_id)
            .ok_or(NON_AUDIO)?;
        let end = packet.pts.checked_add(packet.dur).ok_or(INVALID)?.get();
        if end > 0 {
            end_ms = end_ms.max(milliseconds(base, end as u64)?);
        }
        if media_type == AudioMediaType::Mp3 {
            last_mp3 = Some(packet.data);
        }
    }
    // The MP3 demuxer silently discards incomplete frames at EOF. An ID3v1
    // trailer is allowed after the last complete frame.
    if let Some(frame) = last_mp3 {
        let tail = bytes.len().saturating_sub(128);
        let audio = if bytes[tail..].starts_with(b"TAG") {
            &bytes[..tail]
        } else {
            bytes
        };
        if !audio.ends_with(&frame) {
            return Err(INVALID);
        }
    }
    if end_ms == 0 {
        return Err(UNKNOWN_DURATION);
    }
    Ok((media_type, declared.unwrap_or(end_ms)))
}

/// Duration of the recording in milliseconds.
///
/// @return (integer) Duration in milliseconds.
#[lua_fn]
fn duration_ms(_lua: &Lua, this: &LuaAudio) -> LuaResult<u64> {
    Ok(this.0.duration_ms)
}

/// Get the MIME type detected from the file contents.
///
/// @return (string) Audio MIME type.
#[lua_fn]
fn media_type(_lua: &Lua, this: &LuaAudio) -> LuaResult<&'static str> {
    Ok(this.0.media_type.as_str())
}

lua_class! {
    /// Validated audio with its original encoded bytes, ready for a tool result.
    "maki.audio.Audio" => LuaAudio, AUDIO_DOCS [duration_ms, media_type]
}

/// Validate an audio file without transcoding it. Recordings must fit within
/// 20 minutes and 50 MiB including the Base64 data URL prefix.
///
/// @param bytes buffer Complete WAV, MP3, M4A, WebM or Ogg file.
/// @return (maki.audio.Audio?, string?) Audio handle or `(nil, err)` on failure.
#[lua_fn]
async fn decode(_lua: Lua, bytes: Buffer) -> LuaResult<Pair<LuaAudio>> {
    try_pair!(check_size(AudioMediaType::Wav, bytes.len()));
    let bytes = bytes.to_vec();
    let result = try_pair!(
        spawn_blocking(move || {
            inspect(&bytes, MAX_PACKETS).map(|(kind, duration)| {
                LuaAudio(AudioSource::new(
                    kind,
                    BASE64.encode(bytes).into(),
                    duration,
                ))
            })
        })
        .await
    );
    Ok(pair(result))
}

lua_table! {
    /// Validate audio files and inspect their duration and MIME type.
    "maki.audio" => pub(crate) fn create_audio_table(), DOCS [decode]
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use maki_providers::AudioMediaType;
    use mlua::{AnyUserData, Function, Lua};
    use symphonia::core::units::TimeBase;
    use test_case::test_case;

    use super::{
        BASE64, LuaAudio, MAX_DURATION_MS, MAX_PACKETS, NON_AUDIO, TOO_LARGE, TOO_LONG,
        UNKNOWN_DURATION, UNSUPPORTED, check_size, create_audio_table, inspect, milliseconds,
    };

    // 120 ms mono tones. The WebM was muxed live, with no duration header.
    const WAV: &[u8] = include_bytes!("../../tests/fixtures/audio/tone.wav");
    const MP3: &[u8] = include_bytes!("../../tests/fixtures/audio/tone.mp3");
    const M4A: &[u8] = include_bytes!("../../tests/fixtures/audio/tone.m4a");
    const WEBM: &[u8] = include_bytes!("../../tests/fixtures/audio/tone.webm");
    const OGG: &[u8] = include_bytes!("../../tests/fixtures/audio/tone.ogg");
    const VIDEO_MP4: &[u8] = include_bytes!("../../tests/fixtures/audio/video.mp4");
    const VIDEO_WEBM: &[u8] = include_bytes!("../../tests/fixtures/audio/video.webm");

    #[test_case(WAV, AudioMediaType::Wav; "pcm_wav")]
    #[test_case(MP3, AudioMediaType::Mp3; "id3_mp3")]
    #[test_case(M4A, AudioMediaType::M4a; "aac_m4a")]
    #[test_case(WEBM, AudioMediaType::Webm; "live_opus_webm")]
    #[test_case(OGG, AudioMediaType::Ogg; "opus_ogg")]
    #[tokio::test]
    async fn original_bytes_survive_lua(bytes: &[u8], kind: AudioMediaType) {
        let lua = Lua::new();
        lua.globals()
            .set("audio", create_audio_table(&lua).unwrap())
            .unwrap();
        let (handle, mime, duration): (AnyUserData, String, u64) = lua
            .load(
                r#"
            local handle, err = audio.decode(...)
            assert(handle and not err, err)
            return handle, handle:media_type(), handle:duration_ms()
        "#,
            )
            .call_async(lua.create_buffer(bytes).unwrap())
            .await
            .unwrap();
        let source = &handle.borrow::<LuaAudio>().unwrap().0;
        assert_eq!(mime, kind.as_str());
        assert!((120..=160).contains(&duration), "{duration}");
        assert_eq!(BASE64.decode(source.data.as_bytes()).unwrap(), bytes);
    }

    #[test_case(VIDEO_MP4; "mp4")]
    #[test_case(VIDEO_WEBM; "webm")]
    #[tokio::test]
    async fn rejects_video_with_audio_track(bytes: &[u8]) {
        let lua = Lua::new();
        let decode = create_audio_table(&lua)
            .unwrap()
            .get::<Function>("decode")
            .unwrap();
        let (audio, err): (Option<AnyUserData>, String) = decode
            .call_async(lua.create_buffer(bytes).unwrap())
            .await
            .unwrap();
        assert!(audio.is_none());
        assert_eq!(err, NON_AUDIO);
    }

    #[test_case(WAV; "wav")]
    #[test_case(MP3; "mp3")]
    #[test_case(M4A; "m4a")]
    #[test_case(WEBM; "webm")]
    #[test_case(OGG; "ogg")]
    fn rejects_truncated_files(bytes: &[u8]) {
        for len in [bytes.len() / 2, bytes.len() - 1] {
            assert!(inspect(&bytes[..len], MAX_PACKETS).is_err(), "{len}");
        }
    }

    #[test]
    fn scan_cannot_accept_a_partial_recording() {
        assert_eq!(inspect(WEBM, 1), Err(UNKNOWN_DURATION));
    }

    #[test_case(b""; "empty")]
    #[test_case(b"RIFF"; "short_riff")]
    #[test_case(b"RIFF\x10\x00\x00\x00WAVE"; "header_only")]
    #[test_case(b"fLaC\x00\x00\x00\x11"; "flac")]
    #[test_case(&[0; 1024]; "pcm")]
    fn rejects_unsupported(bytes: &[u8]) {
        assert_eq!(inspect(bytes, MAX_PACKETS), Err(UNSUPPORTED));
    }

    #[test]
    fn duration_limit_applies_to_partial_milliseconds() {
        let base = TimeBase::try_new(1, 48_000).unwrap();
        let limit = MAX_DURATION_MS * 48;
        assert_eq!(milliseconds(base, limit), Ok(MAX_DURATION_MS));
        assert_eq!(milliseconds(base, limit + 1), Err(TOO_LONG));
        assert_eq!(milliseconds(base, u64::MAX), Err(TOO_LONG));
    }

    #[test]
    fn size_limit_includes_mime_and_base64_padding() {
        for kind in AudioMediaType::ALL {
            let prefix = format!("data:{};base64,", kind.as_str());
            let limit = (50 * 1024 * 1024 - prefix.len()) / 4 * 3;
            assert_eq!(check_size(kind, limit), Ok(()));
            assert_eq!(check_size(kind, limit + 1), Err(TOO_LARGE));
        }
    }
}
