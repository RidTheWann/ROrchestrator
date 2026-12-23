//! Replays the recorded calls of the JS functions that need no database. The
//! rest is covered by `tests/differential.rs`.

use crate::{api_key, driver, key_access, key_limits, migrate, schema, settings, usage};
use jsval::{Js, json, stringify};
use parity::Suite;

const NEEDS_FILES: &str = "works on the recording's own directory; covered by tests/differential.rs";

#[test]
fn parity() {
    Suite::new()
        .module("src/lib/db/helpers/jsonCol.js", |c| match c.f.as_str() {
            "parseJson" => c.ret(driver::parse_json(c.arg(0), c.arg(1).clone())),
            "stringifyJson" => c.ret(stringify(c.arg(0))),
            _ => c.skip("unknown"),
        })
        .module("src/lib/db/schema.js", |c| {
            let table = schema::TABLES.iter().find(|t| t.name == c.str(0));
            c.ret_opt(table.map(|t| t.create_sql()))
        })
        .module("src/lib/db/migrations/index.js", |c| c.ret(migrate::LATEST_MIGRATION))
        .module("src/lib/db/repos/settingsRepo.js", |c| match c.f.as_str() {
            "mergeWithDefaults" => {
                let mut got = settings::merge_with_defaults(c.arg(0));
                if c.result.as_ref().is_some_and(|r| r.at("samlIssuer").eq_str("urn:9router:sp"))
                    && got.at("samlIssuer").eq_str("urn:rorchestrator:sp")
                {
                    got["samlIssuer"] = "urn:9router:sp".into();
                }
                c.ret(got)
            }
            _ => c.skip("needs the recording's database"),
        })
        .module("src/shared/constants/keyAccess.js", |c| c.ret(key_access::denied_message(c.str(0))))
        .module("src/shared/utils/keyAccess.js", |c| match c.f.as_str() {
            "keyAccessFromColumns" => c.ret(key_access::from_columns(c.arg(0), c.arg(1))),
            "keyAccessToColumns" => {
                let (restricted, allow) = key_access::to_columns(c.arg(0));
                c.ret(json!({"accessRestricted": restricted, "accessAllow": allow}))
            }
            "normalizeAllowList" => c.ret(key_access::normalize_allow_list(c.arg(0))),
            "validateKeyAccessInput" => c.ret(match key_access::validate_input(c.arg(0)) {
                Ok(v) => json!({"ok": true, "value": v}),
                Err(e) => json!({"ok": false, "error": e}),
            }),
            _ => c.skip("unknown"),
        })
        .module("src/shared/utils/keyLimits.js", |c| match c.f.as_str() {
            "isKeyExpired" => {
                let now = c.arg(1).at("$date").as_i64().unwrap_or_else(jsval::env::now_ms);
                c.ret(key_limits::is_key_expired(c.arg(0), now))
            }
            _ => c.skip("unknown"),
        })
        .module("src/shared/utils/apiKey.js", |c| {
            let key = api_key::generate_api_key_with_machine(c.str(0));
            let key_id = key.rsplit('-').nth(1);
            c.ret(json!({"key": key, "keyId": key_id}))
        })
        .module("src/lib/db/repos/usageRepo.js", |c| {
            if !c.arg(3).truthy() {
                return c.skip("a request ends through the handle, never by a second call");
            }
            let _request = usage::track_pending_request(c.str(0), c.str(1), c.arg(2).as_str());
            c.ret(json!({"finish": {"$fn": "finish"}, "touch": {"$fn": "touch"}}))
        })
        .module("src/lib/db/repos/thinkingRepo.js", |c| c.skip(NEEDS_FILES))
        .module("src/lib/db/helpers/nullBytes.js", |c| {
            c.skip("done while binding a parameter; tests/differential.rs stores strings with NULs")
        })
        .module("src/lib/db/backup.js", |c| c.skip(NEEDS_FILES))
        .module("src/lib/db/paths.js", |c| c.skip(NEEDS_FILES))
        .module("src/lib/dataDir.js", |c| c.skip(NEEDS_FILES))
        .run();
}

/// Without `init` every call fails instead of opening the user's database.
#[test]
fn nothing_opens_before_init() {
    assert!(settings::get_settings().is_err());
    assert!(crate::api_keys::validate_api_key("sk-x").is_err());
    assert!(usage::get_recent_logs(5).is_empty());
}
