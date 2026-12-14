//! The free-standing Agent surface's state.
//!
//! Unlike [`crate::detail::TaskDetail`], a standalone agent session is not tied
//! to a catalog task or run. It wraps the shared [`Conversation`] model and adds
//! only the start form, the chosen agent/model, the session lifecycle and the
//! active repository checkout. The daemon call is `agents.start` with no
//! `task_id`; the cwd is always the active repository's main working tree.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use favetto_wire::model::AgentSessionInfo;
use favetto_wire::rpc::{AgentAttachResult, AgentEventPush, AgentExitPush, ProviderInfo};

use crate::conversation::{
    Conversation, SessionSelect, SessionSelectRow, SessionSelectState, SessionSelectTarget,
};
use crate::detail::{restored_session, SessionRestore};
use crate::session_menu::SessionMenu;

/// How many inactive session conversations the panel keeps alive. Switching
/// back restores the feed, activity and composer draft without re-fetching.
const MAX_CACHED_CONVERSATIONS: usize = 8;

/// A structured pre-start model choice. `provider` is optional so a bare model
/// id still maps to `agents.start`'s model-only form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentModelSelection {
    pub provider: Option<String>,
    pub model: String,
}

impl AgentModelSelection {
    /// The `provider/model` label shown on the trigger and in the list.
    pub fn display(&self) -> String {
        match &self.provider {
            Some(provider) if !provider.is_empty() => format!("{provider}/{}", self.model),
            _ => self.model.clone(),
        }
    }
}

/// The catalog fetch state for one chosen agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentProviderCatalog {
    /// A `providers.list` request is in flight.
    Loading,
    /// The catalog loaded; it may legitimately be empty.
    Loaded(Vec<ProviderInfo>),
    /// The last fetch failed.
    Failed(String),
}

/// Build the pre-start model picker: `Agent default` first, then one group per
/// provider with its models in catalog order. `current` marks the selected row
/// and survives a catalog refresh as a raw value when it is no longer listed.
pub fn model_select(
    providers: &[ProviderInfo],
    current: Option<&AgentModelSelection>,
) -> SessionSelect {
    let current_value = current
        .map(AgentModelSelection::display)
        .unwrap_or_default();
    let default_selected = current.is_none();
    let mut rows = vec![SessionSelectRow {
        value: String::new(),
        name: "Agent default".to_string(),
        description: Some("Use the agent's configured default model.".to_string()),
        group: None,
        selected: default_selected,
        provider: None,
        model: None,
    }];
    for provider in providers {
        for model in &provider.models {
            let selection = AgentModelSelection {
                provider: Some(provider.id.clone()),
                model: model.id.clone(),
            };
            rows.push(SessionSelectRow {
                value: selection.display(),
                name: model.name.clone(),
                description: Some(selection.display()),
                group: Some(if provider.name.is_empty() {
                    provider.id.clone()
                } else {
                    provider.name.clone()
                }),
                selected: current == Some(&selection),
                provider: Some(provider.id.clone()),
                model: Some(model.id.clone()),
            });
        }
    }
    let current_name = rows
        .iter()
        .find(|row| row.selected)
        .map(|row| row.name.clone())
        .unwrap_or_else(|| {
            current
                .map(AgentModelSelection::display)
                .unwrap_or_else(|| "Agent default".to_string())
        });
    SessionSelect {
        target: SessionSelectTarget::AgentModel,
        label: "model".to_string(),
        current_value,
        current_name,
        rows,
    }
}

/// The standalone Agent panel state. One lives on
/// [`crate::state::ClientState`] for the panel's lifetime, so switching routes
/// never loses the live session or its in-memory feed.
#[derive(Clone, Debug)]
pub struct StandaloneAgent {
    /// The shared conversation model (feed, plan, commands, composer, prompts).
    pub conversation: Conversation,
    /// Inactive per-session conversations, bounded and keyed by local id.
    conversations: HashMap<String, Conversation>,
    /// Read-only transcripts for sessions this client never watched, kept with
    /// the inactive conversation so switching back never shows a blank panel.
    restores: HashMap<String, SessionRestore>,
    /// Least-recently used cache order.
    cache_order: VecDeque<String>,
    /// The active Favetto-local session id, once `agents.start` returned.
    pub session_id: Option<String>,
    /// The last attach result's session, kept until `agents.list` catches up.
    pub session: Option<AgentSessionInfo>,
    /// The configured agent chosen in the picker.
    pub chosen_agent: Option<String>,
    /// The structured model override chosen before the session starts.
    pub model: Option<AgentModelSelection>,
    /// The open/closed and highlighted state of the model select.
    pub model_select: SessionSelectState,
    /// Per-agent provider catalogs, cached for the panel's lifetime.
    provider_catalogs: HashMap<String, AgentProviderCatalog>,
    /// The active session's main-checkout cwd, frozen at start.
    pub cwd: Option<PathBuf>,
    /// The active repo name at start, frozen with the cwd.
    pub repo: Option<String>,
    /// The cwd/repo a start in flight will use.
    pub pending_cwd: Option<PathBuf>,
    /// The repo a start in flight will use.
    pub pending_repo: Option<String>,
    /// Whether an `agents.start` is in flight.
    pub starting: bool,
    /// The last start failure, shown in the panel.
    pub start_error: Option<String>,
    /// Whether an `agents.close` is in flight.
    pub closing: bool,
    /// The last close failure, shown in the panel.
    pub close_error: Option<String>,
    /// The exit push for the active session, which leaves the composer disabled.
    pub exit: Option<AgentExitPush>,
    /// The on-demand live + history session switcher.
    pub session_menu: SessionMenu,
    /// The explicit switch target whose attach/load reply is in flight.
    pub pending_switch: Option<String>,
    /// The last switch failure, shown without replacing the current feed.
    pub switch_error: Option<String>,
    /// A read-only transcript for a session this client never watched.
    pub restore: Option<SessionRestore>,
}

impl Default for StandaloneAgent {
    fn default() -> Self {
        Self {
            conversation: Conversation::for_session(String::new()),
            conversations: HashMap::new(),
            restores: HashMap::new(),
            cache_order: VecDeque::new(),
            session_id: None,
            session: None,
            chosen_agent: None,
            model: None,
            model_select: SessionSelectState::default(),
            provider_catalogs: HashMap::new(),
            cwd: None,
            repo: None,
            pending_cwd: None,
            pending_repo: None,
            starting: false,
            start_error: None,
            closing: false,
            close_error: None,
            exit: None,
            session_menu: SessionMenu::default(),
            pending_switch: None,
            switch_error: None,
            restore: None,
        }
    }
}

impl StandaloneAgent {
    /// Whether an event belongs to the selected standalone conversation.
    pub fn accepts_event(&self, event: &AgentEventPush, sessions: &[AgentSessionInfo]) -> bool {
        self.session_id.as_deref() == Some(event.session_id.as_str())
            && self.conversation.accepts_event(event, sessions)
    }

    /// Fold a live event into the selected conversation, or into a cached
    /// inactive one. Returns whether the selected conversation changed.
    pub fn fold_event(&mut self, event: &AgentEventPush, sessions: &[AgentSessionInfo]) -> bool {
        if self.accepts_event(event, sessions) {
            self.conversation.push_event(event.clone());
            return true;
        }
        if let Some(conversation) = self
            .conversations
            .values_mut()
            .find(|conversation| conversation.accepts_event(event, sessions))
        {
            conversation.push_event(event.clone());
        }
        false
    }

    /// Fold an `agent.state` activity into the matching active or cached
    /// conversation. Inactive sessions never touch the selected feed.
    pub fn fold_activity(
        &mut self,
        session_id: &str,
        activity: Option<favetto_wire::model::AgentActivity>,
        sessions: &[AgentSessionInfo],
    ) {
        if self.conversation.owns_session(session_id, sessions)
            && self.session_id.as_deref() == Some(session_id)
        {
            self.conversation.apply_activity(activity.clone());
        }
        if let Some(conversation) = self.conversations.get_mut(session_id) {
            if conversation.owns_session(session_id, sessions) {
                conversation.apply_activity(activity);
            }
        }
    }

    /// Move the active conversation into the bounded cache.
    fn park_active(&mut self) {
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        if session_id.is_empty() {
            return;
        }
        let conversation = std::mem::replace(
            &mut self.conversation,
            Conversation::for_session(String::new()),
        );
        if let Some(restore) = self.restore.take() {
            self.restores.insert(session_id.clone(), restore);
        }
        self.cache_insert(session_id, conversation);
    }

    fn cache_insert(&mut self, session_id: String, conversation: Conversation) {
        if self
            .conversations
            .insert(session_id.clone(), conversation)
            .is_some()
        {
            self.cache_order.retain(|id| id != &session_id);
        }
        self.cache_order.push_back(session_id);
        while self.cache_order.len() > MAX_CACHED_CONVERSATIONS {
            let Some(oldest) = self.cache_order.pop_front() else {
                break;
            };
            if self.session_id.as_deref() != Some(oldest.as_str()) {
                self.conversations.remove(&oldest);
                self.restores.remove(&oldest);
            }
        }
    }

    /// Remove a session from the inactive cache (after an explicit close).
    pub fn forget(&mut self, session_id: &str) {
        self.conversations.remove(session_id);
        self.restores.remove(session_id);
        self.cache_order.retain(|id| id != session_id);
    }

    /// Adopt one `agents.start` result and seed a fresh conversation from its
    /// cursor, plan and commands. Returns the previous session id so a replacing
    /// start can close it. Every stale feed/routing field is reset.
    pub fn adopt(&mut self, attached: AgentAttachResult) -> Option<String> {
        let previous = self.session_id.clone();
        let session = attached.session;
        let mut conversation = Conversation::for_session(session.id.clone());
        conversation.events_cursor = attached.seq;
        if !attached.plan.is_empty() {
            conversation.plan = Some(attached.plan);
        }
        if !attached.commands.is_empty() {
            conversation.commands = Some(attached.commands);
        }
        conversation.mark_status(!session.running, session.awaiting_input.is_some());
        if previous.as_deref() != Some(session.id.as_str()) {
            self.park_active();
        }
        self.session_id = Some(session.id.clone());
        self.session = Some(session);
        self.conversation = conversation;
        self.cwd = self.pending_cwd.clone();
        self.repo = self.pending_repo.clone();
        self.starting = false;
        self.start_error = None;
        self.closing = false;
        self.close_error = None;
        self.model_select.close();
        self.exit = None;
        self.pending_switch = None;
        self.switch_error = None;
        self.restore = None;
        previous.filter(|id| self.session_id.as_deref() != Some(id.as_str()))
    }

    /// Adopt one explicit `agents.attach` / `agents.load` result.
    ///
    /// A conversation this panel already watched is restored from the cache so
    /// its feed, activity and draft survive. A never-watched session gets a
    /// fresh conversation seeded from the snapshot plus a read-only transcript.
    pub fn switch_to(&mut self, attached: AgentAttachResult) -> bool {
        let session = attached.session.clone();
        let session_id = session.id.clone();
        let cached = self.conversations.remove(&session_id);
        let cached_restore = self.restores.remove(&session_id);
        self.cache_order.retain(|id| id != &session_id);
        let previous = self.session_id.clone();
        let same = previous.as_deref() == Some(session_id.as_str());
        if !same {
            self.park_active();
        }

        let mut restore = cached_restore;
        match cached {
            Some(conversation) => self.conversation = conversation,
            None if same => restore = self.restore.take(),
            None => {
                let mut conversation = Conversation::for_session(session_id.clone());
                conversation.events_cursor = attached.seq;
                if !attached.plan.is_empty() {
                    conversation.plan = Some(attached.plan.clone());
                }
                if !attached.commands.is_empty() {
                    conversation.commands = Some(attached.commands.clone());
                }
                match restored_session(attached, &session_id) {
                    Ok(restored) => {
                        // The attach snapshot carries no structured event
                        // backfill, so the labelled transcript is the readable
                        // history for a session this client never watched.
                        restore = Some(SessionRestore::Restored(restored));
                    }
                    Err(message) => restore = Some(SessionRestore::Failed(message)),
                }
                self.conversation = conversation;
            }
        }
        self.conversation
            .mark_status(!session.running, session.awaiting_input.is_some());
        self.session_id = Some(session_id);
        self.session = Some(session);
        self.starting = false;
        self.start_error = None;
        self.closing = false;
        self.close_error = None;
        self.model_select.close();
        self.exit = None;
        self.pending_switch = None;
        self.switch_error = None;
        self.restore = restore;
        !same
    }

    /// Set the active location from the chosen history row (or clear it when
    /// the daemon did not report one).
    pub fn set_location(&mut self, cwd: Option<PathBuf>, repo: Option<String>) {
        self.cwd = cwd;
        self.repo = repo;
    }

    /// Fold one roster snapshot into the lifecycle flags. The roster is
    /// authoritative after the attach result.
    pub fn sync_status(&mut self, session: Option<&AgentSessionInfo>) {
        if let Some(session) = session {
            self.session = Some(session.clone());
        }
        let terminal = self.exit.is_some() || session.is_some_and(|session| !session.running);
        let awaiting = session
            .and_then(|session| session.awaiting_input.as_ref())
            .is_some();
        self.conversation.mark_status(terminal, awaiting);
    }

    /// Record an `agent.exit` push for the active session.
    pub fn record_exit(&mut self, exit: AgentExitPush) -> bool {
        if self.session_id.as_deref() != Some(exit.session_id.as_str()) {
            if let Some(conversation) = self.conversations.get_mut(&exit.session_id) {
                conversation.mark_status(true, false);
            }
            return false;
        }
        self.exit = Some(exit);
        self.conversation.mark_status(true, false);
        self.conversation.turn_cancel_pending = None;
        true
    }

    /// Forget the active session (after a close or when replacing it).
    pub fn clear(&mut self) {
        if let Some(session_id) = self.session_id.clone() {
            self.forget(&session_id);
        }
        self.conversation = Conversation::for_session(String::new());
        self.session_id = None;
        self.session = None;
        self.cwd = None;
        self.repo = None;
        self.pending_cwd = None;
        self.pending_repo = None;
        self.starting = false;
        self.start_error = None;
        self.closing = false;
        self.close_error = None;
        self.exit = None;
        self.model_select.close();
        self.pending_switch = None;
        self.switch_error = None;
        self.restore = None;
    }

    /// Change the chosen agent. A model override from another provider is
    /// cleared when it is incompatible with the new agent's cached catalog.
    pub fn choose_agent(&mut self, name: String) {
        if self.chosen_agent.as_deref() == Some(name.as_str()) {
            return;
        }
        self.chosen_agent = Some(name);
        self.model_select.close();
        self.reconcile_model_selection();
    }

    /// One agent's cached catalog state, if it was ever requested.
    pub fn provider_catalog(&self, agent: &str) -> Option<&AgentProviderCatalog> {
        self.provider_catalogs.get(agent)
    }

    /// Mark a catalog fetch as in flight. The old catalog is dropped so the
    /// trigger cannot show stale choices while the request runs.
    pub fn begin_catalog_load(&mut self, agent: &str) {
        self.provider_catalogs
            .insert(agent.to_string(), AgentProviderCatalog::Loading);
        if self.chosen_agent.as_deref() == Some(agent) {
            self.model_select.close();
        }
    }

    /// Fold a successful `providers.list` result into the per-agent cache.
    pub fn catalog_loaded(&mut self, agent: &str, providers: Vec<ProviderInfo>) {
        self.provider_catalogs
            .insert(agent.to_string(), AgentProviderCatalog::Loaded(providers));
        if self.chosen_agent.as_deref() == Some(agent) {
            self.reconcile_model_selection();
            self.refresh_model_select(agent);
        }
    }

    /// Record a failed catalog fetch without inventing any choices.
    pub fn catalog_failed(&mut self, agent: &str, message: String) {
        self.provider_catalogs
            .insert(agent.to_string(), AgentProviderCatalog::Failed(message));
        if self.chosen_agent.as_deref() == Some(agent) {
            self.model_select.close();
        }
    }

    /// The model picker for the chosen agent, when its catalog has loaded.
    pub fn agent_model_select(&self) -> Option<SessionSelect> {
        let agent = self.chosen_agent.as_deref()?;
        let AgentProviderCatalog::Loaded(providers) = self.provider_catalogs.get(agent)? else {
            return None;
        };
        Some(model_select(providers, self.model.as_ref()))
    }

    /// Whether the trigger may open a list: the catalog must have loaded at
    /// least one provider and model.
    pub fn can_open_model_select(&self) -> bool {
        self.agent_model_select()
            .is_some_and(|select| select.rows.len() > 1)
    }

    /// Store the chosen model (or `None` for `Agent default`).
    pub fn choose_model(&mut self, model: Option<AgentModelSelection>) {
        self.model = model;
        self.model_select.close();
        self.start_error = None;
    }

    /// Apply the highlighted row. `None` selects `Agent default`.
    pub fn confirm_model(&mut self) -> bool {
        let Some(row) = self.model_select.highlighted_row() else {
            return false;
        };
        let model = row.model.clone().map(|model| AgentModelSelection {
            provider: row.provider.clone(),
            model,
        });
        self.choose_model(model);
        true
    }

    /// Clear a selection that the new agent's catalog does not advertise.
    fn reconcile_model_selection(&mut self) {
        let Some(selection) = self.model.as_ref() else {
            return;
        };
        let compatible = self
            .chosen_agent
            .as_deref()
            .and_then(|agent| self.provider_catalogs.get(agent))
            .is_some_and(|catalog| match catalog {
                AgentProviderCatalog::Loaded(providers) => providers.iter().any(|provider| {
                    selection.provider.as_deref() == Some(provider.id.as_str())
                        && provider
                            .models
                            .iter()
                            .any(|model| model.id == selection.model)
                }),
                AgentProviderCatalog::Loading | AgentProviderCatalog::Failed(_) => false,
            });
        if !compatible {
            self.model = None;
        }
    }

    /// Keep an open list in step with a catalog that arrived or refreshed.
    fn refresh_model_select(&mut self, agent: &str) {
        if !self
            .model_select
            .is_open_for(&SessionSelectTarget::AgentModel)
        {
            return;
        }
        match self.provider_catalogs.get(agent) {
            Some(AgentProviderCatalog::Loaded(providers)) => {
                self.model_select
                    .refresh(model_select(providers, self.model.as_ref()));
            }
            Some(AgentProviderCatalog::Loading | AgentProviderCatalog::Failed(_)) | None => {
                self.model_select.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::model::{
        AgentActivity, AgentStateEvent, AwaitingInputKind, AwaitingInputReason,
    };

    fn info(id: &str, running: bool) -> AgentSessionInfo {
        AgentSessionInfo {
            id: id.to_string(),
            agent: "opencode".to_string(),
            backend: Default::default(),
            task_id: None,
            running,
            headless: false,
            session_id: None,
            title: None,
            awaiting_input: None,
            activity: None,
            usage: None,
            load_state: Default::default(),
            load_error: None,
            config_options: Vec::new(),
            modes: None,
            auth: None,
            mcp: None,
        }
    }

    fn attached(id: &str) -> AgentAttachResult {
        AgentAttachResult {
            session: info(id, true),
            data: String::new(),
            seq: 12,
            plan: vec![favetto_wire::model::AgentPlanEntry {
                content: "inspect".to_string(),
                ..Default::default()
            }],
            commands: vec![favetto_wire::model::AgentCommand {
                name: "web".to_string(),
                description: "Search".to_string(),
                input_hint: None,
            }],
        }
    }

    fn event(seq: u64, session_id: &str, text: &str) -> AgentEventPush {
        AgentEventPush {
            session_id: session_id.to_string(),
            task_id: None,
            seq,
            event: AgentStateEvent::TextDelta {
                role: favetto_wire::model::MessageRole::Assistant,
                text: text.to_string(),
            },
        }
    }

    fn providers() -> Vec<ProviderInfo> {
        vec![
            ProviderInfo {
                id: "deepseek".to_string(),
                name: "DeepSeek".to_string(),
                models: vec![
                    favetto_wire::rpc::ProviderModelInfo {
                        id: "deepseek-v4-flash".to_string(),
                        name: "DeepSeek V4 Flash".to_string(),
                    },
                    favetto_wire::rpc::ProviderModelInfo {
                        id: "deepseek-v4-pro".to_string(),
                        name: "DeepSeek V4 Pro".to_string(),
                    },
                ],
            },
            ProviderInfo {
                id: "mistral".to_string(),
                name: "Mistral".to_string(),
                models: vec![favetto_wire::rpc::ProviderModelInfo {
                    id: "mistral-large".to_string(),
                    name: "Mistral Large".to_string(),
                }],
            },
        ]
    }

    #[test]
    fn the_model_select_starts_with_the_default_and_groups_by_provider() {
        let select = model_select(&providers(), None);
        assert_eq!(select.target, SessionSelectTarget::AgentModel);
        assert_eq!(select.label, "model");
        assert_eq!(select.rows[0].name, "Agent default");
        assert!(select.rows[0].selected);
        assert!(select.rows[0].provider.is_none());
        let rows: Vec<(&str, Option<&str>)> = select
            .rows
            .iter()
            .map(|row| (row.name.as_str(), row.group.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Agent default", None),
                ("DeepSeek V4 Flash", Some("DeepSeek")),
                ("DeepSeek V4 Pro", Some("DeepSeek")),
                ("Mistral Large", Some("Mistral")),
            ]
        );
        assert_eq!(
            select.rows[1].description.as_deref(),
            Some("deepseek/deepseek-v4-flash")
        );
    }

    #[test]
    fn the_model_select_marks_the_current_choice_and_keeps_a_stale_value_visible() {
        let current = AgentModelSelection {
            provider: Some("deepseek".to_string()),
            model: "deepseek-v4-pro".to_string(),
        };
        let select = model_select(&providers(), Some(&current));
        assert_eq!(select.current_name, "DeepSeek V4 Pro");
        assert!(select.rows[2].selected);
        assert!(!select.rows[0].selected);

        let stale = AgentModelSelection {
            provider: Some("retired".to_string()),
            model: "old-model".to_string(),
        };
        let select = model_select(&providers(), Some(&stale));
        assert_eq!(select.current_value, "retired/old-model");
        assert_eq!(select.current_name, "retired/old-model");
        assert!(!select.current_is_advertised());
    }

    #[test]
    fn switching_agents_clears_an_incompatible_model_and_keeps_a_cached_catalog() {
        let mut agent = StandaloneAgent::default();
        agent.choose_agent("opencode".to_string());
        agent.begin_catalog_load("opencode");
        agent.catalog_loaded("opencode", providers());
        agent.choose_model(Some(AgentModelSelection {
            provider: Some("deepseek".to_string()),
            model: "deepseek-v4-flash".to_string(),
        }));

        // Switching to an agent with no cached catalog clears the override.
        agent.choose_agent("claude".to_string());
        assert!(agent.model.is_none());
        assert!(!agent.can_open_model_select());

        // Back to opencode: its catalog was cached, but the cleared override
        // stays cleared until the user picks again.
        agent.choose_agent("opencode".to_string());
        assert!(agent.model.is_none());
        assert_eq!(
            agent.provider_catalog("opencode"),
            Some(&AgentProviderCatalog::Loaded(providers()))
        );
    }

    #[test]
    fn a_loaded_catalog_removes_a_selection_it_no_longer_advertises() {
        let mut agent = StandaloneAgent::default();
        agent.choose_agent("opencode".to_string());
        agent.choose_model(Some(AgentModelSelection {
            provider: Some("deepseek".to_string()),
            model: "removed-model".to_string(),
        }));
        agent.catalog_loaded("opencode", providers());
        assert!(agent.model.is_none());
    }

    #[test]
    fn confirming_the_default_row_clears_the_override() {
        let mut agent = StandaloneAgent::default();
        agent.choose_agent("opencode".to_string());
        agent.catalog_loaded("opencode", providers());
        agent.choose_model(Some(AgentModelSelection {
            provider: Some("deepseek".to_string()),
            model: "deepseek-v4-flash".to_string(),
        }));
        agent
            .model_select
            .open(model_select(&providers(), agent.model.as_ref()));
        assert!(agent.model_select.highlight_first());
        assert!(agent.confirm_model());
        assert!(agent.model.is_none());
        assert!(!agent.model_select.is_open());
    }

    #[test]
    fn adopting_a_start_result_seeds_the_conversation_and_returns_the_old_session() {
        let mut agent = StandaloneAgent {
            session_id: Some("old".to_string()),
            pending_cwd: Some(PathBuf::from("/repo")),
            pending_repo: Some("favetto".to_string()),
            ..StandaloneAgent::default()
        };
        let previous = agent.adopt(attached("new"));
        assert_eq!(previous.as_deref(), Some("old"));
        assert_eq!(agent.session_id.as_deref(), Some("new"));
        assert_eq!(agent.conversation.events_cursor, 12);
        assert_eq!(agent.conversation.plan().len(), 1);
        assert_eq!(agent.conversation.commands().len(), 1);
        assert_eq!(agent.cwd, Some(PathBuf::from("/repo")));
        assert!(!agent.starting);
    }

    #[test]
    fn adopting_a_promptless_session_leaves_the_composer_ready() {
        let mut agent = StandaloneAgent::default();
        agent.adopt(attached("new"));
        let mut live = info("new", true);
        live.activity = Some(AgentActivity::Starting);
        agent.conversation.sync_activity(&[live]);

        assert!(
            agent.conversation.activity_indicator().is_none(),
            "a newly adopted session waiting for its first prompt is idle"
        );
        assert!(agent
            .conversation
            .prompt_enabled(agent.session_id.is_some()));
    }

    #[test]
    fn a_standalone_conversation_ignores_a_task_backed_sessions_events() {
        let mut agent = StandaloneAgent::default();
        agent.adopt(attached("ses_a"));
        let sessions = vec![info("ses_a", true), info("task-session", true)];

        // The first event is the standalone session's own.
        assert!(agent.fold_event(&event(13, "ses_a", "standalone"), &sessions));
        assert_eq!(agent.conversation.events.len(), 1);

        // A task the agent launched runs its own headless session. Its events
        // must not enter the selected feed.
        assert!(!agent.fold_event(&event(1, "task-session", "spawned task output"), &sessions));
        assert_eq!(agent.conversation.events.len(), 1);
        assert_eq!(agent.conversation.events_session.as_deref(), Some("ses_a"));
    }

    #[test]
    fn switching_back_restores_the_feed_activity_and_composer_draft() {
        let mut agent = StandaloneAgent::default();
        agent.adopt(attached("ses_a"));
        let sessions = vec![info("ses_a", true), info("ses_b", true)];
        assert!(agent.fold_event(&event(13, "ses_a", "hello"), &sessions));
        agent
            .conversation
            .prompt
            .set_value("draft for a".to_string());
        agent.conversation.activity = Some(AgentActivity::Thinking);

        assert!(agent.switch_to(attached("ses_b")));
        assert_eq!(agent.session_id.as_deref(), Some("ses_b"));
        assert!(agent.conversation.events.is_empty());
        assert!(agent.conversation.prompt.is_empty());

        assert!(agent.switch_to(attached("ses_a")));
        assert_eq!(agent.session_id.as_deref(), Some("ses_a"));
        assert_eq!(agent.conversation.events.len(), 1);
        assert_eq!(agent.conversation.prompt.value(), "draft for a");
        assert_eq!(agent.conversation.activity, Some(AgentActivity::Thinking));
    }

    #[test]
    fn a_never_watched_transcript_survives_switching_away_and_back() {
        use base64::Engine as _;
        let mut first = attached("past");
        first.data = base64::engine::general_purpose::STANDARD.encode("old conversation");
        first.seq = 4;
        let mut agent = StandaloneAgent::default();
        assert!(agent.switch_to(first));
        assert!(matches!(
            agent.restore,
            Some(SessionRestore::Restored(ref restored))
                if restored.transcript == "old conversation"
        ));

        assert!(agent.switch_to(attached("live")));
        assert!(agent.switch_to(attached("past")));
        assert!(matches!(
            agent.restore,
            Some(SessionRestore::Restored(ref restored))
                if restored.transcript == "old conversation"
        ));
        assert!(agent.conversation.events.is_empty());
    }

    #[test]
    fn adopting_a_new_start_resets_stale_routing_and_keeps_the_panel_open() {
        let mut agent = StandaloneAgent::default();
        agent.adopt(attached("old"));
        agent.conversation.push_event(event(1, "old", "stale"));
        agent.pending_switch = Some("old".to_string());
        agent.session_menu.open();

        let previous = agent.adopt(attached("new"));
        assert_eq!(previous.as_deref(), Some("old"));
        assert_eq!(agent.session_id.as_deref(), Some("new"));
        assert_eq!(agent.conversation.events_session, None);
        assert!(agent.conversation.events.is_empty());
        assert!(agent.pending_switch.is_none());
        assert!(
            agent.session_menu.is_open(),
            "a persistent panel stays open after a start"
        );
        assert!(agent.switch_error.is_none());
        assert!(agent.restore.is_none());
    }

    #[test]
    fn switching_and_clearing_leave_the_persistent_panel_visible() {
        let mut agent = StandaloneAgent::default();
        agent.adopt(attached("first"));
        agent.session_menu.open();
        assert!(agent.switch_to(attached("second")));
        assert!(agent.session_menu.is_open());

        agent.clear();
        assert!(agent.session_menu.is_open());
    }

    #[test]
    fn an_exit_leaves_the_session_terminal_and_disables_input() {
        let mut agent = StandaloneAgent {
            session_id: Some("ses".to_string()),
            ..StandaloneAgent::default()
        };
        agent.conversation.mark_status(false, false);
        assert!(agent.record_exit(AgentExitPush {
            session_id: "ses".to_string(),
            code: Some(1),
        }));
        assert!(agent.conversation.terminal);
        assert!(!agent.record_exit(AgentExitPush {
            session_id: "other".to_string(),
            code: None,
        }));
    }

    #[test]
    fn a_roster_awaiting_input_marks_the_conversation_blocked() {
        let mut agent = StandaloneAgent::default();
        let mut session = info("ses", true);
        session.awaiting_input = Some(AwaitingInputReason {
            kind: AwaitingInputKind::Permission,
            message: "Allow?".to_string(),
            request_id: Some("perm".to_string()),
            options: Vec::new(),
            allow_always: false,
            form: None,
        });
        agent.sync_status(Some(&session));
        assert!(!agent.conversation.terminal);
        assert!(agent.conversation.awaiting_input);

        let mut stopped = info("ses", false);
        stopped.load_state = Default::default();
        agent.sync_status(Some(&stopped));
        assert!(agent.conversation.terminal);
        assert!(!agent.session.as_ref().expect("session").running);
    }
}
