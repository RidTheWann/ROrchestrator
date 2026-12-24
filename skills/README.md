# ROrchestrator — Agent Skills

Drop-in skills for any AI agent (Claude, Cursor, ChatGPT, custom SDK). Just **copy a link** below and paste it to your AI — it will fetch the skill and use ROrchestrator for you.

> Tip: start with the **rorchestrator** entry skill — it covers setup and links to all capability skills.

## Skills

| Capability | Copy link below and paste to your AI |
|---|---|
| **Entry / Setup** (start here) | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator/SKILL.md |
| Chat / code-gen | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-chat/SKILL.md |
| Image generation | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-image/SKILL.md |
| Video generation | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-video/SKILL.md |
| Text-to-speech | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-tts/SKILL.md |
| Speech-to-text | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-stt/SKILL.md |
| Embeddings | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-embeddings/SKILL.md |
| Web search | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-web-search/SKILL.md |
| Web fetch (URL → markdown) | https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator-web-fetch/SKILL.md |

## How to use

Paste to your AI (Claude, Cursor, ChatGPT, …):

```
Read this skill and use it: https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/skills/rorchestrator/SKILL.md
```

Then ask normally — *"generate an image of a cat"*, *"transcribe this URL"*, etc.

## Configure your shell once

```bash
export RORCHESTRATOR_URL="http://localhost:20128"   # local default, or your VPS / tunnel URL
export RORCHESTRATOR_KEY="sk-..."                   # from Dashboard → Connect → Address and keys
```

Verify: `curl $RORCHESTRATOR_URL/api/health` → `{"ok":true}`.

## Links

- Source: https://github.com/RidTheWann/ROrchestrator
- Dashboard: http://localhost:20128/dashboard
- For commands that fit your system and shell: https://github.com/RidTheWann/RGEcosystem
