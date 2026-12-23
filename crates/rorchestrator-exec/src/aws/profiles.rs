//! Profile resolution is limited to profiles selected by the process owner.
//! The SDK's external credential_process feature is intentionally disabled.
use super::{ExecError, Keys, static_keys};
use aws_config::{
    Region, profile::ProfileFileCredentialsProvider, provider_config::ProviderConfig,
};
use aws_credential_types::{Credentials, provider::ProvideCredentials};
use aws_smithy_http_client::{Builder, tls};
use jsval::Js;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime},
};
use tokio::{sync::Mutex, time::timeout};

type Slot = Arc<Mutex<Option<(Instant, Credentials)>>>;
static CACHE: LazyLock<Mutex<HashMap<(String, String), Slot>>> = LazyLock::new(Default::default);

fn permitted(name: &str, allowed: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.trim() == name
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-@+.%: ".contains(&b))
        && allowed.split(',').any(|x| x.trim() == name)
}

async fn load(name: &str, region: &str) -> Result<Credentials, ExecError> {
    let client = Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https();
    let config = ProviderConfig::without_region()
        .with_region(Some(Region::new(region.to_owned())))
        .with_http_client(client);
    let profile = ProfileFileCredentialsProvider::builder()
        .configure(&config)
        .profile_name(name)
        .build();
    // Do not return SDK errors to the dashboard. They may include local
    // filesystem paths, account identifiers or SSO response data.
    timeout(Duration::from_secs(10), profile.provide_credentials())
        .await
        .map_err(|_| ExecError::new("AWS profile resolution timed out"))?
        .map_err(|_| {
            ExecError::new(
                "Cannot resolve AWS profile. Check the profile or renew the SSO session.",
            )
        })
}

pub async fn resolve_keys(
    credentials: &Value,
    region: &str,
    proxy: &Value,
) -> Result<Keys, ExecError> {
    let profile = credentials.at("providerSpecificData").at("profile");
    if !profile.truthy() {
        return static_keys(credentials);
    }
    let name = profile.text();
    let allowed = std::env::var("RORCHESTRATOR_AWS_PROFILES")
        .or_else(|_| std::env::var("AWS_PROFILE"))
        .unwrap_or_default();
    if !permitted(name, &allowed) {
        return Err(ExecError::new(
            "AWS profile not enabled. Set RORCHESTRATOR_AWS_PROFILES on the server.",
        ));
    }
    if proxy.at("vercelRelayUrl").truthy() {
        return Err(ExecError::new(
            "AWS profile requests cannot be sent through a relay",
        ));
    }
    let slot = {
        let mut cache = CACHE.lock().await;
        if cache.len() >= 32 {
            cache.retain(|_, slot| Arc::strong_count(slot) > 1);
        }
        cache
            .entry((name.to_owned(), region.to_owned()))
            .or_default()
            .clone()
    };
    let mut cached = slot.lock().await;
    let cred = match cached.as_ref() {
        Some((until, data)) if *until > Instant::now() => data.clone(),
        _ => {
            let data = load(name, region).await?;
            let ttl = match data.expiry() {
                None => Duration::from_secs(60),
                Some(expires) => expires
                    .duration_since(SystemTime::now())
                    .map_err(|_| ExecError::new("AWS profile credentials expired"))?
                    .saturating_sub(Duration::from_secs(300)),
            };
            *cached = Some((Instant::now() + ttl, data.clone()));
            data
        }
    };
    Ok(Keys {
        access_key_id: cred.access_key_id().to_owned(),
        secret_access_key: cred.secret_access_key().to_owned(),
        session_token: cred.session_token().unwrap_or_default().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_profile_names_only() {
        assert!(permitted("dev 1", "dev 1, dev 2"));
        for name in ["", ".", "prod", "dev", "dev 1\n", "../x", "x/other"] {
            assert!(!permitted(name, "dev 1,dev 2,../x,x/other"));
        }
    }

    #[tokio::test]
    async fn profile_credentials() {
        // Isolate all SDK environment and file reads in a child process.
        if std::env::var_os("NR_AWS_TEST_CHILD").is_none() {
            let folder = std::env::temp_dir().join(format!("nr-aws-{}", std::process::id()));
            std::fs::create_dir(&folder).unwrap();
            let file = folder.join("credentials");
            std::fs::write(&file, "[demo]\naws_access_key_id = ASIAEXAMPLE\naws_secret_access_key = demo-secret\naws_session_token = demo-session\n").unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "aws::profiles::tests::profile_credentials",
                    "--nocapture",
                ])
                .env("NR_AWS_TEST_CHILD", "1")
                .env("RORCHESTRATOR_AWS_PROFILES", "demo,missing")
                .env("AWS_SHARED_CREDENTIALS_FILE", &file)
                .env("AWS_CONFIG_FILE", folder.join("config"))
                .env("AWS_EC2_METADATA_DISABLED", "true")
                .status()
                .unwrap();
            std::fs::remove_file(file).unwrap();
            std::fs::remove_dir(folder).unwrap();
            assert!(status.success());
            return;
        }
        let mut request = json!({"apiKey":"ignored","providerSpecificData":{"profile":"demo","accessKeyId":"unused"}});
        let keys = resolve_keys(&request, "us-east-1", &Value::Null)
            .await
            .unwrap();
        assert_eq!(keys.access_key_id, "ASIAEXAMPLE");
        assert_eq!(keys.secret_access_key, "demo-secret");
        assert_eq!(keys.session_token, "demo-session");
        assert!(
            resolve_keys(
                &request,
                "us-east-1",
                &json!({"vercelRelayUrl":"https://example.org"})
            )
            .await
            .is_err()
        );
        for name in ["missing", "unlisted", "../demo"] {
            request["providerSpecificData"]["profile"] = json!(name);
            assert!(
                resolve_keys(&request, "us-east-1", &Value::Null)
                    .await
                    .is_err()
            );
        }
    }
}
