use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A local owner setting, never included in model context or task history.
#[derive(Debug, Serialize)]
pub struct TrustedProject {
    pub id: String,
    pub path: String,
    #[serde(skip)]
    pub identity: String,
}

// Keep the database and IPC spellings identical.
macro_rules! text_enum {
    ($ty:ident { $($variant:ident => $name:literal),+ }) => {
        #[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
        pub enum $ty { $(#[serde(rename = $name)] $variant),+ }
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }
        }
        impl ToSql for $ty {
            fn to_sql(&self, a: Assign) -> rusqlite::Result<()> {
                self.as_str().to_sql(a)
            }
        }
        impl FromSql for $ty {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                match value.as_str()? {
                    $($name => Ok(Self::$variant),)+
                    _ => Err(FromSqlError::InvalidType)
                }
            }
        }
    };
}

text_enum!(Protocol { Openai => "openai", OpenaiChat => "openai_chat", Claude => "claude" });
text_enum!(CodexSource { Bundled => "bundled", Local => "local" });
// Legacy means pre-v5 behavior, including the existing guidance rules.
// It is never an alias for a current Codex preset.
text_enum!(CodexMode { Legacy => "legacy", AutoReview => "auto_review", Manual => "manual", FullAccess => "full_access" });
text_enum!(Backend { Responses => "responses", Codex => "codex", Claude => "claude", Opencode => "opencode" });
text_enum!(Phase { Standard => "standard", Planning => "planning", Leaf => "leaf", Summarizing => "summarizing" });
text_enum!(Status { Queued => "queued", Running => "running", Waiting => "waiting", Succeeded => "succeeded", Failed => "failed", Cancelled => "cancelled", Interrupted => "interrupted" });
text_enum!(MemoryState { Pending => "pending", Retained => "retained", Retired => "retired" });

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Assistant {
    pub id: String,
    pub root_id: String,
    pub parent_id: Option<String>,
    pub creator_id: Option<String>,
    pub name: String,
    pub deletable: bool,
    pub service_id: Option<String>,
    pub created_at: i64,
    pub deleted_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    pub url: String,
    pub models: Vec<String>,
    pub custom_models: Vec<String>,
    pub default_model: String,
    pub is_default: bool,
}

impl Provider {
    pub fn has_model(&self, model: &str) -> bool {
        self.models
            .iter()
            .chain(&self.custom_models)
            .any(|m| m == model)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub provider_id: Option<String>,
    pub protocol: Protocol,
    pub id: String,
    pub root_id: String,
    pub url: String,
    pub model: String,
    pub allow_delegation: bool,
    pub configured: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub assistant_id: String,
    pub service_id: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub root_id: String,
    pub assistant_id: String,
    pub initiator_id: Option<String>,
    pub parent_id: Option<String>,
    pub session_id: Option<String>,
    pub service_id: Option<String>,
    pub backend: Backend,
    pub phase: Phase,
    pub project: bool,
    pub autonomous: bool,
    pub codex_mode: CodexMode,
    pub assistant_interaction: bool,
    pub prompt: String,
    pub status: Status,
    pub result: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub id: String,
    pub assistant_id: String,
    pub task_id: Option<String>,
    pub body: String,
    pub state: MemoryState,
    pub created_at: i64,
    pub confirmed_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub seq: i64,
    pub task_id: String,
    pub assistant_id: String,
    pub kind: String,
    pub detail: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub providers: Vec<Provider>,
    pub assistants: Vec<Assistant>,
    pub services: Vec<Service>,
    pub sessions: Vec<Session>,
    pub tasks: Vec<Task>,
    pub memories: Vec<Memory>,
    pub events: Vec<Event>,
}

// Runtime-only values are never serialized into an IPC reply or debug trace.
#[derive(Clone)]
pub struct Lease {
    pub task: Task,
    pub(crate) token: String,
    pub(crate) tree_id: String,
}

impl Lease {
    /// The exact owner submission that originated this assignment.
    pub fn tree_id(&self) -> &str {
        &self.tree_id
    }
}

pub struct RuntimeProvider {
    pub provider: Provider,
    pub credential_ref: String,
}

pub struct RuntimeService {
    pub service: Service,
    pub credential_ref: String,
}

pub struct Context {
    pub service: RuntimeService,
    pub history: Vec<Value>,
    pub memories: Vec<Memory>,
    pub round: usize,
}

pub enum Action {
    CreateChild {
        name: String,
    },
    ListChildren,
    DeleteChild {
        assistant_id: String,
    },
    Delegate {
        assistant_id: String,
        prompt: String,
    },
    DelegateBatch {
        /// (assistant ID, prompt) pairs, in the requested reporting order.
        tasks: Vec<(String, String)>,
    },
    TaskStatus {
        task_id: String,
    },
    SuggestMemory {
        body: String,
    },
    SearchMemory {
        query: String,
    },
    Reject {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Continue,
    Waiting,
}

/// Owner-selected at submission. The grant, if any, is an opaque host nonce.
#[derive(Default)]
pub struct ReviewOptions<'a> {
    pub autonomous: bool,
    pub grant: Option<&'a str>,
}

/// Host-only. A node not assigned work in this tree has no task context.
pub struct ReviewNode {
    pub assistant_id: String,
    pub prompt: Option<String>,
    pub same_service: bool,
}
