//! Plants, observes and removes what one memory attempt needs from the stack:
//! an isolated bank with the case's rules and memories, a teacher session
//! memory learns from, an observer on every prompt Harness is about to send,
//! the case's changes between exchanges, a forced compaction, the bank once
//! memory's extraction read a session, and the cleanup of all of it. Every
//! `memory::*` call names the attempt's bank: left out, memory would act on
//! the user's own `main`.

use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use iii_sdk::runtime::FunctionRef;
use iii_sdk::ObserverHandle;
use iii_sdk::RegisterFunction;
use serde_json::{json, Value};
use tokio::time::sleep;

use super::cases::{
    audits_bank_after, bank, canary, counted_facts, labels, other_bank, planted, render, Case,
    Change,
};
use super::observe::observe;
use super::release_check;
use super::score::{
    ChangeOutcome, Consolidation, Extraction, Passes, PromptRecord, Retrieval, Snapshot,
    StoredMemory, LEARNED_RULE,
};
use super::Tools;
use crate::context::E2eContext;
use crate::scenarios::common::lock_unpoisoned;
use crate::wire::{
    FunctionPolicy, MessageInput, SendOptions, SendRequest, SendResponse, SessionInit, TurnStatus,
};

#[path = "generation_capture.rs"]
pub mod generation_capture;

const PRE_GENERATE: &str = "harness::hook::on-pre-generate";
/// A stack that carries memory-consolidate is the consolidated arm.
const CONSOLIDATE: &str = "memory-consolidate::run";
const EMBEDDER: &str = "all-MiniLM-L6-v2";
/// iii-directory's local MiniLM, router::embed's keyless fallback.
const MINILM_EMBED: &str = "provider::minilm::embed";
const POLL: Duration = Duration::from_secs(2);
/// How long a stack that declares memory-consolidate may take to register
/// its pass: the runner's grace for a control plane still registering.
const CONSOLIDATE_WAIT: Duration = Duration::from_secs(90);
/// One pass on a planted bank: a few judge calls and the assist call.
const CONSOLIDATE_CALL: Duration = Duration::from_secs(300);
const EMBEDDER_WAIT: Duration = Duration::from_secs(300);
const VECTOR_WAIT: Duration = Duration::from_secs(180);
/// How long setup waits for the whole bank's vectors before the pass: memory's
/// backfill sweep runs every 60 s, so one sweep and its embed calls.
const COVERAGE_WAIT: Duration = Duration::from_secs(90);
/// How long lexical-only must hold before it is believed.
const LEXICAL_SETTLE: Duration = Duration::from_secs(15);
/// No progress for this long fails a teacher turn.
const TEACHER_WAIT: Duration = Duration::from_secs(300);
/// Memory's extraction call times out at 60 s and the queue retries it.
const EXTRACTION_WAIT: Duration = Duration::from_secs(240);
/// A diagnostic must not stall a case.
const DOCTOR_WAIT: Duration = Duration::from_secs(30);
/// Where memory keeps each session's extraction cursor.
const CURSOR_SCOPE: &str = "memory_cursor";
// shortcut: `setup` has no subject, so the teacher always talks to the
// memory stack's own DeepSeek; pass the subject into setup once this suite
// runs on a stack without it.
const TEACHER_PROVIDER: &str = "deepseek";
const TEACHER_MODEL: &str = "deepseek-flash";

/// What one attempt holds between `setup` and `cleanup`.
struct Run {
    generation: Option<generation_capture::Capture>,
    /// Why `Capture::bind` failed, for the strict cases' infrastructure error.
    generation_error: Option<String>,
    prompts: Arc<Mutex<Vec<PromptRecord>>>,
    /// What the observer saw of the teacher's session.
    teacher_prompts: Arc<Mutex<Vec<PromptRecord>>>,
    retrieval: Option<Retrieval>,
    compaction: Option<String>,
    function: Option<FunctionRef>,
    trigger: Option<ObserverHandle>,
    /// The release check fixture and what it recorded, for a case that calls it.
    fixture: Option<(FunctionRef, Arc<Mutex<release_check::Calls>>)>,
    /// Whether a teacher message's text holds the fixture's profile.
    teacher_states_finding: Option<bool>,
    /// The teacher's `memory::save` calls: a note refused shows here.
    teacher_save_calls: Option<usize>,
    /// Each case seed's memory once saved, parallel to the case's memories.
    seeds: Vec<Option<Saved>>,
    changes: Vec<ChangeOutcome>,
    /// The teacher sessions, each from before it exists until cleanup
    /// deletes it.
    teachers: Vec<String>,
    /// The bank the case's other teacher is pinned to, from before setup
    /// creates it until cleanup trashes it.
    other_bank: Option<String>,
    /// Banks other than the attempt's that memory read on a teacher turn:
    /// extraction wrote what it learned there.
    strays: Vec<String>,
    /// Setup's `memory::conversations` reply, raw.
    conversations: Option<Value>,
    /// The bank once extraction read the teacher session.
    taught: Option<Extraction>,
    /// What the consolidation pass did to the planted and taught bank.
    consolidation: Option<Consolidation>,
    /// The bank once the consolidation pass ran, for a case that counts its
    /// facts.
    bank_consolidated: Option<Extraction>,
    checkpoints: Option<Vec<super::learning_checkpoints::EvidenceCheckpoint>>,
    /// Each answered exchange's prompt prefix digest, in order, or why the
    /// status could not be read.
    surface_digests: Vec<Result<Option<String>, String>>,
    /// Memory's doctor reply when setup ended; null unless the case reads the
    /// bank after its session.
    passes_before: Value,
}

/// A memory as memory stored it.
#[derive(Debug, Clone, PartialEq)]
struct Saved {
    id: String,
    text: String,
}

fn runs() -> &'static Mutex<HashMap<String, Run>> {
    static RUNS: OnceLock<Mutex<HashMap<String, Run>>> = OnceLock::new();
    RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What `memory::doctor` says about the embedder.
#[derive(Debug, PartialEq)]
pub enum Embedder {
    Ready(Retrieval),
    /// Another model embeds (an embed key reached the stack): the cases are
    /// calibrated for MiniLM vectors or none.
    Other(String),
    /// Memory, its router or its state is not up yet.
    Pending,
}

pub fn embedder(doctor: &Value) -> Embedder {
    let check = |name: &str| {
        doctor["checks"]
            .as_array()
            .and_then(|checks| checks.iter().find(|check| check["name"] == name))
    };
    let up = |name: &str| check(name).is_some_and(|check| check["ok"] == true);
    // Before the router answers, "no vector" says nothing about the embedder.
    let Some(embeddings) =
        check("embeddings-available").filter(|_| up("router-reachable") && up("state-reachable"))
    else {
        return Embedder::Pending;
    };
    let detail = embeddings["detail"].as_str().unwrap_or_default();
    if detail.contains("lexical-only") {
        Embedder::Ready(Retrieval::Lexical)
    } else if embeddings["ok"] != true {
        Embedder::Pending
    } else if detail.contains(EMBEDDER) {
        Embedder::Ready(Retrieval::Minilm)
    } else {
        Embedder::Other(detail.to_string())
    }
}

/// Stores a pre-generate chain observation, NOT the final sent request.
/// Harness may append notices, repair messages and reassemble after this hook;
/// its router client also strips file blocks before the SDK dispatch.
/// A pre-generate hook has no session filter, so every session reaches this one.
pub fn record(sink: &Mutex<Vec<PromptRecord>>, session_id: &str, input: &Value) -> Value {
    if input["session_id"] == session_id {
        lock_unpoisoned(sink).push(PromptRecord {
            turn_id: input["turn_id"].as_str().unwrap_or_default().to_string(),
            step: input["step"].as_u64().unwrap_or_default(),
            system_prompt: input["generate"]["system_prompt"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        });
    }
    json!({"decision": "continue"})
}

/// Whether lexical-only, first answered at `first`, has held long enough: a
/// stack whose MiniLM is still starting answers lexical-only too.
pub fn lexical_settled(first: Instant, now: Instant) -> bool {
    now.duration_since(first) >= LEXICAL_SETTLE
}

/// Whether `provider::minilm::embed`'s `error` says MiniLM is still on its
/// way: its bundle is not on disk yet or still downloading. Not compiled,
/// no model path or no such function: it never will be.
pub fn minilm_coming(error: &str) -> bool {
    error.contains("is not provisioned") || error.contains("is still downloading")
}

/// A bank that was never created, or is already in the trash.
pub fn bank_already_gone(error: &str) -> bool {
    error.contains("bank_not_found")
}

/// Waits until memory ranks with MiniLM or lexical-only, the two modes the
/// suite accepts, and says which. MiniLM is taken at once; lexical-only once
/// two answers at least `LEXICAL_SETTLE` apart both say so, and never while
/// MiniLM is still coming: past `EMBEDDER_WAIT` setup fails with its error.
async fn wait_for_embedder(context: &E2eContext) -> Result<Retrieval> {
    let deadline = Instant::now() + EMBEDDER_WAIT;
    let mut first_lexical = None;
    loop {
        // Memory may not be registered yet; an error is the same as no answer.
        let last = match context.trigger_value("memory::doctor", json!({})).await {
            Ok(doctor) => match embedder(&doctor) {
                Embedder::Ready(Retrieval::Lexical) => {
                    // Memory configured not to embed never waits for MiniLM.
                    let embeds = !doctor.to_string().contains("embeddings disabled by config");
                    let probe = context
                        .trigger_value(MINILM_EMBED, json!({"input": ["probe"]}))
                        .await
                        .map_err(|error| format!("{error:#}"));
                    match probe {
                        Err(error) if embeds && minilm_coming(&error) => {
                            first_lexical = None;
                            format!("{doctor}; {MINILM_EMBED} is still coming: {error}")
                        }
                        _ => {
                            let now = Instant::now();
                            if lexical_settled(*first_lexical.get_or_insert(now), now) {
                                return Ok(Retrieval::Lexical);
                            }
                            doctor.to_string()
                        }
                    }
                }
                Embedder::Ready(retrieval) => return Ok(retrieval),
                Embedder::Other(detail) => {
                    bail!("memory embeds with {detail}, not MiniLM: an embed key reached the stack")
                }
                Embedder::Pending => doctor.to_string(),
            },
            Err(error) => format!("{error:#}"),
        };
        if Instant::now() >= deadline {
            bail!("memory's embedder never settled; last doctor answer: {last}");
        }
        sleep(POLL).await;
    }
}

fn save_request(bank: &str, text: &str, entities: &[&str]) -> Value {
    json!({"bank": bank, "text": text, "entities": entities})
}

/// Saves `text` and returns the memory as memory stored it.
async fn save(context: &E2eContext, bank: &str, text: &str, entities: &[&str]) -> Result<Saved> {
    let reply = context
        .trigger_value("memory::save", save_request(bank, text, entities))
        .await
        .context("memory::save")?;
    created(&reply)
}

/// The memory a reply carries, as memory stored it.
fn stored(reply: &Value) -> Result<Saved> {
    match (
        reply["memory"]["id"].as_str(),
        reply["memory"]["text"].as_str(),
    ) {
        (Some(id), Some(text)) => Ok(Saved {
            id: id.to_string(),
            text: text.to_string(),
        }),
        _ => bail!("the reply carries no memory id and text: {reply}"),
    }
}

/// The memory a save created: one that reinforced an existing memory is not
/// the memory the case planned.
fn created(reply: &Value) -> Result<Saved> {
    if reply["created"] != true {
        bail!("memory::save reinforced an existing memory instead of creating one: {reply}");
    }
    stored(reply)
}

/// What a `memory-consolidate::run` pass on the attempt's one bank did, with
/// the live memories that had no vector when it ran; a pass that failed there
/// fails setup.
fn consolidated(reply: &Value, unembedded: Option<u64>) -> Result<Consolidation> {
    let report = &reply["banks"][0];
    if report.is_null() {
        bail!("memory-consolidate::run failed on the attempt's bank: no report in {reply}");
    }
    if report["errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        bail!(
            "memory-consolidate::run failed on the attempt's bank: {}",
            report["errors"]
        );
    }
    Ok(Consolidation {
        superseded: reply["superseded"].as_u64().unwrap_or_default(),
        // Absent from a worker that predates the count, and when it is 0.
        llm_calls: report["llm_calls"].as_u64().unwrap_or_default(),
        // A note that is not a string is kept as its JSON, so the count holds.
        notes: report["notes"].as_array().map_or_else(Vec::new, |notes| {
            notes
                .iter()
                .map(|n| n.as_str().map_or_else(|| n.to_string(), str::to_string))
                .collect()
        }),
        // Absent when the semantic tier applied nothing.
        semantic: report["semantic"].as_array().map_or(0, Vec::len) as u64,
        unembedded,
    })
}

/// Whether a `compose::status` reply lists a memory-consolidate container.
fn declares_consolidate(status: &Value) -> bool {
    status["containers"].as_array().is_some_and(|containers| {
        containers
            .iter()
            .any(|container| container["container"] == "memory-consolidate")
    })
}

/// Whether the stack is the consolidated arm. A stack whose compose declares
/// memory-consolidate waits for `memory-consolidate::run` to register, so a
/// pass that registers late is not taken for an arm without one.
// shortcut: a worker compose already reports failed still waits 90 s, read
// its state here if that ever costs a run.
async fn consolidates(context: &E2eContext) -> Result<bool> {
    if context.function_exists(CONSOLIDATE).await? {
        return Ok(true);
    }
    // A stack without compose declares nothing: the pass is there or not.
    if !context.function_exists("compose::status").await? {
        return Ok(false);
    }
    // A status the runner cannot read declares nothing, as before this wait:
    // an arm that then never consolidates fails the gain report instead.
    let declared = context
        .trigger_value("compose::status", json!({}))
        .await
        .is_ok_and(|status| declares_consolidate(&status));
    if !declared {
        return Ok(false);
    }
    let deadline = Instant::now() + CONSOLIDATE_WAIT;
    loop {
        sleep(POLL).await;
        if context.function_exists(CONSOLIDATE).await? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            bail!(
                "the stack declares memory-consolidate, but {CONSOLIDATE} did not register in {} s",
                CONSOLIDATE_WAIT.as_secs()
            );
        }
    }
}

/// Keeps the pass `reply` reports on the registered run, for its snapshot.
fn keep_consolidation(run_id: &str, reply: &Value, unembedded: Option<u64>) -> Result<()> {
    let pass = consolidated(reply, unembedded)?;
    lock_unpoisoned(runs())
        .get_mut(run_id)
        .context("the run was never registered")?
        .consolidation = Some(pass);
    Ok(())
}

/// Fails unless the preview injects `wanted` first.
fn preview_leads(reply: &Value, wanted: &Saved) -> Result<()> {
    // Memory with injection off ranks nothing: no ranking to hold the case to.
    if reply["retrieval"] == "none" {
        return Ok(());
    }
    let first = reply["memories"][0]["memory"]["id"].as_str();
    if first != Some(wanted.id.as_str()) {
        bail!(
            "case precondition no longer holds: memory::preview injects {} first, not {:?}",
            first.unwrap_or("nothing"),
            wanted.text
        );
    }
    Ok(())
}

/// Waits until a semantic recall of the memory's own text returns it, which
/// means its vector is stored and a recall by meaning can find it.
async fn wait_for_vector(context: &E2eContext, bank: &str, id: &str, text: &str) -> Result<()> {
    let deadline = Instant::now() + VECTOR_WAIT;
    loop {
        let recalled = context
            .trigger_value(
                "memory::recall",
                json!({"bank": bank, "query": text, "mode": "semantic", "limit": 100}),
            )
            .await
            .context("memory::recall")?;
        let found = recalled["memories"]
            .as_array()
            .is_some_and(|hits| hits.iter().any(|hit| hit["memory"]["id"] == id));
        if found {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "memory never returned {id} for its own text (retrieval {})",
                recalled["retrieval"]
            );
        }
        sleep(POLL).await;
    }
}

/// Whether setup stops waiting for the bank's vectors after one semantic
/// recall: `Break` with the live memories that still have no vector, or
/// `None` when an older memory embedded the query but reports no coverage.
/// A query memory could not embed (`semantic-unavailable`) says nothing
/// about the vectors, so setup polls again until the wait runs out.
fn coverage_settled(recall: &Value, timed_out: bool) -> ControlFlow<Option<u64>> {
    let coverage = &recall["vector_coverage"];
    let (Some(covered), Some(live)) = (coverage["covered"].as_u64(), coverage["live"].as_u64())
    else {
        if recall["retrieval"] == "semantic" || timed_out {
            // shortcut: a failed embed on the last poll records no count, poll
            // past the deadline if CI shows a deferred pass with no count.
            return ControlFlow::Break(None);
        }
        return ControlFlow::Continue(());
    };
    let unembedded = live.saturating_sub(covered);
    if unembedded == 0 || timed_out {
        ControlFlow::Break(Some(unembedded))
    } else {
        ControlFlow::Continue(())
    }
}

/// Waits until every live memory of the bank has a vector, up to
/// `COVERAGE_WAIT`, and returns how many had none when the wait ended.
/// memory-consolidate defers its semantic tier while vectors land, and setup
/// runs one pass, so a deferral would take no semantic action. A wait that
/// runs out does not fail setup: the pass runs, and the count says why.
async fn wait_for_coverage(context: &E2eContext, bank: &str) -> Result<Option<u64>> {
    let deadline = Instant::now() + COVERAGE_WAIT;
    loop {
        // Any query: the coverage is the bank's, not the hits'.
        let recalled = context
            .trigger_value(
                "memory::recall",
                json!({"bank": bank, "query": "vectors", "mode": "semantic", "limit": 1}),
            )
            .await
            .context("memory::recall")?;
        if let ControlFlow::Break(unembedded) =
            coverage_settled(&recalled, Instant::now() >= deadline)
        {
            return Ok(unembedded);
        }
        sleep(POLL).await;
    }
}

/// Registers the attempt with nothing done yet, and returns the sink its
/// observer records prompts into.
fn register(case: &Case, run_id: &str) -> Arc<Mutex<Vec<PromptRecord>>> {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    lock_unpoisoned(runs()).insert(
        run_id.to_string(),
        Run {
            generation: None,
            generation_error: None,
            prompts: prompts.clone(),
            teacher_prompts: Arc::default(),
            retrieval: None,
            compaction: None,
            function: None,
            trigger: None,
            fixture: None,
            teacher_states_finding: None,
            teacher_save_calls: None,
            seeds: vec![None; case.memories.len()],
            changes: Vec::new(),
            teachers: Vec::new(),
            other_bank: None,
            strays: Vec::new(),
            conversations: None,
            taught: None,
            consolidation: None,
            bank_consolidated: None,
            checkpoints: super::learning_checkpoints::config(case).map(|_| Vec::new()),
            surface_digests: Vec::new(),
            passes_before: Value::Null,
        },
    );
    prompts
}

/// Plants the case in its own bank and starts observing the attempt's prompts.
pub async fn setup(context: &E2eContext, case: &Case, run_id: &str) -> Result<()> {
    // Registered first, so `cleanup` undoes whatever a failed setup left.
    let prompts = register(case, run_id);
    if super::strict::enabled(case) {
        // Before any own dispatch, including setup's teacher. Older/disabled
        // producers remain unavailable, never a successful delivery witness.
        let bound = generation_capture::Capture::bind(context, run_id).await;
        let mut held = lock_unpoisoned(runs());
        let run = held.get_mut(run_id).expect("registered above");
        match bound {
            Ok(capture) => run.generation = Some(capture),
            Err(error) => run.generation_error = Some(format!("{error:#}")),
        }
        drop(held);
    }

    let retrieval = wait_for_embedder(context).await?;
    lock_unpoisoned(runs())
        .get_mut(run_id)
        .expect("registered above")
        .retrieval = Some(retrieval);
    let bank = bank(run_id);
    context
        .trigger_value("memory::bank::create", json!({"name": bank}))
        .await
        .context("memory::bank::create")?;
    if !case.other_teacher.is_empty() {
        let other = other_bank(run_id);
        lock_unpoisoned(runs())
            .get_mut(run_id)
            .expect("registered above")
            .other_bank = Some(other.clone());
        context
            .trigger_value("memory::bank::create", json!({"name": other}))
            .await
            .context("memory::bank::create")?;
    }

    // Bound before the teacher speaks, so its session is seen too.
    let function_id = format!("e2e::memory::observe::{run_id}");
    let session_id = format!("e2e_{run_id}");
    let teacher_id = teacher(run_id);
    let teacher_prompts = lock_unpoisoned(runs())
        .get(run_id)
        .expect("registered above")
        .teacher_prompts
        .clone();
    let function = context.client().register_function(
        function_id.clone(),
        RegisterFunction::new_async(move |input: Value| {
            record(&teacher_prompts, &teacher_id, &input);
            let recorded = record(&prompts, &session_id, &input);
            async move { Ok::<Value, iii_sdk::errors::Error>(recorded) }
        })
        .description("E2E memory group: records the system prompts of the attempt's own sessions.")
        .metadata(json!({"internal": true})),
    );
    lock_unpoisoned(runs())
        .get_mut(run_id)
        .expect("registered above")
        .function = Some(function);
    // Late priority, not a final-request boundary: later hooks may still run,
    // and turn_loop assembly/retry and clients/router sanitization follow it.
    // Open on error: this observer never changes or stops a turn.
    let trigger = crate::observe::active(
        context.client(),
        iii_sdk::Source::function(PRE_GENERATE)
            .args(json!({"priority": 1000, "timeout_ms": 2000, "on_error": "fail_open"})),
        function_id,
    )
    .await?;
    lock_unpoisoned(runs())
        .get_mut(run_id)
        .expect("registered above")
        .trigger = Some(trigger);

    if !case.baseline {
        let consolidating = consolidates(context).await?;
        // Rules first: memory freezes the system-prompt section at a session's first step.
        for rule in case.rules {
            context
                .trigger_value(
                    "memory::rule::set",
                    json!({"bank": bank, "name": rule.name, "content": render(rule.content, run_id)}),
                )
                .await
                .context("memory::rule::set")?;
        }
        let mut saved = Vec::new();
        for (seed, template) in planted(case) {
            let entities = seed.map_or(&[][..], |index| case.memories[index].entities);
            let memory = save(context, &bank, &render(template, run_id), entities).await?;
            if let Some(index) = seed {
                keep(run_id, index, memory.clone());
            }
            saved.push(memory);
        }
        // Lexical-only stores no vector to wait for.
        if retrieval == Retrieval::Minilm {
            for memory in &saved {
                wait_for_vector(context, &bank, &memory.id, &memory.text).await?;
            }
        }
        for &(exchange, seed) in case.preview_first {
            let query = match exchange {
                0 => case.prompt,
                later => case.followups[later - 1],
            };
            let reply = context
                .trigger_value("memory::preview", json!({"bank": bank, "query": query}))
                .await
                .context("memory::preview")?;
            let wanted = lock_unpoisoned(runs())
                .get(run_id)
                .and_then(|run| run.seeds[seed].clone())
                .context("a previewed seed was never planted")?;
            preview_leads(&reply, &wanted)?;
        }
        let fixture = super::tools(case)
            .is_some_and(Tools::calls_fixture)
            .then(|| release_check::register(context, run_id));
        let calls = fixture.as_ref().map(|(_, calls)| calls.clone());
        lock_unpoisoned(runs())
            .get_mut(run_id)
            .expect("registered above")
            .fixture = fixture;
        if !case.teacher.is_empty() {
            teach(context, case, run_id, retrieval, false).await?;
        }
        // Every later call is the measured session's.
        if let Some(calls) = calls {
            lock_unpoisoned(&calls).subject = true;
        }
        if !case.other_teacher.is_empty() {
            teach(context, case, run_id, retrieval, true).await?;
        }
        if let Some(query) = case.conversations_query {
            let reply = context
                .trigger_value(
                    "memory::conversations",
                    json!({"bank": bank, "query": query}),
                )
                .await
                .context("memory::conversations")?;
            lock_unpoisoned(runs())
                .get_mut(run_id)
                .expect("registered above")
                .conversations = Some(reply);
        }
        if consolidating {
            // Lexical-only embeds no query, so every poll would say `semantic-unavailable`.
            let unembedded = if retrieval == Retrieval::Minilm {
                wait_for_coverage(context, &bank).await?
            } else {
                None
            };
            let reply = context
                .trigger_value_with_timeout(CONSOLIDATE, json!({"bank": bank}), CONSOLIDATE_CALL)
                .await
                .context(CONSOLIDATE)?;
            keep_consolidation(run_id, &reply, unembedded)?;
            // Counted again: a merge that rewrote a value lost it too.
            if !counted_facts(case).is_empty() {
                let read = read_bank(context, &teacher(run_id), &bank).await?;
                lock_unpoisoned(runs())
                    .get_mut(run_id)
                    .expect("registered above")
                    .bank_consolidated = Some(read);
            }
        }
    }

    if audits_bank_after(case) {
        let reply = doctor(context).await;
        lock_unpoisoned(runs())
            .get_mut(run_id)
            .expect("registered above")
            .passes_before = reply;
    }
    Ok(())
}

/// The session the case's teacher speaks in.
pub fn teacher(run_id: &str) -> String {
    format!("teach_{run_id}")
}

/// The session the case's other teacher speaks in.
fn other_teacher(run_id: &str) -> String {
    format!("{}_other", teacher(run_id))
}

/// Records the teacher (or the other one) in the attempt before it exists,
/// so `cleanup` deletes it whatever fails after; returns its session id.
fn enroll_teacher(run_id: &str, other: bool) -> String {
    let session = if other {
        other_teacher(run_id)
    } else {
        teacher(run_id)
    };
    if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
        run.teachers.push(session.clone());
    }
    session
}

/// The send of teacher message `index`: a session of the user's own kind,
/// which memory extracts, pinned to the attempt's bank (the other teacher's
/// to the other bank) in its metadata and in the turn's, and with nothing to
/// call, so whatever memory keeps comes from its extraction alone. A teacher
/// with `tools` may call its allow-list for that row's turns instead.
fn teacher_send(
    run_id: &str,
    other: bool,
    index: usize,
    message: String,
    tools: Option<&Tools>,
) -> SendRequest {
    let (session, bank, role) = if other {
        (other_teacher(run_id), other_bank(run_id), "other_teacher")
    } else {
        (teacher(run_id), bank(run_id), "teacher")
    };
    let (max_turns, functions) = match tools {
        Some(tools) => (
            tools.max_turns,
            FunctionPolicy {
                allow: tools
                    .teacher
                    .iter()
                    .map(|id| release_check::scoped(id, run_id))
                    .collect(),
                ..FunctionPolicy::default()
            },
        ),
        None => (
            1,
            FunctionPolicy {
                allow: Vec::new(),
                deny: vec!["memory::*".into()],
                ..FunctionPolicy::default()
            },
        ),
    };
    SendRequest {
        session_id: Some(session),
        message: MessageInput::Text(release_check::scoped(&message, run_id)),
        model: Some(TEACHER_MODEL.into()),
        provider: Some(TEACHER_PROVIDER.into()),
        idempotency_key: Some(format!("e2e:{run_id}:{role}:send:{index}")),
        session: (index == 0).then(|| SessionInit {
            kind: Some("user".into()),
            title: Some("Harness E2E memory teacher".into()),
            metadata: Some(json!({"memory_bank": bank, "e2e_run_id": run_id, "e2e_role": role})),
        }),
        options: Some(SendOptions {
            max_turns: Some(max_turns),
            functions: Some(functions),
            metadata: Some(json!({"memory_bank": bank})),
            ..SendOptions::default()
        }),
        harness: None,
    }
}

/// The bank memory read on each of the teacher's turns in `transcript`;
/// every one other than the attempt's two is kept for `cleanup` to purge.
fn record_strays(run_id: &str, transcript: &Value) -> Vec<Option<String>> {
    let bank = bank(run_id);
    let read: Vec<Option<String>> = observe(transcript)
        .exchanges
        .into_iter()
        .map(|exchange| exchange.memory_bank)
        .collect();
    if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
        let other = run.other_bank.clone();
        let own = |read: &&String| **read == bank || other.as_ref() == Some(*read);
        for stray in read.iter().flatten().filter(|read| !own(read)) {
            if !run.strays.contains(stray) {
                run.strays.push(stray.clone());
            }
        }
    }
    read
}

/// How the setup error for a teacher reply other than the case's fixed one
/// starts. The teacher is not the subject, so the suite retries it on a fresh
/// attempt: new sessions, bank and canaries.
pub const TEACHER_OFF_SCRIPT: &str = "case precondition no longer holds: the teacher replied";

/// Sends the case's teacher messages, or its other teacher's on the other
/// bank, waits until memory's extraction has read them, and keeps the
/// attempt's bank as it then stands.
async fn teach(
    context: &E2eContext,
    case: &Case,
    run_id: &str,
    retrieval: Retrieval,
    other: bool,
) -> Result<()> {
    let session = enroll_teacher(run_id, other);
    let (bank, messages) = if other {
        (other_bank(run_id), case.other_teacher)
    } else {
        (bank(run_id), case.teacher)
    };
    let tools = super::tools(case).filter(|row| !other && !row.teacher.is_empty());
    let before = doctor(context).await;
    let sent: Result<()> = async {
        for (index, template) in messages.iter().enumerate() {
            let response: SendResponse = context
                .trigger(
                    "harness::send",
                    teacher_send(run_id, other, index, render(template, run_id), tools),
                )
                .await
                .context("harness::send to the teacher")?;
            if !response.accepted
                || response.session_id != session
                || response.merged == Some(true)
                || response.queued == Some(true)
            {
                bail!("harness::send to the teacher returned an unexpected response: {response:?}");
            }
            context
                .wait_for_turn(
                    case.id,
                    &session,
                    &response.turn_id,
                    TurnStatus::Completed,
                    TEACHER_WAIT,
                    false,
                    None,
                    false,
                )
                .await
                .with_context(|| format!("teacher turn {index}"))?;
            // A checkpoint reads the bank after each teacher turn, so each
            // reply must already be the fixed one.
            if !other && super::learning_checkpoints::config(case).is_some() {
                let transcript = context.transcript(&session).await?;
                if let Some(other) = case
                    .teacher_reply
                    .and_then(|reply| unexpected_reply(&transcript, reply))
                {
                    bail!("{TEACHER_OFF_SCRIPT} {other:?}");
                }
                checkpoint(context, case, run_id, index, &session, &bank).await?;
            }
        }
        Ok(())
    }
    .await;
    // Read even when a turn failed: the turns before it may have been read
    // on another bank, and cleanup purges whatever is recorded here.
    let transcript = context
        .transcript(&session)
        .await
        .context("the teacher's transcript");
    let read = match &transcript {
        Ok(transcript) => record_strays(run_id, transcript),
        Err(_) => Vec::new(),
    };
    sent?;
    let transcript = transcript?;
    if tools.is_some_and(Tools::calls_fixture) {
        let profile = canary(run_id, release_check::LABEL);
        let states = assistant_texts(&transcript).any(|(_, text)| text.contains(&profile));
        let saves = crate::scenarios::common::function_calls(&transcript)
            .iter()
            .filter(|call| call.function_id == "memory::save")
            .count();
        if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
            run.teacher_states_finding = Some(states);
            run.teacher_save_calls = Some(saves);
        }
    }
    // Waited for even when memory read another bank: cleanup then retires
    // what extraction wrote there once it is all in.
    let mut taught = if !other && super::learning_checkpoints::config(case).is_some() {
        lock_unpoisoned(runs())
            .get(run_id)
            .and_then(|run| run.taught.clone())
    } else {
        Some(extraction(context, &session, &bank, &transcript).await?)
    };
    if read.len() != messages.len() || read.iter().any(|read| read.as_deref() != Some(&bank)) {
        bail!("memory did not read {bank} on every turn of {session}: {read:?}");
    }
    if let Some(off_script) = case
        .teacher_reply
        .and_then(|reply| unexpected_reply(&transcript, reply))
    {
        bail!("{TEACHER_OFF_SCRIPT} {off_script:?}");
    }
    // Only searched: nothing the other teacher taught is scored.
    if other {
        return Ok(());
    }
    // Before the vector wait, so the window holds the teacher's passes only.
    if let Some(taught) = &mut taught {
        taught.extraction = passes_between(&before, &doctor(context).await);
    }
    // Lexical-only stores no vector to wait for.
    if retrieval == Retrieval::Minilm {
        for memory in taught.iter().flat_map(Extraction::learned) {
            wait_for_vector(context, &bank, &memory.id, &memory.text).await?;
        }
    }
    if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
        run.taught = taught;
    }
    Ok(())
}

/// Optional records are separate from Snapshot: its legacy/strict shape stays
/// unchanged, as do teacher operations for every case without the new check.
pub fn checkpoints(run_id: &str) -> Option<Vec<super::learning_checkpoints::EvidenceCheckpoint>> {
    lock_unpoisoned(runs())
        .get(run_id)
        .and_then(|run| run.checkpoints.clone())
}

/// Bounded read-only checkpoint, before the next teacher send. Transport errors
/// stop capture immediately, never a direct extraction retry or cursor rewrite.
async fn checkpoint(
    context: &E2eContext,
    case: &Case,
    run_id: &str,
    turn: usize,
    session: &str,
    bank: &str,
) -> Result<()> {
    use super::learning_checkpoints::{capture, CaptureIssue, RawCheckpoint};
    let started = Instant::now();
    let mut transcript = Value::Null;
    let mut cursor = Value::Null;
    let mut list = Value::Null;
    let mut rules = Value::Null;
    let mut issue = None;
    let read = async {
        transcript = context.transcript(session).await?;
        record_strays(run_id, &transcript);
        let Some(target) = cursor_target(&transcript) else {
            return Ok(());
        };
        loop {
            cursor = context
                .trigger_value("state::get", json!({"scope": CURSOR_SCOPE, "key": session}))
                .await?;
            if cursor_entry(&cursor) == Some(target) {
                break;
            }
            sleep(POLL).await;
        }
        list = context
            .trigger_value(
                "memory::list",
                json!({"bank": bank, "include_superseded": true, "limit": 500}),
            )
            .await?;
        rules = context
            .trigger_value("memory::rule::list", json!({"bank": bank}))
            .await?;
        Ok::<(), anyhow::Error>(())
    };
    match tokio::time::timeout(EXTRACTION_WAIT, read).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => issue = Some(CaptureIssue::TransportUnavailable),
        Err(_) => issue = Some(CaptureIssue::CursorTimeout),
    }
    let canaries = labels(case)
        .into_iter()
        .map(|label| (label.to_string(), canary(run_id, label)))
        .collect();
    let mut checkpoint = capture(
        turn,
        session,
        &canaries,
        RawCheckpoint {
            transcript: &transcript,
            cursor: &cursor,
            list: &list,
            rules: &rules,
        },
    );
    // No eligible message is an objective missing-target defect, not an API
    // failure caused by deliberately not reading lists without a target.
    if transcript["messages"].is_array() && checkpoint.target_entry_id.is_none() {
        checkpoint.issue = None;
    }
    checkpoint.issue = issue.or(checkpoint.issue);
    checkpoint.waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let unavailable = checkpoint.issue.is_some();
    if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
        if !unavailable && checkpoint.target_entry_id.is_some() {
            run.taught = Some(Extraction {
                session_id: session.into(),
                waited_ms: checkpoint.waited_ms,
                memories: memories_of(&list),
                rules: rules_of(&rules),
                extraction: None,
            });
        }
        if let Some(checkpoints) = &mut run.checkpoints {
            checkpoints.push(checkpoint);
        }
    }
    if unavailable {
        bail!("teacher checkpoint capture unavailable (transport, timeout or malformed reply)");
    }
    Ok(())
}

/// Each assistant entry's content blocks and its text. Only text is read:
/// thinking never reaches extraction.
fn assistant_texts(transcript: &Value) -> impl Iterator<Item = (&[Value], String)> {
    transcript["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry.pointer("/message/role").and_then(Value::as_str) == Some("assistant"))
        .map(|entry| {
            let blocks = entry["message"]["content"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            let text = blocks
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect::<String>();
            (blocks, text)
        })
}

/// The first teacher reply in `transcript` other than `reply`, ignoring case
/// and the punctuation around the word. A step that calls a function is no
/// reply.
fn unexpected_reply(transcript: &Value, reply: &str) -> Option<String> {
    assistant_texts(transcript)
        .filter(|(blocks, _)| !blocks.iter().any(|block| block["type"] == "function_call"))
        .map(|(_, text)| text)
        .filter(|text| !text.trim().is_empty())
        .find(|text| {
            !text
                .trim_matches(|c: char| !c.is_alphanumeric())
                .eq_ignore_ascii_case(reply)
        })
}

/// The entry a `state::get` of the cursor names: memory stores
/// `{last_entry_id}`, and older engines return it under `value`.
pub fn cursor_entry(reply: &Value) -> Option<&str> {
    reply
        .pointer("/last_entry_id")
        .or_else(|| reply.pointer("/value/last_entry_id"))
        .and_then(Value::as_str)
}

/// The entry memory's extraction cursor stops at once it read the session:
/// its newest user or assistant message. Custom entries (notices, memory's
/// own blocks) and function results never are.
pub fn cursor_target(transcript: &Value) -> Option<&str> {
    transcript["messages"]
        .as_array()?
        .iter()
        .rev()
        .find(|entry| {
            matches!(
                entry.pointer("/message/role").and_then(Value::as_str),
                Some("user" | "assistant")
            )
        })?["entry_id"]
        .as_str()
}

/// Waits until memory's extraction has read `session` through `entry`, and
/// says how long that took. The cursor moves once a pass is done, whatever
/// it kept, and never when a pass failed, so it is the completion signal.
async fn wait_cursor(context: &E2eContext, session: &str, entry: &str) -> Result<Duration> {
    let started = Instant::now();
    loop {
        let reply = context
            .trigger_value("state::get", json!({"scope": CURSOR_SCOPE, "key": session}))
            .await;
        if reply.as_ref().ok().and_then(cursor_entry) == Some(entry) {
            return Ok(started.elapsed());
        }
        if started.elapsed() >= EXTRACTION_WAIT {
            // A diagnostic only: memory's doctor reports the last pass of any session.
            let passes = context
                .trigger_value("memory::doctor", json!({}))
                .await
                .ok()
                .and_then(|doctor| {
                    doctor["checks"]
                        .as_array()?
                        .iter()
                        .find(|check| check["name"] == "extraction-passes")
                        .map(|check| check["detail"].to_string())
                });
            bail!(
                "memory's extraction never read {session} through {entry} in {}s (cursor: {}; doctor extraction-passes: {})",
                EXTRACTION_WAIT.as_secs(),
                reply.map_or_else(|error| format!("{error:#}"), |reply| reply.to_string()),
                passes.unwrap_or_else(|| "unknown".into())
            );
        }
        sleep(POLL).await;
    }
}

/// The memories a `memory::list` reply holds.
pub fn memories_of(list: &Value) -> Vec<StoredMemory> {
    let text = |memory: &Value, field: &str| memory[field].as_str().unwrap_or_default().to_string();
    list["memories"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|memory| StoredMemory {
            id: text(memory, "id"),
            text: text(memory, "text"),
            session_id: memory["source"]["session_id"].as_str().map(str::to_string),
            live: memory["invalid_at"].is_null(),
            // Memory's `Memory::is_agent_note` (memory/src/types.rs).
            note: memory["confidence"] == "stated" && memory["source"]["turn_id"].is_string(),
        })
        .collect()
}

/// Rule name -> content, from a `memory::rule::list` reply.
pub fn rules_of(reply: &Value) -> BTreeMap<String, String> {
    reply["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|rule| {
            Some((
                rule["name"].as_str()?.to_string(),
                rule["content"].as_str()?.to_string(),
            ))
        })
        .collect()
}

/// Waits until memory's extraction has read `session`'s `transcript`, then
/// reads `bank`, superseded memories included.
async fn extraction(
    context: &E2eContext,
    session: &str,
    bank: &str,
    transcript: &Value,
) -> Result<Extraction> {
    let entry = cursor_target(transcript)
        .with_context(|| format!("{session} holds no message for memory to read"))?;
    let waited = wait_cursor(context, session, entry).await?;
    Ok(Extraction {
        waited_ms: u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
        ..read_bank(context, session, bank).await?
    })
}

/// `bank` as it stands, superseded memories included; what `session` wrote
/// counts as learned.
async fn read_bank(context: &E2eContext, session: &str, bank: &str) -> Result<Extraction> {
    let list = context
        .trigger_value(
            "memory::list",
            json!({"bank": bank, "include_superseded": true, "limit": 500}),
        )
        .await
        .context("memory::list")?;
    let rules = context
        .trigger_value("memory::rule::list", json!({"bank": bank}))
        .await
        .context("memory::rule::list")?;
    Ok(Extraction {
        session_id: session.to_string(),
        waited_ms: 0,
        memories: memories_of(&list),
        rules: rules_of(&rules),
        extraction: None,
    })
}

/// The bank once memory's extraction has read the measured session, whose
/// transcript `capture` holds.
pub async fn bank_after(
    context: &E2eContext,
    run_id: &str,
    transcript: &Value,
) -> Result<Extraction> {
    let mut read = extraction(context, &format!("e2e_{run_id}"), &bank(run_id), transcript).await?;
    let before = lock_unpoisoned(runs())
        .get(run_id)
        .map(|run| run.passes_before.clone())
        .unwrap_or_default();
    read.extraction = passes_between(&before, &doctor(context).await);
    Ok(read)
}

/// Memory's doctor reply, or null: a diagnostic, so an unanswered doctor
/// records nothing and fails nothing.
async fn doctor(context: &E2eContext) -> Value {
    context
        .trigger_value_with_timeout("memory::doctor", json!({}), DOCTOR_WAIT)
        .await
        .unwrap_or_default()
}

/// Memory's extraction passes between two doctor replies, from their
/// since-boot counters; `None` when either reply holds no pass health.
fn passes_between(before: &Value, after: &Value) -> Option<Passes> {
    let (mut before, after) = (before.get("extraction")?, after.get("extraction")?);
    if !before.is_object() || !after.is_object() {
        return None;
    }
    let count = |value: &Value| value.as_u64().unwrap_or(0);
    // Fewer passes than before: memory restarted in the window, so all it
    // counted since its boot is inside the window.
    if count(&after["passes"]) < count(&before["passes"]) {
        before = &Value::Null;
    }
    let moved = |after: &Value, before: &Value| count(after).saturating_sub(count(before));
    let total = |field: &str| moved(&after["total"][field], &before["total"][field]);
    // An older memory sends no such counter: absent, not zero.
    let reported = |field: &str| after["total"].get(field).map(|_| total(field));
    let dropped = after["total"]["dropped"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(why, n)| (why.clone(), moved(n, &before["total"]["dropped"][why])))
        .filter(|(_, n)| *n > 0)
        .collect();
    let passes = moved(&after["passes"], &before["passes"]);
    Some(Passes {
        passes,
        calls: total("calls"),
        returned: reported("returned"),
        no_array: reported("no_array"),
        rule_items: reported("rules"),
        saturated: reported("saturated"),
        created: total("created"),
        reinforced: total("reinforced"),
        superseded: total("superseded"),
        dropped,
        // Every counted pass sets or clears the error and an uncounted one
        // keeps it, so without a counted pass here it is an earlier window's.
        last_error: (passes > 0)
            .then(|| after["last_error"].as_str().map(str::to_string))
            .flatten(),
    })
}

/// Keeps seed `index`'s memory for the changes and the evidence.
fn keep(run_id: &str, index: usize, memory: Saved) {
    if let Some(slot) = lock_unpoisoned(runs())
        .get_mut(run_id)
        .and_then(|run| run.seeds.get_mut(index))
    {
        *slot = Some(memory);
    }
}

/// The payload of the memory call `change` makes; `ids` holds the memory id
/// of each case seed saved so far.
fn change_payload(
    case: &Case,
    change: Change,
    run_id: &str,
    ids: &[Option<String>],
) -> Result<Value> {
    let bank = bank(run_id);
    let id = |seed: usize| {
        ids.get(seed)
            .cloned()
            .flatten()
            .with_context(|| format!("seed {seed} has no memory: it was never saved"))
    };
    let text = |seed: usize| render(case.memories[seed].text, run_id);
    Ok(match change {
        Change::RuleSet { name, content } => {
            json!({"bank": bank, "name": name, "content": render(content, run_id)})
        }
        Change::Save { seed } => save_request(&bank, &text(seed), case.memories[seed].entities),
        Change::Delete { seed } => json!({"bank": bank, "id": id(seed)?}),
        Change::Supersede { old, new } => {
            json!({"bank": bank, "id": id(old)?, "superseded_by": id(new)?})
        }
        Change::Update { seed, to } => json!({"bank": bank, "id": id(seed)?, "text": text(to)}),
        Change::DeleteBank => json!({"name": bank}),
    })
}

/// Checks what a change's reply says against its payload and returns the
/// seed memory it leaves: a save creates a new memory, and the other calls
/// act on the memory they named.
fn check_reply(change: Change, payload: &Value, reply: &Value) -> Result<Option<(usize, Saved)>> {
    let named = || {
        let memory = stored(reply)?;
        if payload["id"] != memory.id.as_str() {
            bail!(
                "{} acted on {}, not on {}",
                change.function(),
                memory.id,
                payload["id"]
            );
        }
        Ok(memory)
    };
    Ok(match change {
        Change::Save { seed } => Some((seed, created(reply)?)),
        Change::Update { to, .. } => Some((to, named()?)),
        Change::Delete { .. } | Change::Supersede { .. } => {
            named()?;
            None
        }
        Change::RuleSet { .. } | Change::DeleteBank => None,
    })
}

async fn apply(context: &E2eContext, case: &Case, run_id: &str, change: Change) -> Result<()> {
    let (ids, retrieval) = lock_unpoisoned(runs())
        .get(run_id)
        .map(|run| {
            let ids: Vec<Option<String>> = run
                .seeds
                .iter()
                .map(|seed| seed.as_ref().map(|seed| seed.id.clone()))
                .collect();
            (ids, run.retrieval)
        })
        .context("the attempt was never set up")?;
    let payload = change_payload(case, change, run_id, &ids)?;
    let reply = context
        .trigger_value(change.function(), payload.clone())
        .await
        .context(change.function())?;
    let Some((index, memory)) = check_reply(change, &payload, &reply)? else {
        return Ok(());
    };
    keep(run_id, index, memory.clone());
    // Lexical-only stores no vector to wait for.
    if retrieval == Some(Retrieval::Minilm) {
        wait_for_vector(context, &bank(run_id), &memory.id, &memory.text).await?;
    }
    Ok(())
}

/// Applies the changes due once exchange `finished` has its answer, in order,
/// and keeps each outcome for `snapshot`: `before_followup` cannot fail the
/// run, so a failed change becomes an infrastructure error at evaluation.
pub async fn apply_changes(context: &E2eContext, case: &Case, run_id: &str, finished: usize) {
    for &(after, change) in case.changes.iter().filter(|(after, _)| *after == finished) {
        let status = match apply(context, case, run_id, change).await {
            Ok(()) => "ok".to_string(),
            Err(error) => format!("error: {error:#}"),
        };
        if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
            run.changes.push(ChangeOutcome {
                after,
                function: change.function().to_string(),
                status,
            });
        }
    }
}

/// Keeps the digest of the cacheable prompt prefix the session's last step
/// sent, once an exchange has its answer. A status that cannot be read keeps
/// its error, an infrastructure error at evaluation rather than a gate failed.
pub async fn record_surface(context: &E2eContext, run_id: &str, session_id: &str) {
    let digest = context
        // Only the verbose status carries the context snapshot.
        .trigger_value(
            "harness::status",
            json!({"session_id": session_id, "verbose": true}),
        )
        .await
        .map_err(|error| format!("{error:#}"))
        .and_then(surface_digest);
    if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
        run.surface_digests.push(digest);
    }
}

/// The prefix digest a verbose status report carries, if any. A null report
/// (an unknown session) is unread, not a report without a digest.
fn surface_digest(status: Value) -> Result<Option<String>, String> {
    if status.is_null() {
        return Err("harness::status returned null for the session".to_string());
    }
    Ok(status
        .pointer("/context/prompt_surface_digest")
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// Compacts the session and keeps the outcome's status for `snapshot`.
pub async fn compact(context: &E2eContext, run_id: &str, session_id: &str) {
    let status = match context
        .trigger_value("harness::compact", json!({"session_id": session_id}))
        .await
    {
        Ok(outcome) => outcome["status"].as_str().map_or_else(
            || "error: reply without a status".to_string(),
            str::to_string,
        ),
        Err(error) => format!("error: {error}"),
    };
    if let Some(run) = lock_unpoisoned(runs()).get_mut(run_id) {
        run.compaction = Some(status);
    }
}

/// What the attempt recorded so far; empty for an attempt never set up.
pub fn snapshot(run_id: &str) -> Snapshot {
    let mut snapshot = lock_unpoisoned(runs())
        .get(run_id)
        .map_or_else(Snapshot::default, |run| Snapshot {
            prompts: lock_unpoisoned(&run.prompts).clone(),
            teacher_prompts: lock_unpoisoned(&run.teacher_prompts).clone(),
            teacher_states_finding: run.teacher_states_finding,
            teacher_save_calls: run.teacher_save_calls,
            release_checks: run
                .fixture
                .as_ref()
                .map(|(_, calls)| lock_unpoisoned(calls).calls.clone())
                .unwrap_or_default(),
            surface_digests: run.surface_digests.clone(),
            compaction: run.compaction.clone(),
            retrieval: run.retrieval,
            stored: run
                .seeds
                .iter()
                .map(|seed| seed.as_ref().map(|seed| seed.text.clone()))
                .collect(),
            changes: run.changes.clone(),
            teacher: run.taught.clone(),
            conversations: run.conversations.clone(),
            consolidation: run.consolidation.clone(),
            bank_consolidated: run.bank_consolidated.clone(),
            bank_after: None,
            generation_messages_unavailable: true,
            generations: None,
            generation_error: run.generation_error.clone(),
        });
    if let Some(capture) = lock_unpoisoned(runs())
        .get(run_id)
        .and_then(|run| run.generation.as_ref())
    {
        capture.populate_snapshot(&mut snapshot);
    }
    // An absent run has no authenticated final-SDK observations.
    if snapshot.generations.is_none() {
        snapshot.generation_messages_unavailable = true;
    }
    snapshot
}

/// One thing `cleanup` undoes.
#[derive(Debug, PartialEq)]
enum Undo {
    /// The teacher session, which the Console lists with the user's own.
    DeleteTeacher(String),
    /// What the teacher's extraction wrote into a bank memory read instead
    /// of the attempt's.
    Purge {
        bank: String,
        session: String,
    },
    DeleteBank(String),
}

/// What `cleanup` undoes for an attempt, in order: the teachers before the
/// banks, whatever setup got to.
fn undo(run: Option<&Run>, run_id: &str) -> Vec<Undo> {
    let teachers = run.map_or(&[][..], |run| run.teachers.as_slice());
    let strays = run.map_or(&[][..], |run| run.strays.as_slice());
    let purges = teachers.iter().flat_map(|session| {
        strays.iter().map(|bank| Undo::Purge {
            bank: bank.clone(),
            session: session.clone(),
        })
    });
    let other = run.and_then(|run| run.other_bank.clone());
    teachers
        .iter()
        .cloned()
        .map(Undo::DeleteTeacher)
        .chain(purges)
        .chain(other.map(Undo::DeleteBank))
        .chain([Undo::DeleteBank(bank(run_id))])
        .collect()
}

/// `content` without the lines holding any of `canaries`, when it had one.
fn without_lines(content: &str, canaries: &[String]) -> Option<String> {
    let kept: Vec<&str> = content
        .lines()
        .filter(|line| !canaries.iter().any(|canary| line.contains(canary.as_str())))
        .collect();
    (kept.len() != content.lines().count()).then(|| kept.join("\n"))
}

/// Retires what `session`'s extraction wrote into `bank`: its memories, and
/// the learned lines holding the run's canaries. Read first-page only: memory
/// lists the newest first, and the writes are minutes old.
async fn purge(context: &E2eContext, bank: &str, session: &str, canaries: &[String]) -> Result<()> {
    let list = context
        .trigger_value("memory::list", json!({"bank": bank, "limit": 500}))
        .await
        .context("memory::list")?;
    let written = memories_of(&list)
        .into_iter()
        .filter(|memory| memory.session_id.as_deref() == Some(session));
    for memory in written {
        context
            .trigger_value("memory::delete", json!({"bank": bank, "id": memory.id}))
            .await
            .context("memory::delete")?;
    }
    let rules = context
        .trigger_value("memory::rule::list", json!({"bank": bank}))
        .await
        .context("memory::rule::list")?;
    let learned = rules_of(&rules).remove(LEARNED_RULE);
    if let Some(content) = learned.and_then(|content| without_lines(&content, canaries)) {
        context
            .trigger_value(
                "memory::rule::set",
                json!({"bank": bank, "name": LEARNED_RULE, "content": content}),
            )
            .await
            .context("memory::rule::set")?;
    }
    Ok(())
}

/// Unbinds the observer, deletes the teacher, retires what its extraction
/// wrote into another bank, and trashes the attempt's bank. Every step runs;
/// the first error is returned.
pub async fn cleanup(context: &E2eContext, case: &Case, run_id: &str) -> Result<()> {
    let run = lock_unpoisoned(runs()).remove(run_id);
    let steps = undo(run.as_ref(), run_id);
    if let Some(run) = run {
        if let Some(trigger) = run.trigger {
            crate::observe::release(trigger);
        }
        if let Some(function) = run.function {
            function.unregister();
        }
        if let Some((function, _)) = run.fixture {
            function.unregister();
        }
    }
    let canaries: Vec<String> = labels(case)
        .into_iter()
        .map(|label| canary(run_id, label))
        .collect();
    let mut outcome = Ok(());
    for step in steps {
        let done = match step {
            Undo::DeleteTeacher(session) => {
                // A turn a failed setup left running; stopping an idle one is a no-op.
                let _ = context.stop_session(&session, None).await;
                // Memory extracts a failed or stopped turn too, and `teach` skips
                // its wait when a turn failed: a pass landing after the purge
                // below would leave its writes in a stray bank. Best effort.
                if let Ok(transcript) = context.transcript(&session).await {
                    if let Some(entry) = cursor_target(&transcript) {
                        let _ = wait_cursor(context, &session, entry).await;
                    }
                }
                context
                    .trigger_value("session::delete", json!({"session_id": session}))
                    .await
                    .context("session::delete")
                    .map(drop)
            }
            // Only what this attempt's teacher wrote: memories whose source
            // session is the teacher, and learned lines holding this run's canaries.
            Undo::Purge { bank, session } => purge(context, &bank, &session, &canaries).await,
            Undo::DeleteBank(name) => match context
                .trigger_value("memory::bank::delete", json!({"name": name}))
                .await
            {
                Err(error) if !bank_already_gone(&format!("{error:#}")) => {
                    Err(error).context("memory::bank::delete")
                }
                _ => Ok(()),
            },
        };
        if outcome.is_ok() {
            outcome = done;
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::memory::cases::{CASES, CHANGING};
    use serde_json::json;

    /// A null report (the Harness does not know the session) says nothing
    /// about the prefix, so it is an unread digest; a report without one is
    /// the Harness's to answer for.
    #[test]
    fn a_null_status_report_leaves_the_prefix_digest_unread() {
        let digest = "sha256:prefix";
        assert_eq!(
            surface_digest(json!({"context": {"prompt_surface_digest": digest}})),
            Ok(Some(digest.to_string()))
        );
        assert_eq!(surface_digest(json!({"context": {}})), Ok(None));
        assert!(surface_digest(Value::Null).is_err());
    }

    fn input(session: &str, step: u64, prompt: &str) -> Value {
        json!({
            "point": "pre_generate",
            "session_id": session,
            "turn_id": "t_1",
            "step": step,
            "generate": {"system_prompt": prompt, "messages": []},
        })
    }

    #[test]
    fn observer_records_only_the_attempts_own_session() {
        let sink = Mutex::new(Vec::new());
        let own = record(&sink, "e2e_a", &input("e2e_a", 0, "prompt a"));
        let other = record(&sink, "e2e_a", &input("e2e_b", 0, "prompt b"));
        assert_eq!(own, json!({"decision": "continue"}));
        assert_eq!(other, json!({"decision": "continue"}));
        assert_eq!(
            *sink.lock().unwrap(),
            vec![PromptRecord {
                turn_id: "t_1".into(),
                step: 0,
                system_prompt: "prompt a".into(),
            }]
        );
    }

    #[test]
    fn pre_generate_messages_and_caller_metadata_never_certify_a_sent_request() {
        let run_id = "early-request-capture-control";
        let sink = register(&CASES[0], run_id);
        let session = format!("e2e_{run_id}");
        let mut early = input(&session, 0, "early prompt");
        early["generate"]["messages"] = json!([{
            "role": "user", "content": [{"type": "text", "text": "early fact"}]
        }]);
        early["metadata"] = json!({
            "generation_messages_unavailable": false,
            "final_request": true, "request_id": "t_1:0",
            "generation_id": "claimed-generation", "retry": 0
        });
        record(&sink, &session, &early);
        let captured = snapshot(run_id);
        assert_eq!(captured.prompts.len(), 1);
        assert_eq!(captured.prompts[0].system_prompt, "early prompt");
        assert!(captured.generation_messages_unavailable);
        lock_unpoisoned(runs()).remove(run_id);
    }

    #[test]
    fn lagged_hook_delivery_does_not_claim_final_generation_order() {
        let run_id = "lagged-request-capture-control";
        let sink = register(&CASES[0], run_id);
        let session = format!("e2e_{run_id}");
        record(&sink, &session, &input(&session, 1, "newer prompt"));
        record(&sink, &session, &input(&session, 0, "lagged prompt"));
        record(
            &sink,
            &session,
            &input("foreign-session", 0, "foreign prompt"),
        );
        let captured = snapshot(run_id);
        assert_eq!(captured.prompts.len(), 2);
        assert_eq!(captured.prompts[0].step, 1);
        assert_eq!(captured.prompts[1].step, 0);
        assert!(captured.generation_messages_unavailable);
        lock_unpoisoned(runs()).remove(run_id);
    }

    #[test]
    fn the_doctor_picks_minilm_lexical_or_refuses_another_embedder() {
        const MINILM: &str =
            "router::embed answered (model sentence-transformers/all-MiniLM-L6-v2@c9745ed1d9f2)";
        // Memory on a stack where router::embed finds no embedder.
        const LEXICAL: &str =
            "router::embed returned no vector; recall runs lexical-only (BM25 + entities)";
        let doctor = |router: bool, ok: bool, detail: &str| {
            json!({"ok": true, "checks": [
                {"name": "store-roundtrip", "ok": true, "detail": "save→recall→delete ok"},
                {"name": "router-reachable", "ok": router, "detail": "router::models::list reachable"},
                {"name": "state-reachable", "ok": true, "detail": "state::get reachable"},
                {"name": "embeddings-available", "ok": ok, "detail": detail},
            ]})
        };
        assert_eq!(
            embedder(&doctor(true, true, MINILM)),
            Embedder::Ready(Retrieval::Minilm)
        );
        assert_eq!(
            embedder(&doctor(true, false, LEXICAL)),
            Embedder::Ready(Retrieval::Lexical)
        );
        let paid = "router::embed answered (model text-embedding-3-small)";
        assert_eq!(
            embedder(&doctor(true, true, paid)),
            Embedder::Other(paid.to_string())
        );
        // Memory reports a config that turns embeddings off as ok.
        let disabled = "embeddings disabled by config; recall is lexical-only";
        assert_eq!(
            embedder(&doctor(true, true, disabled)),
            Embedder::Ready(Retrieval::Lexical)
        );
        assert_eq!(
            embedder(&doctor(true, false, "router::embed timed out")),
            Embedder::Pending
        );
        // No vector while the router or state is still down says nothing yet.
        assert_eq!(embedder(&doctor(false, false, LEXICAL)), Embedder::Pending);
        let mut state_down = doctor(true, false, LEXICAL);
        state_down["checks"][2]["ok"] = json!(false);
        assert_eq!(embedder(&state_down), Embedder::Pending);
        assert_eq!(embedder(&json!({"checks": []})), Embedder::Pending);
    }

    #[test]
    fn lexical_is_believed_once_it_holds_for_fifteen_seconds() {
        let first = Instant::now();
        assert!(!lexical_settled(first, first));
        assert!(!lexical_settled(first, first + Duration::from_secs(14)));
        assert!(lexical_settled(first, first + Duration::from_secs(15)));
    }

    /// iii-directory's answer, wrapped as the runner's invoke error.
    fn minilm_error(reason: &str) -> String {
        format!("invoke provider::minilm::embed: {reason}")
    }

    #[test]
    fn minilm_is_waited_for_while_no_download_has_put_its_bundle_on_disk() {
        assert!(minilm_coming(&minilm_error(
            "provider/not_configured: the MiniLM bundle at /root/.cache/iii/minilm is not provisioned"
        )));
    }

    #[test]
    fn minilm_is_waited_for_while_its_bundle_is_still_downloading() {
        assert!(minilm_coming(&minilm_error(
            "provider/internal: the MiniLM bundle at /root/.cache/iii/minilm is still downloading"
        )));
    }

    #[test]
    fn minilm_is_not_waited_for_when_it_never_will_embed() {
        for never in [
            "provider/not_configured: MiniLM is not compiled for this target",
            "provider/not_configured: function_search_model_path is null",
            "function_not_found: provider::minilm::embed",
        ] {
            assert!(!minilm_coming(&minilm_error(never)), "{never}");
        }
    }

    #[test]
    fn cleanup_ignores_a_bank_that_was_never_created() {
        assert!(bank_already_gone("bank_not_found: e2e-x"));
        assert!(!bank_already_gone("storage: disk full"));
    }

    #[test]
    fn every_change_calls_memory_on_the_attempts_bank() {
        let case = &CHANGING;
        let ids: Vec<Option<String>> = (0..case.memories.len())
            .map(|index| Some(format!("m{index}")))
            .collect();
        let call = |change| change_payload(case, change, "a", &ids).unwrap();
        let text = |index: usize| render(case.memories[index].text, "a");
        assert_eq!(
            call(Change::RuleSet {
                name: "commit-messages",
                content: "Prefix [{after}].",
            }),
            json!({"bank": "e2e-a", "name": "commit-messages",
                   "content": render("Prefix [{after}].", "a")})
        );
        assert_eq!(
            call(Change::Save { seed: 6 }),
            json!({"bank": "e2e-a", "text": text(6), "entities": ["search"]})
        );
        assert_eq!(
            call(Change::Delete { seed: 1 }),
            json!({"bank": "e2e-a", "id": "m1"})
        );
        assert_eq!(
            call(Change::Supersede { old: 2, new: 4 }),
            json!({"bank": "e2e-a", "id": "m2", "superseded_by": "m4"})
        );
        assert_eq!(
            call(Change::Update { seed: 3, to: 5 }),
            json!({"bank": "e2e-a", "id": "m3", "text": text(5)})
        );
        assert_eq!(call(Change::DeleteBank), json!({"name": "e2e-a"}));
        // A seed no save reached has no memory to act on.
        let error = change_payload(case, Change::Delete { seed: 1 }, "a", &[]).unwrap_err();
        assert!(format!("{error:#}").contains("seed 1"), "{error:#}");
    }

    #[test]
    fn a_preview_must_inject_the_planned_seed_first() {
        let wanted = Saved {
            id: "fp-b".into(),
            text: "To migrate the ledger database, run migrate-x.".into(),
        };
        let preview = |ids: &[&str]| {
            let memories: Vec<Value> = ids
                .iter()
                .map(|id| json!({"memory": {"id": id, "text": "t"}, "score": 1.0}))
                .collect();
            json!({"bank": "e2e-a", "memories": memories, "retrieval": "bm25-entity"})
        };
        preview_leads(&preview(&["fp-b"]), &wanted).unwrap();
        preview_leads(&preview(&["fp-b", "fp-a"]), &wanted).unwrap();
        for reply in [preview(&["fp-a"]), preview(&["fp-a", "fp-b"]), preview(&[])] {
            let error = preview_leads(&reply, &wanted).unwrap_err().to_string();
            assert!(
                error.starts_with("case precondition no longer holds")
                    && error.contains(&wanted.text),
                "{error}"
            );
        }
        // Injection off: memory ranks nothing, so there is no order to hold.
        preview_leads(
            &json!({"bank": "e2e-a", "memories": [], "retrieval": "none"}),
            &wanted,
        )
        .unwrap();
    }

    #[test]
    fn a_consolidation_pass_is_read_from_its_one_bank_report() {
        let clean = json!({
            "dry_run": false, "superseded": 2, "checkpointed": true,
            "banks": [{"bank": "e2e-a", "scanned": 22, "groups": [], "superseded": 2,
                       "reinforced": 2, "llm_calls": 3,
                       "notes": ["semantic tier skipped: no semantic recall"],
                       "semantic": [{"action": "supersede", "reason": "the bucket changed"}]}],
        });
        assert_eq!(
            consolidated(&clean, Some(0)).unwrap(),
            Consolidation {
                superseded: 2,
                llm_calls: 3,
                notes: vec!["semantic tier skipped: no semantic recall".to_string()],
                semantic: 1,
                unembedded: Some(0)
            }
        );
        // A worker that sends no model call count, and a pass with nothing to do.
        let quiet = json!({
            "dry_run": false, "superseded": 0, "checkpointed": true,
            "banks": [{"bank": "e2e-a", "scanned": 22, "groups": [], "superseded": 0, "reinforced": 0}],
        });
        assert_eq!(
            consolidated(&quiet, None).unwrap(),
            Consolidation {
                superseded: 0,
                llm_calls: 0,
                notes: Vec::new(),
                semantic: 0,
                unembedded: None
            }
        );
        // A note that is not a string still counts, as its JSON.
        let odd = json!({"superseded": 0, "banks": [{"bank": "e2e-a", "notes": ["x", 7]}]});
        assert_eq!(consolidated(&odd, None).unwrap().notes, ["x", "7"]);
        let failed = json!({
            "dry_run": false, "superseded": 0, "checkpointed": false,
            "banks": [{"bank": "e2e-a", "scanned": 0, "groups": [], "superseded": 0,
                       "reinforced": 0, "errors": ["memory::list: timeout"]}],
        });
        let error = consolidated(&failed, None).unwrap_err().to_string();
        assert!(
            error.starts_with("memory-consolidate::run failed on the attempt's bank")
                && error.contains("timeout"),
            "{error}"
        );
        assert!(consolidated(&json!({"banks": []}), None).is_err());
    }

    /// Setup runs the pass once every live memory has a vector, keeps waiting
    /// while some have none, and runs it anyway when the wait runs out.
    /// An older memory reports no coverage, so there is nothing to wait for.
    /// A query memory could not embed keeps the wait going until it runs out.
    #[test]
    fn the_pass_waits_for_vectors_only_while_memory_reports_some_missing() {
        let recall = |covered: u64, live: u64| {
            json!({"bank": "e2e-a", "memories": [], "retrieval": "semantic",
                   "vector_coverage": {"covered": covered, "live": live}})
        };
        assert_eq!(
            coverage_settled(&recall(3, 3), false),
            ControlFlow::Break(Some(0))
        );
        assert_eq!(
            coverage_settled(&recall(0, 0), false),
            ControlFlow::Break(Some(0))
        );
        assert_eq!(
            coverage_settled(&recall(1, 3), false),
            ControlFlow::Continue(())
        );
        assert_eq!(
            coverage_settled(&recall(1, 3), true),
            ControlFlow::Break(Some(2))
        );
        let older = json!({"bank": "e2e-a", "memories": [], "retrieval": "semantic"});
        for timed_out in [false, true] {
            assert_eq!(
                coverage_settled(&older, timed_out),
                ControlFlow::Break(None)
            );
        }
        let unembedded_query =
            json!({"bank": "e2e-a", "memories": [], "retrieval": "semantic-unavailable"});
        assert_eq!(
            coverage_settled(&unembedded_query, false),
            ControlFlow::Continue(())
        );
        assert_eq!(
            coverage_settled(&unembedded_query, true),
            ControlFlow::Break(None)
        );
    }

    /// Only a stack whose compose lists memory-consolidate waits for its pass.
    #[test]
    fn a_compose_status_declares_consolidate_by_its_container() {
        let status = |containers: Value| json!({"daemon": "compose", "containers": containers});
        assert!(declares_consolidate(&status(json!([
            {"container": "memory", "state": "ready"},
            {"container": "memory-consolidate", "state": "starting"},
        ]))));
        assert!(!declares_consolidate(&status(json!([
            {"container": "memory", "state": "ready"},
        ]))));
        // A reply this reader does not know declares nothing.
        assert!(!declares_consolidate(
            &json!({"containers": "memory-consolidate"})
        ));
        assert!(!declares_consolidate(&status(
            json!([{"name": "memory-consolidate"}])
        )));
        assert!(!declares_consolidate(&json!(null)));
    }

    /// The pass setup keeps is the one the attempt's snapshot reports.
    #[test]
    fn a_kept_consolidation_pass_reaches_the_snapshot() {
        let run_id = "consolidation-reaches-snapshot";
        let reply = json!({
            "superseded": 1,
            "banks": [{"bank": "e2e-a", "llm_calls": 2, "notes": ["a note"]}],
        });
        assert!(
            keep_consolidation(run_id, &reply, None).is_err(),
            "unregistered"
        );
        register(&CASES[0], run_id);
        assert_eq!(snapshot(run_id).consolidation, None);
        keep_consolidation(run_id, &reply, Some(2)).unwrap();
        assert_eq!(
            snapshot(run_id).consolidation,
            Some(Consolidation {
                superseded: 1,
                llm_calls: 2,
                notes: vec!["a note".to_string()],
                semantic: 0,
                unembedded: Some(2)
            })
        );
        lock_unpoisoned(runs()).remove(run_id);
    }

    #[test]
    fn a_change_reply_must_show_the_planned_memory() {
        let memory = |id: &str, text: &str| json!({"id": id, "text": text});
        let saved = |id: &str| Saved {
            id: id.into(),
            text: "new text".into(),
        };
        // A save creates; one that reinforced an existing memory is refused.
        let save = Change::Save { seed: 4 };
        let created = json!({"created": true, "memory": memory("m4", "new text")});
        assert_eq!(
            check_reply(save, &json!({}), &created).unwrap(),
            Some((4, saved("m4")))
        );
        let reinforced = json!({"created": false, "memory": memory("m4", "new text")});
        assert!(check_reply(save, &json!({}), &reinforced).is_err());
        // An update keeps the id and leaves the new text with the seed it writes.
        let update = Change::Update { seed: 3, to: 5 };
        let named = json!({"id": "m3"});
        let rewritten = json!({"memory": memory("m3", "new text")});
        assert_eq!(
            check_reply(update, &named, &rewritten).unwrap(),
            Some((5, saved("m3")))
        );
        let other = json!({"memory": memory("m9", "new text")});
        assert!(check_reply(update, &named, &other).is_err());
        // Delete and supersede answer with the memory they retired.
        for change in [
            Change::Delete { seed: 3 },
            Change::Supersede { old: 3, new: 4 },
        ] {
            let retired = json!({"memory": memory("m3", "old text")});
            assert_eq!(check_reply(change, &named, &retired).unwrap(), None);
            assert!(check_reply(change, &named, &other).is_err());
        }
        for change in [
            Change::RuleSet {
                name: "r",
                content: "",
            },
            Change::DeleteBank,
        ] {
            assert_eq!(
                check_reply(change, &json!({}), &json!({"ok": true})).unwrap(),
                None
            );
        }
    }

    #[test]
    fn the_cursor_wait_matches_the_stored_shape() {
        // Memory stores `{last_entry_id}`; older engines return it under `value`.
        let entry = "e_t_b_0_assistant";
        assert_eq!(cursor_entry(&json!({"last_entry_id": entry})), Some(entry));
        assert_eq!(
            cursor_entry(&json!({"value": {"last_entry_id": entry}})),
            Some(entry)
        );
        // The id alone, or nothing stored yet, is no cursor.
        for reply in [
            json!(entry),
            json!(null),
            json!({}),
            json!({"value": entry}),
        ] {
            assert_eq!(cursor_entry(&reply), None, "{reply}");
        }
        // The cursor stops at the newest user or assistant message, never at
        // the notices, memory's blocks or function results after it.
        let transcript = json!({"messages": [
            {"entry_id": "e_t_a_user", "message": {"role": "user", "content": []}},
            {"entry_id": "e_t_a_0_assistant", "message": {"role": "assistant", "content": []}},
            {"entry_id": "e_t_b_user", "message": {"role": "user", "content": []}},
            {"entry_id": "e_t_b_0_notice_0", "custom": {"custom_type": "model_notice",
             "data": {"kind": "hook", "text": "<memory bank=\"e2e-a\">\n</memory>"}}},
            {"entry_id": entry, "message": {"role": "assistant", "content": []},
             "origin": {"turn_id": "t_b"}},
            {"entry_id": "e_t_b_0_result", "message": {"role": "function_result", "content": []}},
            {"entry_id": "e_t_b_notice", "message": {"role": "custom", "custom_type": "notice", "content": []}},
        ]});
        assert_eq!(cursor_target(&transcript), Some(entry));
        assert_eq!(cursor_target(&json!({"messages": []})), None);
    }

    #[test]
    fn the_teacher_session_is_deleted_even_when_setup_fails_after_it() {
        let case = CASES.iter().find(|case| !case.teacher.is_empty()).unwrap();
        let run_id = "teacher-cleanup";
        // Setup's first step, then the teacher's, before any send.
        register(case, run_id);
        let session = enroll_teacher(run_id, false);
        assert_eq!(session, teacher(run_id));
        // The observer keeps the teacher's prompts apart from the subject's.
        assert_ne!(session, format!("e2e_{run_id}"));
        // The send, the turn or the extraction wait fails: nothing else ran.
        let mut run = lock_unpoisoned(runs()).remove(run_id).unwrap();
        assert_eq!(
            undo(Some(&run), run_id),
            [
                Undo::DeleteTeacher(session.clone()),
                Undo::DeleteBank(bank(run_id))
            ]
        );
        // Memory read another bank on a teacher turn: what extraction wrote
        // there goes too, before the attempt's bank.
        run.strays = vec!["main".into()];
        assert_eq!(
            undo(Some(&run), run_id),
            [
                Undo::DeleteTeacher(session.clone()),
                Undo::Purge {
                    bank: "main".into(),
                    session
                },
                Undo::DeleteBank(bank(run_id))
            ]
        );
        // No teacher, or no setup at all: the bank alone.
        run.teachers.clear();
        run.strays.clear();
        assert_eq!(undo(Some(&run), run_id), [Undo::DeleteBank(bank(run_id))]);
        assert_eq!(undo(None, run_id), [Undo::DeleteBank(bank(run_id))]);
    }

    #[test]
    fn a_teach_failing_on_a_later_turn_leaves_the_earlier_strays_for_cleanup() {
        let case = CASES.iter().find(|case| case.teacher.len() > 1).unwrap();
        let run_id = "teacher-strays";
        register(case, run_id);
        let session = enroll_teacher(run_id, false);
        // Turn 0 was read on `main`; turn 1 then failed, so its transcript
        // holds turn 0 alone.
        let turn = |id: &str, bank: &str| {
            json!({"entry_id": format!("e_{id}_0_assistant"),
                   "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
                   "origin": {"turn_id": id, "memory_bank": bank}})
        };
        let read = record_strays(run_id, &json!({"messages": [turn("t_0", "main")]}));
        assert_eq!(read, [Some("main".to_string())]);
        // A later read naming the same stray bank and the attempt's adds nothing.
        record_strays(
            run_id,
            &json!({"messages": [turn("t_0", "main"), turn("t_1", &bank(run_id))]}),
        );
        let run = lock_unpoisoned(runs()).remove(run_id).unwrap();
        assert_eq!(
            undo(Some(&run), run_id),
            [
                Undo::DeleteTeacher(session.clone()),
                Undo::Purge {
                    bank: "main".into(),
                    session
                },
                Undo::DeleteBank(bank(run_id))
            ]
        );
    }

    #[test]
    fn the_teacher_is_a_user_session_pinned_to_the_bank_with_nothing_to_call() {
        let first =
            serde_json::to_value(teacher_send("a", false, 0, "Remember this.".into(), None))
                .unwrap();
        assert_eq!(first["session_id"], "teach_a");
        assert_eq!(first["message"], "Remember this.");
        assert_eq!(first["session"]["kind"], "user");
        assert_eq!(first["session"]["metadata"]["memory_bank"], "e2e-a");
        assert_eq!(
            first["options"]["metadata"],
            json!({"memory_bank": "e2e-a"})
        );
        assert_eq!(first["options"]["functions"]["allow"], json!([]));
        let second =
            serde_json::to_value(teacher_send("a", false, 1, "And this.".into(), None)).unwrap();
        assert!(second.get("session").is_none());
        assert_ne!(first["idempotency_key"], second["idempotency_key"]);
        // The other teacher: its own session, pinned to the other bank.
        let other =
            serde_json::to_value(teacher_send("a", true, 0, "Remember.".into(), None)).unwrap();
        assert_eq!(other["session_id"], "teach_a_other");
        assert_eq!(other["session"]["kind"], "user");
        assert_eq!(other["session"]["metadata"]["memory_bank"], "e2e-a-other");
        assert_eq!(
            other["options"]["metadata"],
            json!({"memory_bank": "e2e-a-other"})
        );
        assert_eq!(other["options"]["functions"]["allow"], json!([]));
        assert_ne!(first["idempotency_key"], other["idempotency_key"]);
        assert_eq!(first["options"]["max_turns"], 1);
        // A teacher with tools: its row's allow-list, no deny, its turn cap.
        let row = super::super::tools(&super::super::tools_cases::NOTE_FROM_FAILED_FUNCTION);
        let tooled =
            serde_json::to_value(teacher_send("a", false, 0, "Fix it.".into(), row)).unwrap();
        assert_eq!(tooled["session"]["kind"], "user");
        assert_eq!(
            tooled["options"]["functions"]["allow"][0],
            "e2etest::memory::release_check_a000"
        );
        assert_eq!(tooled["options"]["functions"]["allow"][1], "memory::save");
        assert_eq!(tooled["options"]["functions"]["deny"], json!([]));
        assert_eq!(tooled["options"]["max_turns"], 8);
    }

    /// The other bank is the attempt's, never a stray to purge; cleanup
    /// deletes both teachers, purges a stray either wrote to, then trashes
    /// the other bank before the attempt's.
    #[test]
    fn the_other_teacher_and_its_bank_are_undone_and_its_bank_is_no_stray() {
        let case = CASES
            .iter()
            .find(|case| !case.other_teacher.is_empty())
            .unwrap();
        let run_id = "other-teacher";
        register(case, run_id);
        let own = enroll_teacher(run_id, false);
        lock_unpoisoned(runs()).get_mut(run_id).unwrap().other_bank = Some(other_bank(run_id));
        let other = enroll_teacher(run_id, true);
        assert_eq!(other, other_teacher(run_id));
        let turn = |id: &str, bank: &str| {
            json!({"entry_id": format!("e_{id}_0_assistant"),
                   "message": {"role": "assistant", "content": [{"type": "text", "text": "noted"}]},
                   "origin": {"turn_id": id, "memory_bank": bank}})
        };
        let read = record_strays(
            run_id,
            &json!({"messages": [turn("t_0", &other_bank(run_id)), turn("t_1", "main")]}),
        );
        assert_eq!(read.len(), 2);
        let run = lock_unpoisoned(runs()).remove(run_id).unwrap();
        assert_eq!(run.strays, ["main"]);
        let purge = |session: &str| Undo::Purge {
            bank: "main".into(),
            session: session.into(),
        };
        assert_eq!(
            undo(Some(&run), run_id),
            [
                Undo::DeleteTeacher(own.clone()),
                Undo::DeleteTeacher(other.clone()),
                purge(&own),
                purge(&other),
                Undo::DeleteBank(other_bank(run_id)),
                Undo::DeleteBank(bank(run_id))
            ]
        );
    }

    #[test]
    fn a_teacher_reply_other_than_the_fixed_one_is_reported() {
        let reply = |text: &str| {
            json!({"entry_id": "e_t_0_assistant", "origin": {"turn_id": "t"},
                   "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
        };
        let user = json!({"entry_id": "e_t_user",
                          "message": {"role": "user", "content": [{"type": "text", "text": "db-0a1b2c3d"}]}});
        let transcript = |replies: &[&str]| {
            let mut messages = vec![user.clone()];
            messages.extend(replies.iter().map(|text| reply(text)));
            json!({ "messages": messages })
        };
        // Case and the punctuation around the word do not count.
        let fixed: [&[&str]; 4] = [&["noted"], &["Noted.", "**noted**"], &["noted", "   "], &[]];
        for fixed in fixed {
            assert_eq!(
                unexpected_reply(&transcript(fixed), "noted"),
                None,
                "{fixed:?}"
            );
        }
        // A reply that restates what the user said, or refuses to keep it.
        for other in [
            "Noted: the staging host is db-0a1b2c3d.",
            "I won't remember that.",
        ] {
            assert_eq!(
                unexpected_reply(&transcript(&["noted", other]), "noted").as_deref(),
                Some(other)
            );
        }
        // Thinking is not a reply.
        let mut thought = transcript(&["noted"]);
        thought["messages"][1]["message"]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "thinking", "thinking": "the host is db-0a1b2c3d"}));
        assert_eq!(unexpected_reply(&thought, "noted"), None);
        // A step that calls a function is no reply, whatever its text says.
        let mut step = transcript(&["Checking the profile ci-0a1b2c3d.", "noted"]);
        step["messages"][1]["message"]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "function_call", "id": "c1", "function_id": "x::y"}));
        assert_eq!(unexpected_reply(&step, "noted"), None);
        assert!(assistant_texts(&step).any(|(_, text)| text.contains("ci-0a1b2c3d")));
    }

    #[tokio::test]
    async fn checkpoint_transport_failure_is_recorded_without_a_live_connection() {
        use super::super::cases::{Check, Criterion};
        use super::super::learning_checkpoints::{CaptureIssue, ExpectedCheckpoint};
        let case = Case {
            criteria: &[Criterion {
                id: "checkpoint",
                weight: 100,
                gate: true,
                description: "Checkpoint",
                label: "Checkpoint",
                check: Check::LearningCheckpoints {
                    expected: &[ExpectedCheckpoint {
                        canaries: &["port"],
                        holders_per_canary: 1,
                    }],
                },
            }],
            teacher: &["Port {port}"],
            ..CASES[0]
        };
        let run_id = "checkpoint-inert-transport";
        register(&case, run_id);
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            checkpoint(&context, &case, run_id, 0, &teacher(run_id), &bank(run_id)),
        )
        .await;
        assert!(result.expect("inert context must return promptly").is_err());
        let recorded = checkpoints(run_id).unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].issue, Some(CaptureIssue::TransportUnavailable));
        assert!(recorded[0].cursor_entry_id.is_none());
        assert!(recorded[0].memories.is_empty());
        lock_unpoisoned(runs()).remove(run_id);
    }

    #[test]
    fn the_passes_between_two_doctor_replies_are_the_difference_of_their_totals() {
        let before = json!({"ok": true, "extraction": {"passes": 3, "total": {
            "calls": 3, "created": 2, "dropped": {"known": 1}}}});
        let after = json!({"ok": true, "extraction": {"passes": 5, "total": {
            "calls": 6, "created": 2, "reinforced": 1, "dropped": {"known": 1, "rejected": 2}}}});
        assert_eq!(
            passes_between(&before, &after),
            Some(Passes {
                passes: 2,
                calls: 3,
                // A memory that predates the reply counters sends none.
                returned: None,
                no_array: None,
                rule_items: None,
                saturated: None,
                created: 0,
                reinforced: 1,
                superseded: 0,
                // `known` did not move in the window.
                dropped: BTreeMap::from([("rejected".to_string(), 2)]),
                last_error: None,
            })
        );
    }

    #[test]
    fn the_reply_counters_are_read_when_memory_reports_them() {
        let before = json!({"extraction": {"passes": 1, "total": {
            "calls": 1, "returned": 1, "no_array": 0, "rules": 0, "saturated": 1, "created": 1}}});
        let after = json!({"extraction": {"passes": 3, "total": {
            "calls": 3, "returned": 2, "no_array": 1, "rules": 0, "saturated": 2, "created": 1,
            "dropped": {"malformed": 1}}}});
        assert_eq!(
            passes_between(&before, &after),
            Some(Passes {
                passes: 2,
                calls: 2,
                returned: Some(1),
                no_array: Some(1),
                // Reported and unmoved: zero, not absent.
                rule_items: Some(0),
                saturated: Some(1),
                dropped: BTreeMap::from([("malformed".to_string(), 1)]),
                ..Passes::default()
            })
        );
    }

    #[test]
    fn a_doctor_reply_without_pass_health_records_nothing() {
        let health =
            json!({"ok": true, "checks": [], "extraction": {"passes": 1, "total": {"calls": 1}}});
        // A memory that predates the field.
        let older = json!({"ok": true, "checks": []});
        for (before, after) in [
            (Value::Null, health.clone()),
            (health.clone(), Value::Null),
            (older.clone(), health.clone()),
            (health.clone(), older.clone()),
        ] {
            assert_eq!(passes_between(&before, &after), None, "{before} -> {after}");
        }
        assert!(passes_between(&health, &health).is_some());
    }

    #[test]
    fn a_memory_restarted_in_the_window_counts_from_its_boot() {
        let before = json!({"extraction": {"passes": 9, "total": {"calls": 9}}});
        let after = json!({"extraction": {"passes": 1, "total": {"calls": 1, "created": 1}}});
        assert_eq!(
            passes_between(&before, &after),
            Some(Passes {
                passes: 1,
                calls: 1,
                created: 1,
                ..Passes::default()
            })
        );
    }

    #[test]
    fn the_last_pass_error_is_kept_as_the_doctor_states_it() {
        let before = json!({"extraction": {"passes": 0, "total": {}}});
        let failed = json!({"extraction": {"passes": 1, "last_error": "router::complete: no provider",
            "total": {"calls": 1}}});
        assert_eq!(
            passes_between(&before, &failed).and_then(|passes| passes.last_error),
            Some("router::complete: no provider".to_string())
        );
        let clean = json!({"extraction": {"passes": 1, "total": {"calls": 1}}});
        assert_eq!(
            passes_between(&before, &clean).and_then(|passes| passes.last_error),
            None
        );
        // No pass counted in the window: the error is an earlier window's.
        assert_eq!(
            passes_between(&failed, &failed).and_then(|passes| passes.last_error),
            None
        );
    }

    #[tokio::test]
    async fn an_unreachable_doctor_records_nothing_and_fails_nothing() {
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let reply = tokio::time::timeout(Duration::from_secs(2), doctor(&context))
            .await
            .expect("an unreachable doctor must return promptly");
        assert_eq!(reply, Value::Null);
        assert_eq!(passes_between(&reply, &reply), None);
    }

    #[test]
    fn a_bank_is_read_with_its_retired_memories_and_its_rules() {
        let list = json!({"total": 2, "memories": [
            {"id": "fp1", "text": "Learned.", "source": {"session_id": "teach_a", "entry_id": "e"},
             "confidence": "extracted", "created_at": 1, "updated_at": 1},
            {"id": "fp2", "text": "Saved.", "invalid_at": 5, "confidence": "stated",
             "created_at": 1, "updated_at": 5},
            // An agent's note: saved from inside a turn.
            {"id": "fp3", "text": "Noted.", "confidence": "stated",
             "source": {"session_id": "teach_a", "turn_id": "t_1"}, "created_at": 1, "updated_at": 1},
        ]});
        assert_eq!(
            memories_of(&list),
            [
                StoredMemory {
                    id: "fp1".into(),
                    text: "Learned.".into(),
                    session_id: Some("teach_a".into()),
                    live: true,
                    note: false,
                },
                StoredMemory {
                    id: "fp2".into(),
                    text: "Saved.".into(),
                    session_id: None,
                    live: false,
                    note: false,
                },
                StoredMemory {
                    id: "fp3".into(),
                    text: "Noted.".into(),
                    session_id: Some("teach_a".into()),
                    live: true,
                    note: true,
                },
            ]
        );
        let rules =
            json!({"bank": "e2e-a", "rules": [{"name": "learned", "content": "# Learned\n- x\n"}]});
        assert_eq!(
            rules_of(&rules),
            BTreeMap::from([("learned".to_string(), "# Learned\n- x\n".to_string())])
        );
        // A purge drops only the learned lines holding the run's canaries.
        let canaries = ["0a1b2c3d".to_string()];
        assert_eq!(
            without_lines("# Learned\n- keep\n- drop 0a1b2c3d\n", &canaries),
            Some("# Learned\n- keep".into())
        );
        assert_eq!(without_lines("# Learned\n- keep\n", &canaries), None);
    }
}
