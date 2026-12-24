//! Read-only usage views. Keep conversation bodies, request headers and raw
//! API key indices out of the rendered document.
use super::*;
use jsval::text::encode_uri_component as encode;

pub(super) async fn topology(c: &Context, stats: &Value) -> Result<String> {
    let accounts = c.get("/api/providers").await?;
    let nodes = c.get("/api/provider-nodes").await?;
    let mut providers = std::collections::BTreeSet::new();
    for a in accounts.at("connections").items() {
        let key = a.at("provider").text();
        if a.at("isActive") == &Value::Bool(false) || !id(key) {
            continue;
        }
        if let Some(p) = ai_provider(key) {
            let kinds = p.at("serviceKinds");
            if p.at("hidden").truthy()
                || (kinds.is_array() && !kinds.items().iter().any(|v| v.eq_str("llm")))
            {
                continue;
            }
        }
        providers.insert(key);
    }
    for p in ai_providers() {
        if p.at("category").eq_str("free")
            && p.at("noAuth").truthy()
            && !p.at("hidden").truthy()
            && id(p.at("id").text())
        {
            providers.insert(p.at("id").text());
        }
    }
    let mut html = String::from(
        r#"<div class="usage-live"><div class="usage-map lg-inset"><div class="usage-nodes">"#,
    );
    for key in providers {
        let label = nodes
            .at("nodes")
            .items()
            .iter()
            .find(|n| n.at("id").eq_str(key))
            .and_then(|v| v.at("name").non_empty())
            .or_else(|| display_name(key))
            .unwrap_or(key);
        let state = if stats.at("errorProvider").eq_str(key) {
            "Error"
        } else if stats
            .at("activeRequests")
            .items()
            .iter()
            .any(|v| v.at("provider").eq_str(key))
        {
            "Active"
        } else {
            "Idle"
        };
        let item = tile(key, label, "", &format!("/dashboard/providers/{key}"));
        write!(
            html,
            r#"<div class="node-{state}" data-usage-provider="{key}" title="{state}">{item}</div>"#
        )
        .unwrap();
    }
    html += r#"</div><div class="router-node lg-surface"><img src="/ui/logo.svg" alt="">ROrchestrator</div><div class="map-status"><span>Active</span><span>Error</span><span>Idle</span></div></div><div class="usage-recent lg-surface"><h3>Recent Requests</h3>"#;
    if stats.at("recentRequests").items().is_empty() {
        html += "<p>No requests yet.</p>";
    }
    for r in stats.at("recentRequests").items() {
        write!(html,r#"<div class="usage-item"><strong>{}</strong> {}<small>{} · ↑{} ↓{} · {}</small></div>"#,
            esc(r.at("model").text()),esc(r.at("provider").text()),moment(r.at("timestamp").text()),
            num(r,"promptTokens"),num(r,"completionTokens"),esc(r.at("status").text())).unwrap();
    }
    Ok(html + "</div></div>")
}

pub(super) fn rankings(
    c: &Context,
    stats: &Value,
    period: &str,
    group: &str,
    series: &str,
) -> String {
    let mut html = String::from(r#"<div class="usage-ranking">"#);
    let mode = |param: &str| {
        if c.query.get(param).is_some_and(|x| x == "requests") {
            "requests"
        } else {
            "tokens"
        }
    };
    for (bucket, title, kind, other) in [
        ("byProvider", "By provider", "provider", "model"),
        ("byModel", "Top models", "model", "provider"),
    ] {
        write!(html, r#"<div class="lg-surface"><h3>{title}</h3>"#).unwrap();
        for (choice, text) in [("tokens", "Tokens"), ("requests", "Requests")] {
            html += &nav(
                text,
                &format!(
                    "?period={period}&group={group}&series={series}&{kind}={choice}&{other}={}#{kind}-ranking",
                    mode(other)
                ),
                choice == mode(kind),
            );
        }
        let mut rows = Vec::new();
        for (name, data) in stats.at(bucket).as_object().into_iter().flatten() {
            let value = if mode(kind) == "tokens" {
                num(data, "promptTokens") + num(data, "completionTokens")
            } else {
                num(data, "requests")
            };
            let label = if kind == "provider" {
                display_name(name).unwrap_or(name)
            } else {
                data.at("rawModel").non_empty().unwrap_or(name)
            };
            if value > 0. {
                rows.push((value, label));
            }
        }
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        write!(html, r#"<div id="{kind}-ranking">"#).unwrap();
        if rows.is_empty() {
            write!(html, "<p>No {kind} usage yet</p>").unwrap();
        }
        for (n, label) in rows.iter().take(10) {
            write!(html,r#"<div class="usage-item">{} <b>{n:.0}</b><meter aria-label="{}" min="0" max="{}" value="{n}"></meter></div>"#,esc(label),esc(label),rows[0].0).unwrap();
        }
        html += "</div></div>";
    }
    html + "</div>"
}

/// What PXPIPE did with a request, or why it left it alone.
fn pxpipe(event: &Value) -> String {
    if event.at("applied").truthy() {
        return format!(
            r#"<p><b>PXPIPE:</b> <span>Turned text into images</span></p><p>{:.0} → {:.0} <span>tokens (estimated)</span>, {:.0}%</p>"#,
            num(event, "tokensBeforeEst"),
            num(event, "tokensAfterEst"),
            num(event, "savedPct")
        );
    }
    let reason = event.at("reason").text();
    let plain = match reason {
        "below_threshold" | "below_min_chars" => "The request is shorter than the minimum in the PXPIPE settings.",
        "unsupported_format" => "Only requests in the format of Claude can be changed.",
        "unsupported_model" => "PXPIPE does not support this model.",
        "not_profitable" => "Images would not have saved anything.",
        "timeout" => "It took too long, so the request was sent as it was.",
        "transform_error" => "The images could not be made, so the request was sent as it was.",
        _ => "There was nothing in it that could become an image.",
    };
    let detail = event.at("detail").non_empty().filter(|d| *d != reason).map_or(String::new(), |d| format!(" · {}", esc(d)));
    format!("<p><b>PXPIPE:</b> <span>Skipped</span></p><p>{}</p><p><code>{}{detail}</code></p>", lit(plain), esc(reason))
}

/// What does not fit into the row.
fn more(d: &Value) -> String {
    let request = d.at("id").text();
    let mut body = format!(r#"<p><b>Request ID</b></p><div class="line"><code>{}</code>{}</div>"#, esc(request), copy(request, "Copy"));
    if d.at("pxpipe").truthy() {
        body += &pxpipe(d.at("pxpipe"));
    }
    modal(&lit("Details"), "action", "Request Details", &body)
}

fn detail_row(d: &Value) -> String {
    let t = d.at("tokens");
    let count = |a: &str, b: &str| if num(t, a) > 0. { num(t, a) } else { num(t, b) };
    let cached = count("cached_tokens", "cache_read_input_tokens");
    let input = count("prompt_tokens", "input_tokens").max(cached);
    let output = count("completion_tokens", "output_tokens");
    let created = num(t, "cache_creation_input_tokens");
    let latency = d.at("latency");
    format!(
        "<tr><td>{}</td><td>{}</td><td>{}</td><td>{input}</td><td>{cached}</td><td>{created}</td><td>{output}</td><td>TTFT {} ms<br>Total {} ms</td><td>{}</td><td>{}</td></tr>",
        moment(d.at("timestamp").text()),
        esc(d.at("provider").text()),
        esc(d.at("model").text()),
        num(latency, "ttft"),
        num(latency, "total"),
        esc(d.at("status").text()),
        more(d)
    )
}

pub(super) async fn details(c: &Context) -> Result<String> {
    let param = |name: &str| c.query.get(name).map_or("", String::as_str);
    let page = param("page")
        .parse::<u32>()
        .unwrap_or(1)
        .clamp(1, 1_000_000);
    let size = match param("pageSize") {
        "10" => 10,
        "50" => 50,
        "100" => 100,
        _ => 20,
    };
    let mut args = format!("pageSize={size}");
    let mut table = String::from(
        r#"<form class="fields" method="get"><input type="hidden" name="tab" value="details">"#,
    );
    let available = c.get("/api/usage/providers").await?;
    table += r#"<datalist id="usage-providers">"#;
    for provider in available.at("providers").items() {
        write!(table,r#"<option value="{}">{}</option>"#,esc(provider.at("id").text()),esc(provider.at("name").text())).unwrap();
    }
    table += "</datalist>";
    for (key, label, kind) in [
        ("provider", "Provider", "text"),
        ("model", "Model", "text"),
        ("status", "Status", "text"),
        ("startDate", "Start date", "datetime-local"),
        ("endDate", "End date", "datetime-local"),
    ] {
        if !param(key).is_empty() {
            write!(args, "&{key}={}", encode(param(key))).unwrap();
        }
        let field = input(key, label, kind, param(key));
        if key == "provider" {
            table += &field.replacen("<input ", r#"<input list="usage-providers" "#, 1);
        } else {
            table += &field;
        }
    }
    table += r#"<label>Rows<select class="lg-inset" name="pageSize">"#;
    for n in [10, 20, 50, 100] {
        let selected = if n == size { " selected" } else { "" };
        write!(table, "<option{selected}>{n}</option>").unwrap();
    }
    table += r#"</select></label><button>Filter</button><a class="action" href="?tab=details">Reset</a></form>"#;
    let data = c
        .get(&format!("/api/usage/request-details?{args}&page={page}"))
        .await?;
    table += r#"<div class="usage-scroll"><table><thead><tr><th>Timestamp</th><th>Provider</th><th>Model</th><th>Input</th><th>Cached</th><th>Cache write</th><th>Output</th><th>Latency</th><th>Status</th><th></th></tr></thead><tbody>"#;
    if data.at("details").items().is_empty() {
        table += r#"<tr><td colspan="10">No requests yet.</td></tr>"#;
    }
    for d in data.at("details").items() {
        table += &detail_row(d);
    }
    table += "</tbody></table></div>";
    let p = data.at("pagination");
    let link = |to: u32| format!("?tab=details&{args}&page={to}");
    if p.at("hasPrev").truthy() {
        table += &nav("Previous", &link(page - 1), false);
    }
    write!(table, " Page {page} of {} ", num(p, "totalPages").max(1.)).unwrap();
    if p.at("hasNext").truthy() {
        table += &nav("Next", &link(page + 1), false);
    }
    table += &nav("Request Logs", "?tab=logs", false);
    Ok(section("list", "Request Details", &table))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn details_include_cached_input_and_exclude_private_data() {
        let row = detail_row(
            &json!({"model":"<unsafe>","provider":"local","tokens":{"input_tokens":1,"cache_read_input_tokens":9,"output_tokens":3},"request":{"body":"private-body"},"apiKey":"private-key"}),
        );
        assert!(
            row.contains("&lt;unsafe&gt;")
                && row.contains("<td>9</td><td>9</td><td>0</td><td>3</td>")
        );
        assert!(!row.contains("private") && !row.contains("<unsafe>"));
    }

    #[test]
    fn details_name_the_request_and_say_why_pxpipe_skipped_it() {
        let row = |pxpipe: Value| {
            let time = "2026-12-24T10:11:12.345Z";
            detail_row(&json!({"id": "17-ab<c", "timestamp": time, "pxpipe": pxpipe})).replace(DATA, "")
        };
        let html = row(json!({"applied": false, "reason": "unsupported_model", "detail": "claude-<x>"}));
        assert!(html.contains("<code>17-ab&lt;c</code>") && html.contains(r#"data-copy="17-ab&lt;c""#), "{html}");
        assert!(html.contains("PXPIPE does not support this model.") && html.contains("unsupported_model · claude-&lt;x&gt;"), "{html}");
        assert!(html.contains(r#"<time datetime="2026-12-24T10:11:12.345Z" data-when>2026-12-24 10:11 UTC</time>"#), "{html}");
        let html = row(json!({"applied": true, "tokensBeforeEst": 900, "tokensAfterEst": 300, "savedPct": 66.7}));
        assert!(html.contains("900 → 300") && !html.contains("Skipped"), "{html}");
        assert!(!row(Value::Null).contains("PXPIPE"));
        assert_eq!(moment("2026-12-24").replace(DATA, ""), r#"<time datetime="2026-12-24" data-when>2026-12-24</time>"#);
        assert_eq!(moment(""), "—");
    }
}
