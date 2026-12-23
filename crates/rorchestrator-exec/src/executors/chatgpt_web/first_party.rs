//! ChatGPT Web first-party in-page request executor (`firstParty.js`).

use super::attachments::ResolvedAttachment;
use super::web::Failed;
use crate::browser::Page;
use crate::http::{Request, fetch};
use jsval::{Js, Value, json, re, stringify};
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::{Instant, sleep};

pub const CHATGPT_ORIGIN: &str = "https://chatgpt.com";
pub const FIRST_PARTY_BRIDGE_KEY: &str = "__rorchestratorChatGptFirstPartyV1";
const FIRST_PARTY_ABORT_KEY: &str = "__rorchestratorChatGptAbortV1";
const FIRST_PARTY_REQUEST_KEY: &str = "__rorchestratorChatGptRequestV1";
const MAX_DISCOVERY_ASSETS: usize = 512;
const MODULE_DISCOVERY_TIMEOUT_MS: u64 = 15_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstPartyModuleContract {
    pub finalize_requirements: String,
    pub proof_manager: String,
    pub turnstile_manager: String,
    pub request_client: String,
    pub build_sentinel_headers: String,
    pub resolve_integrity: Option<String>,
    pub resolve_integrity_module: Option<String>,
}

impl FirstPartyModuleContract {
    fn to_json(&self) -> Value {
        let mut obj = json!({
            "finalizeRequirements": self.finalize_requirements,
            "proofManager": self.proof_manager,
            "turnstileManager": self.turnstile_manager,
            "requestClient": self.request_client,
            "buildSentinelHeaders": self.build_sentinel_headers,
        });
        if let Some(ref ri) = self.resolve_integrity {
            jsval::JsMut::set(&mut obj, "resolveIntegrity", ri.as_str());
        }
        if let Some(ref rim) = self.resolve_integrity_module {
            jsval::JsMut::set(&mut obj, "resolveIntegrityModule", rim.as_str());
        }
        obj
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSelection {
    Free { think_enabled: bool },
    Picker { model_label: &'static str, effort_index: u8 },
}

pub fn direct_model(selection: &ModelSelection) -> (&'static str, bool) {
    match selection {
        ModelSelection::Free { think_enabled } => ("auto", *think_enabled),
        ModelSelection::Picker { model_label, effort_index } => {
            let base = if *model_label == "GPT-5.6 Sol" { "gpt-5-6" } else { "gpt-5-5" };
            if *effort_index == 4 {
                if base == "gpt-5-6" { ("gpt-5-6-pro", false) } else { ("gpt-5-5-pro", false) }
            } else {
                (base, *effort_index > 0)
            }
        }
    }
}

fn split_origin_path(raw: &str) -> Option<(String, String)> {
    let (scheme, rest) = raw.split_once("://")?;
    let (authority, path_rest) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let path = path_rest.split(['?', '#']).next().unwrap_or("/").to_string();
    Some((format!("{scheme}://{authority}"), path))
}

fn is_chatgpt_asset_url(raw: &str) -> bool {
    let Some((origin, path)) = split_origin_path(raw) else {
        return false;
    };
    origin == CHATGPT_ORIGIN
        && re!(r"^/(?:cdn|unauth-mweb|auth-mweb)/(?:assets|scripts)/[A-Za-z0-9._-]+\.js$").test(&path)
}

fn resolve_relative_js(parent_url: &str, name: &str) -> Option<String> {
    let (origin, path) = split_origin_path(parent_url)?;
    let dir = match path.rsplit_once('/') {
        Some((d, _)) => d,
        None => "",
    };
    Some(format!("{origin}{dir}/{name}"))
}

fn exported_name(source: &str, local_name: &str) -> Option<String> {
    let idx = source.rfind("export{")?;
    let block = &source[idx + "export{".len()..];
    let block = block.split('}').next().unwrap_or(block);
    let prefix = format!("{local_name} as ");
    for item in block.split(',') {
        let trimmed = item.trim();
        if let Some(alias) = trimmed.strip_prefix(&prefix) {
            let alias = alias.trim();
            if re!(r"^[A-Za-z_$][\w$]*$").test(alias) {
                return Some(alias.to_string());
            }
        }
    }
    None
}

pub fn parse_chatgpt_web_first_party_module_contract(source: &str) -> Result<FirstPartyModuleContract, Failed> {
    let finalize_local = re!(
        r"function ([A-Za-z_$][\w$]*)\(e=!1,t=`none`(?:,n=[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)?)?\)\{return [A-Za-z_$][\w$]*\(`finalized`,e,t(?:,n)?\)\}"
    )
    .exec(source)
    .map(|c| c.s(1).to_string());

    let enf = re!(
        r"Promise\.all\(\[([A-Za-z_$][\w$]*)\.getEnforcementToken\(t,\{forceSync:!0\}\),([A-Za-z_$][\w$]*)\.getEnforcementToken\(t\)\]\)"
    )
    .exec(source);
    let proof_local = enf.as_ref().map(|c| c.s(1).to_string());
    let turnstile_local = enf.as_ref().map(|c| c.s(2).to_string());

    let req_client_local = re!(r"([A-Za-z_$][\w$]*)\.safePost\(`/sentinel/chat-requirements/prepare`")
        .exec(source)
        .map(|c| c.s(1).to_string());

    let header_local = re!(
        r"function ([A-Za-z_$][\w$]*)\(e,t,n,r,i,a\)\{let o=\{\};return e\?\.token\?o\[`OpenAI-Sentinel-Chat-Requirements-Token`\]"
    )
    .exec(source)
    .map(|c| c.s(1).to_string());

    let (Some(fl), Some(pl), Some(tl), Some(cl), Some(hl)) =
        (finalize_local, proof_local, turnstile_local, req_client_local, header_local)
    else {
        return Err(Failed(502, "ChatGPT Web first-party module contract was not found".into()));
    };

    let (Some(fr), Some(pm), Some(tm), Some(rc), Some(bsh)) = (
        exported_name(source, &fl),
        exported_name(source, &pl),
        exported_name(source, &tl),
        exported_name(source, &cl),
        exported_name(source, &hl),
    ) else {
        return Err(Failed(502, "ChatGPT Web first-party module contract exports were not found".into()));
    };

    Ok(FirstPartyModuleContract {
        finalize_requirements: fr,
        proof_manager: pm,
        turnstile_manager: tm,
        request_client: rc,
        build_sentinel_headers: bsh,
        resolve_integrity: None,
        resolve_integrity_module: None,
    })
}

pub fn collect_chatgpt_web_first_party_asset_candidates(
    resource_urls: &[String],
    module_preload_urls: &[String],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in resource_urls.iter().chain(module_preload_urls.iter()) {
        if is_chatgpt_asset_url(raw) && seen.insert(raw.clone()) {
            out.push(raw.clone());
        }
    }
    out
}

pub fn extract_chatgpt_web_first_party_asset_references(
    source: &str,
    parent_asset_url: &str,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let pat = re!(r#"["']\./([A-Za-z0-9_-]+\.js)["']"#, "g");
    let mut pos = 0;
    while pos < source.len() {
        let Some(cap) = pat.exec(&source[pos..]) else { break };
        let name = cap.s(1);
        if let Some(resolved) = resolve_relative_js(parent_asset_url, name)
            && is_chatgpt_asset_url(&resolved)
            && seen.insert(resolved.clone())
        {
            out.push(resolved);
        }
        let needle = format!("./{name}");
        match source[pos..].find(&needle) {
            Some(off) => pos += off + needle.len(),
            None => break,
        }
    }
    out
}

pub fn build_bridge_module_source(asset_url: &str, contract: &FirstPartyModuleContract) -> String {
    let url_lit = stringify(&Value::from(asset_url));
    let contract_lit = stringify(&contract.to_json());
    let key_lit = stringify(&Value::from(FIRST_PARTY_BRIDGE_KEY));
    format!(
        "import * as upstream from {url_lit};\
         const names = {contract_lit};\
         window[{key_lit}] = {{\
           finalizeRequirements: upstream[names.finalizeRequirements],\
           proofManager: upstream[names.proofManager],\
           turnstileManager: upstream[names.turnstileManager],\
           requestClient: upstream[names.requestClient],\
           buildSentinelHeaders: upstream[names.buildSentinelHeaders],\
           resolveIntegrity: names.resolveIntegrity ? upstream[names.resolveIntegrity] : undefined\
         }};"
    )
}

pub async fn ensure_first_party_bridge(page: &Page, proxy: &Value) -> Result<(), Failed> {
    let key_lit = stringify(&Value::from(FIRST_PARTY_BRIDGE_KEY));
    let check_expr = format!("typeof globalThis[{key_lit}] === 'object' && globalThis[{key_lit}] !== null");
    if page.eval(&check_expr).await?.as_bool() == Some(true) {
        return Ok(());
    }

    let deadline = Instant::now() + Duration::from_millis(MODULE_DISCOVERY_TIMEOUT_MS);
    let mut visited = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    let mut found: Option<(String, FirstPartyModuleContract)> = None;

    while Instant::now() < deadline && visited.len() < MAX_DISCOVERY_ASSETS {
        let srcs = page
            .eval(
                "({ modulePreloadUrls: Array.from(document.querySelectorAll('link[rel=\"modulepreload\"][href]'), l => l.href), resourceUrls: performance.getEntriesByType('resource').map(e => e.name) })",
            )
            .await
            .unwrap_or_else(|_| json!({}));
        let res_urls: Vec<String> = srcs
            .at("resourceUrls")
            .items()
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        let pre_urls: Vec<String> = srcs
            .at("modulePreloadUrls")
            .items()
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        queue.extend(collect_chatgpt_web_first_party_asset_candidates(&res_urls, &pre_urls));

        while let Some(cand) = queue.pop() {
            if !visited.insert(cand.clone()) {
                continue;
            }
            if visited.len() >= MAX_DISCOVERY_ASSETS {
                break;
            }
            let Ok(resp) = tokio::time::timeout(
                Duration::from_secs(20),
                fetch(Request::get(&cand, json!({})), proxy),
            )
            .await
            else {
                continue;
            };
            let Ok(resp) = resp else { continue };
            if !resp.ok() {
                continue;
            }
            let Ok(text) = resp.text().await else { continue };
            if let Ok(contract) = parse_chatgpt_web_first_party_module_contract(&text) {
                found = Some((cand, contract));
                break;
            }
            for r in extract_chatgpt_web_first_party_asset_references(&text, &cand) {
                if !visited.contains(&r) {
                    queue.push(r);
                }
            }
        }
        if found.is_some() {
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }

    let (asset_url, contract) = found.ok_or_else(|| {
        Failed(502, "ChatGPT Web first-party request module was not loaded".into())
    })?;
    let source = build_bridge_module_source(&asset_url, &contract);
    let src_lit = stringify(&Value::from(source));
    let inject_expr = format!(
        "new Promise((resolve, reject) => {{\
           const blobUrl = URL.createObjectURL(new Blob([{src_lit}], {{ type: 'text/javascript' }}));\
           const s = document.createElement('script');\
           s.type = 'module';\
           s.src = blobUrl;\
           s.onload = () => {{ URL.revokeObjectURL(blobUrl); resolve(true); }};\
           s.onerror = () => {{ URL.revokeObjectURL(blobUrl); reject(new Error('bridge failed to load')); }};\
           document.head.appendChild(s);\
         }})"
    );
    let _ = page.eval(&inject_expr).await?;
    Ok(())
}

pub async fn execute_chatgpt_web_first_party_turn(
    page: &Page,
    prompt: &str,
    _attachments: &[ResolvedAttachment],
    selection: &ModelSelection,
    plugin_hints: &[String],
    proxy: &Value,
) -> Result<String, Failed> {
    ensure_first_party_bridge(page, proxy).await?;
    let (model_name, reason) = direct_model(selection);
    let request_id = jsval::env::uuid();

    let mut hints: Vec<Value> = Vec::new();
    if reason {
        hints.push(Value::from("reason"));
    }
    for h in plugin_hints {
        hints.push(Value::from(h.as_str()));
    }

    let bridge_key = stringify(&Value::from(FIRST_PARTY_BRIDGE_KEY));
    let abort_key = stringify(&Value::from(FIRST_PARTY_ABORT_KEY));
    let req_key = stringify(&Value::from(FIRST_PARTY_REQUEST_KEY));
    let req_id = stringify(&Value::from(request_id));
    let prompt_lit = stringify(&Value::from(prompt));
    let hints_lit = stringify(&Value::Array(hints));
    let model_lit = stringify(&Value::from(model_name));

    let expr = format!(
        "(async () => {{\
           const root = globalThis;\
           const bridge = root[{bridge_key}];\
           const abortStore = (root[{abort_key}] ??= {{}});\
           const reqStore = (root[{req_key}] ??= {{}});\
           const ctrl = new AbortController();\
           abortStore[{req_id}] = ctrl;\
           try {{\
             const requirements = await bridge.finalizeRequirements(false, 'none');\
             const [proof, turnstile] = await Promise.all([\
               bridge.proofManager.getEnforcementToken(requirements, {{ forceSync: true }}),\
               bridge.turnstileManager.getEnforcementToken(requirements)\
             ]);\
             const headers = bridge.buildSentinelHeaders(requirements, turnstile, proof, null, null, null);\
             const body = {{\
               action: 'next',\
               messages: [{{ id: crypto.randomUUID(), author: {{ role: 'user' }}, create_time: Date.now()/1000, content: {{ content_type: 'text', parts: [{prompt_lit}] }}, metadata: {{ system_hints: {hints_lit}, serialization_metadata: {{ custom_symbol_offsets: [] }} }} }}],\
               parent_message_id: 'client-created-root',\
               model: {model_lit},\
               timezone_offset_min: new Date().getTimezoneOffset(),\
               timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,\
               history_and_training_disabled: true,\
               conversation_mode: {{ kind: 'primary_assistant' }},\
               system_hints: {hints_lit},\
               supports_buffering: true,\
               supported_encodings: ['v1']\
             }};\
             const resp = await bridge.requestClient.safePost('/f/conversation', {{ requestBody: body, additionalHeaders: headers, signal: ctrl.signal, skipJsonTransform: true }});\
             if (!resp.ok) throw new Error('ChatGPT Web conversation failed with status ' + resp.status);\
             return await resp.text();\
           }} finally {{\
             delete abortStore[{req_id}];\
             delete reqStore[{req_id}];\
           }}\
         }})()"
    );

    let result = page.eval(&expr).await?;
    result
        .as_str()
        .map(String::from)
        .ok_or_else(|| Failed(502, "ChatGPT Web in-page turn returned non-string".into()))
}

pub async fn generate_chatgpt_web_image_cdp(
    page: &Page,
    prompt: &str,
    size_hint: &str,
    proxy: &Value,
) -> Result<super::web::Media, Failed> {
    ensure_first_party_bridge(page, proxy).await?;
    let prompt_json = stringify(&Value::from(prompt));
    let size_json = if size_hint.is_empty() {
        "null".to_string()
    } else {
        stringify(&Value::from(size_hint))
    };
    let bridge_key = stringify(&Value::from(FIRST_PARTY_BRIDGE_KEY));

    let expr = format!(
        "(async () => {{\
           const bridge = globalThis[{bridge_key}];\
           const sessionRes = await fetch('/api/auth/session', {{ credentials: 'include' }});\
           if (!sessionRes.ok) throw new Error('ChatGPT Web browser session is unavailable');\
           const session = await sessionRes.json();\
           const accessToken = session.accessToken;\
           if (!accessToken) throw new Error('ChatGPT Web browser session has no access token');\
           const requirements = await bridge.finalizeRequirements(false, 'none');\
           const [proof, turnstile] = await Promise.all([\
             bridge.proofManager.getEnforcementToken(requirements, {{ forceSync: true }}),\
             bridge.turnstileManager.getEnforcementToken(requirements)\
           ]);\
           const sentinel = bridge.buildSentinelHeaders(requirements, turnstile, proof, null, null, null);\
           const authHeaders = {{ ...sentinel, Authorization: 'Bearer ' + accessToken }};\
           const prepRes = await fetch('/backend-api/f/conversation/prepare', {{\
             method: 'POST', credentials: 'include',\
             headers: {{ ...authHeaders, 'Content-Type': 'application/json', Accept: 'application/json' }},\
             body: JSON.stringify({{ action: 'next', parent_message_id: crypto.randomUUID(), model: 'auto', client_prepare_state: 'success', timezone_offset_min: new Date().getTimezoneOffset(), timezone: Intl.DateTimeFormat().resolvedOptions().timeZone, conversation_mode: {{ kind: 'primary_assistant' }}, system_hints: ['picture_v2'], partial_query: {{ id: crypto.randomUUID(), author: {{ role: 'user' }}, content: {{ content_type: 'text', parts: [{prompt_json}] }} }}, supports_buffering: true, supported_encodings: ['v1'], client_contextual_info: {{ app_name: 'chatgpt.com' }} }})\
           }});\
           if (!prepRes.ok) throw new Error('prepare failed with status ' + prepRes.status);\
           const prep = await prepRes.json();\
           const text = {size_json} ? ({prompt_json} + ' (aspect ratio ' + {size_json} + ')') : {prompt_json};\
           const convRes = await fetch('/backend-api/f/conversation', {{\
             method: 'POST', credentials: 'include',\
             headers: {{ ...authHeaders, 'Content-Type': 'application/json', Accept: 'text/event-stream', 'X-Conduit-Token': prep.conduit_token || '', 'X-Oai-Turn-Trace-Id': crypto.randomUUID() }},\
             body: JSON.stringify({{ action: 'next', messages: [{{ id: crypto.randomUUID(), author: {{ role: 'user' }}, create_time: Date.now()/1000, content: {{ content_type: 'text', parts: [text] }}, metadata: {{ system_hints: ['picture_v2'], serialization_metadata: {{ custom_symbol_offsets: [] }} }} }}], parent_message_id: crypto.randomUUID(), model: 'auto', client_prepare_state: 'sent', timezone_offset_min: new Date().getTimezoneOffset(), timezone: Intl.DateTimeFormat().resolvedOptions().timeZone, conversation_mode: {{ kind: 'primary_assistant' }}, enable_message_followups: true, system_hints: ['picture_v2'], supports_buffering: true, supported_encodings: ['v1'], client_contextual_info: {{ app_name: 'chatgpt.com' }}, force_parallel_switch: 'auto' }})\
           }});\
           if (!convRes.ok) throw new Error('conversation failed with status ' + convRes.status);\
           const sse = await convRes.text();\
           const cid = (sse.match(/\"conversation_id\"\\s*:\\s*\"([0-9a-f-]{{36}})\"/) || [])[1] || '';\
           if (!cid) throw new Error('ChatGPT image conversation produced no conversation id');\
           return cid;\
         }})()"
    );

    let cid_val = page.eval(&expr).await?;
    let cid = cid_val.text();
    if cid.is_empty() {
        return Err(Failed(502, "ChatGPT image conversation produced no conversation id".into()));
    }

    let dl_expr = format!(
        "(async () => {{\
           const sessionRes = await fetch('/api/auth/session', {{ credentials: 'include' }});\
           const session = await sessionRes.json();\
           const headers = {{ Authorization: 'Bearer ' + session.accessToken, Accept: 'application/json' }};\
           for (let i = 0; i < 48; i++) {{\
             await new Promise(r => setTimeout(r, 5000));\
             const res = await fetch('/backend-api/conversation/{cid}', {{ credentials: 'include', headers }});\
             if (!res.ok) continue;\
             const text = await res.text();\
             const m = text.match(/file-service:\\/\\/([A-Za-z0-9_-]+)/) || text.match(/\\bfile_00000000[a-f0-9]{{24}}\\b/);\
             if (!m) continue;\
             const fid = m[1] || m[0];\
             const fRes = await fetch('/backend-api/files/' + fid + '/download', {{ credentials: 'include', headers }});\
             if (!fRes.ok) continue;\
             const fJson = await fRes.json();\
             const url = fJson.download_url || fJson.url || '';\
             if (!url) continue;\
             const bin = await fetch(url);\
             if (!bin.ok) continue;\
             const blob = await bin.blob();\
             const buf = new Uint8Array(await blob.arrayBuffer());\
             let s = '';\
             for (let j = 0; j < buf.length; j += 0x8000) s += String.fromCharCode(...buf.subarray(j, j + 0x8000));\
             return {{ b64: btoa(s), mime: blob.type || 'image/png' }};\
           }}\
           throw new Error('ChatGPT image generation timed out');\
         }})()"
    );
    let out = page.eval(&dl_expr).await?;
    let Some(data) = out.at("b64").non_empty().map(str::to_owned) else {
        return Err(Failed(502, "ChatGPT image generation produced no downloadable file".into()));
    };
    let mime = out.at("mime").non_empty().unwrap_or("image/png").to_string();
    Ok(super::web::Media { data, mime, size: (0, 0) })
}
