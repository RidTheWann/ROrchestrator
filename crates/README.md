# ROrchestrator in Rust

## Build and run

The [root README](../README.md#run-the-server) covers startup, passwords, relative
`DATA_DIR` upgrades, backups and BoringSSL build prerequisites (`cmake`, `perl`, `nasm`,
`libclang`/`clang`). Run `cargo build --release --locked -p rorchestrator-server`.
The Rust executable contains the HTML templates, scripts, localization dictionaries,
CSS and icons. Neither Node.js nor npm is needed for the default runtime.

## Coverage

The reference is [9Router v0.6.5 at e6214d74](https://github.com/decolua/9router/tree/e6214d74).
ROrchestrator retains its own desktop and combo strategy.

| Area | Native behavior and gaps |
|---|---|
| Gateway | Rust handles routing, translation, streaming, orchestration, fallback, SQLite, quota and scheduled refresh for supported accounts. |
| Dashboard | Server-rendered pages, in light glass, plain, or with colours, wallpaper and a pet. Includes quota, usage, combos, providers, media tests, CLI tools, MITM, proxy pools, translator and settings. |
| Agent Chat | Not from 9Router. RGEcosystem, its help with the shell of the computer, is `agent/rgecosystem.rs` with the rules and guides in `rorchestrator-server/assets/rgecosystem`. |
| CLI | Launcher, numbered terminal menus, `show`, `connect`, reset and xAI video. The terminal menus cover common actions. Tray mode and optional startup at login use the desktop executable. `rorchestrator update` installs the latest published release of this repository. |
| Auth | Password, OIDC, SAML and supported provider sign-ins. Use a trusted base URL and verify the identity provider configuration before enabling SSO. SAML signature verification has automated tests but still needs independent review. |
| Tools | CLI settings, quota checks, tunnel control, Headroom and MCP bridge routes run in Rust. External tools have their own prerequisites. The optional BrowserMCP bridge expects a trusted stdio executable named browsermcp on PATH. It never downloads packages. Remote relay deployment templates target the original JavaScript hosting platforms. |
| PXPIPE | The Anthropic part of pxpipe-proxy 0.18.4 for Claude models: system prompt, tool descriptions, older turns, tool results, fact sheets and pins. Tests replay 33 requests made with the original package. Its profiles for GPT, Gemini and Grok, and its own proxy, are not ported. Off by default. |
| Subscription chat | Claude, Codex, ChatGPT, Copilot, CodeBuddy CN and international, Grok CLI, Google AI plan, Kiro, Antigravity, Cursor, Qoder, Qoder CN, Zed, Trae, Windsurf, Devin CLI (local CLI with built-in `--internal-devin-mcp` stdio bridge), and the Xiaomi MiMo models that run on the quota of a signed-in session. Claude, Grok and OpenCode use native BoringSSL TLS/HTTP2 fingerprinting (`wreq`). Keep the server on loopback (`127.0.0.1`) or behind API-key auth when enabling `devin-cli`, as it invokes `devin` with `DEVIN_PERMISSION_MODE=bypass`. See the account requirements below. |
| MITM | Antigravity, GitHub Copilot and Kiro. Off until a signed-in user on this computer starts it. It adds a certificate made on this computer and entries in the hosts file, and takes both back. |
| Web sessions | ChatGPT, DeepSeek, Gemini, Grok, Muse, Perplexity and UC with a session of your own. Gemini, Muse and ChatGPT use the installed Chrome or Edge over CDP where required, and headless Linux spawns `Xvfb` automatically for headed login windows. Sites may change or refuse this at any time, and their terms apply to your account. |
| Free / keyless | OpenCode (with native BoringSSL TLS cipher list and client fingerprint in Rust), MiMo Free and Veo AI Free Web (image and video via `/v1/images/generations` and `/v1/videos/generations`). Upstream sites may change their checks at any time, and their terms apply to your account. |
| Client names | For services such as Claude, Codex, Copilot, Antigravity, Grok CLI, CodeBuddy and OpenCode, requests carry the client name that the service expects, as in 9Router. The terms of each service apply to your account. |
| Left out | An Amazon Polly account can be saved, but speech synthesis with it is not implemented, as in 9Router. |

### Amazon Bedrock

Bedrock and Bedrock xAI accept either static credentials or a local AWS profile.
For profile access, set the server's RORCHESTRATOR_AWS_PROFILES environment
variable to a comma-separated list of trusted names. When it is unset, the
server uses AWS_PROFILE as the allowlist. No profiles are enabled by default.
Use the same profile name when adding a connection. The Rust AWS SDK reads
the server user's shared files and supports SSO sessions and assumed roles.
Sign in with AWS first if needed. External credential processes are disabled.
Requests using profiles cannot use relay URLs. Account region takes precedence
over AWS_REGION, AWS_DEFAULT_REGION and finally us-east-1. Tests use temporary
credential files and do not contact AWS.

### Subscription accounts

Open **Connect → AI accounts**, select the service and choose **Sign in with
provider**. The page waits for the approval and goes on by itself; without
scripts, use **Check sign-in**. Browser callbacks use the dashboard session or
a temporary loopback listener, so they only arrive in a browser on the computer
running ROrchestrator. In any other browser, paste the address where it
stopped, or the code it shows. Keep the server running during sign-in.

- Claude and Antigravity use authorization codes with PKCE. Google must verify
  the email and confirm an eligible Antigravity project. The Google AI plan
  connection uses the separate per-user Interactions API.
- Kiro supports AWS Builder ID and IAM Identity Center. Google and GitHub
  sign-ins for Kiro require pasting the browser's kiro:// callback link once.
  This is the URI registered with the provider. Keep this link private.
- CodeBuddy CN and international, Qoder and Qoder CN, and OpenCode Console
  support device authorization. Console login only enables paid Zen models.
- **More sign-ins** has GitLab and iFlow. GitLab first asks for the application
  you made there, or takes a token.
- Accounts of Cursor, Kiro, Zed, MiMo Desktop, the MiniMax app and the Command Code CLI
  can be imported from this computer. That only happens on a click and only in a browser on the
  computer the server runs on. Cursor and Kiro also take a pasted token, iFlow a cookie, and Codex and Grok CLI a list of accounts as JSON.
- Manually imported access tokens without refresh credentials expire.
- The local import endpoint accepts a name and token, plus a project ID for
  Antigravity. It does not import arbitrary headers or target URLs. Use an
  encrypted disk and restrict access to the database and backups.
- Tests use mock providers. They exercise routing, headers, response conversion,
  tool calls, quota parsing and account isolation. They cannot confirm live
  authorization, model availability or provider-specific client restrictions.
  Local account tests can only check token presence or expiry for some providers.

For provider-specific decisions see `rorchestrator-exec/src/executors/mod.rs` and
`rorchestrator-server/src/api/oauth/route.rs`. Treat tests using mock upstreams as regression
checks. They cannot establish that real accounts, SSO providers or desktop
installers work on every platform.

### CLI profiles and media

The Codex page lists profiles, creates and deletes them and sets the default
subagent model. The Hermes page selects existing profiles and configures role
models and transcription. Its bulk action updates the endpoint and key while
keeping each profile's existing model. Back up your tool settings before applying changes.
The media forms use the signed-in session to resolve the chosen key by ID.
Requests still go through the gateway's API key, model access and usage checks.
The cURL example uses the shell variable `$API_KEY`. Loading a voice list can contact the selected provider.
For asynchronous video requests, use **Check status** to check the same job.
Base64 image, video and audio results can be downloaded. Remote links open separately.

### Code of 9Router

Native Rust is the default for all requests, sign-ins and renewals — no Node.js is required.

`rorchestrator-exec/open-sse-bridge` still ships the bundled code of 9Router (`assets/open-sse-bridge.mjs`, built by `build.mjs`
and embedded gzip-compressed into the binary). When you opt in with `RO_JS_BRIDGE=1`, `js_bridge.rs` unpacks it into
`<DATA_DIR>/runtime/bridge-<version>/`, starts it with Node.js 20.18 or newer and speaks with it on `127.0.0.1` using a
per-process random secret. It receives ROrchestrator's models and effort levels at startup so both sides stay in sync.

| Mode / What | Who does it |
|---|---|
| Default (`RO_JS_BRIDGE` unset or `0`) | Native Rust for all requests, sign-ins, renewals and local addresses |
| Opt-in (`RO_JS_BRIDGE=1`) — Requests | The JS bridge for `BRIDGED_PROVIDERS` and services not listed in `assets/9router/own.json` (CodeBuddy, Grok CLI, Kiro, Google AI, Claude-compatible addresses, AWS Bedrock, MiniMax Code and most web sessions stay in Rust) |
| Opt-in (`RO_JS_BRIDGE=1`) — Sign-ins and renewals | The JS bridge, except for Antigravity, Google AI, Kiro, ChatGPT, Cursor, Trae and Windsurf (which stay in Rust) |
| Addresses on this computer, such as Ollama | Native Rust (unless `RO_JS_BRIDGE=1` is set in tests) |

- A request never goes on to another address when a service redirects it, a certificate has to fit, and a renewal uses the proxy of
  its account, as in the Rust code.
- The bridge runs with the rights of the user. It can read files and sees the environment.
- `tests/both_ways.rs` sends the same request both ways for each service that both can send and compares what arrives.
- The Docker image has no Node.js and uses the Rust code.

`tools/9router/sync.mjs` takes over a version of 9Router: the tables in `rorchestrator-providers/assets`, new logos, the copies of
its code here and in `rorchestrator-server/connect-ui`, and both bundles.

- Where 9Router and ROrchestrator changed the same thing, ROrchestrator stays as it is and the pull request says so.
- Code that poses as another program or gets past checks is not taken over: that of Claude, Antigravity, OpenCode, MiMo Free and web
  sessions. The pull request lists what changed there.
- When the new code does not fit into the bundles, they stay as they are and only tables and logos are new.

```bash
for dir in tools/9router crates/rorchestrator-exec/open-sse-bridge crates/rorchestrator-server/connect-ui; do (cd $dir && npm ci --ignore-scripts); done
node tools/9router/sync.mjs   # --source <clone> and --to <commit> choose another version
```

Look at the new addresses in the pull request before you merge it: accounts are sent there. Tests that replay recordings keep the
tables of then (`crates/parity/tables`).

## Runtime boundary

The Rust server owns the database, sessions, catalog synchronization, scheduled
work and all routes. It ignores OLD_APP_DIR and NINEROUTER_LEGACY_URL. There is
no catch-all proxy. The dashboard is embedded.

## Assets

The dashboard uses the font of the system. The icons in
`rorchestrator-server/ui/icons.svg` come from [Lucide](https://lucide.dev) under the ISC license in
`rorchestrator-server/ui/icons-LICENSE.txt`. The printable ASCII glyphs in
`rorchestrator-server/assets/pxpipe/spleen-5x8.bin` come from the first 95 glyphs in
`pxpipe-proxy@0.18.4/dist/core/atlas.js`. The other 35,406 glyphs in
`unifont-8.bin` come from the same package's `atlas-gray.js`. This is a
zlib-compressed lookup table and grayscale coverage data for the fallback font.
See the adjacent MIT, Spleen BSD and Unifont licenses, also available from
the dashboard at `/ui/pxpipe-licenses.txt`.

## Crates

| Crate | Port of |
|---|---|
| `rorchestrator-server` | routes, login, access control, combos, account fallback, dashboard and launcher |
| `rorchestrator-exec` | upstream calls, proxies, token refresh (`open-sse/executors` of 9Router) |
| `rorchestrator-translator` | request translation (`open-sse/translator`) |
| `rorchestrator-stream` | streaming and response translation |
| `rorchestrator-rtk` | token savers (`open-sse/rtk`) |
| `rorchestrator-db` | SQLite storage (`src/lib/db`) |
| `rorchestrator-providers` | provider registry and model capabilities (`open-sse/providers`) |
| `jsval` | JavaScript value semantics the port relies on |
| `parity` | test helper: replays recorded calls of the JS code |

## Test

```bash
RORCHESTRATOR_OFFLINE=1 HTTPS_PROXY=http://127.0.0.1:9 cargo test --locked --workspace   # nothing can reach a provider
```

`crates/parity/cases` holds calls recorded from 9Router with their results. Each crate replays them and compares strictly.
`PARITY_FN=name` runs one function, `PARITY_SHOW=n` prints more differences.

## Providers, models and prices

The tables are `crates/rorchestrator-providers/assets/*.json`. Edit them by hand; the tests of that crate check them.
