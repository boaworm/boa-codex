//! Reads bounded attachments from the client-facing host.

use std::io;
use std::io::Read;
use std::path::Path;

use codex_utils_image::MAX_PROMPT_IMAGE_INPUT_BYTES;
use codex_utils_image::PromptImageMode;
use codex_utils_image::data_url_from_bytes;
use codex_utils_image::load_for_prompt_bytes;

use codex_protocol::models::AudioReference;
use codex_protocol::models::ImageDetail;
use codex_protocol::models::ImageReference;
use codex_protocol::models::MAX_PROMPT_AUDIO_INPUT_BYTES;
use codex_protocol::user_input::UserInput;

/// Snapshots local image and audio input into portable, validated data URLs.
pub fn snapshot_local_user_input(input: &mut UserInput) -> io::Result<()> {
    match input {
        UserInput::LocalImage { path, detail } => {
            let image_detail = *detail;
            let mode = match image_detail {
                Some(ImageDetail::Original) => PromptImageMode::Original,
                Some(ImageDetail::Auto | ImageDetail::Low | ImageDetail::High) | None => {
                    PromptImageMode::ResizeToFit
                }
            };
            let file_bytes = read_local_image_bytes(path)?;
            let image = load_for_prompt_bytes(path, file_bytes, mode).map_err(io::Error::other)?;
            *input = UserInput::Image {
                image: ImageReference::Inline {
                    image_url: image.into_data_url(),
                },
                detail: image_detail,
            };
        }
        UserInput::LocalAudio { path } => {
            *input = UserInput::Audio {
                audio: AudioReference::Inline {
                    audio_url: read_local_audio_url(path)?,
                },
            };
        }
        _ => {}
    }
    Ok(())
}

/// Reads a bounded client-local audio file into a data URL.
pub(super) fn read_local_audio_url(path: &Path) -> io::Result<String> {
    let bytes = read_bounded_local_media(path, MAX_PROMPT_AUDIO_INPUT_BYTES, "audio")?;
    audio_data_url_for_path(path, &bytes)
}

/// `bytes` read from `path` as a data URL, with the format check and the size bound
/// [`read_local_audio_url`] applies. Split out so the bytes can be read through the
/// sandboxed file helper once the confinement has been checked.
pub fn audio_data_url_for_path(path: &Path, bytes: &[u8]) -> io::Result<String> {
    let mime = audio_mime_for_path(path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unsupported audio format"))?;
    check_bounded(bytes, MAX_PROMPT_AUDIO_INPUT_BYTES, "audio")?;
    Ok(data_url_from_bytes(mime, bytes))
}

pub(super) fn read_local_image_bytes(path: &Path) -> io::Result<Vec<u8>> {
    read_bounded_local_media(path, MAX_PROMPT_IMAGE_INPUT_BYTES, "image")
}

/// `bytes` read from a local image, checked against the same bound
/// [`read_local_image_bytes`] applies, for a caller that read them elsewhere.
pub fn image_bytes_for_prompt(bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    check_bounded(&bytes, MAX_PROMPT_IMAGE_INPUT_BYTES, "image")?;
    Ok(bytes)
}

fn read_bounded_local_media(path: &Path, max_bytes: usize, kind: &str) -> io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > max_bytes as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{kind} input exceeds {max_bytes} bytes"),
        ));
    }

    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    check_bounded(&bytes, max_bytes, kind)?;
    Ok(bytes)
}

fn check_bounded(bytes: &[u8], max_bytes: usize, kind: &str) -> io::Result<()> {
    if bytes.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{kind} input exceeds {max_bytes} bytes"),
        ));
    }
    Ok(())
}

pub fn audio_mime_for_path(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("wav") {
        Some("audio/wav")
    } else if extension.eq_ignore_ascii_case("mp3") {
        Some("audio/mpeg")
    } else if extension.eq_ignore_ascii_case("m4a") {
        Some("audio/mp4")
    } else if extension.eq_ignore_ascii_case("webm") {
        Some("audio/webm")
    } else if extension.eq_ignore_ascii_case("ogg") {
        Some("audio/ogg")
    } else {
        None
    }
}

#[cfg(test)]
#[path = "local_media_tests.rs"]
mod tests;
