use crate::config::compiler::compile_snapshot_bytes;
use crate::config::discovery::compile_snapshot_with_discovery;
use crate::config::model_capabilities::{Edit, EditError};
use crate::runtime::state::GatewayRuntime;
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

#[derive(Clone, Debug)]
pub enum RuntimeConfigSource {
    File(PathBuf),
    Url(String),
}

impl RuntimeConfigSource {
    pub fn discover() -> Result<Self, String> {
        let configured_path =
            std::env::var("UNI_API_CONFIG_PATH").unwrap_or_else(|_| "api.yaml".to_owned());
        let path = PathBuf::from(configured_path);
        if path.is_file() {
            return Ok(Self::File(path));
        }
        let configured = std::env::var("CONFIG_URL").unwrap_or_default();
        let trimmed = configured.trim();
        if trimmed.is_empty() {
            return Err(format!(
                "uni-api configuration is unavailable: {} does not exist and CONFIG_URL is unset",
                path.display()
            ));
        }
        if let Some(local) = trimmed.strip_prefix("file://") {
            return Ok(Self::File(PathBuf::from(local)));
        }
        if Path::new(trimmed).is_file() {
            return Ok(Self::File(PathBuf::from(trimmed)));
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Ok(Self::Url(trimmed.to_owned()));
        }
        Err("CONFIG_URL must be an existing path, file:// URL, or HTTP(S) URL".into())
    }

    pub fn poll_interval(&self) -> std::time::Duration {
        match self {
            Self::File(_) => std::time::Duration::from_secs(2),
            Self::Url(_) => std::time::Duration::from_secs(30),
        }
    }

    pub async fn read(&self, client: &reqwest::Client) -> Result<Vec<u8>, String> {
        match self {
            Self::File(path) => tokio::fs::read(path)
                .await
                .map_err(|error| format!("read {}: {error}", path.display())),
            Self::Url(url) => {
                let response = client
                    .get(url)
                    .send()
                    .await
                    .map_err(|error| format!("fetch runtime configuration: {error}"))?;
                if !response.status().is_success() {
                    return Err(format!(
                        "fetch runtime configuration returned HTTP {}",
                        response.status().as_u16()
                    ));
                }
                response
                    .bytes()
                    .await
                    .map(|bytes| bytes.to_vec())
                    .map_err(|error| format!("read runtime configuration response: {error}"))
            }
        }
    }
}

#[derive(Clone)]
pub struct RuntimeConfigPublisher {
    pub(crate) source: RuntimeConfigSource,
    pub(crate) client: reqwest::Client,
    pub(crate) snapshot_path: Arc<PathBuf>,
    pub(crate) database_disabled: bool,
    writer: Arc<tokio::sync::Mutex<String>>,
    pub(crate) discovery_cache: Arc<tokio::sync::Mutex<HashMap<String, Vec<String>>>>,
}

impl RuntimeConfigPublisher {
    pub fn discover(database_disabled: bool) -> Result<Self, String> {
        let source = RuntimeConfigSource::discover()?;
        Self::with_source(source, database_disabled)
    }

    pub(crate) fn local_for_bootstrap(database_disabled: bool) -> Result<Self, String> {
        let path = std::env::var("UNI_API_CONFIG_PATH").unwrap_or_else(|_| "api.yaml".into());
        Self::with_source(RuntimeConfigSource::File(path.into()), database_disabled)
    }

    fn with_source(source: RuntimeConfigSource, database_disabled: bool) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .http1_only()
            .build()
            .map_err(|error| format!("build configuration client: {error}"))?;
        let snapshot_path = std::env::var("RUST_RESPONSES_CONFIG_SNAPSHOT_PATH")
            .unwrap_or_else(|_| "/tmp/uni-api-rust-responses-config-v1.json".into());
        Ok(Self {
            source,
            client,
            snapshot_path: Arc::new(PathBuf::from(snapshot_path)),
            database_disabled,
            writer: Arc::default(),
            discovery_cache: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        })
    }

    pub async fn publish(&self) -> Result<(), String> {
        let mut revision = self.writer.lock().await;
        self.publish_source(&mut revision).await
    }

    async fn publish_source(&self, revision: &mut String) -> Result<(), String> {
        let snapshot = self.compile_source().await?;
        let raw = GatewayRuntime::decode_snapshot(&snapshot)?;
        atomic_write(self.snapshot_path.as_ref(), &snapshot).await?;
        *revision = raw.revision;
        Ok(())
    }

    pub(crate) async fn compile_source(&self) -> Result<Vec<u8>, String> {
        let raw = self.source.read(&self.client).await?;
        self.compile(&raw).await
    }

    async fn compile(&self, raw: &[u8]) -> Result<Vec<u8>, String> {
        compile_snapshot_with_discovery(
            raw,
            self.database_disabled,
            &self.client,
            &self.discovery_cache,
        )
        .await
    }

    pub async fn apply_patch(&self, patch: &Value) -> Result<(), String> {
        let mut revision = self.writer.lock().await;
        let RuntimeConfigSource::File(path) = &self.source else {
            return Err("runtime configuration is read-only when CONFIG_URL is remote".into());
        };
        let raw = tokio::fs::read(path)
            .await
            .map_err(|error| format!("read {} for update: {error}", path.display()))?;
        let yaml: serde_yaml::Value = serde_yaml::from_slice(&raw)
            .map_err(|error| format!("decode configuration for update: {error}"))?;
        let mut config = serde_json::to_value(yaml)
            .map_err(|error| format!("convert configuration for update: {error}"))?;
        patch_document(&mut config, patch)?;
        compile_snapshot_bytes(
            serde_yaml::to_string(&config)
                .map_err(|error| format!("validate configuration update: {error}"))?
                .as_bytes(),
            self.database_disabled,
        )?;
        write_config_file(path, &config).await?;
        self.publish_source(&mut revision).await
    }

    pub async fn add_credits(&self, paid_key: &str, amount: f64) -> Result<f64, String> {
        let mut revision = self.writer.lock().await;
        if !amount.is_finite() || amount <= 0.0 {
            return Err("amount must be positive".into());
        }
        let RuntimeConfigSource::File(path) = &self.source else {
            return Err("runtime configuration is read-only when CONFIG_URL is remote".into());
        };
        let raw = tokio::fs::read(path)
            .await
            .map_err(|error| format!("read {} for credits update: {error}", path.display()))?;
        let yaml: serde_yaml::Value = serde_yaml::from_slice(&raw)
            .map_err(|error| format!("decode configuration for credits update: {error}"))?;
        let mut config = serde_json::to_value(yaml)
            .map_err(|error| format!("convert configuration for credits update: {error}"))?;
        let updated = credit_document(&mut config, paid_key, amount)?;
        write_config_file(path, &config).await?;
        self.publish_source(&mut revision).await?;
        Ok(updated)
    }

    pub(crate) fn capabilities_writable(&self) -> bool {
        matches!(self.source, RuntimeConfigSource::File(_))
    }

    pub(crate) async fn edit_model_capabilities(
        &self,
        runtime: &GatewayRuntime,
        edit: Edit,
    ) -> Result<Value, (StatusCode, &'static str)> {
        let RuntimeConfigSource::File(path) = &self.source else {
            return Err((StatusCode::CONFLICT, "Remote configuration is read-only"));
        };
        let mut revision = self.writer.lock().await;
        let unavailable = (
            StatusCode::SERVICE_UNAVAILABLE,
            "Configuration update not confirmed; refresh before retrying",
        );
        let invalid = (
            StatusCode::BAD_REQUEST,
            "Invalid model capability configuration",
        );
        let path = tokio::fs::canonicalize(path)
            .await
            .map_err(|_| unavailable)?;
        let raw = tokio::fs::read(&path).await.map_err(|_| unavailable)?;
        let yaml: serde_yaml::Value = serde_yaml::from_slice(&raw).map_err(|_| invalid)?;
        let mut config = serde_json::to_value(yaml).map_err(|_| invalid)?;
        let view = edit.apply(&mut config).map_err(|error| match error {
            EditError::Stale => (
                StatusCode::CONFLICT,
                "Model capabilities changed; refresh before retrying",
            ),
            EditError::Invalid => invalid,
        })?;
        let yaml = serde_yaml::to_string(&config).map_err(|_| invalid)?;
        let snapshot = self.compile(yaml.as_bytes()).await.map_err(|_| invalid)?;
        let candidate = GatewayRuntime::decode_snapshot(&snapshot).map_err(|_| invalid)?;
        let mut mode = 0o600;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            mode &= tokio::fs::metadata(&path)
                .await
                .map_err(|_| unavailable)?
                .permissions()
                .mode();
        }
        // Prepare both files first. YAML remains authoritative if publication fails.
        let staged_snapshot = prepare_write(&self.snapshot_path, &snapshot, 0o600)
            .await
            .map_err(|_| unavailable)?;
        atomic_write_with_mode(&path, yaml.as_bytes(), mode)
            .await
            .map_err(|_| unavailable)?;
        staged_snapshot
            .publish(&self.snapshot_path)
            .await
            .map_err(|_| unavailable)?;
        *revision = candidate.revision.clone();
        runtime.install_local_snapshot(candidate).await;
        Ok(view)
    }

    pub fn start_watcher(&self) {
        let publisher = self.clone();
        tokio::spawn(async move {
            loop {
                let mut last_revision = publisher.writer.lock().await;
                let snapshot = publisher.compile_source().await;
                match snapshot {
                    Ok(snapshot) => {
                        let revision = serde_json::from_slice::<Value>(&snapshot)
                            .ok()
                            .and_then(|value| value.get("revision")?.as_str().map(str::to_owned))
                            .unwrap_or_default();
                        if revision != *last_revision {
                            match atomic_write(publisher.snapshot_path.as_ref(), &snapshot).await {
                                Ok(()) => *last_revision = revision,
                                Err(error) => eprintln!(
                                    "{}",
                                    json!({
                                        "event_type": "rust_runtime_config_publish_error",
                                        "error": error,
                                    })
                                ),
                            }
                        }
                    }
                    Err(error) => eprintln!(
                        "{}",
                        json!({
                            "event_type": "rust_runtime_config_reload_error",
                            "error": error,
                        })
                    ),
                }
                drop(last_revision);
                tokio::time::sleep(publisher.source.poll_interval()).await;
            }
        });
    }
}

pub(crate) fn patch_document(config: &mut Value, patch: &Value) -> Result<(), String> {
    let root = config
        .as_object_mut()
        .ok_or("uni-api configuration must be a mapping")?;
    for (key, value) in patch
        .as_object()
        .ok_or("configuration patch must be an object")?
    {
        if matches!(
            key.as_str(),
            "providers" | "api_keys" | "preferences" | "video"
        ) {
            root.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

pub(crate) fn credit_document(
    config: &mut Value,
    paid_key: &str,
    amount: f64,
) -> Result<f64, String> {
    if !amount.is_finite() || amount <= 0.0 {
        return Err("amount must be positive".into());
    }
    let keys = config
        .get_mut("api_keys")
        .and_then(Value::as_array_mut)
        .ok_or("configuration contains no API keys")?;
    let item = keys
        .iter_mut()
        .find(|item| item.get("api").and_then(Value::as_str) == Some(paid_key))
        .and_then(Value::as_object_mut)
        .ok_or("Paid API key not found")?;
    let preferences = item
        .entry("preferences")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("API key preferences must be an object")?;
    let updated = preferences
        .get("credits")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        + amount;
    if !updated.is_finite() {
        return Err("credits out of range".into());
    }
    preferences.insert("credits".into(), json!(updated));
    Ok(updated)
}

pub(crate) async fn write_config_file(path: &Path, config: &Value) -> Result<(), String> {
    let encoded = serde_yaml::to_string(config)
        .map_err(|error| format!("encode updated configuration: {error}"))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temporary = parent.join(format!(
        ".{}.{}.update",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("api.yaml"),
        std::process::id(),
    ));
    tokio::fs::write(&temporary, encoded.as_bytes())
        .await
        .map_err(|error| format!("write temporary configuration: {error}"))?;
    match tokio::fs::rename(&temporary, path).await {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = tokio::fs::remove_file(&temporary).await;
            tokio::fs::write(path, encoded.as_bytes())
                .await
                .map_err(|error| format!("write updated configuration {}: {error}", path.display()))
        }
    }
}

pub(crate) async fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_write_with_mode(path, bytes, 0o600).await
}

async fn atomic_write_with_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    prepare_write(path, bytes, mode).await?.publish(path).await
}

struct StagedFile(PathBuf);

impl StagedFile {
    async fn publish(self, path: &Path) -> Result<(), String> {
        tokio::fs::rename(&self.0, path)
            .await
            .map_err(|error| format!("publish {}: {error}", path.display()))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn prepare_write(path: &Path, bytes: &[u8], mode: u32) -> Result<StagedFile, String> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    tokio::fs::create_dir_all(parent).await.map_err(|error| {
        format!(
            "create configuration directory {}: {error}",
            parent.display()
        )
    })?;
    let temporary = parent.join(format!(
        ".uni-api.{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = tokio::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options
        .open(&temporary)
        .await
        .map_err(|error| format!("create {}: {error}", temporary.display()))?;
    let staged = StagedFile(temporary);
    file.write_all(bytes)
        .await
        .map_err(|error| format!("write {}: {error}", staged.0.display()))?;
    file.flush()
        .await
        .map_err(|error| format!("flush {}: {error}", staged.0.display()))?;
    Ok(staged)
}

#[cfg(test)]
mod tests;
