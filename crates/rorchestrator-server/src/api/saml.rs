//! Sign-in with SAML 2.0 (`src/lib/auth/saml.js`,
//! `src/app/api/auth/saml/{start,acs,metadata,test}/route.js`) and what
//! `@node-saml/node-saml` does with the options used there.

use super::media::{decode, encode};
use super::xmldsig::{self, children, only};
use crate::client_ip::{Client, first};
use crate::{auth, guard, json, json_error, redirect, settings};
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use flate2::{Compression, write::DeflateEncoder};
use http::{HeaderMap, StatusCode, header};
use jsval::env::{now_ms, random_bytes};
use jsval::{Js, JsMut, Value, date, js_string, or, trim};
use rorchestrator_exec::http::form_encode;
use roxmltree::Node;
use std::collections::HashMap;
use std::io::Write;
use std::sync::{LazyLock, Mutex};
use url::Url;

const SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const EMAIL_FORMAT: &str = "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress";
const POST_BINDING: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST";
const BEARER: &str = "urn:oasis:names:tc:SAML:2.0:cm:bearer";
const CLOCK_SKEW_MS: i64 = 60_000;
const COOKIE: &str = "saml_state";
const COOKIE_MAX_AGE_SEC: i64 = 10 * 60;
const MAX_BODY: usize = 1024 * 1024;

pub fn routes() -> Router {
    Router::new()
        .route("/api/auth/saml/start", get(start))
        .route("/api/auth/saml/acs", post(acs))
        .route("/api/auth/saml/metadata", get(metadata))
        .route("/api/auth/saml/test", post(test))
}

type Result<T> = std::result::Result<T, String>;

fn cannot_read_settings() -> Response {
    json_error(StatusCode::INTERNAL_SERVER_ERROR, "Cannot read settings")
}

/// What the login page needs to offer SAML. The JS routes ask only for the
/// address and the certificate, and so let SAML users in while it is turned off.
fn enabled(settings: &Value) -> bool {
    let mode = settings.at("authMode").text();
    let kind = settings.at("ssoType").non_empty().unwrap_or(if mode == "saml" { "saml" } else { "oidc" });
    matches!(mode, "sso" | "oidc" | "saml" | "both") && kind == "saml" && auth::saml_configured(settings)
}

/// `getSamlBaseUrl(request, settings)`
fn base_url(headers: &HeaderMap, settings: &Value) -> String {
    let own = Some(trim(settings.at("baseUrl").text()).to_string()).filter(|b| !b.is_empty());
    if let Some(base) = own.or_else(|| auth::env("BASE_URL")).or_else(|| auth::env("NEXT_PUBLIC_BASE_URL")) {
        return base.trim_end_matches('/').to_string();
    }
    let header = |name: &str| first(headers, name).filter(|v| !v.is_empty());
    let Some(host) = header("x-forwarded-host").or_else(|| header("host")) else { return own_origin(headers) };
    let protocol = header("x-forwarded-proto").unwrap_or_else(|| "http".into());
    format!("{}://{host}", protocol.strip_suffix(':').unwrap_or(&protocol)).trim_end_matches('/').to_string()
}

/// `new URL(request.url).origin`: Next takes the address it listens on.
fn own_origin(headers: &HeaderMap) -> String {
    let https = first(headers, "x-forwarded-proto").is_some_and(|p| p.contains("https"));
    let host = auth::env("HOSTNAME").unwrap_or_else(|| "0.0.0.0".into());
    let host = if host.starts_with("127.") || host == "::1" { "localhost".into() } else { host };
    let host = if host.contains(':') { format!("[{host}]") } else { host };
    let port = auth::env("PORT").unwrap_or_else(|| "20128".into());
    let url = format!("{}://{host}:{port}", if https { "https" } else { "http" });
    Url::parse(&url).map_or(url, |u| u.origin().ascii_serialization())
}

fn acs_url(origin: &str) -> String {
    format!("{origin}/api/auth/saml/acs")
}

fn issuer(settings: &Value) -> &str {
    settings.at("samlIssuer").non_empty().unwrap_or("urn:rorchestrator:sp")
}

fn go(status: StatusCode, origin: &str, path: &str) -> Response {
    match Url::parse(origin).and_then(|o| o.join(path)) {
        Ok(url) => redirect(status, url.as_str()),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid URL"),
    }
}

fn login_error(message: &str) -> String {
    format!("/login?error={}", jsval::text::encode_uri_component(message))
}

/// Text for an XML attribute or element, as `xmlbuilder` writes it.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;").replace('\t', "&#x9;")
        .replace('\n', "&#xA;").replace('\r', "&#xD;")
}

fn unique_id() -> String {
    format!("_{}", hex::encode(random_bytes(20)))
}

/// `GET /api/auth/saml/start`: off to the identity provider.
async fn start(headers: HeaderMap) -> Response {
    let Some(settings) = settings() else { return cannot_read_settings() };
    let origin = base_url(&headers, &settings);
    if !enabled(&settings) {
        return go(StatusCode::TEMPORARY_REDIRECT, &origin, &login_error("saml_not_configured"));
    }
    let id = unique_id();
    let entry_point = settings.at("samlEntryPoint").text();
    let request = authn_request(&id, &date::now_iso(), entry_point, issuer(&settings), &acs_url(&origin));
    match redirect_url(entry_point, &request) {
        Ok(url) => {
            let mut res = redirect(StatusCode::TEMPORARY_REDIRECT, &url);
            auth::set_cookie(&mut res, COOKIE, &id, COOKIE_MAX_AGE_SEC, now_ms(), auth::wants_secure_cookie(&headers));
            res
        }
        Err(message) => go(StatusCode::TEMPORARY_REDIRECT, &origin, &login_error(&message)),
    }
}

/// `generateAuthorizeRequestAsync(false, false)`
pub fn authn_request(id: &str, instant: &str, entry_point: &str, issuer: &str, acs: &str) -> String {
    let (entry_point, acs) = (escape(entry_point), escape(acs));
    let issuer = element_text(issuer);
    format!(
        concat!(
            r#"<?xml version="1.0"?>"#,
            r#"<samlp:AuthnRequest xmlns:samlp="{p}" ID="{id}" Version="2.0" IssueInstant="{instant}""#,
            r#" ProtocolBinding="{binding}" Destination="{entry_point}" AssertionConsumerServiceURL="{acs}">"#,
            r#"<saml:Issuer xmlns:saml="{a}">{issuer}</saml:Issuer>"#,
            r#"<samlp:NameIDPolicy xmlns:samlp="{p}" AllowCreate="true" Format="{format}"/>"#,
            r#"<samlp:RequestedAuthnContext xmlns:samlp="{p}" Comparison="exact">"#,
            r#"<saml:AuthnContextClassRef xmlns:saml="{a}">"#,
            r#"urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport"#,
            r#"</saml:AuthnContextClassRef></samlp:RequestedAuthnContext></samlp:AuthnRequest>"#,
        ),
        p = SAMLP,
        a = SAML,
        id = id,
        instant = instant,
        binding = POST_BINDING,
        entry_point = entry_point,
        acs = acs,
        issuer = issuer,
        format = EMAIL_FORMAT,
    )
}

fn element_text(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\r', "&#xD;")
}

/// `_requestToUrlAsync(request, null, "authorize", {})`
pub fn redirect_url(entry_point: &str, request: &str) -> Result<String> {
    let mut url = Url::parse(entry_point).map_err(|_| "Invalid URL")?;
    let mut deflate = DeflateEncoder::new(Vec::new(), Compression::default());
    let packed = deflate.write_all(request.as_bytes()).and_then(|()| deflate.finish()).map_err(|e| e.to_string())?;
    // `searchParams.set`: in the place of the first one, else at the end.
    let mut packed = Some(encode(&packed));
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, v)| !(k == "RelayState" && v.is_empty()))
        .filter_map(|(k, v)| if k == "SAMLRequest" { Some((k.into(), packed.take()?)) } else { Some((k.into(), v.into())) })
        .collect();
    pairs.extend(packed.map(|p| ("SAMLRequest".into(), p)));
    let pairs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    url.set_query(Some(&form_encode(&pairs)));
    Ok(url.into())
}

/// `GET /api/auth/saml/metadata`: this service, for the identity provider.
async fn metadata(headers: HeaderMap) -> Response {
    let Some(settings) = settings() else { return cannot_read_settings() };
    let xml = service_metadata(&unique_id(), issuer(&settings), &acs_url(&base_url(&headers, &settings)));
    ([(header::CONTENT_TYPE, "application/xml"), (header::CACHE_CONTROL, "no-cache")], xml).into_response()
}

/// `generateServiceProviderMetadata()`
pub fn service_metadata(id: &str, issuer: &str, acs: &str) -> String {
    let (issuer, acs) = (escape(issuer), escape(acs));
    format!(
        r#"<?xml version="1.0"?>
<EntityDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata" xmlns:ds="http://www.w3.org/2000/09/xmldsig#" entityID="{issuer}" ID="{id}">
  <SPSSODescriptor protocolSupportEnumeration="{SAMLP}" AuthnRequestsSigned="false" WantAssertionsSigned="true">
    <NameIDFormat>{EMAIL_FORMAT}</NameIDFormat>
    <AssertionConsumerService index="1" isDefault="true" Binding="{POST_BINDING}" Location="{acs}"/>
  </SPSSODescriptor>
</EntityDescriptor>"#
    )
}

/// `POST /api/auth/saml/test`: checks the settings form.
async fn test(req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let Some(settings) = settings() else { return cannot_read_settings() };
    if settings.at("requireLogin") != &Value::Bool(false) && auth::session(&parts.headers).is_none() {
        return json_error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let body = jsval::parse_body(&body).unwrap_or_else(|| jsval::json!({}));
    if body.is_null() {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid JSON body");
    }
    let bad = |message: &str| json_error(StatusCode::BAD_REQUEST, message);
    let field = |name: &str, default: &str| {
        let v = or(body.at(name), settings.at(name));
        trim(&if v.truthy() { js_string(v) } else { default.into() }).to_string()
    };
    let entry_point = field("samlEntryPoint", "");
    let issuer = field("samlIssuer", "urn:rorchestrator:sp");
    let cert =
        if body.has("samlCert") { js_string(body.at("samlCert")) } else { settings.at("samlCert").text().to_string() };
    if entry_point.is_empty() {
        return bad("Single Sign-On Service URL (samlEntryPoint) is required");
    }
    if Url::parse(&entry_point).is_err() {
        return bad("Single Sign-On Service URL must be a valid URL");
    }
    if issuer.is_empty() {
        return bad("SP Entity ID / Issuer (samlIssuer) is required");
    }
    if trim(&cert).is_empty() {
        return bad("IdP X.509 Certificate (samlCert) is required");
    }
    if certificate_base64(&cert).is_empty() {
        return bad("Invalid IdP X.509 Certificate format");
    }
    let origin = base_url(&parts.headers, &settings);
    json(
        StatusCode::OK,
        &jsval::json!({
            "ok": true,
            "samlEntryPoint": entry_point,
            "samlIssuer": issuer,
            "certValid": true,
            "acsUrl": acs_url(&origin),
            "metadataUrl": format!("{origin}/api/auth/saml/metadata"),
            "message": "SAML 2.0 configuration verified successfully.",
        }),
    )
}

/// `formatX509Certificate(certStr)` without the lines around it.
fn certificate_base64(cert: &str) -> String {
    let body = jsval::re!("-----(BEGIN|END) CERTIFICATE-----", "gi").replace(cert, |_| String::new());
    body.chars().filter(|c| c.is_ascii_alphanumeric() || "+/=".contains(*c)).collect()
}

/// `POST /api/auth/saml/acs`: the identity provider's answer, brought by the browser.
async fn acs(Extension(client): Extension<Client>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    let Some(settings) = settings() else { return cannot_read_settings() };
    let origin = base_url(headers, &settings);
    // The JS sends 307, which makes the browser post the assertion again to the page.
    let to = |path: &str| go(StatusCode::SEE_OTHER, &origin, path);
    let now = now_ms();
    let mut limiter = auth::LIMITER.lock().await;
    if let Some(wait) = limiter.retry_after(&client.ip, now) {
        return to(&login_error(&format!("Too many failed attempts. Try again in {wait}s.")));
    }
    let form = first(headers, "content-type").unwrap_or_default().to_lowercase();
    let user = if !form.starts_with("application/x-www-form-urlencoded") {
        Err(r#"Content-Type was not "application/x-www-form-urlencoded"."#.into())
    } else if let Some((_, response)) =
        form_urlencoded::parse(&body).find(|(k, _)| k == "SAMLResponse").filter(|(_, v)| !v.is_empty())
    {
        if guard::is_tunnel_host(headers, &settings) && !guard::tunnel_access(&settings) {
            Err("Dashboard access via tunnel is disabled".into())
        } else if !enabled(&settings) {
            Err("saml_not_configured".into())
        } else {
            let request_id = auth::cookie(headers, COOKIE).unwrap_or_default();
            check_response(&response, &request_id, &settings, &acs_url(&origin), now).and_then(|user| {
                if first_use(&user, now) {
                    Ok(user)
                } else {
                    Err(format!("The assertion {} has already been received", user.assertion_id))
                }
            })
        }
    } else {
        Err("saml_missing_response".into())
    };
    let mut res = match &user {
        Ok(_) => to("/dashboard"),
        Err(message) => to(&login_error(message)),
    };
    auth::delete_cookie(&mut res, COOKIE);
    match user {
        Ok(user) => {
            limiter.success(&client.ip);
            let claims = jsval::json!({"saml": true, "samlEmail": user.email, "samlName": user.name});
            if !auth::start_session(&mut res, headers, &claims) {
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Cannot sign the session");
            }
        }
        Err(_) => {
            limiter.fail(&client.ip, now);
        }
    }
    res
}

/// Whom an assertion names, and what identifies the assertion itself.
#[derive(Debug, PartialEq)]
pub struct User {
    pub email: Value,
    pub name: Value,
    idp: String,
    assertion_id: String,
    /// The assertion is good before this time.
    until: i64,
}

/// Assertions already used for a login, until they expire. The JS takes one
/// again and again.
static USED: LazyLock<Mutex<HashMap<(String, String), i64>>> = LazyLock::new(Mutex::default);

fn first_use(user: &User, now: i64) -> bool {
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    used.retain(|_, until| *until > now);
    used.insert((user.idp.clone(), user.assertion_id.clone()), user.until).is_none()
}

/// `validateSamlResponse(...)` and `validatePostResponseAsync(...)`: both the
/// response and its assertion must be signed with the configured certificate.
/// `request_id` is empty when this browser has not asked for a login.
pub fn check_response(encoded: &str, request_id: &str, settings: &Value, acs: &str, now: i64) -> Result<User> {
    let xml = String::from_utf8(decode(encoded)).unwrap_or_default();
    let doc = xmldsig::parse(&xml).ok_or("Not a valid XML document")?;
    let certificate = certificate_base64(settings.at("samlCert").text());
    // Two certificates in one field must not end up as the first of them.
    let certificate = if certificate.trim_end_matches('=').contains('=') { vec![] } else { decode(&certificate) };
    let key = xmldsig::rsa_key(&certificate)
        .ok_or("idpCert is neither valid PEM nor a valid Base64 certificate: Invalid PEM format.")?;

    // Only `signed_*` is read below, and it is parsed again from the text whose digest was checked.
    let response = doc.root_element();
    if !response.has_tag_name((SAMLP, "Response")) {
        return Err("Unknown SAML response message".into());
    }
    let signed_response = xmldsig::signed_content(response, key).ok_or("Invalid document signature")?;
    let count = |name| doc.descendants().filter(|n| n.tag_name().name() == name).count();
    if count("Response") > 1 || count("Assertion") + count("EncryptedAssertion") > 1 {
        return Err("Invalid signature: multiple assertions".into());
    }
    if count("EncryptedAssertion") > 0 {
        return Err("No decryption key for encrypted SAML response".into());
    }
    let signed_response = xmldsig::parse(&signed_response).ok_or("Invalid document signature")?;
    let in_response_to = check_envelope(signed_response.root_element(), acs)?;

    let assertion = only(response, SAML, "Assertion").ok_or("Missing SAML assertion")?;
    let signed_assertion = xmldsig::signed_content(assertion, key).ok_or("Invalid signature")?;
    let signed_assertion = xmldsig::parse(&signed_assertion).ok_or("Invalid signature")?;
    let assertion = signed_assertion.root_element();

    let idp = one_issuer(assertion)?;
    let answered = confirmed_request(assertion, in_response_to, acs, now)?;
    if !request_id.is_empty() && answered != Some(request_id) {
        return Err(format!(
            "InResponseTo mismatch: expected {request_id}, received {}",
            answered.filter(|a| !a.is_empty()).unwrap_or("none")
        ));
    }
    let conditions: Vec<Node> = children(assertion, SAML, "Conditions").collect();
    let conditions = match conditions[..] {
        [one] => one,
        [] => return Err("SAML assertion has no AudienceRestriction".into()),
        _ => return Err("Unable to process multiple conditions in SAML assertion".into()),
    };
    let until = check_time(conditions, now)? + CLOCK_SKEW_MS;
    check_audience(conditions, issuer(settings))?;

    let profile = profile(assertion, &idp);
    let email = pick_email(&profile, settings);
    let name = pick_name(&profile, settings);
    Ok(User {
        name: or(&name, &"SAML user".into()).clone(),
        email: or(&email, &Value::Null).clone(),
        idp,
        assertion_id: assertion.attribute("ID").unwrap_or("").to_string(),
        until,
    })
}

/// node-saml writes the signed text out and parses it again, which turns a
/// carriage return into a line feed.
fn text(el: Node) -> String {
    xmldsig::text(el).replace("\r\n", "\n").replace('\r', "\n")
}

/// The response around the assertion. Returns the request it answers.
fn check_envelope<'a>(response: Node<'a, '_>, acs: &str) -> Result<Option<&'a str>> {
    one_issuer(response)?;
    if let Some(destination) = response.attribute("Destination").filter(|d| !d.is_empty())
        && !same_place(destination, acs)
    {
        return Err(format!("The SAML response is for {destination}, not for {acs}"));
    }
    // With a failure and no assertion the JS can end in a login: it takes a
    // `NoPassive` answer, which needs no user, as a success without a profile.
    let status = only(response, SAMLP, "Status");
    let code = status.and_then(|s| only(s, SAMLP, "StatusCode"));
    let last = |n: Node<'a, '_>| n.attribute("Value").map(|v| v.rsplit(':').next().unwrap_or(v));
    if let Some(kind) = code.and_then(last).filter(|k| !k.is_empty() && *k != "Success") {
        let message = match status.and_then(|s| only(s, SAMLP, "StatusMessage")) {
            Some(m) => Some(text(m)).filter(|m| !trim(m).is_empty()),
            None => code.and_then(|c| only(c, SAMLP, "StatusCode")).and_then(last).map(str::to_string),
        };
        return Err(format!("SAML provider returned {kind} error: {}", message.as_deref().unwrap_or("unspecified")));
    }
    Ok(response.attribute("InResponseTo"))
}

fn one_issuer(message: Node) -> Result<String> {
    let issuers: Vec<String> = children(message, SAML, "Issuer").map(text).collect();
    if issuers.len() > 1 {
        return Err(format!("Expected one SAML issuer, received {}: {}", issuers.len(), issuers.join(", ")));
    }
    Ok(issuers.concat())
}

/// The same host and path. The scheme may differ: behind a proxy this server
/// does not always know that the browser uses https.
fn same_place(a: &str, b: &str) -> bool {
    let place = |u: &str| Url::parse(u).ok().map(|u| (u.host_str().map(str::to_string), u.port(), u.path().to_string()));
    place(a).is_some() && place(a) == place(b)
}

/// Needs one bearer confirmation that is good here and now, and returns the
/// request the assertion answers. node-saml takes other methods as well and
/// only warns about the recipient.
fn confirmed_request<'a>(assertion: Node<'a, '_>, answered: Option<&'a str>, acs: &str, now: i64) -> Result<Option<&'a str>> {
    let subject = only(assertion, SAML, "Subject");
    subject
        .into_iter()
        .flat_map(|s| children(s, SAML, "SubjectConfirmation"))
        .filter(|c| c.attribute("Method") == Some(BEARER))
        .filter_map(|c| only(c, SAML, "SubjectConfirmationData"))
        .filter(|data| check_time(*data, now).is_ok())
        .filter(|data| data.attribute("Recipient").is_none_or(|r| same_place(r, acs)))
        .map(|data| (answered.or(data.attribute("InResponseTo")), data.attribute("InResponseTo")))
        .find(|(answered, named)| named.is_none() || named == answered)
        .map(|(answered, _)| answered)
        .ok_or_else(|| "No valid subject confirmation found among those available in the SAML assertion".into())
}

/// `checkTimestampsValidityError`. Returns `NotOnOrAfter`, which must be there.
fn check_time(el: Node, now: i64) -> Result<i64> {
    let at = |name: &str| {
        let value = el.attribute(name).unwrap_or("undefined");
        date::parse(value).ok_or_else(|| format!("Error parsing {name}: '{value}' is not a valid date"))
    };
    let end = at("NotOnOrAfter")?;
    if el.has_attribute("NotBefore") && now + CLOCK_SKEW_MS < at("NotBefore")? {
        return Err("SAML assertion not yet valid".into());
    }
    if now - CLOCK_SKEW_MS >= end {
        return Err("SAML assertion expired: clocks skewed too much".into());
    }
    Ok(end)
}

/// `checkAudienceValidityError`
fn check_audience(conditions: Node, expected: &str) -> Result<()> {
    let restrictions: Vec<Node> = children(conditions, SAML, "AudienceRestriction").collect();
    if restrictions.is_empty() {
        return Err("SAML assertion has no AudienceRestriction".into());
    }
    for restriction in restrictions {
        let audiences: Vec<String> = children(restriction, SAML, "Audience").map(text).collect();
        if audiences.first().is_none_or(|a| trim(a).is_empty()) {
            return Err("SAML assertion AudienceRestriction has no Audience value".into());
        }
        if !audiences.iter().any(|a| a == expected) {
            let received = audiences.join(", ");
            return Err(format!("SAML assertion audience mismatch. Expected: {expected} Received: {received}"));
        }
    }
    Ok(())
}

/// The `profile` of `processValidlySignedAssertionAsync`.
fn profile(assertion: Node, idp: &str) -> Value {
    let mut profile = jsval::json!({});
    if !trim(idp).is_empty() {
        profile.set("issuer", idp);
    }
    let name_id = only(assertion, SAML, "Subject").and_then(|s| only(s, SAML, "NameID")).map(text);
    if let Some(name_id) = name_id.filter(|n| !trim(n).is_empty()) {
        profile.set("nameID", name_id);
    }
    let value = |v: Node| {
        let content = text(v);
        if v.children().any(|c| c.is_element()) {
            jsval::json!({})
        } else if content.is_empty() {
            Value::Null
        } else {
            content.into()
        }
    };
    for attribute in children(assertion, SAML, "AttributeStatement").flat_map(|s| children(s, SAML, "Attribute")) {
        let mut values: Vec<Value> = children(attribute, SAML, "AttributeValue").map(value).collect();
        let name = attribute.attribute("Name").unwrap_or("undefined");
        if !values.is_empty() && !profile.at(name).truthy() {
            profile.set(name, if values.len() == 1 { values.swap_remove(0) } else { values.into() });
        }
    }
    for (name, other) in [("mail", "urn:oid:0.9.2342.19200300.100.1.3"), ("email", "mail")] {
        if !profile.at(name).truthy() && profile.at(other).truthy() {
            let value = profile.at(other).clone();
            profile.set(name, value);
        }
    }
    profile
}

/// The first claim that is there; of several values the first.
fn pick(profile: &Value, custom: &Value, names: &[&str]) -> Option<Value> {
    let names = custom.non_empty().into_iter().chain(names.iter().copied());
    let value = names.map(|n| profile.at(n)).find(|v| v.truthy())?;
    Some(match value {
        Value::Array(values) => values.first().cloned().unwrap_or_default(),
        v => js_string(v).into(),
    })
}

/// `pickSamlEmail(profile, settings)`
fn pick_email(profile: &Value, settings: &Value) -> Value {
    pick(profile, settings.at("samlAttributeEmail"), &[
        "email",
        "emailAddress",
        "mail",
        "nameID",
        "nameId",
        "upn",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/nameidentifier",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/upn",
    ])
    .unwrap_or_default()
}

/// `pickSamlDisplayName(profile, settings)`
fn pick_name(profile: &Value, settings: &Value) -> Value {
    let names = [
        "displayName",
        "name",
        "cn",
        "commonName",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/name",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/givenname",
    ];
    if let Some(name) = pick(profile, settings.at("samlAttributeName"), &names) {
        return name;
    }
    let part = |v: &Value| if v.truthy() { js_string(v) } else { String::new() };
    let given = part(profile.at("givenName"));
    let surname = part(or(profile.at("sn"), profile.at("surname")));
    match trim(&format!("{given} {surname}")) {
        "" => pick_email(profile, settings),
        both => both.into(),
    }
}
