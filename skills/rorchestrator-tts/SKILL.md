---
name: rorchestrator-tts
description: Text-to-speech via ROrchestrator /v1/audio/speech using OpenAI / ElevenLabs / Gemini / Edge TTS / Google TTS / MiniMax / Grok / Inworld / Fish Audio voices. Use when the user wants to convert text to speech, generate audio, voiceover, narrate, or read text aloud.
---

# ROrchestrator — Text-to-Speech

Requires `RORCHESTRATOR_URL` (and `RORCHESTRATOR_KEY` if auth enabled). See https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator/SKILL.md for setup.

## Discover

```bash
# 1) List models
curl $RORCHESTRATOR_URL/v1/models/tts | jq '.data[].id'
# 2) Per-model metadata
curl "$RORCHESTRATOR_URL/v1/models/info?id=openai/tts-1"
# 3) List voices (elevenlabs, edge-tts, deepgram, inworld, local-device). Optional ?lang=vi
curl "$RORCHESTRATOR_URL/v1/audio/voices?provider=edge-tts&lang=vi" | jq '.data[].model'
```

`model` field in `/v1/audio/speech` = voice ID directly or model and voice (e.g. `edge-tts/vi-VN-HoaiMyNeural`, `el/<voice_id>`, `openai/tts-1/alloy`).

## Endpoint

`POST $RORCHESTRATOR_URL/v1/audio/speech`

| Field | Required | Notes |
|---|---|---|
| `model` | yes | voice ID from `/v1/models/tts` |
| `input` | yes | text to speak |

Query `?response_format=mp3` (default, raw bytes) or `?response_format=json` (`{audio: base64, format}`).

## Examples

Save MP3:

```bash
curl -X POST "$RORCHESTRATOR_URL/v1/audio/speech" \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"openai/tts-1/alloy","input":"Hello world"}' \
  --output speech.mp3
```

JS (save file):

```js
import { writeFile } from "node:fs/promises";
const r = await fetch(`${process.env.RORCHESTRATOR_URL}/v1/audio/speech`, {
  method: "POST",
  headers: { "Authorization": `Bearer ${process.env.RORCHESTRATOR_KEY}`, "Content-Type": "application/json" },
  body: JSON.stringify({ model: "edge-tts/vi-VN-HoaiMyNeural", input: "Xin chào" }),
});
await writeFile("speech.mp3", Buffer.from(await r.arrayBuffer()));
```

## Response shape

Default → raw audio bytes (Content-Type `audio/mp3`).

`?response_format=json`:
```json
{ "audio": "SUQzBAAAA...", "format": "mp3" }
```

## Provider quirks (model format)

| Provider | `model` format | Notes |
|---|---|---|
| `openai` | `tts-1/alloy` (model/voice) or just voice | Default model `gpt-4o-mini-tts` |
| `elevenlabs` | `<model_id>/<voice_id>` or `<voice_id>` | Default model `eleven_flash_v2_5`; list voices in Dashboard |
| `openrouter` | `openai/gpt-4o-mini-tts/alloy` | Streamed via chat-completions audio modality |
| `edge-tts` | voice id e.g. `vi-VN-HoaiMyNeural` | **noAuth**; default `vi-VN-HoaiMyNeural` |
| `google-tts` | language code e.g. `en`, `vi` | **noAuth** |
| `local-device` | OS voice name (`say -v ?` / SAPI) | **noAuth**; needs `ffmpeg` |
| `gemini` | `gemini-2.5-flash-preview-tts/Kore` (model/voice) or just voice | Default voice `Kore` |
| `xai` | `grok-tts/<voice>` | API key only, not a subscription |
| `minimax`, `nvidia`, `inworld`, `fish-audio` | `model/voice` | Provider-specific auth header |
| `ollama-local` | `phonon/<voice>` | Local Ollama; answers in WAV |
| `selfhosted-tts` | `kokoro/<voice>` | Your own OpenAI-compatible server |
