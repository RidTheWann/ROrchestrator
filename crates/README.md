# ROrchestrator in Rust

## Build and run

The [root README](../README.md#run-the-server) covers startup, passwords, relative
`DATA_DIR` upgrades and backups. Run `cargo build --release --locked -p rorchestrator-server`.
The Rust executable contains the HTML templates, fonts, localization dictionaries,
CSS and icons. No npm build is needed for the default runtime.

## Coverage

The reference is [9Router v0.6.5 at e6214d74](https://github.com/decolua/9router/tree/e6214d74).
ROrchestrator retains its own desktop and combo strategy.

| Area | Native behavior and gaps |
|---|---|
| Gateway | Rust handles routing, translation, streaming, orchestration, fallback, SQLite, quota and scheduled refresh for supported accounts. |
| Dashboard | Server-rendered pages with glass and flat styles. Includes quota, usage, combos, providers, media tests, CLI tools, MITM, proxy pools, translator and settings. See the [comparison](../docs/9router-parity.md). |
| CLI | Launcher, numbered terminal menus, `show`, `connect`, reset and xAI video. The terminal menus cover common actions. Tray mode and optional startup at login use the desktop executable. `rorchestrator update` installs the latest published release of this repository. |
| Auth | Password, OIDC, SAML and supported provider sign-ins. Use a trusted base URL and verify the identity provider configuration before enabling SSO. SAML signature verification has automated tests but still needs independent review. |
| Tools | CLI settings, quota checks, tunnel control, Headroom and MCP bridge routes run in Rust. External tools have their own prerequisites. The optional BrowserMCP bridge expects a trusted stdio executable named browsermcp on PATH. It never downloads packages. Remote relay deployment templates target the original JavaScript hosting platforms. |
| PXPIPE | The Anthropic part of pxpipe-proxy 0.18.4 for Claude models: system prompt, tool descriptions, older turns, tool results, fact sheets and pins. Tests replay 33 requests made with the original package. Its profiles for GPT, Gemini and Grok, and its own proxy, are not ported. Off by default. |
| Subscription chat | Claude, Codex, ChatGPT, Copilot, CodeBuddy CN and international, Grok CLI, Google AI plan, Kiro, Antigravity, Cursor, Qoder, Qoder CN, Zed, and the Xiaomi MiMo models that run on the quota of a signed-in session. See the account requirements below. |
| MITM | Antigravity, GitHub Copilot and Kiro. Off until a signed-in user on this computer starts it. It adds a certificate made on this computer and entries in the hosts file, and takes both back. |
| Web sessions | ChatGPT, DeepSeek, Gemini, Grok, Muse, Perplexity and UC with a session of your own. Gemini, Muse and ChatGPT use the installed Chrome or Edge where required. Sites may change or refuse this at any time, and their terms apply to your account. |
| Free / keyless | OpenCode, MiMo Free and Veo AI Free Web (image and video via `/v1/images/generations` and `/v1/videos/generations`). |
| Left out | Trae, Windsurf and Devin CLI are switched off in 9Router itself. |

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

Open **Providers** on the computer running ROrchestrator and choose **Sign in
with provider**. For a device sign-in, open the provider, approve the request
and return to **Check sign-in**. Browser callbacks use the dashboard session
or a temporary loopback listener. Keep the server running during sign-in.
Use a browser on the same computer for loopback callbacks.

- Claude and Antigravity use authorization codes with PKCE. Google must verify
  the email and confirm an eligible Antigravity project. The Google AI plan
  connection uses the separate per-user Interactions API.
- Kiro supports AWS Builder ID and IAM Identity Center. Google and GitHub
  sign-ins for Kiro require pasting the browser's kiro:// callback link once.
  This is the URI registered with the provider. Keep this link private.
- CodeBuddy CN and international, Qoder and Qoder CN, and OpenCode Console
  support device authorization. Console login only enables paid Zen models.
- **More sign-ins** has GitLab and iFlow.
- Cursor, Kiro and iFlow accounts can also be imported. Reading the sign-in of an IDE only happens on a click
  and only from the computer the server runs on.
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

## Runtime boundary

The Rust server owns the database, sessions, catalog synchronization, scheduled
work and all routes. It ignores OLD_APP_DIR and NINEROUTER_LEGACY_URL. There is
no catch-all proxy. The dashboard is embedded.

## Assets

The embedded Inter font license is in `rorchestrator-server/ui/fonts/OFL.txt`. The icons in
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

## Follow 9Router

The sources of 9Router are not in this repository. With a checkout beside it:

```bash
git -C ../9router pull
node tools/compare-9router.mjs ../9router       # check route inventory, license and attribution
node tools/sync-9router.mjs ../9router --check   # do providers, models and prices match?
node tools/sync-9router.mjs ../9router           # take them over
```
