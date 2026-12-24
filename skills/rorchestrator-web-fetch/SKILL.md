---
name: rorchestrator-web-fetch
description: Fetch URL → markdown / text / HTML via ROrchestrator /v1/web/fetch using Ollama Cloud / Firecrawl / Jina Reader / Tavily Extract / Exa Contents / TinyFish. Use when the user wants to scrape a webpage, extract URL content, read article, or convert a URL to markdown.
---

# ROrchestrator — Web Fetch

Requires `RORCHESTRATOR_URL` (and `RORCHESTRATOR_KEY` if auth enabled). See https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator/SKILL.md for setup.

## Discover

```bash
curl $RORCHESTRATOR_URL/v1/models/web | jq '.data[] | select(.kind=="webFetch") | .id'
# Per-provider params
curl "$RORCHESTRATOR_URL/v1/models/info?id=firecrawl/fetch"
```

IDs end in `/fetch` (e.g. `firecrawl/fetch`, `jina-reader/fetch`). A combo for web fetch chains providers with auto-fallback; use its name as `model`.

## Endpoint

`POST $RORCHESTRATOR_URL/v1/web/fetch`

| Field | Required | Notes |
|---|---|---|
| `model` (or `provider`) | yes | from `/v1/models/web` (e.g. `firecrawl` or `jina-reader`) |
| `url` | yes | URL to extract |
| `format` | no | `markdown` (default) / `text` / `html` |
| `max_characters` | no | truncate output |

## Examples

### Jina Reader
```bash
curl -X POST $RORCHESTRATOR_URL/v1/web/fetch \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"jina-reader","url":"https://github.com/RidTheWann/ROrchestrator","format":"markdown"}'
```

### Exa
```bash
curl -X POST $RORCHESTRATOR_URL/v1/web/fetch \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"exa","url":"https://example.com","format":"markdown","max_characters":0}'
```

### Firecrawl
```bash
curl -X POST $RORCHESTRATOR_URL/v1/web/fetch \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"firecrawl","url":"https://example.com","format":"markdown","max_characters":0}'
```

### Tavily
```bash
curl -X POST $RORCHESTRATOR_URL/v1/web/fetch \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"tavily","url":"https://example.com","format":"markdown","max_characters":0}'
```

### Ollama Cloud

Uses the API key from the existing `ollama` connection.

```bash
curl -X POST $RORCHESTRATOR_URL/v1/web/fetch \
  -H "Authorization: Bearer $RORCHESTRATOR_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"ollama","url":"https://example.com","format":"markdown"}'
```

JS:

```js
const r = await fetch(`${process.env.RORCHESTRATOR_URL}/v1/web/fetch`, {
  method: "POST",
  headers: { "Authorization": `Bearer ${process.env.RORCHESTRATOR_KEY}`, "Content-Type": "application/json" },
  body: JSON.stringify({ model: "fetch-combo", url: "https://example.com", format: "markdown", max_characters: 5000 }),
});
const page = await r.json();
console.log(page.title, page.content.text.length);
```

## Response shape

```json
{
  "provider": "jina-reader",
  "url": "...",
  "title": "...",
  "content": { "format": "markdown", "text": "...", "length": 1234 },
  "links": ["https://example.com/related"],
  "metadata": { "author": null, "published_at": null, "language": null },
  "usage": { "fetch_cost_usd": 0 },
  "metrics": { "response_time_ms": 850, "upstream_latency_ms": 700 }
}
```

`links` is included when the upstream provider returns discovered page links (currently Ollama Cloud and TinyFish).

## Provider quirks

| Provider | Auth | Best for |
|---|---|---|
| `firecrawl` | Bearer | JS-rendered pages, `format=markdown/html` |
| `jina-reader` | Bearer (optional) | Free tier (~1M chars/mo); fastest plain markdown |
| `tavily` | Bearer | Bulk extract; returns `raw_content` |
| `exa` | `x-api-key` | Pre-indexed pages; fast text extraction |
| `ollama` | Bearer | Markdown plus page title and discovered links; uses the Ollama Cloud key |
| `tinyfish` | `X-API-Key` | Author, date and language of the page, and its links |
