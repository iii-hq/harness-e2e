//! The prompt surface a run starts from and the Harness configuration it runs
//! under, audited without a model call. [`preflight`] reads the stack before
//! the subject's first send and refuses a run whose Harness is not ready or is
//! not configured the way the regression measures it. [`collect`] reads each
//! session's frozen prompt, turn record and stored prompt body once the turn
//! finished, and [`violations`] judges them as Harness invariants.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::{function_ids, E2eContext};
use crate::harness_invariants::{HarnessInvariant, HarnessViolation};
use crate::report::E2eRunReport;
use crate::suite::SubjectConfig;

/// A Harness function or event the stack does not serve (yet).
pub const HARNESS_NOT_READY: &str = "harness_not_ready";
/// A Harness configured or registered unlike the one the regression measures.
pub const HARNESS_MISCONFIGURED: &str = "harness_misconfigured";

const DEFAULT_IDENTITY_PREFIX: &str = "You are an iii agent worker.";
/// Below this many words a prompt may leave the language unpinned: the
/// Harness pins it only at 0.8 detector confidence, which short text misses
/// (the onboarding tour opens with "hey"). Every stored English prompt this
/// long pinned English.
const LANGUAGE_MIN_WORDS: usize = 20;

/// `register` in the Harness's `functions/mod.rs`: on the agent catalog.
const PUBLIC_FUNCTIONS: [&str; 9] = [
    "harness::spawn",
    "harness::ask",
    "harness::observe",
    "harness::unobserve",
    "harness::status",
    "harness::session-tree",
    "harness::metrics",
    "harness::observers::list",
    "harness::observers::dispose",
];
/// `register_internal` (and trace-hidden) there: registered, off the catalog.
const INTERNAL_FUNCTIONS: [&str; 24] = [
    "harness::delete-session-tree",
    "harness::delete-session-tree-status",
    "harness::delete-session-tree-run",
    "harness::send",
    "harness::compact",
    "harness::observer::deliver",
    "harness::turn",
    "harness::function::call",
    "harness::function::resolve",
    "harness::stop",
    "harness::system-prompt::get",
    "harness::context-policy",
    "harness::teardown",
    "harness::unqueue",
    "harness::edit_queued",
    "harness::filesystem::grant",
    "harness::filesystem::grants",
    "harness::filesystem::revoke",
    "harness::filesystem::info",
    "harness::projects::list",
    "harness::projects::upsert",
    "harness::projects::delete",
    "harness::sweep-pending",
    "harness::on-session-deleted",
];
/// The private event functions sessions and siblings observe.
const EVENTS: [&str; 10] = [
    "harness::on-ready",
    "harness::on-turn-started",
    "harness::on-compaction",
    "harness::on-timer",
    "harness::hook::on-pre-turn",
    "harness::hook::on-pre-generate",
    "harness::hook::on-post-generate",
    "harness::hook::on-pre-call",
    "harness::hook::on-post-call",
    "harness::hook::on-post-turn",
];
/// Keys the Harness migrates out of its entry at boot.
const RETIRED_KEYS: [&str; 3] = ["provider_identity_prompt", "permissions", "providers"];

/// What the preflight read of the stack the run measures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HarnessPreflight {
    /// The Harness's configuration entry and the SHA-256 of its value.
    pub configuration_id: String,
    pub configuration_sha256: String,
    /// `router::route` for the subject model with no provider pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_provider: Option<String>,
    #[serde(default)]
    pub route_candidates: Vec<String>,
    /// `harness::context-policy` `allow_prune` for the subject model: false
    /// on a model that binds thinking (Claude 5.5, Fable 5.1), which the
    /// Harness never relieves by pruning aged results: only by compaction and,
    /// when a compacted request stays over budget, the emergency result
    /// reduction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_prune: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreflightFailure {
    /// [`HARNESS_NOT_READY`] or [`HARNESS_MISCONFIGURED`].
    pub code: &'static str,
    pub message: String,
}

impl PreflightFailure {
    fn not_ready(error: anyhow::Error) -> Self {
        Self {
            code: HARNESS_NOT_READY,
            message: format!("{error:#}"),
        }
    }
}

pub async fn preflight(
    context: &E2eContext,
    subject: &SubjectConfig,
) -> Result<HarnessPreflight, PreflightFailure> {
    let catalog = context
        .trigger_value("engine::functions::list", json!({}))
        .await
        .context("list the function catalog")
        .map_err(PreflightFailure::not_ready)?;
    let registered = context
        .trigger_value(
            "engine::functions::list",
            json!({ "include_internal": true }),
        )
        .await
        .context("list every registered function")
        .map_err(PreflightFailure::not_ready)?;
    let (missing, misconfigured) = surface_problems(&catalog, &registered);
    if !missing.is_empty() {
        return Err(PreflightFailure {
            code: HARNESS_NOT_READY,
            message: format!("the Harness does not serve {}", missing.join(", ")),
        });
    }
    let (configuration_id, configuration) = harness_configuration(context)
        .await
        .map_err(PreflightFailure::not_ready)?;
    let policy = context
        .trigger_value("harness::context-policy", json!({ "model": subject.model }))
        .await
        .context("read the context policy")
        .map_err(PreflightFailure::not_ready)?;
    let allow_prune = judge(misconfigured, &configuration, &policy)?;
    let route = context
        .trigger_value("router::route", json!({ "model": subject.model }))
        .await
        .context("route the subject model")
        .map_err(PreflightFailure::not_ready)?;
    Ok(HarnessPreflight {
        configuration_id,
        configuration_sha256: crate::artifact::sha256_value(&configuration)
            .map_err(PreflightFailure::not_ready)?,
        allow_prune,
        route_provider: route
            .get("provider")
            .and_then(Value::as_str)
            .map(str::to_string),
        route_candidates: route
            .get("candidates")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    })
}

/// Refuses a Harness configured unlike the one the regression measures, and
/// reads what the context policy allows for the subject model. A model whose
/// aged results the Harness never prunes still runs: no check depends on the
/// Harness pruning during a turn (`aged_prune` calls `context::prune` itself).
fn judge(
    mut misconfigured: Vec<String>,
    configuration: &Value,
    policy: &Value,
) -> Result<Option<bool>, PreflightFailure> {
    misconfigured.extend(configuration_problems(configuration));
    if !misconfigured.is_empty() {
        return Err(PreflightFailure {
            code: HARNESS_MISCONFIGURED,
            message: misconfigured.join("; "),
        });
    }
    Ok(policy.get("allow_prune").and_then(Value::as_bool))
}

/// The entry the Harness registered for itself (`metadata.ui_form`
/// "harness"): its id carries the stack's namespace prefix.
async fn harness_configuration(context: &E2eContext) -> Result<(String, Value)> {
    let listed = context
        .trigger_value("configuration::list", json!({}))
        .await
        .context("list configuration entries")?;
    let id = harness_configuration_id(&listed)
        .context("no Harness configuration entry is registered")?
        .to_string();
    let value = context
        .trigger_value("configuration::get", json!({ "id": id }))
        .await
        .with_context(|| format!("read configuration {id}"))?
        .get("value")
        .cloned()
        .with_context(|| format!("configuration {id} has no value"))?;
    Ok((id, value))
}

fn harness_configuration_id(listed: &Value) -> Option<&str> {
    listed
        .get("configurations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|entry| text(entry, "/metadata/ui_form") == Some("harness"))
        .and_then(|entry| text(entry, "/id"))
}

/// Functions and events that are missing (not ready), and internal
/// functions the default catalog lists (misconfigured).
fn surface_problems(catalog: &Value, registered: &Value) -> (Vec<String>, Vec<String>) {
    let catalog = function_ids(catalog).collect::<BTreeSet<_>>();
    let registered = function_ids(registered).collect::<BTreeSet<_>>();
    let missing = PUBLIC_FUNCTIONS
        .iter()
        .filter(|id| !catalog.contains(**id))
        .chain(
            INTERNAL_FUNCTIONS
                .iter()
                .filter(|id| !registered.contains(**id)),
        )
        .map(|id| format!("function {id}"))
        .chain(
            EVENTS
                .iter()
                .filter(|id| !registered.contains(**id))
                .map(|id| format!("event {id}")),
        )
        .collect();
    let leaked = INTERNAL_FUNCTIONS
        .iter()
        .filter(|id| catalog.contains(**id))
        .map(|id| format!("internal function {id} is on the default catalog"))
        .collect();
    (missing, leaked)
}

/// Retired keys still set, and knobs the regression depends on off the values
/// it accepts. A knob the entry leaves out takes the Harness default.
fn configuration_problems(value: &Value) -> Vec<String> {
    // The default, plus the stamp scripts/exact_stack_campaign.py puts on a
    // stack that runs spawn_depth_cap (max_depth 1).
    let knobs = [
        ("max_validation_retries", vec![json!(2)]),
        ("max_children", vec![json!(8)]),
        ("max_depth", vec![json!(3), json!(1)]),
        ("default_max_turns", vec![json!(500)]),
        ("prompt_cache_sections", vec![json!(true)]),
        ("co_author", vec![json!(true)]),
    ];
    let retired = RETIRED_KEYS
        .iter()
        .filter(|key| value.get(**key).is_some())
        .map(|key| format!("retired key {key} is still configured"));
    let drifted = knobs.into_iter().filter_map(|(key, accepted)| {
        let actual = value.get(key)?;
        (!accepted.contains(actual)).then(|| format!("{key} is {actual}"))
    });
    retired.chain(drifted).collect()
}

/// The evidence [`violations`] judges, read before teardown; never persisted.
#[derive(Debug, Clone, Default)]
pub struct PromptSurface {
    /// `harness::system-prompt::get` `default_only`: the effective identity.
    pub default_prompt: Option<String>,
    /// The subject's agent profile prompt, when it runs as one.
    pub profile_prompt: Option<String>,
    /// The blocks the Harness appends to that prompt, in order.
    pub profile_blocks: Vec<&'static str>,
    /// `harness::filesystem::info`.
    pub default_root: Option<String>,
    pub configured_roots: bool,
    /// The `fs_scope.root` the suite sent with the root session.
    pub sent_root: Option<String>,
    /// The root session's `metadata.response_language.code`.
    pub response_language: Option<String>,
    /// The root first, then each session `metrics.by_session` names.
    pub sessions: Vec<SessionSurface>,
}

#[derive(Debug, Clone, Default)]
pub struct SessionSurface {
    pub session_id: String,
    pub transcript: Value,
    /// The stored `harness_turn` record, prompt refs in place.
    pub record: Value,
    /// The `harness_prompt` body the record's prompt ref names.
    pub prompt_body: Option<String>,
    /// The built-in layer `harness::system-prompt::get` reports as frozen.
    pub frozen_prompt: Option<String>,
}

pub async fn collect(
    context: &E2eContext,
    subject: &SubjectConfig,
    report: &E2eRunReport,
    sent_root: Option<&str>,
) -> Result<PromptSurface> {
    let root = report.session_id.as_str();
    let built_in = |preview: Value| {
        preview
            .get("parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|part| part.get("kind").and_then(Value::as_str) == Some("built_in"))
            .and_then(|part| part.get("body").and_then(Value::as_str))
            .map(str::to_string)
    };
    let default_prompt = built_in(
        context
            .trigger_value(
                "harness::system-prompt::get",
                json!({ "session_id": root, "default_only": true }),
            )
            .await
            .context("read the default system prompt")?,
    );
    let (profile_prompt, profile_blocks) = match subject.agent.as_deref() {
        Some(id) => {
            let profile = context
                .trigger_value("directory::agents::get", json!({ "id": id }))
                .await
                .with_context(|| format!("read agent profile {id}"))?;
            (
                text(&profile, "/system_prompt").map(str::to_string),
                preloaded_blocks(&profile),
            )
        }
        None => (None, Vec::new()),
    };
    let filesystem = context
        .trigger_value("harness::filesystem::info", json!({}))
        .await
        .context("read the Harness filesystem defaults")?;
    let session = context
        .trigger_value("session::get", json!({ "session_id": root }))
        .await
        .context("read the root session")?;
    let mut ids = vec![root.to_string()];
    for usage in report
        .metrics
        .iter()
        .flat_map(|metrics| &metrics.by_session)
    {
        if !ids.contains(&usage.session_id) {
            ids.push(usage.session_id.clone());
        }
    }
    let mut sessions = Vec::with_capacity(ids.len());
    for session_id in ids {
        let transcript = match (&report.transcript, session_id == root) {
            (Some(transcript), true) => transcript.clone(),
            _ => context.transcript(&session_id).await?,
        };
        let record = context
            .trigger_value(
                "state::get",
                json!({ "scope": "harness_turn", "key": session_id }),
            )
            .await
            .with_context(|| format!("read the turn record of {session_id}"))?;
        let prompt_body = match prompt_ref(&record) {
            Some(digest) => context
                .trigger_value(
                    "state::get",
                    json!({ "scope": "harness_prompt", "key": digest }),
                )
                .await
                .with_context(|| format!("read prompt {digest}"))?
                .get("body")
                .and_then(Value::as_str)
                .map(str::to_string),
            None => None,
        };
        let frozen_prompt = built_in(
            context
                .trigger_value(
                    "harness::system-prompt::get",
                    json!({ "session_id": session_id }),
                )
                .await
                .with_context(|| format!("read the frozen prompt of {session_id}"))?,
        );
        sessions.push(SessionSurface {
            session_id,
            transcript,
            record,
            prompt_body,
            frozen_prompt,
        });
    }
    Ok(PromptSurface {
        default_prompt,
        profile_prompt,
        profile_blocks,
        default_root: text(&filesystem, "/default_root").map(str::to_string),
        configured_roots: text(&filesystem, "/boundary") == Some("configured_roots"),
        sent_root: sent_root.map(str::to_string),
        response_language: text(&session, "/meta/metadata/response_language/code")
            .map(str::to_string),
        sessions,
    })
}

pub fn violations(report: &E2eRunReport, subject: &SubjectConfig) -> Vec<HarnessViolation> {
    let Some(surface) = report.prompt_surface.as_ref() else {
        return Vec::new();
    };
    let plain = plain_spawns(&surface.sessions, None);
    let continued = subject
        .agent
        .as_deref()
        .map_or_else(BTreeSet::new, |agent| {
            plain_spawns(&surface.sessions, Some(agent))
        });
    let mut violations = Vec::new();
    for (index, session) in surface.sessions.iter().enumerate() {
        let root = index == 0;
        violations.extend(frozen_prompt(
            surface,
            session,
            root,
            subject,
            (&plain, &continued),
        ));
        violations.extend(runtime_context(surface, session, root));
        violations.extend(stored_prompt(session));
    }
    let (prompt, language) = match &report.variant {
        Some(variant) => (variant.messages.join("\n\n"), variant.transform.language()),
        None => (report.prompt.clone(), crate::metamorphic::Language::English),
    };
    violations.extend(response_language(surface, &prompt, language));
    violations
}

/// The root runs the default identity, or its agent profile's prompt with the
/// preloaded blocks the Harness appends. A child is held to its parent's
/// identity only when it is a [`plain_spawns`] one: `plain` of a parent with
/// no profile, `continued` of a parent on the run's profile.
fn frozen_prompt(
    surface: &PromptSurface,
    session: &SessionSurface,
    root: bool,
    subject: &SubjectConfig,
    (plain, continued): (&BTreeSet<String>, &BTreeSet<String>),
) -> Option<HarnessViolation> {
    let profile = |agent: &str| (surface.profile_prompt.as_deref(), format!("agent {agent}"));
    let (expected, source) = match (root, subject.agent.as_deref()) {
        (true, Some(agent)) => profile(agent),
        (true, None) => (surface.default_prompt.as_deref(), "default".into()),
        (false, _) if plain.contains(&session.session_id) => {
            (surface.default_prompt.as_deref(), "default".into())
        }
        (false, Some(agent)) if continued.contains(&session.session_id) => profile(agent),
        (false, _) => return None,
    };
    let frozen = session.frozen_prompt.as_deref();
    let blocks: &[&str] = if source == "default" {
        &[]
    } else {
        &surface.profile_blocks
    };
    let mut problems = Vec::new();
    if !frozen
        .zip(expected)
        .is_some_and(|(frozen, prompt)| freezes(frozen, prompt, blocks))
    {
        problems.push(format!(
            "froze {}, not the {source} prompt {}",
            digest(frozen),
            digest(expected)
        ));
    }
    if source == "default" && !frozen.is_some_and(|body| body.starts_with(DEFAULT_IDENTITY_PREFIX))
    {
        problems.push(format!("does not open with `{DEFAULT_IDENTITY_PREFIX}`"));
    }
    violation(
        HarnessInvariant::FrozenPromptDrift,
        &session.session_id,
        problems,
    )
}

/// `frozen` is `prompt` followed by each block, as `agents.rs` `append_block`
/// joins them: a blank line apart, the first alone when the prompt is empty.
fn freezes(frozen: &str, prompt: &str, blocks: &[&str]) -> bool {
    if blocks.is_empty() {
        return frozen == prompt;
    }
    let head = prompt.trim_end_matches('\n');
    let Some(mut rest) = frozen.strip_prefix(head) else {
        return false;
    };
    for (index, block) in blocks.iter().enumerate() {
        let separator = if index == 0 && head.is_empty() {
            ""
        } else {
            "\n\n"
        };
        let Some(body) = rest.strip_prefix(&format!("{separator}<{block}>\n")) else {
            return false;
        };
        let close = format!("\n</{block}>");
        // The last block runs to the end, whatever its skill bodies hold.
        let end = if index + 1 == blocks.len() {
            body.rfind(&close)
        } else {
            body.find(&close)
        };
        let Some(end) = end else {
            return false;
        };
        rest = &body[end + close.len()..];
    }
    rest.is_empty()
}

/// The aid the first step froze into the system prompt (`turn_loop.rs`
/// `runtime_context_aid`), line by line.
fn runtime_context(
    surface: &PromptSurface,
    session: &SessionSurface,
    root: bool,
) -> Option<HarnessViolation> {
    let id = session.session_id.as_str();
    let aid = messages(&session.transcript)
        .iter()
        .find(|entry| text(entry, "/custom/custom_type") == Some("runtime_context"))
        .and_then(|entry| text(entry, "/custom/data/aid"));
    let Some(aid) = aid else {
        return violation(
            HarnessInvariant::RuntimeContextMalformed,
            id,
            vec!["has no runtime_context entry".into()],
        );
    };
    // A seeded <preloaded_functions> block follows the lines after a blank line.
    let lines = aid
        .split("\n\n")
        .next()
        .unwrap_or_default()
        .lines()
        .collect::<Vec<_>>();
    let mut problems = Vec::new();
    let first = format!("Your session id is {id}.");
    if lines.first() != Some(&first.as_str()) {
        problems.push(format!("opens with {:?}", lines.first().unwrap_or(&"")));
    }
    let record_root = text(&session.record, "/options/metadata/fs_scope/root");
    let directory = if root {
        surface.sent_root.as_deref()
    } else {
        record_root
    }
    .or(surface.default_root.as_deref());
    let suffix = if surface.configured_roots {
        " (default directory, not an access boundary)"
    } else {
        ""
    };
    let expected =
        directory.map(|directory| format!("Your working directory is {directory}{suffix}."));
    let actual = lines
        .iter()
        .find(|line| line.starts_with("Your working directory is "));
    if actual.copied() != expected.as_deref() {
        problems.push(format!(
            "names working directory {actual:?}, not {expected:?}"
        ));
    }
    let co_authors = lines
        .iter()
        .filter(|line| line.contains("Co-authored-by"))
        .count();
    if co_authors != 1 {
        problems.push(format!("has {co_authors} Co-authored-by lines"));
    }
    // `policy_aid`: no line for a `*` allow, one for anything narrower.
    let narrowed = !session
        .record
        .pointer("/options/functions/allow")
        .and_then(Value::as_array)
        .is_some_and(|allow| allow.iter().any(|glob| glob == "*"));
    let policy_line = lines.iter().any(|line| {
        line.starts_with("Your dispatch policy allows ONLY")
            || line.starts_with("Function dispatch is entirely disabled")
    });
    if narrowed != policy_line {
        problems.push(if narrowed {
            "has no dispatch-policy line for a narrowed policy".into()
        } else {
            "has a dispatch-policy line for an unrestricted policy".into()
        });
    }
    violation(HarnessInvariant::RuntimeContextMalformed, id, problems)
}

/// The record names its prompt by reference, and the stored body hashes to it
/// (`state.rs` `prompt_digest`).
fn stored_prompt(session: &SessionSurface) -> Option<HarnessViolation> {
    let problem = match (prompt_ref(&session.record), session.prompt_body.as_deref()) {
        (None, _) => "stores options.system_prompt without a sha256 $ref".to_string(),
        (Some(digest), None) => format!("references {digest}, which harness_prompt does not hold"),
        (Some(digest), Some(body)) => {
            let actual = crate::artifact::sha256_bytes(body.as_bytes());
            if actual == digest {
                return None;
            }
            format!("references {digest}, but its body hashes to {actual}")
        }
    };
    violation(
        HarnessInvariant::PromptRefBroken,
        &session.session_id,
        vec![problem],
    )
}

/// A scenario prompt is English, or the language its metamorphic variant was
/// written in: a pinned language must be that one, and a prompt long enough
/// to clear the detector must have pinned one.
fn response_language(
    surface: &PromptSurface,
    prompt: &str,
    language: crate::metamorphic::Language,
) -> Option<HarnessViolation> {
    let root = surface.sessions.first()?;
    let words = prompt
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphabetic))
        .count();
    let name = language.name();
    let problem = match surface.response_language.as_deref() {
        Some(code) if code == language.code() => return None,
        Some(code) => format!("pinned response language {code} on an {name} prompt"),
        None if words >= LANGUAGE_MIN_WORDS => {
            format!("pinned no response language on a {words}-word {name} prompt")
        }
        None => return None,
    };
    violation(
        HarnessInvariant::ResponseLanguageMispinned,
        &root.session_id,
        vec![problem],
    )
}

/// Children spawned with neither `agent` nor `options.system_prompt` by a
/// session that ran `parent_agent` (`None`: no profile), from the
/// `harness::spawn` calls and results in every transcript the run read. Such
/// a spawn continues its parent's identity (`subagent.rs` `child_agent_id`).
/// A child spawned more than once runs as its latest spawn asks, or keeps the
/// turn it is running (`subagent.rs` `seed_child`, `send.rs` `seed_or_merge`):
/// it counts only when every spawn of it was plain.
fn plain_spawns(sessions: &[SessionSurface], parent_agent: Option<&str>) -> BTreeSet<String> {
    let spawns = sessions
        .iter()
        .filter(|session| match parent_agent {
            Some(agent) => text(&session.record, "/options/agent/id") == Some(agent),
            None => session
                .record
                .pointer("/options/agent")
                .is_none_or(Value::is_null),
        })
        // A spawn as the Harness dispatched it, however the model wrote the
        // call, with the child its own answer names.
        .flat_map(|session| {
            crate::scenarios::common::answered(&session.transcript, "harness::spawn")
        })
        .filter_map(|(payload, answer)| {
            let plain = payload.get("agent").is_none_or(Value::is_null)
                && payload
                    .pointer("/options/system_prompt")
                    .is_none_or(Value::is_null);
            let child = answer?["details"]["child_session_id"].as_str()?.to_string();
            Some((child, plain))
        });
    let mut always_plain = BTreeMap::new();
    for (child, plain) in spawns {
        *always_plain.entry(child).or_insert(true) &= plain;
    }
    always_plain
        .into_iter()
        .filter_map(|(child, plain)| plain.then_some(child))
        .collect()
}

/// The blocks `agents.rs` `resolve` appends to a profile's prompt: one for its
/// preloaded functions, then one for its preloaded skills.
fn preloaded_blocks(profile: &Value) -> Vec<&'static str> {
    let declares = |key: &str| {
        profile
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| id.as_str().is_some_and(|id| !id.trim().is_empty()))
            })
    };
    [
        ("functions", "preloaded_functions"),
        ("skills", "preloaded_skills"),
    ]
    .into_iter()
    .filter(|(key, _)| declares(key))
    .map(|(_, block)| block)
    .collect()
}

fn prompt_ref(record: &Value) -> Option<&str> {
    text(record, "/options/system_prompt/$ref").filter(|digest| digest.starts_with("sha256:"))
}

fn digest(body: Option<&str>) -> String {
    body.map_or("no prompt".into(), |body| {
        crate::artifact::sha256_bytes(body.as_bytes())
    })
}

fn violation(
    invariant: HarnessInvariant,
    session_id: &str,
    problems: Vec<String>,
) -> Option<HarnessViolation> {
    (!problems.is_empty()).then(|| HarnessViolation {
        invariant,
        detail: format!("session {session_id} {}", problems.join("; ")),
    })
}

fn messages(transcript: &Value) -> &[Value] {
    transcript
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::report::RunStatus;

    const DEFAULT: &str = "You are an iii agent worker.\n\nBe useful.";

    fn subject(agent: Option<&str>) -> SubjectConfig {
        SubjectConfig {
            harness: None,
            model: "deepseek-flash".into(),
            provider: "deepseek".into(),
            agent: agent.map(str::to_string),
            thinking_level: None,
            provider_options: None,
            priced: None,
            context_window: None,
        }
    }

    fn aid(session_id: &str, policy: bool) -> String {
        let mut lines = vec![
            format!("Your session id is {session_id}."),
            "Your working directory is /work (default directory, not an access boundary)."
                .to_string(),
            "Response language: English (from the user's first message).".to_string(),
        ];
        if policy {
            lines.push("Your dispatch policy allows ONLY these functions: state::get.".into());
        }
        lines.push(
            "End every git commit message you write with a blank line, then the trailer \
             `Co-authored-by: iii harness (deepseek-flash) <noreply@iii.dev>`."
                .into(),
        );
        lines.join("\n")
    }

    fn session(session_id: &str, aid: &str, allow: &str, extra: Vec<Value>) -> SessionSurface {
        let mut messages = vec![json!({ "entry_id": "e_0_runtime_context", "custom": {
            "custom_type": "runtime_context", "data": { "aid": aid },
        } })];
        messages.extend(extra);
        SessionSurface {
            session_id: session_id.into(),
            transcript: json!({ "messages": messages }),
            record: json!({ "options": {
                "system_prompt": { "$ref": crate::artifact::sha256_bytes(DEFAULT.as_bytes()) },
                "functions": { "allow": [allow] },
                "metadata": { "fs_scope": { "root": "/work" } },
            } }),
            prompt_body: Some(DEFAULT.into()),
            frozen_prompt: Some(DEFAULT.into()),
        }
    }

    fn surface(sessions: Vec<SessionSurface>) -> PromptSurface {
        PromptSurface {
            default_prompt: Some(DEFAULT.into()),
            profile_prompt: None,
            profile_blocks: Vec::new(),
            default_root: Some("/work".into()),
            configured_roots: true,
            sent_root: None,
            response_language: Some("eng".into()),
            sessions,
        }
    }

    fn report(surface: PromptSurface) -> E2eRunReport {
        let mut report = E2eRunReport::new(
            "run".into(),
            "a".into(),
            1,
            "root".into(),
            "Schedule the release review for Thursday afternoon and confirm the attendees \
             with the owner before you send the invitation to everyone on the list."
                .into(),
        );
        report.status = RunStatus::Passed;
        report.prompt_surface = Some(surface);
        report
    }

    fn invariants(violations: &[HarnessViolation]) -> Vec<HarnessInvariant> {
        violations.iter().map(|v| v.invariant).collect()
    }

    #[test]
    fn a_default_surface_breaks_no_invariant() {
        let report = report(surface(vec![session(
            "root",
            &aid("root", false),
            "*",
            vec![],
        )]));

        assert_eq!(violations(&report, &subject(None)), []);
    }

    #[test]
    fn a_root_that_froze_another_prompt_drifted() {
        let mut root = session("root", &aid("root", false), "*", vec![]);
        root.frozen_prompt = Some("You are CUSTOM.".into());

        let violations = violations(&report(surface(vec![root])), &subject(None));

        assert_eq!(
            invariants(&violations),
            [HarnessInvariant::FrozenPromptDrift]
        );
        assert!(violations[0].detail.contains("does not open with"));
    }

    #[test]
    fn an_agent_subject_freezes_its_profile_prompt() {
        let mut root = session("root", &aid("root", false), "*", vec![]);
        root.frozen_prompt = Some("Profile.".into());
        let mut matching = surface(vec![root.clone()]);
        matching.profile_prompt = Some("Profile.".into());
        let mut other = surface(vec![root]);
        other.profile_prompt = Some("Another profile.".into());

        assert_eq!(violations(&report(matching), &subject(Some("lead"))), []);
        assert_eq!(
            invariants(&violations(&report(other), &subject(Some("lead")))),
            [HarnessInvariant::FrozenPromptDrift]
        );
    }

    #[test]
    fn a_profile_freezes_its_prompt_with_the_preloaded_blocks_it_declares() {
        let preloaded = "Profile.\n\n<preloaded_functions>\nThese functions.\n\n### `state::get`\n\
                         </preloaded_functions>\n\n<preloaded_skills>\nThese skills.\n\n\
                         <skill id=\"a\">\nBody.\n</skill>\n</preloaded_skills>";
        let judged = |frozen: &str, blocks: Vec<&'static str>| {
            let mut root = session("root", &aid("root", false), "*", vec![]);
            root.frozen_prompt = Some(frozen.into());
            let mut surface = surface(vec![root]);
            surface.profile_prompt = Some("Profile.".into());
            surface.profile_blocks = blocks;
            invariants(&violations(&report(surface), &subject(Some("lead"))))
        };
        let both = vec!["preloaded_functions", "preloaded_skills"];

        assert_eq!(judged(preloaded, both.clone()), []);
        assert_eq!(
            judged(&preloaded.replace("Profile.", "Other."), both.clone()),
            [HarnessInvariant::FrozenPromptDrift]
        );
        assert_eq!(
            judged("Profile.", both),
            [HarnessInvariant::FrozenPromptDrift]
        );
        assert_eq!(
            judged(preloaded, vec!["preloaded_skills"]),
            [HarnessInvariant::FrozenPromptDrift]
        );
    }

    #[test]
    fn a_plain_spawn_continues_its_parents_profile() {
        let mut root = session(
            "root",
            &aid("root", false),
            "*",
            spawn("c1", "lead", json!({ "task": "t" })),
        );
        root.record["options"]["agent"] = json!({ "id": "lead" });
        root.frozen_prompt = Some("Profile.".into());
        let mut lead = session(
            "lead",
            &aid("lead", false),
            "*",
            spawn("c2", "engineer", json!({ "task": "t" })),
        );
        lead.record["options"]["agent"] = json!({ "id": "lead" });
        lead.frozen_prompt = Some("Profile.".into());
        let mut engineer = session("engineer", &aid("engineer", false), "*", vec![]);
        engineer.frozen_prompt = Some("Profile.".into());
        let mut surface = surface(vec![root, lead, engineer]);
        surface.profile_prompt = Some("Profile.".into());

        assert_eq!(
            violations(&report(surface.clone()), &subject(Some("lead"))),
            []
        );
        // A plain child that froze another prompt drifted from that profile.
        surface.sessions[2].frozen_prompt = Some("Other.".into());
        let drifted = violations(&report(surface), &subject(Some("lead")));
        assert_eq!(drifted.len(), 1, "{drifted:?}");
        assert!(
            drifted[0].detail.starts_with("session engineer froze"),
            "{drifted:?}"
        );
    }

    fn spawn(call_id: &str, child: &str, payload: Value) -> Vec<Value> {
        vec![
            json!({ "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": call_id, "function_id": "agent_trigger",
                "arguments": { "function": "harness::spawn", "payload": payload },
            }] } }),
            json!({ "message": {
                "role": "function_result", "function_call_id": call_id,
                "function_id": "harness::spawn",
                "details": { "child_session_id": child },
            } }),
        ]
    }

    #[test]
    fn only_a_plain_spawn_holds_its_child_to_the_default_prompt() {
        let mut spawns = spawn("c1", "plain", json!({ "task": "t" }));
        spawns.extend(spawn(
            "c2",
            "custom",
            json!({ "task": "t", "options": { "system_prompt": "Custom." } }),
        ));
        spawns.extend(spawn(
            "c3",
            "profiled",
            json!({ "task": "t", "agent": "lead" }),
        ));
        // As the Harness dispatched them: a payload sent as JSON text names
        // its profile, and fields beside `function` are a spawn all the same.
        let as_text = json!({ "task": "t", "agent": "lead" }).to_string();
        spawns.extend(spawn("c4", "profiled_text", json!(as_text)));
        let mut flattened = spawn("c5", "flattened", json!(null));
        flattened[0]["message"]["content"][0]["arguments"] =
            json!({ "function": "harness::spawn", "task": "t" });
        spawns.extend(flattened);
        // Call ids repeat from turn to turn: a spawn's child is the one the
        // answer of its own turn names.
        let at = |turn: &str, mut entries: Vec<Value>| {
            for entry in &mut entries {
                entry["origin"] = json!({ "turn_id": turn });
            }
            entries
        };
        let earlier = json!({ "task": "t", "agent": "lead" });
        spawns.extend(at("t1", spawn("c6", "earlier_profiled", earlier)));
        spawns.extend(at("t2", spawn("c6", "later_plain", json!({ "task": "t" }))));
        // A child spawned again runs as that spawn asks, or keeps the turn it
        // is running: one spawn with a profile, before or after, and the
        // default prompt is not what it has to hold.
        let again = |child: &str| json!({ "task": "t", "session_id": child });
        let mut profiled = again("retasked");
        profiled["agent"] = json!("lead");
        spawns.extend(spawn("c7", "retasked", json!({ "task": "t" })));
        spawns.extend(spawn("c8", "retasked", profiled));
        spawns.extend(spawn(
            "c9",
            "steered",
            json!({ "task": "t", "agent": "lead" }),
        ));
        spawns.extend(spawn("c10", "steered", again("steered")));
        let root = session("root", &aid("root", false), "*", spawns);
        let children = [
            "plain",
            "custom",
            "profiled",
            "profiled_text",
            "flattened",
            "earlier_profiled",
            "later_plain",
            "retasked",
            "steered",
        ]
        .map(|id| {
            let mut child = session(id, &aid(id, false), "*", vec![]);
            child.frozen_prompt = Some("Custom.".into());
            child
        });
        let mut sessions = vec![root];
        sessions.extend(children);

        let violations = violations(&report(surface(sessions)), &subject(None));

        assert_eq!(
            invariants(&violations),
            [HarnessInvariant::FrozenPromptDrift; 3]
        );
        assert!(violations[0].detail.starts_with("session plain "));
        assert!(violations[1].detail.starts_with("session flattened "));
        assert!(violations[2].detail.starts_with("session later_plain "));
    }

    #[test]
    fn the_runtime_context_names_the_session_directory_co_author_and_policy() {
        let cases = [
            (aid("other", false), "*", "opens with"),
            (
                aid("root", false).replace(" (default directory, not an access boundary)", ""),
                "*",
                "names working directory",
            ),
            (
                aid("root", false).replace("Co-authored-by", "Signed-off-by"),
                "*",
                "0 Co-authored-by lines",
            ),
            (aid("root", false), "state::get", "no dispatch-policy line"),
            (
                aid("root", true),
                "*",
                "dispatch-policy line for an unrestricted",
            ),
        ];
        for (aid, allow, problem) in cases {
            let report = report(surface(vec![session("root", &aid, allow, vec![])]));

            let violations = violations(&report, &subject(None));

            assert_eq!(
                invariants(&violations),
                [HarnessInvariant::RuntimeContextMalformed],
                "{problem}"
            );
            assert!(
                violations[0].detail.contains(problem),
                "{}",
                violations[0].detail
            );
        }
    }

    #[test]
    fn the_root_directory_is_the_one_the_suite_sent() {
        let aid = aid("root", false).replace("/work", "/fixture");
        let mut sent = surface(vec![session("root", &aid, "*", vec![])]);
        sent.sent_root = Some("/fixture".into());
        let defaulted = surface(vec![session("root", &aid, "*", vec![])]);

        assert_eq!(violations(&report(sent), &subject(None)), []);
        assert_eq!(
            invariants(&violations(&report(defaulted), &subject(None))),
            [HarnessInvariant::RuntimeContextMalformed]
        );
    }

    #[test]
    fn a_prompt_is_stored_by_a_ref_its_body_hashes_to() {
        let mut inline = session("root", &aid("root", false), "*", vec![]);
        inline.record["options"]["system_prompt"] = json!(DEFAULT);
        let mut tampered = session("root", &aid("root", false), "*", vec![]);
        tampered.prompt_body = Some("You are an iii agent worker. Edited.".into());
        let mut missing = session("root", &aid("root", false), "*", vec![]);
        missing.prompt_body = None;

        for (root, problem) in [
            (inline, "without a sha256 $ref"),
            (tampered, "its body hashes to"),
            (missing, "does not hold"),
        ] {
            let violations = violations(&report(surface(vec![root])), &subject(None));

            assert_eq!(invariants(&violations), [HarnessInvariant::PromptRefBroken]);
            assert!(violations[0].detail.contains(problem));
        }
    }

    #[test]
    fn an_english_prompt_pins_english_once_it_is_long_enough() {
        let root = || session("root", &aid("root", false), "*", vec![]);
        let mut spanish = surface(vec![root()]);
        spanish.response_language = Some("spa".into());
        let mut unpinned = surface(vec![root()]);
        unpinned.response_language = None;
        let mut short = report(unpinned.clone());
        short.prompt = "hey".into();
        // A Portuguese variant of the prompt pins Portuguese.
        let mut portuguese = surface(vec![root()]);
        portuguese.response_language = Some("por".into());
        let mut translated = report(portuguese.clone());
        translated.variant = Some(crate::metamorphic::Variant {
            transform: crate::metamorphic::Transform::Portuguese,
            messages: vec!["Compile um relatório de envio a partir do documento.".into()],
            written_by: None,
        });
        assert_eq!(violations(&translated, &subject(None)), []);
        assert_eq!(
            invariants(&violations(&report(portuguese), &subject(None))),
            [HarnessInvariant::ResponseLanguageMispinned]
        );

        assert_eq!(
            invariants(&violations(&report(spanish), &subject(None))),
            [HarnessInvariant::ResponseLanguageMispinned]
        );
        assert_eq!(
            invariants(&violations(&report(unpinned), &subject(None))),
            [HarnessInvariant::ResponseLanguageMispinned]
        );
        assert_eq!(violations(&short, &subject(None)), []);
    }

    #[test]
    fn the_harness_entry_is_the_one_its_form_names() {
        let listed = json!({ "configurations": [
            { "id": "stack/router", "metadata": { "ui_form": "router" } },
            { "id": "stack/harness", "metadata": { "ui_form": "harness" } },
        ] });

        assert_eq!(harness_configuration_id(&listed), Some("stack/harness"));
        assert_eq!(
            harness_configuration_id(&json!({ "configurations": [listed["configurations"][0]] })),
            None
        );
    }

    fn listed(ids: &[&str]) -> Value {
        json!({ "functions": ids.iter().map(|id| json!({ "function_id": id })).collect::<Vec<_>>() })
    }

    #[test]
    fn the_catalog_lists_public_functions_and_hides_internal_ones() {
        let all = PUBLIC_FUNCTIONS
            .iter()
            .chain(&INTERNAL_FUNCTIONS)
            .chain(&EVENTS)
            .copied()
            .collect::<Vec<_>>();

        assert_eq!(
            surface_problems(&listed(&PUBLIC_FUNCTIONS), &listed(&all)),
            (vec![], vec![])
        );
        let without_timer = all
            .iter()
            .copied()
            .filter(|id| *id != "harness::on-timer")
            .collect::<Vec<_>>();
        let (missing, leaked) = surface_problems(
            &listed(&["harness::spawn", "harness::send"]),
            &listed(&without_timer[1..]),
        );
        assert!(missing.contains(&"function harness::ask".to_string()));
        assert!(missing.contains(&"event harness::on-timer".to_string()));
        assert!(!missing.iter().any(|id| id.contains("harness::send")));
        assert_eq!(
            leaked,
            ["internal function harness::send is on the default catalog"]
        );
    }

    #[test]
    fn a_subject_the_harness_never_prunes_still_runs() {
        // A model that binds thinking (claude-haiku-5-5 on context-thinking).
        assert_eq!(
            judge(vec![], &json!({}), &json!({ "allow_prune": false })),
            Ok(Some(false))
        );
        assert_eq!(
            judge(vec![], &json!({}), &json!({ "allow_prune": true })),
            Ok(Some(true))
        );
        assert_eq!(judge(vec![], &json!({}), &json!({})), Ok(None));
        let refused = judge(
            vec![],
            &json!({ "co_author": false }),
            &json!({ "allow_prune": false }),
        )
        .unwrap_err();
        assert_eq!(refused.code, HARNESS_MISCONFIGURED);
        assert_eq!(refused.message, "co_author is false");
    }

    #[test]
    fn the_configuration_keeps_the_regression_defaults() {
        let live = json!({
            "max_validation_retries": 2, "max_children": 8, "max_depth": 3,
            "default_max_turns": 500, "prompt_cache_sections": true, "co_author": true,
            "router_timeout_ms": 1,
        });
        let mut depth_capped = live.clone();
        depth_capped["max_depth"] = json!(1);
        let mut drifted = live.clone();
        drifted["max_validation_retries"] = json!(5);
        drifted["max_children"] = json!(16);
        drifted["max_depth"] = json!(6);
        drifted["co_author"] = json!(false);
        drifted["provider_identity_prompt"] = json!("x");

        assert_eq!(configuration_problems(&live), Vec::<String>::new());
        assert_eq!(configuration_problems(&depth_capped), Vec::<String>::new());
        assert_eq!(configuration_problems(&json!({})), Vec::<String>::new());
        assert_eq!(
            configuration_problems(&drifted),
            [
                "retired key provider_identity_prompt is still configured",
                "max_validation_retries is 5",
                "max_children is 16",
                "max_depth is 6",
                "co_author is false",
            ]
        );
    }
}
