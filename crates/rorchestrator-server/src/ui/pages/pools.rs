//! Proxy pools (`proxy-pools/page.js`). `ui/js/pools.js` adds the selection.
use super::kit::{Field, badge, button, card, check, dialog, dialog_buttons, post, submit as send, switch, symbol};
use super::*;
use jsval::text::encode_uri_component as encode;
use std::collections::HashSet;
use url::Url;

const HIDDEN: &str = "•••••";

/// A proxy address without its password. The form for changes shows it too, and
/// [`save`] keeps the stored address when this comes back.
fn masked(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.into() };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    match authority.rsplit_once('@') {
        Some((login, host)) if login.contains(':') => {
            let user = login.split(':').next().unwrap_or_default();
            format!("{scheme}://{user}:{HIDDEN}@{host}{tail}")
        }
        _ => url.into(),
    }
}

/// One line of a pasted list: name and address (`parseProxyLine`).
fn parse_line(line: &str) -> std::result::Result<(String, String), &'static str> {
    if line.contains("://") {
        let url = Url::parse(line).map_err(|_| "Invalid URL")?;
        let host = url.host_str().ok_or("Invalid URL")?;
        let label = url.port().map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
        return Ok((format!("Imported {label}"), url.to_string()));
    }
    let parts: Vec<_> = line.split(':').collect();
    let [host, port, user, password] = parts[..] else { return Err("Unsupported format") };
    if parts.iter().any(|p| p.is_empty()) {
        return Err("Invalid host:port:user:pass format");
    }
    let url = Url::parse(&format!("http://{}:{}@{host}:{port}", encode(user), encode(password)));
    Ok((format!("Imported {host}:{port}"), url.map_err(|_| "Invalid URL")?.to_string()))
}

fn editor(pool: &Value) -> String {
    let new = pool.is_null();
    let fields = [
        Field { name: "name", label: "Name", value: pool.at("name").text(), placeholder: "Office Proxy", attrs: "required", ..Default::default() }.html(),
        Field {
            name: "proxyUrl",
            label: "Proxy URL",
            value: &masked(pool.at("proxyUrl").text()),
            placeholder: "http://127.0.0.1:7897",
            attrs: r#"required autocomplete="off" spellcheck="false""#,
            ..Default::default()
        }
        .html(),
        Field {
            name: "noProxy",
            label: "No Proxy",
            value: pool.at("noProxy").text(),
            placeholder: "localhost,127.0.0.1,.internal",
            hint: "Comma-separated hosts/domains to bypass proxy",
            ..Default::default()
        }
        .html(),
        check("isActive", "Active", "Inactive pools are ignored by runtime resolution.", new || pool.at("isActive").truthy()),
        check(
            "strictProxy",
            "Strict Proxy",
            "Fail request if proxy is unreachable instead of falling back to direct.",
            pool.at("strictProxy").truthy(),
        ),
        dialog_buttons("", "Save"),
    ];
    post("pool-save", pool.at("id").text(), "flex flex-col gap-4", &fields.concat())
}

struct Relay {
    id: &'static str,
    name: &'static str,
    icon: &'static str,
    about: &'static str,
    /// API field, label, placeholder, hint, and whether it is a secret or may be empty.
    fields: &'static [(&'static str, &'static str, &'static str, &'static str, &'static str)],
}

const RELAYS: [Relay; 4] = [
    Relay {
        id: "cloudflare",
        name: "Cloudflare",
        icon: "cloud",
        about: r#"<p class="text-sm text-text-main font-medium">What is Cloudflare Relay?</p>
<p>Deploys a Cloudflare Worker as a proxy relay. All AI provider requests will be forwarded through Cloudflare's global edge network.</p>
<ul class="list-disc pl-4 space-y-0.5"><li>High performance global routing and IP masking via Cloudflare Workers</li><li>Free tier: 100,000 requests per day</li><li>Requires Cloudflare Account ID and a Workers API Token (Edit Workers permission)</li></ul>
<p class="font-medium text-text-main mt-2 pt-2 border-t border-border">How to generate your API Token:</p>
<ol class="list-decimal pl-4 space-y-0.5"><li>Go to <b>My Profile</b> → <b>API Tokens</b> → <b>Create Token</b></li><li>Scroll down to <b>Custom Token</b> and click <b>Get started</b></li><li>Under <b>Permissions</b>: Account | Workers Scripts | Edit</li><li>Under <b>Account Resources</b>: Include | Account | <i>Your Account Name</i></li><li>Click <b>Continue to summary</b> → <b>Create Token</b></li></ol>"#,
        fields: &[
            ("accountId", "Account ID", "your-cloudflare-account-id", "Found on the right side of the Cloudflare dashboard overview page.", "text"),
            ("apiToken", "API Token", "your-cloudflare-api-token", r#"Requires "Workers Scripts: Edit" permission. <a href="https://dash.cloudflare.com/profile/api-tokens" target="_blank" rel="noopener noreferrer" class="text-primary hover:underline">Get token →</a>"#, "password"),
            ("projectName", "Worker Name", "cloudflare-relay", "Unique name for your Cloudflare Worker. Leave empty for auto-generated name.", ""),
        ],
    },
    Relay {
        id: "vercel",
        name: "Vercel",
        icon: "cloud_upload",
        about: r#"<p class="text-sm text-text-main font-medium">What is Vercel Relay?</p>
<p>Deploys an edge relay function to Vercel. All AI provider requests will be forwarded through Vercel's edge network, masking your real IP from providers.</p>
<ul class="list-disc pl-4 space-y-0.5"><li>Your IP is replaced by Vercel's dynamic edge IPs (hundreds of IPs across 20+ global regions)</li><li>Vercel serves millions of apps — providers can't block Vercel IPs without affecting legitimate traffic</li><li>Free tier: 100GB bandwidth/month, 500K edge invocations</li><li>Deploy multiple relays on different accounts for more IP diversity</li></ul>"#,
        fields: &[
            ("vercelToken", "Vercel API Token", "your-vercel-api-token", r#"Token is used once for deployment and not stored. <a href="https://vercel.com/account/tokens" target="_blank" rel="noopener noreferrer" class="text-primary hover:underline">Get token →</a>"#, "password"),
            ("projectName", "Project Name", "vercel-relay", "Unique name for your Vercel project. Leave empty for auto-generated name.", ""),
        ],
    },
    Relay {
        id: "deno",
        name: "Deno",
        icon: "terminal",
        about: r#"<p class="text-sm text-text-main font-medium">What is Deno Relay?</p>
<p>Deploys a relay worker to Deno Deploy's global edge network. All AI provider requests are forwarded through Deno's edge, masking your real IP.</p>
<ul class="list-disc pl-4 space-y-0.5"><li>Deno Deploy v2 runs on a high-performance global edge network</li><li>Free tier: 1M requests &amp; 100GiB outbound traffic per month</li><li>No per-request CPU time limits (unlike Vercel/Cloudflare)</li><li>Support up to 20 active apps &amp; 50 custom domains</li><li>Deploy multiple relays for maximum IP diversity</li></ul>
<p class="font-medium text-text-main mt-2 pt-2 border-t border-border">How to generate API token:</p>
<ol class="list-decimal pl-4 space-y-0.5"><li>Go to <b>console.deno.com</b></li><li>Select your <b>Organization</b> → <b>Settings</b> → <b>Organization Tokens</b></li><li>Create a <b>Organization Token</b> (prefix <b>ddo_</b>)</li></ol>"#,
        fields: &[
            ("denoToken", "Deno Deploy API Token", "ddo_xxxxxxxxxxxxxxxx", "Token is used once for deployment, not stored. Found in Organization Settings.", "password"),
            ("orgDomain", "Organization Domain", "your-org.deno.net", "Organization's default domain. Your relay URL will be in the format: https://my-relay.your-org.deno.net", "text"),
            ("projectName", "App Name", "deno-relay", "Unique app name. Leave empty for auto-generated name.", ""),
        ],
    },
    Relay {
        id: "netlify",
        name: "Netlify",
        icon: "deployed_code",
        about: r#"<p class="text-sm text-text-main font-medium">What is Netlify Relay?</p>
<p>Deploys a serverless relay function to Netlify's global edge network. All AI provider requests are forwarded through Netlify's edge, masking your real IP.</p>
<ul class="list-disc pl-4 space-y-0.5"><li>Runs on Netlify Functions with a 60-second execution limit and streaming support</li><li>Free tier: 125,000 function invocations and 100GB bandwidth per month</li><li>Relay URL format: https://your-site.netlify.app/.netlify/functions/relay</li><li>Deploy multiple relays on different accounts for more IP diversity</li></ul>
<p class="font-medium text-text-main mt-2 pt-2 border-t border-border">How to generate API token:</p>
<ol class="list-decimal pl-4 space-y-0.5"><li>Go to <b>User Settings</b> → <b>Applications</b> → <b>Personal access tokens</b></li><li>Select <b>New access token</b> and generate a token</li><li>Copy the token — you won't see it again after leaving the page</li></ol>"#,
        fields: &[
            ("netlifyToken", "Netlify API Token", "nfp_xxxxxxxxxxxxxxxx", r#"Token is used once for deployment and not stored. <a href="https://app.netlify.com/user/applications#personal-access-tokens" target="_blank" rel="noopener noreferrer" class="text-primary hover:underline">Get token →</a>"#, "password"),
            ("projectName", "Site Name", "netlify-relay", "Unique site name (lowercase letters, numbers, hyphens). Your relay URL will be https://site-name.netlify.app/.netlify/functions/relay", ""),
        ],
    },
];

fn relay_menu() -> String {
    let mut items = String::new();
    for relay in &RELAYS {
        let mut body = format!(
            r#"<div class="rounded-lg bg-black/5 dark:bg-white/5 border border-border p-3 flex flex-col gap-1.5 text-xs text-text-muted">{}</div>"#,
            relay.about
        );
        for &(name, label, placeholder, hint, kind) in relay.fields {
            // Deno names the app itself unless told otherwise, the others start with a name.
            let value = if kind.is_empty() && relay.id != "deno" { placeholder } else { "" };
            let (kind, attrs) = if kind.is_empty() { ("text", "") } else { (kind, "required") };
            body += &Field { name, label, kind, value, placeholder, hint, attrs }.html();
        }
        body += &format!(
            r#"<p class="text-xs text-text-muted">Deploying may take about a minute.</p>{}"#,
            dialog_buttons("rocket_launch", "Deploy")
        );
        let _ = write!(
            items,
            "{}",
            dialog(
                "ghost",
                "sm",
                relay.icon,
                &format!("{} Relay", relay.name),
                &format!("Deploy {} Relay", relay.name),
                &post("pool-deploy", relay.id, "flex flex-col gap-4", &body)
            )
        );
    }
    format!(
        r#"<button type="button" popovertarget="relay-menu" aria-haspopup="true" class="lg-btn inline-flex items-center justify-center gap-2 font-semibold cursor-pointer whitespace-nowrap h-7 px-3 text-xs rounded-full bg-white/50 dark:bg-white/10 border border-border text-text-main relay-button">{}Deploy Relay{}</button><div id="relay-menu" popover class="lg-menu rounded-[16px] p-1.5" aria-label="Deploy relay">{items}</div>"#,
        symbol("rocket_launch", "text-[18px]"),
        symbol("expand_more", "text-[18px]")
    )
}

fn row(pool: &Value) -> String {
    let id = pool.at("id").text();
    let name = esc(pool.at("name").text());
    let active = pool.at("isActive").truthy();
    let status = pool.at("testStatus").non_empty().unwrap_or("unknown");
    let mut badges = badge(
        match status { "active" => "success", "error" => "error", _ => "default" },
        &lit(status),
        true,
    ) + &badge(if active { "success" } else { "default" }, if active { "active" } else { "inactive" }, false);
    if let kind @ ("vercel" | "cloudflare" | "deno" | "netlify") = pool.at("type").text() {
        badges += &badge("default", &format!("{kind} relay"), false);
    }
    if pool.at("strictProxy").truthy() {
        badges += &badge("default", "strict", false);
    }
    badges += &badge("default", &format!("{} bound", pool.at("boundConnectionCount").as_u64().unwrap_or(0)), false);
    let mut details = format!(r#"<p class="text-xs text-text-muted truncate mt-1">{}</p>"#, esc(&masked(pool.at("proxyUrl").text())));
    if let Some(hosts) = pool.at("noProxy").non_empty() {
        let _ = write!(details, r#"<p class="text-xs text-text-muted truncate">No proxy: {}</p>"#, esc(hosts));
    }
    let tested = pool.at("lastTestedAt").non_empty().map_or_else(
        || "Never".into(),
        |at| format!(r#"<time datetime="{0}" data-local>{0}</time>"#, esc(at)),
    );
    let error = pool.at("lastError").non_empty().map(|e| format!(" · {}", esc(&masked(e)))).unwrap_or_default();
    let small = "p-2 rounded cursor-pointer text-text-muted hover:text-primary hover:bg-black/5 dark:hover:bg-white/5 inline-flex";
    let next = hidden("action", "pool-toggle") + &hidden("id", id) + &hidden("value", if active { "false" } else { "true" });
    let test = post(
        "test-pool",
        id,
        "inline-flex",
        &format!(r#"<button type="submit" class="{small}" title="Test proxy" aria-label="Test proxy">{}</button>"#, symbol("science", "text-[18px]")),
    );
    let edit = modal(&symbol("edit", "text-[18px]"), small, "Edit Proxy Pool", &editor(pool))
        .replacen("<summary ", r#"<summary title="Edit" aria-label="Edit" "#, 1);
    let question = format!(
        r#"<p class="text-text-muted mb-4">Delete proxy pool "{name}"?</p>{}"#,
        post("delete-pool", id, "flex items-center justify-end gap-3", &(hidden("confirmed", "yes") + &button("ghost", "md", "", "Cancel", "data-close") + &send("danger", "md", "", "Delete", "")))
    );
    let delete = modal(&symbol("delete", "text-[18px]"), "p-2 rounded cursor-pointer hover:bg-red-500/10 text-red-500 inline-flex", "Delete Proxy Pool", &question)
        .replacen("<summary ", r#"<summary title="Delete" aria-label="Delete" "#, 1);
    format!(
        r#"<div class="pool-row flex flex-col gap-3 py-3 sm:flex-row sm:items-center sm:justify-between" data-pool="{}"><div class="flex items-start gap-3 min-w-0 flex-1"><input type="checkbox" class="pool-check mt-1 size-4 shrink-0" aria-label="Select {name}" data-i18n-skip hidden><div class="min-w-0 flex-1"><div class="flex items-center gap-2 flex-wrap"><p class="min-w-0 max-w-full truncate text-sm font-medium sm:max-w-[18rem]">{name}</p>{badges}</div>{details}<p class="text-[11px] text-text-muted mt-1"><span>Last tested:</span> {tested}{error}</p></div></div><div class="flex items-center justify-end gap-1">{}{test}{edit}{delete}</div></div>"#,
        esc(id),
        switch(if active { "Disable" } else { "Enable" }, active, true, &next)
    )
}

pub(in crate::ui) async fn pools(c: &Context) -> Result<String> {
    let data = c.get("/api/proxy-pools?includeUsage=true").await?;
    let all = data.at("proxyPools").items();
    let status = c.query.get("status").map_or("all", String::as_str);
    let shown: Vec<_> = all
        .iter()
        .filter(|p| match status {
            "enabled" => p.at("isActive").truthy(),
            "disabled" => !p.at("isActive").truthy(),
            _ => true,
        })
        .collect();
    let active = all.iter().filter(|p| p.at("isActive").truthy()).count();

    let import = format!(
        r#"{}<p class="text-xs text-text-muted">Supported formats: <code>protocol://user:pass@host:port</code>, <code>host:port:user:pass</code></p>{}"#,
        Field {
            name: "list",
            label: "Paste Proxy List (One per line)",
            kind: "textarea",
            placeholder: "http://user:pass@127.0.0.1:7897\n127.0.0.1:7897:user:pass",
            attrs: r#"required rows="8" spellcheck="false" autocomplete="off""#,
            ..Default::default()
        }
        .html(),
        dialog_buttons("upload", "Import")
    );
    let import = dialog("secondary", "sm", "upload", "Batch Import", "Batch Import Proxies", &post("pool-import", "", "flex flex-col gap-4", &import));
    let add = |size: &str| dialog("primary", size, "add", "Add Proxy Pool", "Add Proxy Pool", &editor(&Value::Null));

    let mut filter = String::new();
    for (value, label) in [("all", "All"), ("enabled", "Enabled"), ("disabled", "Disabled")] {
        let _ = write!(filter, r#"<option value="{value}"{}>{label}</option>"#, if value == status { " selected" } else { "" });
    }
    let rows = if all.is_empty() {
        format!(
            r#"<div class="text-center py-10"><p class="text-text-main font-medium mb-1">No proxy pool entries yet</p><p class="text-sm text-text-muted mb-4">Create a proxy pool entry, then assign it to connections.</p>{}</div>"#,
            add("md")
        )
    } else if shown.is_empty() {
        r#"<p class="py-10 text-center text-sm text-text-muted">No proxy pools match this status.</p>"#.into()
    } else {
        let rows: String = shown.iter().copied().map(row).collect();
        format!(r#"<div class="divide-y divide-black/[0.04] dark:divide-white/[0.05]">{rows}</div>"#)
    };
    let list = card(&format!(
        r#"<div class="mb-4 flex flex-wrap items-center gap-2"><form method="get" class="flex items-center gap-2 text-xs text-text-muted"><label class="flex items-center gap-2"><span>Status</span><select name="status" data-autosubmit class="rounded-lg border border-border bg-background px-2 py-1.5 text-sm text-text-main">{filter}</select></label><noscript><button class="underline">Show</button></noscript></form>{}{}<span class="text-xs text-text-muted" data-i18n-skip>{} / {}</span></div><div id="pool-tools"></div>{rows}"#,
        badge("default", &format!("Total: {}", all.len()), false),
        badge("success", &format!("Active: {active}"), false),
        shown.len(),
        all.len(),
    ));
    Ok(format!(
        r#"<div class="ref mx-auto flex w-full max-w-5xl flex-col gap-4 sm:gap-6"><div class="flex flex-wrap items-center justify-end gap-2">{}{import}{}</div>{list}</div>"#,
        relay_menu(),
        add("sm")
    ))
}

async fn save(c: &Context, f: &Form) -> Result<Response> {
    let get = |k: &str| f.get(k).map(|v| v.trim()).unwrap_or_default();
    let on = |k: &str| f.get(k).is_some_and(|v| v == "on");
    let (id, url) = (get("id"), get("proxyUrl"));
    let mut body = json!({
        "name": get("name"),
        "proxyUrl": url,
        "noProxy": get("noProxy"),
        "isActive": on("isActive"),
        "strictProxy": on("strictProxy"),
    });
    if id.is_empty() {
        c.json("POST", "/api/proxy-pools", body).await?;
        return Ok(c.notice("Proxy pool created", true));
    }
    let path = format!("/api/proxy-pools/{id}");
    let stored = c.get(&path).await?;
    if url == masked(stored.at("proxyPool").at("proxyUrl").text()) {
        body.del("proxyUrl");
    }
    c.json("PUT", &path, body).await?;
    Ok(c.notice("Proxy pool updated", true))
}

async fn import(c: &Context, list: &str) -> Result<Response> {
    let mut entries = Vec::new();
    let mut invalid = Vec::new();
    for (n, line) in list.lines().map(str::trim).filter(|l| !l.is_empty()).enumerate() {
        match parse_line(line) {
            Ok(entry) => entries.push(entry),
            Err(message) => invalid.push(format!("Line {}: {message}", n + 1)),
        }
    }
    if !invalid.is_empty() {
        return Err(format!("Invalid proxy format:\n{}", invalid.join("\n")));
    }
    if entries.is_empty() {
        return Err("Please paste at least one proxy line.".into());
    }
    let pools = c.get("/api/proxy-pools").await?;
    let mut known: HashSet<(String, String)> = pools
        .at("proxyPools")
        .items()
        .iter()
        .map(|p| (p.at("proxyUrl").text().trim().to_owned(), p.at("noProxy").text().trim().to_owned()))
        .collect();
    let (mut created, mut skipped, mut failed) = (0, 0, 0);
    for (name, url) in entries {
        let key = (url.clone(), String::new());
        if known.contains(&key) {
            skipped += 1;
        } else if c.json("POST", "/api/proxy-pools", json!({"name": name, "proxyUrl": url, "noProxy": "", "isActive": true})).await.is_ok() {
            created += 1;
            known.insert(key);
        } else {
            failed += 1;
        }
    }
    let message = format!("Batch import completed: Created {created}, Skipped {skipped}, Failed {failed}");
    Ok(c.notice(&message, failed == 0))
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, f: &Form) -> Result<Option<Response>> {
    let get = |k: &str| f.get(k).map(String::as_str).unwrap_or_default();
    let id = get("id");
    let done = match action {
        "pool-save" => save(c, f).await?,
        "pool-import" => import(c, get("list")).await?,
        "pool-toggle" => {
            c.json("PUT", &format!("/api/proxy-pools/{id}"), json!({"isActive": get("value") == "true"})).await?;
            Redirect::to(&c.path).into_response()
        }
        "test-pool" => {
            let result = c.json("POST", &format!("/api/proxy-pools/{id}/test"), json!({})).await?;
            // The page is refreshed either way: the row says what went wrong.
            let works = result.at("ok").truthy();
            let status = result.at("status").as_u64().map(|s| format!("status {s}"));
            let reason = result.at("error").non_empty().map(masked).or(status);
            c.tell(&actions::verdict(works, reason.as_deref()), works, true)
        }
        "delete-pool" => {
            let res = c.call("DELETE", &format!("/api/proxy-pools/{id}"), Value::Null).await;
            let status = res.status();
            let bytes = to_bytes(res.into_body(), 65536).await.unwrap_or_default();
            let data = jsval::parse_body(&bytes).unwrap_or_default();
            if status == StatusCode::CONFLICT {
                let bound = data.at("boundConnectionCount").as_u64().unwrap_or(0);
                return Err(format!("Cannot delete: {bound} connection(s) are still using this pool."));
            }
            if !status.is_success() {
                return Err(data.at("error").non_empty().unwrap_or("Failed to delete proxy pool").into());
            }
            c.notice("Proxy pool deleted", true)
        }
        "pool-deploy" => {
            let relay = RELAYS.iter().find(|r| r.id == id).ok_or("Unknown relay")?;
            let mut body = json!({});
            for (name, ..) in relay.fields {
                body.set(*name, get(name).trim());
            }
            let result = c.json("POST", &format!("/api/proxy-pools/{id}-deploy"), body).await?;
            c.notice(&format!("Deployed: {}", result.at("deployUrl").text()), true)
        }
        _ => return Ok(None),
    };
    Ok(Some(done))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_lines() {
        let ok = |line: &str, name: &str, url: &str| assert_eq!(parse_line(line), Ok((name.into(), url.into())), "{line}");
        ok("http://user:pass@127.0.0.1:7897", "Imported 127.0.0.1:7897", "http://user:pass@127.0.0.1:7897/");
        ok("socks5://proxy.example", "Imported proxy.example", "socks5://proxy.example");
        ok("10.0.0.1:81:me@x:p/w", "Imported 10.0.0.1:81", "http://me%40x:p%2Fw@10.0.0.1:81/");
        assert_eq!(parse_line("10.0.0.1:81"), Err("Unsupported format"));
        assert_eq!(parse_line("10.0.0.1:81::x"), Err("Invalid host:port:user:pass format"));
        assert_eq!(parse_line("http://"), Err("Invalid URL"));
    }

    #[test]
    fn passwords_are_not_shown() {
        assert_eq!(masked("http://me:se:c@ret@host:1/x"), format!("http://me:{HIDDEN}@host:1/x"));
        for same in ["http://host:1/", "https://relay.example/a@b:c", "socks5://me@host", ""] {
            assert_eq!(masked(same), same);
        }
    }
}
