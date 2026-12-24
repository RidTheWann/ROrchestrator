//! Sort and group public fields only. The map indices for API keys can be secrets.
use super::*;

const TOKENS: [&str; 4] = ["promptTokens", "cachedTokens", "completionTokens", "totalTokens"];
const COSTS: [&str; 4] = ["inputCost", "cachedCost", "outputCost", "cost"];

fn row(data: &Value, key: &str, group: &str) -> Value {
    let name = match group {
        "byApiKey" => data.at("keyName").non_empty().unwrap_or("Unknown Key"),
        "byAccount" => data.at("accountName").non_empty().unwrap_or("Unknown Account"),
        "byEndpoint" => data.at("endpoint").non_empty().unwrap_or("Unknown Endpoint"),
        "byModel" => data.at("rawModel").non_empty().unwrap_or("Unknown Model"),
        _ => key,
    };
    let input = num(data, "promptTokens");
    let cached = num(data, "cachedTokens");
    let output = num(data, "completionTokens");
    let total = input + output;
    let cost = num(data, "cost");
    // As in usageGrouping.js, allocate the recorded total by token share.
    let rate = if total > 0. { cost / total } else { 0. };
    json!({"name":name, "provider":data.at("provider"), "rawModel":data.at("rawModel"),
        "lastUsed":data.at("lastUsed"), "requests":num(data,"requests"),
        "promptTokens":input,"cachedTokens":cached,"completionTokens":output,"totalTokens":total,
        "inputCost":(input-cached).max(0.)*rate,"cachedCost":cached*rate,"outputCost":output*rate,"cost":cost})
}

fn aggregate(rows: &[Value]) -> Value {
    let mut sum = json!({"name":rows[0].at("name"), "lastUsed":rows.iter().map(|v|v.at("lastUsed").text()).max()});
    for k in TOKENS.into_iter().chain(COSTS).chain(["requests"]) {
        sum.set(k, json!(rows.iter().map(|r| num(r, k)).sum::<f64>()));
    }
    sum
}

fn cells(v: &Value, costs: bool, name: String) -> String {
    let mut html = format!(
        "<tr><td>{name}</td><td>{}</td><td>{:.0}</td><td>{}</td>",
        esc(v.at("provider").text()),
        num(v, "requests"),
        moment(v.at("lastUsed").text())
    );
    for k in if costs { COSTS } else { TOKENS } {
        let n = num(v, k);
        if costs {
            write!(html, "<td>\u{24}{n:.2}</td>").unwrap();
        } else {
            write!(html, "<td>{n:.0}</td>").unwrap();
        }
    }
    html + "</tr>"
}

pub(super) fn table(query: &Form, stats: &Value, group: &str, base: &str) -> String {
    let costs = !query.get("viewMode").is_some_and(|s| s == "tokens");
    let mode = if costs { "costs" } else { "tokens" };
    let ascending = !query.get("sortOrder").is_some_and(|s| s == "desc");
    let key_field = match group {
        "byModel" => "rawModel",
        "byAccount" => "accountName",
        "byApiKey" => "keyName",
        "byEndpoint" => "endpoint",
        _ => "name",
    };
    let fields = if costs { COSTS } else { TOKENS };
    let columns = [
        key_field, "provider", "requests", "lastUsed", fields[0], fields[1], fields[2], fields[3],
    ];
    let sort = query
        .get("sortBy")
        .map(String::as_str)
        .filter(|k| columns.contains(k))
        .unwrap_or(key_field);
    let mut html = String::from(r#"<div class="usage-tabs" id="breakdown"><div class="lg-inset">"#);
    for (id, label) in [
        ("byModel", "Model"),
        ("byProvider", "Provider"),
        ("byAccount", "Account"),
        ("byApiKey", "API Key"),
        ("byEndpoint", "Endpoint"),
    ] {
        html += &nav(
            &format!("Usage by {label}"),
            &format!("{base}&group={id}&viewMode={mode}#breakdown"),
            group == id,
        );
    }
    html += r#"</div><div class="lg-inset">"#;
    for (id, label) in [("costs", "Costs"), ("tokens", "Tokens")] {
        html += &nav(
            label,
            &format!("{base}&group={group}&viewMode={id}#breakdown"),
            mode == id,
        );
    }
    html += "</div></div>";
    if costs {
        html += "<p>Estimated costs. Input, cached and output shares are proportional to token counts.</p>";
    }
    html += r#"<div class="usage-scroll"><table><thead><tr>"#;
    for (field, label) in columns.into_iter().zip([
        "Name", "Provider", "Requests", "Last", "Input", "Cached", "Output", "Total",
    ]) {
        let (aria, order, icon) = if sort != field {
            ("none", "asc", "↕")
        } else if ascending {
            ("ascending", "desc", "↑")
        } else {
            ("descending", "asc", "↓")
        };
        let href = esc(&format!(
            "{base}&group={group}&viewMode={mode}&sortBy={field}&sortOrder={order}#breakdown"
        ));
        write!(
            html,
            r#"<th aria-sort="{aria}"><a href="{href}">{label} {icon}</a></th>"#
        )
        .unwrap();
    }
    html += "</tr></thead><tbody>";
    let mut groups = std::collections::BTreeMap::<_, Vec<Value>>::new();
    for (k, v) in stats.at(group).as_object().into_iter().flatten() {
        let item = row(v, k, group);
        let suffix = if group == "byApiKey" {
            v.at("apiKeyMasked").text()
        } else {
            ""
        };
        groups
            .entry((item.at("name").text().to_owned(), suffix))
            .or_default()
            .push(item);
    }
    let compare = |a: &Value, b: &Value| {
        let field = if sort == key_field { "name" } else { sort };
        let order = if matches!(field, "name" | "provider" | "lastUsed") {
            a.at(field)
                .text()
                .to_lowercase()
                .cmp(&b.at(field).text().to_lowercase())
        } else {
            num(a, field).total_cmp(&num(b, field))
        };
        if ascending { order } else { order.reverse() }
    };
    let mut rows = groups
        .into_iter()
        .map(|((_, masked), mut items)| {
            items.sort_by(compare);
            let summary = if items.len() == 1 {
                items[0].clone()
            } else {
                aggregate(&items)
            };
            (summary, items, masked)
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| compare(&a.0, &b.0));
    if rows.is_empty() {
        html += r#"<tr><td colspan="8">No usage recorded yet.</td></tr>"#;
    }
    for (summary, items, masked) in rows {
        let mut name = esc(summary.at("name").text());
        // Keys may have the same name.
        if !masked.is_empty() && !summary.at("name").eq_str(masked) {
            name += &format!(" <code>{}</code>", esc(masked));
        }
        if items.len() == 1 {
            if group != "byModel"
                && let Some(model) = summary.at("rawModel").non_empty()
            {
                name += &format!(" · {}", esc(model));
            }
        } else {
            let mut inner = String::new();
            for item in &items {
                inner += &cells(item, costs, esc(item.at("rawModel").text()));
            }
            name = format!(
                r#"<details><summary>{name} ({})</summary><table><thead><tr><th>Model</th><th>Provider</th><th>Requests</th><th>Last</th><th>Input</th><th>Cached</th><th>Output</th><th>Total</th></tr></thead><tbody>{inner}</tbody></table></details>"#,
                items.len()
            );
        }
        html += &cells(&summary, costs, name);
    }
    html + "</tbody></table></div>"
}

#[test]
fn grouped_usage_accounts_for_cache_without_exposing_keys() {
    let same = json!({"byApiKey":{"secret-one":{"keyName":"Demo","apiKeyMasked":"sk-a***1111"},"secret-two":{"keyName":"Demo","apiKeyMasked":"sk-a***2222"},
      "secret-three":{"keyName":"sk-b***3333","apiKeyMasked":"sk-b***3333"}}});
    let rendered = table(&Form::new(), &same, "byApiKey", "?period=7d").replace(DATA, "");
    assert!(rendered.contains("Demo <code>sk-a***1111</code>") && rendered.contains("Demo <code>sk-a***2222</code>"), "{rendered}");
    assert_eq!(rendered.matches("sk-b***3333").count(), 1, "a key without a name shows itself once");
    let v = json!({"byApiKey":{"secret-one":{"rawModel":"m<1","keyName":"Demo","requests":2,"cost":10,"promptTokens":90,"cachedTokens":20,"completionTokens":10},
      "secret-two":{"rawModel":"m2","keyName":"Demo","requests":1,"cost":1,"promptTokens":50}}});
    let rendered = table(&Form::new(), &v, "byApiKey", "?period=7d");
    assert!(rendered.contains("Demo (2)") && rendered.contains("m&lt;1") && !rendered.contains("secret-"));
    assert!(rendered.contains(">$8.00</td><td>$2.00</td><td>$1.00</td><td>$11.00"));
    let tokens = table(
        &Form::from([("viewMode".into(), "tokens".into())]),
        &v,
        "byApiKey",
        "?period=7d",
    );
    assert!(tokens.contains(">150</td>") && !tokens.contains("$11.00"));
}
