//! The chats: what is said and done in them, who may see them, and their files on disk.
//! Every change goes to all open windows at once, so a reload or a second window
//! shows the same, and work goes on when nobody looks.

use super::mcp::lock;
use super::tools::{Permit, Seen, permit};
use jsval::{Js, JsMut, Value, env::now_ms, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::{Notify, broadcast, oneshot};

const MAX_CHATS: usize = 300;
const IDLE_MS: i64 = 3_600_000;

/// A file as it was before the agent changed it.
#[derive(Clone)]
pub struct Undo {
    /// Index of the message that led to the change.
    pub turn: usize,
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Clone, Default)]
pub struct Thread {
    pub title: String,
    pub created: i64,
    pub updated: i64,
    pub folder: Option<PathBuf>,
    pub model: String,
    pub key_id: String,
    pub mode: String,
    /// What the user sees.
    pub items: Vec<Value>,
    /// What the model gets, in the format of OpenAI.
    pub messages: Vec<Value>,
    pub undo: Vec<Undo>,
    /// What the model got for the message at this index, where that is more than what was written:
    /// attached files, or what `/name` stands for. A summary does not touch it.
    pub told: Vec<(usize, String)>,
    pub tokens: Value,
}

pub struct Answer {
    pub decision: String,
    pub text: String,
}

/// A message of the user that the agent has not read yet.
#[derive(Clone, Default)]
pub struct Input {
    /// For the model.
    pub text: String,
    /// As the user wrote it.
    pub shown: String,
    /// Before it was enhanced.
    pub draft: String,
    pub images: Vec<String>,
    /// Names of attached files.
    pub files: Vec<String>,
}

pub struct Live {
    pub thread: Thread,
    pub busy: bool,
    pub stop: Arc<Notify>,
    pub queue: Vec<Input>,
    /// [`super::Message::once`] of the last message.
    pub once: String,
    pub waiting: HashMap<String, oneshot::Sender<Answer>>,
    /// What the user has allowed for the rest of the chat.
    pub always: Vec<String>,
    pub seen: Seen,
    /// Folders of skills that were used.
    pub roots: Vec<PathBuf>,
    pub started: i64,
    touched: i64,
    events: broadcast::Sender<Arc<str>>,
}

#[derive(Clone)]
pub struct Chat {
    pub id: String,
    owner: String,
    live: Arc<Mutex<Live>>,
}

static LIVE: LazyLock<Mutex<HashMap<(String, String), Chat>>> = LazyLock::new(Mutex::default);
/// Lists are read, changed and written by one at a time.
static LISTS: Mutex<()> = Mutex::new(());

fn dir(owner: &str) -> PathBuf {
    let name: String = hex::encode(Sha256::digest(owner)).chars().take(32).collect();
    rorchestrator_db::data_dir::data_dir().join("agent").join(name)
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

pub(super) fn read(path: PathBuf) -> Value {
    std::fs::read(path).ok().and_then(|b| jsval::parse_body(&b)).unwrap_or_default()
}

pub(super) fn write(path: PathBuf, value: &Value) {
    // Nobody else on this computer reads along.
    #[cfg(unix)]
    if let Some(dir) = path.parent().filter(|d| !d.exists()) {
        let _ = std::fs::DirBuilder::new().recursive(true).create(dir);
        let _ = std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    }
    if let Err(e) = super::files::write_text(&path, &jsval::stringify(value)) {
        tracing::warn!("[Agent] {e}");
    }
}

/// Whether an agent works in any chat, of whomever.
pub fn is_busy() -> bool {
    lock(&LIVE).values().any(|c| c.with(|l| l.busy))
}

/// `{id, title, updated, folder}`, the latest first.
pub fn list(owner: &str) -> Vec<Value> {
    let index = read(dir(owner).join("index.json"));
    let busy = |id: &str| lock(&LIVE).get(&(owner.to_string(), id.to_string())).is_some_and(|c| c.with(|l| l.busy));
    let mut out: Vec<Value> = index.as_object().into_iter().flatten().map(|(id, e)| {
        json!({"id": id, "title": e.at("title"), "updated": e.at("updated"), "folder": e.at("folder"), "busy": busy(id)})
    }).collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.at("updated").as_i64().unwrap_or(0)));
    out
}

fn change_list(owner: &str, change: impl FnOnce(&mut Value)) {
    let _one = lock(&LISTS);
    let path = dir(owner).join("index.json");
    let mut index = read(path.clone());
    if !index.is_object() {
        index = json!({});
    }
    change(&mut index);
    write(path, &index);
}

/// A chat that is there.
pub fn open(owner: &str, id: &str) -> Option<Chat> {
    if !valid_id(id) {
        return None;
    }
    let key = (owner.to_string(), id.to_string());
    let mut all = lock(&LIVE);
    let now = now_ms();
    all.retain(|_, c| c.with(|l| l.busy || l.events.receiver_count() > 0 || now - l.touched < IDLE_MS));
    if let Some(chat) = all.get(&key) {
        return Some(chat.clone());
    }
    let saved = read(dir(owner).join(format!("{id}.json")));
    if !saved.is_object() {
        return None;
    }
    let chat = Chat::new(owner, id, Thread::from(&saved));
    all.insert(key, chat.clone());
    Some(chat)
}

/// A new chat. It is saved with its first message.
pub fn create(owner: &str, id: &str) -> Option<Chat> {
    if !valid_id(id) || open(owner, id).is_some() {
        return None;
    }
    let now = now_ms();
    let chat = Chat::new(owner, id, Thread { created: now, updated: now, mode: "ask".into(), tokens: json!({}), ..Default::default() });
    lock(&LIVE).insert((owner.to_string(), id.to_string()), chat.clone());
    Some(chat)
}

pub fn delete(owner: &str, id: &str) {
    if let Some(chat) = lock(&LIVE).remove(&(owner.to_string(), id.to_string())) {
        chat.with(|l| l.stop.notify_one());
    }
    super::tools::end_background(Some(id));
    if valid_id(id) {
        let _ = std::fs::remove_file(dir(owner).join(format!("{id}.json")));
        change_list(owner, |index| {
            index.del(id);
        });
    }
}

impl From<&Value> for Thread {
    fn from(v: &Value) -> Self {
        let undo = |u: &Value| Undo {
            turn: u.at("turn").as_u64().unwrap_or(0) as usize,
            path: PathBuf::from(u.at("path").text()),
            before: u.at("before").as_str().map(str::to_string),
            after: u.at("after").text().into(),
        };
        let mut items = v.at("items").items().to_vec();
        // The server ended in the middle of it.
        for item in items.iter_mut().filter(|i| matches!(i.at("state").text(), "running" | "waiting")) {
            item.set("state", "stopped");
        }
        Thread {
            title: v.at("title").text().into(),
            created: v.at("created").as_i64().unwrap_or(0),
            updated: v.at("updated").as_i64().unwrap_or(0),
            folder: v.at("folder").non_empty().map(PathBuf::from),
            model: v.at("model").text().into(),
            key_id: v.at("keyId").text().into(),
            mode: v.at("mode").non_empty().unwrap_or("ask").into(),
            items,
            messages: v.at("messages").items().to_vec(),
            undo: v.at("undo").items().iter().map(undo).collect(),
            told: v.at("told").items().iter().map(|t| (t.at("i").as_u64().unwrap_or(0) as usize, t.at("text").text().into())).collect(),
            tokens: v.at("tokens").clone(),
        }
    }
}

impl Thread {
    fn head(&self) -> Value {
        json!({
            "title": self.title, "created": self.created, "updated": self.updated, "folder": self.folder,
            "model": self.model, "keyId": self.key_id, "mode": self.mode, "tokens": self.tokens,
        })
    }
}

impl Chat {
    fn new(owner: &str, id: &str, thread: Thread) -> Self {
        let live = Live {
            thread,
            busy: false,
            stop: Arc::default(),
            queue: Vec::new(),
            once: String::new(),
            waiting: HashMap::new(),
            always: Vec::new(),
            seen: Seen::new(),
            roots: Vec::new(),
            started: 0,
            touched: now_ms(),
            events: broadcast::channel(1024).0,
        };
        Chat { id: id.into(), owner: owner.into(), live: Arc::new(Mutex::new(live)) }
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut Live) -> T) -> T {
        f(&mut lock(&self.live))
    }

    /// The whole chat as an event, and what happens after it.
    pub fn watch(&self) -> (Arc<str>, broadcast::Receiver<Arc<str>>) {
        self.with(|l| {
            l.touched = now_ms();
            (jsval::stringify(&l.all()).into(), l.events.subscribe())
        })
    }

    /// Sends the whole chat again.
    pub fn refresh(&self) {
        self.with(|l| l.send(&l.all()));
    }

    /// Adds something to what the user sees; its index.
    pub fn push(&self, item: Value) -> usize {
        self.with(|l| {
            let i = l.thread.items.len();
            l.send(&json!({"t": "item", "i": i, "item": item}));
            l.thread.items.push(item);
            i
        })
    }

    pub fn update(&self, i: usize, change: impl FnOnce(&mut Value)) {
        self.with(|l| l.update(i, change));
    }

    /// More text at the end of `field`.
    pub fn append(&self, i: usize, field: &str, text: &str) {
        self.with(|l| {
            let Some(item) = l.thread.items.get_mut(i) else { return };
            let all = format!("{}{text}", item.at(field).text());
            item.set(field, all);
            l.send(&json!({"t": "more", "i": i, "f": field, "text": text}));
        });
    }

    /// Title, mode, tokens, and whether it works.
    pub fn tell(&self) {
        self.with(|l| {
            let queue: Vec<Value> = l.queue.iter().map(|q| Value::from(q.shown.clone())).collect();
            let event = json!({"t": "head", "busy": l.busy, "started": l.started, "chat": l.thread.head(), "queue": queue});
            l.send(&event);
        });
    }

    pub fn save(&self) {
        self.with(|l| l.thread.updated = now_ms());
        self.keep();
    }

    /// Saves it with the time it has: another name or mode is nothing new to read.
    pub fn keep(&self) {
        let (value, title, folder, updated) = self.with(|l| {
            l.touched = now_ms();
            let t = &l.thread;
            let mut v = t.head();
            v.set("items", t.items.clone());
            v.set("messages", t.messages.clone());
            v.set("undo", t.undo.iter().map(|u| json!({"turn": u.turn, "path": u.path, "before": u.before, "after": u.after})).collect::<Vec<_>>());
            v.set("told", t.told.iter().map(|(i, text)| json!({"i": i, "text": text})).collect::<Vec<_>>());
            (v, t.title.clone(), t.folder.clone(), t.updated)
        });
        // Deleted while it worked.
        if !lock(&LIVE).get(&(self.owner.clone(), self.id.clone())).is_some_and(|c| Arc::ptr_eq(&c.live, &self.live)) {
            return;
        }
        write(dir(&self.owner).join(format!("{}.json", self.id)), &value);
        let mut old = Vec::new();
        change_list(&self.owner, |index| {
            index.set(&self.id, json!({"title": title, "updated": updated, "folder": folder}));
            let mut all: Vec<(i64, String)> = index.as_object().into_iter().flatten().map(|(id, e)| (e.at("updated").as_i64().unwrap_or(0), id.clone())).collect();
            all.sort_unstable();
            for (_, id) in all.iter().take(all.len().saturating_sub(MAX_CHATS)) {
                index.del(id);
                old.push(id.clone());
            }
        });
        for id in old {
            let _ = std::fs::remove_file(dir(&self.owner).join(format!("{id}.json")));
        }
    }
}

impl Live {
    pub fn update(&mut self, i: usize, change: impl FnOnce(&mut Value)) {
        let Some(item) = self.thread.items.get_mut(i) else { return };
        change(item);
        let event = json!({"t": "item", "i": i, "item": item});
        self.send(&event);
    }

    /// What waits for a yes that the new mode does not ask for goes on. A question of the agent waits.
    pub fn set_mode(&mut self, mode: &str) {
        self.thread.mode = mode.into();
        let free = |i: &&Value| {
            let (name, args) = (i.at("name").text(), i.at("args"));
            // Long arguments are cut for the page, so they cannot be judged here.
            i.at("state").eq_str("waiting") && name != "ask_user" && (mode == "ultra" || !args.has("arguments"))
                && permit(self.thread.folder.as_deref(), mode, name, args, &self.always) == Permit::Run
        };
        for id in self.thread.items.iter().filter(free).map(|i| i.at("id").text().to_string()).collect::<Vec<_>>() {
            if let Some(waiting) = self.waiting.remove(&id) {
                let _ = waiting.send(Answer { decision: "once".into(), text: String::new() });
            }
        }
    }

    fn all(&self) -> Value {
        let mut chat = self.thread.head();
        chat.set("items", self.thread.items.clone());
        json!({"t": "all", "busy": self.busy, "started": self.started, "chat": chat, "queue": self.queue.iter().map(|q| Value::from(q.shown.clone())).collect::<Vec<_>>()})
    }

    fn send(&self, event: &Value) {
        let _ = self.events.send(jsval::stringify(event).into());
    }
}
