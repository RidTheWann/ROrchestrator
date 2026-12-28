//! Interactive launcher. Use the guarded router in process, so a port
//! conflict or a proxy cannot send the local CLI token to another server.
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
};
use http::Request;
use jsval::{Js, JsMut, Value, json};
use rorchestrator_server::api::cli_tools::command;
use std::{
    io::{self, Write},
    process::Command,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tower::ServiceExt;

type Result<T> = std::result::Result<T, String>;

fn ask(label: &str) -> Result<String> {
    print!("{label} ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut buf = String::new();
    if io::stdin().read_line(&mut buf).map_err(|e| e.to_string())? == 0 {
        return Err("Input closed".into());
    }
    Ok(buf.trim().to_owned())
}

fn clean(v: &str) -> String {
    v.chars().filter(|c| !c.is_control()).collect()
}

fn open(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("rundll32.exe");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut cmd = Command::new("xdg-open");
    cmd.arg(url)
        .status()
        .map_err(|e| e.to_string())?
        .success()
        .then_some(())
        .ok_or_else(|| format!("Open {url}"))
}

pub fn desktop(port: u16) -> Result<std::path::PathBuf> {
    if port != 20128 {
        return Err("The tray only works on port 20128. Start ROrchestrator again without --port.".into());
    }
    let file = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(format!("rorchestrator-desktop{}", std::env::consts::EXE_SUFFIX));
    file.is_file()
        .then_some(file)
        .ok_or_else(|| {
            format!(
                "The tray needs the desktop program. Download it from {} and use it instead of this window, or put rorchestrator-desktop into the folder of rorchestrator.",
                rorchestrator_server::update::RELEASES
            )
        })
}

#[derive(Clone)]
struct Menu {
    router: Router,
    base: String,
    port: u16,
}
impl Menu {
    async fn api(&self, method: &str, path: &str, payload: Value) -> Result<Value> {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", format!("127.0.0.1:{}", self.port))
            .header("x-9r-cli-token", rorchestrator_server::machine_id::cli_token())
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .map_err(|e| e.to_string())?;
        req.extensions_mut()
            .insert(ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 0))));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = to_bytes(res.into_body(), 8 << 20).await.map_err(|e| e.to_string())?;
        let v = jsval::parse_body(&body).unwrap_or_default();
        if status.is_success() {
            Ok(v)
        } else {
            Err(clean(v.at("error").non_empty().unwrap_or(&status.to_string())))
        }
    }
    async fn get(&self, path: &str) -> Result<Value> {
        self.api("GET", path, Value::Null).await
    }
    async fn add_account(&self, provider: &str, name: &str) -> Result<()> {
        if name.is_empty() || provider.is_empty() {
            return Err("Name and provider are required".into());
        }
        let key = rpassword::prompt_password("API key ").map_err(|e| e.to_string())?;
        if key.trim().is_empty() {
            return Err("API key is required".into());
        }
        self.api(
            "POST",
            "/api/providers",
            json!({"name":name,"provider":provider,"apiKey":key}),
        )
        .await?;
        Ok(())
    }

    async fn custom_providers(&self) -> Result<()> {
        let path = "/api/provider-nodes";
        let data = self.get(path).await?;
        let nodes = data.at("nodes").items();
        for (index, node) in nodes.iter().enumerate() {
            println!(
                " {}. [{}] {} ({})",
                index + 1,
                clean(node.at("prefix").text()),
                clean(node.at("name").text()),
                clean(node.at("type").text())
            );
        }
        let choice = ask("Select custom provider, + to add, Enter to return")?;
        if choice.is_empty() {
            return Ok(());
        }
        let (method, route, kind, node) = if choice == "+" {
            let kind = match ask("1. OpenAI compatible   2. Anthropic compatible   3. Custom embedding")?.as_str() {
                "1" => "openai-compatible",
                "2" => "anthropic-compatible",
                "3" => "custom-embedding",
                "" => return Ok(()),
                _ => return Err("Invalid type".into()),
            };
            ("POST", path.to_owned(), kind, &Value::Null)
        } else {
            let node = choice
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| nodes.get(n))
                .ok_or("Invalid provider")?;
            let id = identifier(node)?;
            let route = format!("{path}/{id}");
            match ask("[a] Add connection   [e] Edit provider   [d] Delete provider and connections   [Enter] Back")?
                .as_str()
            {
                "a" => return self.add_account(id, &ask("Name")?).await,
                "d" => {
                    if ask("Type DELETE to remove this provider and all its connections")? == "DELETE" {
                        self.api("DELETE", &route, Value::Null).await?;
                    }
                    return Ok(());
                }
                "e" => ("PUT", route, node.at("type").text(), node),
                _ => return Ok(()),
            }
        };
        if method == "PUT" {
            println!("Leave a field empty to keep its current value.");
        }
        let mut body = json!({"type":kind});
        for (field, label) in [("name", "Name"), ("prefix", "Model prefix"), ("baseUrl", "Base URL")] {
            let value = ask(label)?;
            let value = if value.is_empty() {
                node.at(field).text()
            } else {
                &value
            };
            if value.is_empty() {
                return Err(format!("{label} is required"));
            }
            body.set(field, value);
        }
        if kind == "openai-compatible" {
            let api = match ask("API type [1] Chat   [2] Responses   [Enter] Default")?.as_str() {
                "1" => "chat",
                "2" => "responses",
                "" => node.at("apiType").non_empty().unwrap_or("chat"),
                _ => return Err("Invalid API type".into()),
            };
            body.set("apiType", api);
        }
        self.api(method, &route, body).await?;
        Ok(())
    }

    async fn manage(&self, kind: &str) -> Result<()> {
        let path = format!("/api/{kind}");
        let data = self.get(&path).await?;
        let entries = data.at(if kind == "providers" { "connections" } else { kind }).items();
        for (i, v) in entries.iter().enumerate() {
            let label = v.at("name").non_empty().unwrap_or_else(|| v.at("email").text());
            println!(" {}. {} {}", i + 1, clean(v.at("provider").text()), clean(label));
        }
        if kind == "providers" {
            println!(" [c] Custom providers   [o] Sign in with provider in the dashboard");
        }
        let index = ask("Select number, + to add, Enter to go back")?;
        if kind == "providers" {
            match index.as_str() {
                "c" => return self.custom_providers().await,
                "o" => return open(&format!("{}/dashboard/providers", self.base)),
                _ => {}
            }
        }
        if index.is_empty() {
            return Ok(());
        }
        if index == "+" {
            let name = ask("Name")?;
            let payload = match kind {
                "keys" => json!({"name":name}),
                "providers" => return self.add_account(&ask("Provider ID")?, &name).await,
                _ => json!({"name":name,"models":models()?}),
            };
            let result = self.api("POST", &path, payload).await?;
            if kind == "keys" {
                println!("{}", clean(result.at("key").text()))
            }
            return Ok(());
        }
        let v = index
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| entries.get(i))
            .ok_or("Invalid selection")?;
        let id = identifier(v)?;
        let route = format!("{path}/{id}");
        let choices = match kind {
            "providers" => "[t] Test connection   [r] Rename connection",
            "keys" => "[s] Show key",
            _ => "[e] Edit combo",
        };
        match ask(&format!("{choices}   [d] Delete   [Enter] Back"))?.as_str() {
            "d" if ask("Type DELETE to confirm")? == "DELETE" => {
                self.api("DELETE", &route, Value::Null).await?;
            }
            "t" if kind == "providers" => {
                let r = self.api("POST", &format!("{route}/test"), json!({})).await?;
                println!(
                    "{}",
                    if r.at("success").truthy() || r.at("valid").truthy() {
                        "Connected"
                    } else {
                        "Connection test failed"
                    }
                );
            }
            "r" if kind == "providers" => {
                self.api("PUT", &route, json!({"name":ask("New name")?})).await?;
            }
            "e" if kind == "combos" => {
                self.api("PUT", &route, json!({"models":models()?})).await?;
            }
            "s" if kind == "keys" => println!("{}", clean(v.at("key").text())),
            _ => {}
        }
        Ok(())
    }
    async fn profile_tool(&self, id: &str) -> Result<()> {
        let hermes = id == "hermes";
        let path = format!("/api/cli-tools/{id}-settings");
        let mut payload = json!({});
        if hermes {
            let list = self.get("/api/cli-tools/hermes-profiles").await?;
            for item in list.at("profiles").items() {
                println!(" {}  {}", clean(item.at("name").text()), clean(item.at("model").text()));
            }
            let name = ask("Profile name [default]")?;
            let name = if name.is_empty() { "default" } else { &name };
            if !list.at("profiles").items().iter().any(|p| p.at("name").eq_str(name)) {
                return Err("Unknown profile".into());
            }
            payload.set("profile", name);
            println!("[a] Update the endpoint and key for all profiles, keeping their models");
        }
        let choice = ask("[q] Quick Setup   [r] Reset to Default   [Enter] Back")?;
        if choice == "r" {
            if ask("Type RESET to confirm")? == "RESET" {
                self.api("DELETE", &path, payload).await?;
            }
            return Ok(());
        }
        let bulk = choice == "a" && hermes;
        if !bulk && choice != "q" {
            return Ok(());
        }
        let model = ask(if bulk {
            "Fallback model for profiles with no model"
        } else {
            "Model"
        })?;
        if model.is_empty() {
            return Ok(());
        }
        if bulk && ask("Update all Hermes profiles? [y/N]")? != "y" {
            return Ok(());
        }
        payload.set("model", model);
        payload.set("apiKey", self.active_key().await?);
        payload.set("baseUrl", self.base.clone());
        if bulk {
            payload.set("applyToAll", true);
        }
        let result = self.api("POST", &path, payload).await?;
        for row in result.at("results").items() {
            println!(
                "{}: {}",
                clean(row.at("profile").text()),
                clean(row.at("status").text())
            );
        }
        Ok(())
    }

    async fn active_key(&self) -> Result<String> {
        let keys = self.get("/api/keys").await?;
        keys.at("keys")
            .items()
            .iter()
            .find(|k| k.at("isActive").truthy())
            .and_then(|k| k.at("key").non_empty())
            .map(str::to_owned)
            .ok_or("Create an API key first".into())
    }

    async fn tools(&self) -> Result<()> {
        println!(" openclaw   Open Claw\n hermes     Hermes");
        for &(id, name, _) in command::TOOLS {
            println!(" {id:<10} {name}")
        }
        let id = ask("Tool ID or Enter to go back")?;
        if id.is_empty() {
            return Ok(());
        }
        if matches!(id.as_str(), "openclaw" | "hermes") {
            return self.profile_tool(&id).await;
        }
        let ids = command::select(&[id])?;
        match ask("[q] Quick Setup   [r] Reset to Default   [Enter] Back")?.as_str() {
            "q" => {
                let key = self.active_key().await?;
                let model = ask("Model")?;
                if model.is_empty() {
                    return Ok(());
                }
                let mut tiers = json!({"opus":model,"sonnet":model,"haiku":model,"fable":model});
                if ids.contains(&"claude") && ask("Use separate Claude models? [y/N]")? == "y" {
                    for tier in command::TIERS {
                        let value = ask(&format!("{tier} [Enter for default]"))?;
                        if !value.is_empty() {
                            tiers.set(tier, value);
                        }
                    }
                }
                for id in ids {
                    command::configure(id, &self.base, &key, &model, &tiers, false)?
                }
            }
            "r" if ask("Type RESET to confirm")? == "RESET" => {
                for id in ids {
                    command::configure(id, "", "", "", &Value::Null, true)?
                }
            }
            _ => {}
        }
        Ok(())
    }
    async fn settings(&self) -> Result<()> {
        let cfg = self.get("/api/settings").await?;
        let keys = [
            "requireLogin",
            "requireApiKey",
            "enableObservability",
            "rtkEnabled",
            "headroomEnabled",
            "pxpipeEnabled",
        ];
        for (i, k) in keys.iter().enumerate() {
            println!(" {}. {k} = {}", i + 1, cfg.at(k).truthy())
        }
        let option = ask(
            "Toggle number   [t] Tunnel ON   [o] Tunnel OFF   [r] Reset password   [p] Switch from OIDC to password   [Enter] Back",
        )?;
        if option.is_empty() {
            return Ok(());
        }
        if ask("Apply this change? [y/N]")? != "y" {
            return Ok(());
        }
        match option.as_str() {
            "p" => {
                self.api("PATCH", "/api/settings", json!({"authMode":"password"}))
                    .await?;
            }
            "t" | "o" | "r" => {
                let url = match option.as_str() {
                    "t" => "/api/tunnel/enable",
                    "o" => "/api/tunnel/disable",
                    _ => "/api/auth/reset-password",
                };
                self.api("POST", url, json!({})).await?;
            }
            _ => {
                let key = *option
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| keys.get(i))
                    .ok_or("Invalid setting")?;
                self.api("PATCH", "/api/settings", json!({(key):!cfg.at(key).truthy()}))
                    .await?;
            }
        }
        Ok(())
    }
    async fn terminal(&self) -> Result<()> {
        loop {
            println!("\n📡 ROrchestrator Terminal UI\nEndpoint: {}/v1", self.base);
            let selected =
                ask("1. Providers\n2. API Keys\n3. Combos\n4. CLI Tools\n5. Settings\n0. ← Back to Interface Menu\n>")?;
            let result = match selected.as_str() {
                "1" => self.manage("providers").await,
                "2" => self.manage("keys").await,
                "3" => self.manage("combos").await,
                "4" => self.tools().await,
                "5" => self.settings().await,
                "" | "0" => return Ok(()),
                _ => continue,
            };
            if let Err(e) = result {
                eprintln!("{}", clean(&e))
            }
        }
    }
}

fn identifier(item: &Value) -> Result<&str> {
    item.at("id")
        .non_empty()
        .filter(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        .ok_or("Invalid identifier".into())
}

fn models() -> Result<Vec<String>> {
    let models: Vec<_> = ask("Models, separated by commas")?
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect();
    if models.is_empty() {
        return Err("Add at least one model".into());
    }
    Ok(models)
}

/// What `/api/version` says about a newer version.
fn update_note(version: &Value) -> Option<String> {
    let latest = version.at("latestVersion").non_empty().filter(|_| version.at("hasUpdate").truthy())?;
    Some(format!("⬆ Version {} is available. Open the dashboard to update, or choose 4 to exit and run: rorchestrator update", clean(latest)))
}

/// The tray only answers this computer. A server for others too must not disappear unasked.
fn may_hide(local_only: bool) -> bool {
    local_only || {
        println!("In the tray, only this computer can use ROrchestrator. Phones and other computers in your network cannot reach it until you start it here again.");
        ask("Hide it anyway? [y/N]").is_ok_and(|answer| answer.eq_ignore_ascii_case("y"))
    }
}

#[test]
fn an_update_is_named_when_there_is_one() {
    let note = |has: bool| update_note(&json!({"currentVersion": "1.0.0", "latestVersion": "9.0.0\u{1b}", "hasUpdate": has}));
    assert!(note(true).unwrap().contains("Version 9.0.0 is available"));
    assert_eq!(note(false), None);
    assert_eq!(update_note(&json!({"latestVersion": null, "hasUpdate": true})), None);
}

/// The receiver resolves on explicit Exit. A detached input thread must not
/// hold up dashboard shutdown or a Ctrl-C while the terminal is idle.
pub async fn launcher(port: u16, local_only: bool) -> bool {
    let handle = tokio::runtime::Handle::current();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let menu = Menu {
            router: rorchestrator_server::app(),
            base: format!("http://127.0.0.1:{port}"),
            port,
        };
        // A slow connection must not hold up the menu: then the note comes with the next one.
        let news = Arc::new(OnceLock::new());
        let (found, answered) = (news.clone(), menu.clone());
        let asked = handle.spawn(async move {
            let _ = found.set(answered.get("/api/version").await.ok().as_ref().and_then(update_note));
        });
        let _ = handle.block_on(async { tokio::time::timeout(Duration::from_millis(1500), asked).await });
        let hide = loop {
            println!(
                "\nChoose Interface (v{})\n🚀 Server: {}",
                env!("CARGO_PKG_VERSION"),
                menu.base
            );
            if let Some(note) = news.get().and_then(Option::as_ref) {
                println!("{note}");
            }
            let Ok(choice) = ask(
                "1. 🌐 Web UI (Open in Browser)\n2. 💻 Terminal UI (Interactive CLI)\n3. 🔔 Hide to Tray (Background)\n4. 🚪 Exit\n>",
            ) else {
                break false;
            };
            match choice.as_str() {
                "1" | "" => {
                    if let Err(e) = open(&format!("{}/dashboard", menu.base)) {
                        eprintln!("{e}")
                    }
                    let _ = ask("Press Enter to go back to menu...");
                }
                "2" => {
                    if let Err(e) = handle.block_on(menu.terminal()) {
                        eprintln!("{}", clean(&e))
                    }
                }
                "3" => match desktop(port) {
                    Ok(_) if may_hide(local_only) => break true,
                    Ok(_) => {}
                    Err(e) => eprintln!("{e}"),
                },
                "4" => break false,
                _ => continue,
            }
        };
        let _ = tx.send(hide);
    });
    rx.await.unwrap_or(false)
}
