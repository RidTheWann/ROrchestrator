//! Combos made from published benchmarks. `assets/benchmarks.json` holds the places of each
//! model on each leaderboard, with the address and the day; the order is their plain average.
use super::*;
use std::sync::LazyLock;

static DATA: LazyLock<Value> =
    LazyLock::new(|| jsval::parse(include_str!("../../../assets/benchmarks.json")).expect("benchmarks.json"));

/// The kind of work in the data, its name, what it is for, and the name of the combo.
const KINDS: [(&str, &str, &str, &str); 7] = [
    ("coding", "Coding", "Write and repair code in a project.", "best-coding"),
    ("agents", "Agents", "Long jobs with tools and a terminal.", "best-agents"),
    ("reasoning", "Hard questions", "Maths, science and puzzles.", "best-reasoning"),
    ("writing", "Writing", "Texts, stories and conversation.", "best-writing"),
    ("vision", "Pictures", "Read images and documents.", "best-vision"),
    ("value", "Good value", "The cheapest that still reach 75% of the best score.", "best-value"),
    ("open", "Open models", "Their weights can be downloaded by anybody.", "best-open"),
];

fn kind(id: &str) -> &'static Value {
    DATA.at("kinds").items().iter().find(|k| k.at("id").eq_str(id)).unwrap_or(rorchestrator_providers::data::null())
}

/// The names under which `model` can be asked now: one for each provider that has it, so that
/// a second account of the same model comes before a weaker model.
fn reachable<'a>(model: &Value, available: &'a [String]) -> Vec<&'a str> {
    let mut found: Vec<(&str, usize, &str)> = Vec::new();
    for name in available {
        let Some((provider, id)) = name.split_once('/') else { continue };
        let Some(rank) = model.at("ids").items().iter().position(|v| v.eq_str(id)) else { continue };
        match found.iter_mut().find(|f| f.0 == provider) {
            Some(old) if old.1 <= rank => {}
            Some(old) => *old = (provider, rank, name),
            None => found.push((provider, rank, name)),
        }
    }
    found.into_iter().map(|f| f.2).collect()
}

fn chain(id: &str, available: &[String]) -> Vec<String> {
    kind(id).at("models").items().iter().flat_map(|m| reachable(m, available)).map(str::to_owned).collect()
}

/// Models of accounts that are connected, and of services that need none.
async fn available(c: &Context) -> Result<Vec<String>> {
    let accounts = c.get("/api/providers").await?;
    let connected = accounts.at("connections").items().iter().any(|a| a.at("isActive") != &Value::Bool(false));
    let list = crate::api::models::build_models_list(&["llm"], true).await.unwrap_or_default();
    let free = |name: &str| {
        let alias = name.split('/').next().unwrap_or_default();
        crate::api::catalog::ai_providers().iter().any(|p| {
            p.at("noAuth").truthy() && (p.at("id").eq_str(alias) || p.at("alias").eq_str(alias))
        })
    };
    // Without any account the list holds the whole catalog.
    Ok(list.iter().map(|m| m.at("id").text().to_owned())
        .filter(|name| (connected || free(name)) && !crate::chat::leftover::out_of_reach(name)).collect())
}

/// The places behind the order, with a link to every leaderboard.
fn evidence(data: &Value) -> String {
    let sources = DATA.at("sources");
    let boards = data.at("boards").items();
    let head: String = boards.iter().map(|id| {
        let source = sources.at(id.text());
        let day = source.at("updated").non_empty().map_or_else(String::new, |d| format!("<small>{d}</small>"));
        format!(r#"<th scope="col"><a href="{}" target="_blank" rel="noopener noreferrer">{}<span>{}</span></a>{day}</th>"#, esc(source.at("url").text()), esc(source.at("site").text()), esc(source.at("board").text()))
    }).collect();
    let rows: String = data.at("models").items().iter().map(|m| {
        let places: String = boards.iter().map(|id| m.at("places").at(id.text()).as_u64().map_or_else(|| r#"<td class="none">–</td>"#.into(), |n| format!("<td>{n}</td>"))).collect();
        format!(r#"<tr><th scope="row">{}</th><td><b>{:.1}</b></td>{places}</tr>"#, esc(m.at("name").text()), m.at("average").as_f64().unwrap_or(0.))
    }).collect();
    format!(
        r#"<p>{}</p><div class="evidence"><table><thead><tr><td></td><th scope="col">{}</th>{head}</tr></thead><tbody>{rows}</tbody></table></div>"#,
        lit("The place of each model on each leaderboard, with its best setting. A lower average is better. A difference of about one place means nothing."),
        lit("Average")
    )
}

/// The section on the combos page.
pub(super) async fn section(c: &Context, combos: &Value) -> Result<String> {
    let available = available(c).await?;
    let mut cards = String::new();
    for (id, title, text, name) in KINDS {
        let data = kind(id);
        let mut usable = 0;
        let models: String = data.at("models").items().iter().take(5).map(|m| {
            let on = !reachable(m, &available).is_empty();
            usable += usize::from(on);
            let hint = if on { "Connected" } else { "Not connected" };
            format!(r#"<li{} title="{hint}">{}</li>"#, if on { r#" class="on""# } else { "" }, esc(m.at("name").text()))
        }).collect();
        let made = combos.at("combos").items().iter().any(|v| v.at("name").eq_str(name));
        let action = if chain(id, &available).is_empty() {
            format!(r#"<a class="action" href="/dashboard/providers">{}</a>"#, lit("Connect an account"))
        } else {
            let label = if made { "Bring up to date" } else { "Make this combo" };
            format!(
                r#"<form method="post">{}{}<button type="submit" class="{}">{}</button></form>"#,
                hidden("action", "combo-ready"),
                hidden("id", id),
                if made { "" } else { "primary" },
                lit(label)
            )
        };
        let _ = write!(
            cards,
            r#"<article class="ready"><h3>{}</h3><p>{}</p><ol>{models}</ol><footer>{action}{}</footer></article>"#,
            lit(title),
            lit(text),
            modal(&lit("Why this order"), "why", title, &evidence(data))
        );
    }
    let sites: std::collections::BTreeSet<&str> =
        DATA.at("sources").as_object().into_iter().flatten().map(|(_, s)| s.at("site").text()).collect();
    Ok(format!(
        r#"<section class="lg-surface"><h2>{}</h2><p>{}</p><div class="ready-grid">{cards}</div><p class="ready-note"><span>{}</span> {}. <span>{}</span> {}.</p></section>"#,
        lit("Ready-made combos"),
        lit("The best models for each kind of work, in the order of published benchmarks. Only models that you have connected are taken in."),
        lit("Sources:"),
        esc(&sites.into_iter().collect::<Vec<_>>().join(", ")),
        lit("Read on"),
        esc(DATA.at("read").text())
    ))
}

/// Makes the combo, or gives it the order and the models of today.
pub(super) async fn make(c: &Context, id: &str) -> Result<()> {
    let (_, _, _, name) = KINDS.iter().find(|k| k.0 == id).ok_or("Unknown preset")?;
    let models = chain(id, &available(c).await?);
    if models.is_empty() {
        return Err("Connect an account that has one of these models first".into());
    }
    let body = json!({"name": name, "models": models});
    let all = c.get("/api/combos").await?;
    match all.at("combos").items().iter().find(|v| v.at("name").eq_str(name)) {
        Some(old) => c.json("PUT", &format!("/api/combos/{}", jsval::text::encode_uri_component(old.at("id").text())), body).await?,
        None => c.json("POST", "/api/combos", body).await?,
    };
    Ok(())
}

#[test]
fn every_place_has_a_source_and_the_order_is_the_average() {
    let sources = DATA.at("sources");
    for (_, source) in sources.as_object().unwrap() {
        assert!(source.at("url").text().starts_with("https://") && !source.at("site").text().is_empty(), "{source}");
    }
    for (id, ..) in KINDS {
        let data = kind(id);
        let mut last = 0.;
        assert!(data.at("models").items().len() >= 5, "{id}");
        for model in data.at("models").items() {
            let places = model.at("places").as_object().unwrap();
            assert!(places.len() >= 2, "{id} {model}: one leaderboard proves little");
            for (board, _) in places {
                assert!(sources.has(board) && data.at("boards").items().iter().any(|b| b.eq_str(board)), "{id} {board}");
            }
            let average = places.values().filter_map(Value::as_f64).sum::<f64>() / places.len() as f64;
            assert!((average - model.at("average").as_f64().unwrap()).abs() < 0.01 && average >= last - 0.01, "{id} {model}");
            assert!(!model.at("ids").items().is_empty());
            last = average;
        }
    }
}

#[test]
fn a_combo_takes_the_same_model_from_every_provider_before_the_next_one() {
    let have: Vec<String> = ["cx/gpt-6.3-astra", "kr/claude-opus-5.5-thinking", "kr/claude-opus-5.5", "ag/claude-opus-5-5", "x/unknown", "best-coding"]
        .map(String::from).into();
    assert_eq!(chain("coding", &have), ["cx/gpt-6.3-astra", "kr/claude-opus-5.5", "ag/claude-opus-5-5"]);
    assert!(chain("coding", &[]).is_empty() && chain("nonsense", &have).is_empty());
}
