# ROrchestrator desktop

The Rust application hosts the gateway and built-in dashboard on loopback port
20128. It uses the same data as the server (`DATA_DIR` or `~/.rorchestrator` on Unix). Existing data in `~/.9router` remains in use until `DATA_DIR` is set or the new directory has a database.
Close the window to leave the server in the tray. After three minutes its web view is given up to free memory; the next
window opens on the same page. On Windows the window is drawn by the processor, which takes far less memory; choose the effect
**Full glass** under **Appearance** to use the graphics card from the next time the window opens. Choose **Agent Chat** from the tray menu to open the conversation view. Choose **Quit** to stop the server.
The button **Browser** in Agent Chat opens a small browser in a window of its own (`src/browser.rs`, with its bar in `bar/`). It is
made when it is opened and ends when it is closed. Its data is in the folder `browser` beside the data of the web view, apart from
the dashboard, and web pages in it get no commands of the program (`capabilities/browser.json`). Pages for phones are asked for
where a site has no say. `FOR_COMPUTERS` lists the ones that need the other page, mostly for music; when a link leads to one of
them, it is loaded once more to get it.
Use `rorchestrator-desktop --tray` to start hidden. The desktop build runs the embedded Rust server directly.
Choose **Start at login** in the tray menu to launch it hidden when signing in
to the OS. This is opt-in. Uncheck the same item before moving or uninstalling
the application. ROrchestrator is a fork of [9Router](https://github.com/decolua/9router)
by decolua and contributors, distributed under the [MIT license](../LICENSE).

Install current stable Rust, the [Tauri system prerequisites](https://v2.tauri.app/start/prerequisites/), and the
BoringSSL build tools (`nasm`, `cmake`, `perl` and `libclang`/LLVM).
On Debian and Ubuntu these include `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`,
`librsvg2-dev`, `libxdo-dev`, `nasm`, `cmake`, `perl`, `libclang-dev` and `clang`.
On Windows, install `nasm`, `cmake`, Strawberry Perl (keep `C:\Strawberry\c\bin` off `PATH` so MSVC `cl.exe` is used)
and LLVM (`LIBCLANG_PATH=C:\Program Files\LLVM\bin`).

```bash
cargo install tauri-cli --locked --version 2.13.1
cd desktop
cargo tauri build -- --locked
```

Installers are written under `desktop/target/release/bundle/`.
The [workflow](../.github/workflows/desktop.yml) builds for Linux and Windows and publishes `v*` tag releases directly
as Latest. macOS is only built when the workflow is started by hand, so releases have no files for it; build it yourself
with the commands above.
Those builds use ad-hoc signing. Distribution still requires a developer certificate
and notarization. Windows installers do not have a publisher signature.

Provider links open in the system browser. The built-in dashboard routes returning
authorization codes back to the original desktop session, which goes on by itself. OIDC and SAML redirects
use the webview cookie store. Check your identity provider's embedded-browser policy
and the configured redirect URLs.
