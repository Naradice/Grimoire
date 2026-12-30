use crate::provider_session::{LiveSession, SyntheticSessionAdapter};
use std::io;
use crate::database_path;
use crate::project_launch::ProjectLaunch;
use crate::process_ownership::OwnedProcessControl;
use crate::provider_acp::AcpAdapter;
use crate::provider_app_server::AppServerAdapter;
use crate::provider_cli_ndjson::CliNdjsonAdapter;
use crate::provider_sdk_worker::SdkWorkerAdapter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProtocolFamily {
    Acp,
    SdkStream,
    AppServer,
    CliNdjson,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PermissionMode {
    /// Read-only until the person has approved a plan the provider wrote.
    Plan,
    ReadOnly,
    WorkspaceWrite,
    ApprovalRequired,
    /// Nothing is confirmed. Only for a person who chose auto-approve.
    FullAccess,
}

impl PermissionMode {
    pub(crate) fn parse(value: &str) -> Result<Self, ProviderRejection> {
        match value {
            "plan" => Ok(Self::Plan),
            "read_only" => Ok(Self::ReadOnly),
            "workspace_write" => Ok(Self::WorkspaceWrite),
            "approval_required" => Ok(Self::ApprovalRequired),
            "full_access" => Ok(Self::FullAccess),
            _ => Err(ProviderRejection {
                code: "unsupported_permission_mode",
                message: format!("Permission mode '{value}' is not allowed."),
            }),
        }
    }

    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::ApprovalRequired => "approval_required",
            Self::FullAccess => "full_access",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderCapabilities {
    pub protocol: ProtocolFamily,
    pub auth_verified: bool,
    pub supports_cancel: bool,
    pub session_isolation: bool,
    pub supports_resume: bool,
    /// Whether a run may leave tasks running, which needs `open_session`.
    pub supports_background_tasks: bool,
    pub allowed_permission_modes: Vec<PermissionMode>,
}

impl ProviderCapabilities {
    pub(crate) fn validate_mandatory(&self, provider_id: &str) -> Result<(), ProviderRejection> {
        if !self.auth_verified {
            return Err(ProviderRejection {
                code: "unverified_capability",
                message: format!("Provider '{provider_id}' does not have verified authentication."),
            });
        }
        if !self.supports_cancel {
            return Err(ProviderRejection {
                code: "unverified_capability",
                message: format!("Provider '{provider_id}' does not support cancellation."),
            });
        }
        if !self.session_isolation {
            return Err(ProviderRejection {
                code: "unverified_capability",
                message: format!("Provider '{provider_id}' does not guarantee session isolation."),
            });
        }
        Ok(())
    }
}

/// An MCP server the client offers to this run: a stdio command, or a remote
/// `http` / `sse` endpoint named by `url`. Never persisted or logged.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpServer {
    pub name: String,
    /// Empty for a remote server.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// `http` or `sse`; `None` for a stdio server.
    #[serde(default, rename = "type")]
    pub transport: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// Request headers of a remote server. They can carry a bearer token.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

pub(crate) const MAX_MCP_SERVERS: usize = 32;
const MAX_MCP_URL_BYTES: usize = 2048;
const MAX_MCP_HEADERS: usize = 32;
const MAX_MCP_HEADER_VALUE_BYTES: usize = 8192;

impl McpServer {
    pub(crate) fn is_remote(&self) -> bool {
        self.url.is_some()
    }

    /// Whether the server is well formed. It never says which part was not, so a
    /// refusal cannot echo a header value or a URL with credentials in it.
    pub(crate) fn is_valid(&self, token: &str) -> bool {
        if self.name.is_empty() || self.name.len() > 128 || self.name.contains(token) {
            return false;
        }
        let Some(url) = &self.url else {
            return !self.command.is_empty()
                && self.transport.is_none()
                && self.headers.is_empty()
                && !self.command.contains(token)
                && !self.args.iter().any(|arg| arg.contains(token));
        };
        if !matches!(self.transport.as_deref(), Some("http" | "sse"))
            || !self.command.is_empty() || !self.args.is_empty() || !self.env.is_empty()
            || self.headers.len() > MAX_MCP_HEADERS
            || url.len() > MAX_MCP_URL_BYTES
            || url.contains(token)
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return false;
        }
        let Some((scheme, rest)) = url.split_once("://") else { return false };
        // A host must follow; userinfo is allowed because some servers take a key in it.
        if !matches!(scheme, "http" | "https") || rest.is_empty() || rest.starts_with(['/', '?', '#']) {
            return false;
        }
        self.headers.iter().all(|(name, value)| {
            !name.is_empty()
                && name.len() <= 128
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                && value.len() <= MAX_MCP_HEADER_VALUE_BYTES
                && !value.chars().any(|c| c == '\r' || c == '\n' || c == '\0')
                && !value.contains(token)
        })
    }

    /// The `mcpServers` entry the Claude SDK takes.
    pub(crate) fn sdk_config(&self) -> Value {
        match (&self.transport, &self.url) {
            (Some(kind), Some(url)) => json!({ "type": kind, "url": url, "headers": self.headers }),
            _ => json!({ "type": "stdio", "command": self.command, "args": self.args, "env": self.env }),
        }
    }
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "McpServer({})", self.name)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProviderRunRequest {
    pub run_id: String,
    pub thread_id: String,
    pub prompt: String,
    pub resume_session_id: Option<String>,
    pub permission_mode: PermissionMode,
    pub mcp_servers: Vec<McpServer>,
    /// The model the person picked; `None` leaves the CLI's own default.
    pub model: Option<String>,
    /// A reasoning level for this thread; `None` leaves the CLI's own default.
    pub reasoning: Option<String>,
    /// Tokens of context at which the CLI compacts the conversation by itself; `None` leaves
    /// the CLI's own default.
    pub auto_compact_tokens: Option<u64>,
    /// The project folder this run works in; `None` for the adapter's own.
    pub project: Option<ProjectLaunch>,
    /// Images this turn carries, checked by Core; a turn's, not the launch's.
    pub images: Vec<crate::turn_images::ProviderImage>,
}

impl ProviderRunRequest {
    /// Where the run works, given where the adapter works otherwise.
    pub(crate) fn working_dir<'a>(&'a self, default: Option<&'a Path>) -> Option<&'a Path> {
        self.project.as_ref().map(|project| project.working_dir.as_path()).or(default)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureKind {
    PermissionDenied,
    ProtocolError,
    ProcessCrashed,
    SpawnFailed,
    #[allow(dead_code)]
    UnsupportedCapability,
    #[allow(dead_code)]
    Cancelled,
}

impl FailureKind {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::PermissionDenied => "permission_denied",
            Self::ProtocolError => "protocol_error",
            Self::ProcessCrashed => "process_crashed",
            Self::SpawnFailed => "spawn_failed",
            Self::UnsupportedCapability => "unsupported_capability",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ProviderEvent {
    SessionBound {
        session_id: String,
    },
    Delta {
        text: String,
    },
    /// How full the provider's context is, as the provider reported it.
    ContextUsage {
        usage: serde_json::Value,
    },
    /// The tokens the turn used, where the provider reports them.
    Usage {
        usage: serde_json::Value,
    },
    /// Something the provider did besides speak: a tool call, its result, thinking.
    Activity {
        event: serde_json::Value,
    },
    Completed {
        session_id: Option<String>,
        output: String,
    },
    Failed {
        kind: FailureKind,
        message: String,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderRejection {
    pub code: &'static str,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DecisionOption {
    pub id: String,
    pub label: String,
    /// Choosing it turns the operation down, whatever the provider calls it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub refuses: bool,
    /// How far a refusal reaches, `once` or `always`, where the provider says it without contradiction.
    /// Only a refusal of the same reach is ever given in the person's place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<&'static str>,
    /// Its id is offered for something else too, so an answer naming it says nothing and is not sent.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ambiguous: bool,
}

/// A provider-originated request that only the person can settle.
#[derive(Clone, Debug)]
pub(crate) struct Decision {
    /// `approval` (answer must be an option id) or `question` (free text allowed).
    pub kind: &'static str,
    pub question: String,
    pub options: Vec<DecisionOption>,
    /// What an approval is about, in words safe to repeat elsewhere: a kind and a program or tool name.
    pub subject: Option<String>,
    /// A digest of the operation asked for, by which Core knows it again; `None` where the request does
    /// not say enough to tell. It is never shown.
    pub operation: Option<String>,
}

/// The programs and tools whose names may be repeated outside a request. Nothing else is: any other
/// word can be a file, a folder, a user's name or a secret.
const PROGRAMS: [&str; 28] = [
    "bash", "cargo", "cmake", "cmd", "curl", "docker", "dotnet", "gh", "git", "go", "gradle", "java", "make", "mvn",
    "node", "npm", "npx", "pip", "pnpm", "powershell", "pwsh", "python", "python3", "rg", "rustc", "rustup", "sh", "yarn",
];
const TOOLS: [&str; 20] = [
    "Bash", "PowerShell", "Read", "Write", "Edit", "MultiEdit", "NotebookEdit", "Glob", "Grep", "WebFetch",
    "WebSearch", "Task", "read", "edit", "delete", "move", "search", "execute", "fetch", "think",
];

/// The listed program a command starts with, by the file name of its first word.
pub(crate) fn program_name(command: &str) -> Option<&'static str> {
    let command = command.trim_start();
    let first = match command.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => command.split_whitespace().next(),
    }?;
    let name = first.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").or_else(|| name.strip_suffix(".cmd")).unwrap_or(&name);
    PROGRAMS.into_iter().find(|known| *known == name)
}

pub(crate) fn tool_name(tool: &str) -> Option<&'static str> {
    TOOLS.into_iter().find(|known| *known == tool)
}

impl Decision {
    /// `name` comes from `program_name` or `tool_name`, so it is one of the listed words.
    pub(crate) fn about(mut self, kind: &str, name: Option<&'static str>) -> Self {
        self.subject = Some(match name {
            Some(name) => format!("{kind} {name}"),
            None => kind.to_owned(),
        });
        self
    }

    /// Whether `value` has anything in it to tell one operation from another.
    pub(crate) fn says_something(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Null => false,
            serde_json::Value::String(text) => !text.trim().is_empty(),
            serde_json::Value::Array(items) => items.iter().any(Self::says_something),
            serde_json::Value::Object(fields) => fields.values().any(Self::says_something),
            _ => true,
        }
    }

    /// `target` holds everything that makes the operation the one it is, `place` the folder it is run in.
    pub(crate) fn of(mut self, provider: &str, kind: &str, place: Option<&std::path::Path>, target: &serde_json::Value) -> Self {
        let whole = serde_json::json!([provider, kind, place, target]).to_string();
        let digest = ring::digest::digest(&ring::digest::SHA256, whole.as_bytes());
        self.operation = Some(digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect());
        self
    }

    pub(crate) fn approval(question: String) -> Self {
        Self {
            kind: "approval",
            subject: None,
            operation: None,
            question,
            options: vec![
                DecisionOption { id: "allow".into(), label: "Allow once".into(), refuses: false, scope: None, ambiguous: false },
                DecisionOption { id: "deny".into(), label: "Deny".into(), refuses: true, scope: Some("once"), ambiguous: false },
            ],
        }
    }
}

pub(crate) struct Answer {
    pub inbox_id: String,
    pub value: String,
}

pub(crate) trait ProviderSink: Send + Sync {
    fn on_process_started(&self, control: Arc<OwnedProcessControl>);
    fn on_event(&self, event: ProviderEvent);
    fn is_cancelled(&self) -> bool;
    /// `Some` for a run of an attempt, where nobody answers: the commands that run unasked. Whatever
    /// else would be asked is refused, not put to anyone.
    fn unattended(&self) -> Option<Vec<String>> {
        None
    }
    /// Blocks until the person answers. `None` when the run is cancelled or Core is stopping.
    fn request_decision(&self, decision: Decision) -> Option<Answer>;
    /// Records whether the answer reached the live provider session.
    fn answer_delivered(&self, answer: &Answer, delivered: bool);
}

pub(crate) trait ProviderAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> &ProviderCapabilities;
    fn execute(&self, request: ProviderRunRequest, sink: &dyn ProviderSink);
    /// A process that takes several turns. `None` for one process per run.
    /// Whether a run of this provider may be in a work place: what it loads from a folder is known.
    fn runs_in_places(&self) -> bool {
        false
    }
    fn open_session(&self, _project: Option<&ProjectLaunch>) -> Option<io::Result<Arc<dyn LiveSession>>> {
        None
    }
}

struct StubUnsupportedAdapter {
    id: String,
    capabilities: ProviderCapabilities,
}

impl ProviderAdapter for StubUnsupportedAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }

    fn execute(&self, _request: ProviderRunRequest, sink: &dyn ProviderSink) {
        sink.on_event(ProviderEvent::Failed {
            kind: FailureKind::UnsupportedCapability,
            message: format!("Provider '{}' is not eligible for launch.", self.id),
        });
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderDescriptor {
    pub id: String,
    pub protocol_family: ProtocolFamily,
    pub verified: bool,
    pub capabilities: ProviderCapabilities,
    pub fallback_route: &'static str,
}

pub(crate) struct ProviderRegistry {
    adapters: BTreeMap<String, Arc<dyn ProviderAdapter>>,
}

impl ProviderRegistry {
    /// The providers a run can be started on.
    pub(crate) fn usable(&self) -> impl Iterator<Item = (&str, &ProviderCapabilities)> {
        self.adapters
            .iter()
            .filter(|(id, adapter)| adapter.capabilities().validate_mandatory(id).is_ok())
            .map(|(id, adapter)| (id.as_str(), adapter.capabilities()))
    }

    pub(crate) fn from_env() -> Result<Self, &'static str> {
        let mut registry = Self::with_defaults();
        let isolated_vault = || {
            database_path::resolve_isolated_vault_root()
                .ok_or("A valid isolated vault is required for native providers.")
        };
        // Native providers work in the configured directory, else in the isolated vault.
        let provider_work_dir = || match env::var_os("GRIMOIRE_CORE_WORK_DIR") {
            Some(raw) => database_path::validate_provider_work_dir(&PathBuf::from(raw)).ok_or(
                "GRIMOIRE_CORE_WORK_DIR must be a safe absolute directory inside the isolated vault or workspaces.",
            ),
            None => isolated_vault(),
        };
        if let Some(bin) = env::var_os("GRIMOIRE_CORE_CODEX_BIN") {
            let bin = database_path::validate_executable_path(&PathBuf::from(bin))
                .ok_or("GRIMOIRE_CORE_CODEX_BIN must be a safe local executable.")?;
            validate_provider_home("CODEX_HOME")?;
            registry.register(Arc::new(AppServerAdapter::codex(bin, provider_work_dir()?)));
        }
        if let Some(bin) = env::var_os("GRIMOIRE_CORE_CLAUDE_BIN") {
            let bin = database_path::validate_executable_path(&PathBuf::from(bin))
                .ok_or("GRIMOIRE_CORE_CLAUDE_BIN must be a safe local executable.")?;
            validate_provider_home("CLAUDE_CONFIG_DIR")?;
            let node = configured_executable("GRIMOIRE_CORE_NODE_BIN")?;
            let worker = configured_executable("GRIMOIRE_CORE_CLAUDE_WORKER")?;
            registry.register(Arc::new(SdkWorkerAdapter::claude(node, worker, bin, provider_work_dir()?)));
        }
        match env::var("GRIMOIRE_CORE_ENABLE_AGY_ACP") {
            Err(env::VarError::NotPresent) => return Ok(registry),
            Ok(value) if value.is_empty() || value == "0" => return Ok(registry),
            Ok(value) if value == "1" => {}
            _ => return Err("Set GRIMOIRE_CORE_ENABLE_AGY_ACP to 0 or 1."),
        }

        let bin_raw = env::var_os("GRIMOIRE_CORE_AGY_BIN")
            .ok_or("Set GRIMOIRE_CORE_AGY_BIN to a valid local executable path.")?;
        let bin_path = database_path::validate_executable_path(&PathBuf::from(bin_raw))
            .ok_or("GRIMOIRE_CORE_AGY_BIN must be a safe local absolute executable path.")?;

        if env::var_os("GRIMOIRE_CORE_WORK_DIR").is_none() {
            return Err("Set GRIMOIRE_CORE_WORK_DIR to the directory Antigravity works in.");
        }
        let work_dir = provider_work_dir()?;

        registry.register(Arc::new(AcpAdapter::real_cli(
            "acp-agy",
            bin_path,
            vec!["acp".to_owned()],
            work_dir,
        )));
        Ok(registry)
    }

    pub(crate) fn with_defaults() -> Self {
        let mut registry = Self {
            adapters: BTreeMap::new(),
        };
        registry.register(Arc::new(AcpAdapter::synthetic()));
        registry.register(Arc::new(AcpAdapter::synthetic_session()));
        registry.register(Arc::new(CliNdjsonAdapter::synthetic()));
        registry.register(Arc::new(AppServerAdapter::synthetic()));
        registry.register(Arc::new(AppServerAdapter::synthetic_session()));
        registry.register(Arc::new(SdkWorkerAdapter::synthetic()));
        registry.register(Arc::new(SyntheticSessionAdapter::new()));
        registry.register(Arc::new(StubUnsupportedAdapter {
            id: "acp-unverified".to_owned(),
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::Acp,
                auth_verified: false,
                supports_cancel: true,
                session_isolation: true,
                supports_resume: true,
                supports_background_tasks: false,
                allowed_permission_modes: vec![PermissionMode::ReadOnly],
            },
        }));
        registry.register(Arc::new(StubUnsupportedAdapter {
            id: "cli-unsupported".to_owned(),
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::CliNdjson,
                auth_verified: true,
                supports_cancel: false,
                session_isolation: false,
                supports_resume: false,
                supports_background_tasks: false,
                allowed_permission_modes: vec![PermissionMode::ReadOnly],
            },
        }));
        registry
    }

    pub(crate) fn register(&mut self, adapter: Arc<dyn ProviderAdapter>) {
        self.adapters.insert(adapter.id().to_owned(), adapter);
    }

    pub(crate) fn get_adapter(&self, provider_id: &str) -> Option<Arc<dyn ProviderAdapter>> {
        self.adapters.get(provider_id).cloned()
    }

    pub(crate) fn list_descriptors(&self) -> Vec<ProviderDescriptor> {
        self.adapters
            .values()
            .map(|adapter| {
                let capabilities = adapter.capabilities();
                let verified = capabilities.validate_mandatory(adapter.id()).is_ok();
                ProviderDescriptor {
                    id: adapter.id().to_owned(),
                    protocol_family: capabilities.protocol,
                    verified,
                    capabilities: capabilities.clone(),
                    fallback_route: if verified { "none" } else { "legacy" },
                }
            })
            .collect()
    }

    pub(crate) fn resolve_and_validate(
        &self,
        provider_id: &str,
        permission_mode_raw: Option<&str>,
        resume_session_id: Option<&str>,
    ) -> Result<(Arc<dyn ProviderAdapter>, PermissionMode), ProviderRejection> {
        let adapter = self
            .adapters
            .get(provider_id)
            .cloned()
            .ok_or_else(|| ProviderRejection {
                code: "unknown_provider",
                message: format!("Provider '{provider_id}' is not registered."),
            })?;
        let capabilities = adapter.capabilities();
        capabilities.validate_mandatory(provider_id)?;

        let mode = match permission_mode_raw {
            Some(raw) => PermissionMode::parse(raw)?,
            None => PermissionMode::WorkspaceWrite,
        };
        if !capabilities.allowed_permission_modes.contains(&mode) {
            return Err(ProviderRejection {
                code: "unsupported_permission_mode",
                message: format!(
                    "Provider '{provider_id}' does not permit permission mode '{}'.",
                    mode.as_str()
                ),
            });
        }
        if resume_session_id.is_some() && !capabilities.supports_resume {
            return Err(ProviderRejection {
                code: "resume_not_supported",
                message: format!("Provider '{provider_id}' does not support session resume."),
            });
        }
        Ok((adapter, mode))
    }
}

fn configured_executable(name: &str) -> Result<PathBuf, &'static str> {
    env::var_os(name)
        .and_then(|path| database_path::validate_executable_path(&PathBuf::from(path)))
        .ok_or("Native provider runtime and worker paths must be safe local files.")
}

fn validate_provider_home(name: &str) -> Result<(), &'static str> {
    // An operational Core uses the person's own settings and sign-in.
    if database_path::operational_vault().is_some() {
        return Ok(());
    }
    env::var_os(name)
        .and_then(|path| database_path::validate_isolated_provider_home(&PathBuf::from(path)))
        .map(|_| ())
        .ok_or("Native providers require a dedicated home below Grimoire-next-dev/config.")
}

/// A sink for a run nobody may be asked about: asking fails the test.
#[cfg(test)]
pub(crate) struct NeverAsked;

#[cfg(test)]
impl ProviderSink for NeverAsked {
    fn on_process_started(&self, _control: Arc<OwnedProcessControl>) {}
    fn on_event(&self, _event: ProviderEvent) {}
    fn is_cancelled(&self) -> bool {
        false
    }
    fn request_decision(&self, decision: Decision) -> Option<Answer> {
        panic!("full access asked the person: {}", decision.question)
    }
    fn answer_delivered(&self, _answer: &Answer, _delivered: bool) {}
}

#[cfg(test)]
impl ProviderRunRequest {
    pub(crate) fn full_access() -> Self {
        Self {
            run_id: "run".into(),
            thread_id: "thread".into(),
            prompt: "prompt".into(),
            resume_session_id: None,
            permission_mode: PermissionMode::FullAccess,
            mcp_servers: Vec::new(),
            model: None,
            reasoning: None,
            auto_compact_tokens: None,
            project: None,
            images: Vec::new(),
        }
    }
}

/// Put between two messages of one turn. A run keeps a turn's prose as one string, and the
/// plugin takes what follows the last of these as the reply.
const MESSAGE_BREAK: &str = "\n\n\u{1e}\n\n";

/// Appends a Codex `item/agentMessage/delta` to the turn's prose, starting a new message
/// where its item differs from the last one's. Returns what was appended.
pub(crate) fn append_message_delta(
    output: &mut String,
    last_item: &mut Option<String>,
    item: Option<&str>,
    delta: &str,
) -> String {
    let next = item.map(ToOwned::to_owned);
    let starts = !output.is_empty() && *last_item != next;
    *last_item = next;
    let text = if starts { format!("{MESSAGE_BREAK}{delta}") } else { delta.to_owned() };
    output.push_str(&text);
    text
}

#[cfg(test)]
mod message_break_tests {
    use super::{append_message_delta, MESSAGE_BREAK};

    #[test]
    fn breaks_only_between_messages() {
        let (mut output, mut last) = (String::new(), None);
        append_message_delta(&mut output, &mut last, Some("a"), "Read");
        append_message_delta(&mut output, &mut last, Some("a"), "ing.");
        assert_eq!(append_message_delta(&mut output, &mut last, Some("b"), "Done."), format!("{MESSAGE_BREAK}Done."));
        assert_eq!(output, format!("Reading.{MESSAGE_BREAK}Done."));
    }
}

#[cfg(test)]
mod mcp_server_tests {
    use super::*;

    fn parse(value: Value) -> McpServer {
        serde_json::from_value(value).expect("a server")
    }

    #[test]
    fn a_remote_server_reaches_claude_as_it_was_described() {
        let http = parse(json!({ "name": "d", "type": "http", "url": "https://h.test/mcp", "headers": { "Authorization": "Bearer t" } }));
        assert!(http.is_valid("tok"));
        assert_eq!(http.sdk_config(), json!({ "type": "http", "url": "https://h.test/mcp", "headers": { "Authorization": "Bearer t" } }));
        let sse = parse(json!({ "name": "s", "type": "sse", "url": "http://127.0.0.1:1/sse" }));
        assert!(sse.is_valid("tok"));
        assert_eq!(sse.sdk_config(), json!({ "type": "sse", "url": "http://127.0.0.1:1/sse", "headers": {} }));
        let stdio = parse(json!({ "name": "l", "command": "node", "args": ["a"] }));
        assert!(stdio.is_valid("tok"));
        assert_eq!(stdio.sdk_config(), json!({ "type": "stdio", "command": "node", "args": ["a"], "env": {} }));
    }

    #[test]
    fn a_server_that_is_not_well_formed_is_refused() {
        for bad in [
            json!({ "name": "d", "type": "http", "url": "ftp://h.test" }),
            json!({ "name": "d", "type": "http", "url": "javascript:alert(1)" }),
            json!({ "name": "d", "type": "http", "url": "https://" }),
            json!({ "name": "d", "type": "http", "url": "https:///path" }),
            json!({ "name": "d", "type": "http", "url": "https://h.test/\u{0000}" }),
            json!({ "name": "d", "type": "stdio", "url": "https://h.test" }),
            json!({ "name": "d", "url": "https://h.test" }),
            json!({ "name": "d", "type": "http", "url": "https://h.test", "command": "x" }),
            json!({ "name": "d", "type": "http", "url": "https://h.test", "env": { "A": "b" } }),
            json!({ "name": "d", "type": "http", "url": "https://h.test", "headers": { "": "b" } }),
            json!({ "name": "d", "type": "http", "url": "https://h.test", "headers": { "A:B": "b" } }),
            json!({ "name": "d", "type": "http", "url": "https://h.test", "headers": { "A": "b\nC: d" } }),
            json!({ "name": "d", "type": "http", "url": "https://h.test/tok" }),
            json!({ "name": "d", "type": "http", "url": "https://h.test", "headers": { "A": "has tok in" } }),
            json!({ "name": "", "command": "node" }),
            json!({ "name": "d", "command": "" }),
            json!({ "name": "d", "command": "node", "headers": { "A": "b" } }),
        ] {
            assert!(!parse(bad.clone()).is_valid("tok"), "{bad}");
        }
        let many = (0..33).map(|i| (format!("H{i}"), "v".to_owned())).collect();
        let crowded = McpServer { headers: many, ..parse(json!({ "name": "d", "type": "http", "url": "https://h.test" })) };
        assert!(!crowded.is_valid("tok"));
    }

    #[test]
    fn a_server_never_appears_in_debug_output() {
        let server = parse(json!({ "name": "d", "type": "http", "url": "https://h.test?key=secret", "headers": { "A": "secret" } }));
        assert!(!format!("{server:?}").contains("secret"));
    }

    #[test]
    fn acp_providers_are_offered_stdio_servers_only() {
        let request = ProviderRunRequest {
            mcp_servers: vec![
                parse(json!({ "name": "d", "type": "http", "url": "https://h.test" })),
                parse(json!({ "name": "l", "command": "node" })),
            ],
            ..ProviderRunRequest::full_access()
        };
        let offered = crate::provider_acp::acp_mcp_servers(&request);
        assert_eq!(offered.as_array().unwrap().len(), 1);
        assert_eq!(offered[0]["name"], "l");
    }
}
