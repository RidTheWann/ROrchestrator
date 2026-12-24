---
name: rorchestrator-chat
description: Chat / code generation via ROrchestrator using OpenAI /v1/chat/completions or Anthropic /v1/messages format with streaming + auto-fallback combos. Use when the user wants to ask an LLM, generate code, summarize text, or run prompts through ROrchestrator.
---

# ROrchestrator — Chat

Requires `RORCHESTRATOR_URL` (and `RORCHESTRATOR_KEY` if auth enabled). See https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator/SKILL.md for setup.

## Endpoints

- `POST $RORCHESTRATOR_URL/v1/chat/completions` — OpenAI format
- `POST $RORCHESTRATOR_URL/v1/messages` — Anthropic format

## Discover

```bash
curl $RORCHESTRATOR_URL/v1/models | jq '.data[].id'
# Per-model metadata (contextWindow, params)
curl "$RORCHESTRATOR_URL/v1/models/info?id=openai/gpt-4o"
```

Combos (e.g. `vip`, `mycodex`) auto-fallback through multiple providers.

Effort goes in the usual field (`reasoning_effort`), or after the model: `cx/gpt-6.2-sol(max)`.

## OpenAI format

```bash
curl -X POST $RORCHESTRATOR_URL/v1/chat/completions \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"openai/gpt-5","messages":[{"role":"user","content":"Hi"}],"stream":false}'
```

JS (OpenAI SDK):

```js
import OpenAI from "openai";
const client = new OpenAI({ baseURL: `${process.env.RORCHESTRATOR_URL}/v1`, apiKey: process.env.RORCHESTRATOR_KEY });
const res = await client.chat.completions.create({
  model: "openai/gpt-5",
  messages: [{ role: "user", content: "Hi" }],
  stream: true,
});
for await (const chunk of res) process.stdout.write(chunk.choices[0]?.delta?.content || "");
```

## Anthropic format

```bash
curl -X POST $RORCHESTRATOR_URL/v1/messages \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "anthropic-version: 2023-06-01" \
  -H "Content-Type: application/json" \
  -d '{"model":"cc/claude-opus-5-6","max_tokens":1024,"messages":[{"role":"user","content":"Hi"}]}'
```

## Response shape

OpenAI (`/v1/chat/completions`):
```json
{ "id": "chatcmpl-...", "object": "chat.completion", "model": "openai/gpt-5",
  "choices": [{ "index": 0, "message": { "role": "assistant", "content": "Hello!" }, "finish_reason": "stop" }],
  "usage": { "prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10 } }
```

Streaming (`stream:true`) emits SSE: `data: {choices:[{delta:{content:"..."}}]}\n\n` ... `data: [DONE]\n\n`.

Anthropic (`/v1/messages`):
```json
{ "id": "msg_...", "type": "message", "role": "assistant", "model": "cc/claude-opus-5-6",
  "content": [{ "type": "text", "text": "Hello!" }],
  "stop_reason": "end_turn", "usage": { "input_tokens": 8, "output_tokens": 2 } }
```
