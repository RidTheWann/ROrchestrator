//! Transcription over Gemini's Live WebSocket
//! (`open-sse/handlers/geminiLiveStt.js`).

use super::media::{Failure, encode};
use super::stt_audio::{MAX_AUDIO_SECONDS, decode_pcm};
use super::transcriptions::{File, Upload};
use crate::chat::reply::Reply;
use futures_util::{SinkExt, StreamExt};
use jsval::num::parse_number;
use jsval::{Js, JsMut, Value, js_string, json, stringify, trim};
use rorchestrator_exec::http::websocket;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, frame::coding::CloseCode};

const SAMPLE_RATE: usize = 16_000;
const PCM: &str = "audio/pcm;rate=16000";
const CHUNK_BYTES: usize = 16_384;
const PATH: &str = "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

fn failed(message: impl Into<String>) -> Failure {
    Failure::new(502, message)
}

fn no_setup() -> Failure {
    Failure::new(504, "Gemini Live timed out waiting for setupComplete")
}

/// `transcribeGeminiLive`, answered as `sttCore.js` does.
pub async fn transcribe(base_url: &str, token: &str, model: &str, form: &Upload, file: &File) -> Result<Reply, Failure> {
    let bytes = &file.bytes;
    if bytes.is_empty() {
        return Err(Failure::new(400, "Empty audio file"));
    }
    let pcm = if file.audio_type().replace(char::is_whitespace, "") == PCM {
        if !bytes.len().is_multiple_of(2) || bytes.len() > MAX_AUDIO_SECONDS * SAMPLE_RATE * 2 {
            return Err(Failure::new(400, "Invalid PCM audio length"));
        }
        bytes.to_vec()
    } else {
        decode_pcm(bytes, SAMPLE_RATE).await?
    };
    let field = |k: &str, default: &str| match trim(form.get(k)) {
        "" => default.to_string(),
        v => v.to_string(),
    };
    let wait = |k: &str, default: f64| {
        let n = parse_number(&field(k, ""));
        Duration::from_millis(if n.is_finite() && n > 0.0 { n.min(300_000.0) } else { default } as u64)
    };
    let mut instruction = field("prompt", "Transcribe the spoken audio verbatim.");
    let language = field("language", "");
    if !language.is_empty() {
        instruction.push_str(&format!(" Language: {language}."));
    }
    let transcribes_only = model.starts_with("gemini-3.5-transcribe-live");
    let mut setup = json!({
        "model": format!("models/{model}"),
        "generationConfig": {"responseModalities": [if transcribes_only { "TEXT" } else { "AUDIO" }]},
        "inputAudioTranscription": {},
    });
    if !transcribes_only {
        let text = field("system_instruction", &instruction);
        setup.set("systemInstruction", json!({"parts": [{"text": text}]}));
    }
    let mut url = url::Url::parse(base_url).map_err(|_| failed("Invalid URL"))?;
    let _ = url.set_scheme("https");
    url.set_path(PATH);
    url.query_pairs_mut().clear().append_pair("key", token);

    let deadline = Instant::now() + wait("setup_timeout_ms", 10_000.0);
    let socket = timeout_at(deadline, websocket(url.as_str())).await.map_err(|_| no_setup())?;
    let socket = socket.map_err(|_| failed("Gemini Live websocket connection failed"))?;
    let mut ws = WebSocketStream::from_raw_socket(socket, Role::Client, None).await;
    let heard = talk(&mut ws, &json!({"setup": setup}), deadline, &pcm, wait("turn_timeout_ms", 60_000.0)).await;
    tokio::spawn(timeout(Duration::from_secs(5), async move {
        let _ = ws.close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })).await;
        // Reading on also answers a close from the other side.
        while let Some(Ok(_)) = ws.next().await {}
    }));
    let chunks = heard?;

    let mut out = json!({"text": chunks.concat()});
    if trim(form.get("response_format")).eq_ignore_ascii_case("verbose_json") {
        // The frames carry no times, so none are made up.
        let segments = chunks.iter().enumerate().map(|(id, text)| json!({"id": id, "text": text}));
        out.set("segments", segments.collect::<Vec<_>>());
    }
    Ok(Reply::json(200, &out))
}

type Socket = WebSocketStream<rorchestrator_exec::http::Upgraded>;

/// How a socket ended before the transcript was complete.
enum End {
    Closed(u16),
    Error(Failure),
}

fn closed(end: End) -> Failure {
    match end {
        End::Closed(code) => failed(format!("Gemini Live socket closed before completion (code {code})")),
        End::Error(f) => f,
    }
}

/// The next JSON frame.
async fn next(ws: &mut (impl futures_util::Stream<Item = Result<Message, impl Sized>> + Unpin)) -> Result<Value, End> {
    loop {
        let frame = match ws.next().await {
            Some(Ok(Message::Text(text))) => jsval::parse(&text),
            Some(Ok(Message::Close(frame))) => return Err(End::Closed(frame.map_or(1005, |f| f.code.into()))),
            // The JS does not read binary frames.
            Some(Ok(_)) => None,
            Some(Err(_)) | None => return Err(End::Closed(1006)),
        };
        let Some(frame) = frame else { continue };
        let error = frame.at("error");
        if error.truthy() {
            let status = error.at("status");
            let status = if status.truthy() { format!(" ({})", js_string(status)) } else { String::new() };
            let message = error.at("message");
            let message = if message.truthy() { js_string(message) } else { "unknown".into() };
            return Err(End::Error(failed(format!("Gemini Live error{status}: {message}"))));
        }
        return Ok(frame);
    }
}

/// Sets the session up, then sends the audio while collecting the transcript.
async fn talk(ws: &mut Socket, setup: &Value, deadline: Instant, pcm: &[u8], turn: Duration) -> Result<Vec<String>, Failure> {
    let (mut tx, mut rx) = ws.split();
    tx.send(Message::text(stringify(setup))).await.map_err(|_| failed("Gemini Live setup could not be sent"))?;
    while !timeout_at(deadline, next(&mut rx)).await.map_err(|_| no_setup())?.map_err(closed)?.at("setupComplete").truthy() {}

    let mut chunks: Vec<String> = Vec::new();
    let send = async {
        let audio = pcm.chunks(CHUNK_BYTES).map(|c| json!({"audio": {"mimeType": PCM, "data": encode(c)}}));
        for input in audio.chain([json!({"audioStreamEnd": true})]) {
            if tx.send(Message::text(stringify(&json!({"realtimeInput": input})))).await.is_err() {
                break;
            }
        }
        // What the other side has to say comes on the reading half.
        std::future::pending::<()>().await
    };
    let receive = async {
        loop {
            match next(&mut rx).await {
                Ok(frame) => {
                    let content = frame.at("serverContent");
                    let delta = content.at("inputTranscription").at("text").text();
                    if !trim(delta).is_empty() {
                        chunks.push(delta.to_string());
                    }
                    if content.at("turnComplete").truthy() {
                        return Ok(());
                    }
                }
                // Part of a transcript is better than none.
                Err(End::Closed(1000)) if !chunks.is_empty() => return Ok(()),
                Err(end) => return Err(closed(end)),
            }
        }
    };
    tokio::select! {
        done = receive => done?,
        () = send => {}
        () = sleep(turn) => return Err(Failure::new(504, "Gemini Live transcription timed out")),
    }
    Ok(chunks)
}
