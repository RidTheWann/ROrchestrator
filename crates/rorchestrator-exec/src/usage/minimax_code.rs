//! `open-sse/services/minimaxCodeUsage.js`: credits, plan and rate windows of a
//! MiniMax Code subscription, over the signed account API of that product.

use super::*;
use crate::minimax_lease as lease;
use jsval::JsMut;
use jsval::text::encode_uri_component;

const SIGN_SECRET: &str = "I*7Cf%WZ#S&%1RlZJ&C2";
const TIMEOUT_MS: u64 = 15_000;

struct Site {
    agent: &'static str,
    platform: &'static str,
    lang: &'static str,
}

/// The account API of the Chinese site is not on its chat host.
fn site(provider: &str) -> Site {
    match provider {
        "minimax-code" => Site { agent: "https://agent.minimaxi.com", platform: "https://www.minimaxi.com", lang: "zh" },
        _ => Site { agent: "https://agent.minimax.io", platform: "https://platform.minimax.io", lang: "en" },
    }
}

enum Stop {
    /// The sign-in is no longer accepted.
    Refused(String),
    Failed(String),
}

impl From<String> for Stop {
    fn from(e: String) -> Self {
        Stop::Failed(e)
    }
}

type Result<T> = std::result::Result<T, Stop>;

struct Account<'a> {
    site: Site,
    access: &'a str,
    user_id: String,
    proxy: &'a Value,
}

/// `signedAccountRequest`: `yy` covers the path, body and time, `x-signature`
/// the time and body.
fn signed(site: &Site, path: &str, access: &str, user_id: &str, body: Option<&Value>, now: i64) -> Request {
    let now = now.to_string();
    let user_id = if user_id.is_empty() { "0" } else { user_id };
    let query = crate::http::form_encode(&[
        ("device_platform", "mcode"), ("biz_id", "3"), ("app_id", "3001"), ("version_code", "22201"),
        ("unix", &now), ("timezone_offset", "0"), ("sys_language", site.lang), ("lang", site.lang),
        ("device_id", "0"), ("os_name", rorchestrator_providers::shared::platform()), ("browser_name", "mcode"),
        ("user_id", user_id), ("client", "mcode"),
    ]);
    let at = format!("{path}?{query}");
    let seconds = &now[..now.len().saturating_sub(3)];
    let json = body.map(jsval::stringify);
    let sent = json.as_deref().unwrap_or("");
    let headers = json!({
        "Accept": "application/json",
        "Content-Type": "application/json",
        "User-Agent": "ROrchestrator",
        "Authorization": format!("Bearer {access}"),
        "yy": md5(&format!("{}_{}{}ooui", encode_uri_component(&at), json.as_deref().unwrap_or("{}"), md5(&now))),
        "x-timestamp": seconds,
        "x-signature": md5(&format!("{seconds}{SIGN_SECRET}{sent}")),
    });
    let url = format!("{}{at}", site.agent);
    match json {
        Some(body) => Request::post(url, headers, body),
        None => Request::get(url, headers),
    }
}

/// The text of a member, trimmed.
fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    usable(v.at(key))
}

/// Success is 0 in either of its two envelopes.
fn checked(body: Value, what: &str) -> Result<Value> {
    let status = body.at("statusInfo");
    match status.at("code").as_f64() {
        Some(1_000_048.0) => return Err(Stop::Refused(format!("{what}: the sign-in was refused"))),
        Some(code) if code != 0.0 => {
            let said = text(status, "message").or_else(|| text(status, "msg"));
            let said = said.map_or_else(|| format!("status {}", jsval::fmt_num(code)), str::to_string);
            return Err(Stop::Failed(format!("{what}: {said}")));
        }
        _ => {}
    }
    let base = body.at("base_resp");
    if let Some(code) = base.at("status_code").as_f64().filter(|c| *c != 0.0) {
        let said = text(base, "status_msg").map_or_else(|| format!("status {}", jsval::fmt_num(code)), str::to_string);
        return Err(Stop::Failed(format!("{what}: {said}")));
    }
    Ok(body)
}

impl Account<'_> {
    async fn call(&self, path: &str, body: Option<Value>, what: &str) -> Result<Value> {
        let request = signed(&self.site, path, self.access, &self.user_id, body.as_ref(), env::now_ms());
        let answer = send_within(TIMEOUT_MS, request, self.proxy).await?;
        if answer.denied() {
            return Err(Stop::Refused(format!("{what}: the sign-in was refused (HTTP {})", answer.status)));
        }
        if !answer.ok() {
            return Err(Stop::Failed(format!("{what}: HTTP {}", answer.status)));
        }
        let body = Some(answer.json()).filter(Value::is_object);
        checked(body.ok_or_else(|| format!("{what}: not JSON"))?, what)
    }

    /// `getMiniMaxCodeIdentity`: user id, and email or name.
    async fn identity(&self) -> Result<(String, Option<String>)> {
        let body = self.call("/v1/api/user/info", None, "account").await?;
        let data = body.at("data");
        let user = [data.at("userInfo"), data.at("user_info"), body.at("userInfo"), body.at("user_info")];
        let user = user.into_iter().find(|v| v.is_object()).unwrap_or(&Value::Null);
        let named = |keys: &[&str]| keys.iter().find_map(|k| text(user, k)).map(str::to_string);
        let id = named(&["realUserID", "real_user_id"]).ok_or_else(|| "account: no user id in the reply".to_string())?;
        Ok((id, named(&["userEmail", "email", "userMail", "user_email", "name", "userName", "user_name"])))
    }

    async fn membership(&self, body: Value) -> Result<Member> {
        let answer = self.call("/matrix/api/v1/commerce/get_membership_info", Some(body), "membership").await?;
        Ok(Member::of(&answer))
    }

    /// `getMiniMaxCodeMembership`: the account's own workspace (type 0), then
    /// the membership API.
    async fn plan(&self) -> Result<Member> {
        let listed = match self.call("/matrix/api/v1/user/get_user_extra_info", Some(json!({})), "workspace").await {
            Err(Stop::Failed(_)) => return self.membership(json!({})).await,
            listed => listed?,
        };
        let list = [listed.at("workspaces"), listed.at("data").at("workspaces")];
        let list = list.into_iter().find(|l| l.is_array()).unwrap_or(&Value::Null);
        let own = list.items().iter().filter(|w| w.at("workspace_type").as_f64() == Some(0.0)).find_map(|w| {
            let id = w.at("workspace_id");
            let id = if id.as_f64().is_some_and(|n| n >= 0.0) { id.clone() } else { usable(id)?.into() };
            Some((id, Member::of(w)))
        });
        let Some((id, own)) = own else { return Ok(Member::default()) };
        match self.membership(json!({"workspace_id": id})).await {
            Ok(m) => Ok(m.over(own)),
            Err(Stop::Failed(_)) => Ok(own),
            Err(refused) => Err(refused),
        }
    }

    /// `getMiniMaxPlanWindows`
    async fn windows(&self, group: &str) -> std::result::Result<Vec<(String, Value)>, String> {
        let url = format!("{}/v1/api/openplatform/coding_plan/remains", self.site.platform);
        let mut request = bearer_get(&url, self.access);
        request.headers.insert("X-Group-Id".into(), group.into());
        let answer = send_within(TIMEOUT_MS, request, self.proxy).await?;
        if !answer.ok() {
            return Err(format!("M Plan: HTTP {}", answer.status));
        }
        windows(&answer.json())
    }
}

/// `parseMembership`: a membership answer or an entry of the workspace list.
#[derive(Default)]
struct Member {
    has_plan: Option<bool>,
    group: Option<String>,
    tier: Option<String>,
    expires_at: Option<f64>,
    balance: Option<String>,
}

impl Member {
    fn of(v: &Value) -> Self {
        let data = v.at("data");
        let pick = |key: &str| if v.at(key).is_null() { data.at(key) } else { v.at(key) };
        let word = |key: &str| usable(pick(key)).map(str::to_string);
        let summary = [v.at("op_credit_summary"), data.at("op_credit_summary")];
        let summary = summary.into_iter().find(|s| s.is_object()).unwrap_or(&Value::Null);
        let balance = pick("opcredit_balance");
        let balance = text(summary, "total_remaining_amount")
            .map(str::to_string)
            .or_else(|| usable(balance).map(str::to_string))
            .or_else(|| balance.as_f64().map(jsval::fmt_num));
        Member {
            has_plan: pick("has_token_plan").as_bool(),
            group: word("op_group_id"),
            tier: word("token_plan_tier"),
            expires_at: pick("token_plan_expires_at").as_f64().filter(|n| *n > 0.0),
            balance,
        }
    }

    /// This answer, completed by the workspace entry.
    fn over(self, own: Member) -> Member {
        let has = [self.has_plan, own.has_plan];
        Member {
            has_plan: if has.contains(&Some(true)) { Some(true) } else { self.has_plan.or(own.has_plan) },
            group: own.group.or(self.group),
            tier: self.tier.or(own.tier),
            expires_at: self.expires_at.or(own.expires_at),
            balance: self.balance.or(own.balance),
        }
    }
}

/// `parsePlanWindows`
fn windows(body: &Value) -> std::result::Result<Vec<(String, Value)>, String> {
    let base = body.at("base_resp");
    if let Some(code) = base.at("status_code").as_f64().filter(|c| *c != 0.0) {
        let said = text(base, "status_msg").map(str::to_string);
        return Err(said.unwrap_or_else(|| format!("MiniMax said {}", jsval::fmt_num(code))));
    }
    if !base.is_object() && !body.at("model_remains").is_array() {
        return Err("no plan in the reply".into());
    }
    let ms = |n: f64| if n < 1e12 { n * 1000.0 } else { n };
    const DAY: f64 = 86_400_000.0;
    let mut out = Vec::new();
    for model in body.at("model_remains").items() {
        let n = |key: &str| model.at(key).as_f64();
        let name = jsval::trim(model.at("model_name").text());
        let unused = n("current_interval_status") == Some(3.0)
            && n("current_weekly_status") == Some(3.0)
            && n("current_interval_total_count") == Some(0.0)
            && n("current_weekly_total_count") == Some(0.0);
        if name.is_empty() || unused {
            continue;
        }
        for (kind, start, end, week) in [
            ("current_interval", "start_time", "end_time", false),
            ("current_weekly", "weekly_start_time", "weekly_end_time", true),
        ] {
            let left = n(&format!("{kind}_remaining_percent"));
            let status = n(&format!("{kind}_status")).unwrap_or(0.0);
            // 2: used up, 3: no such window.
            let left = match (status, left) {
                (2.0, _) => 0.0,
                (3.0, _) | (_, None) => continue,
                (_, Some(left)) => percent(left),
            };
            let (start, end) = (n(start).unwrap_or(0.0), n(end).unwrap_or(0.0));
            let span = if start > 0.0 && end > start { ms(end) - ms(start) } else { 0.0 };
            let label = match span {
                _ if week => "7 days".into(),
                s if s > DAY && s % DAY == 0.0 => format!("{} days", s / DAY),
                s if s >= 3_600_000.0 && s % 3_600_000.0 == 0.0 => format!("{} hours", s / 3_600_000.0),
                s if s > 0.0 => format!("{} minutes", (s / 60_000.0).floor()),
                _ => "Allowance".into(),
            };
            let name = if name.eq_ignore_ascii_case("general") {
                label
            } else {
                let mut rest = name.chars();
                let first: String = rest.next().into_iter().flat_map(char::to_uppercase).collect();
                format!("{first}{} · {label}", rest.as_str())
            };
            let row = json!({
                "name": name, "used": num(100.0 - left), "total": 100, "remaining": num(left),
                "remainingPercentage": num(left), "resetAt": if end > 0.0 { iso(ms(end)) } else { Value::Null },
            });
            out.push((name, row));
        }
    }
    Ok(out)
}

/// `getMiniMaxCodeUsage(connection)`
pub async fn usage(provider: &str, connection: &Value, proxy: &Value) -> Value {
    let mut access = connection.at("accessToken").clone();
    if !access.truthy() && lease::is_lease_connection(connection) {
        access = lease::lease_token(connection).await.unwrap_or_default();
    }
    let Some(access) = access.non_empty() else {
        return message(&format!("Usage API not implemented for {provider}"));
    };
    match read(provider, access, connection.at("providerSpecificData"), proxy).await {
        Ok(v) => v,
        // These words make the route refresh the token and ask once more.
        Err(Stop::Refused(why)) => {
            message(&format!("MiniMax Code sign-in expired — unauthorized, please re-authorize ({why})"))
        }
        Err(Stop::Failed(why)) => message(&why),
    }
}

async fn read(provider: &str, access: &str, data: &Value, proxy: &Value) -> Result<Value> {
    let known = text(data, "realUserID").unwrap_or("").to_string();
    let mut account = Account { site: site(provider), access, user_id: known, proxy };
    let mut user = None;
    if account.user_id.is_empty() {
        (account.user_id, user) = account.identity().await?;
    }
    let member = account.plan().await?;
    let has_plan = member.has_plan == Some(true);
    let mut quotas = json!({});
    if let Some(balance) = &member.balance {
        let total = Some(jsval::num::parse_number(balance)).filter(|n| n.is_finite()).unwrap_or(0.0);
        quotas.set("Credits", json!({"used": 0, "total": num(total), "isCreditBalance": true, "currency": "credits"}));
    }
    let note = |name: &str, text: &str| json!({"name": name, "used": 0, "total": 0, "resetAt": null, "message": text});
    if let Some(group) = member.group.as_deref().filter(|_| has_plan) {
        match account.windows(group).await {
            Ok(rows) => rows.into_iter().for_each(|(name, row)| quotas.set(&name, row)),
            Err(e) => quotas.set("M Plan windows", note("M Plan windows", &e)),
        }
    }
    if is_empty(&quotas) {
        let free = member.has_plan == Some(false);
        quotas.set("Plan", note("Plan", if free { "Free account (no M Plan)" } else { "No usage data returned" }));
    }
    let plan = match member.tier {
        Some(tier) if has_plan => format!("M Plan {tier}"),
        _ if has_plan => "M Plan".into(),
        _ => "Free".into(),
    };
    let mut out = json!({"quotas": quotas, "plan": plan});
    if let Some(end) = member.expires_at {
        out.set("planExpiresAt", iso(if end < 1e12 { end * 1000.0 } else { end }));
    }
    out.set("user", user.unwrap_or(account.user_id));
    Ok(out)
}

/// MD5 as hex, for the signature above and nothing else.
fn md5(text: &str) -> String {
    const SHIFTS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut state = [0x6745_2301_u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut data = text.as_bytes().to_vec();
    let bits = (data.len() as u64) << 3;
    data.push(0x80);
    // Up to the last eight bytes of a block, which hold the length.
    data.resize((data.len() + 8).next_multiple_of(64) - 8, 0);
    data.extend_from_slice(&bits.to_le_bytes());
    for block in data.chunks_exact(64) {
        let words: Vec<u32> = block.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64_usize {
            let (mix, word) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), 5 * i + 1),
                2 => (b ^ c ^ d, 3 * i + 5),
                _ => (c ^ (b | !d), 7 * i),
            };
            let constant = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
            let sum = a.wrapping_add(mix).wrapping_add(constant).wrapping_add(words[word % 16]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    state.iter().flat_map(|v| v.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_vectors() {
        for (text, sum) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("abcdefghijklmnopqrstuvwxyz", "c3fcd3d76192e4007dfb496cca67e13b"),
            (&"1234567890".repeat(8), "57edf4a22be3c955ac49da2e2107b67a"),
        ] {
            assert_eq!(md5(text), sum, "{text}");
        }
        // Around the end of a block, where the padding needs one more.
        for n in 50..70 {
            assert_eq!(md5(&"a".repeat(n)).len(), 32);
        }
    }

    #[test]
    fn requests_are_signed_over_path_body_and_time() {
        let site = site("minimax-code-global");
        let now = 1_790_000_000_123;
        let get = signed(&site, "/v1/api/user/info", "t", "", None, now);
        assert!(get.url.starts_with("https://agent.minimax.io/v1/api/user/info?device_platform=mcode&"));
        assert!(get.url.contains("&unix=1790000000123&") && get.url.contains("&user_id=0&"));
        assert_eq!(get.headers["x-timestamp"], "1790000000");
        assert_eq!(get.headers["x-signature"], md5(&format!("1790000000{SIGN_SECRET}")));
        let at = get.url.strip_prefix("https://agent.minimax.io").unwrap();
        let yy = md5(&format!("{}_{{}}{}ooui", encode_uri_component(at), md5("1790000000123")));
        assert_eq!(get.headers["yy"], yy);
        let post = signed(&site, "/x", "t", "7", Some(&json!({"workspace_id": 5})), now);
        assert_eq!(post.headers["x-signature"], md5(&format!("1790000000{SIGN_SECRET}{{\"workspace_id\":5}}")));
    }

    #[test]
    fn plan_windows() {
        let hour = 3600;
        let rows = windows(&json!({"model_remains": [
            {"model_name": "general", "current_interval_remaining_percent": 40, "current_interval_status": 1,
             "start_time": 1_790_000_000, "end_time": 1_790_000_000 + 5 * hour,
             "current_weekly_status": 2, "weekly_end_time": 0},
            {"model_name": "video", "current_interval_remaining_percent": 130, "current_weekly_status": 3},
            {"model_name": "music", "current_interval_status": 3, "current_weekly_status": 3,
             "current_interval_total_count": 0, "current_weekly_total_count": 0},
        ]})).unwrap();
        let names: Vec<&str> = rows.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["5 hours", "7 days", "Video · Allowance"]);
        assert_eq!((rows[0].1.at("used"), rows[1].1.at("used"), rows[2].1.at("remaining")), (&json!(60), &json!(100), &json!(100)));
        assert_eq!(windows(&json!({"base_resp": {"status_code": 9}})).unwrap_err(), "MiniMax said 9");
        assert_eq!(windows(&Value::Null).unwrap_err(), "no plan in the reply");
    }
}
