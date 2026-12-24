# ROrchestrator desktop

The Rust application hosts the gateway and built-in dashboard on loopback port
20128. It uses the same data as the server (`DATA_DIR` or `~/.rorchestrator` on Unix). Existing data in `~/.9router` remains in use until `DATA_DIR` is set or the new directory has a database.
Close the window to leave the server in the tray. After three minutes its web view is given up to free memory; the next
window opens on the same page. On Windows the window is drawn by the processor, which takes far less memory; choose the effect
**Full glass** under **Appearance** to use the graphics card from the next time the window opens. Choose **Agent Chat** from the tray menu to open the conversation view. Choose **Quit** to stop the server.
Use `rorchestrator-desktop --tray` to start hidden. The desktop build runs the embedded Rust server directly.
Choose **Start at login** in the tray menu to launch it hidden when signing in
to the OS. This is opt-in. Uncheck the same item before moving or uninstalling
the application. ROrchestrator is a fork of [9Router](https://github.com/decolua/9router)
by decolua and contributors, distributed under the [MIT license](../LICENSE).

Install current stable Rust and the [Tauri system prerequisites](https://v2.tauri.app/start/prerequisites/).
On Debian and Ubuntu these include `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`,
`librsvg2-dev` and `libxdo-dev`.

```bash
cargo install tauri-cli --locked --version 2.13.1
cd desktop
cargo tauri build -- --locked
```

Installers are written under `desktop/target/release/bundle/`.
The [workflow](../.github/workflows/desktop.yml) builds for Linux and Windows. macOS is only built when the workflow
is started by hand, so releases have no files for it; build it yourself with the commands above.
Those builds use ad-hoc signing. Distribution still requires a developer certificate
and notarization. Windows installers do not have a publisher signature.

Provider links open in the system browser. The built-in dashboard routes returning
authorization codes back to the original desktop session, which goes on by itself. OIDC and SAML redirects
use the webview cookie store. Check your identity provider's embedded-browser policy
and the configured redirect URLs.
