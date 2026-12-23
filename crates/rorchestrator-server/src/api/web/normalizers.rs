//! Search results in one shape (`open-sse/handlers/search/normalizers.js`).

use jsval::{Js, JsMut, Value, date, js_string, json, len16, num, or, parse, re, slice16, text::encode_uri_component, to_number};

pub struct Normalized {
    pub results: Vec<Value>,
    pub total: Value,
    pub pagination: Option<Value>,
}

/// `a || b || …`, with `null` when none is truthy.
fn first(values: &[&Value]) -> Value {
    values.iter().find(|v| v.truthy()).map_or(Value::Null, |v| (*v).clone())
}

fn text_or(v: &Value, default: &str) -> Value {
    if v.truthy() { v.clone() } else { default.into() }
}

/// `makeResult`: `item` holds what a provider supplies, by unified name.
fn make_result(provider: &str, item: &Value, i: usize, now: &str) -> Result<Value, String> {
    let url = text_or(item.at("url"), "");
    let mut out = json!({"title": text_or(item.at("title"), ""), "url": url});
    match &url {
        Value::String(s) if s.is_empty() => {}
        Value::String(s) => {
            let short = re!(r"^https?:\/\/(www\.)?").replace(s, |_| String::new());
            out.set("display_url", short.split('?').next().unwrap_or(""));
        }
        _ => return Err("url.replace is not a function".into()),
    }
    let score = item.at("score").as_f64().map_or(Value::Null, |s| num(s.clamp(0.0, 1.0)));
    let full = item.at("full_text");
    let content = if full.truthy() {
        let mut c = json!({"format": text_or(item.at("text_format"), "text"), "text": full});
        c.set_opt("length", match full {
            Value::String(s) => Some(len16(s).into()),
            Value::Array(a) => Some(a.len().into()),
            _ => None,
        });
        c
    } else {
        Value::Null
    };
    for (key, value) in [
        ("snippet", text_or(item.at("snippet"), "")),
        ("position", json!(i + 1)),
        ("score", score),
        ("published_at", first(&[item.at("published_at")])),
        ("favicon_url", first(&[item.at("favicon_url")])),
        ("content", content),
        ("metadata", json!({
            "author": first(&[item.at("author")]),
            "language": null,
            "source_type": first(&[item.at("source_type")]),
            "image_url": first(&[item.at("image_url")]),
        })),
        ("citation", json!({"provider": provider, "retrieved_at": now, "rank": i + 1})),
        ("provider_raw", Value::Null),
    ] {
        out.set(key, value);
    }
    Ok(out)
}

/// `item` under unified names.
fn unify(provider: &str, item: &Value, news: bool) -> Value {
    let f = |names: &[&str]| first(&names.iter().map(|n| item.at(n)).collect::<Vec<_>>());
    match provider {
        "serper" => json!({
            "title": item.at("title"), "url": item.at("link"), "snippet": f(&["snippet", "description"]),
            "published_at": item.at("date"),
        }),
        "brave-search" => json!({
            "title": item.at("title"), "url": item.at("url"), "snippet": item.at("description"),
            "published_at": f(&["page_age", "age"]),
            "favicon_url": first(&[item.at("meta_url").at("favicon"), item.at("favicon")]),
        }),
        "exa" => {
            let text = item.at("text");
            json!({
                "title": item.at("title"), "url": item.at("url"),
                "snippet": first(&[item.at("highlights").nth(0), &slice16(text.text(), 0, Some(300)).into()]),
                "score": item.at("score"), "published_at": item.at("publishedDate"), "favicon_url": item.at("favicon"),
                "author": item.at("author"), "image_url": item.at("image"), "full_text": text,
            })
        }
        "tavily" => json!({
            "title": item.at("title"), "url": item.at("url"), "snippet": item.at("content"), "score": item.at("score"),
            "published_at": item.at("published_date"), "full_text": item.at("raw_content"),
        }),
        "desearch" => json!({"title": item.at("title"), "url": item.at("link"), "snippet": item.at("snippet")}),
        "tinyfish" => json!({
            "title": item.at("title"), "url": item.at("url"), "snippet": item.at("snippet"),
            "published_at": item.at("date"), "source_type": item.at("publisher"), "author": joined(item.at("authors")),
        }),
        "google-pse" => {
            let map = item.at("pagemap");
            json!({
                "title": item.at("title"), "url": item.at("link"), "snippet": item.at("snippet"),
                "image_url": first(&[
                    map.at("cse_image").nth(0).at("src"), map.at("cse_thumbnail").nth(0).at("src"),
                    map.at("metatags").nth(0).at("og:image"),
                ]),
            })
        }
        "linkup" => json!({
            "title": f(&["name", "title"]), "url": item.at("url"), "snippet": f(&["content", "snippet"]),
            "source_type": text_or(item.at("type"), "web"), "image_url": f(&["image_url", "imageUrl"]),
            "full_text": item.at("content"),
        }),
        "searchapi" => json!({
            "title": item.at("title"), "url": item.at("link"), "snippet": f(&["snippet", "description"]),
            "published_at": f(&["date", "published_at"]), "favicon_url": item.at("favicon"),
            "author": item.at("source"), "image_url": item.at("thumbnail"),
        }),
        "youcom" => {
            let snippet = item.at("snippets").items().iter().find(|s| s.is_string()).unwrap_or(item.at("description"));
            let (page, format) = match (item.at("markdown"), item.at("html")) {
                (m @ Value::String(_), _) => (m, "markdown"),
                (_, h @ Value::String(_)) => (h, "html"),
                _ => (&Value::Null, "html"),
            };
            json!({
                "title": item.at("title"), "url": item.at("url"), "snippet": snippet.text(),
                "published_at": item.at("page_age"), "favicon_url": item.at("favicon_url"),
                "image_url": item.at("thumbnail_url"), "source_type": if news { "news" } else { "web" },
                "full_text": page, "text_format": format,
            })
        }
        "searxng" => {
            let engines = joined(item.at("engines"));
            json!({
                "title": item.at("title"), "url": item.at("url"), "snippet": f(&["content", "snippet"]),
                "published_at": f(&["publishedDate", "published_date"]),
                "source_type": if engines.is_null() { f(&["engine", "category"]) } else { engines },
                "image_url": f(&["thumbnail", "img_src"]),
            })
        }
        "xquik" => {
            let user = item.at("author").at("username").text();
            let id = if item.at("id").truthy() { encode_uri_component(&js_string(item.at("id"))) } else { String::new() };
            let author = if user.is_empty() { item.at("author").at("name").text().to_string() } else { format!("@{user}") };
            let url = match (user, id.as_str()) {
                (_, "") => String::new(),
                ("", id) => format!("https://x.com/i/web/status/{id}"),
                (user, id) => format!("https://x.com/{}/status/{id}", encode_uri_component(user)),
            };
            let image = item.at("media").items().iter().map(|m| m.at("mediaUrl")).find(|m| m.is_string());
            json!({
                "title": if author.is_empty() { "X post".to_string() } else { format!("{author} on X") },
                "url": url, "snippet": item.at("text").text(), "published_at": item.at("createdAt").text(),
                "author": author, "image_url": image, "source_type": "x_post", "full_text": item.at("text").text(),
            })
        }
        "ollama-search" => json!({
            "title": item.at("title"), "url": item.at("url"), "snippet": f(&["content", "snippet"]),
            "full_text": item.at("content"), "published_at": item.at("published_at"), "source_type": item.at("source"),
        }),
        "glm" => json!({
            "title": item.at("title"), "url": f(&["link", "url"]), "snippet": item.at("content"),
            "published_at": f(&["publish_date", "published_at"]), "favicon_url": item.at("icon"),
            "source_type": item.at("media"),
        }),
        // jina-reader
        _ => json!({
            "title": item.at("title"), "url": item.at("url"), "snippet": item.at("description"),
            "published_at": item.at("date"),
        }),
    }
}

/// `list.join(", ")`, or `null` when it is not a list.
fn joined(list: &Value) -> Value {
    let text = |v: &Value| if v.is_null() { String::new() } else { js_string(v) };
    list.as_array().map(|l| l.iter().map(text).collect::<Vec<_>>().join(", ")).into()
}

/// `Number(raw)` for a number or a numeric string.
fn total_of(raw: &Value) -> Option<Value> {
    let n = if raw.is_string() { to_number(raw) } else { raw.as_f64()? };
    n.is_finite().then(|| num(n))
}

/// `normalizeSearchResponse(provider, data, query, searchType)`. The error is
/// what JS says when an answer has no usable shape.
pub fn normalize_search_response(provider: &str, data: &Value, search_type: &Value) -> Result<Normalized, String> {
    let news = search_type.eq_str("news");
    // Providers whose code reads the answer without `?.`, and what it reads.
    let reads = match provider {
        "serper" if news => "news",
        "serper" => "organic",
        "brave-search" if news => "news",
        "brave-search" => "web",
        "exa" | "tavily" | "linkup" | "searxng" => "results",
        "google-pse" => "items",
        "searchapi" => "organic_results",
        "xquik" => "tweets",
        _ => "",
    };
    if data.is_null() && !reads.is_empty() {
        return Err(format!("Cannot read properties of null (reading '{reads}')"));
    }

    let envelope = data.at("result").at("content").nth(0).at("text");
    let unwrapped = if provider == "glm" && envelope.is_string() { parse(envelope.text()).unwrap_or(json!({})) } else { Value::Null };
    let data = if provider == "glm" && envelope.is_string() { &unwrapped } else { data };
    let list = match provider {
        "brave-search" if news => or(data.at("news"), data).at("results"),
        "brave-search" => data.at("web").at("results"),
        "searchapi" if data.at("organic_results").is_array() => data.at("organic_results"),
        "searchapi" => data.at("top_stories"),
        "youcom" => data.at("results").at(if news { "news" } else { "web" }),
        "ollama-search" if !data.at("results").is_array() => data,
        "glm" if data.at("results").is_array() => data.at("results"),
        "glm" if data.at("news").is_array() => data.at("news"),
        "glm" => data,
        "jina-reader" | "desearch" => data.at("data"),
        "ollama-search" | "tinyfish" => data.at("results"),
        _ => data.at(reads),
    };

    let now = date::now_iso();
    let mut results = Vec::with_capacity(list.items().len());
    for (i, item) in list.items().iter().enumerate() {
        if item.is_null() && provider != "xquik" {
            let read = match provider {
                "linkup" => "name",
                "youcom" => "snippets",
                _ => "title",
            };
            return Err(format!("Cannot read properties of null (reading '{read}')"));
        }
        results.push(make_result(provider, &unify(provider, item, news), i, &now)?);
    }

    let count = Value::from(results.len());
    let total = match provider {
        _ if !list.is_array() && matches!(provider, "serper" | "brave-search" | "exa" | "tavily" | "jina-reader") => Value::Null,
        "serper" => data.at("searchParameters").at("totalResults").as_f64().map_or(Value::Null, num),
        "brave-search" if news => or(data.at("news"), data).at("totalCount").clone(),
        "brave-search" => data.at("web").at("totalCount").clone(),
        "tinyfish" => data.at("total_results").clone(),
        "google-pse" => {
            let own = data.at("searchInformation").at("totalResults");
            let raw = if own.is_null() { data.at("queries").at("request").nth(0).at("totalResults") } else { own };
            total_of(raw).unwrap_or_default()
        }
        "searchapi" => total_of(data.at("search_information").at("total_results")).unwrap_or(count),
        "desearch" | "xquik" => Value::Null,
        _ => count,
    };
    let pagination = (provider == "xquik").then(|| {
        json!({
            "has_more": data.at("has_next_page") == &Value::Bool(true),
            "next_cursor": data.at("next_cursor").non_empty(),
        })
    });
    Ok(Normalized { results, total, pagination })
}
