//! Request dispatch and the connection lifecycle shared by both transports.
//!
//! `serve_connection` is transport-agnostic: it takes a `Stream` of incoming frames
//! and a `Sink` for outgoing frames. The Unix-socket and WebSocket transports are
//! just different ways of producing those two halves, which is why local attach is
//! merely a special case of remote attach.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::{Query, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response as AxumResponse};
use base64::Engine as _;
use favetto_core::Timestamp;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use favetto_core::model::{
    AgentCatalogEntry, AgentSessionHistoryEntry, AgentSessionInfo, AgentSessionState, EventKind,
    Failure, FailureKind, ProviderSessionsResult, Task, TaskStatus,
};
use favetto_core::rpc::messages::*;
use favetto_core::rpc::{method, push, Frame, Notification, Request, Response, RpcError};
use favetto_core::wire::WireError;
use favetto_core::workflow::{
    WorkflowCancelResult, WorkflowCreateResult, WorkflowInspect, WorkflowNodeRef, WorkflowState,
    WorkflowTaskView,
};

use crate::agents::{AgentEvent, AttachedAgent};
use crate::db;
use crate::event_bus::{OnLag, ServerPush};
use crate::state::State;
use crate::tasks::needs_parts;

/// Per-connection set of attached agent sessions. Used to scope screen frames to
/// interested clients.
type Attached = Arc<Mutex<HashSet<String>>>;

/// Boxed, `Send` frame stream/sink handed over by a transport.
pub type BoxIn = Pin<Box<dyn Stream<Item = Result<Frame, WireError>> + Send>>;
pub type BoxOut = Pin<Box<dyn Sink<Frame, Error = WireError> + Send>>;

/// SSE keep-alive interval, chosen to defeat idle proxy timeouts on the
/// streaming client transports.
const SSE_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(15);

/// Replay page size, shared with the WS `events.subscribe` path.
const EVENT_REPLAY_LIMIT: i64 = 500;

/// The connection's live-push task. Restarted by `events.subscribe` so replay and
/// live delivery share [`EventBus::resumable`](crate::event_bus::EventBus::resumable).
type LiveTask = Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>;

/// Spawn the pusher that forwards a resumable bus stream into `out_tx`.
fn spawn_pusher(
    state: &Arc<State>,
    out_tx: mpsc::Sender<Frame>,
    last_event_id: Option<i64>,
    on_lag: OnLag,
) -> tokio::task::JoinHandle<()> {
    let mut rx = state
        .bus
        .resumable(state.db.clone(), last_event_id, EVENT_REPLAY_LIMIT, on_lag);
    tokio::spawn(async move {
        while let Some(push) = rx.recv().await {
            let frame = match push.into_notification() {
                Ok(n) => Frame::Notification(n),
                Err(e) => {
                    tracing::warn!(error = %e, "dropping push: serialization failed");
                    continue;
                }
            };
            if out_tx.send(frame).await.is_err() {
                break;
            }
        }
    })
}

/// Drive one client connection until it closes.
///
/// - A writer task drains `out_rx` into the transport sink.
/// - A pusher task forwards bus broadcasts as `Frame::Notification`s.
/// - The read loop dispatches requests inline and handles `events.subscribe`
///   replay specially (it needs to emit more than one frame per request).
pub async fn serve_connection(state: Arc<State>, mut incoming: BoxIn, mut outgoing: BoxOut) {
    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(256);

    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if outgoing.send(frame).await.is_err() {
                break;
            }
        }
    });

    // The initial pusher is not gated on `events.subscribe`: some wire clients
    // (e.g. the Unix-socket e2e test) consume pushes without ever subscribing.
    // `events.subscribe` restarts it with a cursor so replay and live delivery
    // share `EventBus::resumable`.
    let live_task: LiveTask = Arc::new(Mutex::new(Some(spawn_pusher(
        &state,
        out_tx.clone(),
        None,
        OnLag::Continue,
    ))));

    // Forward agent screen frames to this connection, scoped to the sessions it
    // attached to. This bypasses the event bus (non-durable, high-volume).
    let subscribed: Attached = Arc::new(Mutex::new(HashSet::new()));
    let agent_forwarder = {
        let subscribed = subscribed.clone();
        let mut agent_rx = state.agents.subscribe();
        let agent_tx = out_tx.clone();
        tokio::spawn(async move {
            loop {
                match agent_rx.recv().await {
                    Ok(ev) => {
                        let sid = ev.session_id().to_string();
                        if !subscribed.lock().contains(&sid) {
                            continue;
                        }
                        let (method, params) = match ev {
                            AgentEvent::Exit { code, .. } => (
                                push::AGENT_EXIT,
                                encode(AgentExitPush {
                                    session_id: sid,
                                    code,
                                }),
                            ),
                            AgentEvent::State { live, .. } => (
                                push::AGENT_STATE,
                                encode(AgentStatePush {
                                    session_id: sid,
                                    activity: live.activity,
                                    usage: live.usage,
                                }),
                            ),
                        };
                        let frame = Frame::Notification(Notification {
                            method: method.to_string(),
                            params,
                        });
                        if agent_tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        // Frames are self-contained, so a dropped frame is repaired
                        // by the next one; just note it.
                        tracing::debug!(n, "agent frame lagged; skipped");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    };

    while let Some(res) = incoming.next().await {
        let frame = match res {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!(error = %e, "connection read error");
                break;
            }
        };
        match frame {
            Frame::Request(req) => {
                handle_request(&state, &out_tx, &subscribed, &live_task, req).await;
            }
            Frame::Notification(_) | Frame::Response(_) => {}
        }
    }

    drop(out_tx);
    if let Some(task) = live_task.lock().take() {
        task.abort();
    }
    agent_forwarder.abort();
    let _ = writer.await;
}

/// Route a single request. `events.subscribe` is handled here because it produces
/// an ack plus a variable number of replayed events; agent attach/close need the
/// per-connection subscription set.
async fn handle_request(
    state: &Arc<State>,
    out_tx: &mpsc::Sender<Frame>,
    subscribed: &Attached,
    live_task: &LiveTask,
    req: Request,
) {
    let id = req.id;
    state.metrics.inc_rpc();

    if req.method == method::EVENTS_SUBSCRIBE {
        let _ = out_tx
            .send(Frame::Response(Response::ok(
                id,
                encode(EventsSubscribeResult { subscribed: true }),
            )))
            .await;

        // A malformed object degrades to "no replay" so the subscription still
        // succeeds.
        let p: EventsSubscribeParams = parse_params(&req.method, &req.params).unwrap_or_default();

        // Replace the connection pusher with one that replays from the client's
        // cursor first, then follows live. Replay/live share EventBus::resumable.
        if let Some(previous) = live_task.lock().take() {
            previous.abort();
        }
        *live_task.lock() = Some(spawn_pusher(
            state,
            out_tx.clone(),
            p.last_event_id,
            OnLag::Continue,
        ));
        return;
    }

    // `agents.start` launches an ACP session and returns its current structured
    // state so the client starts in sync.
    if req.method == method::AGENTS_START {
        let resp = respond_to(&req, |params: StartAgentParams| async move {
            let result = start_agent_attached(state, params).await?;
            subscribed.lock().insert(result.session.id.clone());
            Ok(result)
        })
        .await;
        let _ = out_tx.send(Frame::Response(resp)).await;
        return;
    }

    // `tasks.start_oneshot` creates an inline task and opens its interactive
    // session; subscribe this connection so the Agent panel receives its frames.
    if req.method == method::TASKS_START_ONESHOT {
        let resp = respond_to(&req, |params: StartOneshotParams| async move {
            let result = start_oneshot(state, params).await?;
            subscribed.lock().insert(result.session.id.clone());
            Ok(result)
        })
        .await;
        let _ = out_tx.send(Frame::Response(resp)).await;
        return;
    }

    // `agents.attach` subscribes this connection; `agents.close` unsubscribes.
    if req.method == method::AGENTS_ATTACH {
        let resp = respond_to(&req, |p: SessionIdParams| async move {
            let result = attach_agent(state, &p.session_id)?;
            subscribed.lock().insert(result.session.id.clone());
            Ok(result)
        })
        .await;
        let _ = out_tx.send(Frame::Response(resp)).await;
        return;
    }

    // `agents.load` restores a persisted session by its Favetto-local id and
    // subscribes this connection, like `agents.start`. The provider ACP id is
    // never accepted here, and a failed restore is reported instead of opening
    // a fresh session.
    if req.method == method::AGENTS_LOAD {
        let resp = respond_to(&req, |p: AgentLoadParams| async move {
            let result = load_agent_attached(state, &p.session_id).await?;
            subscribed.lock().insert(result.session.id.clone());
            Ok(result)
        })
        .await;
        let _ = out_tx.send(Frame::Response(resp)).await;
        return;
    }

    // `agents.provider_resume` restores a provider-owned session by its ACP id,
    // imports it into a Favetto-local record, and subscribes this connection.
    // The local id in the result is the only routing key for follow-up calls.
    if req.method == method::AGENTS_PROVIDER_RESUME {
        let resp = respond_to(&req, |p: ProviderResumeParams| async move {
            let result = resume_provider_attached(state, p).await?;
            subscribed.lock().insert(result.session.id.clone());
            Ok(result)
        })
        .await;
        let _ = out_tx.send(Frame::Response(resp)).await;
        return;
    }

    if req.method == method::AGENTS_CLOSE {
        let resp = respond_to(&req, |p: SessionIdParams| async move {
            subscribed.lock().remove(&p.session_id);
            close_agent(state, &p.session_id).await
        })
        .await;
        let _ = out_tx.send(Frame::Response(resp)).await;
        return;
    }

    let resp = dispatch(state, req).await;
    let _ = out_tx.send(Frame::Response(resp)).await;
}

/// Parse a request's typed params and turn a typed handler result into a
/// response, mapping malformed params and handler errors onto [`RpcError`].
///
/// This is the shared shape behind every connection-scoped handler: the
/// transport-specific part (subscribing the connection) stays in
/// [`handle_request`], while the stateful work lives in the helpers below and is
/// also reachable through [`dispatch_method`] (HTTP `POST /rpc`).
async fn respond_to<P, R, F, Fut>(req: &Request, handler: F) -> Response
where
    P: DeserializeOwned,
    R: serde::Serialize,
    F: FnOnce(P) -> Fut,
    Fut: std::future::Future<Output = Result<R, RpcError>>,
{
    let id = req.id;
    match parse_params::<P>(&req.method, &req.params) {
        Ok(params) => match handler(params).await {
            Ok(result) => Response::ok(id, encode(result)),
            Err(error) => Response::error(id, error),
        },
        Err(error) => Response::error(id, error),
    }
}

/// Encode an attached session snapshot for the wire.
fn attach_result(agent: AttachedAgent) -> AgentAttachResult {
    AgentAttachResult {
        session: agent.session,
        data: base64::engine::general_purpose::STANDARD.encode(&agent.data),
        seq: agent.seq,
        plan: agent.plan,
        commands: agent.commands,
    }
}

/// `agents.start`: spawn (or reattach/restore) and snapshot in one step.
async fn start_agent_attached(
    state: &Arc<State>,
    params: StartAgentParams,
) -> Result<AgentAttachResult, RpcError> {
    let session = start_agent(state, params)
        .await
        .map_err(|e| RpcError::InvalidParams(e.to_string()))?;
    attach_agent(state, &session.id)
}

/// `agents.attach`: snapshot an existing session for a client.
fn attach_agent(state: &Arc<State>, session_id: &str) -> Result<AgentAttachResult, RpcError> {
    state
        .agents
        .attach(session_id)
        .map(attach_result)
        .map_err(|e| RpcError::Internal(e.to_string()))
}

/// `agents.load`: restore a persisted session by its Favetto-local id and
/// snapshot it. A failed restore is reported; it never falls back to a fresh
/// session.
async fn load_agent_attached(
    state: &Arc<State>,
    local_id: &str,
) -> Result<AgentAttachResult, RpcError> {
    let session = load_agent(state, local_id, None)
        .await
        .map_err(|e| RpcError::InvalidParams(e.to_string()))?;
    attach_agent(state, &session.id)
}

/// `agents.provider_resume`: import a provider-owned session and snapshot it.
async fn resume_provider_attached(
    state: &Arc<State>,
    params: ProviderResumeParams,
) -> Result<AgentAttachResult, RpcError> {
    let session = resume_provider_session(state, params)
        .await
        .map_err(|e| RpcError::InvalidParams(e.to_string()))?;
    attach_agent(state, &session.id)
}

/// `agents.close`: terminate a session and report its local id.
async fn close_agent(state: &Arc<State>, session_id: &str) -> Result<AgentCloseResult, RpcError> {
    state
        .agents
        .close(session_id)
        .await
        .map(|()| AgentCloseResult {
            closed: session_id.to_string(),
        })
        .map_err(|e| RpcError::Internal(e.to_string()))
}

/// `tasks.start_oneshot`: create the inline task and open its session.
async fn start_oneshot(
    state: &Arc<State>,
    params: StartOneshotParams,
) -> Result<StartOneshotResult, RpcError> {
    start_oneshot_task(state, params)
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))
}

/// `GET /events` query string. `Last-Event-ID` is the canonical SSE resume
/// channel; `?last_event_id=` is the fallback for clients that cannot set it.
#[derive(Debug, Default, serde::Deserialize)]
pub struct EventsQuery {
    #[serde(default)]
    pub last_event_id: Option<i64>,
}

/// `GET /events`: bearer-authenticated Server-Sent Events. Replays persisted
/// events after the cursor, then streams live pushes until the bus lags.
pub async fn events_handler(
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> AxumResponse {
    if !bearer_authorized_with_oauth(&headers, &state).await {
        return (StatusCode::UNAUTHORIZED, "missing or invalid bearer token").into_response();
    }
    let cursor = last_event_id(&headers).or(query.last_event_id);
    let rx = state
        .bus
        .resumable(state.db.clone(), cursor, EVENT_REPLAY_LIMIT, OnLag::End);
    sse_response(rx, SSE_HEARTBEAT)
}

/// Build the SSE response for a resumable push receiver. `heartbeat` is a
/// parameter so tests can drive it at milliseconds instead of 15 s.
fn sse_response(rx: mpsc::Receiver<ServerPush>, heartbeat: std::time::Duration) -> AxumResponse {
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|push| (push, rx))
    })
    .map(|push| Ok::<_, std::convert::Infallible>(sse_event(push)));
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(heartbeat).text("keep-alive"))
        .into_response();
    response.headers_mut().insert(
        "x-accel-buffering",
        axum::http::HeaderValue::from_static("no"),
    );
    response
}

/// One SSE frame. The JSON payload is produced by `ServerPush::into_notification`
/// (the same conversion the WS path uses) so the two transports cannot drift;
/// `id:` is added only for durable events.
fn sse_event(push: ServerPush) -> Event {
    let id = push.event_id();
    let event = match push.into_notification() {
        Ok(n) => Event::default().event(n.method).data(n.params.to_string()),
        Err(e) => {
            tracing::warn!(error = %e, "dropping push: serialization failed");
            Event::default().comment("dropped unencodable push")
        }
    };
    match id {
        Some(id) => event.id(id.to_string()),
        None => event,
    }
}

/// Parse `Last-Event-ID`; a malformed value is ignored (treated as absent).
fn last_event_id(headers: &HeaderMap) -> Option<i64> {
    headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
}

/// Async version of bearer authorization that also validates OAuth/OIDC ID tokens.
/// Returns true when the bearer token is either the static token or a valid OIDC ID token.
pub async fn bearer_authorized_with_oauth(headers: &HeaderMap, state: &State) -> bool {
    let Some(token_str) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };

    crate::oauth::validate_bearer_token(state, token_str).await
}

/// Deserialize request `params` into a typed struct, surfacing serde's message as
/// an `anyhow` error for the helper functions below.
fn parse_value<T: DeserializeOwned>(params: &serde_json::Value) -> anyhow::Result<T> {
    Ok(serde_json::from_value(params.clone())?)
}

/// Deserialize request `params` into the typed struct for `method`.
///
/// A malformed object is an [`RpcError::InvalidParams`] with a stable message.
fn parse_params<T: DeserializeOwned>(
    method: &str,
    params: &serde_json::Value,
) -> Result<T, RpcError> {
    parse_value(params)
        .map_err(|err| RpcError::InvalidParams(format!("invalid params for {method}: {err}")))
}

/// Execute a request and build its response.
pub async fn dispatch(state: &Arc<State>, req: Request) -> Response {
    let id = req.id;
    match dispatch_method(state, &req).await {
        Ok(value) => Response::ok(id, value),
        Err(error) => Response::error(id, error),
    }
}

/// Serialize a typed result into the `Value` envelope, mapping a serialization
/// failure to an internal error.
fn to_value<T: serde::Serialize>(value: T) -> Result<serde_json::Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::Internal(e.to_string()))
}

/// Serialize a value that cannot fail. Used by the handlers that build a frame
/// outside [`dispatch_method`] (subscribe ack, agent attach, one-shot start).
fn encode<T: serde::Serialize>(value: T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// Map the provider catalog's type into the wire type owned by `favetto-core`.
fn provider_info(provider: &favetto_providers::Provider) -> ProviderInfo {
    ProviderInfo {
        id: provider.id.clone(),
        name: provider.name.clone(),
        models: provider
            .models
            .iter()
            .map(|model| ProviderModelInfo {
                id: model.id.clone(),
                name: model.name.clone(),
            })
            .collect(),
    }
}

/// Providers and models for the requested (or default) agent, cached per agent
/// for the daemon's lifetime. Returns an empty list for an unknown agent or one
/// without a provider source.
async fn list_providers(
    state: &Arc<State>,
    requested: Option<&str>,
) -> anyhow::Result<Vec<favetto_providers::Provider>> {
    let agent = match requested {
        Some(name) => state.registry.get(name),
        None => state.registry.default_agent(),
    };
    let Some(agent) = agent else {
        return Ok(Vec::new());
    };
    let Some(source) = agent.provider_source() else {
        return Ok(Vec::new());
    };
    let key = agent.descriptor().id.clone();

    {
        let cache = state.providers_cache.lock().await;
        if let Some(providers) = cache.get(&key) {
            return Ok(providers.clone());
        }
    }

    let client = reqwest::Client::new();
    let providers = source.fetch(&client).await?;

    let mut cache = state.providers_cache.lock().await;
    cache.insert(key, providers.clone());
    Ok(providers)
}

/// Top-level sections whose file changes are only picked up at daemon startup.
///
/// `tui` is deliberately absent: the daemon parses but ignores it, and the TUI
/// host reads the same file directly.
const RESTART_SECTIONS: &[&str] = &[
    "agent", "agents", "daemon", "executor", "git", "webhook", "auth", "repos", "mcp",
];

/// Flatten an anyhow error chain into one message per cause, as the wire
/// surfaces it.
fn error_chain(error: &anyhow::Error) -> Vec<String> {
    error.chain().map(|cause| cause.to_string()).collect()
}

/// Read the daemon's config file. A missing file is valid and yields defaults;
/// a failed read is reported alongside an empty raw value.
fn read_config_file(path: &std::path::Path) -> (String, bool, Vec<String>) {
    match std::fs::read_to_string(path) {
        Ok(raw) => (raw, true, Vec::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (String::new(), false, Vec::new())
        }
        Err(error) => (
            String::new(),
            false,
            vec![format!("could not read {}: {error}", path.display())],
        ),
    }
}

/// `FAVETTO_*` environment variables that shadow a config section.
fn env_overrides() -> Vec<ConfigOverride> {
    env_overrides_from(std::env::vars())
}

fn env_overrides_from<I>(vars: I) -> Vec<ConfigOverride>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut overrides = Vec::new();
    for (name, _) in vars {
        let Some(rest) = name.strip_prefix("FAVETTO_") else {
            continue;
        };
        let rest = rest.trim_start_matches('_');
        if rest.is_empty() {
            continue;
        }
        let key = rest.replace("__", ".").to_ascii_lowercase();
        let top = key.split('.').next().unwrap_or_default();
        if !matches!(
            top,
            "agent"
                | "agents"
                | "daemon"
                | "repos"
                | "mcp"
                | "executor"
                | "git"
                | "webhook"
                | "tui"
                | "auth"
        ) {
            continue;
        }
        overrides.push(ConfigOverride {
            key,
            source: "env".to_string(),
        });
    }
    overrides.sort_by(|left, right| left.key.cmp(&right.key));
    overrides.dedup_by(|left, right| left.key == right.key);
    overrides
}

/// Warnings shared by `config.get`, `config.validate` and `config.set`.
fn config_warnings(overrides: &[ConfigOverride]) -> Vec<String> {
    let mut warnings = Vec::new();
    if !overrides.is_empty() {
        warnings.push(
            "FAVETTO_* environment overrides shadow the file; the effective value may differ from \
             the saved value."
                .to_string(),
        );
    }
    warnings.push(
        "[tui] is consumed by the TUI client on its own host; the daemon parses but ignores it."
            .to_string(),
    );
    warnings
}

/// Run the startup preflight that does not need to mutate daemon state.
///
/// This catches drafts that parse but would break startup: an agent registry
/// that cannot be built and git signing settings that cannot resolve their key.
fn config_preflight(state: &State, config: &crate::config::FavettoConfig) -> Vec<String> {
    let mut errors = Vec::new();

    let registry = match crate::agents::AgentRegistry::from_config(config) {
        Ok(registry) => Some(registry),
        Err(error) => {
            errors.extend(error_chain(&error));
            None
        }
    };
    if let (Some(default), Some(registry)) = (config.agent.default.as_deref(), registry.as_ref()) {
        if registry.get(default).is_none() {
            errors.push(format!(
                "[agent].default = \"{default}\" does not name a configured agent"
            ));
        }
    }

    if let Err(error) = crate::git::resolve_env(&config.git, &state.data_dir) {
        errors.push(format!("[git]: {}", error_chain(&error).join(": ")));
    }
    for (name, agent) in &config.agents {
        let mut merged = config.git.clone();
        if let Some(over) = &agent.git {
            merged = crate::git::overlay(&merged, over);
        }
        if let Err(error) = crate::git::resolve_env(&merged, &state.data_dir) {
            errors.push(format!(
                "[agents.{name}.git]: {}",
                error_chain(&error).join(": ")
            ));
        }
    }

    errors
}

/// Top-level sections whose serialized values differ between `before` and
/// `after`, sorted for a stable UI order.
fn config_changed_sections(
    before: &crate::config::FavettoConfig,
    after: &crate::config::FavettoConfig,
) -> Vec<String> {
    let before = serde_json::to_value(before).unwrap_or(serde_json::Value::Null);
    let after = serde_json::to_value(after).unwrap_or(serde_json::Value::Null);
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Vec::new();
    };
    let mut keys: std::collections::BTreeSet<&String> = before.keys().collect();
    keys.extend(after.keys());
    keys.into_iter()
        .filter(|key| before.get(*key) != after.get(*key))
        .cloned()
        .collect()
}

/// Sections that differ from what the running daemon loaded and therefore need
/// a restart to take effect.
fn config_pending_restart(state: &State, config: &crate::config::FavettoConfig) -> Vec<String> {
    config_changed_sections(&state.config, config)
        .into_iter()
        .filter(|section| RESTART_SECTIONS.contains(&section.as_str()))
        .collect()
}

/// The `config.get` implementation.
fn config_get(state: &State) -> ConfigGetResult {
    let path = &state.config_path;
    let (raw, exists, mut parse_errors) = read_config_file(path);
    let revision = crate::config::FavettoConfig::revision(&raw);
    let redacted = crate::config::FavettoConfig::redact(&raw);
    let parsed = if exists {
        crate::config::FavettoConfig::parse_str(&raw)
    } else {
        Ok(crate::config::FavettoConfig::default())
    };
    if let Err(error) = &parsed {
        parse_errors.extend(error_chain(error));
    }

    let overrides = env_overrides();
    let warnings = config_warnings(&overrides);
    let restart_required = match &parsed {
        Ok(config) => config_pending_restart(state, config),
        Err(_) => RESTART_SECTIONS
            .iter()
            .map(|section| (*section).to_string())
            .collect(),
    };
    let effective = crate::config::FavettoConfig::load_from(path)
        .ok()
        .map(|config| config.redacted_json());

    ConfigGetResult {
        path: path.to_string_lossy().into_owned(),
        raw: redacted,
        revision,
        exists,
        parse_errors,
        warnings,
        overrides,
        restart_required,
        effective,
    }
}

/// The `config.validate` implementation: the on-disk file by default, or an
/// inline draft with redacted secrets restored from the file.
fn config_validate(state: &State, params: &ConfigValidateParams) -> ConfigValidateResult {
    let path = state.config_path.clone();
    let overrides = env_overrides();
    let mut warnings = config_warnings(&overrides);

    if let Some(draft) = params.raw.as_deref() {
        let (existing, _, errors) = read_config_file(&path);
        if !errors.is_empty() {
            return ConfigValidateResult {
                valid: false,
                path: path.to_string_lossy().into_owned(),
                errors,
                warnings,
            };
        }
        let restored =
            match crate::config::FavettoConfig::restore_redacted_secrets(draft, &existing) {
                Ok(restored) => restored,
                Err(error) => {
                    return ConfigValidateResult {
                        valid: false,
                        path: path.to_string_lossy().into_owned(),
                        errors: error_chain(&error),
                        warnings,
                    };
                }
            };
        match crate::config::FavettoConfig::parse_str(&restored) {
            Ok(config) => {
                let errors = config_preflight(state, &config);
                ConfigValidateResult {
                    valid: errors.is_empty(),
                    path: path.to_string_lossy().into_owned(),
                    errors,
                    warnings,
                }
            }
            Err(error) => ConfigValidateResult {
                valid: false,
                path: path.to_string_lossy().into_owned(),
                errors: error_chain(&error),
                warnings,
            },
        }
    } else {
        let loaded = crate::config::FavettoConfig::load_from(&path);
        let (valid, errors) = match loaded {
            Ok(config) => {
                let errors = config_preflight(state, &config);
                (errors.is_empty(), errors)
            }
            Err(error) => (false, error_chain(&error)),
        };
        if !valid {
            warnings.push(
                "the on-disk config failed to load; the daemon fell back to defaults.".to_string(),
            );
        }
        ConfigValidateResult {
            valid,
            path: path.to_string_lossy().into_owned(),
            errors,
            warnings,
        }
    }
}

/// The `config.set` implementation.
fn config_set(state: &State, params: ConfigSetParams) -> ConfigSetResult {
    let path = state.config_path.clone();
    let (existing, _exists, read_errors) = read_config_file(&path);
    let current_revision = crate::config::FavettoConfig::revision(&existing);
    let overrides = env_overrides();
    let warnings = config_warnings(&overrides);

    let rejected = |errors: Vec<String>, revision: String| ConfigSetResult {
        saved: false,
        path: path.to_string_lossy().into_owned(),
        revision,
        errors,
        warnings: warnings.clone(),
        changed_sections: Vec::new(),
        restart_required: Vec::new(),
        live_sections: Vec::new(),
    };

    if !read_errors.is_empty() {
        return rejected(read_errors, current_revision);
    }
    if let Some(expected) = params.expected_revision.as_deref() {
        if expected != current_revision {
            return rejected(
                vec![
                    "the config changed on disk since it was loaded; reload it before saving"
                        .to_string(),
                ],
                current_revision,
            );
        }
    }

    let restored =
        match crate::config::FavettoConfig::restore_redacted_secrets(&params.raw, &existing) {
            Ok(restored) => restored,
            Err(error) => return rejected(error_chain(&error), current_revision),
        };
    let config = match crate::config::FavettoConfig::parse_str(&restored) {
        Ok(config) => config,
        Err(error) => return rejected(error_chain(&error), current_revision),
    };
    let errors = config_preflight(state, &config);
    if !errors.is_empty() {
        return rejected(errors, current_revision);
    }

    if let Err(error) = crate::config::FavettoConfig::write_atomic(&path, &restored) {
        return rejected(
            vec![format!("could not write {}: {error}", path.display())],
            current_revision,
        );
    }

    let before = if existing.is_empty() {
        crate::config::FavettoConfig::default()
    } else {
        crate::config::FavettoConfig::parse_str(&existing)
            .unwrap_or_else(|_| crate::config::FavettoConfig::default())
    };
    let changed_sections = config_changed_sections(&before, &config);
    let restart_required = config_pending_restart(state, &config);
    let live_sections: Vec<String> = changed_sections
        .iter()
        .filter(|section| !RESTART_SECTIONS.contains(&section.as_str()))
        .cloned()
        .collect();

    let mut warnings = warnings;
    if changed_sections.iter().any(|section| section == "tui") {
        warnings.push(
            "The [tui] change is live for TUI clients reading this file, not for the daemon."
                .to_string(),
        );
    }
    if !restart_required.is_empty() {
        warnings.push(format!(
            "Restart the daemon to apply: {}.",
            restart_required.join(", ")
        ));
    }

    ConfigSetResult {
        saved: true,
        path: path.to_string_lossy().into_owned(),
        revision: crate::config::FavettoConfig::revision(&restored),
        errors: Vec::new(),
        warnings,
        changed_sections,
        restart_required,
        live_sections,
    }
}

/// Resolve a method's typed params and produce its result value.
async fn dispatch_method(state: &Arc<State>, req: &Request) -> Result<serde_json::Value, RpcError> {
    match req.method.as_str() {
        method::PING => to_value(PingResult {
            pong: true,
            cwd: std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }),

        method::CONFIG_VALIDATE => {
            // The no-param form predates typed params; keep tolerating an empty
            // or absent `params` object.
            let p: ConfigValidateParams =
                serde_json::from_value(req.params.clone()).unwrap_or_default();
            to_value(config_validate(state, &p))
        }

        method::CONFIG_GET => to_value(config_get(state)),

        method::CONFIG_SET => {
            let p: ConfigSetParams = parse_params(&req.method, &req.params)?;
            to_value(config_set(state, p))
        }

        method::TASKS_LIST => {
            let p: TasksListParams = parse_params(&req.method, &req.params)?;
            let limit = p.limit.unwrap_or(500).min(2000) as i64;
            match db::list_tasks(&state.db, limit).await {
                Ok(tasks) => to_value(tasks),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::TASKS_GET => {
            let p: TaskIdParams = parse_params(&req.method, &req.params)?;
            match db::get_task(&state.db, p.id).await {
                Ok(Some(task)) => to_value(task),
                Ok(None) => Err(RpcError::InvalidParams("task not found".to_string())),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::TASKS_RUNS => {
            let p: TaskIdParams = parse_params(&req.method, &req.params)?;
            match db::list_task_runs(&state.db, p.id).await {
                Ok(runs) => to_value(runs),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::TASKS_CANCEL => {
            let p: TaskIdParams = parse_params(&req.method, &req.params)?;
            match cancel_task(state, p.id).await {
                Ok(task) => to_value(task),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::TASKS_RETRY => {
            let p: TaskIdParams = parse_params(&req.method, &req.params)?;
            retry_task(state, p.id).await.and_then(to_value)
        }

        method::TASKS_DELETE => {
            let p: TaskIdParams = parse_params(&req.method, &req.params)?;
            delete_task(state, p.id).await.and_then(to_value)
        }

        method::TASKS_START => {
            let p: TasksStartParams = parse_params(&req.method, &req.params)?;
            let input = p.input.unwrap_or(serde_json::Value::Null);
            let interactive = p.interactive.unwrap_or(false);
            let overrides = crate::executor::TaskOverrides::new(p.agent, p.provider, p.model);
            // Agent/model overrides do not apply to action tasks: they never
            // launch an agent, so surface the mismatch instead of silently
            // storing fields that can never take effect.
            let kind = state
                .catalog
                .read()
                .iter()
                .find(|def| def.name == p.name)
                .map(|def| def.kind);
            if kind == Some(crate::tasks::TaskKind::Action) && !overrides.is_empty() {
                return Err(RpcError::InvalidParams(format!(
                    "task '{}' is an action task and does not accept agent, provider, or model overrides",
                    p.name
                )));
            }
            match crate::executor::enqueue_task_with_overrides(
                state,
                p.name,
                input,
                None,
                interactive,
                overrides,
            )
            .await
            {
                Ok(task) => to_value(task),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::TASKS_START_ONESHOT => {
            let p: StartOneshotParams = parse_params(&req.method, &req.params)?;
            start_oneshot(state, p).await.and_then(to_value)
        }

        method::CATALOG_LIST => {
            let catalog = state.catalog.read().clone();
            let list: Vec<CatalogEntry> = catalog
                .iter()
                .map(|d| CatalogEntry {
                    name: d.name.clone(),
                    agent: d.agent.clone(),
                    provider: d.provider.clone(),
                    model: d.model.clone(),
                    cwd: d.cwd.clone(),
                    schedule: d.schedule.clone(),
                    kind: d.kind.as_str().to_string(),
                    needs: d.needs.clone(),
                    mcp: d.mcp.clone(),
                    vars: d.vars.clone(),
                    prompt: d.prompt.clone(),
                    repo: crate::tasks::split_repo(&d.name).map(|(repo, _)| repo.to_string()),
                })
                .collect();
            to_value(list)
        }

        method::CATALOG_GET => {
            let p: CatalogGetParams = parse_params(&req.method, &req.params)?;
            let name = p.name;
            // Repo-qualified names are validated against their bare relative path.
            let valid = match crate::tasks::split_repo(&name) {
                Some((_, rel)) => crate::tasks::validate_task_path(rel),
                None => crate::tasks::validate_task_path(&name),
            };
            if let Err(e) = valid {
                Err(RpcError::InvalidParams(e.to_string()))
            } else {
                let path = crate::repos::task_file_path(state, &name);
                let markdown = path
                    .and_then(|path| std::fs::read_to_string(&path).ok())
                    .or_else(|| {
                        state
                            .catalog
                            .read()
                            .iter()
                            .find(|d| d.name == name)
                            .map(crate::tasks::to_markdown)
                    });
                match markdown {
                    Some(markdown) => to_value(CatalogGetResult { markdown }),
                    None => Err(RpcError::InvalidParams(format!("unknown task '{name}'"))),
                }
            }
        }

        method::CATALOG_ADD => {
            let p: CatalogAddParams = parse_params(&req.method, &req.params)?;
            match add_catalog_task(state, p).await {
                Ok(def) => to_value(CatalogAddResult {
                    name: def.name,
                    agent: def.agent,
                    provider: def.provider,
                    model: def.model,
                    cwd: def.cwd,
                    schedule: def.schedule,
                    needs: def.needs,
                    vars: def.vars,
                }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::CATALOG_UPDATE => {
            let p: CatalogUpdateParams = parse_params(&req.method, &req.params)?;
            match update_catalog_task(state, p).await {
                Ok(()) => to_value(CatalogUpdateResult { updated: true }),
                Err(e) => Err(RpcError::InvalidParams(e.to_string())),
            }
        }

        method::WORKFLOW_GET => {
            let catalog = state.catalog.read().clone();
            to_value(WorkflowGetResult {
                dot: crate::workflow::build_dot(&catalog),
                path: crate::workflow::dot_path(&state.data_dir)
                    .to_string_lossy()
                    .into_owned(),
                graph: crate::workflow::build_graph(&catalog),
            })
        }

        method::WORKFLOW_INSPECT => {
            let p: WorkflowInspectParams = parse_params(&req.method, &req.params)?;
            inspect_workflow(state, p.root_id).await.and_then(to_value)
        }

        method::WORKFLOW_CREATE => {
            let p: WorkflowCreateParams = parse_params(&req.method, &req.params)?;
            create_workflow(state, p).await.and_then(to_value)
        }

        method::WORKFLOW_SPAWN => {
            let p: WorkflowSpawnParams = parse_params(&req.method, &req.params)?;
            spawn_workflow(state, p).await.and_then(to_value)
        }

        method::WORKFLOW_CANCEL => {
            let p: WorkflowInspectParams = parse_params(&req.method, &req.params)?;
            cancel_workflow(state, p.root_id).await.and_then(to_value)
        }

        method::WORKFLOW_RETRY => {
            let p: WorkflowRetryParams = parse_params(&req.method, &req.params)?;
            retry_task(state, p.task_id).await.and_then(to_value)
        }

        method::EVENTS_TAIL => {
            let p: EventsTailParams = parse_params(&req.method, &req.params)?;
            let limit = p.limit.unwrap_or(50).min(1000) as i64;
            match db::tail_events(&state.db, limit).await {
                Ok(events) => to_value(events),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        // A one-shot HTTP request cannot stream replayed events, so it only
        // acknowledges the subscription; durable replay stays on `GET /events`
        // and the WebSocket `events.subscribe` handler. Malformed params degrade
        // to "no replay", like the connection-scoped handler.
        method::EVENTS_SUBSCRIBE => {
            let _: EventsSubscribeParams =
                parse_params(&req.method, &req.params).unwrap_or_default();
            to_value(EventsSubscribeResult { subscribed: true })
        }

        method::TASKS_EVENTS => {
            let p: TasksEventsParams = parse_params(&req.method, &req.params)?;
            let limit = p.limit.unwrap_or(500).min(2000) as usize;
            let feed = state
                .agents
                .events_for_task(&p.id.to_string(), p.after.unwrap_or(0), limit)
                .await;
            to_value(TasksEventsResult {
                session_id: feed.session_id,
                events: feed.events,
                next_cursor: feed.next_cursor,
                plan: feed.plan,
                commands: feed.commands,
            })
        }

        method::TASKS_SESSION => {
            let p: TaskIdParams = parse_params(&req.method, &req.params)?;
            match task_session(state, p.id).await {
                Ok(session) => to_value(TasksSessionResult { session }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_HISTORY => {
            let p: AgentsHistoryParams = parse_params(&req.method, &req.params)?;
            let limit = p.limit.unwrap_or(50).min(500) as i64;
            match list_agent_history(state, limit).await {
                Ok(history) => to_value(history),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_PROVIDER_SESSIONS => {
            let p: ProviderSessionsParams = parse_params(&req.method, &req.params)?;
            match provider_sessions(state, p).await {
                Ok(results) => to_value(results),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_PROVIDER_DELETE => {
            let p: ProviderDeleteParams = parse_params(&req.method, &req.params)?;
            match delete_provider_session(state, p).await {
                Ok(()) => to_value(ProviderDeleteResult { deleted: true }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        // Connection-scoped over the socket/WebSocket transports (where
        // `handle_request` subscribes the connection), but stateless for HTTP
        // `POST /rpc` clients, which attach through these same helpers.
        method::AGENTS_START => {
            let p: StartAgentParams = parse_params(&req.method, &req.params)?;
            start_agent_attached(state, p).await.and_then(to_value)
        }

        method::AGENTS_ATTACH => {
            let p: SessionIdParams = parse_params(&req.method, &req.params)?;
            attach_agent(state, &p.session_id).and_then(to_value)
        }

        method::AGENTS_LOAD => {
            let p: AgentLoadParams = parse_params(&req.method, &req.params)?;
            load_agent_attached(state, &p.session_id)
                .await
                .and_then(to_value)
        }

        method::AGENTS_PROVIDER_RESUME => {
            let p: ProviderResumeParams = parse_params(&req.method, &req.params)?;
            resume_provider_attached(state, p).await.and_then(to_value)
        }

        method::AGENTS_CLOSE => {
            let p: SessionIdParams = parse_params(&req.method, &req.params)?;
            close_agent(state, &p.session_id).await.and_then(to_value)
        }

        method::AGENTS_EVENTS => {
            let p: AgentsEventsParams = parse_params(&req.method, &req.params)?;
            let limit = p.limit.unwrap_or(500).min(2000) as usize;
            let feed = state
                .agents
                .events_for_session(&p.session_id, p.after.unwrap_or(0), limit)
                .await;
            to_value(AgentsEventsResult {
                session_id: feed.session_id,
                events: feed.events,
                next_cursor: feed.next_cursor,
                plan: feed.plan,
                commands: feed.commands,
            })
        }

        method::AGENTS_LIST => {
            let sessions = state.agents.sessions();
            let default = state
                .registry
                .default_agent()
                .map(|agent| agent.descriptor().id.clone());
            let mut entries: Vec<AgentCatalogEntry> = state
                .registry
                .descriptors()
                .iter()
                .map(|d| AgentCatalogEntry {
                    name: d.id.clone(),
                    display_name: d.name.clone(),
                    command: d.command.clone(),
                    default: default.as_deref() == Some(d.id.as_str()),
                    available: d.available,
                    capabilities: d.capabilities,
                    sessions: sessions
                        .iter()
                        .filter(|s| s.agent == d.id)
                        .cloned()
                        .collect(),
                })
                .collect();
            // Surface sessions whose configured agent was later removed.
            for s in &sessions {
                if !entries.iter().any(|e| e.name == s.agent) {
                    entries.push(AgentCatalogEntry {
                        name: s.agent.clone(),
                        display_name: String::new(),
                        command: String::new(),
                        default: false,
                        available: false,
                        capabilities: Default::default(),
                        sessions: vec![s.clone()],
                    });
                }
            }
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            to_value(entries)
        }

        method::PROVIDERS_LIST => {
            let p: ProvidersListParams = parse_params(&req.method, &req.params)?;
            match list_providers(state, p.agent.as_deref()).await {
                Ok(providers) => to_value(ProvidersListResult {
                    providers: providers.iter().map(provider_info).collect(),
                }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_PROMPT => {
            let p: AgentPromptParams = parse_params(&req.method, &req.params)?;
            match state.agents.prompt(&p.session_id, &p.prompt) {
                Ok(()) => to_value(AgentPromptResult { accepted: true }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_CANCEL => {
            let p: AgentCancelParams = parse_params(&req.method, &req.params)?;
            match state.agents.cancel(&p.session_id) {
                Ok(()) => to_value(AgentCancelResult { cancelled: true }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_REPLY => {
            let p: AgentReplyParams = parse_params(&req.method, &req.params)?;
            match state
                .agents
                .reply(&p.session_id, &p.request_id, p.reply)
                .await
            {
                Ok(()) => to_value(AgentReplyResult { replied: true }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_REPLY_ELICITATION => {
            let p: AgentElicitationReplyParams = parse_params(&req.method, &req.params)?;
            match state
                .agents
                .reply_elicitation(&p.session_id, &p.request_id, p.reply)
                .await
            {
                Ok(()) => to_value(AgentElicitationReplyResult { replied: true }),
                Err(crate::agents::ElicitationReplyError::Invalid(error)) => {
                    Err(RpcError::InvalidParams(error.to_string()))
                }
                Err(error) => Err(RpcError::Internal(error.to_string())),
            }
        }

        method::AGENTS_OPTIONS => {
            let p: AgentOptionsParams = parse_params(&req.method, &req.params)?;
            match state.agents.options(&p.session_id) {
                Ok(options) => to_value(options),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_SET_OPTION => {
            let p: AgentSetOptionParams = parse_params(&req.method, &req.params)?;
            match state
                .agents
                .set_config_option(&p.session_id, &p.option_id, p.value)
                .await
            {
                Ok(options) => to_value(options),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_SET_MODE => {
            let p: AgentSetModeParams = parse_params(&req.method, &req.params)?;
            match state.agents.set_mode(&p.session_id, &p.mode_id).await {
                Ok(options) => to_value(options),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::AGENTS_AUTHENTICATE => {
            let p: AgentAuthenticateParams = parse_params(&req.method, &req.params)?;
            match state.agents.authenticate(&p.session_id, &p.method_id).await {
                Ok(auth) => to_value(AgentAuthenticateResult {
                    authenticated: true,
                    auth,
                }),
                Err(e) => Err(RpcError::InvalidParams(e.to_string())),
            }
        }

        method::AGENTS_LOGOUT => {
            let p: AgentLogoutParams = parse_params(&req.method, &req.params)?;
            match state.agents.logout(&p.session_id).await {
                Ok(()) => to_value(AgentLogoutResult { logged_out: true }),
                Err(e) => Err(RpcError::InvalidParams(e.to_string())),
            }
        }

        method::SCHEDULES_LIST => match db::list_schedules(&state.db).await {
            Ok(mut schedules) => {
                let now = Timestamp::now();
                for schedule in &mut schedules {
                    if schedule.enabled {
                        schedule.next_run = crate::scheduler::next_run_after(&schedule.cron, now);
                    }
                }
                to_value(schedules)
            }
            Err(e) => Err(RpcError::Internal(e.to_string())),
        },

        method::SCHEDULES_UPSERT => {
            let p: ScheduleUpsertParams = parse_params(&req.method, &req.params)?;
            match upsert_schedule(state, p).await {
                Ok(schedule) => to_value(schedule),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::SCHEDULES_DELETE => {
            let p: ScheduleDeleteParams = parse_params(&req.method, &req.params)?;
            match delete_schedule(state, &p.id).await {
                Ok(()) => to_value(SchedulesDeleteResult { deleted: p.id }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::NOTIFICATIONS_LIST => {
            let p: NotificationsListParams = parse_params(&req.method, &req.params)?;
            let limit = p.limit.unwrap_or(50).min(1000) as i64;
            match db::list_notifications(&state.db, limit).await {
                Ok(notifications) => to_value(notifications),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::NOTIFICATIONS_TEST => {
            let p: NotificationTestParams = parse_params(&req.method, &req.params)?;
            let config = p.config.unwrap_or(serde_json::Value::Null);
            let subject = p.subject.as_deref().unwrap_or("test");
            let body = p.body.as_deref().unwrap_or("test notification");
            crate::notify::send(state, &p.channel, &config, subject, body).await;
            to_value(NotificationTestResult { sent: true })
        }

        method::USAGE_STATS => {
            let p: UsageStatsParams = parse_params(&req.method, &req.params)?;
            let period = p.period.unwrap_or_default();
            match db::usage_stats(&state.db, period, Timestamp::now()).await {
                Ok(stats) => to_value(stats),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::REPOS_LIST => to_value(ReposListResult {
            repos: crate::repos::list(state),
            active: state.active_repo.read().clone(),
        }),

        method::REPOS_ADD => {
            let p: ReposAddParams = parse_params(&req.method, &req.params)?;
            match crate::repos::add(state, p).await {
                Ok(repo) => to_value(repo),
                Err(e) => Err(RpcError::InvalidParams(e.to_string())),
            }
        }

        method::REPOS_REMOVE => {
            let p: ReposRemoveParams = parse_params(&req.method, &req.params)?;
            match crate::repos::remove(state, &p.name).await {
                Ok(removed) => to_value(ReposRemoveResult { removed }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::REPOS_ACTIVATE => {
            let p: ReposActivateParams = parse_params(&req.method, &req.params)?;
            match crate::repos::activate(state, p.name).await {
                Ok(()) => to_value(ReposListResult {
                    repos: crate::repos::list(state),
                    active: state.active_repo.read().clone(),
                }),
                Err(e) => Err(RpcError::InvalidParams(e.to_string())),
            }
        }

        method::REPOS_REFRESH => match crate::repos::refresh_from_scan(state).await {
            Ok(_) => to_value(ReposListResult {
                repos: crate::repos::list(state),
                active: state.active_repo.read().clone(),
            }),
            Err(e) => Err(RpcError::Internal(e.to_string())),
        },

        method::REPOS_FILES => {
            let p: ReposFilesParams = parse_params(&req.method, &req.params)?;
            let repo = crate::repo_read::read_repo(state, p.repo.as_deref())?;
            let (files, truncated) =
                crate::repo_read::discover_repo_files_async(&repo, crate::context::FILE_LIMIT)
                    .await?;
            to_value(ReposFilesResult {
                repo: repo.name,
                cwd: repo.cwd.to_string_lossy().into_owned(),
                available: repo.availability.available,
                reason: repo.availability.reason,
                files,
                truncated,
            })
        }

        method::REPOS_READ_FILE => {
            let p: ReposReadFileParams = parse_params(&req.method, &req.params)?;
            let repo = crate::repo_read::read_repo(state, p.repo.as_deref())?;
            crate::repo_read::read_repo_file_async(repo, p.path)
                .await
                .and_then(to_value)
        }

        method::REPOS_DIFF_TARGETS => {
            let p: ReposDiffTargetsParams = parse_params(&req.method, &req.params)?;
            let repo = crate::repo_read::read_repo(state, p.repo.as_deref())?;
            crate::git_diff::targets_async(repo)
                .await
                .and_then(to_value)
        }

        method::REPOS_DIFF => {
            let p: ReposDiffParams = parse_params(&req.method, &req.params)?;
            let repo = crate::repo_read::read_repo(state, p.repo.as_deref())?;
            crate::git_diff::diff_async(repo, p)
                .await
                .and_then(to_value)
        }

        method::REPOS_DIFF_FILE => {
            let p: ReposDiffFileParams = parse_params(&req.method, &req.params)?;
            let repo = crate::repo_read::read_repo(state, p.repo.as_deref())?;
            crate::git_diff::diff_file_async(repo, p)
                .await
                .and_then(to_value)
        }

        method::FILES_LIST => {
            let p: FilesListParams = parse_params(&req.method, &req.params)?;
            let snapshot = session_context(state, &p.session_id).await?;
            to_value(FilesListResult {
                session_id: p.session_id,
                cwd: snapshot.cwd.to_string_lossy().into_owned(),
                files: snapshot.files.clone(),
                truncated: snapshot.files_truncated,
                unavailable_sources: snapshot.unavailable_sources.clone(),
            })
        }

        method::SKILLS_LIST => {
            let p: SkillsListParams = parse_params(&req.method, &req.params)?;
            let snapshot = session_context(state, &p.session_id).await?;
            to_value(SkillsListResult {
                session_id: p.session_id,
                skills: snapshot.skills.clone(),
                unavailable_sources: snapshot.unavailable_sources.clone(),
            })
        }

        method::MCP_LIST => to_value(McpListResult {
            servers: crate::mcp::list(state),
        }),

        method::MCP_GET => {
            let p: McpGetParams = parse_params(&req.method, &req.params)?;
            crate::mcp::get(state, &p.name)
                .map_err(|e| RpcError::InvalidParams(e.to_string()))
                .and_then(to_value)
        }

        method::MCP_ADD => {
            let p: McpAddParams = parse_params(&req.method, &req.params)?;
            crate::mcp::add(state, &p.server, p.approve)
                .await
                .map_err(|e| RpcError::InvalidParams(e.to_string()))
                .and_then(to_value)
        }

        method::MCP_UPDATE => {
            let p: McpUpdateParams = parse_params(&req.method, &req.params)?;
            crate::mcp::update(state, &p.name, &p.server, p.approve)
                .await
                .map_err(|e| RpcError::InvalidParams(e.to_string()))
                .and_then(to_value)
        }

        method::MCP_REMOVE => {
            let p: McpRemoveParams = parse_params(&req.method, &req.params)?;
            match crate::mcp::remove(state, &p.name).await {
                Ok(removed) => to_value(McpRemoveResult { removed }),
                Err(e) => Err(RpcError::Internal(e.to_string())),
            }
        }

        method::MCP_SET_ENABLED => {
            let p: McpSetEnabledParams = parse_params(&req.method, &req.params)?;
            crate::mcp::set_enabled(state, &p.name, p.enabled)
                .await
                .map_err(|e| RpcError::InvalidParams(e.to_string()))
                .and_then(to_value)
        }

        method::MCP_APPROVE => {
            let p: McpApproveParams = parse_params(&req.method, &req.params)?;
            crate::mcp::approve(state, &p.name, p.approved)
                .await
                .map_err(|e| RpcError::InvalidParams(e.to_string()))
                .and_then(to_value)
        }

        method::WORKERS_LIST => {
            let workers = db::list_workers(&state.db)
                .await
                .map_err(|e| RpcError::Internal(e.to_string()))?;
            let infos: Vec<favetto_core::worker::WorkerInfo> =
                workers.into_iter().map(Into::into).collect();
            to_value(serde_json::json!({ "workers": infos }))
        }

        method::WORKERS_DRAIN => {
            let p: WorkersDrainParams = parse_params(&req.method, &req.params)?;
            let worker = db::get_worker_by_name(&state.db, &p.worker)
                .await
                .map_err(|e| RpcError::Internal(e.to_string()))?
                .ok_or_else(|| RpcError::InvalidParams(format!("unknown worker: {}", p.worker)))?;
            db::set_worker_draining(&state.db, worker.id, true)
                .await
                .map_err(|e| RpcError::Internal(e.to_string()))?;
            to_value(serde_json::json!({ "worker_id": worker.id, "draining": true }))
        }

        _ => Err(RpcError::MethodNotFound(format!(
            "unknown method: {}",
            req.method
        ))),
    }
}

/// Build the runtime workflow view for `root_id` from the DB and the catalog's
/// `needs` declarations.
async fn inspect_workflow(state: &State, root_id: Uuid) -> Result<WorkflowInspect, RpcError> {
    let tasks = db::list_root_tasks(&state.db, root_id)
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))?;
    if tasks.is_empty() {
        return Err(RpcError::InvalidParams(
            "workflow root not found".to_string(),
        ));
    }

    // `needs` by task name, copied out so no lock guard is held across await.
    let needs_of: HashMap<String, String> = {
        let catalog = state.catalog.read();
        catalog
            .iter()
            .filter_map(|d| d.needs.as_ref().map(|n| (d.name.clone(), n.clone())))
            .collect()
    };

    // Names with at least one non-terminal instance in this root: the exact set
    // `db::list_active_tasks_in_root` treats as an unmet dependency.
    let active: HashSet<&str> = tasks
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                TaskStatus::Pending | TaskStatus::Running | TaskStatus::AwaitingInput
            )
        })
        .map(|t| t.name.as_str())
        .collect();

    // Runtime per-instance dependencies (from `workflow.create`/`spawn`), keyed
    // by dependent id. A missing predecessor is simply absent from `active_ids`,
    // so it never blocks.
    let active_ids: HashSet<Uuid> = tasks
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                TaskStatus::Pending | TaskStatus::Running | TaskStatus::AwaitingInput
            )
        })
        .map(|t| t.id)
        .collect();
    let mut runtime_deps: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (task_id, depends_on) in db::list_root_dependencies(&state.db, root_id)
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))?
    {
        runtime_deps.entry(task_id).or_default().push(depends_on);
    }

    // `tasks` is non-empty here, and the root id is normally present; fall back
    // to the first task's name instead of indexing so a missing root cannot panic.
    let root_task = tasks
        .iter()
        .find(|t| t.id == root_id)
        .map(|t| t.name.clone())
        .unwrap_or_else(|| tasks.first().map(|t| t.name.clone()).unwrap_or_default());

    let mut views: Vec<WorkflowTaskView> = Vec::with_capacity(tasks.len());
    let mut ready = Vec::new();
    let mut running = Vec::new();
    let mut failed = Vec::new();
    let mut blocked = Vec::new();

    for task in &tasks {
        let catalog_blocked = needs_of
            .get(&task.name)
            .map(|needs| {
                let (source, _) = needs_parts(needs);
                active.contains(source)
            })
            .unwrap_or(false);
        let runtime_blocked = runtime_deps
            .get(&task.id)
            .map(|predecessors| predecessors.iter().any(|p| active_ids.contains(p)))
            .unwrap_or(false);
        let is_blocked = task.status == TaskStatus::Pending && (catalog_blocked || runtime_blocked);

        match task.status {
            TaskStatus::Pending if is_blocked => blocked.push(task.id),
            TaskStatus::Pending => ready.push(task.id),
            TaskStatus::Running | TaskStatus::AwaitingInput => running.push(task.id),
            TaskStatus::Failed => failed.push(task.id),
            TaskStatus::Succeeded | TaskStatus::Cancelled => {}
        }

        views.push(WorkflowTaskView {
            id: task.id,
            name: task.name.clone(),
            status: task.status,
            attempt: task.attempt,
            summary: task.error.clone(),
        });
    }

    let overall = workflow_state(&views);
    Ok(WorkflowInspect {
        root_id,
        root_task,
        state: overall,
        tasks: views,
        ready,
        running,
        failed,
        blocked,
    })
}

/// `workflow.cancel`: cancel every non-terminal task in `root_id`.
///
/// Each task transitioned to `cancelled` has its live agent session terminated
/// and gets a `task.updated` push and a `TaskCancelled` event; already-terminal
/// tasks are left untouched. Because no `TaskFinished` is emitted, the
/// `needs`/join listeners never fire for them, so no follow-on work is scheduled.
/// Single-task `tasks.cancel` uses the same terminal-safe path.
async fn cancel_workflow(state: &State, root_id: Uuid) -> Result<WorkflowCancelResult, RpcError> {
    let tasks = db::list_root_tasks(&state.db, root_id)
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))?;
    if tasks.is_empty() {
        return Err(RpcError::InvalidParams(
            "workflow root not found".to_string(),
        ));
    }

    let mut cancelled = Vec::new();
    for task in &tasks {
        if crate::executor::is_terminal(task.status) {
            continue;
        }
        match db::cancel_active_task(&state.db, task.id).await {
            Ok(true) => {
                cancelled.push(task.id);
                // Stop the run's agent process so it cannot outlive the
                // cancellation; its eventual outcome is rejected by
                // `db::finish_active_task` and never fires `TaskFinished`.
                state.agents.close_by_task(&task.id.to_string()).await;
                // Re-read so the push carries the persisted `cancelled` status.
                if let Ok(Some(fresh)) = db::get_task(&state.db, task.id).await {
                    announce_cancelled(state, &fresh).await;
                }
            }
            Ok(false) => {}
            Err(e) => return Err(RpcError::Internal(e.to_string())),
        }
    }

    Ok(WorkflowCancelResult { root_id, cancelled })
}

/// Validate a `workflow.create` request before any row is inserted: non-empty,
/// unique, catalog-known names, in-request `depends_on` keys, and an acyclic
/// graph.
fn validate_create_dag(state: &State, tasks: &[WorkflowCreateTask]) -> Result<(), RpcError> {
    if tasks.is_empty() {
        return Err(RpcError::InvalidParams(
            "workflow.create requires at least one task".to_string(),
        ));
    }

    let catalog_names: HashSet<String> = {
        let catalog = state.catalog.read();
        catalog.iter().map(|d| d.name.clone()).collect()
    };

    let mut keys: HashSet<&str> = HashSet::new();
    for spec in tasks {
        if spec.key.trim().is_empty() {
            return Err(RpcError::InvalidParams(
                "workflow.create task keys must be non-empty".to_string(),
            ));
        }
        if !keys.insert(spec.key.as_str()) {
            return Err(RpcError::InvalidParams(format!(
                "workflow.create duplicate task key '{}'",
                spec.key
            )));
        }
        if !catalog_names.contains(&spec.name) {
            return Err(RpcError::InvalidParams(format!(
                "unknown task '{}'",
                spec.name
            )));
        }
    }

    // Every dependency must name a key in this request, and the graph must be a
    // DAG. Kahn's algorithm: repeatedly drop nodes with no incoming edges.
    let mut indegree: HashMap<&str, usize> = tasks.iter().map(|s| (s.key.as_str(), 0)).collect();
    let mut edges: HashMap<&str, Vec<&str>> = HashMap::new();
    for spec in tasks {
        for dep in spec.depends_on.as_deref().unwrap_or_default() {
            if !keys.contains(dep.as_str()) {
                return Err(RpcError::InvalidParams(format!(
                    "workflow.create task '{}' depends on unknown key '{dep}'",
                    spec.key
                )));
            }
            edges
                .entry(dep.as_str())
                .or_default()
                .push(spec.key.as_str());
            // Every spec key is seeded above; guard so a future change cannot
            // make a malformed request panic the request loop.
            if let Some(degree) = indegree.get_mut(spec.key.as_str()) {
                *degree += 1;
            }
        }
    }

    let mut ready: Vec<&str> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(key, _)| *key)
        .collect();
    let mut visited = 0usize;
    while let Some(key) = ready.pop() {
        visited += 1;
        if let Some(successors) = edges.get(key) {
            for successor in successors {
                if let Some(degree) = indegree.get_mut(successor) {
                    *degree -= 1;
                    if *degree == 0 {
                        ready.push(successor);
                    }
                }
            }
        }
    }
    if visited != tasks.len() {
        return Err(RpcError::InvalidParams(
            "workflow.create task graph contains a cycle".to_string(),
        ));
    }

    Ok(())
}

/// `workflow.create`: build a validated, idempotent runtime DAG of catalog tasks
/// with per-instance dependencies.
async fn create_workflow(
    state: &Arc<State>,
    params: WorkflowCreateParams,
) -> Result<WorkflowCreateResult, RpcError> {
    let specs = params.tasks.unwrap_or_default();
    validate_create_dag(state, &specs)?;

    if let Some(root_id) = params.root_id {
        if db::get_task(&state.db, root_id)
            .await
            .map_err(|e| RpcError::Internal(e.to_string()))?
            .is_none()
        {
            return Err(RpcError::InvalidParams(format!(
                "workflow root '{root_id}' not found"
            )));
        }
    }

    // Resolve every node's id up front so dependency rows can be written when
    // each task is inserted. A re-submission finds the row by its per-node dedupe
    // key and reuses the canonical id; everything else gets a fresh one.
    let mut ids: HashMap<String, Uuid> = HashMap::new();
    let mut existing: HashSet<Uuid> = HashSet::new();
    for spec in &specs {
        let dedupe_key = format!("workflow:{}:{}", params.idempotency_key, spec.key);
        match db::get_task_by_dedupe_key(&state.db, &dedupe_key)
            .await
            .map_err(|e| RpcError::Internal(e.to_string()))?
        {
            Some(task) => {
                existing.insert(task.id);
                ids.insert(spec.key.clone(), task.id);
            }
            None => {
                ids.insert(spec.key.clone(), Uuid::new_v4());
            }
        }
    }

    // The root is the caller's root, or the first task (which becomes its own
    // root, matching `Task::root_or_self`). `validate_create_dag` guarantees at
    // least one spec, and every spec key resolved into `ids` above; the lookups
    // below are still defended so a future change cannot panic the request loop.
    let root_id = match params.root_id {
        Some(root_id) => root_id,
        None => *ids
            .get(&specs[0].key)
            .ok_or_else(|| RpcError::Internal("workflow.create: task ids unresolved".into()))?,
    };

    for spec in &specs {
        let id = *ids
            .get(&spec.key)
            .ok_or_else(|| RpcError::Internal("workflow.create: task ids unresolved".into()))?;
        let depends_on: Vec<Uuid> = spec
            .depends_on
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|key| {
                ids.get(key).copied().ok_or_else(|| {
                    RpcError::Internal("workflow.create: task ids unresolved".into())
                })
            })
            .collect::<Result<_, _>>()?;
        if existing.contains(&id) {
            // Already inserted by an earlier submission; just make sure its
            // dependency edges are present (idempotent).
            let now = Timestamp::now();
            for predecessor in &depends_on {
                db::insert_dependency(&state.db, id, *predecessor, now)
                    .await
                    .map_err(|e| RpcError::Internal(e.to_string()))?;
            }
            continue;
        }
        let dedupe_key = format!("workflow:{}:{}", params.idempotency_key, spec.key);
        let parent_id = if id == root_id { None } else { Some(root_id) };
        crate::executor::enqueue_dynamic(
            state,
            crate::executor::DynamicNode {
                id,
                name: spec.name.clone(),
                input: spec.input.clone().unwrap_or(serde_json::Value::Null),
                dedupe_key: Some(dedupe_key),
                root_id,
                parent_id,
                depends_on,
            },
        )
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))?;
    }

    let tasks = specs
        .iter()
        .map(|spec| {
            Ok(WorkflowNodeRef {
                key: spec.key.clone(),
                id: *ids.get(&spec.key).ok_or_else(|| {
                    RpcError::Internal("workflow.create: task ids unresolved".into())
                })?,
                name: spec.name.clone(),
            })
        })
        .collect::<Result<Vec<_>, RpcError>>()?;

    Ok(WorkflowCreateResult { root_id, tasks })
}

/// `workflow.spawn`: add one runtime task to an existing root (or as its own
/// root) with per-instance dependencies on existing task ids.
async fn spawn_workflow(state: &Arc<State>, params: WorkflowSpawnParams) -> Result<Task, RpcError> {
    let catalog_names: HashSet<String> = {
        let catalog = state.catalog.read();
        catalog.iter().map(|d| d.name.clone()).collect()
    };
    if !catalog_names.contains(&params.name) {
        return Err(RpcError::InvalidParams(format!(
            "unknown task '{}'",
            params.name
        )));
    }

    if let Some(root_id) = params.root_id {
        if db::get_task(&state.db, root_id)
            .await
            .map_err(|e| RpcError::Internal(e.to_string()))?
            .is_none()
        {
            return Err(RpcError::InvalidParams(format!(
                "workflow root '{root_id}' not found"
            )));
        }
    }

    let depends_on = params.depends_on.unwrap_or_default();
    for predecessor in &depends_on {
        let task = db::get_task(&state.db, *predecessor)
            .await
            .map_err(|e| RpcError::Internal(e.to_string()))?
            .ok_or_else(|| {
                RpcError::InvalidParams(format!("dependency task '{predecessor}' not found"))
            })?;
        if let Some(root_id) = params.root_id {
            if task.root_or_self() != root_id {
                return Err(RpcError::InvalidParams(format!(
                    "dependency task '{predecessor}' does not belong to root '{root_id}'"
                )));
            }
        }
    }

    crate::executor::spawn_dynamic(
        state,
        params.name,
        params.input.unwrap_or(serde_json::Value::Null),
        params.root_id,
        &depends_on,
        params.dedupe_key,
    )
    .await
    .map_err(|e| RpcError::Internal(e.to_string()))
}

/// Derive the root's overall state: still `running` while any task is
/// non-terminal, otherwise the worst terminal outcome.
fn workflow_state(tasks: &[WorkflowTaskView]) -> WorkflowState {
    use TaskStatus::*;
    if tasks
        .iter()
        .any(|t| matches!(t.status, Pending | Running | AwaitingInput))
    {
        WorkflowState::Running
    } else if tasks.iter().any(|t| t.status == Failed) {
        WorkflowState::Failed
    } else if tasks.iter().any(|t| t.status == Cancelled) {
        WorkflowState::Cancelled
    } else {
        WorkflowState::Succeeded
    }
}

/// List Favetto-created ACP sessions for `agents.history`.
///
/// Durable records supply identity and display metadata; the live session map
/// supplies the current process state when one exists. A record is only marked
/// `loadable` when the stored provider ACP id is present, the record did not
/// fail, and its configured agent is still available. The provider id itself is
/// never sent to clients.
async fn list_agent_history(
    state: &Arc<State>,
    limit: i64,
) -> anyhow::Result<Vec<AgentSessionHistoryEntry>> {
    let records = db::list_agent_sessions(&state.db, limit).await?;
    let live = live_sessions(state);
    let mut entries = Vec::with_capacity(records.len());
    for record in records {
        entries.push(agent_history_entry(state, record, &live).await);
    }
    Ok(entries)
}

/// Resolve the Favetto-created session associated with one task.
///
/// A live in-process session wins over a durable record so reopening a running
/// task attaches to it instead of replaying an older attempt. Otherwise the most
/// recently updated durable record is returned (the query already orders by
/// `updated_at`). Only the task id is used, so the lookup is one indexed read.
async fn task_session(
    state: &Arc<State>,
    task_id: Uuid,
) -> anyhow::Result<Option<AgentSessionHistoryEntry>> {
    let records = db::list_agent_sessions_for_task(&state.db, &task_id.to_string(), 100).await?;
    let live = live_sessions(state);
    let preferred = records
        .iter()
        .find(|record| live.contains_key(&record.id))
        .or_else(|| records.first());
    match preferred.cloned() {
        Some(record) => Ok(Some(agent_history_entry(state, record, &live).await)),
        None => Ok(None),
    }
}

/// Snapshot the live sessions keyed by their Favetto-local id.
fn live_sessions(state: &Arc<State>) -> HashMap<String, AgentSessionInfo> {
    state
        .agents
        .sessions()
        .into_iter()
        .map(|session| (session.id.clone(), session))
        .collect()
}

/// Resolve one session's frozen checkout and build/cache its composer context.
///
/// The client only ever supplies the Favetto-local session id; the cwd comes
/// from the durable record so a remote client never reads a path of its own.
async fn session_context(
    state: &Arc<State>,
    session_id: &str,
) -> Result<Arc<crate::context::ContextSnapshot>, RpcError> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err(RpcError::InvalidParams(
            "session_id must not be empty".to_string(),
        ));
    }
    if let Some(snapshot) = state.context.get(session_id) {
        return Ok(snapshot);
    }

    let record = db::get_agent_session(&state.db, session_id)
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))?
        .ok_or_else(|| RpcError::InvalidParams(format!("unknown session '{session_id}'")))?;
    let cwd = record.cwd;
    if !cwd.is_dir() {
        return Err(RpcError::InvalidParams(format!(
            "session working directory is not available: {}",
            cwd.display()
        )));
    }

    let home = dirs::home_dir();
    let built = tokio::task::spawn_blocking(move || {
        crate::context::ContextSnapshot::build(&cwd, home.as_deref())
    })
    .await
    .map_err(|e| RpcError::Internal(format!("context discovery failed: {e}")))?;
    let snapshot = Arc::new(built);
    state
        .context
        .insert(session_id.to_string(), snapshot.clone());
    Ok(snapshot)
}

/// Derive one history row's lifecycle and loadability.
///
/// Durable records supply identity and display metadata; the live session map
/// supplies the current process state when one exists. A record is only marked
/// `loadable` when the stored provider ACP id is present, the record did not
/// fail, and its configured agent is still available. The provider id itself is
/// never sent to clients.
async fn agent_history_entry(
    state: &Arc<State>,
    record: db::AgentSessionRecord,
    live: &HashMap<String, AgentSessionInfo>,
) -> AgentSessionHistoryEntry {
    let session = live.get(&record.id);
    let session_state = match session {
        Some(info) => match info.load_state {
            favetto_core::model::AgentLoadState::Failed => AgentSessionState::Failed,
            favetto_core::model::AgentLoadState::Loading => AgentSessionState::Loading,
            favetto_core::model::AgentLoadState::Ready if info.running => AgentSessionState::Active,
            favetto_core::model::AgentLoadState::Ready => AgentSessionState::Ended,
        },
        None => match record.status {
            db::AgentSessionStatus::Loading => AgentSessionState::Loading,
            db::AgentSessionStatus::Ready | db::AgentSessionStatus::Ended => {
                AgentSessionState::Ended
            }
            db::AgentSessionStatus::Failed => AgentSessionState::Failed,
        },
    };

    let mut loadable = false;
    let mut load_error = session.and_then(|info| info.load_error.clone());
    if session_state == AgentSessionState::Failed {
        load_error = load_error
            .or_else(|| record.error.clone())
            .or_else(|| Some("the session failed before it could be loaded".to_string()));
    } else if session_state == AgentSessionState::Ended {
        if record.external_session_id.is_none() {
            load_error = Some(
                "no ACP session id was recorded, so this session cannot be restored".to_string(),
            );
        } else if let Some(error) = crate::executor::session_cwd_error(&record).await {
            // A dead run worktree is only loadable when its provenance can
            // recreate the exact path; otherwise the row says why.
            load_error = Some(error);
        } else {
            match state.registry.get_checked(&record.agent) {
                Ok(_) => loadable = true,
                Err(error) => load_error = Some(error.to_string()),
            }
        }
    }

    AgentSessionHistoryEntry {
        id: record.id,
        agent: record.agent,
        title: record.title,
        cwd: record.cwd,
        task_id: record.task_id,
        state: session_state,
        loadable,
        load_error,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

/// Restore a persisted ACP session selected by its Favetto-local id.
///
/// The durable record supplies the agent and working directory; the client's
/// id is never reinterpreted as the provider's ACP id.
async fn load_agent(
    state: &Arc<State>,
    local_id: &str,
    requested_agent: Option<&str>,
) -> anyhow::Result<AgentSessionInfo> {
    if let Some(existing) = state.agents.find(local_id) {
        if existing.running {
            return Ok(existing);
        }
    }

    let mut record = db::get_agent_session(&state.db, local_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no persisted agent session '{local_id}'"))?;

    if let Some(requested) = requested_agent {
        if requested != record.agent {
            anyhow::bail!(
                "agent session '{local_id}' was created by agent '{}', not '{requested}'",
                record.agent
            );
        }
    }
    if record.external_session_id.is_none() {
        anyhow::bail!("agent session '{local_id}' has no ACP session id and cannot be loaded");
    }

    let name = record.agent.clone();
    let agent = state.registry.get_checked(&name)?;
    // The recorded cwd may be a run worktree cleanup already removed. Recreate
    // the exact path before the ACP process starts; never substitute the repo
    // or daemon cwd, which can make the provider miss its project-scoped store.
    crate::executor::ensure_session_cwd(&state.db, &mut record)
        .await
        .map_err(|error| {
            anyhow::anyhow!("agent session '{local_id}' cannot be restored: {error}")
        })?;
    let mcp = crate::mcp::resolve_for_restore(state, record.mcp_servers.as_deref());
    state.agents.load(&name, agent, record, mcp).await
}

/// Resolve a configured agent, either by name or the daemon default.
fn resolve_agent(
    state: &Arc<State>,
    requested: Option<&str>,
) -> anyhow::Result<(String, Arc<crate::agents::Agent>)> {
    match requested {
        Some(name) => Ok((name.to_string(), state.registry.get_checked(name)?)),
        None => {
            let agent = state
                .registry
                .default_agent()
                .ok_or_else(|| anyhow::anyhow!("no default agent is configured"))?;
            Ok((agent.descriptor().id.clone(), agent))
        }
    }
}

/// List provider-owned sessions through ACP `session/list`.
///
/// With no `agent`, every available configured agent is queried independently.
/// Each result keeps its own capability flags, cursor and error so one
/// unsupported or broken agent cannot hide the others. Provider history is never
/// merged into Favetto's durable `agents.history` records.
async fn provider_sessions(
    state: &Arc<State>,
    params: ProviderSessionsParams,
) -> anyhow::Result<Vec<ProviderSessionsResult>> {
    if params.agent.is_none() && params.cursor.is_some() {
        anyhow::bail!("a provider session cursor requires an explicit agent");
    }

    let names: Vec<(String, Arc<crate::agents::Agent>)> = match params.agent.as_deref() {
        Some(name) => vec![resolve_agent(state, Some(name))?],
        None => {
            let mut names = Vec::new();
            for descriptor in state.registry.descriptors() {
                if !descriptor.available {
                    continue;
                }
                if let Ok(agent) = state.registry.get_checked(&descriptor.id) {
                    names.push((descriptor.id.clone(), agent));
                }
            }
            names
        }
    };

    let mut results = Vec::with_capacity(names.len());
    for (name, agent) in names {
        match state
            .agents
            .provider_sessions(&name, agent, params.cwd.clone(), params.cursor.clone())
            .await
        {
            Ok(result) => results.push(result),
            Err(error) => results.push(ProviderSessionsResult {
                agent: name,
                supported: false,
                can_resume: false,
                can_delete: false,
                sessions: Vec::new(),
                next_cursor: None,
                error: Some(error.to_string()),
            }),
        }
    }
    Ok(results)
}

/// Resume a provider-owned session by its provider ACP id.
async fn resume_provider_session(
    state: &Arc<State>,
    params: ProviderResumeParams,
) -> anyhow::Result<AgentSessionInfo> {
    let (name, agent) = resolve_agent(state, params.agent.as_deref())?;
    // An already-imported provider session replays its recorded selection; a
    // first-time import uses the current default (all enabled + approved).
    let stored =
        db::get_agent_session_by_external(&state.db, &name, &params.provider_session_id).await?;
    let mcp = match &stored {
        Some(record) => crate::mcp::resolve_for_restore(state, record.mcp_servers.as_deref()),
        None => crate::mcp::resolve_for_launch(state, None, None)?,
    };
    state
        .agents
        .resume_provider(&name, agent, &params.provider_session_id, params.cwd, mcp)
        .await
}

/// Delete a provider-owned session through ACP `session/delete`.
async fn delete_provider_session(
    state: &Arc<State>,
    params: ProviderDeleteParams,
) -> anyhow::Result<()> {
    let (name, agent) = resolve_agent(state, params.agent.as_deref())?;
    state
        .agents
        .delete_provider_session(&name, agent, &params.provider_session_id)
        .await
}

/// Resolve the requested (or default) agent and, when the task has a live ACP
/// session, attach to that same session instead of launching a duplicate.
///
/// ACP sessions keep their normalized event feed in-process, so an ordinary
/// headless run is attachable too: the client renders the feed read-only until
/// the run is awaiting input. A persisted-session load only happens after this
/// live check, because a running task's row may still carry the previous
/// attempt's session id.
async fn start_agent(
    state: &Arc<State>,
    params: StartAgentParams,
) -> anyhow::Result<AgentSessionInfo> {
    let StartAgentParams {
        agent: requested,
        task_id,
        prompt,
        session_id,
        new: force_new,
        cwd,
        provider: requested_provider,
        model: requested_model,
        mcp_servers,
        ..
    } = params;
    let force_new = force_new.unwrap_or(false);

    // The task's live session is authoritative while a run is in flight. This
    // must precede the persisted-session load below: during a run the task row
    // may still point at an earlier attempt, while the current ACP session only
    // lives in the daemon's in-memory registry.
    if !force_new {
        if let Some(existing) = task_id
            .as_deref()
            .and_then(|tid| state.agents.find_latest_by_task(tid))
        {
            if should_attach_to_live(&existing) {
                return Ok(existing);
            }
        }
    }

    // A known Favetto-local id restores that ACP conversation. Older clients
    // also send a provider ACP id here as a reattach hint; that is not a local
    // record and keeps the existing "start a new session" behavior. The load
    // path itself never falls back to `session/new`.
    if !force_new {
        if let Some(candidate) = session_id.as_deref().filter(|id| !id.trim().is_empty()) {
            if db::get_agent_session(&state.db, candidate).await?.is_some() {
                return load_agent(state, candidate, requested.as_deref()).await;
            }
        }
    }

    // Resolve the catalog task (if any) up front. An action task runs a built-in
    // step and has no agent, so there is no session to open.
    let resolved = match task_id.as_deref() {
        Some(tid) => task_and_definition(state, tid).await,
        None => None,
    };
    if let Some((_, def)) = &resolved {
        if def.kind == crate::tasks::TaskKind::Action {
            anyhow::bail!(
                "task '{}' is an action task and cannot be opened as an agent session",
                def.name
            );
        }
    }

    // Resolve MCP registration separately from selection: an explicit request
    // wins over the catalog header, then every enabled + approved definition.
    let mcp = crate::mcp::resolve_for_launch(
        state,
        mcp_servers.as_deref(),
        resolved.as_ref().and_then(|(_, def)| def.mcp.as_deref()),
    )?;

    // Resolve the agent: a request wins over the task's stored launch override,
    // the configured definition, and finally the configured default. The same
    // helper the headless executor uses keeps provider/model atomic.
    let (resolved_agent, model) = {
        let (task, def) = match &resolved {
            Some((task, def)) => (Some(task), Some(def)),
            None => (None, None),
        };
        crate::executor::resolve_launch(
            task,
            def,
            requested,
            requested_provider,
            requested_model,
            state.config.agent.default.as_deref(),
        )
    };
    let name = resolved_agent.ok_or_else(|| {
        anyhow::anyhow!("no agent given and no default configured ([agent].default)")
    })?;
    let agent = state.registry.get_checked(&name)?;

    // A catalog task's prompt is a template over its collected `input`. Render it
    // here so a freshly seeded session sees the same text a headless run would.
    let (prompt, permission) = match resolved {
        Some((task, def)) => {
            let rendered = crate::executor::render_task_prompt(&def, &task);
            (
                if rendered.is_empty() {
                    prompt
                } else {
                    Some(rendered)
                },
                def.permission,
            )
        }
        None => (prompt, None),
    };

    let cwd = cwd
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    state
        .agents
        .start(
            &name,
            agent,
            crate::agents::Launch {
                task_id,
                run_id: None,
                prompt,
                cwd,
                permission,
                model,
                headless: false,
                git_env: Default::default(),
                mcp,
            },
        )
        .await
}

/// Whether the daemon should reattach to an existing session rather than launch
/// a fresh one. Every live ACP session has an in-process feed, so even an
/// ordinary headless run is attachable (the client renders it read-only unless
/// it is awaiting input).
fn should_attach_to_live(info: &AgentSessionInfo) -> bool {
    info.running
}

/// The persisted task row plus the catalog definition backing it, by task id.
/// `None` when the id is malformed or either side cannot be resolved.
async fn task_and_definition(
    state: &Arc<State>,
    task_id: &str,
) -> Option<(Task, crate::tasks::TaskDef)> {
    let id = Uuid::parse_str(task_id).ok()?;
    let task = db::get_task(&state.db, id).await.ok().flatten()?;
    let def = state
        .catalog
        .read()
        .iter()
        .find(|d| d.name == task.name)
        .cloned()?;
    Some((task, def))
}

/// Start a one-shot task: an inline (non-catalog) task whose work is an
/// interactive ACP session the user drives from the Agent panel. Emits the
/// normal task lifecycle and finishes the task when the session ends.
async fn start_oneshot_task(
    state: &Arc<State>,
    params: StartOneshotParams,
) -> anyhow::Result<StartOneshotResult> {
    let StartOneshotParams {
        agent: requested,
        provider,
        model,
        cwd,
        mcp_servers,
        ..
    } = params;
    let cwd = cwd
        .map(|cwd| cwd.trim().to_string())
        .filter(|cwd| !cwd.is_empty());
    let name = requested
        .or_else(|| state.config.agent.default.clone())
        .ok_or_else(|| {
            anyhow::anyhow!("no agent given and no default configured ([agent].default)")
        })?;
    let agent = state.registry.get_checked(&name)?;
    let mcp = crate::mcp::resolve_for_launch(state, mcp_servers.as_deref(), None)?;
    let cwd_path = cwd
        .as_ref()
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let task = Task {
        id: Uuid::new_v4(),
        name: "one-shot".to_string(),
        status: TaskStatus::Running,
        attempt: 0,
        input: serde_json::json!({
            "oneshot": true,
            "agent": name.clone(),
            "provider": provider.clone(),
            "model": model.clone(),
            "cwd": cwd_path.to_string_lossy(),
        }),
        output: None,
        dedupe_key: None,
        created_at: Timestamp::now(),
        started_at: Some(Timestamp::now()),
        finished_at: None,
        error: None,
        failure: None,
        session_id: None,
        session_title: None,
        parent_id: None,
        root_id: None,
        interactive: false,
        agent: None,
        provider: None,
        model: None,
        latest_usage: None,
    };
    db::insert_task(&state.db, &task).await?;
    state.metrics.inc_tasks();
    state
        .bus
        .publish(ServerPush::TaskUpdated(Box::new(task.summary())));
    state
        .emit_event(
            EventKind::TaskIdle,
            serde_json::json!({ "name": task.name, "task_id": task.id }),
        )
        .await;
    state
        .emit_event(
            EventKind::TaskStarted,
            serde_json::json!({ "name": task.name, "task_id": task.id }),
        )
        .await;

    let info = match state
        .agents
        .start(
            &name,
            agent.clone(),
            crate::agents::Launch {
                task_id: Some(task.id.to_string()),
                run_id: None,
                prompt: None,
                cwd: cwd_path,
                // A one-shot session takes its policy from the agent entry.
                permission: None,
                model: crate::agents::model_selector(provider.as_deref(), model.as_deref()),
                headless: false,
                git_env: Default::default(),
                mcp,
            },
        )
        .await
    {
        Ok(info) => info,
        Err(error) => {
            // The inline task was already inserted, so a launch failure must
            // leave it terminal rather than stuck `running` with no session.
            let mut failed = task.clone();
            failed.status = TaskStatus::Failed;
            failed.error = Some(error.to_string());
            failed.failure = Some(Failure::new(FailureKind::Infrastructure, error.to_string()));
            failed.finished_at = Some(Timestamp::now());
            if db::finish_active_task(&state.db, &failed)
                .await
                .unwrap_or(false)
            {
                state
                    .bus
                    .publish(ServerPush::TaskUpdated(Box::new(failed.summary())));
                state
                    .emit_event(
                        EventKind::TaskFailed,
                        serde_json::json!({ "task_id": failed.id }),
                    )
                    .await;
                state
                    .emit_event(
                        EventKind::TaskFinished,
                        crate::executor::finished_payload(&failed, false),
                    )
                    .await;
            }
            return Err(error);
        }
    };

    {
        let state = state.clone();
        let task_id = task.id;
        let session = info.id.clone();
        tokio::spawn(async move {
            let code = state.agents.wait(&session).await;
            let session_id = state.agents.external_session_id(&session);
            finish_oneshot(&state, task_id, session_id, code).await;
        });
    }

    let attached = state.agents.attach(&info.id)?;
    Ok(StartOneshotResult {
        task,
        session: attached.session,
        data: base64::engine::general_purpose::STANDARD.encode(&attached.data),
        seq: attached.seq,
    })
}

/// Mark a one-shot task finished once its session ends.
async fn finish_oneshot(
    state: &Arc<State>,
    task_id: Uuid,
    session_id: Option<String>,
    code: Option<i32>,
) {
    let Ok(Some(mut task)) = db::get_task(&state.db, task_id).await else {
        return;
    };
    if !matches!(task.status, TaskStatus::Running | TaskStatus::AwaitingInput) {
        return;
    }
    let success = code == Some(0);
    task.session_id = session_id;
    task.status = if success {
        TaskStatus::Succeeded
    } else {
        TaskStatus::Failed
    };
    task.error = if success {
        None
    } else {
        Some(format!(
            "agent session exited with {}",
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "?".to_string())
        ))
    };
    task.finished_at = Some(Timestamp::now());
    // Compare-and-set: a cancellation while the session was winding down wins.
    if !db::finish_active_task(&state.db, &task)
        .await
        .unwrap_or(false)
    {
        return;
    }
    state
        .bus
        .publish(ServerPush::TaskUpdated(Box::new(task.summary())));
    state
        .emit_event(
            if success {
                EventKind::TaskCompleted
            } else {
                EventKind::TaskFailed
            },
            serde_json::json!({ "task_id": task.id }),
        )
        .await;
    state
        .emit_event(
            EventKind::TaskFinished,
            crate::executor::finished_payload(&task, success),
        )
        .await;
}

/// Create or update a schedule: (re)register its cron job and persist it.
async fn upsert_schedule(
    state: &Arc<State>,
    params: ScheduleUpsertParams,
) -> anyhow::Result<favetto_core::model::Schedule> {
    use favetto_core::model::Schedule;

    let ScheduleUpsertParams {
        id,
        cron,
        task,
        input,
        enabled,
    } = params;
    let id = id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let input = input.unwrap_or(serde_json::Value::Null);
    let enabled = enabled.unwrap_or(true);

    let mut schedule = Schedule {
        id,
        cron,
        task,
        input,
        enabled,
        last_run: None,
        next_run: None,
    };

    crate::scheduler::upsert(state, &schedule).await?;
    if schedule.enabled {
        schedule.next_run = crate::scheduler::next_run_after(&schedule.cron, Timestamp::now());
    }
    Ok(schedule)
}

/// Add a task definition to the catalog (writes the `.md` file + updates memory).
async fn add_catalog_task(
    state: &Arc<State>,
    params: CatalogAddParams,
) -> anyhow::Result<crate::tasks::TaskDef> {
    use crate::tasks::TaskDef;

    let CatalogAddParams {
        name,
        agent,
        provider,
        model,
        cwd,
        schedule,
        needs,
        spawn,
        spawn_file,
        spawn_new_root,
        prompt,
    } = params;

    if agent.is_none() {
        anyhow::bail!("a task needs an 'agent'");
    }
    let spawn_new_root = spawn_new_root.unwrap_or(false);
    let prompt = prompt.unwrap_or_default();

    let mut def = TaskDef {
        name,
        kind: crate::tasks::TaskKind::Agent,
        action: None,
        agent,
        provider,
        model,
        cwd,
        schedule,
        needs,
        spawn,
        spawn_file,
        spawn_new_root,
        sign: None,
        mcp: None,
        permission: None,
        worktree: None,
        vars: Vec::new(),
        prompt,
    };
    // The on-disk file keeps the user's explicit `cwd` (if any); the repo-root
    // default is applied only in memory so a moved checkout is not pinned.
    let file_cwd = def.cwd.clone();

    // Resolve the target directory and the bare file name. A repo-qualified name
    // writes the relative path into that repo's `.favetto/tasks/`; the qualified
    // identity is kept in memory.
    let (dir, rel) = match crate::tasks::split_repo(&def.name) {
        Some((repo, rel)) => {
            let known = crate::repos::resolve(state, repo)
                .ok_or_else(|| anyhow::anyhow!("unknown repo '{repo}'"))?;
            crate::tasks::validate_task_path(rel)?;
            if def.cwd.is_none() {
                def.cwd = Some(known.path.to_string_lossy().into_owned());
            }
            (known.tasks_dir(), rel.to_string())
        }
        None => {
            crate::tasks::validate_task_path(&def.name)?;
            (state.tasks_dir.clone(), def.name.clone())
        }
    };
    let mut file_def = def.clone();
    file_def.cwd = file_cwd;
    let path = dir.join(format!("{rel}.md"));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, crate::tasks::to_markdown(&file_def))?;

    // Update the live catalog.
    {
        let mut catalog = state.catalog.write();
        catalog.retain(|d| d.name != def.name);
        catalog.push(def.clone());
        catalog.sort_by(|a, b| a.name.cmp(&b.name));
    }

    if let Err(e) = crate::workflow::regenerate(&state.catalog.read(), &state.data_dir) {
        tracing::warn!(error = %e, "failed to write workflow.dot");
    }

    // Tasks added at runtime must register their cron schedule immediately
    // (the file watcher early-returns because memory already matches disk).
    if let Err(e) = crate::scheduler::reconcile_catalog_schedules(state).await {
        tracing::warn!(error = %e, "failed to reconcile catalog schedules");
    }

    // Tell connected clients (including an open workflow view) to re-fetch.
    state.bus.publish(ServerPush::CatalogUpdated);

    Ok(def)
}

/// Replace an existing catalog task's `.md` file with `markdown` and reload.
///
/// Validates the path and the Markdown before writing so a malformed save can
/// never clobber a good task file; the raw bytes are written unchanged so the
/// user's formatting is preserved.
async fn update_catalog_task(
    state: &Arc<State>,
    params: CatalogUpdateParams,
) -> anyhow::Result<()> {
    let CatalogUpdateParams { name, markdown } = params;
    let valid = match crate::tasks::split_repo(&name) {
        Some((_, rel)) => crate::tasks::validate_task_path(rel),
        None => crate::tasks::validate_task_path(&name),
    };
    valid?;
    if !state.catalog.read().iter().any(|d| d.name == name) {
        anyhow::bail!("unknown task '{name}'");
    }
    crate::tasks::parse_task_md(&name, &markdown)
        .map_err(|e| anyhow::anyhow!("invalid task '{name}': {e}"))?;
    let path = crate::repos::task_file_path(state, &name)
        .ok_or_else(|| anyhow::anyhow!("unknown repo for task '{name}'"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &markdown)?;
    crate::catalog_watch::reload(state).await;
    Ok(())
}

async fn delete_schedule(state: &Arc<State>, id: &str) -> anyhow::Result<()> {
    crate::scheduler::remove(state, id).await
}

/// Permanently delete a terminal task and its Favetto-local history.
///
/// `tasks.delete` is the single-run counterpart to the retention sweep. The
/// status check is repeated twice on purpose: once here for a clear
/// `InvalidParams` message, and again as a compare-and-set inside
/// [`db::delete_task`] so a task that races into `pending`/`running` after this
/// read can never be removed. An unknown or already-deleted id is idempotent
/// (`deleted: false`) rather than an error.
///
/// A live interactive session blocks deletion: its process still writes to the
/// run's worktree and would outlive the row. Headless leftovers are closed.
async fn delete_task(state: &State, id: Uuid) -> Result<TasksDeleteResult, RpcError> {
    let Some(task) = db::get_task(&state.db, id)
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))?
    else {
        return Ok(TasksDeleteResult { id, deleted: false });
    };
    if !crate::executor::is_terminal(task.status) {
        return Err(RpcError::InvalidParams(format!(
            "task '{}' is not terminal (status '{}'); only succeeded, failed or cancelled runs can be deleted",
            task.name,
            task.status.as_str()
        )));
    }
    if state.agents.has_live_interactive(&id.to_string()) {
        return Err(RpcError::InvalidParams(format!(
            "task '{}' still has a live interactive session; close it before deleting the run",
            task.name
        )));
    }

    let outcome = db::delete_task(&state.db, id)
        .await
        .map_err(|e| RpcError::Internal(e.to_string()))?;
    if !outcome.deleted {
        // The compare-and-set lost: either the row vanished (another delete) or
        // it stopped being terminal. Distinguish them for the client.
        return match db::get_task(&state.db, id).await {
            Ok(None) => Ok(TasksDeleteResult { id, deleted: false }),
            Ok(Some(fresh)) => Err(RpcError::InvalidParams(format!(
                "task '{}' is no longer terminal (status '{}')",
                fresh.name,
                fresh.status.as_str()
            ))),
            Err(e) => Err(RpcError::Internal(e.to_string())),
        };
    }

    // A headless session for a terminal run should already be gone; close any
    // leftover so it cannot keep writing after its metadata was removed.
    state.agents.close_by_task(&id.to_string()).await;
    if let Some(worktree) = outcome.worktree {
        crate::executor::remove_worktree(
            &state.db,
            id,
            &worktree.repo,
            &worktree.path,
            &worktree.branch,
        )
        .await;
    }
    // The session rows were just deleted, so any checkout they owned and its
    // hidden ref can never be used again.
    for workspace in outcome.session_workspaces {
        crate::executor::remove_session_workspace(&workspace).await;
    }
    state.bus.publish(ServerPush::TaskDeleted(id));
    Ok(TasksDeleteResult { id, deleted: true })
}

/// Re-enqueue a terminal task for a fresh attempt, preserving its run history.
///
/// Rejected while a run is live: the task must be terminal and have no active
/// run row. The next claim records `attempt + 1`; earlier runs remain in the
/// history.
async fn retry_task(state: &State, id: Uuid) -> Result<favetto_core::model::Task, RpcError> {
    let task = match db::get_task(&state.db, id).await {
        Ok(Some(task)) => task,
        Ok(None) => return Err(RpcError::InvalidParams("task not found".to_string())),
        Err(e) => return Err(RpcError::Internal(e.to_string())),
    };
    if let Ok(Some(run)) = db::get_active_task_run(&state.db, id).await {
        return Err(RpcError::InvalidParams(format!(
            "task '{}' still has a live run (attempt {})",
            task.name, run.attempt
        )));
    }
    if !crate::executor::is_terminal(task.status) {
        return Err(RpcError::InvalidParams(format!(
            "task '{}' is not terminal (status '{}')",
            task.name,
            task.status.as_str()
        )));
    }
    match db::requeue_terminal_task(&state.db, id).await {
        Ok(true) => {}
        Ok(false) => {
            return Err(RpcError::InvalidParams(format!(
                "task '{}' could not be re-enqueued",
                task.name
            )))
        }
        Err(e) => return Err(RpcError::Internal(e.to_string())),
    }

    let fresh = match db::get_task(&state.db, id).await {
        Ok(Some(task)) => task,
        Ok(None) => {
            return Err(RpcError::Internal(
                "task disappeared after retry".to_string(),
            ))
        }
        Err(e) => return Err(RpcError::Internal(e.to_string())),
    };
    state
        .bus
        .publish(crate::event_bus::ServerPush::TaskUpdated(Box::new(
            fresh.summary(),
        )));
    state
        .emit_event(
            favetto_core::model::EventKind::TaskIdle,
            serde_json::json!({ "name": fresh.name, "task_id": fresh.id }),
        )
        .await;
    Ok(fresh.summary())
}

/// Mark a task cancelled, terminate its live agent session, and announce it.
///
/// The status write is a compare-and-set over the non-terminal states, so an
/// already-terminal task is returned untouched and no second `TaskCancelled` is
/// emitted. Tearing down the task's live agent session stops the in-flight run,
/// whose eventual outcome is then rejected by `db::finish_active_task`.
async fn cancel_task(state: &State, id: Uuid) -> anyhow::Result<favetto_core::model::Task> {
    let Some(task) = db::get_task(&state.db, id).await? else {
        anyhow::bail!("task not found");
    };
    if !db::cancel_active_task(&state.db, id).await? {
        // Already terminal: never overwrite or re-announce it.
        return Ok(task.summary());
    }
    // Only a task this call actually cancelled gets its agent torn down.
    state.agents.close_by_task(&id.to_string()).await;
    let cancelled = db::get_task(&state.db, id).await?.unwrap_or(task);
    announce_cancelled(state, &cancelled).await;
    Ok(cancelled.summary())
}

/// Publish the `task.updated` push and persist + push the `TaskCancelled` event
/// for a task already transitioned to `cancelled`. Shared by `tasks.cancel` and
/// `workflow.cancel`.
async fn announce_cancelled(state: &State, task: &Task) {
    state
        .bus
        .publish(crate::event_bus::ServerPush::TaskUpdated(Box::new(
            task.summary(),
        )));

    let event = favetto_core::model::Event {
        id: 0,
        kind: favetto_core::model::EventKind::TaskCancelled,
        payload: serde_json::json!({ "task_id": task.id }),
        created_at: Timestamp::now(),
    };
    if let Ok(event_id) = db::insert_event(&state.db, &event).await {
        let event = favetto_core::model::Event {
            id: event_id,
            ..event
        };
        state
            .bus
            .publish(crate::event_bus::ServerPush::Event(event));
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
