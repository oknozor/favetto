//! Model pricing from models.dev and local USD cost estimation.
//!
//! ACP agents may report a cumulative cost through `usage_update`, but the
//! shipped `opencode` adapter reports `0` for priced models while the real token
//! counters arrive in the `session/prompt` response. Favetto therefore treats a
//! non-positive agent cost as "unknown" and estimates USD from the token classes
//! and the selected model's published rates.
//!
//! The catalog is cached process-wide so a run does not fetch models.dev per
//! event. A failed refresh keeps the previous catalog; pricing is an enrichment,
//! never a reason to fail a run.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use favetto_core::model::{AgentCost, AgentUsage};
use favetto_providers::{ModelCost, Provider, DEFAULT_CATALOG_URL};

/// How long a fetched catalog is trusted before the next lazy refresh.
const CATALOG_TTL: Duration = Duration::from_secs(60 * 60);

struct CatalogCache {
    providers: Vec<Provider>,
    fetched_at: Option<Instant>,
}

impl CatalogCache {
    fn is_fresh(&self) -> bool {
        self.fetched_at.is_some_and(|at| at.elapsed() < CATALOG_TTL)
    }
}

fn cache() -> &'static parking_lot::RwLock<CatalogCache> {
    static CACHE: OnceLock<parking_lot::RwLock<CatalogCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        parking_lot::RwLock::new(CatalogCache {
            providers: Vec::new(),
            fetched_at: None,
        })
    })
}

fn refresh_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Whether this build/process may fetch models.dev.
///
/// Unit tests are hermetic (they exercise the pure lookup/estimate helpers),
/// and an operator can opt out for offline deployments.
fn network_enabled() -> bool {
    !cfg!(test) && std::env::var_os("FAVETTO_NO_PRICING_NETWORK").is_none()
}

/// Resolve the published pricing for a launch's model selector.
///
/// `selector` is the task/launch `provider/model` (or a bare model id). The
/// catalog is refreshed lazily and a failed fetch keeps the previous one.
pub async fn resolve(selector: Option<&str>) -> Option<ModelCost> {
    let selector = selector?.trim();
    if selector.is_empty() {
        return None;
    }
    refresh_if_stale().await;
    lookup(selector)
}

/// The cached provider catalog, refreshing it lazily.
pub async fn catalog() -> Vec<Provider> {
    refresh_if_stale().await;
    cache().read().providers.clone()
}

/// Look up a selector in the cached catalog without performing I/O.
pub fn lookup(selector: &str) -> Option<ModelCost> {
    lookup_in(&cache().read().providers, selector)
}

/// Look up a selector in an explicit provider list.
///
/// A `provider/model` selector matches the provider id and then the model id. A
/// bare model id is accepted only when every matching provider publishes the same
/// price (or there is a single match); an ambiguous bare id stays unknown rather
/// than guessing.
pub fn lookup_in(providers: &[Provider], selector: &str) -> Option<ModelCost> {
    let selector = selector.trim();
    if selector.is_empty() {
        return None;
    }

    if let Some((provider_id, model_id)) = selector.split_once('/') {
        if let Some(provider) = providers
            .iter()
            .find(|provider| provider.id.eq_ignore_ascii_case(provider_id))
        {
            return provider
                .models
                .iter()
                .find(|model| model.id.eq_ignore_ascii_case(model_id))
                .and_then(|model| model.cost);
        }
        // Some catalogs carry the full selector as the model id.
        if let Some(model) = providers
            .iter()
            .flat_map(|provider| provider.models.iter())
            .find(|model| model.id.eq_ignore_ascii_case(selector))
        {
            return model.cost;
        }
    }

    let mut matches = providers
        .iter()
        .flat_map(|provider| provider.models.iter())
        .filter(|model| model.id.eq_ignore_ascii_case(selector))
        .filter_map(|model| model.cost.as_ref());
    let first = *matches.next()?;
    if matches.all(|cost| *cost == first) {
        Some(first)
    } else {
        None
    }
}

/// Warm the catalog at startup. Returns whether any provider is available.
pub async fn warm() -> bool {
    refresh_if_stale().await;
    !cache().read().providers.is_empty()
}

async fn refresh_if_stale() {
    if cache().read().is_fresh() {
        return;
    }
    if !network_enabled() {
        return;
    }

    let _guard = refresh_lock().lock().await;
    // Another caller may have refreshed while we waited for the lock.
    if cache().read().is_fresh() {
        return;
    }

    let url = std::env::var("OPENCODE_MODELS_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CATALOG_URL.to_string());
    let fetched = async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .ok()?;
        favetto_providers::fetch_all_catalog(&client, &url)
            .await
            .ok()
    }
    .await;

    let mut cache = cache().write();
    match fetched {
        Some(providers) if !providers.is_empty() => {
            cache.providers = providers;
            cache.fetched_at = Some(Instant::now());
        }
        Some(_) => {
            // An empty catalog is as unhelpful as a failure; keep the previous
            // data and retry after the TTL.
            cache.fetched_at = Some(Instant::now());
        }
        None => {
            tracing::warn!(url = %url, "model pricing catalog unavailable; keeping the previous cache");
            // Back off until the next TTL instead of fetching on every launch.
            cache.fetched_at = Some(Instant::now());
        }
    }
}

/// Estimate a USD cost for cumulative token counters from published rates.
///
/// Rates are USD per million tokens. Missing rates count as zero; reasoning falls
/// back to the output rate when the catalog has no separate reasoning price.
/// Returns `None` when the catalog has no usable rates or the computation is not
/// finite, and marks a positive result as estimated so clients do not present it
/// as a billed amount.
pub fn estimate_cost(usage: &AgentUsage, pricing: &ModelCost) -> Option<AgentCost> {
    if !pricing.has_known_rates() {
        return None;
    }
    let rate = |value: Option<f64>| {
        value
            .filter(|rate| rate.is_finite() && *rate >= 0.0)
            .unwrap_or(0.0)
    };
    let reasoning_rate = pricing.reasoning.or(pricing.output);
    let millionths = usage.input_tokens as f64 * rate(pricing.input)
        + usage.output_tokens as f64 * rate(pricing.output)
        + usage.reasoning_tokens as f64 * rate(reasoning_rate)
        + usage.cache_read_tokens as f64 * rate(pricing.cache_read)
        + usage.cache_write_tokens as f64 * rate(pricing.cache_write);
    let amount = millionths / 1_000_000.0;
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    let mut cost = AgentCost::usd(amount);
    cost.estimated = amount > 0.0;
    Some(cost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_providers::Model;

    fn providers() -> Vec<Provider> {
        vec![
            Provider {
                id: "opencode-go".to_string(),
                name: "opencode go".to_string(),
                models: vec![
                    Model {
                        id: "deepseek-v4.1-flash".to_string(),
                        name: "DeepSeek V4.1 Flash".to_string(),
                        cost: Some(ModelCost {
                            input: Some(0.15),
                            output: Some(0.60),
                            reasoning: None,
                            cache_read: Some(0.003),
                            cache_write: None,
                        }),
                    },
                    Model {
                        id: "free-model".to_string(),
                        name: "Free".to_string(),
                        cost: Some(ModelCost {
                            input: Some(0.0),
                            output: Some(0.0),
                            reasoning: None,
                            cache_read: None,
                            cache_write: None,
                        }),
                    },
                    Model {
                        id: "unknown-model".to_string(),
                        name: "Unknown".to_string(),
                        cost: None,
                    },
                ],
            },
            Provider {
                id: "other".to_string(),
                name: "Other".to_string(),
                models: vec![Model {
                    id: "deepseek-v4.1-flash".to_string(),
                    name: "DeepSeek (other)".to_string(),
                    cost: Some(ModelCost {
                        input: Some(0.10),
                        output: Some(0.40),
                        ..Default::default()
                    }),
                }],
            },
        ]
    }

    #[test]
    fn estimates_input_and_output_at_per_million_rates() {
        let pricing = ModelCost {
            input: Some(0.15),
            output: Some(0.60),
            ..Default::default()
        };
        let usage = AgentUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };
        let cost = estimate_cost(&usage, &pricing).unwrap();
        assert!((cost.amount - 0.75).abs() < 1e-9);
        assert!(cost.estimated);
        assert_eq!(cost.display(), "~$0.7500");
    }

    #[test]
    fn estimates_reasoning_with_the_output_rate_as_fallback() {
        let usage = AgentUsage {
            output_tokens: 1_000_000,
            reasoning_tokens: 1_000_000,
            ..Default::default()
        };
        let fallback = ModelCost {
            output: Some(0.60),
            ..Default::default()
        };
        assert!((estimate_cost(&usage, &fallback).unwrap().amount - 1.20).abs() < 1e-9);

        let explicit = ModelCost {
            output: Some(0.60),
            reasoning: Some(2.0),
            ..Default::default()
        };
        assert!((estimate_cost(&usage, &explicit).unwrap().amount - 2.60).abs() < 1e-9);
    }

    #[test]
    fn estimates_cache_read_and_write_rates() {
        let usage = AgentUsage {
            cache_read_tokens: 2_000_000,
            cache_write_tokens: 1_000_000,
            ..Default::default()
        };
        let pricing = ModelCost {
            cache_read: Some(0.003),
            cache_write: Some(0.30),
            ..Default::default()
        };
        assert!((estimate_cost(&usage, &pricing).unwrap().amount - 0.306).abs() < 1e-9);
    }

    #[test]
    fn a_free_model_estimates_an_exact_zero_and_unknown_stays_none() {
        let usage = AgentUsage {
            input_tokens: 1_000_000,
            ..Default::default()
        };
        let free = ModelCost {
            input: Some(0.0),
            output: Some(0.0),
            ..Default::default()
        };
        let cost = estimate_cost(&usage, &free).unwrap();
        assert_eq!(cost.amount, 0.0);
        assert!(!cost.estimated);
        assert_eq!(cost.display(), "$0.0000");

        assert_eq!(estimate_cost(&usage, &ModelCost::default()), None);
    }

    #[test]
    fn negative_and_non_finite_rates_are_ignored() {
        let usage = AgentUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };
        let pricing = ModelCost {
            input: Some(f64::NAN),
            output: Some(-1.0),
            ..Default::default()
        };
        // No usable rate at all: pricing is unknown, not free.
        assert_eq!(estimate_cost(&usage, &pricing), None);

        let partial = ModelCost {
            input: Some(0.5),
            output: Some(f64::NAN),
            ..Default::default()
        };
        let cost = estimate_cost(&usage, &partial).unwrap();
        assert!((cost.amount - 0.5).abs() < 1e-9);
        assert!(cost.estimated);

        let infinite = ModelCost {
            input: Some(f64::INFINITY),
            ..Default::default()
        };
        assert_eq!(estimate_cost(&usage, &infinite), None);
    }

    #[test]
    fn resolves_provider_qualified_and_unambiguous_bare_selectors() {
        let providers = providers();
        assert_eq!(
            lookup_in(&providers, "opencode-go/deepseek-v4.1-flash")
                .unwrap()
                .input,
            Some(0.15)
        );
        assert!(lookup_in(&providers, "opencode-go/free-model")
            .unwrap()
            .is_free());
        assert_eq!(lookup_in(&providers, "opencode-go/unknown-model"), None);
        assert_eq!(lookup_in(&providers, "missing/deepseek-v4.1-flash"), None);
        // The same bare id exists under two providers with different prices.
        assert_eq!(lookup_in(&providers, "deepseek-v4.1-flash"), None);
        assert_eq!(
            lookup_in(&providers, "free-model").unwrap().input,
            Some(0.0)
        );
        assert_eq!(lookup_in(&providers, "  "), None);
    }
}
