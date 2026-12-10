//! Provider/model catalog for the one-shot task wizard.
//!
//! Providers are the ones the operator has authenticated with opencode, read from
//! its credentials file (`~/.local/share/opencode/auth.json`). Each provider's
//! available models come from the models.dev catalog
//! (`https://models.dev/api.json`, overridable with `OPENCODE_MODELS_URL`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Default models.dev catalog endpoint.
pub const DEFAULT_CATALOG_URL: &str = "https://models.dev/api.json";

/// Published pricing for a model, in USD per million tokens.
///
/// models.dev exposes a `cost` object with per-million rates. Every field is
/// optional because providers publish partial pricing (for example input and
/// output only, or no cache rates). A model with no `cost` object has unknown
/// pricing; a model whose published rates are all zero is explicitly free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelCost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    /// Reasoning-rate override. Falls back to the output rate when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

impl ModelCost {
    /// Whether the catalog published at least one usable rate, so a token total
    /// can be priced. Rates that are negative or non-finite are ignored.
    pub fn has_known_rates(&self) -> bool {
        [
            self.input,
            self.output,
            self.reasoning,
            self.cache_read,
            self.cache_write,
        ]
        .into_iter()
        .flatten()
        .any(|rate| rate.is_finite() && rate >= 0.0)
    }

    /// Whether every published rate is zero, i.e. the model is explicitly free.
    pub fn is_free(&self) -> bool {
        self.has_known_rates()
            && [
                self.input,
                self.output,
                self.reasoning,
                self.cache_read,
                self.cache_write,
            ]
            .into_iter()
            .flatten()
            .all(|rate| rate == 0.0)
    }
}

/// A model advertised by a provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    /// Published pricing from models.dev, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<ModelCost>,
}

/// A configured provider and its available models.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub models: Vec<Model>,
}

/// Opencode's credentials file, e.g. `~/.local/share/opencode/auth.json`.
pub fn auth_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("opencode").join("auth.json"))
}

/// Provider ids present in `auth.json` (i.e. configured/authenticated).
pub fn configured_providers() -> anyhow::Result<Vec<String>> {
    let path = auth_path().ok_or_else(|| anyhow::anyhow!("cannot locate the data directory"))?;
    configured_providers_from(&path)
}

/// Provider ids present in a specific `auth.json`.
pub fn configured_providers_from(path: &Path) -> anyhow::Result<Vec<String>> {
    let raw = std::fs::read_to_string(path)?;
    let map: BTreeMap<String, serde_json::Value> = serde_json::from_str(&raw)?;
    Ok(map.into_keys().collect())
}

/// Fetch the catalog and keep only `configured` providers.
pub async fn fetch_catalog(
    client: &reqwest::Client,
    configured: &[String],
    url: &str,
) -> anyhow::Result<Vec<Provider>> {
    let body = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    parse_catalog(&body, configured)
}

/// Fetch the whole catalog, ignoring configured providers.
///
/// Pricing lookup needs every provider: a run's selector names its provider, and
/// the daemon should not require the same credentials file to price a historical
/// run.
pub async fn fetch_all_catalog(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<Vec<Provider>> {
    let body = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    parse_catalog_all(&body)
}

/// Parse a models.dev catalog body, keeping only `configured` providers.
pub fn parse_catalog(body: &str, configured: &[String]) -> anyhow::Result<Vec<Provider>> {
    let all: BTreeMap<String, CatalogProvider> = serde_json::from_str(body)?;

    let mut providers = Vec::new();
    for id in configured {
        let Some(p) = all.get(id) else {
            continue;
        };
        providers.push(catalog_provider(id, p));
    }
    providers.sort_by_key(|p| p.name.to_lowercase());
    Ok(providers)
}

/// Parse every provider in a models.dev catalog body.
pub fn parse_catalog_all(body: &str) -> anyhow::Result<Vec<Provider>> {
    let all: BTreeMap<String, CatalogProvider> = serde_json::from_str(body)?;
    let mut providers: Vec<Provider> = all
        .iter()
        .map(|(id, provider)| catalog_provider(id, provider))
        .collect();
    providers.sort_by_key(|p| p.name.to_lowercase());
    Ok(providers)
}

fn catalog_provider(id: &str, p: &CatalogProvider) -> Provider {
    let mut models: Vec<Model> = p
        .models
        .iter()
        .map(|(mid, m)| Model {
            id: non_empty(&m.id, mid),
            name: non_empty(&m.name, mid),
            cost: m.cost,
        })
        .collect();
    models.sort_by_key(|m| m.name.to_lowercase());
    Provider {
        id: id.to_string(),
        name: non_empty(&p.name, id),
        models,
    }
}

fn non_empty(value: &str, fallback: &str) -> String {
    if value.is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

#[derive(Deserialize)]
struct CatalogProvider {
    #[serde(default)]
    name: String,
    #[serde(default)]
    models: BTreeMap<String, CatalogModel>,
}

#[derive(Deserialize)]
struct CatalogModel {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    /// models.dev publishes rates in USD per million tokens. Missing fields and
    /// a missing `cost` object both decode as absent.
    #[serde(default)]
    cost: Option<ModelCost>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "deepseek": { "name": "DeepSeek", "models": {
            "deepseek-v4-flash": { "id": "deepseek-v4-flash", "name": "DeepSeek V4 Flash",
                "cost": { "input": 0.15, "output": 0.60, "cache_read": 0.003 } },
            "deepseek-v4-pro":   { "id": "deepseek-v4-pro",   "name": "DeepSeek V4 Pro",
                "cost": { "input": 0.5, "output": 1.5, "reasoning": 2.0,
                          "cache_write": 0.1 } }
        }},
        "mistral": { "name": "Mistral", "models": {
            "mistral-large": { "name": "Mistral Large", "cost": { "output": 2.0 } },
            "mistral-free": { "name": "Mistral Free", "cost": { "input": 0, "output": 0 } },
            "mistral-unknown": { "name": "Mistral Unknown" }
        }},
        "unconfigured": { "name": "Nope", "models": {} }
    }"#;

    #[test]
    fn parse_keeps_only_configured_providers() {
        let providers =
            parse_catalog(SAMPLE, &["deepseek".to_string(), "mistral".to_string()]).unwrap();
        assert_eq!(providers.len(), 2);
        // Sorted by display name: DeepSeek, Mistral.
        assert_eq!(providers[0].id, "deepseek");
        assert_eq!(providers[0].name, "DeepSeek");
        assert_eq!(
            providers[0]
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["deepseek-v4-flash", "deepseek-v4-pro"]
        );
        // Missing `id`/`name` fall back to the map key / display name.
        let large = providers[1]
            .models
            .iter()
            .find(|model| model.id == "mistral-large")
            .unwrap();
        assert_eq!(large.name, "Mistral Large");
    }

    #[test]
    fn parse_keeps_models_dev_pricing_and_tolerates_missing_fields() {
        let providers = parse_catalog_all(SAMPLE).unwrap();
        let deepseek = providers.iter().find(|p| p.id == "deepseek").unwrap();
        let flash = deepseek
            .models
            .iter()
            .find(|m| m.id == "deepseek-v4-flash")
            .unwrap();
        assert_eq!(
            flash.cost,
            Some(ModelCost {
                input: Some(0.15),
                output: Some(0.60),
                reasoning: None,
                cache_read: Some(0.003),
                cache_write: None,
            })
        );

        let pro = deepseek
            .models
            .iter()
            .find(|m| m.id == "deepseek-v4-pro")
            .unwrap();
        assert_eq!(pro.cost.unwrap().reasoning, Some(2.0));

        let mistral = providers.iter().find(|p| p.id == "mistral").unwrap();
        // Partial pricing keeps only the published rate.
        let large = mistral
            .models
            .iter()
            .find(|m| m.id == "mistral-large")
            .unwrap();
        assert_eq!(large.cost.unwrap().input, None);
        assert_eq!(large.cost.unwrap().output, Some(2.0));
        // A zero-priced model is explicitly free, not unknown.
        let free = mistral
            .models
            .iter()
            .find(|m| m.id == "mistral-free")
            .unwrap();
        assert!(free.cost.unwrap().is_free());
        // A model without a `cost` object stays unknown.
        let unknown = mistral
            .models
            .iter()
            .find(|m| m.id == "mistral-unknown")
            .unwrap();
        assert_eq!(unknown.cost, None);
    }

    #[test]
    fn configured_providers_reads_auth_json_keys() {
        let dir = std::env::temp_dir().join(format!("favetto-auth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        std::fs::write(
            &path,
            r#"{"deepseek":{"type":"api","key":"x"},"mistral":{"type":"api","key":"y"}}"#,
        )
        .unwrap();
        let mut ids = configured_providers_from(&path).unwrap();
        ids.sort();
        assert_eq!(ids, vec!["deepseek", "mistral"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
