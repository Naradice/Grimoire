use crate::process_ownership::OwnedProcessControl;
use crate::provider_acp::AcpAdapter;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(crate) enum ProtocolFamily {
    Acp,
    SdkStream,
    AppServer,
    CliNdjson,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PermissionMode {
    ReadOnly,
    WorkspaceWrite,
    ApprovalRequired,
}

impl PermissionMode {
    pub(crate) fn parse(value: &str) -> Result<Self, ProviderRejection> {
        match value {
            "read_only" => Ok(Self::ReadOnly),
            "workspace_write" => Ok(Self::WorkspaceWrite),
            "approval_required" => Ok(Self::ApprovalRequired),
            _ => Err(ProviderRejection {
                code: "unsupported_permission_mode",
                message: format!("Permission mode '{value}' is not allowed."),
            }),
        }
    }

    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::ApprovalRequired => "approval_required",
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

#[derive(Clone, Debug)]
pub(crate) struct ProviderRunRequest {
    pub run_id: String,
    pub thread_id: String,
    pub prompt: String,
    pub resume_session_id: Option<String>,
    pub permission_mode: PermissionMode,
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

pub(crate) trait ProviderSink: Send + Sync {
    fn on_process_started(&self, control: Arc<OwnedProcessControl>);
    fn on_event(&self, event: ProviderEvent);
    fn is_cancelled(&self) -> bool;
}

pub(crate) trait ProviderAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> &ProviderCapabilities;
    fn execute(&self, request: ProviderRunRequest, sink: &dyn ProviderSink);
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

pub(crate) struct ProviderRegistry {
    adapters: BTreeMap<String, Arc<dyn ProviderAdapter>>,
}

impl ProviderRegistry {
    pub(crate) fn with_defaults() -> Self {
        let mut registry = Self {
            adapters: BTreeMap::new(),
        };
        registry.register(Arc::new(AcpAdapter::synthetic()));
        registry.register(Arc::new(StubUnsupportedAdapter {
            id: "acp-unverified".to_owned(),
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::Acp,
                auth_verified: false,
                supports_cancel: true,
                session_isolation: true,
                supports_resume: true,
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
                allowed_permission_modes: vec![PermissionMode::ReadOnly],
            },
        }));
        registry
    }

    pub(crate) fn register(&mut self, adapter: Arc<dyn ProviderAdapter>) {
        self.adapters.insert(adapter.id().to_owned(), adapter);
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
