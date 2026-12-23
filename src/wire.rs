use std::fmt;
use std::ops::Deref;

use anyhow::{bail, Context, Result};
use schemars::gen::SchemaGenerator;
use schemars::schema::Schema;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::artifact::sha256_value;

/// A normalized view of a wire response together with the exact payload that
/// produced it. Consumers evaluate the typed view, while reports serialize the
/// original payload so additive fields are not discarded.
#[derive(Clone)]
pub struct Observed<T> {
    normalized: T,
    raw: Value,
}

impl<T> Observed<T> {
    pub fn into_normalized(self) -> T {
        self.normalized
    }
}

#[cfg(test)]
impl<T> Observed<T>
where
    T: Serialize,
{
    pub fn from_normalized(normalized: T) -> Self {
        let raw = serde_json::to_value(&normalized).expect("normalized wire value serializes");
        Self { normalized, raw }
    }
}

impl<T> Deref for Observed<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.normalized
    }
}

impl<T> fmt::Debug for Observed<T>
where
    T: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Observed")
            .field("normalized", &self.normalized)
            .field("raw", &self.raw)
            .finish()
    }
}

impl<T> Serialize for Observed<T> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.raw.serialize(serializer)
    }
}

impl<'de, T> Deserialize<'de> for Observed<T>
where
    T: DeserializeOwned,
{
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Value::deserialize(deserializer)?;
        let normalized = serde_json::from_value(raw.clone()).map_err(serde::de::Error::custom)?;
        Ok(Self { normalized, raw })
    }
}

impl<T> JsonSchema for Observed<T>
where
    T: JsonSchema,
{
    fn schema_name() -> String {
        T::schema_name()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        T::json_schema(generator)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExposeMode {
    #[default]
    AgentTrigger,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct FunctionPolicy {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub expose: ExposeMode,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum MessageInput {
    Text(String),
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct SendOptions {
    /// Provider reasoning effort for the turn, forwarded by the router
    /// (`minimal`|`low`|`medium`|`high`|`xhigh`). Omitted leaves the
    /// provider's own default, which for DeepSeek is thinking on at high.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Provider-native per-call options, namespaced by provider id, e.g.
    /// `{"deepseek": {"thinking": "disabled"}}`. DeepSeek refuses a native
    /// off switch combined with a `thinking_level`, so the two are exclusive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<Value>,
    /// Directory agent profile (`directory::agents::*`) that replaces the
    /// Harness built-in identity; a test's first send names the run's
    /// (`default` when neither the run nor its tests name one). New sessions
    /// only: the Harness refuses it on an existing session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_validation_retries: Option<u32>,
    /// The turn's deliverable (`{"type": "json", "schema": …}`); omitted is
    /// free text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functions: Option<FunctionPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// The session kind every suite-made session carries (`SessionMeta.kind`).
/// The console lists `user` sessions by default, so stamping `e2e` keeps a
/// run's sessions — and the sub-agents the harness spawns under them, which
/// inherit it — out of a person's conversation list.
pub const E2E_SESSION_KIND: &str = "e2e";

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct SessionInit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Stored on creation only; every send site passes [`E2E_SESSION_KIND`].
    /// A harness that predates the field ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SendRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub message: MessageInput,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionInit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<SendOptions>,
    /// The Chat harness that runs the session (`harness::harnesses::list`),
    /// such as `acp-codex` or `claude-code`. `None` is iii, the Harness's own
    /// loop. Another harness reads only the message, the model, the reasoning
    /// effort and the filesystem root of a send: it gets no profile, no
    /// function policy and no budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

impl SendRequest {
    /// A follow-up that names only the session and the message, so the turn
    /// runs on what the session holds (`Scenario::bare_followup` lists what
    /// it does not keep).
    pub fn bare(session_id: &str, message: String) -> Self {
        Self {
            session_id: Some(session_id.to_string()),
            message: MessageInput::Text(message),
            model: None,
            provider: None,
            idempotency_key: None,
            session: None,
            options: None,
            harness: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SendResponsePayload {
    pub session_id: String,
    pub turn_id: String,
    pub accepted: bool,
    #[serde(default)]
    pub merged: Option<bool>,
    #[serde(default)]
    pub queued: Option<bool>,
    #[serde(default)]
    pub deduplicated: Option<bool>,
}

pub type SendResponse = Observed<SendResponsePayload>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    Running,
    AwaitingFunctions,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StatusReportPayload {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub status: TurnStatus,
    pub step: u64,
    pub turn_count: u32,
    /// Verbose only, and absent from the status of another harness's turn,
    /// which has no turn limit: `execute` refuses an iii status without it.
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub pending_function_calls: Vec<String>,
    #[serde(default)]
    pub children: Vec<Value>,
    #[serde(default)]
    pub queued: Vec<Value>,
    #[serde(default)]
    pub expects_wake: bool,
    #[serde(default)]
    pub result_error: Option<String>,
    /// Why the turn ended. Another harness's failed turn gives its reason
    /// here and no `result_error`.
    #[serde(default)]
    pub stop_reason: Option<String>,
    /// Questions to the person the session still waits on. A question ends
    /// the turn of another harness as completed, and its answer opens the
    /// turn that goes on.
    #[serde(default)]
    pub open_asks: u32,
    #[serde(default)]
    pub validation_retries: u32,
    #[serde(default)]
    pub transient_resumes: u32,
}

pub type StatusReport = Observed<StatusReportPayload>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TurnCompletedPayload {
    pub session_id: String,
    pub turn_id: String,
    pub status: TurnStatus,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub result_error: Option<String>,
    /// Questions to the person still open as the turn ended.
    #[serde(default)]
    pub open_asks: u32,
}

pub type TurnCompletedEvent = Observed<TurnCompletedPayload>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SessionTreeNode {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SessionTreePayload {
    pub root_session_id: String,
    pub sessions: Vec<SessionTreeNode>,
    pub complete: bool,
}

pub type SessionTreeResponse = Observed<SessionTreePayload>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StopPayload {
    pub stopping: bool,
}

pub type StopResponse = Observed<StopPayload>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TeardownPayload {
    pub removed: u64,
}

pub type TeardownResponse = Observed<TeardownPayload>;

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct SessionUsageTotals {
    pub sessions: u64,
    pub turns: u64,
    pub function_calls: u64,
    pub function_call_errors: u64,
    #[serde(default)]
    pub validation_retries: Option<u64>,
    #[serde(default)]
    pub transient_resumes: Option<u64>,
    #[serde(default)]
    pub wake_resumes: Option<u64>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_tokens: Option<u64>,
    #[serde(default)]
    pub cache_write_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelUsage>,
}

/// The route of the steps one model generated (`harness::metrics` `by_model`);
/// its counters stay in the raw payload. Empty from a Harness that predates it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelUsage {
    pub provider: String,
    pub model: String,
    pub turns: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SessionUsage {
    pub session_id: String,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    pub depth: u32,
    pub turns: u64,
    pub function_calls: u64,
    pub function_call_errors: u64,
    #[serde(default)]
    pub validation_retries: Option<u64>,
    #[serde(default)]
    pub transient_resumes: Option<u64>,
    #[serde(default)]
    pub wake_resumes: Option<u64>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_tokens: Option<u64>,
    #[serde(default)]
    pub cache_write_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelUsage>,
    #[serde(default)]
    pub context: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SessionMetricsPayload {
    pub root_session_id: String,
    pub complete: bool,
    pub totals: SessionUsageTotals,
    pub by_session: Vec<SessionUsage>,
    #[serde(default)]
    pub traces: Option<Value>,
}

pub type SessionMetricsResponse = Observed<SessionMetricsPayload>;

impl SessionMetricsResponse {
    /// These metrics as complete: the tree of a session another harness runs
    /// is settled once its turn has ended.
    // shortcut: a harness older than the MOT-6289 fix never reports such a
    // session complete; drop this once no supported harness is that old.
    pub fn complete_at_turn_end(mut self) -> Self {
        self.normalized.complete = true;
        self.raw["complete"] = true.into();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CatalogModelPayload {
    pub id: String,
    pub provider: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    #[serde(default)]
    pub supports_tools: Option<bool>,
    #[serde(default)]
    pub supports_vision: Option<bool>,
    /// Per-token pricing. Absent for subscription-billed models (Claude Code,
    /// Copilot), which is what makes a cost cap unenforceable.
    #[serde(default)]
    pub pricing: Option<Value>,
}

pub type Model = Observed<CatalogModelPayload>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FunctionContractEvidence {
    pub function_id: String,
    pub request_schema: Value,
    pub response_schema: Value,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ControlPlaneEvidence {
    pub functions: Vec<FunctionContractEvidence>,
}

#[derive(Clone, Copy)]
enum JsonType {
    Any,
    Array,
    Boolean,
    Integer,
    Object,
    String,
}

impl JsonType {
    fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Array => "array",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Object => "object",
            Self::String => "string",
        }
    }
}

#[derive(Clone, Copy)]
struct SchemaField {
    path: &'static str,
    kind: JsonType,
    required: bool,
}

#[derive(Clone, Copy)]
struct FunctionRequirement {
    function_id: &'static str,
    request: &'static [SchemaField],
    response: &'static [SchemaField],
}

const SEND_REQUEST: &[SchemaField] = &[
    SchemaField {
        path: "message",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "session_id",
        kind: JsonType::String,
        required: false,
    },
    SchemaField {
        path: "model",
        kind: JsonType::String,
        required: false,
    },
    SchemaField {
        path: "provider",
        kind: JsonType::String,
        required: false,
    },
    SchemaField {
        path: "idempotency_key",
        kind: JsonType::String,
        required: false,
    },
    SchemaField {
        path: "session",
        kind: JsonType::Object,
        required: false,
    },
    SchemaField {
        path: "options",
        kind: JsonType::Object,
        required: false,
    },
    SchemaField {
        path: "options.max_turns",
        kind: JsonType::Integer,
        required: false,
    },
    SchemaField {
        path: "options.max_output_tokens",
        kind: JsonType::Integer,
        required: false,
    },
    SchemaField {
        path: "options.max_total_tokens",
        kind: JsonType::Integer,
        required: false,
    },
    SchemaField {
        path: "options.functions",
        kind: JsonType::Object,
        required: false,
    },
    SchemaField {
        path: "options.functions.allow",
        kind: JsonType::Array,
        required: false,
    },
    SchemaField {
        path: "options.functions.deny",
        kind: JsonType::Array,
        required: false,
    },
    SchemaField {
        path: "options.metadata",
        kind: JsonType::Any,
        required: false,
    },
];

const SEND_RESPONSE: &[SchemaField] = &[
    SchemaField {
        path: "session_id",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "turn_id",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "accepted",
        kind: JsonType::Boolean,
        required: true,
    },
];

const SESSION_REQUEST: &[SchemaField] = &[SchemaField {
    path: "session_id",
    kind: JsonType::String,
    required: true,
}];

const STATUS_REQUEST: &[SchemaField] = &[
    SESSION_REQUEST[0],
    SchemaField {
        path: "verbose",
        kind: JsonType::Boolean,
        required: false,
    },
];

const STATUS_RESPONSE: &[SchemaField] = &[
    SchemaField {
        path: "session_id",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "turn_id",
        kind: JsonType::String,
        required: false,
    },
    SchemaField {
        path: "status",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "step",
        kind: JsonType::Integer,
        required: true,
    },
    SchemaField {
        path: "turn_count",
        kind: JsonType::Integer,
        required: true,
    },
    SchemaField {
        path: "max_turns",
        kind: JsonType::Integer,
        required: false,
    },
    SchemaField {
        path: "pending_function_calls",
        kind: JsonType::Array,
        required: false,
    },
    SchemaField {
        path: "children",
        kind: JsonType::Array,
        required: true,
    },
    SchemaField {
        path: "queued",
        kind: JsonType::Array,
        required: false,
    },
    SchemaField {
        path: "expects_wake",
        kind: JsonType::Boolean,
        required: false,
    },
];

const ROOT_SESSION_REQUEST: &[SchemaField] = &[SchemaField {
    path: "root_session_id",
    kind: JsonType::String,
    required: true,
}];

const TREE_RESPONSE: &[SchemaField] = &[
    SchemaField {
        path: "root_session_id",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "sessions",
        kind: JsonType::Array,
        required: true,
    },
    SchemaField {
        path: "sessions[].session_id",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "complete",
        kind: JsonType::Boolean,
        required: true,
    },
];

const METRICS_RESPONSE: &[SchemaField] = &[
    SchemaField {
        path: "root_session_id",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "complete",
        kind: JsonType::Boolean,
        required: true,
    },
    SchemaField {
        path: "totals.sessions",
        kind: JsonType::Integer,
        required: true,
    },
    SchemaField {
        path: "totals.turns",
        kind: JsonType::Integer,
        required: true,
    },
    SchemaField {
        path: "totals.function_calls",
        kind: JsonType::Integer,
        required: true,
    },
    SchemaField {
        path: "totals.function_call_errors",
        kind: JsonType::Integer,
        required: true,
    },
    SchemaField {
        path: "by_session",
        kind: JsonType::Array,
        required: true,
    },
    SchemaField {
        path: "by_session[].session_id",
        kind: JsonType::String,
        required: true,
    },
    SchemaField {
        path: "by_session[].depth",
        kind: JsonType::Integer,
        required: true,
    },
];

const STOP_RESPONSE: &[SchemaField] = &[SchemaField {
    path: "stopping",
    kind: JsonType::Boolean,
    required: true,
}];

const TEARDOWN_RESPONSE: &[SchemaField] = &[SchemaField {
    path: "removed",
    kind: JsonType::Integer,
    required: true,
}];

const OBSERVERS_LIST_REQUEST: &[SchemaField] = &[SchemaField {
    path: "session_id",
    kind: JsonType::String,
    required: false,
}];

const OBSERVERS_LIST_RESPONSE: &[SchemaField] = &[
    SchemaField {
        path: "observers",
        kind: JsonType::Array,
        required: true,
    },
    SchemaField {
        path: "observers[].observer_id",
        kind: JsonType::String,
        required: true,
    },
];

const CONTROL_PLANE: &[FunctionRequirement] = &[
    FunctionRequirement {
        function_id: "harness::send",
        request: SEND_REQUEST,
        response: SEND_RESPONSE,
    },
    FunctionRequirement {
        function_id: "harness::status",
        request: STATUS_REQUEST,
        response: STATUS_RESPONSE,
    },
    FunctionRequirement {
        function_id: "harness::session-tree",
        request: ROOT_SESSION_REQUEST,
        response: TREE_RESPONSE,
    },
    FunctionRequirement {
        function_id: "harness::metrics",
        request: ROOT_SESSION_REQUEST,
        response: METRICS_RESPONSE,
    },
    FunctionRequirement {
        function_id: "harness::stop",
        request: SESSION_REQUEST,
        response: STOP_RESPONSE,
    },
    FunctionRequirement {
        function_id: "harness::teardown",
        request: ROOT_SESSION_REQUEST,
        response: TEARDOWN_RESPONSE,
    },
    FunctionRequirement {
        function_id: "harness::observers::list",
        request: OBSERVERS_LIST_REQUEST,
        response: OBSERVERS_LIST_RESPONSE,
    },
];

pub fn control_plane_function_ids() -> impl Iterator<Item = &'static str> {
    CONTROL_PLANE
        .iter()
        .map(|requirement| requirement.function_id)
}

pub fn validate_control_plane(raw: &Value) -> Result<ControlPlaneEvidence> {
    let functions = raw
        .get("functions")
        .and_then(Value::as_array)
        .context("engine::functions::info response is missing functions[]")?;

    let mut observed = Vec::with_capacity(CONTROL_PLANE.len());
    for requirement in CONTROL_PLANE {
        let detail = functions
            .iter()
            .find(|entry| {
                entry.get("function_id").and_then(Value::as_str) == Some(requirement.function_id)
            })
            .with_context(|| {
                format!(
                    "engine::functions::info omitted required function {}",
                    requirement.function_id
                )
            })?;
        if let Some(error) = detail.get("error").and_then(Value::as_str) {
            bail!(
                "required function {} is unavailable: {error}",
                requirement.function_id
            );
        }
        validate_schema(detail, "request_schema", requirement.request)
            .with_context(|| format!("{} request contract", requirement.function_id))?;
        validate_schema(detail, "response_schema", requirement.response)
            .with_context(|| format!("{} response contract", requirement.function_id))?;
        let request_schema = detail["request_schema"].clone();
        let response_schema = detail["response_schema"].clone();
        let sha256 = sha256_value(&serde_json::json!({
            "request_schema": request_schema,
            "response_schema": response_schema,
        }))?;
        observed.push(FunctionContractEvidence {
            function_id: requirement.function_id.to_string(),
            request_schema,
            response_schema,
            sha256,
        });
    }
    Ok(ControlPlaneEvidence {
        functions: observed,
    })
}

fn validate_schema(detail: &Value, key: &str, fields: &[SchemaField]) -> Result<()> {
    let root = detail.get(key).with_context(|| format!("missing {key}"))?;
    if !root.is_object() {
        bail!("{key} is not a JSON Schema object");
    }
    for field in fields {
        let schema = schema_at_path(root, field.path)
            .with_context(|| format!("schema is missing field {}", field.path))?;
        if !schema_accepts_type(root, schema, field.kind) {
            bail!(
                "field {} does not accept expected JSON type {}",
                field.path,
                field.kind.name()
            );
        }
        if field.required && !schema_marks_required(root, field.path) {
            bail!("field {} is no longer required", field.path);
        }
    }
    Ok(())
}

fn schema_at_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = schema_variant(root, root)?;
    for segment in path.split('.') {
        let (name, descend_array) = segment
            .strip_suffix("[]")
            .map_or((segment, false), |name| (name, true));
        current = schema_variant(root, current)?
            .get("properties")?
            .get(name)?;
        if descend_array {
            current = schema_variant(root, current)?.get("items")?;
        }
    }
    schema_variant(root, current)
}

fn names_required(schema: &Value, name: &str) -> bool {
    schema
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| required.iter().any(|field| field.as_str() == Some(name)))
}

/// The branches of a combinator that only CONSTRAINS — each carrying
/// `required` and no shape of its own.
///
/// A field named by one of those branches is still one the caller can always
/// send and have accepted: `harness::metrics` publishes
/// `oneOf: [{required: [root_session_id]}, {required: [session_id]}]` beside
/// its properties, which is "exactly one of these two spellings", and sending
/// `root_session_id` satisfies it (MOT-4740). Reading only the object's own
/// `required` there reports a contract that demands a session id as demanding
/// nothing.
fn constraint_branches(schema: &Value) -> impl Iterator<Item = &Value> {
    ["allOf", "anyOf", "oneOf"]
        .into_iter()
        .filter_map(move |combinator| schema.get(combinator).and_then(Value::as_array))
        .flatten()
        .filter(|branch| branch.get("properties").is_none())
}

fn schema_marks_required(root: &Value, path: &str) -> bool {
    let mut current = match schema_variant(root, root) {
        Some(schema) => schema,
        None => return false,
    };
    let mut segments = path.split('.').peekable();
    while let Some(segment) = segments.next() {
        let (name, descend_array) = segment
            .strip_suffix("[]")
            .map_or((segment, false), |name| (name, true));
        let Some(container) = schema_variant(root, current) else {
            return false;
        };
        if segments.peek().is_none() {
            return names_required(container, name)
                || constraint_branches(container).any(|branch| names_required(branch, name));
        }
        let Some(mut property) = container
            .get("properties")
            .and_then(|value| value.get(name))
        else {
            return false;
        };
        if descend_array {
            let Some(items) = schema_variant(root, property).and_then(|value| value.get("items"))
            else {
                return false;
            };
            property = items;
        }
        current = property;
    }
    false
}

fn schema_variant<'a>(root: &'a Value, schema: &'a Value) -> Option<&'a Value> {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return root
            .pointer(reference.strip_prefix('#')?)
            .and_then(|resolved| {
                if std::ptr::eq(resolved, schema) {
                    Some(resolved)
                } else {
                    schema_variant(root, resolved)
                }
            });
    }
    for combinator in ["allOf", "anyOf", "oneOf"] {
        if let Some(options) = schema.get(combinator).and_then(Value::as_array) {
            // A combinator that only CONSTRAINS — branches carrying `required`
            // and nothing else, the standard way to say "exactly one of these
            // keys" — sits BESIDE the object's own `properties`. Descending
            // into a branch there throws the properties away and every field
            // reads as missing. `harness::metrics` publishes exactly that
            // shape for its `root_session_id` / `session_id` pair.
            if schema.get("properties").is_some()
                && options
                    .iter()
                    .all(|candidate| candidate.get("properties").is_none())
            {
                break;
            }
            if let Some(candidate) = options.iter().find(|candidate| {
                !matches!(candidate.get("type").and_then(Value::as_str), Some("null"))
            }) {
                return schema_variant(root, candidate);
            }
        }
    }
    Some(schema)
}

fn schema_accepts_type(root: &Value, schema: &Value, expected: JsonType) -> bool {
    if matches!(expected, JsonType::Any) || schema == &Value::Bool(true) {
        return true;
    }
    let expected = expected.name();
    let Some(schema) = schema_variant(root, schema) else {
        return false;
    };
    match schema.get("type") {
        Some(Value::String(kind)) => kind == expected,
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind.as_str() == Some(expected)),
        _ if expected == "object" => schema.get("properties").is_some(),
        _ if expected == "array" => schema.get("items").is_some(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `harness::metrics` says "exactly one of root_session_id / session_id"
    // the standard way: a `oneOf` of bare `required` branches beside the
    // object's own `properties`. Descending into the first branch loses the
    // properties and every field reads as missing, which failed the whole
    // preflight against a perfectly valid contract (MOT-4740).
    #[test]
    fn a_constraint_only_combinator_keeps_the_objects_own_properties() {
        let schema = serde_json::json!({
            "type": "object",
            "oneOf": [
                { "required": ["root_session_id"] },
                { "required": ["session_id"] }
            ],
            "properties": {
                "root_session_id": { "type": "string" },
                "session_id": { "type": "string" }
            }
        });
        for field in ["root_session_id", "session_id"] {
            let found =
                schema_at_path(&schema, field).unwrap_or_else(|| panic!("{field} must resolve"));
            assert_eq!(found.get("type").and_then(Value::as_str), Some("string"));
        }
        // Either spelling is one the caller can always send and have
        // accepted, so both read as required; a field in neither does not.
        assert!(schema_marks_required(&schema, "root_session_id"));
        assert!(schema_marks_required(&schema, "session_id"));
        assert!(!schema_marks_required(&schema, "nothing_named_this"));
    }

    // A combinator whose branches DO carry shape is still a type union: keep
    // descending, or an optional-object field stops resolving.
    #[test]
    fn a_shape_bearing_combinator_is_still_followed() {
        let schema = serde_json::json!({
            "anyOf": [
                { "type": "null" },
                { "type": "object", "properties": { "inner": { "type": "string" } } }
            ]
        });
        let found = schema_at_path(&schema, "inner").expect("inner must resolve");
        assert_eq!(found.get("type").and_then(Value::as_str), Some("string"));
    }

    #[test]
    fn current_harness_catalog_satisfies_the_runner_contract() {
        let raw = serde_json::json!({
            "functions": [
                schema_fixture(include_str!("../tests/golden/schemas/harness.send.json")),
                schema_fixture(include_str!("../tests/golden/schemas/harness.status.json")),
                schema_fixture(include_str!(
                    "../tests/golden/schemas/harness.session-tree.json"
                )),
                schema_fixture(include_str!("../tests/golden/schemas/harness.metrics.json")),
                schema_fixture(include_str!("../tests/golden/schemas/harness.stop.json")),
                schema_fixture(include_str!(
                    "../tests/golden/schemas/harness.teardown.json"
                )),
                schema_fixture(include_str!(
                    "../tests/golden/schemas/harness.observers.list.json"
                )),
            ]
        });
        validate_control_plane(&raw).unwrap();

        // Every native run lists the session tree's observer bindings.
        let mut without_bindings = raw;
        without_bindings["functions"].as_array_mut().unwrap().pop();
        let error = validate_control_plane(&without_bindings).unwrap_err();
        assert!(error.to_string().contains("harness::observers::list"));
    }

    #[test]
    fn status_contract_requires_verbose_support_and_typed_fields() {
        let status = schema_fixture(include_str!("../tests/golden/schemas/harness.status.json"));
        validate_schema(&status, "request_schema", STATUS_REQUEST).unwrap();
        validate_schema(&status, "response_schema", STATUS_RESPONSE).unwrap();

        let mut invalid = status.clone();
        invalid["request_schema"]["properties"]["verbose"]["type"] = "string".into();
        assert!(validate_schema(&invalid, "request_schema", STATUS_REQUEST)
            .unwrap_err()
            .to_string()
            .contains("verbose"));

        let mut invalid = status.clone();
        invalid["response_schema"]["definitions"]["StatusReport"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("max_turns");
        assert!(
            validate_schema(&invalid, "response_schema", STATUS_RESPONSE)
                .unwrap_err()
                .to_string()
                .contains("max_turns")
        );

        let mut invalid = status;
        invalid["response_schema"]["definitions"]["StatusReport"]["required"]
            .as_array_mut()
            .unwrap()
            .retain(|field| field != "step");
        assert!(
            validate_schema(&invalid, "response_schema", STATUS_RESPONSE)
                .unwrap_err()
                .to_string()
                .contains("step")
        );
    }

    #[test]
    fn status_report_keeps_verbose_counters_and_reads_one_without_a_turn_limit() {
        let mut fixtures: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/contracts/valid-responses.json"
        ))
        .unwrap();
        let status = &mut fixtures["status"];
        status["validation_retries"] = 2.into();
        status["transient_resumes"] = 3.into();
        let report: StatusReport = serde_json::from_value(status.clone()).unwrap();
        assert_eq!(report.validation_retries, 2);
        assert_eq!(report.transient_resumes, 3);
        assert_eq!(serde_json::to_value(report).unwrap(), *status);

        // Another harness's turn has no limit to report; `execute` refuses
        // such a status from iii, where it means a lean report.
        status.as_object_mut().unwrap().remove("max_turns");
        let report: StatusReport = serde_json::from_value(status.clone()).unwrap();
        assert_eq!(report.max_turns, None);
    }

    #[test]
    fn a_send_names_its_harness_only_when_it_is_not_iii() {
        let mut send = SendRequest::bare("e2e_run", "Hello.".into());
        assert!(serde_json::to_value(&send)
            .unwrap()
            .get("harness")
            .is_none());
        send.harness = Some("acp-codex".into());
        assert_eq!(serde_json::to_value(&send).unwrap()["harness"], "acp-codex");
    }

    #[test]
    fn metrics_settled_by_the_turn_end_read_complete_in_the_report_too() {
        let metrics: SessionMetricsResponse = serde_json::from_value(serde_json::json!({
            "root_session_id": "s", "complete": false, "by_session": [],
            "totals": {"sessions": 1, "turns": 1, "function_calls": 0, "function_call_errors": 0},
        }))
        .unwrap();
        let settled = metrics.complete_at_turn_end();
        assert!(settled.complete);
        assert_eq!(serde_json::to_value(&settled).unwrap()["complete"], true);
    }

    #[test]
    fn session_init_carries_the_e2e_kind_on_the_wire() {
        let init = serde_json::to_value(SessionInit {
            title: Some("Harness E2E: probe".into()),
            kind: Some(E2E_SESSION_KIND.into()),
            metadata: None,
        })
        .unwrap();
        // The exact string session-manager's `SessionKind` accepts: `e2e`,
        // never `e2_e` or `E2E`.
        assert_eq!(init["kind"], "e2e");
        assert!(init.get("metadata").is_none());
        let bare = serde_json::to_value(SessionInit::default()).unwrap();
        assert!(bare.get("kind").is_none());
    }

    #[test]
    fn a_bare_follow_up_names_only_the_session_and_the_message() {
        let bare = serde_json::to_value(SendRequest::bare("e2e_run", "Again.".into())).unwrap();
        assert_eq!(
            bare,
            serde_json::json!({"session_id": "e2e_run", "message": "Again."})
        );
    }

    #[test]
    fn send_options_encode_the_validation_retry_cap_only_when_configured() {
        let configured = serde_json::to_value(SendOptions {
            max_validation_retries: Some(2),
            max_cost_usd: Some(5.0),
            ..SendOptions::default()
        })
        .unwrap();
        assert_eq!(configured["max_validation_retries"], 2);
        assert_eq!(configured["max_cost_usd"], 5.0);

        let defaulted = serde_json::to_value(SendOptions::default()).unwrap();
        assert!(defaulted.get("max_validation_retries").is_none());
        assert!(defaulted.get("max_cost_usd").is_none());
    }

    #[test]
    fn response_types_decode_the_valid_contract_fixture() {
        let fixtures: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/contracts/valid-responses.json"
        ))
        .unwrap();
        let send: SendResponse = serde_json::from_value(fixtures["send"].clone()).unwrap();
        let status: StatusReport = serde_json::from_value(fixtures["status"].clone()).unwrap();
        let tree: SessionTreeResponse =
            serde_json::from_value(fixtures["session_tree"].clone()).unwrap();
        let metrics: SessionMetricsResponse =
            serde_json::from_value(fixtures["metrics"].clone()).unwrap();
        let stop: StopResponse = serde_json::from_value(fixtures["stop"].clone()).unwrap();
        let teardown: TeardownResponse =
            serde_json::from_value(fixtures["teardown"].clone()).unwrap();

        assert!(send.accepted);
        assert_eq!(status.status, TurnStatus::Completed);
        assert!(tree.complete);
        assert_eq!(metrics.totals.sessions, 1);
        assert!(stop.stopping);
        assert_eq!(teardown.removed, 0);
    }

    #[test]
    fn response_types_accept_additive_fields_and_preserve_the_raw_payload() {
        let fixtures: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/contracts/additive-responses.json"
        ))
        .unwrap();
        let response: SendResponse = serde_json::from_value(fixtures["send"].clone()).unwrap();
        assert!(response.accepted);
        assert_eq!(serde_json::to_value(&response).unwrap(), fixtures["send"]);

        let metrics: SessionMetricsResponse =
            serde_json::from_value(fixtures["metrics"].clone()).unwrap();
        assert_eq!(metrics.totals.turns, 1);
        assert_eq!(serde_json::to_value(&metrics).unwrap(), fixtures["metrics"]);
    }

    #[test]
    fn turn_completed_event_ignores_unknown_fields_and_keeps_raw() {
        let raw = serde_json::json!({
            "session_id": "e2e_root",
            "turn_id": "turn-1",
            "status": "completed",
            "terminal": true,
            "timestamp": 1_700_000_000_000i64,
            "parent_session_id": "parent",
            "result": { "text": "ok" },
            "extra_consumer_field": { "nested": true }
        });
        let event: TurnCompletedEvent = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(event.session_id, "e2e_root");
        assert_eq!(event.turn_id, "turn-1");
        assert_eq!(event.status, TurnStatus::Completed);
        assert!(event.terminal);
        assert_eq!(event.result_error, None);
        assert_eq!(serde_json::to_value(&event).unwrap(), raw);
    }

    #[test]
    fn response_types_reject_missing_or_invalid_required_fields() {
        let fixtures: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/contracts/incompatible-responses.json"
        ))
        .unwrap();
        let missing = serde_json::from_value::<SendResponse>(fixtures["send"].clone())
            .unwrap_err()
            .to_string();
        assert!(missing.contains("accepted"), "unexpected error: {missing}");

        let invalid = serde_json::from_value::<SessionMetricsResponse>(fixtures["metrics"].clone())
            .unwrap_err()
            .to_string();
        assert!(
            invalid.contains("expected u64"),
            "unexpected error: {invalid}"
        );
    }

    #[test]
    fn preflight_reports_an_incompatible_schema_field() {
        let mut send = schema_fixture(include_str!("../tests/golden/schemas/harness.send.json"));
        send["response_schema"]["properties"]["accepted"]["type"] =
            Value::String("string".to_string());
        let raw = serde_json::json!({
            "functions": [
                send,
                schema_fixture(include_str!("../tests/golden/schemas/harness.status.json")),
                schema_fixture(include_str!(
                    "../tests/golden/schemas/harness.session-tree.json"
                )),
                schema_fixture(include_str!("../tests/golden/schemas/harness.metrics.json")),
                schema_fixture(include_str!("../tests/golden/schemas/harness.stop.json")),
                schema_fixture(include_str!(
                    "../tests/golden/schemas/harness.teardown.json"
                )),
                schema_fixture(include_str!(
                    "../tests/golden/schemas/harness.observers.list.json"
                )),
            ]
        });
        let error = format!("{:#}", validate_control_plane(&raw).unwrap_err());
        assert!(error.contains("accepted"), "unexpected error: {error}");
        assert!(error.contains("boolean"), "unexpected error: {error}");
    }

    fn schema_fixture(source: &str) -> Value {
        let mut fixture: Value = serde_json::from_str(source).unwrap();
        fixture["worker_name"] = Value::String("harness".to_string());
        fixture
    }
}
