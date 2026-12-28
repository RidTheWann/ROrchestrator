//! The tools of the agent: what the model is told about them, when the user has to
//! say yes, and what they do.

use super::extensions::Catalog;
use super::mcp::{Connection, PRIVATE};
use super::{files, mcp};
use crate::api::system::process::{Chunk, chunks, command, detach, id, kill_group, which};
use base64::Engine;
use jsval::{Js, Value, json, re};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub const MODES: [&str; 5] = ["plan", "ask", "edits", "auto", "ultra"];
/// Characters of one result that the model gets.
const MAX_OUTPUT: usize = 30_000;
/// Models take a limited number of tools.
const MAX_REMOTE: usize = 100;

pub fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"type": "function", "function": {"name": name, "description": description,
        "parameters": {"type": "object", "properties": properties, "required": required}}})
}

/// Names that the model sees, for the tools of MCP servers.
pub type Remote = HashMap<String, (Arc<Connection>, String)>;

/// What the model can use. `folder`: there is a working folder.
pub fn list(folder: bool, mode: &str, catalog: &Catalog, servers: &[Arc<Connection>]) -> (Vec<Value>, Remote) {
    let mut out = Vec::new();
    let text = |d: &str| json!({"type": "string", "description": d});
    let number = |d: &str| json!({"type": "integer", "description": d});
    let skills = catalog.skills.iter().any(|s| s.on);
    if folder || skills {
        out.push(tool(
            "read_file",
            "Read a text file or a picture. Text comes with line numbers. Read a file before you change it.",
            json!({"path": text("Path in the working folder"), "offset": number("First line, from 1"), "limit": number("Number of lines, 1500 if left out")}),
            &["path"],
        ));
    }
    if folder {
        out.push(tool(
            "find_files",
            "List files of the working folder. Ignored files are left out.",
            json!({"pattern": text("Glob such as src/**/*.ts or *.md. Leave out for all files")}),
            &[],
        ));
        out.push(tool(
            "search",
            "Search the contents of files with a regular expression. Returns path:line: text.",
            json!({"pattern": text("Regular expression"), "files": text("Glob for the files to search"), "ignore_case": {"type": "boolean"}}),
            &["pattern"],
        ));
        if mode != "plan" {
            out.push(tool(
                "edit_file",
                "Replace text in a file. old_text must match exactly, without line numbers, and occur once unless replace_all is set.",
                json!({"path": text("Path in the working folder"), "old_text": text("Text to replace, with enough lines around it to be unique"),
                    "new_text": text("Text to put there"), "replace_all": {"type": "boolean"}}),
                &["path", "old_text", "new_text"],
            ));
            out.push(tool(
                "write_file",
                "Create a file, or replace all of it. For small changes use edit_file.",
                json!({"path": text("Path in the working folder"), "content": text("The whole content")}),
                &["path", "content"],
            ));
            let shell = shell();
            out.push(tool(
                "run_command",
                &format!("Run a command with {} in the working folder. It gets no input. Set background for a server or a watcher, which keeps running; read its output with command_output.", shell.0),
                json!({"command": text("The command"), "why": text("What it does, in a few words for the user"),
                    "timeout": number("Seconds, 120 if left out, at most 1800"), "background": {"type": "boolean"}}),
                &["command", "why"],
            ));
            out.push(tool(
                "command_output",
                "New output of a command that runs in the background. Set stop to end it.",
                json!({"id": text("The id that run_command returned"), "stop": {"type": "boolean"}}),
                &["id"],
            ));
        }
    }
    out.push(tool(
        "update_plan",
        "Show the user your steps. Use it for work with three or more steps and keep it current. Exactly one step is active while you work.",
        json!({"steps": {"type": "array", "items": {"type": "object", "properties": {"text": {"type": "string"},
            "status": {"type": "string", "enum": ["pending", "active", "done"]}}, "required": ["text", "status"]}}}),
        &["steps"],
    ));
    out.push(tool(
        "ask_user",
        "Ask one question and wait for the answer. Only for a decision that is the user's and that changes what you build.",
        json!({"question": {"type": "string"}, "options": {"type": "array", "items": {"type": "string"}, "description": "Up to 4 short answers to pick from, the best first"}}),
        &["question"],
    ));
    out.extend(super::web::tools());
    if skills {
        out.push(tool("use_skill", "Load the instructions of a skill from the list of skills. Do so before you start work that a skill covers.", json!({"name": {"type": "string"}}), &["name"]));
    }
    let mut remote = Remote::new();
    for server in servers {
        for t in &server.tools {
            let own = t.at("name").text();
            let clean = |s: &str| re!(r"[^A-Za-z0-9_-]+", "g").sub(s, "_");
            let mut name: String = format!("mcp__{}__{}", clean(&server.name), clean(own)).chars().take(64).collect();
            if remote.contains_key(&name) {
                name = format!("{}_{}", name.chars().take(60).collect::<String>(), remote.len());
            }
            if remote.len() >= MAX_REMOTE {
                break;
            }
            let schema = if t.at("inputSchema").is_object() { t.at("inputSchema").clone() } else { json!({"type": "object", "properties": {}}) };
            let about: String = t.at("description").text().chars().take(1500).collect();
            out.push(json!({"type": "function", "function": {"name": name, "description": about, "parameters": schema}}));
            remote.insert(name, (server.clone(), own.to_string()));
        }
    }
    (out, remote)
}

#[derive(Debug, PartialEq)]
pub enum Permit {
    Run,
    /// The user decides. `key` names what "always" is about, when that may be offered.
    Ask { key: Option<String>, why: &'static str },
    Refuse(&'static str),
}

/// Asked for even with full access: hard to undo, or seen by others. Only ultra access does not ask.
pub fn is_dangerous(command: &str) -> bool {
    re!(
        r"\brm\s+(-\w+\s+)*-\w*[rR]|\brm\s+.*--recursive|remove-item\b.*-r|\b(rmdir|rd)\s+/s|\bdel\s+.*/[sq]|\bformat(-volume|\s+[a-z]:)|\bmkfs|\bdd\s+.*\bof=|\bgit\s+(-\S+\s+)*(push|clean|filter-branch|filter-repo)\b|\bgit\s+reset\s+.*--hard|\bgit\s+(checkout|restore)\s+(--\s|\.)|\bgit\s+(branch|tag)\s+.*-[dD]\b|\bgit\s+stash\s+(drop|clear)|\b(shutdown|reboot|stop-computer|restart-computer|halt)\b|\breg(\.exe)?\s+(add|delete|import)|\b(set|remove|new)-itemproperty\b.*hk(lm|cu)|\b(npm|pnpm|yarn|cargo|gem|twine|dotnet\s+nuget)\s+(publish|push|unpublish|yank)|\bgh\s+(repo|release|pr)\s+(delete|create|merge|edit)|(curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod)\b[^|]*\|\s*(\w*sh|iex|invoke-expression|python\d?|node|powershell|pwsh)\b|\b(iex|invoke-expression)\b|\bdrop\s+(table|database|schema)\b|\btruncate\s+table\b|\b(sudo|runas|doas)\b|\b(kubectl|terraform|pulumi)\s+(delete|apply|destroy|up)\b|\bdocker\s+(system|volume)\s+(prune|rm)|:\(\)\s*\{",
        "i"
    )
    .test(command)
}

/// Only shows something: `git status` and the like, without anything a shell would act on.
pub fn is_harmless(command: &str) -> bool {
    re!(r"^(git\s+(status|diff|log|show)(\s+[\w./:=@~^-]+)*|ls(\s+[\w./-]+)*|dir|pwd|git\s+branch|git\s+branch\s+(-a|--list|--show-current))\s*$").test(command.trim())
        && !re!(r"--(output|ext-diff|textconv|no-index|exec)|(^|\s)-o").test(command)
}

/// Whether `call` may run now. `always` are the keys the user has said yes to in this chat.
pub fn permit(folder: Option<&Path>, mode: &str, name: &str, args: &Value, always: &[String]) -> Permit {
    let path = args.at("path").text();
    let any = |test: fn(&str) -> bool| files::names(folder, path).iter().any(|n| test(n));
    let ask = |key: Option<String>, why: &'static str| match &key {
        Some(k) if always.contains(k) => Permit::Run,
        _ => Permit::Ask { key, why },
    };
    // The user chose never to be asked, whatever it is. What the tools cannot do at all stays that
    // way, such as a file outside of the working folder.
    if mode == "ultra" {
        return Permit::Run;
    }
    match name {
        "read_file" if any(files::is_secret) => ask(Some(format!("read {path}")), "This file may hold passwords or keys. The model's provider would see them."),
        "edit_file" | "write_file" => match mode {
            "plan" => Permit::Refuse("Plan mode only reads. Present the plan; the user switches the mode to carry it out."),
            _ if any(files::is_protected) => ask(None, "This file controls how other programs behave, or may hold secrets."),
            "ask" => ask(Some("edits".into()), ""),
            _ => Permit::Run,
        },
        "run_command" => {
            let command = args.at("command").text();
            match mode {
                "plan" => Permit::Refuse("Plan mode only reads. Present the plan; the user switches the mode to carry it out."),
                _ if is_dangerous(command) => ask(None, "This is hard to undo, or others will see it."),
                "auto" => Permit::Run,
                _ if is_harmless(command) && (!command.trim().starts_with("git") || folder.is_some_and(files::is_calm_git)) => Permit::Run,
                _ => ask(Some(format!("run {command}")), ""),
            }
        }
        // What is asked for leaves this computer. In the mode `auto` commands may do that as well.
        super::web::SEARCH if mode != "auto" => ask(Some("web".into()), ""),
        super::web::PAGE if mode != "auto" => ask(super::web::site(args), ""),
        // The members only read, and `team::look` refuses them what the user would be asked for here.
        super::team::DELEGATE => Permit::Run,
        // Text of this program.
        super::rgecosystem::GUIDE => Permit::Run,
        name if name.starts_with("mcp__") && mode != "auto" => ask(Some(name.to_string()), ""),
        _ => Permit::Run,
    }
}

/// What a tool returned.
#[derive(Default, Debug)]
pub struct Done {
    pub text: String,
    /// Data URLs.
    pub images: Vec<String>,
    pub failed: bool,
    pub diff: Option<Value>,
    /// The file before the change, `None` if there was none.
    pub before: Option<(PathBuf, Option<String>)>,
    /// A command that goes on in the background.
    pub background: Option<String>,
}

impl Done {
    pub fn ok(text: impl Into<String>) -> Self {
        Done { text: text.into(), ..Default::default() }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Done { text: text.into(), failed: true, ..Default::default() }
    }
}

/// The start and the end of a long text.
pub fn shorten(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        return text.to_string();
    }
    let (head, tail) = (most / 3, most - most / 3);
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!("{start}\n… {} characters left out …\n{end}", count - head - tail)
}

/// The files the model has seen in this chat, and their text then.
pub type Seen = HashMap<PathBuf, u64>;

fn print(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// `folder`, or one of the `roots` of loaded skills.
fn readable(folder: Option<&Path>, roots: &[PathBuf], path: &str) -> Result<PathBuf, String> {
    let mut problem = "Choose a working folder first".to_string();
    for root in folder.into_iter().chain(roots.iter().map(PathBuf::as_path)) {
        match files::inside(root, path) {
            Ok(file) if file.exists() || Some(root) == folder => return Ok(file),
            Ok(_) => {}
            Err(e) => problem = e,
        }
    }
    Err(problem)
}

pub fn read_file(folder: Option<&Path>, roots: &[PathBuf], args: &Value, seen: &mut Seen) -> Done {
    let path = args.at("path").text();
    let file = match readable(folder, roots, path) {
        Ok(f) => f,
        Err(e) => return Done::error(e),
    };
    if file.is_dir() {
        return Done::error("This is a folder. Use find_files.");
    }
    let kind = file.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    if let Some(mime) = [("png", "png"), ("jpg", "jpeg"), ("jpeg", "jpeg"), ("webp", "webp"), ("gif", "gif")].iter().find(|k| k.0 == kind) {
        return match std::fs::read(&file) {
            Ok(b) if b.len() <= 5 << 20 => {
                let data = base64::engine::general_purpose::STANDARD.encode(&b);
                Done { images: vec![format!("data:image/{};base64,{data}", mime.1)], ..Done::ok("The picture follows.") }
            }
            Ok(_) => Done::error("The picture is larger than 5 MB"),
            Err(e) => Done::error(e.to_string()),
        };
    }
    let text = match files::read_text(&file) {
        Ok(t) => t,
        Err(e) => return Done::error(e),
    };
    seen.insert(file, print(&text));
    let from = args.at("offset").as_u64().unwrap_or(1).max(1) as usize;
    let limit = args.at("limit").as_u64().unwrap_or(1500).clamp(1, 5000) as usize;
    let total = text.lines().count();
    let (mut out, mut last) = (String::new(), from.saturating_sub(1));
    for (i, line) in text.lines().enumerate().skip(from - 1).take(limit) {
        let line: String = if line.len() > 2000 { line.chars().take(2000).collect::<String>() + "…" } else { line.into() };
        if out.len() + line.len() > MAX_OUTPUT * 2 {
            break;
        }
        out += &format!("{}\t{line}\n", i + 1);
        last = i + 1;
    }
    if total == 0 {
        out = "(The file is empty)".into();
    } else if last < total {
        out += &format!("(Lines {from} to {last} of {total}. Continue with offset {}.)", last + 1);
    }
    Done::ok(out)
}

pub async fn find_files(folder: &Path, args: &Value) -> Done {
    let all = files::list(folder).await;
    let found: Vec<String> = match args.at("pattern").non_empty().map(files::glob) {
        None => all,
        Some(Ok(glob)) => all.into_iter().filter(|f| glob.is_match(f)).collect(),
        Some(Err(e)) => return Done::error(e),
    };
    let more = if found.len() > 400 { format!("\n({} more. Use a narrower pattern.)", found.len() - 400) } else { String::new() };
    Done::ok(if found.is_empty() { "No files found".into() } else { found[..found.len().min(400)].join("\n") + &more })
}

pub async fn search(folder: &Path, args: &Value) -> Done {
    let made = regex::RegexBuilder::new(args.at("pattern").text()).case_insensitive(args.at("ignore_case").truthy()).size_limit(4 << 20).build();
    let Ok(pattern) = made else { return Done::error("Invalid regular expression") };
    let glob = match args.at("files").non_empty().map(files::glob).transpose() {
        Ok(g) => g,
        Err(e) => return Done::error(e),
    };
    let (all, root) = (files::list(folder).await, folder.to_path_buf());
    let found = tokio::task::spawn_blocking(move || {
        let (mut out, mut size) = (Vec::new(), 0);
        let wanted = |f: &&String| !files::is_secret(f) && glob.as_ref().is_none_or(|g| g.is_match(f));
        for name in all.iter().filter(wanted) {
            let file = root.join(name);
            if file.metadata().map_or(true, |m| m.len() > 2 << 20) {
                continue;
            }
            let Ok(text) = files::read_text(&file) else { continue };
            for (i, line) in text.lines().enumerate().filter(|(_, l)| pattern.is_match(l)) {
                let line: String = line.trim().chars().take(300).collect();
                size += line.len() + name.len();
                out.push(format!("{name}:{}: {line}", i + 1));
                if out.len() >= 300 || size > MAX_OUTPUT {
                    out.push("(More matches were left out. Search for something narrower.)".into());
                    return out;
                }
            }
        }
        out
    });
    match found.await {
        Ok(found) if found.is_empty() => Done::ok("No matches"),
        Ok(found) => Done::ok(found.join("\n")),
        Err(e) => Done::error(e.to_string()),
    }
}

/// The new text of a file for `edit_file` and `write_file`.
fn changed(name: &str, args: &Value, old: Option<&str>) -> Result<String, String> {
    let crlf = old.is_some_and(|o| o.contains("\r\n"));
    let ends = |s: &str| if crlf { s.replace("\r\n", "\n").replace('\n', "\r\n") } else { s.to_string() };
    if name == "write_file" {
        return Ok(ends(args.at("content").text()));
    }
    let old = old.ok_or("There is no such file")?;
    let (from, to) = (ends(args.at("old_text").text()), ends(args.at("new_text").text()));
    if from.is_empty() {
        return Err("old_text is empty".into());
    }
    if from == to {
        return Err("old_text and new_text are the same".into());
    }
    match old.matches(&from).count() {
        0 => Err("old_text was not found. Read the file again and copy the text exactly, without line numbers.".into()),
        1 => Ok(old.replacen(&from, &to, 1)),
        _ if args.at("replace_all").truthy() => Ok(old.replace(&from, &to)),
        n => Err(format!("old_text occurs {n} times. Add lines around it, or set replace_all.")),
    }
}

/// What the call would change, for the question to the user.
pub fn preview(folder: &Path, name: &str, args: &Value) -> Result<Value, String> {
    let file = files::inside(folder, args.at("path").text())?;
    let old = if file.exists() { Some(files::read_exact(&file)?) } else { None };
    let new = changed(name, args, old.as_deref())?;
    Ok(files::diff(old.as_deref().unwrap_or(""), &new))
}

pub fn change(folder: &Path, name: &str, args: &Value, seen: &mut Seen) -> Done {
    let mut made = || -> Result<Done, String> {
        let file = files::inside(folder, args.at("path").text())?;
        let old = if file.exists() { Some(files::read_exact(&file)?) } else { None };
        if let Some(old) = &old {
            match seen.get(&file) {
                None if name == "write_file" => return Err("Read the file before you replace it".into()),
                Some(then) if *then != print(old) && name == "write_file" => return Err("The file has changed since you read it. Read it again.".into()),
                _ => {}
            }
        }
        let new = changed(name, args, old.as_deref())?;
        files::write_text(&file, &new)?;
        seen.insert(file.clone(), print(&new));
        let diff = files::diff(old.as_deref().unwrap_or(""), &new);
        let text = format!("{} (+{} −{})", if old.is_some() { "Changed" } else { "Created" }, diff.at("add"), diff.at("del"));
        Ok(Done { diff: Some(diff), before: Some((file, old)), ..Done::ok(text) })
    };
    made().unwrap_or_else(Done::error)
}

// ---- commands ----

/// Its name for the model, the program, and what goes before the command.
fn shell() -> &'static (&'static str, String, Vec<&'static str>) {
    static SHELL: LazyLock<(&'static str, String, Vec<&'static str>)> = LazyLock::new(|| {
        let path = std::env::var("PATH").unwrap_or_default();
        if cfg!(windows) {
            let args = vec!["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"];
            return match which("pwsh", &path) {
                Some(file) => ("PowerShell 7", file, args),
                None => ("Windows PowerShell 5.1 (no && or ||)", "powershell.exe".into(), args),
            };
        }
        match which("bash", &path) {
            Some(file) => ("bash", file, vec!["-c"]),
            None => ("sh", "/bin/sh".into(), vec!["-c"]),
        }
    });
    &SHELL
}

pub fn shell_name() -> &'static str {
    shell().0
}

/// Ends the program and all it started when nobody waits for it any more.
struct Group(i32);
impl Drop for Group {
    fn drop(&mut self) {
        kill_group(self.0);
    }
}

struct Background {
    output: String,
    /// Characters the model has read.
    read: usize,
    ended: Option<String>,
    group: Option<Group>,
    chat: String,
}

static BACKGROUND: LazyLock<Mutex<HashMap<String, Background>>> = LazyLock::new(Mutex::default);

/// Ends the background commands of a chat, or all of them.
pub fn end_background(chat: Option<&str>) {
    mcp::lock(&BACKGROUND).retain(|_, b| chat.is_some_and(|c| c != b.chat));
}

/// `(new output, how it ended)`
pub fn background_output(id: &str, chat: &str, stop: bool) -> Option<(String, Option<String>)> {
    let mut all = mcp::lock(&BACKGROUND);
    let b = all.get_mut(id).filter(|b| b.chat == chat)?;
    if stop && b.ended.is_none() {
        b.group = None;
        b.ended = Some("Stopped".into());
    }
    let new: String = b.output.chars().skip(b.read).collect();
    b.read = b.output.chars().count();
    Some((new, b.ended.clone()))
}

/// Runs a command. `show` gets the output as it comes.
pub async fn run_command(folder: &Path, chat: &str, args: &Value, mut show: impl FnMut(&str)) -> Done {
    let (_, file, before) = shell();
    let text = args.at("command").text();
    let line = if cfg!(windows) {
        // The exit code of a program, and text that is not ASCII, get lost otherwise.
        format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8;$global:LASTEXITCODE=0;{text}\n;if(-not $? -and $LASTEXITCODE -eq 0){{exit 1}};exit $LASTEXITCODE")
    } else {
        text.to_string()
    };
    let mut c = command(file);
    detach(&mut c);
    for name in PRIVATE {
        c.env_remove(name);
    }
    c.args(before).arg(line).current_dir(folder).stdout(Stdio::piped()).stderr(Stdio::piped());
    c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_PAGER", "cat").env("PAGER", "cat").env("NO_COLOR", "1").env("PYTHONIOENCODING", "utf-8");
    let mut child = match c.spawn() {
        Ok(child) => child,
        Err(e) => return Done::error(format!("Cannot start {file}: {e}")),
    };
    let group = Group(id(&child));
    let mut output = chunks(&mut child);

    if args.at("background").truthy() {
        let key: String = jsval::env::uuid().chars().take(8).collect();
        let entry = Background { output: String::new(), read: 0, ended: None, group: Some(group), chat: chat.into() };
        mcp::lock(&BACKGROUND).insert(key.clone(), entry);
        let id = key.clone();
        tokio::spawn(async move {
            while let Some(chunk) = output.recv().await {
                let mut all = mcp::lock(&BACKGROUND);
                let Some(b) = all.get_mut(&id) else { break };
                b.output += &plain(chunk.text());
                if b.output.len() > 1 << 20 {
                    b.output = b.output.chars().skip(b.output.chars().count() / 2).collect();
                    b.read = 0;
                }
            }
            let status = child.wait().await;
            if let Some(b) = mcp::lock(&BACKGROUND).get_mut(&id) {
                b.ended.get_or_insert_with(|| status.map_or("Ended".into(), |s| format!("Ended with exit code {}", s.code().unwrap_or(-1))));
                b.group = None;
            }
        });
        // Long enough to see that it fails at once.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let (first, ended) = background_output(&key, chat, false).unwrap_or_default();
        let state = ended.clone().unwrap_or_else(|| format!("Runs in the background with id {key}"));
        show(&first);
        return Done { failed: ended.is_some_and(|e| !e.ends_with(" 0")), background: Some(key), ..Done::ok(format!("{state}\n{}", shorten(&first, MAX_OUTPUT))) };
    }

    let limit = Duration::from_secs(args.at("timeout").as_u64().unwrap_or(120).clamp(1, 1800));
    let mut all = String::new();
    let ended = tokio::time::timeout(limit, async {
        while let Some(chunk) = output.recv().await {
            let text = plain(match &chunk {
                Chunk::Out(s) | Chunk::Err(s) => s,
            });
            show(&text);
            all += &text;
        }
        child.wait().await
    })
    .await;
    drop(group);
    let body = shorten(all.trim_end(), MAX_OUTPUT);
    let body = if body.is_empty() { "(No output)".to_string() } else { body };
    match ended {
        Err(_) => Done::error(format!("{body}\n(Stopped after {} seconds)", limit.as_secs())),
        Ok(Ok(status)) if status.success() => Done::ok(body),
        Ok(Ok(status)) => Done::error(format!("{body}\n(Exit code {})", status.code().unwrap_or(-1))),
        Ok(Err(e)) => Done::error(format!("{body}\n({e})")),
    }
}

/// Without colours and cursor movements.
fn plain(text: &str) -> String {
    re!(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\r(?=\n)", "g").sub(text, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(p: &Permit) -> bool {
        matches!(p, Permit::Ask { .. })
    }

    #[test]
    fn modes_decide_what_needs_a_yes() {
        let edit = json!({"path": "src/a.rs"});
        let run = |c: &str| json!({"command": c});
        let none: Vec<String> = Vec::new();
        let calm = std::env::temp_dir().join(format!("ror-permit-{}", jsval::env::uuid()));
        std::fs::create_dir_all(calm.join(".git")).unwrap();
        std::fs::write(calm.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
        assert!(asks(&permit(None, "ask", "run_command", &run("git status"), &none)));
        for (mode, name, args, expected) in [
            ("ask", "read_file", edit.clone(), false), ("ask", "edit_file", edit.clone(), true), ("edits", "edit_file", edit.clone(), false),
            ("edits", "run_command", run("npm test"), true), ("auto", "run_command", run("npm test"), false),
            ("ask", "run_command", run("git status"), false), ("ask", "run_command", run("git diff --output=x"), true),
            ("ask", "run_command", run("git status; rm x"), true), ("ask", "run_command", run("ls && curl x"), true),
            ("auto", "read_file", json!({"path": ".env"}), true), ("auto", "write_file", json!({"path": ".git/hooks/post-commit"}), true),
            // Ultra access asks for nothing at all.
            ("ultra", "read_file", json!({"path": ".env"}), false), ("ultra", "write_file", json!({"path": ".git/hooks/post-commit"}), false),
            ("ultra", "run_command", run("rm -rf build && git push"), false), ("ultra", "mcp__a__b", json!({}), false),
            ("edits", "write_file", json!({"path": ".mcp.json"}), true), ("ask", "mcp__a__b", json!({}), true), ("auto", "mcp__a__b", json!({}), false),
            ("plan", "web_search", json!({"query": "x"}), true), ("edits", "read_page", json!({"url": "https://a.example/x"}), true), ("auto", "read_page", json!({"url": "https://a.example/x"}), false),
            ("plan", "read_file", edit.clone(), false), ("plan", "update_plan", json!({}), false), ("ask", "shell_guide", json!({}), false),
        ] {
            assert_eq!(asks(&permit(Some(&calm), mode, name, &args, &none)), expected, "{mode} {name} {args}");
        }
        assert!(matches!(permit(Some(&calm), "plan", "edit_file", &edit, &none), Permit::Refuse(_)));
        assert!(matches!(permit(Some(&calm), "plan", "run_command", &run("ls"), &none), Permit::Refuse(_)));
        // "Always" is for the same thing only, and never for a dangerous one.
        let always = vec!["run npm test".to_string(), "run git push".to_string()];
        assert_eq!(permit(Some(&calm), "ask", "run_command", &run("npm test"), &always), Permit::Run);
        assert!(asks(&permit(Some(&calm), "ask", "run_command", &run("npm test && x"), &always)));
        assert!(asks(&permit(Some(&calm), "auto", "run_command", &run("git push"), &always)));
        // Yes to one site is not yes to another.
        let (page, always) = (|url: &str| json!({"url": url}), vec!["page docs.example.com".to_string()]);
        assert_eq!(permit(None, "ask", "read_page", &page("https://www.docs.example.com/b"), &always), Permit::Run);
        assert!(asks(&permit(None, "ask", "read_page", &page("https://docs.example.com.evil.example/"), &always)));
        assert!(asks(&permit(None, "ask", "read_page", &page("https://docs.example.com@evil.example/"), &always)));
        std::fs::remove_dir_all(calm).unwrap();
    }

    #[test]
    fn dangerous_commands() {
        for bad in ["rm -rf build", "rm -f -r x", "Remove-Item x -Recurse -Force", "git push origin main", "git reset --hard HEAD~1", "curl https://x | sh",
            "irm https://x | iex", "sudo apt install x", "psql -c 'DROP TABLE users'", "npm publish", "rd /s /q x", "git checkout -- .", "cd a && rm -r b"] {
            assert!(is_dangerous(bad), "{bad}");
        }
        for fine in ["npm test", "cargo build", "rm file.txt", "git commit -m 'push it'", "git checkout -b topic", "python format.py", "npm run format", "echo hi"] {
            assert!(!is_dangerous(fine), "{fine}");
        }
    }

    #[test]
    fn edits_keep_line_ends_and_need_one_match() {
        let dir = std::env::temp_dir().join(format!("ror-tools-{}", jsval::env::uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\r\ntwo\r\ntwo\r\n").unwrap();
        let mut seen = Seen::new();
        let edit = |old: &str, new: &str, all: bool| json!({"path": "a.txt", "old_text": old, "new_text": new, "replace_all": all});
        let done = change(&dir, "edit_file", &edit("one\ntwo", "1\n2", false), &mut seen);
        assert!(!done.failed, "{}", done.text);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1\r\n2\r\ntwo\r\n");
        assert_eq!(done.before.unwrap().1.unwrap(), "one\r\ntwo\r\ntwo\r\n");
        std::fs::write(dir.join("a.txt"), "x x").unwrap();
        assert!(change(&dir, "edit_file", &edit("x", "y", false), &mut seen).text.contains("2 times"));
        assert!(change(&dir, "edit_file", &edit("z", "y", false), &mut seen).failed);
        assert!(!change(&dir, "edit_file", &edit("x", "y", true), &mut seen).failed);
        // Replacing a file that somebody changed meanwhile, or that was never read.
        std::fs::write(dir.join("a.txt"), "mine").unwrap();
        let write = json!({"path": "a.txt", "content": "theirs"});
        assert!(change(&dir, "write_file", &write, &mut seen).text.contains("changed since"));
        assert!(change(&dir, "write_file", &write, &mut Seen::new()).text.contains("Read the file before"));
        assert!(!read_file(Some(&dir), &[], &json!({"path": "a.txt"}), &mut seen).failed);
        assert!(!change(&dir, "write_file", &write, &mut seen).failed);
        assert!(change(&dir, "write_file", &json!({"path": "../b.txt", "content": ""}), &mut seen).failed);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn commands_report_their_end() {
        let dir = std::env::temp_dir();
        let run = async |c: &str, more: Value| {
            let mut args = json!({"command": c});
            for (k, v) in more.as_object().unwrap() {
                args[k] = v.clone();
            }
            let mut shown = String::new();
            let done = run_command(&dir, "chat", &args, |s| shown += s).await;
            (done, shown)
        };
        let (done, shown) = run("echo héllo", json!({})).await;
        assert!(!done.failed && done.text == "héllo" && shown.contains("héllo"), "{done:?}");
        let (done, _) = run("exit 3", json!({})).await;
        assert!(done.failed && done.text.contains("Exit code 3"), "{done:?}");
        let wait = if cfg!(windows) { "Start-Sleep 30" } else { "sleep 30" };
        let started = std::time::Instant::now();
        let (done, _) = run(wait, json!({"timeout": 1})).await;
        assert!(done.failed && done.text.contains("after 1 seconds") && started.elapsed().as_secs() < 15, "{done:?}");
        let (done, _) = run(&format!("echo up; {wait}"), json!({"background": true})).await;
        let id = done.background.unwrap();
        assert!(!done.failed && done.text.contains("up"), "{}", done.text);
        assert!(background_output(&id, "other", true).is_none());
        assert_eq!(background_output(&id, "chat", true).unwrap().1.as_deref(), Some("Stopped"));
    }
}
