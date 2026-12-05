use crate::server::LocalServer;
use crate::ssh::{self, Tunnel};
use crate::{ConnectError, Options};
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(crate) fn time(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        chrono::DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()
            .map(|date| date.timestamp_millis())
    })
}

pub(crate) fn iso(value: i64) -> Result<String, String> {
    chrono::DateTime::from_timestamp_millis(value)
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .ok_or_else(|| "Invalid timestamp".into())
}

pub(crate) fn read_private<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.permissions().mode() & 0o777 != 0o600 {
        return Err(io::Error::other(
            "Expected a regular file with permissions 0600",
        ));
    }
    Ok(serde_json::from_reader(file)?)
}

pub(crate) fn save_private(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Descriptor {
    pub label: String,
    pub server_version: String,
    pub environment_id: String,
    pub orchestration_protocol_version: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Credential {
    environment_id: String,
    token: String,
    expires_at: i64,
}

#[derive(Clone)]
pub(crate) struct Auth {
    pub origin: Url,
    pub http: Client,
    pub descriptor: Descriptor,
    pub directory: PathBuf,
    pub local: bool,
    path: PathBuf,
    credential: Credential,
    /// Holds the SSH forward open for as long as anything uses this login.
    _tunnel: Option<Arc<Tunnel>>,
}

pub(crate) fn fail(message: impl Into<String>) -> ConnectError {
    ConnectError::Failed(message.into())
}

pub(crate) fn validate_origin(
    origin: &Url,
    local: bool,
    insecure: bool,
) -> Result<(), ConnectError> {
    let loopback = matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if (local && !loopback)
        || !(origin.scheme() == "https" || origin.scheme() == "http" && (insecure || loopback))
        || origin.host_str().is_none()
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return Err(fail(
            "Use an HTTPS server origin, or allow HTTP explicitly for a remote host",
        ));
    }
    Ok(())
}

pub(crate) fn pair_input(raw: &str) -> Result<(Option<Url>, String), ConnectError> {
    let raw = raw.trim();
    let Ok(mut link) = Url::parse(raw) else {
        return Ok((None, raw.to_owned()));
    };
    if link.scheme().starts_with("t3code") && link.host_str() == Some("pair") {
        let inner = link
            .query_pairs()
            .find(|(k, _)| k == "pairingUrl")
            .map(|(_, v)| v.into_owned())
            .ok_or_else(|| fail("Invalid pairing link"))?;
        link = Url::parse(&inner).map_err(|_| fail("Invalid pairing link"))?;
    }
    let token = link
        .fragment()
        .into_iter()
        .flat_map(|fragment| url::form_urlencoded::parse(fragment.as_bytes()))
        .chain(link.query_pairs())
        .find(|(key, _)| key == "token")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| fail("The pairing link contains no pairing token"))?;
    if !link.username().is_empty() || link.password().is_some() {
        return Err(fail("Invalid pairing link origin"));
    }
    let origin = Url::parse(&link.origin().ascii_serialization())
        .map_err(|_| fail("Invalid pairing link origin"))?;
    Ok((Some(origin), token))
}

async fn exchange(
    http: &Client,
    origin: &Url,
    environment_id: &str,
    token: &str,
) -> Result<Credential, ConnectError> {
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "grant_type",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        )
        .append_pair("subject_token", token)
        .append_pair(
            "subject_token_type",
            "urn:t3:params:oauth:token-type:environment-bootstrap",
        )
        .append_pair(
            "requested_token_type",
            "urn:ietf:params:oauth:token-type:access_token",
        )
        .append_pair("client_label", "e3code")
        .append_pair("client_device_type", "desktop")
        .finish();
    let response = http
        .post(origin.join("/oauth/token").unwrap())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .map_err(|_| fail("Could not exchange the pairing credential"))?;
    if matches!(
        response.status(),
        StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        return Err(ConnectError::PairingRequired);
    }
    let issued: Value = response
        .error_for_status()
        .map_err(|_| fail("Pairing request failed"))?
        .json()
        .await
        .map_err(|_| fail("Invalid pairing response"))?;
    let access = issued["access_token"]
        .as_str()
        .filter(|s| !s.is_empty() && issued["token_type"] == "Bearer")
        .ok_or(ConnectError::PairingRequired)?;
    let lifetime = issued["expires_in"]
        .as_i64()
        .filter(|&n| n > 0)
        .ok_or(ConnectError::PairingRequired)?;
    Ok(Credential {
        token: access.to_owned(),
        environment_id: environment_id.to_owned(),
        expires_at: now().saturating_add(lifetime.saturating_mul(1000)),
    })
}

pub(crate) async fn read_descriptor(
    http: &Client,
    origin: &Url,
) -> Result<Descriptor, ConnectError> {
    http.get(origin.join("/.well-known/t3/environment").unwrap())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| {
            fail(format!(
                "T3 Code did not answer at {}",
                origin.origin().ascii_serialization()
            ))
        })?
        .json()
        .await
        .map_err(|_| fail("Invalid server descriptor"))
}

fn credential_path(directory: &Path, key: &str) -> PathBuf {
    let digest = Sha256::digest(key.as_bytes());
    directory.join(format!("{digest:x}.json"))
}

impl Auth {
    pub async fn prepare(options: &Options, status: impl Fn(&str)) -> Result<Self, ConnectError> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let (link_origin, pair) = options
            .pair
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(pair_input)
            .transpose()?
            .unwrap_or_default();
        let explicit = if let Some(raw) = &options.url {
            let explicit = Url::parse(raw).map_err(|_| fail("Invalid server origin"))?;
            if link_origin.is_some_and(|link| link.origin() != explicit.origin()) {
                return Err(fail("The pairing link belongs to a different server"));
            }
            Some(explicit)
        } else {
            link_origin
        };
        let host = options.ssh.as_deref();
        let local = (explicit.is_none() && host.is_none())
            .then(|| LocalServer::new(options, home.as_deref()))
            .transpose()?;
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15));
        if local.is_some() || host.is_some() {
            builder = builder.no_proxy();
        }
        let http = builder
            .build()
            .map_err(|_| fail("Could not initialize HTTP client"))?;
        let mut tunnel = None;
        let (origin, descriptor) = if let Some(local) = &local {
            local.resolve(&http, status).await?
        } else if let Some(host) = host {
            let (open, origin, descriptor) = ssh::open(host, &http, &status).await?;
            tunnel = Some(Arc::new(open));
            (origin, descriptor)
        } else {
            let origin = explicit.unwrap();
            validate_origin(&origin, false, options.allow_insecure_http)?;
            let descriptor = read_descriptor(&http, &origin).await?;
            (origin, descriptor)
        };
        if descriptor.orchestration_protocol_version != Some(2) {
            return Err(fail(format!(
                "T3 Code {} does not use orchestration protocol 2",
                descriptor.server_version
            )));
        }
        let directory = options
            .directory
            .clone()
            .or_else(|| home.map(|home| home.join(".e3code")))
            .ok_or_else(|| fail("Cannot locate the credential directory"))?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(|_| fail("Could not create credential directory"))?;
        let meta = fs::symlink_metadata(&directory)
            .map_err(|_| fail("Could not read credential directory"))?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(fail("The credential directory must be private (0700)"));
        }

        let is_local = local.is_some();
        let origin_path = credential_path(&directory, &origin.origin().ascii_serialization());
        // The local server may bind a new port after a restart. Its environment ID stays the same.
        let path = if local.is_some() {
            credential_path(&directory, &format!("local:{}", descriptor.environment_id))
        } else if host.is_some() {
            // The forwarded port differs every time.
            credential_path(&directory, &format!("ssh:{}", descriptor.environment_id))
        } else {
            origin_path.clone()
        };
        if pair.is_empty() {
            let mut paths = vec![&path];
            if local.is_some() {
                paths.push(&origin_path);
            }
            for candidate in paths {
                let Ok(saved) = read_private::<Credential>(candidate) else {
                    continue;
                };
                if saved.environment_id != descriptor.environment_id
                    || saved.token.is_empty()
                    || saved.expires_at <= now()
                {
                    continue;
                }
                let mut auth = Self {
                    origin: origin.clone(),
                    http: http.clone(),
                    descriptor: descriptor.clone(),
                    directory: directory.clone(),
                    path: path.clone(),
                    local: is_local,
                    credential: saved,
                    _tunnel: tunnel.clone(),
                };
                match auth.verify().await {
                    Ok(()) => {
                        if candidate != &path {
                            auth.save()?;
                        }
                        return Ok(auth);
                    }
                    Err(ConnectError::PairingRequired) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let pair = if !pair.is_empty() {
            pair
        } else if let Some(local) = local {
            local.pair().await?
        } else if let Some(host) = host {
            ssh::pair(host).await?
        } else {
            return Err(ConnectError::PairingRequired);
        };
        let credential = exchange(&http, &origin, &descriptor.environment_id, &pair).await?;
        let mut auth = Self {
            origin,
            http,
            descriptor,
            directory,
            path,
            local: is_local,
            credential,
            _tunnel: tunnel,
        };
        auth.verify().await?;
        auth.save()?;
        Ok(auth)
    }

    fn save(&self) -> Result<(), ConnectError> {
        save_private(&self.path, &self.credential)
            .map_err(|_| fail("Could not save the pairing credential"))
    }

    async fn verify(&mut self) -> Result<(), ConnectError> {
        let session = self.session().await?;
        if let Some(expiry) = time(&session["expiresAt"]) {
            self.credential.expires_at = expiry;
        }
        Ok(())
    }

    pub fn request(&self, method: Method, url: Url) -> reqwest::RequestBuilder {
        self.http
            .request(method, url)
            .bearer_auth(&self.credential.token)
    }

    pub fn token(&self) -> &str {
        &self.credential.token
    }

    async fn session(&self) -> Result<Value, ConnectError> {
        let response = self
            .request(Method::GET, self.origin.join("/api/auth/session").unwrap())
            .send()
            .await
            .map_err(|_| fail("Could not verify the e3code session"))?;
        if matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(ConnectError::PairingRequired);
        }
        let session: Value = response
            .error_for_status()
            .map_err(|_| fail("Could not verify the e3code session"))?
            .json()
            .await
            .map_err(|_| fail("Invalid session response"))?;
        if session["authenticated"] != true {
            return Err(ConnectError::PairingRequired);
        }
        Ok(session)
    }

    pub fn should_renew(&self) -> bool {
        self.credential.expires_at.saturating_sub(now()) < 86_400_000
    }

    pub async fn renew(&mut self) -> Result<(), ConnectError> {
        let session = self.session().await?;
        let scopes = session
            .get("permissions")
            .or_else(|| session.get("scopes"))
            .and_then(Value::as_array)
            .filter(|scopes| scopes.iter().any(|scope| scope == "access:write"))
            .ok_or(ConnectError::PairingRequired)?;
        let fresh: Value = self
            .request(
                Method::POST,
                self.origin.join("/api/auth/pairing-token").unwrap(),
            )
            .json(&json!({"label":"e3code", "scopes":scopes}))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| fail("Could not renew the e3code credential"))?
            .json()
            .await
            .map_err(|_| fail("Invalid credential renewal response"))?;
        let token = fresh["credential"]
            .as_str()
            .ok_or_else(|| fail("Invalid credential renewal response"))?;
        let next = exchange(
            &self.http,
            &self.origin,
            &self.descriptor.environment_id,
            token,
        )
        .await?;
        save_private(&self.path, &next)
            .map_err(|_| fail("Could not save the renewed credential"))?;
        self.credential = next;
        Ok(())
    }
}
