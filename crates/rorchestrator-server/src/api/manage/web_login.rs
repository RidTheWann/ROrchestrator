//! `api/providers/web-login`: signing in on a web site in a window of the user's browser. The
//! cookies go from there into the database; no answer contains them.

use super::providers::display_name;
use super::param;
use axum::extract::RawQuery;
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, json, trim};
use rorchestrator_db::connections::{
    create_provider_connection, delete_provider_connection, get_provider_connections,
    update_provider_connection,
};
use rorchestrator_exec::web_identity::{ProbeStatus, fetch_web_identity, has_web_identity_probe};
use rorchestrator_exec::web_login::{self, Session};

pub async fn status(RawQuery(query): RawQuery) -> Response {
    let Some(provider) = param(&query, "provider").filter(|p| !p.is_empty()) else {
        return crate::json(StatusCode::OK, &json!({"providers": web_login::providers(), "profiles": web_login::profiles()}));
    };
    let Some(session) = web_login::status(&provider) else {
        return crate::json_error(StatusCode::NOT_FOUND, "No login session for this provider");
    };
    if session.status == "success"
        && let Some(credential) = &session.credential
    {
        let saved = save(&provider, credential).await;
        web_login::finish(&provider, |session| match saved {
            Ok((id, email)) => {
                session.connection = Some(id);
                session.email = email;
            }
            Err(e) => (session.status, session.error) = ("error", Some(e)),
        });
    }
    let Session { status, profile, error, email, connection, .. } = web_login::status(&provider).unwrap_or_default();
    crate::json(StatusCode::OK, &json!({
        "provider": provider, "status": status, "profile": profile, "error": error, "connectionId": connection,
        "email": email, "credentialPreview": null,
    }))
}

/// A second sign-in renews the matching account (by email when the site reports one,
/// or the single existing `web-login` row otherwise).
async fn save(provider: &str, credential: &str) -> Result<(String, Option<String>), String> {
    let mut email: Option<String> = None;
    if has_web_identity_probe(provider) {
        let probe = fetch_web_identity(provider, credential).await;
        if probe.status == ProbeStatus::Invalid {
            return Err(probe.error.unwrap_or_else(|| format!("Invalid session for \"{provider}\"")));
        }
        if !probe.email.is_empty() {
            email = Some(probe.email);
        }
    }

    let text = |e: rorchestrator_db::Error| e.to_string();
    let own = get_provider_connections(Some(provider), None).map_err(text)?;
    let own: Vec<&Value> = own.iter().filter(|c| c.at("providerSpecificData").at("authMethod").eq_str("web-login")).collect();
    let display = email.as_deref().unwrap_or_else(|| display_name(provider).unwrap_or(provider));
    let mut psd = json!({"authMethod": "web-login"});
    if web_login::is_local_storage(provider) {
        psd.set("tokenSource", "localStorage");
    }

    if let Some(ref e) = email {
        let matching: Vec<&Value> = own
            .iter()
            .copied()
            .filter(|c| c.at("email").non_empty().is_some_and(|cur| cur.eq_ignore_ascii_case(e)))
            .collect();
        if let Some((keep, dupes)) = matching.split_first() {
            let id = keep.at("id").text().to_owned();
            let change = json!({
                "apiKey": credential, "name": display, "email": e, "providerSpecificData": psd,
                "testStatus": "active", "lastError": null, "lastErrorAt": null, "isActive": true,
            });
            update_provider_connection(&id, &change).map_err(text)?;
            for dup in dupes {
                let _ = delete_provider_connection(dup.at("id").text());
            }
            return Ok((id, email));
        }
    } else if let [only] = own.as_slice() {
        let id = only.at("id").text().to_owned();
        let change = json!({
            "apiKey": credential, "providerSpecificData": psd,
            "testStatus": "active", "lastError": null, "lastErrorAt": null, "isActive": true,
        });
        update_provider_connection(&id, &change).map_err(text)?;
        return Ok((id, None));
    }

    let made = create_provider_connection(&json!({
        "provider": provider, "authType": "cookie", "name": display, "email": email, "apiKey": credential,
        "priority": 1, "providerSpecificData": psd, "isActive": true, "testStatus": "active",
    }));
    Ok((made.map_err(text)?.at("id").text().to_owned(), email))
}

pub async fn start(body: Bytes) -> Response {
    let Some(body) = jsval::parse_body(&body) else {
        return crate::json_error(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let provider = trim(body.at("provider").text());
    if !web_login::providers().contains(&provider) {
        return crate::json_error(StatusCode::BAD_REQUEST, &format!("Web login not supported for \"{provider}\""));
    }
    match web_login::start(provider, body.at("profile").text()) {
        Ok(session) => crate::json(StatusCode::ACCEPTED, &json!({"provider": provider, "profile": session.profile, "status": session.status})),
        Err(e) => crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn cancel(RawQuery(query): RawQuery) -> Response {
    match param(&query, "provider").filter(|p| !p.is_empty()) {
        Some(provider) => crate::json(StatusCode::OK, &json!({"cancelled": web_login::cancel(&provider)})),
        None => crate::json_error(StatusCode::BAD_REQUEST, "provider is required"),
    }
}

/// `fetchWebIdentity`: whether a stored session still works.
pub async fn check(connection: &Value) -> Result<(), String> {
    let provider = connection.at("provider").text();
    match provider {
        "gemini-web" => rorchestrator_exec::executors::gemini_web::check(connection).await.map_err(|e| e.1),
        "muse-web" => rorchestrator_exec::executors::muse_web::renew(connection).await.map(drop).map_err(|e| e.1),
        p if has_web_identity_probe(p) => {
            let probe = fetch_web_identity(p, connection.at("apiKey").text()).await;
            if probe.status == ProbeStatus::Invalid {
                Err(probe.error.unwrap_or_else(|| format!("Invalid session for \"{p}\"")))
            } else {
                Ok(())
            }
        }
        _ if connection.at("apiKey").truthy() => Ok(()),
        _ => Err("Missing session cookie".into()),
    }
}
