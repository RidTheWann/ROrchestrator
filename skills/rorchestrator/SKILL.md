---
name: rorchestrator
description: Entry point for ROrchestrator — local/remote AI gateway with OpenAI-compatible REST for chat, image, video, TTS, STT, embeddings, web search, web fetch. Use when the user mentions ROrchestrator, RORCHESTRATOR_URL, or wants AI without writing provider boilerplate. This skill covers setup + indexes capability skills; fetch the relevant capability SKILL.md from the URLs below when needed.
---

# ROrchestrator

Local/remote AI gateway exposing OpenAI-compatible REST. One key, many providers, auto-fallback.

## Setup

```bash
export RORCHESTRATOR_URL="http://localhost:20128"      # or VPS / tunnel URL
export RORCHESTRATOR_KEY="sk-..."                      # from Dashboard → Connect → Address and keys
```

All requests: `${RORCHESTRATOR_URL}/v1/...` with header `Authorization: Bearer ${RORCHESTRATOR_KEY}` (omit only if the API key requirement is off).

Verify: `curl $RORCHESTRATOR_URL/api/health` → `{"ok":true}`

## Discover models

```bash
curl $RORCHESTRATOR_URL/v1/models                  # chat/LLM (default)
curl $RORCHESTRATOR_URL/v1/models/image            # image-gen
curl $RORCHESTRATOR_URL/v1/models/tts              # text-to-speech
curl $RORCHESTRATOR_URL/v1/models/embedding        # embeddings
curl $RORCHESTRATOR_URL/v1/models/web              # web search + fetch (entries have `kind` field)
curl $RORCHESTRATOR_URL/v1/models/stt              # speech-to-text
curl $RORCHESTRATOR_URL/v1/models/image-to-text    # vision
```

Media lists only have services that are connected in the dashboard. Use `data[].id` as `model` field in requests. Combos appear with `owned_by:"combo"`.

Response shape:
```json
{ "object": "list", "data": [
  { "id": "openai/gpt-5", "object": "model", "owned_by": "openai", "created": 1735000000 },
  { "id": "tavily/search", "object": "model", "kind": "webSearch", "owned_by": "tavily", "created": 1735000000 }
]}
```

## Capability skills

When the user needs a specific capability, fetch that skill's `SKILL.md` from its raw URL:

| Capability | Raw URL |
|---|---|
| Chat / code-gen | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-chat/SKILL.md |
| Image generation | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-image/SKILL.md |
| Video generation | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-video/SKILL.md |
| Text-to-speech | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-tts/SKILL.md |
| Speech-to-text | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-stt/SKILL.md |
| Embeddings | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-embeddings/SKILL.md |
| Web search | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-web-search/SKILL.md |
| Web fetch (URL → markdown) | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-web-fetch/SKILL.md |

## Errors

- 401 `Missing API key` → set/refresh `RORCHESTRATOR_KEY` (Dashboard → Connect → Address and keys)
- 400 `No credentials for provider` → connect that service first (Dashboard → Connect)
- 400 `Invalid model format` → check `model` exists in `/v1/models/<kind>`
- 503 `All accounts unavailable` → wait `retry-after` or add another provider account
