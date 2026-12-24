//! Apps whose settings are not in a file that ROrchestrator can write: what to type in where.
use super::*;

pub(in crate::ui) struct Guide {
    pub id: &'static str,
    pub name: &'static str,
    /// Shown before the steps.
    note: &'static str,
    /// Runs on servers of its own, which cannot reach this computer.
    remote: bool,
    steps: &'static [Step],
}

enum Step {
    Text(&'static str),
    /// The text and one of the values below it.
    Address(&'static str),
    Key(&'static str),
    Model(&'static str),
    /// A command or a file with `<ADDRESS>`, `<KEY>` and `<MODEL>` in it.
    Code(&'static str, &'static str),
}
use Step::{Address, Code, Key, Model, Text};

pub(in crate::ui) const GUIDES: [Guide; 6] = [
    Guide {
        id: "cursor",
        name: "Cursor",
        note: "Needs a paid Cursor plan. Cursor sends requests through its own servers, so the address has to work from the internet: turn on the tunnel under Address and keys first.",
        remote: true,
        steps: &[
            Text("In Cursor, open Settings and then Models."),
            Key("Switch on OpenAI API Key and paste this key:"),
            Address("Switch on Override OpenAI Base URL and paste this address:"),
            Model("Add a custom model with this name, then choose it in the chat:"),
        ],
    },
    Guide {
        id: "roo",
        name: "Roo Code",
        note: "",
        remote: false,
        steps: &[
            Text("In the editor, open Roo Code and then its settings."),
            Text("Under Providers, choose OpenAI Compatible as the API provider."),
            Address("Base URL:"),
            Key("API key:"),
            Model("Model:"),
        ],
    },
    Guide {
        id: "continue",
        name: "Continue",
        note: "",
        remote: false,
        steps: &[
            Text("Open the settings file of Continue: config.yaml in the folder .continue of your user folder."),
            Code(
                "Add this to the list of models and save the file:",
                "models:\n  - name: ROrchestrator\n    provider: openai\n    model: <MODEL>\n    apiBase: <ADDRESS>\n    apiKey: <KEY>\n",
            ),
            Text("Choose ROrchestrator in the model menu of Continue."),
        ],
    },
    Guide {
        id: "amp",
        name: "Amp",
        note: "",
        remote: false,
        steps: &[
            Text("Install the Amp command line program."),
            Code(
                "On macOS or Linux, start it in the terminal like this:",
                "export OPENAI_BASE_URL=\"<ADDRESS>\"\nexport OPENAI_API_KEY=\"<KEY>\"\namp --model \"<MODEL>\"\n",
            ),
            Code(
                "On Windows, start it in PowerShell like this:",
                "$env:OPENAI_BASE_URL = \"<ADDRESS>\"\n$env:OPENAI_API_KEY = \"<KEY>\"\namp --model \"<MODEL>\"\n",
            ),
        ],
    },
    Guide {
        id: "qwen",
        name: "Qwen Code",
        note: "Works with every model of ROrchestrator, not only with those of Qwen.",
        remote: false,
        steps: &[
            Code("Install Qwen Code:", "npm install -g @qwen-code/qwen-code\n"),
            Code(
                "Put this into the file settings.json in the folder .qwen of your user folder:",
                "{\n  \"security\": {\n    \"auth\": {\n      \"selectedType\": \"openai\",\n      \"apiKey\": \"<KEY>\",\n      \"baseUrl\": \"<ADDRESS>\"\n    }\n  },\n  \"model\": {\n    \"name\": \"<MODEL>\"\n  }\n}\n",
            ),
            Code("Start it:", "qwen\n"),
        ],
    },
    Guide {
        id: "opendesign",
        name: "OpenDesign",
        note: "OpenDesign runs inside another app and uses the models of that app. It needs no address and no key of its own.",
        remote: false,
        steps: &[
            Text("First connect Claude Code, Codex, Cursor or OpenCode to ROrchestrator."),
            Code("In Claude Code, install it with:", "/plugin marketplace add manalkaff/opendesign\n/plugin install opendesign@opendesign\n"),
            Code("In Cursor:", "/add-plugin opendesign\n"),
            Code("In Codex, search for opendesign in the list that opens:", "/plugins\n"),
            Code("With Gemini CLI, in the terminal:", "gemini extensions install https://github.com/manalkaff/opendesign\n"),
            Code("Then say what you want to have designed:", "/opendesign a pitch deck with 10 slides for a bakery\n"),
        ],
    },
];

pub(in crate::ui) fn find(id: &str) -> Option<&'static Guide> {
    GUIDES.iter().find(|g| g.id == id)
}

/// A value with a button that copies it.
fn value(text: &str) -> String {
    format!(r#"<div class="line"><code>{}</code>{}</div>"#, esc(text), copy(text, "Copy"))
}

/// The steps. A key is only in them when the user has just chosen it in `form`, as with
/// **Show** in the list of keys.
pub(super) async fn page(c: &Context, guide: &Guide, chosen: Option<&Form>) -> Result<String> {
    let f = |key: &str| chosen.and_then(|form| form.get(key)).map(|v| v.trim()).unwrap_or_default();
    let mut all = addresses(c).await?;
    if guide.remote {
        all.retain(|(name, _)| *name != "This computer");
    }
    let base = match chosen {
        Some(form) => chosen_address(form)?.to_owned(),
        None => all.first().map_or(String::new(), |(_, url)| url.clone()),
    };
    let key = if chosen.is_some() { own_key(c, f("keyId")).await? } else { "YOUR_API_KEY".into() };
    let model = if f("model").is_empty() { "provider/model-id" } else { f("model") };
    let address = if base.is_empty() { "https://YOUR_ADDRESS/v1".into() } else { format!("{base}/v1") };

    let mut steps = String::new();
    for step in guide.steps {
        let (text, more) = match step {
            Text(text) => (*text, String::new()),
            Address(text) => (*text, value(&address)),
            Key(text) => (*text, value(&key)),
            Model(text) => (*text, value(model)),
            Code(text, code) => {
                let code = code.replace("<ADDRESS>", &address).replace("<KEY>", &key).replace("<MODEL>", model);
                (*text, format!(r#"<div class="line"><pre>{}</pre>{}</div>"#, esc(&code), copy(&code, "Copy")))
            }
        };
        let _ = write!(steps, "<li><p>{}</p>{more}</li>", lit(text));
    }
    let mut html = String::new();
    if !guide.note.is_empty() {
        let _ = write!(html, r#"<p class="notice">{}</p>"#, lit(guide.note));
    }
    if guide.steps.iter().any(|s| !matches!(s, Text(_)) && !matches!(s, Code(_, code) if !code.contains("<ADDRESS>"))) {
        let keys = c.get("/api/keys").await?;
        let options: String = keys
            .at("keys")
            .items()
            .iter()
            .filter(|k| k.at("isActive").truthy())
            .map(|k| {
                let mark = if k.at("id").eq_str(f("keyId")) { " selected" } else { "" };
                format!(r#"<option value="{}"{mark}>{}</option>"#, esc(k.at("id").text()), esc(k.at("name").text()))
            })
            .collect();
        let fields = [
            address_field(&all, &base),
            format!(r#"<label>API Key<select class="lg-inset" name="keyId">{options}</select></label>"#),
            model_input("model", "Model", f("model")),
        ];
        html += "<p>Choose what to use. The steps below then have your address, key and model to copy.</p>";
        html += &form("guide", guide.id, &fields.concat(), "Fill in the steps");
    }
    Ok(model_options(&["llm"]).await + &section("menu_book", guide.name, &format!(r#"{html}<ol class="list-decimal pl-4">{steps}</ol>"#)))
}

#[test]
fn guides_have_a_page_of_their_own() {
    for guide in &GUIDES {
        assert!(!TOOLS.iter().any(|(id, _)| *id == guide.id) && id(guide.id), "{}", guide.id);
        let asks = |wanted: &str| guide.steps.iter().any(|s| matches!(s, Code(_, code) if code.contains(wanted)));
        let all = guide.steps.iter().any(|s| matches!(s, Address(_))) && guide.steps.iter().any(|s| matches!(s, Key(_)));
        assert!(all || (asks("<ADDRESS>") && asks("<KEY>") && asks("<MODEL>")) || guide.id == "opendesign", "{}", guide.id);
    }
}
