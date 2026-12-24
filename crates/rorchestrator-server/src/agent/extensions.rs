//! What the user has installed in their coding agents: skills, commands, plugins and
//! MCP servers. Files are only read. Nothing in them runs before the user switches a
//! server on here, and hooks never do. One plugin is built in: [`rgecosystem`].

use super::rgecosystem;
use crate::api::cli_tools::{config, toml};
use jsval::{Js, Value, json, re};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Where one agent keeps its things, below the home directory and below a project.
struct Host {
    label: &'static str,
    skills: &'static [&'static str],
    commands: &'static [&'static str],
    project_skills: &'static [&'static str],
    project_commands: &'static [&'static str],
}

const HOSTS: [Host; 12] = [
    Host {
        label: "Claude Code",
        skills: &[".claude/skills"],
        commands: &[".claude/commands"],
        project_skills: &[".claude/skills"],
        project_commands: &[".claude/commands"],
    },
    Host {
        label: "Codex",
        skills: &[".agents/skills", ".codex/skills", ".codex/skills/.system"],
        commands: &[".codex/prompts"],
        project_skills: &[".agents/skills", ".codex/skills"],
        project_commands: &[],
    },
    Host {
        label: "Gemini CLI",
        skills: &[".gemini/skills"],
        commands: &[".gemini/commands"],
        project_skills: &[".gemini/skills"],
        project_commands: &[".gemini/commands"],
    },
    Host { label: "Antigravity", skills: &[".gemini/config/skills", ".gemini/antigravity/skills"], commands: &[], project_skills: &[".agent/skills"], project_commands: &[] },
    Host { label: "GitHub Copilot", skills: &[".copilot/skills"], commands: &[], project_skills: &[".github/skills"], project_commands: &[] },
    Host {
        label: "Cursor",
        skills: &[".cursor/skills"],
        commands: &[".cursor/commands"],
        project_skills: &[".cursor/skills"],
        project_commands: &[".cursor/commands"],
    },
    Host { label: "Kiro", skills: &[".kiro/skills"], commands: &[], project_skills: &[".kiro/skills"], project_commands: &[] },
    Host {
        label: "Qoder",
        skills: &[".qoder/skills"],
        commands: &[".qoder/commands"],
        project_skills: &[".qoder/skills"],
        project_commands: &[".qoder/commands"],
    },
    Host {
        label: "OpenCode",
        skills: &[".config/opencode/skills", ".config/opencode/skill"],
        commands: &[".config/opencode/commands", ".config/opencode/command"],
        project_skills: &[".opencode/skills", ".opencode/skill"],
        project_commands: &[".opencode/commands", ".opencode/command"],
    },
    Host { label: "Windsurf", skills: &[".codeium/windsurf/skills"], commands: &[], project_skills: &[".windsurf/skills"], project_commands: &[] },
    Host { label: "Factory Droid", skills: &[".factory/skills"], commands: &[".factory/commands"], project_skills: &[".factory/skills"], project_commands: &[] },
    Host { label: "Roo Code", skills: &[".roo/skills"], commands: &[".roo/commands"], project_skills: &[".roo/skills"], project_commands: &[] },
];

/// Files with MCP servers: label, path below the home directory or the project, key.
const SERVER_FILES: [(&str, &str, &str); 14] = [
    ("Claude Code", ".claude.json", "mcpServers"),
    ("Gemini CLI", ".gemini/settings.json", "mcpServers"),
    ("Antigravity", ".gemini/config/mcp_config.json", "mcpServers"),
    ("Antigravity", ".gemini/antigravity/mcp_config.json", "mcpServers"),
    ("GitHub Copilot", ".copilot/mcp-config.json", "mcpServers"),
    ("Cursor", ".cursor/mcp.json", "mcpServers"),
    ("Kiro", ".kiro/settings/mcp.json", "mcpServers"),
    ("Qoder", ".qoder/settings.json", "mcpServers"),
    ("OpenCode", ".config/opencode/opencode.json", "mcp"),
    ("OpenCode", ".config/opencode/opencode.jsonc", "mcp"),
    ("Windsurf", ".codeium/windsurf/mcp_config.json", "mcpServers"),
    ("Factory Droid", ".factory/mcp.json", "mcpServers"),
    ("Kilo Code", ".config/kilo/kilo.jsonc", "mcp"),
    ("Trae", ".trae/mcp.json", "mcpServers"),
];
const PROJECT_SERVER_FILES: [(&str, &str, &str); 8] = [
    ("Claude Code", ".mcp.json", "mcpServers"),
    ("Gemini CLI", ".gemini/settings.json", "mcpServers"),
    ("Antigravity", ".agents/mcp_config.json", "mcpServers"),
    ("GitHub Copilot", ".github/mcp.json", "mcpServers"),
    ("Cursor", ".cursor/mcp.json", "mcpServers"),
    ("Kiro", ".kiro/settings/mcp.json", "mcpServers"),
    ("OpenCode", "opencode.json", "mcp"),
    ("VS Code", ".vscode/mcp.json", "servers"),
];

#[derive(Clone, Debug)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Its `SKILL.md`. Empty for the one that is built in.
    pub file: PathBuf,
    pub sources: Vec<&'static str>,
    pub plugin: Option<String>,
    pub project: bool,
    /// The model may pick it by itself.
    pub auto: bool,
    pub on: bool,
    content: [u8; 32],
}

#[derive(Clone, Debug)]
pub struct Command {
    pub name: String,
    pub description: String,
    pub hint: String,
    pub text: String,
    pub source: &'static str,
}

#[derive(Clone, Debug)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub source: &'static str,
    pub skills: usize,
    pub commands: usize,
    pub servers: usize,
    pub on: bool,
}

#[derive(Clone, Debug)]
pub enum Launch {
    Program { command: String, args: Vec<String>, env: Vec<(String, String)>, cwd: Option<PathBuf> },
    Http { url: String, headers: Vec<(String, String)> },
    /// Why it cannot run here.
    Not(String),
}

#[derive(Clone, Debug)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub sources: Vec<&'static str>,
    pub plugin: Option<String>,
    pub project: bool,
    pub launch: Launch,
    /// Variables without a value.
    pub missing: Vec<String>,
    pub on: bool,
}

impl Server {
    /// Changes when something else would be started, which then needs a new yes.
    pub fn fingerprint(&self) -> String {
        let what = match &self.launch {
            Launch::Program { command, args, env, cwd } => {
                let names: Vec<&String> = env.iter().map(|e| &e.0).collect();
                format!("{command}\0{args:?}\0{names:?}\0{cwd:?}")
            }
            Launch::Http { url, headers } => format!("{url}\0{:?}", headers.iter().map(|h| &h.0).collect::<Vec<_>>()),
            Launch::Not(why) => why.clone(),
        };
        hex::encode(Sha256::digest(what))
    }

    /// What it is, without values that may be secret.
    pub fn shown(&self) -> String {
        match &self.launch {
            Launch::Program { command, args, .. } => {
                let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
                let mut hide = false;
                let args = args.iter().map(|a| {
                    let secret = re!("key|token|secret|password|auth", "i").test(a);
                    let hidden = hide || (secret && a.contains('='));
                    hide = secret && a.starts_with('-') && !a.contains('=');
                    if hidden { "…" } else { a }
                });
                std::iter::once(name).chain(args).collect::<Vec<_>>().join(" ")
            }
            Launch::Http { url, .. } => url::Url::parse(url).map_or_else(|_| "?".into(), |u| {
                format!("{}{}", u.origin().ascii_serialization(), if u.path().len() > 60 { "/…" } else { u.path() })
            }),
            Launch::Not(why) => why.clone(),
        }
    }
}

#[derive(Clone, Default, Debug)]
pub struct Catalog {
    pub skills: Vec<Skill>,
    pub commands: Vec<Command>,
    pub plugins: Vec<Plugin>,
    pub servers: Vec<Server>,
}

impl Skill {
    pub fn is_built_in(&self) -> bool {
        self.file.as_os_str().is_empty()
    }
}

impl Catalog {
    /// Whether the agent gets help with the shell of this computer.
    pub fn helps_with_shell(&self) -> bool {
        self.plugins.iter().any(|p| p.on && p.id == rgecosystem::ID)
    }
}

/// The choices of the user: `{off: {skills: [name], plugins: [id]}, servers: {id: fingerprint}}`.
pub fn choices() -> Value {
    crate::settings().map(|s| s.at("agentChat").clone()).unwrap_or_default()
}

/// Everything that is installed, as seen from `folder`.
pub async fn scan(folder: Option<PathBuf>) -> Catalog {
    let home = std::env::home_dir().unwrap_or_default();
    tokio::task::spawn_blocking(move || Scan::new(&home, folder.as_deref(), choices()).run()).await.unwrap_or_default()
}

struct Scan<'a> {
    home: &'a Path,
    folder: Option<&'a Path>,
    choices: Value,
    out: Catalog,
}

/// Paths, variables and names that hold inside one plugin.
struct Inside<'a> {
    plugin: &'a str,
    root: &'a Path,
    vars: HashMap<String, String>,
}

impl<'a> Scan<'a> {
    fn new(home: &'a Path, folder: Option<&'a Path>, choices: Value) -> Self {
        Self { home, folder, choices, out: Catalog::default() }
    }

    /// `~/.claude` and the like, which some agents let the user move.
    fn at_home(&self, path: &str) -> PathBuf {
        for (dir, name) in [(".claude", "CLAUDE_CONFIG_DIR"), (".codex", "CODEX_HOME"), (".copilot", "COPILOT_HOME")] {
            if let Some(rest) = path.strip_prefix(dir).filter(|r| r.is_empty() || r.starts_with('/'))
                && let Some(moved) = std::env::var_os(name).filter(|v| !v.is_empty())
            {
                return PathBuf::from(moved).join(rest.trim_start_matches('/'));
            }
        }
        self.home.join(path)
    }

    fn off(&self, kind: &str, name: &str) -> bool {
        self.choices.at("off").at(kind).items().iter().any(|v| v.eq_str(name))
    }

    fn run(mut self) -> Catalog {
        // First, so that a copy of its skill in another agent is not listed again.
        self.built_in();
        let codex = toml::load(&self.at_home(".codex/config.toml")).ok().flatten().map(|d| d.value).unwrap_or_default();
        for host in &HOSTS {
            if let Some(folder) = self.folder {
                for dir in host.project_skills {
                    self.skills(&folder.join(dir), host.label, None, true);
                }
                for dir in host.project_commands {
                    self.commands(&folder.join(dir), host.label, None);
                }
            }
            for dir in host.skills {
                self.skills(&self.at_home(dir), host.label, None, false);
            }
            for dir in host.commands {
                self.commands(&self.at_home(dir), host.label, None);
            }
        }
        // Skills that Codex itself was told to leave out.
        for entry in codex.at("skills").at("config").items().iter().filter(|e| e.at("enabled") == &Value::Bool(false)) {
            let path = Path::new(entry.at("path").text());
            self.out.skills.retain(|s| {
                let same = s.file == path || s.file.parent() == Some(path) || entry.at("name").eq_str(&s.name);
                !(same && s.sources == ["Codex"])
            });
        }

        if let Some(folder) = self.folder {
            for (label, file, key) in PROJECT_SERVER_FILES {
                self.server_file(label, &folder.join(file), key, true);
            }
            let projects = read_json(&self.at_home(".claude.json"));
            let here = folder.to_string_lossy();
            let same = |p: &str| p.replace('\\', "/").trim_end_matches('/').eq_ignore_ascii_case(here.replace('\\', "/").trim_end_matches('/'));
            for (_, project) in projects.at("projects").as_object().into_iter().flatten().filter(|(p, _)| same(p)) {
                self.servers("Claude Code", project.at("mcpServers"), None, true);
            }
            let own = toml::load(&folder.join(".codex/config.toml")).ok().flatten().map(|d| d.value).unwrap_or_default();
            self.servers("Codex", own.at("mcp_servers"), None, true);
        }
        for (label, file, key) in SERVER_FILES {
            self.server_file(label, &self.at_home(file), key, false);
        }
        self.servers("Codex", codex.at("mcp_servers"), None, false);

        self.claude_plugins("Claude Code", ".claude", "installed_plugins.json");
        self.claude_plugins("Qoder", ".qoder", "installed_plugins_v2.json");
        self.codex_plugins(&codex);
        let enabled = read_json(&self.at_home(".gemini/extensions/extension-enablement.json"));
        for root in dirs(&self.at_home(".gemini/extensions")) {
            let name = file_name(&root);
            let off = enabled.at(&name).at("overrides").items().iter().any(|o| o.text().starts_with('!'));
            if !off {
                self.plugin("Gemini CLI", &name, &root);
            }
        }
        for (label, dir) in [("Antigravity", ".gemini/config/plugins"), ("Cursor", ".cursor/plugins/local")] {
            for root in dirs(&self.at_home(dir)) {
                self.plugin(label, &file_name(&root), &root);
            }
        }
        for market in dirs(&self.at_home(".copilot/installed-plugins")) {
            for root in dirs(&market) {
                self.plugin("GitHub Copilot", &file_name(&root), &root);
            }
        }

        self.out.skills.sort_by_key(|s| (!s.project, s.name.to_lowercase()));
        self.out.commands.sort_by_key(|c| c.name.to_lowercase());
        self.out.servers.sort_by_key(|s| (!s.project, s.name.to_lowercase()));
        self.out
    }

    fn built_in(&mut self) {
        let on = !self.off("plugins", rgecosystem::ID);
        let (front, body) = front(rgecosystem::SKILL_TEXT);
        if on {
            self.out.skills.push(Skill {
                on: !self.off("skills", rgecosystem::SKILL),
                name: rgecosystem::SKILL.into(),
                description: front.at("description").text().into(),
                file: PathBuf::new(),
                sources: vec!["ROrchestrator"],
                plugin: Some(rgecosystem::NAME.into()),
                project: false,
                auto: true,
                content: Sha256::digest(body.trim()).into(),
            });
        }
        self.out.plugins.push(Plugin {
            id: rgecosystem::ID.into(),
            name: rgecosystem::NAME.into(),
            description: rgecosystem::ABOUT.into(),
            version: rgecosystem::VERSION.into(),
            source: "ROrchestrator",
            skills: 1,
            commands: 0,
            servers: 0,
            on,
        });
    }

    /// `installed_plugins.json`, and the switches in `settings.json`.
    fn claude_plugins(&mut self, label: &'static str, dir: &str, list: &str) {
        let installed = read_json(&self.at_home(&format!("{dir}/plugins/{list}")));
        let settings = read_json(&self.at_home(&format!("{dir}/settings.json")));
        for (id, entries) in installed.at("plugins").as_object().into_iter().flatten() {
            if settings.at("enabledPlugins").at(id) == &Value::Bool(false) {
                continue;
            }
            let entries = if entries.is_array() { entries.items() } else { std::slice::from_ref(entries) };
            let here = |e: &&Value| match e.at("projectPath").non_empty() {
                Some(path) => self.folder.is_some_and(|f| f.starts_with(path)),
                None => true,
            };
            if let Some(entry) = entries.iter().rfind(here) {
                self.plugin(label, id, &PathBuf::from(entry.at("installPath").text()));
            }
        }
    }

    /// `[plugins."name@market"]`, and the copies in the cache.
    fn codex_plugins(&mut self, config: &Value) {
        for (id, plugin) in config.at("plugins").as_object().into_iter().flatten() {
            let Some((name, market)) = id.rsplit_once('@').filter(|_| plugin.at("enabled") != &Value::Bool(false)) else { continue };
            let versions = dirs(&self.at_home(&format!(".codex/plugins/cache/{market}/{name}")));
            let newest = versions.iter().max_by_key(|v| (file_name(v) == "latest", v.metadata().and_then(|m| m.modified()).ok()));
            if let Some(root) = newest {
                self.plugin("Codex", id, root);
            }
        }
    }

    fn plugin(&mut self, label: &'static str, id: &str, root: &Path) {
        if !root.is_dir() {
            return;
        }
        let manifests = [".claude-plugin/plugin.json", ".codex-plugin/plugin.json", ".qoder-plugin/plugin.json", ".cursor-plugin/plugin.json", "plugin.json", "gemini-extension.json"];
        let manifest = manifests.iter().map(|m| read_json(&root.join(m))).find(Js::truthy).unwrap_or_default();
        let name = manifest.at("name").non_empty().unwrap_or(id.split('@').next().unwrap_or(id)).to_string();
        let key = format!("{label}:{id}");
        let on = !self.off("plugins", &key);
        let before = (self.out.skills.len(), self.out.commands.len(), self.out.servers.len());

        let own = |v: &Value| -> Vec<PathBuf> {
            let list = if v.is_array() { v.items().to_vec() } else { vec![v.clone()] };
            list.iter().filter_map(Js::non_empty).filter_map(|p| below(root, p)).collect()
        };
        let mut places = vec![root.join("skills")];
        places.extend(own(manifest.at("skills")));
        places.dedup();
        for dir in &places {
            self.skills(dir, label, Some(&name), false);
        }
        if root.join("SKILL.md").is_file() {
            self.skill(root, label, Some(&name), false);
        }
        let commands = own(manifest.at("commands"));
        for dir in if commands.is_empty() { vec![root.join("commands")] } else { commands } {
            self.commands(&dir, label, Some(&name));
        }

        let slashes = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let mut vars: HashMap<String, String> = ["CLAUDE_PLUGIN_ROOT", "CODEX_PLUGIN_ROOT", "QODER_PLUGIN_ROOT", "CURSOR_PLUGIN_ROOT", "PLUGIN_ROOT", "extensionPath"]
            .map(|v| (v.to_string(), slashes(root)))
            .into();
        vars.insert("/".into(), std::path::MAIN_SEPARATOR.to_string());
        vars.insert("pathSeparator".into(), std::path::MAIN_SEPARATOR.to_string());
        vars.insert("workspacePath".into(), self.folder.map(slashes).unwrap_or_default());
        let settings = read_json(&self.at_home(".claude/settings.json"));
        for (option, value) in settings.at("pluginConfigs").at(id).at("options").as_object().into_iter().flatten() {
            vars.insert(format!("user_config.{option}"), jsval::js_string(value));
        }
        let inside = Inside { plugin: &name, root, vars };
        let mut listed = Value::Null;
        for v in [manifest.at("mcpServers").clone(), ".mcp.json".into(), "mcp.json".into()] {
            listed = match v.as_str() {
                Some(file) => below(root, file).map(|f| read_json(&f)).unwrap_or_default(),
                None => v,
            };
            if listed.truthy() {
                break;
            }
        }
        let list = if listed.at("mcpServers").truthy() { listed.at("mcpServers").clone() } else { listed };
        self.servers(label, &list, Some(&inside), false);

        let count = (self.out.skills.len() - before.0, self.out.commands.len() - before.1, self.out.servers.len() - before.2);
        if !on {
            self.out.skills.truncate(before.0);
            self.out.commands.truncate(before.1);
            self.out.servers.truncate(before.2);
        }
        self.out.plugins.push(Plugin {
            id: key,
            name,
            description: manifest.at("description").text().into(),
            version: manifest.at("version").text().into(),
            source: label,
            skills: count.0,
            commands: count.1,
            servers: count.2,
            on,
        });
    }

    /// `dir/<name>/SKILL.md`, or `dir/SKILL.md` itself.
    fn skills(&mut self, dir: &Path, label: &'static str, plugin: Option<&str>, project: bool) {
        if dir.join("SKILL.md").is_file() {
            return self.skill(dir, label, plugin, project);
        }
        for dir in dirs(dir).iter().filter(|d| d.join("SKILL.md").is_file()) {
            self.skill(dir, label, plugin, project);
        }
    }

    fn skill(&mut self, dir: &Path, label: &'static str, plugin: Option<&str>, project: bool) {
        let file = dir.join("SKILL.md");
        let Some(text) = read(&file) else { return };
        let (front, body) = front(&text);
        let content: [u8; 32] = Sha256::digest(body.trim()).into();
        // The same skill is often installed for several agents.
        if let Some(same) = self.out.skills.iter_mut().find(|s| s.content == content) {
            if !same.sources.contains(&label) {
                same.sources.push(label);
            }
            return;
        }
        let name = front.at("name").non_empty().map_or_else(|| file_name(dir), str::to_string);
        let mut name = match plugin {
            Some(plugin) if plugin != name => format!("{plugin}:{name}"),
            _ => name,
        };
        name.retain(|c| !c.is_whitespace() && !c.is_control());
        if self.out.skills.iter().any(|s| s.name == name) {
            // The nearest one wins, as in the agents themselves.
            return;
        }
        let words = |v: &Value| v.text().split_whitespace().collect::<Vec<_>>().join(" ");
        self.out.skills.push(Skill {
            on: !self.off("skills", &name),
            description: words(front.at("description")),
            auto: front.at("disable-model-invocation") != &Value::Bool(true),
            name,
            file,
            sources: vec![label],
            plugin: plugin.map(str::to_string),
            project,
            content,
        });
    }

    /// Markdown or TOML files; a folder is part of the name.
    fn commands(&mut self, dir: &Path, label: &'static str, plugin: Option<&str>) {
        let mut open = vec![(dir.to_path_buf(), String::new(), 0)];
        while let Some((dir, prefix, depth)) = open.pop() {
            if dir.is_file() {
                self.command(&dir, String::new(), label, plugin);
                continue;
            }
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
                if path.is_dir() && depth < 3 {
                    open.push((path, format!("{prefix}{name}:"), depth + 1));
                } else if path.is_file() {
                    self.command(&path, prefix.clone(), label, plugin);
                }
            }
        }
    }

    fn command(&mut self, file: &Path, prefix: String, label: &'static str, plugin: Option<&str>) {
        let kind = file.extension().and_then(|e| e.to_str()).unwrap_or_default();
        let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(source) = read(file).filter(|_| matches!(kind, "md" | "toml") && !stem.eq_ignore_ascii_case("readme")) else { return };
        let (meta, text) = if kind == "toml" {
            let Some(doc) = toml::parse(&source).ok().flatten() else { return };
            let text = doc.value.at("prompt").text().to_string();
            (doc.value, text)
        } else {
            let (front, body) = front(&source);
            (front, body.trim().to_string())
        };
        let name = format!("{}{prefix}{stem}", plugin.map(|p| format!("{p}:")).unwrap_or_default()).replace(' ', "-");
        if text.is_empty() || self.out.commands.iter().any(|c| c.name == name) {
            return;
        }
        let hint = meta.at("argument-hint");
        self.out.commands.push(Command {
            name,
            description: meta.at("description").text().into(),
            hint: if hint.is_array() { jsval::stringify(hint) } else { hint.text().into() },
            text,
            source: label,
        });
    }

    fn server_file(&mut self, label: &'static str, file: &Path, key: &str, project: bool) {
        let list = read_json(file);
        let list = list.at(key);
        // OpenCode has both `mcp.name` and `mcp.servers.name`.
        let list = if key == "mcp" && list.at("servers").is_object() { list.at("servers") } else { list };
        self.servers(label, list, None, project);
    }

    fn servers(&mut self, label: &'static str, list: &Value, plugin: Option<&Inside>, project: bool) {
        for (name, spec) in list.as_object().into_iter().flatten().filter(|(_, s)| s.is_object()) {
            let mut missing = Vec::new();
            let launch = launch(label, spec, plugin, self.folder.filter(|_| project), &mut missing);
            missing.dedup();
            let id = format!("{}{label}:{}{name}", if project { "project:" } else { "" }, plugin.map(|p| format!("{}/", p.plugin)).unwrap_or_default());
            let mut server = Server {
                id,
                name: name.clone(),
                sources: vec![label],
                plugin: plugin.map(|p| p.plugin.to_string()),
                project,
                launch,
                missing,
                on: false,
            };
            let print = server.fingerprint();
            // The same program is often written a little differently: `uvx`, `C:\…\uvx.EXE`.
            let plain = |s: &Server| s.shown().to_lowercase().replacen(".exe ", " ", 1);
            if let Some(same) = self.out.servers.iter_mut().find(|s| s.name.eq_ignore_ascii_case(name) && plain(s) == plain(&server)) {
                if !same.sources.contains(&label) {
                    same.sources.push(label);
                }
                continue;
            }
            server.on = self.choices.at("servers").at(&server.id).eq_str(&print);
            self.out.servers.push(server);
        }
    }
}

/// One entry of a list of servers, in the words of any of the agents.
fn launch(label: &str, spec: &Value, plugin: Option<&Inside>, folder: Option<&Path>, missing: &mut Vec<String>) -> Launch {
    let mut fill = |text: &str| expand(text, plugin.map(|p| &p.vars), label == "Gemini CLI", missing);
    let pairs = |lists: &[&str]| -> Vec<(String, String)> {
        let one = |v: &Value| if v.is_string() { v.text().to_string() } else { jsval::js_string(v) };
        lists.iter().flat_map(|l| spec.at(l).as_object().into_iter().flatten()).map(|(k, v)| (k.clone(), one(v))).collect()
    };
    let url = ["httpUrl", "url", "serverUrl"].iter().find_map(|k| spec.at(k).non_empty().map(|u| (*k, u)));
    if let Some((key, url)) = url {
        let kind = spec.at("type").non_empty().or(spec.at("transport").non_empty()).unwrap_or(if label == "Gemini CLI" && key == "url" { "sse" } else { "" });
        if kind == "sse" {
            return Launch::Not("Uses the retired SSE transport".into());
        }
        if kind == "ws" {
            return Launch::Not("Uses a WebSocket, which is not supported".into());
        }
        let mut headers: Vec<(String, String)> = pairs(&["headers", "http_headers"]).into_iter().map(|(k, v)| (k, fill(&v))).collect();
        for (name, variable) in pairs(&["env_http_headers"]) {
            headers.push((name, fill(&format!("${{{variable}}}"))));
        }
        if let Some(variable) = spec.at("bearer_token_env_var").non_empty() {
            headers.push(("Authorization".into(), fill(&format!("Bearer ${{{variable}}}"))));
        }
        return Launch::Http { url: fill(url), headers };
    }
    // One string, or a list with the arguments.
    let mut words: Vec<String> = match spec.at("command") {
        Value::Array(list) => list.iter().map(|w| fill(w.text())).collect(),
        v => vec![fill(v.text())],
    };
    words.extend(spec.at("args").items().iter().map(|a| fill(&jsval::js_string(a))));
    if words.first().is_none_or(|w| w.trim().is_empty()) {
        return Launch::Not("Has no command or address".into());
    }
    let env = pairs(&["env", "environment"]).into_iter().map(|(k, v)| (k, fill(&v))).collect();
    let base = plugin.map(|p| p.root).or(folder);
    let cwd = spec.at("cwd").non_empty().map(|d| PathBuf::from(fill(d))).map(|d| base.map_or(d.clone(), |b| b.join(&d)));
    let command = words.remove(0);
    Launch::Program { command, args: words, env, cwd: cwd.or_else(|| base.map(Path::to_path_buf)) }
}

/// `${NAME}`, `${NAME:-default}`, `${env:NAME}`, and `$NAME` where the agent has it.
fn expand(text: &str, vars: Option<&HashMap<String, String>>, short: bool, missing: &mut Vec<String>) -> String {
    let pattern = if short { re!(r"\$\{([^}]+)\}|\$([A-Za-z_]\w*)", "g") } else { re!(r"\$\{([^}]+)\}", "g") };
    pattern.replace(text, |m| {
        let inner = m.get(1).or(m.get(2)).unwrap_or_default();
        let (name, default) = inner.split_once(":-").map_or((inner, None), |(n, d)| (n, Some(d)));
        let name = name.strip_prefix("env:").unwrap_or(name);
        let known = vars.and_then(|v| v.get(name).cloned()).or_else(|| std::env::var(name).ok().filter(|v| !v.is_empty()));
        known.or(default.map(str::to_string)).unwrap_or_else(|| {
            missing.push(name.trim_start_matches("user_config.").to_string());
            String::new()
        })
    })
}

/// A path of a manifest, if it stays in the plugin.
fn below(root: &Path, path: &str) -> Option<PathBuf> {
    let full = root.join(path.trim_start_matches("./"));
    let inside = full.canonicalize().ok()?.starts_with(root.canonicalize().ok()?);
    inside.then_some(full)
}

fn read(file: &Path) -> Option<String> {
    let small = file.metadata().is_ok_and(|m| m.is_file() && m.len() < 2 << 20);
    if small { std::fs::read_to_string(file).ok() } else { None }
}

/// JSON, also with comments. `null` for a file that is missing or broken.
fn read_json(file: &Path) -> Value {
    // The state of Claude Code can be large.
    let Some(text) = file.metadata().ok().filter(|m| m.len() < 64 << 20).and_then(|_| std::fs::read_to_string(file).ok()) else { return Value::Null };
    let text = text.trim_start_matches('\u{FEFF}');
    config::parse(text).ok().or_else(|| jsval::parse(&without_comments(text))).unwrap_or_default()
}

fn without_comments(text: &str) -> String {
    let plain = re!(r#"("(?:[^"\\]|\\.)*")|//[^\n]*|/\*[\s\S]*?\*/"#, "g").replace(text, |m| m.s(1).to_string());
    re!(r#"("(?:[^"\\]|\\.)*")|,(\s*[}\]])"#, "g").replace(&plain, |m| format!("{}{}", m.s(1), m.s(2)))
}

fn dirs(dir: &Path) -> Vec<PathBuf> {
    let hidden = |p: &PathBuf| file_name(p).starts_with('.');
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && !hidden(p)).collect();
    out.sort();
    out
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The YAML at the top of a file, and the rest.
pub fn front(text: &str) -> (Value, &str) {
    let text = text.trim_start_matches('\u{FEFF}');
    let Some(m) = re!(r"^---[ \t]*\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)").exec(text) else { return (Value::Null, text) };
    let yaml = m.s(1);
    let parsed = serde_yaml_ng::from_str::<Value>(yaml).ok().filter(Value::is_object).unwrap_or_else(|| {
        // Often a description with a colon in it, which is no YAML.
        let lines = yaml.lines().filter_map(|l| l.split_once(':')).filter(|(k, _)| !k.starts_with([' ', '\t', '#']));
        Value::Object(lines.map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches(['"', '\'']).into())).collect())
    });
    (parsed, &text[m.end()..])
}

/// The words after a command, put where it wants them.
pub fn fill_command(text: &str, args: &str) -> String {
    let words: Vec<&str> = args.split_whitespace().collect();
    let mut used = false;
    let out = re!(r"\$ARGUMENTS|\{\{args\}\}|\$([1-9])\b", "g").replace(text, |m| {
        used = true;
        m.get(1).map_or(args, |n| n.parse::<usize>().ok().and_then(|n| words.get(n - 1).copied()).unwrap_or("")).to_string()
    });
    if used || args.is_empty() { out } else { format!("{out}\n\n{args}") }
}

impl Skill {
    /// What the model gets when the skill is used.
    pub fn load(&self) -> Option<String> {
        if self.is_built_in() {
            return Some(rgecosystem::skill());
        }
        let dir = self.file.parent()?;
        let text = read(&self.file)?;
        let shown = dir.to_string_lossy().replace('\\', "/");
        let body = re!(r"\$\{(CLAUDE_SKILL_DIR|SKILL_DIR)\}", "g").replace(front(&text).1.trim(), |_| shown.clone());
        let body: String = body.chars().take(80_000).collect();
        let mut more = Vec::new();
        let mut open = vec![dir.to_path_buf()];
        while let Some(at) = open.pop() {
            for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(t) if t.is_dir() && more.len() < 60 => open.push(entry.path()),
                    Ok(t) if t.is_file() && entry.path() != self.file && more.len() < 60 => more.push(super::files::shown(dir, &entry.path())),
                    _ => {}
                }
            }
        }
        more.sort();
        let files = if more.is_empty() { String::new() } else { format!("\nFiles in its folder, for read_file with the full path: {}", more.join(", ")) };
        Some(format!("<skill name=\"{}\" folder=\"{shown}\">\n{body}\n</skill>{files}", self.name))
    }
}

/// For the panel. Values of variables and headers stay here.
pub fn public(c: &Catalog) -> Value {
    json!({
        "skills": c.skills.iter().map(|s| json!({
            "id": s.name, "name": s.name, "description": if s.is_built_in() { rgecosystem::ABOUT_SKILL } else { &s.description }, "sources": s.sources,
            "plugin": s.plugin, "project": s.project, "auto": s.auto, "on": s.on, "builtIn": s.is_built_in(),
        })).collect::<Vec<_>>(),
        "commands": c.commands.iter().map(|c| json!({"name": c.name, "description": c.description, "hint": c.hint, "source": c.source})).collect::<Vec<_>>(),
        "plugins": c.plugins.iter().map(|p| json!({
            "id": p.id, "name": p.name, "description": p.description, "version": p.version, "sources": [p.source], "on": p.on,
            "skills": p.skills, "commands": p.commands, "servers": p.servers, "builtIn": p.id == rgecosystem::ID,
        })).collect::<Vec<_>>(),
        "servers": c.servers.iter().map(|s| json!({
            "id": s.id, "name": s.name, "sources": s.sources, "plugin": s.plugin, "project": s.project, "on": s.on,
            "what": s.shown(), "missing": s.missing, "usable": !matches!(s.launch, Launch::Not(_)),
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    #[test]
    fn finds_what_each_agent_has() {
        let root = std::env::temp_dir().join(format!("ror-ext-{}", jsval::env::uuid()));
        let (home, work) = (root.join("home"), root.join("work"));
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        write(&home, ".claude/skills/pdf/SKILL.md", "---\nname: pdf\ndescription: Read: PDF files\n---\nUse ${CLAUDE_SKILL_DIR}/run.py");
        write(&home, ".claude/skills/pdf/run.py", "");
        // The same for another agent, and one of the project.
        write(&home, ".agents/skills/pdf-copy/SKILL.md", "---\nname: pdf-copy\n---\nUse ${CLAUDE_SKILL_DIR}/run.py");
        write(&work, ".agents/skills/deploy/SKILL.md", "---\nname: deploy\ndescription: Ship it\ndisable-model-invocation: true\n---\nSteps");
        write(&home, ".claude/commands/git/fix.md", "---\ndescription: Fix\nargument-hint: <n>\n---\nFix issue $1 of $ARGUMENTS");
        write(&home, ".gemini/commands/plan.toml", "description = \"Plan\"\nprompt = \"Plan {{args}}\"");
        // Plugins: on, switched off there, and one of Codex.
        let plugin = home.join("cache/tools/1.0.0");
        write(&plugin, ".claude-plugin/plugin.json", r#"{"name":"tools","version":"1.0.0","mcpServers":"./.mcp.json","skills":["./more"]}"#);
        write(&plugin, ".mcp.json", r#"{"db":{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/s.js","${user_config.key}"],"env":{"A":"${NOT_SET_HERE:-x}"}}}"#);
        write(&plugin, "skills/query/SKILL.md", "---\nname: query\n---\nQuery");
        write(&plugin, "more/extra/SKILL.md", "Extra");
        let list = json!({"version": 2, "plugins": {"tools@m": [{"scope": "user", "installPath": plugin}], "gone@m": [{"installPath": plugin}]}});
        write(&home, ".claude/plugins/installed_plugins.json", &list.to_string());
        write(&home, ".claude/settings.json", r#"{"enabledPlugins":{"tools@m":true,"gone@m":false}}"#);
        write(&home, ".codex/config.toml", "[mcp_servers.web]\nurl = \"https://mcp.example/x\"\nbearer_token_env_var = \"NOT_SET_HERE\"\n[mcp_servers.same]\ncommand = \"uvx\"\nargs = [\"blender\"]\n[plugins.\"kit@m\"]\nenabled = true\n");
        write(&home, ".codex/plugins/cache/m/kit/2.0/skills/kit/SKILL.md", "---\nname: kit\n---\nKit");
        write(&home, ".claude.json", r#"{"mcpServers":{"same":{"type":"stdio","command":"uvx","args":["blender"]},"old":{"type":"sse","url":"https://x"}}}"#);
        write(&home, ".config/opencode/opencode.json", "{\n// mine\n\"mcp\":{\"oc\":{\"type\":\"local\",\"command\":[\"python\",\"-m\",\"x\",\"--api-key\",\"hidden-value\"],},}}");
        write(&work, ".mcp.json", r#"{"mcpServers":{"repo":{"command":"./run.sh"}}}"#);

        let found = Scan::new(&home, Some(&work), json!({"off": {"skills": ["pdf"]}})).run();
        let names: Vec<&str> = found.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["deploy", "kit", "pdf", rgecosystem::SKILL, "tools:extra", "tools:query"]);
        let skill = |n: &str| found.skills.iter().find(|s| s.name == n).unwrap();
        assert_eq!(skill("pdf").sources, ["Claude Code", "Codex"]);
        assert_eq!((skill("pdf").description.as_str(), skill("pdf").on), ("Read: PDF files", false));
        assert!(skill("deploy").project && !skill("deploy").auto && skill("kit").on);
        let text = skill("pdf").load().unwrap();
        assert!(text.contains(&format!("Use {}/run.py", slash(&home.join(".claude/skills/pdf")))) && text.contains("full path: run.py"), "{text}");

        let command = |n: &str| found.commands.iter().find(|c| c.name == n).unwrap();
        assert_eq!(fill_command(&command("git:fix").text, "12 now"), "Fix issue 12 of 12 now");
        assert_eq!(fill_command(&command("plan").text, "a trip"), "Plan a trip");
        assert_eq!(fill_command("Review", "this"), "Review\n\nthis");

        let plugins: Vec<_> = found.plugins.iter().map(|p| (p.id.as_str(), p.skills, p.servers)).collect();
        assert_eq!(plugins, [(rgecosystem::ID, 1, 0), ("Claude Code:tools@m", 2, 1), ("Codex:kit@m", 1, 0)]);
        let server = |n: &str| found.servers.iter().find(|s| s.name == n).unwrap();
        assert_eq!(server("same").sources, ["Claude Code", "Codex"]);
        assert!(server("repo").project && found.servers.iter().all(|s| !s.on));
        assert!(matches!(&server("old").launch, Launch::Not(_)));
        assert_eq!(server("web").missing, ["NOT_SET_HERE"]);
        let Launch::Program { args, env, .. } = &server("db").launch else { panic!() };
        assert_eq!((args[0].as_str(), env[0].1.as_str()), (format!("{}/s.js", slash(&plugin)).as_str(), "x"));
        assert_eq!(server("db").missing, ["key"]);
        let panel = public(&found).to_string();
        assert!(panel.contains("python -m x --api-key …") && !panel.contains("hidden-value"));

        // A yes is for what was there; another command needs a new one.
        let yes = json!({"servers": {"project:Claude Code:repo": server("repo").fingerprint()}});
        assert!(Scan::new(&home, Some(&work), yes.clone()).run().servers.iter().any(|s| s.name == "repo" && s.on));
        write(&work, ".mcp.json", r#"{"mcpServers":{"repo":{"command":"./other.sh"}}}"#);
        assert!(!Scan::new(&home, Some(&work), yes).run().servers.iter().any(|s| s.on));

        // The plugin that is built in can be off, and its skill alone. A copy elsewhere is the same skill.
        write(&home, ".agents/skills/shells/SKILL.md", rgecosystem::SKILL_TEXT);
        let scan = |off: Value| Scan::new(&home, None, json!({"off": off})).run();
        let built_in = |c: &Catalog| c.skills.iter().find(|s| s.is_built_in()).map(|s| (s.on, s.sources.clone()));
        let all = scan(json!({}));
        assert!(all.helps_with_shell() && built_in(&all) == Some((true, vec!["ROrchestrator", "Codex"])));
        let all = scan(json!({"skills": [rgecosystem::SKILL]}));
        assert!(all.helps_with_shell() && built_in(&all).is_some_and(|s| !s.0));
        let all = scan(json!({"plugins": [rgecosystem::ID]}));
        assert!(!all.helps_with_shell() && built_in(&all).is_none() && all.skills.iter().any(|s| s.name.starts_with("run-commands")));
        std::fs::remove_dir_all(root).unwrap();
    }
}
