//! Audio for transcription (`open-sse/handlers/codexSttAudio.js`): `ffmpeg`
//! turns any container into 16-bit mono PCM.

use super::local_device::TempDir;
use super::media::Failure;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;
pub const MAX_AUDIO_SECONDS: usize = 120;

/// `decodePcmAudio(file, signal, sampleRate)`
pub async fn decode_pcm(audio: &[u8], sample_rate: usize) -> Result<Vec<u8>, Failure> {
    if audio.len() > MAX_AUDIO_BYTES {
        return Err(Failure::new(413, "Audio exceeds size limit"));
    }
    let broken = |e: std::io::Error| Failure::new(502, e.to_string());
    let dir = TempDir::new("rorchestrator-stt-").map_err(broken)?;
    let input = dir.0.join("input");
    std::fs::write(&input, audio).map_err(broken)?;
    let mut command = Command::new("ffmpeg");
    command
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-threads", "1"])
        // Playlists and other formats that name further files stay closed.
        .args(["-protocol_whitelist", "file,pipe", "-format_whitelist", "wav,mp3,mov,matroska,webm,ogg,flac,aac"])
        .arg("-i")
        .arg(&input)
        .args(["-map", "0:a:0", "-vn", "-t", &format!("{MAX_AUDIO_SECONDS}.01"), "-threads", "1", "-ac", "1"])
        .args(["-ar", &sample_rate.to_string(), "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Failure::new(503, "ffmpeg is required for transcription"),
        _ => Failure::new(504, "Audio conversion timed out"),
    })?;
    let max = MAX_AUDIO_SECONDS * sample_rate * 2;
    let mut pcm = Vec::new();
    let convert = async {
        if let Some(out) = child.stdout.take() {
            out.take(max as u64 + 1).read_to_end(&mut pcm).await?;
        }
        if pcm.len() > max { Ok(None) } else { child.wait().await.map(Some) }
    };
    match tokio::time::timeout(Duration::from_secs(15), convert).await {
        Ok(Ok(None)) => Err(Failure::new(400, format!("Audio duration exceeds {MAX_AUDIO_SECONDS} seconds"))),
        Ok(Ok(Some(status))) if status.success() && !pcm.is_empty() => Ok(pcm),
        _ => Err(Failure::new(400, "Invalid or unsupported audio")),
    }
}
