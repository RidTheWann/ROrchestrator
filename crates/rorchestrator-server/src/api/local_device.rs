//! Speech of the computer the server runs on
//! (`open-sse/handlers/ttsProviders/localDevice.js`): macOS `say`, Windows SAPI
//! for the list of voices, and `ffmpeg`.

use jsval::{Js, Value, env::random_bytes, json, or, re, trim};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use tokio::process::Command;

/// `execFile(program, args)`: what it wrote to stdout.
async fn run(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let out = command.output().await.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("spawn {program} ENOENT"),
        _ => format!("spawn {program}: {e}"),
    })?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(format!("Command failed: {program} {}\n{stderr}", args.join(" ")))
}

static VOICES: OnceLock<Vec<Value>> = OnceLock::new();

/// `fetchLocalDeviceVoices()`: empty when this computer has none.
pub async fn voices() -> Vec<Value> {
    if let Some(known) = VOICES.get() {
        return known.clone();
    }
    let found = if cfg!(windows) { windows_voices().await } else { mac_voices().await };
    found.map_or_else(|_| Vec::new(), |v| VOICES.get_or_init(|| v).clone())
}

fn voice(name: &str, locale: &str, separator: char, gender: &str) -> Value {
    let mut parts = locale.split(separator);
    let (lang, country) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    json!({
        "id": name, "name": name, "locale": locale.replacen('-', "_", 1),
        "lang": lang, "country": country, "gender": gender,
    })
}

async fn mac_voices() -> Result<Vec<Value>, String> {
    let out = run("say", &["-v", "?"]).await?;
    let line = re!(r"^([^\s].*?)\s{2,}([a-z]{2}_[A-Z]{2})");
    let out = String::from_utf8_lossy(&out);
    Ok(out.split('\n').filter_map(|l| line.exec(l)).map(|m| voice(trim(m.s(1)), m.s(2), '_', "")).collect())
}

async fn windows_voices() -> Result<Vec<Value>, String> {
    const SCRIPT: &str = "Add-Type -AssemblyName System.Speech; \
        $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
        $s.GetInstalledVoices() | ForEach-Object { $v = $_.VoiceInfo; \
        [PSCustomObject]@{ Name=$v.Name; Culture=$v.Culture.Name; Gender=$v.Gender } } \
        | ConvertTo-Json -Compress";
    let args = ["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", SCRIPT];
    let out = run("powershell.exe", &args).await?;
    Ok(parse_windows_voices(&String::from_utf8_lossy(&out)))
}

fn parse_windows_voices(out: &str) -> Vec<Value> {
    let raw = jsval::parse(trim(out)).unwrap_or_default();
    // A single voice is not wrapped in a list.
    let list = if raw.is_object() { std::slice::from_ref(&raw) } else { raw.items() };
    let default = Value::from("en-US");
    list.iter()
        .map(|v| {
            let gender = match (v.at("Gender").as_i64(), v.at("Gender").text()) {
                (Some(1), _) | (_, "Male") => "Male",
                (Some(2), _) | (_, "Female") => "Female",
                _ => "",
            };
            voice(v.at("Name").text(), or(v.at("Culture"), &default).text(), '-', gender)
        })
        .collect()
}

/// Removed with everything in it, also when the client hangs up.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("{prefix}{}", hex::encode(random_bytes(8))));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir)?;
        Ok(TempDir(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `synthesizeMacOrWin(text, voiceId)`: an MP3.
pub async fn synthesize(text: &str, voice: &str) -> Result<Vec<u8>, String> {
    let dir = TempDir::new("tts-").map_err(|e| e.to_string())?;
    let path = |name: &str| dir.0.join(name).to_string_lossy().into_owned();
    let (aiff, mp3) = (path("out.aiff"), path("out.mp3"));
    // `say` takes text that starts with a dash for an option; one of them reads a file aloud.
    let text = if text.starts_with('-') { format!(" {text}") } else { text.to_string() };
    let mut args = vec!["-o", &aiff, &text];
    if !voice.is_empty() {
        args.splice(0..0, ["-v", voice]);
    }
    run("say", &args).await?;
    run("ffmpeg", &["-y", "-i", &aiff, "-codec:a", "libmp3lame", "-qscale:a", "4", &mp3]).await?;
    std::fs::read(&mp3).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_voices_of_windows() {
        let one = r#"{"Name":"Microsoft Zira Desktop","Culture":"en-US","Gender":2}"#;
        let zira = json!({
            "id": "Microsoft Zira Desktop", "name": "Microsoft Zira Desktop", "locale": "en_US",
            "lang": "en", "country": "US", "gender": "Female",
        });
        assert_eq!(parse_windows_voices(one), vec![zira.clone()]);
        let two = parse_windows_voices(&format!(r#"[{one},{{"Name":"X","Gender":"Male"}}]"#));
        assert_eq!(two[0], zira);
        assert_eq!(two[1].at("gender"), "Male");
        assert_eq!(two[1].at("locale"), "en_US");
        assert!(parse_windows_voices("").is_empty());
    }
}
