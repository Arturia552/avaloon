use super::{Agent, RoleConfig, codex, runtime};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const TTL: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(15);

/// Selects the lowest-cost reasoning effort identifier from a provider's supported list.
pub(super) fn lowest_effort<'a>(efforts: impl IntoIterator<Item = &'a str>) -> Option<String> {
    fn rank(id: &str) -> Option<u8> {
        match id.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "disabled" => Some(0),
            "minimal" | "min" | "xlow" => Some(1),
            "low" => Some(2),
            "medium" | "med" | "normal" => Some(3),
            "high" => Some(4),
            "xhigh" | "extra_high" | "extra-high" | "very_high" | "very-high" => Some(5),
            "max" | "maximum" => Some(6),
            "ultra" => Some(7),
            _ => None,
        }
    }

    let mut first: Option<&str> = None;
    let mut best: Option<(u8, &str)> = None;
    for raw in efforts {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if first.is_none() {
            first = Some(trimmed);
        }
        if let Some(score) = rank(trimmed)
            && best.is_none_or(|(best_score, _)| score < best_score)
        {
            best = Some((score, trimmed));
        }
    }
    best.map(|(_, id)| id.to_owned())
        .or_else(|| first.map(str::to_owned))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    data: Vec<Model>,
    next_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    #[serde(rename(deserialize = "model"))]
    id: String,
    #[serde(rename(deserialize = "displayName"))]
    label: String,
    #[serde(rename(deserialize = "supportedReasoningEfforts"))]
    efforts: Vec<Effort>,
    #[serde(rename(deserialize = "defaultReasoningEffort"))]
    default_effort: String,
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(skip_serializing)]
    is_default: bool,
    #[serde(skip_serializing)]
    hidden: bool,
}

#[derive(Deserialize, Serialize)]
struct Effort {
    #[serde(rename(deserialize = "reasoningEffort"))]
    id: String,
    #[serde(rename(deserialize = "description"))]
    label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    models: Vec<Model>,
    default_model: Option<String>,
    configured_effort: Option<String>,
}

impl Catalog {
    fn new(mut models: Vec<Model>, config: &Value) -> Result<Self> {
        let mut ids = HashSet::new();
        models.retain(|m| !m.hidden && ids.insert(m.id.clone()));
        ensure!(!models.is_empty(), "Codex 未返回可用模型");
        for model in &mut models {
            ensure!(
                !model.id.trim().is_empty()
                    && model.efforts.iter().all(|e| !e.id.trim().is_empty()),
                "Codex 模型目录格式无效"
            );
            if model.label.trim().is_empty() {
                model.label.clone_from(&model.id);
            }
        }
        let default_model = config["model"]
            .as_str()
            .or_else(|| models.iter().find(|m| m.is_default).map(|m| m.id.as_str()))
            .map(str::to_owned);
        Ok(Self {
            models,
            default_model,
            configured_effort: config["model_reasoning_effort"].as_str().map(str::to_owned),
        })
    }

    fn validate(&self, role: &RoleConfig, images: bool) -> Result<()> {
        let id = role
            .model()
            .or(self.default_model.as_deref())
            .context("Codex 未提供默认模型，请选择模型")?;
        let model = self
            .models
            .iter()
            .find(|m| m.id == id)
            .with_context(|| format!("模型 {id} 已不可用，请重新选择模型"))?;
        if let Some(effort) = role.effort() {
            ensure!(
                model.efforts.iter().any(|e| e.id == effort),
                "模型 {id} 不支持推理强度 {effort}，请重新选择推理强度"
            );
        }
        ensure!(
            !images || model.input_modalities.iter().any(|m| m == "image"),
            "模型 {id} 不支持图片输入，请切换模型或移除图片"
        );
        Ok(())
    }

    fn lowest_effort(&self, model: Option<&str>) -> Option<String> {
        let id = model.or(self.default_model.as_deref())?;
        let entry = self.models.iter().find(|m| m.id == id)?;
        lowest_effort(entry.efforts.iter().map(|e| e.id.as_str()))
    }
}

async fn query(client: &codex::Client, dir: &Path) -> Result<Catalog> {
    let settings = client
        .request(
            "config/read",
            json!({"cwd":dir,"includeLayers":false}),
            TIMEOUT,
        )
        .await?;
    let config = &settings["config"];
    ensure!(config.is_object(), "Codex 配置响应无效");
    let mut params = json!({"includeHidden":false});
    if let Some(provider) = config["model_provider"].as_str() {
        params["modelProvider"] = json!(provider);
    }
    let mut models = Vec::new();
    let mut cursors = HashSet::new();
    loop {
        let result = client
            .request("model/list", params.clone(), TIMEOUT)
            .await?;
        let page: Page = serde_json::from_value(result).context("Codex 模型目录格式无效")?;
        models.extend(page.data);
        let Some(cursor) = page.next_cursor else {
            break;
        };
        ensure!(cursors.insert(cursor.clone()), "Codex 模型目录分页重复");
        params["cursor"] = Value::String(cursor);
    }
    Catalog::new(models, config)
}

type Entry = Arc<Mutex<Option<(Instant, Arc<Catalog>)>>>;

#[derive(Default)]
pub(super) struct Cache {
    servers: Arc<codex::Manager>,
    server_dir: PathBuf,
    entries: std::sync::Mutex<HashMap<codex::Config, Entry>>,
}

impl Cache {
    pub(super) fn new(servers: Arc<codex::Manager>, server_dir: PathBuf) -> Self {
        Self {
            servers,
            server_dir,
            entries: std::sync::Mutex::default(),
        }
    }

    pub(super) fn clear(&self) {
        self.entries
            .lock()
            .expect("model cache lock poisoned")
            .clear();
    }

    async fn get(&self, dir: &Path, refresh: bool) -> Result<Arc<Catalog>> {
        let dir = dir.to_owned();
        let config = tokio::task::spawn_blocking(move || -> Result<codex::Config> {
            let dir = std::path::absolute(&dir)?;
            Ok(codex::Config::new(&dir))
        })
        .await
        .context("初始化 Codex 配置任务异常退出")??;
        self.load(config, refresh).await
    }

    async fn load(&self, mut config: codex::Config, refresh: bool) -> Result<Arc<Catalog>> {
        let requested = Instant::now();
        let entry = {
            let mut entries = self.entries.lock().expect("model cache lock poisoned");
            entries.retain(|_, e| {
                Arc::strong_count(e) > 1
                    || e.try_lock()
                        .is_ok_and(|v| v.as_ref().is_some_and(|(at, _)| at.elapsed() < TTL))
            });
            entries.entry(config.clone()).or_default().clone()
        };
        let mut saved = entry.lock().await;
        if let Some((at, catalog)) = &*saved
            && (!refresh || *at >= requested)
            && at.elapsed() < TTL
        {
            return Ok(catalog.clone());
        }
        // Resolve the project via config/read without keeping a server per worktree.
        let dir = std::mem::replace(&mut config.cwd, self.server_dir.clone());
        let client = self.servers.connect(config).await?;
        let catalog = Arc::new(
            tokio::time::timeout(TIMEOUT, query(&client, &dir))
                .await
                .context("查询 Codex 模型目录超时")??,
        );
        *saved = Some((Instant::now(), catalog.clone()));
        Ok(catalog)
    }
}

impl Agent {
    pub(crate) fn clear_codex_models_cache(&self) {
        self.models.clear();
    }

    pub(crate) async fn codex_options_async(&self, dir: &Path, refresh: bool) -> Result<Value> {
        let catalog = self.models.get(dir, refresh).await?;
        Ok(serde_json::to_value(catalog.as_ref())?)
    }

    pub(crate) fn codex_options(&self, dir: &Path, refresh: bool) -> Result<Value> {
        runtime()?.block_on(self.codex_options_async(dir, refresh))
    }

    pub(super) async fn validate_codex(
        &self,
        dir: &Path,
        role: &RoleConfig,
        images: bool,
    ) -> Result<()> {
        if role.model().is_none() && role.effort().is_none() && !images {
            return Ok(());
        }
        #[cfg(test)]
        if let Some(data) = &self.mock_models {
            return Catalog::new(serde_json::from_value(data.clone())?, &Value::Null)?
                .validate(role, images);
        }
        self.models.get(dir, false).await?.validate(role, images)
    }

    pub(super) async fn codex_lowest_effort_async(
        &self,
        dir: &Path,
        model: Option<&str>,
    ) -> Result<Option<String>> {
        let model = model
            .map(str::trim)
            .filter(|&m| !m.is_empty() && m != "default");
        #[cfg(test)]
        if let Some(data) = &self.mock_models {
            let catalog = Catalog::new(serde_json::from_value(data.clone())?, &Value::Null)?;
            return Ok(catalog.lowest_effort(model));
        }
        #[cfg(test)]
        if self.mock.is_some() {
            return Ok(None);
        }
        let catalog = self.models.get(dir, false).await?;
        Ok(catalog.lowest_effort(model))
    }
}
