//! Server-rendered analytics and pricing.
use super::*;

mod activity;
mod breakdown;

fn metric(label: &str, value: &str) -> String {
    format!(
        r#"<div class="lg-surface"><small>{}</small><strong>{}</strong></div>"#,
        lit(label),
        esc(value)
    )
}
fn num(v: &Value, k: &str) -> f64 {
    v.at(k).as_f64().unwrap_or_default()
}
fn nav(label: &str, link: &str, on: bool) -> String {
    format!(
        r#"<a href="{}" class="action {}">{}</a> "#,
        esc(link),
        if on { "primary" } else { "" },
        lit(label)
    )
}
pub(super) async fn usage(c: &Context) -> Result<String> {
    let param = |key: &str, allowed: &[&'static str]| {
        allowed
            .iter()
            .copied()
            .find(|v| c.query.get(key).is_some_and(|s| s == v))
            .unwrap_or(allowed[0])
    };
    let period = param("period", &["today", "24h", "7d", "30d", "60d", "all"]);
    let group = param(
        "group",
        &["byModel", "byProvider", "byAccount", "byApiKey", "byEndpoint"],
    );
    let series = param("series", &["tokens", "requests", "cost"]);
    let details = c
        .query
        .get("tab")
        .is_some_and(|s| matches!(s.as_str(), "logs" | "details"));
    let mut html = format!(
        r#"<div class="usage-tabs"><div class="lg-inset">{}{}</div>"#,
        nav("Overview", "?tab=overview", !details),
        nav("Details", "?tab=details", details)
    );
    if details {
        html += "</div>";
        if c.query.get("tab").is_some_and(|s| s == "details") {
            return Ok(html + &activity::details(c).await?);
        }
        let logs = c.get("/api/usage/request-logs").await?;
        let text = logs
            .items()
            .iter()
            .map(|v| esc(v.text()))
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(html
            + &section(
                "list",
                "Request Logs",
                &format!(
                    r#"<div data-request-log><pre>{}</pre></div>"#,
                    if text.is_empty() { "No requests yet." } else { &text }
                ),
            ));
    }
    // The first page: what is left to do before the first answer, or the address for apps.
    html.insert_str(0, &start::card(c, &c.get("/api/settings").await?).await?);
    let stats = c.get(&format!("/api/usage/stats?period={period}")).await?;
    let chart = c.get(&format!("/api/usage/chart?period={period}")).await?;
    html += r#"<div class="lg-inset">"#;
    for (id, name) in [
        ("today", "Today"),
        ("24h", "24h"),
        ("7d", "7D"),
        ("30d", "30D"),
        ("60d", "60D"),
        ("all", "All"),
    ] {
        html += &nav(
            name,
            &format!("?period={id}&group={group}&series={series}"),
            id == period,
        )
    }
    html += r#"</div></div><div class="metrics usage-metrics">"#;
    for (title, key) in [
        ("Total requests", "totalRequests"),
        ("Total input tokens", "totalPromptTokens"),
        ("Cached tokens", "totalCachedTokens"),
        ("Output tokens", "totalCompletionTokens"),
    ] {
        html += &metric(title, &format!("{:.0}", num(&stats, key)))
    }
    let cost = num(&stats, "totalCost");
    write!(html,r#"<div class="lg-surface"><small>Est. cost</small><strong>~${cost:.2}</strong><span>Estimated, not actual billing</span></div></div>"#).unwrap();
    html += &activity::topology(c, &stats).await?;
    let mut bars = String::new();
    for (id, label) in [("tokens", "Tokens"), ("requests", "Requests"), ("cost", "Cost")] {
        bars += &nav(
            label,
            &format!("?period={period}&group={group}&series={id}"),
            id == series,
        )
    }
    let max = chart.items().iter().map(|v| num(v, series)).fold(0., f64::max);
    if max == 0. {
        bars += "<p>No data for this period</p>"
    } else {
        bars += "<div class=\"chart\">";
        for b in chart.items() {
            let n = num(b, series);
            let label = esc(b.at("label").text());
            let _ = write!(
                bars,
                r#"<div title="{label} · {n} {series}"><span style="height:{:.3}%"></span><small>{label}</small></div>"#,
                100. * n / max
            );
        }
        bars += "</div>";
    }
    write!(html, r#"<div class="lg-surface usage-trend">{bars}</div>"#).unwrap();
    html += &activity::rankings(c, &stats, period, group, series);
    let table = breakdown::table(&c.query, &stats, group, &format!("?period={period}&series={series}"));
    Ok(html + &section("bar_chart", "Usage breakdown", &table))
}

pub(super) async fn pricing(c: &Context) -> Result<String> {
    let data = c.get("/api/pricing").await?;
    let providers = data.as_object().ok_or("Cannot read pricing")?;
    let count: usize = providers.values().filter_map(Value::as_object).map(|o| o.len()).sum();
    let mut html = format!(
        r#"<div class="metrics">{}{}{}</div>"#,
        metric("Total models", &count.to_string()),
        metric("Providers", &providers.len().to_string()),
        metric("Status", "Active")
    );
    html += &section(
        "info",
        "How Pricing Works",
        "<p>Rates are in dollars per million tokens. Reasoning defaults to the output rate and cache creation defaults to the input rate.</p>",
    );
    let mut details = String::new();
    for (provider, models) in providers {
        let mut forms = String::new();
        for (model, prices) in models.as_object().into_iter().flatten() {
            let mut fields = hidden("provider", provider) + &hidden("model", model);
            for (field, label) in [
                ("input", "Input"),
                ("output", "Output"),
                ("cached", "Cached"),
                ("reasoning", "Reasoning"),
                ("cache_creation", "Cache Creation"),
            ] {
                let amount = prices.at(field).as_f64().map(|n| n.to_string()).unwrap_or_default();
                let _ = write!(
                    fields,
                    r#"<label>{label}<input class="lg-inset" type="number" min="0" step="any" name="{field}" value="{amount}"></label>"#
                );
            }
            let _ = write!(
                forms,
                "<h4>{}</h4>{}",
                esc(model),
                form("price-model", "", &fields, "Save")
            );
        }
        details += &fold(
            &format!("{provider} · {} models", models.as_object().map_or(0, |o| o.len())),
            &forms,
        );
    }
    details += &confirm("reset-pricing", "", "Reset all pricing to defaults", "");
    Ok(html + &section("payments", "Current Pricing Overview", &details))
}

pub(super) async fn pxpipe(c: &Context) -> Result<String> {
    let cfg = c.get("/api/settings").await?;
    let status = c.get("/api/pxpipe/status").await?;
    let data = c.get("/api/pxpipe/stats").await?;
    let mut controls = toggle(&cfg, "pxpipeEnabled", "Enable PXPIPE");
    controls += if status.at("running").truthy() {
        "<p>Running</p>"
    } else {
        "<p>Stopped</p>"
    };
    controls += r#"<div class="px-controls">"#;
    for (action, label) in [
        ("start", "Start"),
        ("stop", "Stop"),
        ("restart", "Restart"),
        ("health", "Health check"),
    ] {
        controls += &form("pxpipe", action, "", label);
    }
    controls += "</div>";
    controls += &form(
        "pxpipe-settings",
        "",
        &(input(
            "pxpipeMinChars",
            "Minimum characters",
            "number",
            &cfg.at("pxpipeMinChars").to_string(),
        ) + &input(
            "pxpipeTimeoutMs",
            "Timeout (ms)",
            "number",
            &cfg.at("pxpipeTimeoutMs").to_string(),
        )),
        "Save",
    );
    let windows = [
        ("today", "Today"),
        ("yesterday", "Yesterday"),
        ("last7d", "7D"),
        ("last30d", "30D"),
        ("all", "All"),
    ];
    let selected = c
        .query
        .get("window")
        .map(String::as_str)
        .filter(|w| windows.iter().any(|(id, _)| id == w))
        .unwrap_or("last7d");
    let data_window = data.at("windows").at(selected);
    let health = c.get("/api/pxpipe/health").await?;
    let uptime = num(&status, "uptimeMs") as u64 / 1000;
    let mut html = format!(
        r#"<div class="usage-tabs"><h2>PXPIPE Dashboard</h2><a class="action" href="/dashboard/token-saver">Token Saver settings</a><a class="action" href="?window={selected}">Refresh</a></div>"#
    );
    let mut summary = String::from(r#"<div class="metrics usage-metrics px-status">"#);
    summary += &metric(
        "Status",
        if health.at("healthy").truthy() {
            "Healthy"
        } else {
            "Check failed"
        },
    );
    summary += &metric("Version", status.at("version").text());
    summary += &metric(
        "Uptime",
        &format!("{}h {}m {}s", uptime / 3600, uptime / 60 % 60, uptime % 60),
    );
    for (field, title) in [
        ("requests", "Requests"),
        ("compressed", "Compressed"),
        ("bypassed", "Bypassed"),
    ] {
        summary += &metric(title, &format!("{:.0}", num(data_window, field)));
    }
    html += &(summary + "</div>");
    let mut summary =
        String::from(r#"<div class="usage-tabs"><h3>Token savings (estimated)</h3><div class="lg-inset">"#);
    for (id, name) in windows {
        summary += &nav(name, &format!("?window={id}"), selected == id);
    }
    summary += r#"</div></div><div class="metrics usage-metrics px-savings">"#;
    for (field, title) in [
        ("tokensBeforeEst", "Original tokens"),
        ("tokensAfterEst", "Compressed tokens"),
        ("tokensSavedEst", "Tokens saved"),
    ] {
        summary += &metric(title, &format!("{:.0}", num(data_window, field)));
    }
    summary += &metric("Savings", &format!("{:.2}%", num(data_window, "savedPct")));
    write!(summary,r#"</div><p>Images generated · {:.0} &nbsp; Average compression · {:.0} ms &nbsp; Errors · {:.0}</p><p>See <a href="/dashboard/usage">Usage</a> for measured token counts.</p>"#,
        num(data_window,"imagesGenerated"),num(data_window,"avgCompressionMs"),num(data_window,"errors")).unwrap();
    html += &panel(&summary);
    let mut timeline = String::from(r#"<div class="chart">"#);
    let peak = data
        .at("timeline")
        .items()
        .iter()
        .map(|day| num(day, "tokensSavedEst"))
        .fold(0., f64::max);
    for day in data.at("timeline").items() {
        let raw_date = day.at("date").text();
        let date = esc(raw_date);
        let label = esc(raw_date.get(5..).unwrap_or(raw_date));
        let n = num(day, "tokensSavedEst");
        write!(
            timeline,
            r#"<div title="{date} · {n} tokens"><span style="height:{:.3}%"></span><small>{label}</small></div>"#,
            100. * n / peak.max(1.)
        )
        .unwrap();
    }
    timeline += "</div>";
    html += &section(
        "monitoring",
        "Tokens saved · Last 30 days",
        if peak > 0. {
            &timeline
        } else {
            "<p>No savings recorded yet.</p>"
        },
    );
    let mut recent = String::from(
        r#"<div class="usage-scroll"><table><thead><tr><th>Time</th><th>Model</th><th>Original</th><th>Compressed</th><th>Saved</th><th>%</th><th>Duration</th><th>Status</th></tr></thead><tbody>"#,
    );
    for e in data.at("recent").items().iter().take(50) {
        let time = moment(&jsval::date::iso(num(e, "ts") as i64));
        write!(
            recent,
            "<tr><td>{time}</td><td>{}/{}</td>",
            esc(e.at("provider").text()),
            esc(e.at("model").text())
        )
        .unwrap();
        for field in ["tokensBeforeEst", "tokensAfterEst", "tokensSavedEst", "savedPct"] {
            if let Some(n) = e.at(field).as_f64() {
                write!(recent, "<td>{n}</td>").unwrap();
            } else {
                recent += "<td>—</td>";
            }
        }
        write!(
            recent,
            "<td>{:.0} ms</td><td>{}</td></tr>",
            num(e, "durationMs"),
            esc(e.at("reason").text())
        )
        .unwrap();
    }
    if data.at("recent").items().is_empty() {
        recent += r#"<tr><td colspan="8">No requests yet.</td></tr>"#;
    }
    html += &section("history", "Recent requests", &(recent + "</tbody></table></div>"));
    controls += r#"<a class="action" href="/ui/pxpipe-licenses.txt" target="_blank">PXPIPE and font licenses</a>"#;
    Ok(html + &panel(&fold("Renderer settings", &controls)))
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(_c: &Context, _action: &str, _fields: &Form) -> Result<Option<Response>> {
    Ok(None)
}
