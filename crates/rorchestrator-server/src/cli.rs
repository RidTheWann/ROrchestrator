//! Launcher commands that run without starting the server.
use base64::{Engine, engine::general_purpose::STANDARD};
use jsval::{Js, JsMut, Value, json};
use rorchestrator_server::api::cli_tools::command::{self, TIERS, TOOLS};
use reqwest::{Client, Response, Url, header};
use std::{collections::HashMap, path::PathBuf, time::Duration};

type Result<T> = std::result::Result<T, String>;
type Options = HashMap<String, String>;
const HELP: &str =
    "rorchestrator [--host HOST] [--port PORT] [--log] [--no-browser] [--tray] [--skip-update]
rorchestrator update
rorchestrator show [tool…] [--tools LIST] [--json]
rorchestrator connect <server-url> [--tools LIST] [--password PW] [--save] [--key-name NAME]
    [--api-key KEY] [--model MODEL] [--fable MODEL] [--opus MODEL] [--sonnet MODEL]
    [--haiku MODEL] [--print-env]
rorchestrator connect --reset --tools LIST
rorchestrator xai video --prompt TEXT [--output video.mp4] [--duration SEC] [--aspect-ratio RATIO]
    [--resolution RES] [--image PATH-OR-URL] [--timeout SEC] [--model ID] [--api-key KEY]
Tools: claude, codex, opencode, droid, crush, kilo, cline, pi, omp, all";

pub async fn parse() -> Result<Option<Options>> {
    let mut args = std::env::args().skip(1).peekable();
    let mut opts = Options::new();
    let mut pos = vec![];
    while let Some(s) = args.next() {
        let option = match s.as_str() {
            "-v" | "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(None);
            }
            "-n" | "--no-browser" => {
                opts.insert("--no-browser".into(), String::new());
                continue;
            }
            "-l" | "--log" => {
                opts.insert("--log".into(), String::new());
                continue;
            }
            "-t" | "--tray" => {
                opts.insert("--tray".into(), String::new());
                continue;
            }
            "--skip-update" => continue,
            "--detached" | "--json" | "--reset" | "--print-env" | "--save" => {
                opts.insert(s, String::new());
                continue;
            }
            "-H" => "--host",
            "-p" => "--port",
            "-o" => "--output",
            "--port" | "--host" | "--tools" | "--password" | "--key-name" | "--api-key"
            | "--model" | "--fable" | "--opus" | "--sonnet" | "--haiku" | "--image"
            | "--prompt" | "--duration" | "--aspect-ratio" | "--resolution" | "--timeout"
            | "--output" => &s,
            _ if s.starts_with('-') => return Err(format!("Unknown option {s}")),
            _ => {
                pos.push(s);
                continue;
            }
        };
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {option}"))?;
        opts.insert(option.into(), value);
    }
    if let Some(p) = opts.get("--port")
        && !p.parse::<u16>().is_ok_and(|n| n != 0)
    {
        return Err("Invalid port".into());
    }
    let Some(cmd) = pos.first().cloned() else {
        return Ok(Some(opts));
    };
    let mut tools: Vec<_> = opts.get("--tools").cloned().into_iter().collect();
    match cmd.as_str() {
        "show" => {
            tools.extend(pos.into_iter().skip(1));
            if tools.is_empty() {
                tools.push("all".into())
            }
            let mut records = vec![];
            for id in command::select(&tools)? {
                let record =
                    command::inspect(id).unwrap_or_else(|error| json!({"id":id,"error":error}));
                if !opts.contains_key("--json") {
                    if let Some(e) = record.at("error").non_empty() {
                        eprintln!("❌ {id}: {e}")
                    } else if !record.at("configured").truthy() {
                        println!(
                            "• {}: not configured for rorchestrator ({})",
                            record.at("name").text(),
                            record.at("files").nth(0).text()
                        )
                    } else {
                        println!(
                            "✅ {}{}\n   File:     {}\n   Base URL: {}\n   API key:  {}\n   Models:   {}",
                            record.at("name").text(),
                            if record.at("active").as_bool() == Some(false) {
                                " (rorchestrator present but not the active provider)"
                            } else {
                                ""
                            },
                            record
                                .at("files")
                                .items()
                                .iter()
                                .map(Value::text)
                                .collect::<Vec<_>>()
                                .join(", "),
                            record.at("baseUrl").non_empty().unwrap_or("(none)"),
                            record.at("apiKey").non_empty().unwrap_or("(none)"),
                            record.at("models")
                        );
                    }
                }
                records.push(record);
            }
            if opts.contains_key("--json") {
                println!("{}", jsval::stringify_pretty(&json!(records), 2))
            }
            if records.iter().any(|v| v.get("error").is_some()) {
                return Err("Some configurations could not be read".into());
            }
        }
        "update" if pos.len() == 1 => {
            if opts.contains_key("--detached") {
                rorchestrator_server::update::run_detached().await?;
            } else {
                rorchestrator_server::update::run().await?;
            }
        }
        "connect" if pos.len() <= 2 => {
            if tools.is_empty() {
                use std::io::IsTerminal;
                if std::io::stdin().is_terminal() {
                    eprintln!(
                        "Tools ({}) [claude]",
                        TOOLS.iter().map(|t| t.0).collect::<Vec<_>>().join(", ")
                    );
                    let mut text = String::new();
                    std::io::stdin()
                        .read_line(&mut text)
                        .map_err(|e| e.to_string())?;
                    if !text.trim().is_empty() {
                        tools.push(text)
                    }
                }
                if tools.is_empty() {
                    tools.push("claude".into())
                }
            }
            let ids = command::select(&tools)?;
            if ids.is_empty() {
                return Err("No tools selected".into());
            }
            connect(pos.get(1), &ids, &opts).await?;
        }
        "xai" if pos.len() == 2 && pos[1] == "video" => video(&opts).await?,
        _ => return Err(HELP.into()),
    }
    Ok(None)
}

fn client() -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())
}
async fn send(request: reqwest::RequestBuilder) -> Result<Response> {
    request
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?
        .error_for_status()
        .map_err(|e| e.without_url().to_string())
}
async fn data(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = send(request).await?;
    if !response.status().is_success() {
        return Err(format!("Unexpected HTTP {}", response.status()));
    }
    jsval::parse_body(&response.bytes().await.map_err(|_| "Cannot read response")?)
        .ok_or_else(|| "Invalid JSON response".into())
}
fn saved_path() -> Result<PathBuf> {
    rorchestrator_db::data_dir::from_env()
        .map(|dir| dir.join("connect.env"))
        .map_err(|e| e.to_string())
}
fn saved(base: &str) -> Option<String> {
    let text = std::fs::read_to_string(saved_path().ok()?).ok()?;
    let get = |key: &str| {
        text.lines().find_map(|s| s.strip_prefix(key)).map(|v| {
            jsval::parse(v)
                .and_then(|v| v.non_empty().map(str::to_owned))
                .unwrap_or_else(|| v.into())
        })
    };
    if get("RORCHESTRATOR_SERVER=").or_else(|| get("NINE_ROUTER_SERVER="))?.as_str() != base {
        return None;
    }
    get("RORCHESTRATOR_PASSWORD=").or_else(|| get("NINE_ROUTER_PASSWORD="))
}
fn save(base: &str, password: &str) -> Result<()> {
    use std::io::Write;
    let path = saved_path()?;
    std::fs::create_dir_all(path.parent().ok_or("No settings directory")?)
        .map_err(|e| e.to_string())?;
    let tmp = path.with_extension(jsval::env::uuid());
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let write = || -> std::io::Result<()> {
        let mut file = opts.open(&tmp)?;
        writeln!(
            file,
            "RORCHESTRATOR_SERVER={}\nRORCHESTRATOR_PASSWORD={}",
            json!(base),
            json!(password)
        )?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    eprintln!("Saved password in plain text in {}", path.display());
    Ok(())
}

/// The server behind what people type or copy: `host:20128`, or the link of a dashboard page.
fn server_url(text: &str) -> Result<Url> {
    let text = text.trim();
    let full = if text.contains("://") { text.to_owned() } else { format!("http://{text}") };
    let url = Url::parse(&full).map_err(|_| "Invalid server address")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("The server address must start with http:// or https://".into());
    }
    if url.password().is_some() || !url.username().is_empty() {
        return Err("Leave the name and password out of the server address".into());
    }
    Ok(url)
}

#[test]
fn servers_are_found_from_what_people_paste() {
    let origin = |text: &str| server_url(text).map(|u| u.origin().ascii_serialization());
    for text in ["host:20128", "http://host:20128/", " http://host:20128/v1 ", "http://host:20128/dashboard/cli-tools?x=1#top", "HOST:20128/dashboard"] {
        assert_eq!(origin(text).as_deref(), Ok("http://host:20128"), "{text}");
    }
    assert_eq!(origin("https://gateway.example/dashboard").as_deref(), Ok("https://gateway.example"));
    assert_eq!(origin("192.168.1.5:20128").as_deref(), Ok("http://192.168.1.5:20128"));
    for bad in ["", "ftp://host", "http://", "http://user:secret@host:20128", "user:secret@host:20128"] {
        assert!(origin(bad).is_err(), "{bad}");
    }
}

async fn connect(server: Option<&String>, ids: &[&str], opts: &Options) -> Result<()> {
    if opts.contains_key("--reset") {
        for id in ids {
            command::configure(id, "", "", "", &Value::Null, true)?;
            println!("✅ {id}: removed rorchestrator settings")
        }
        return Ok(());
    }
    let url = server_url(server.ok_or("Missing server address, for example http://192.168.1.5:20128")?)?;
    if url.scheme() == "http"
        && !url
            .host_str()
            .is_some_and(rorchestrator_server::client_ip::is_loopback_name)
    {
        eprintln!("Warning: plain HTTP sends your password and key unencrypted.")
    }
    let base = url.origin().ascii_serialization();
    let base = base.as_str();
    let http = client()?;
    let mut cookie = String::new();
    let key = if let Some(k) = opts.get("--api-key") {
        k.clone()
    } else {
        let pass = match opts
            .get("--password")
            .cloned()
            .or_else(|| std::env::var("RORCHESTRATOR_PASSWORD").ok())
            .or_else(|| std::env::var("NINE_ROUTER_PASSWORD").ok())
            .or_else(|| saved(base))
        {
            Some(p) => p,
            None => {
                rpassword::prompt_password("Dashboard password: ").map_err(|e| e.to_string())?
            }
        };
        let login = send(
            http.post(format!("{base}/api/auth/login"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(json!({"password":pass}).to_string()),
        )
        .await?;
        cookie = login
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok()?.split(';').next())
            .find(|s| s.starts_with("auth_token="))
            .ok_or("No dashboard session")?
            .into();
        if opts.contains_key("--save") {
            save(base, &pass)?
        }
        let name = opts.get("--key-name").cloned().unwrap_or_else(|| {
            format!(
                "cli-{}",
                hostname::get().unwrap_or_default().to_string_lossy()
            )
            .chars()
            .take(64)
            .collect()
        });
        let endpoint = format!("{base}/api/keys");
        let list = data(http.get(&endpoint).header(header::COOKIE, &cookie)).await?;
        if let Some(k) = list
            .at("keys")
            .items()
            .iter()
            .find(|k| k.at("name").eq_str(&name) && k.at("isActive").as_bool() != Some(false))
        {
            k.at("key").text().to_owned()
        } else {
            data(
                http.post(endpoint)
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(json!({"name":name}).to_string()),
            )
            .await?
            .at("key")
            .text()
            .to_owned()
        }
    };
    if key.is_empty() {
        return Err("No API key returned".into());
    }
    let mut tiers = json!({});
    let mut models = HashMap::new();
    if !cookie.is_empty() {
        for id in ids.iter().copied().chain(std::iter::once("opencode")) {
            let Ok(record) = data(
                http.get(format!("{base}/api/cli-tools/{id}-settings"))
                    .header(header::COOKIE, &cookie),
            )
            .await
            else {
                continue;
            };
            if id == "claude" {
                for t in TIERS {
                    tiers.set(
                        t,
                        record
                            .at("settings")
                            .at("env")
                            .at(&format!("ANTHROPIC_DEFAULT_{}_MODEL", t.to_uppercase()))
                            .clone(),
                    );
                }
            }
            if let Some(m) = command::server_model(id, &record) {
                models.insert(id, m);
            }
        }
    }
    for t in TIERS {
        if let Some(v) = opts.get(&format!("--{t}")) {
            tiers.set(t, v.as_str())
        }
    }
    for &id in ids {
        let m = opts
            .get("--model")
            .or_else(|| models.get(id))
            .or_else(|| models.get("opencode"))
            .map(String::as_str)
            .unwrap_or_default();
        if m.is_empty() && !matches!(id, "claude" | "omp") {
            eprintln!("{id}: skipped, because the server does not say which model to use. Add --model NAME.");
            continue;
        }
        command::configure(id, base, &key, m, &tiers, false)?;
        println!("✅ {id}: {base}");
    }
    if opts.contains_key("--print-env") {
        let quote = |s: &str| s.replace('\'', "'\\''");
        println!(
            "export OPENAI_BASE_URL='{}/v1'\nexport OPENAI_API_KEY='{}'",
            quote(base),
            quote(&key)
        );
    }
    Ok(())
}

async fn video(opts: &Options) -> Result<()> {
    let get = |k: &str| opts.get(k).map(String::as_str);
    let prompt = get("--prompt").ok_or("Missing --prompt")?;
    let base = format!(
        "http://{}:{}/v1/videos",
        get("--host").unwrap_or("127.0.0.1"),
        get("--port").unwrap_or("20128")
    );
    let mut body =
        json!({"model":get("--model").unwrap_or("xai/grok-imagine-video"),"prompt":prompt});
    for (k, f) in [
        ("--resolution", "resolution"),
        ("--aspect-ratio", "aspect_ratio"),
    ] {
        if let Some(v) = get(k) {
            body.set(f, v)
        }
    }
    if let Some(s) = get("--duration") {
        body.set(
            "duration",
            s.parse::<u32>().map_err(|_| "Invalid duration")?,
        )
    }
    if let Some(img) = get("--image") {
        let url = if img.starts_with("https://")
            || img.starts_with("http://")
            || img.starts_with("data:image/")
        {
            img.into()
        } else {
            let bytes = std::fs::read(img).map_err(|e| e.to_string())?;
            let mime = match img
                .rsplit('.')
                .next()
                .unwrap_or_default()
                .to_lowercase()
                .as_str()
            {
                "png" => "png",
                "jpg" | "jpeg" => "jpeg",
                "webp" => "webp",
                _ => return Err("Unsupported image format".into()),
            };
            format!("data:image/{mime};base64,{}", STANDARD.encode(bytes))
        };
        body.set("image", json!({"url":url}));
    }
    let http = client()?;
    let key = opts
        .get("--api-key")
        .cloned()
        .or_else(|| std::env::var("RORCHESTRATOR_API_KEY").ok())
        .or_else(|| std::env::var("NINE_ROUTER_API_KEY").ok());
    let auth = |r: reqwest::RequestBuilder| {
        if let Some(k) = &key {
            r.bearer_auth(k)
        } else {
            r
        }
    };
    let timeout = get("--timeout")
        .unwrap_or("600")
        .parse()
        .map_err(|_| "Invalid timeout")?;
    tokio::time::timeout(Duration::from_secs(timeout), async {
        let created = data(auth(
            http.post(format!("{base}/generations"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_string()),
        ))
        .await?;
        let id = created
            .at("request_id")
            .non_empty()
            .ok_or("No video request ID")?;
        let mut url = Url::parse(&base).map_err(|_| "Invalid host")?;
        url.path_segments_mut()
            .map_err(|_| "Invalid path")?
            .push(id);
        loop {
            let job = data(auth(http.get(url.clone()))).await?;
            match job.at("status").text() {
                "done" | "completed" => {
                    let v = job.at("video");
                    let remote = v
                        .at("url")
                        .non_empty()
                        .or_else(|| v.at("file_output").at("public_url").non_empty())
                        .ok_or("Missing video URL")?;
                    let mut res = send(http.get(remote)).await?;
                    if !res.status().is_success() {
                        return Err("Download failed".into());
                    }
                    let out = PathBuf::from(get("--output").unwrap_or("video.mp4"));
                    let tmp = out.with_extension(jsval::env::uuid());
                    struct Partial(PathBuf);
                    impl Drop for Partial {
                        fn drop(&mut self) {
                            let _ = std::fs::remove_file(&self.0);
                        }
                    }
                    let tmp = Partial(tmp);
                    let mut file = std::fs::File::create_new(&tmp.0).map_err(|e| e.to_string())?;
                    while let Some(bytes) = res.chunk().await.map_err(|_| "Download interrupted")? {
                        std::io::Write::write_all(&mut file, &bytes).map_err(|e| e.to_string())?;
                    }
                    drop(file);
                    std::fs::rename(&tmp.0, out).map_err(|e| e.to_string())?;
                    return Ok(());
                }
                "failed" | "error" | "expired" | "cancelled" => {
                    return Err("Video generation failed".into());
                }
                _ => tokio::time::sleep(Duration::from_secs(5)).await,
            }
        }
    })
    .await
    .map_err(|_| "Video request timed out")?
}
