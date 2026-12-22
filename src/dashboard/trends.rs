//! How one suite moves over time on one model and profile: each execution of
//! a series is a point, measured over its technically valid runs only.
//! Everything here is computed from what the read model already holds.
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::plans::store::{ExecutionParameters, ExecutionSource, StackWorker, Where};

pub(super) const NOT_RECORDED: &str = "not_recorded";
pub(super) const ANY: &str = "any";
/// Stack rows that are the runner and the engine, not workers of the stack.
pub(super) const RUNNER: &str = "harness-e2e";
const ENGINE: &str = "compose";
/// The stack row that is the Harness under test.
pub(super) const HARNESS: &str = "harness";

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub(super) struct TrendsRequest {
    /// A suite id, or the sha256 of an unsaved suite.
    #[serde(default)]
    pub suite: Option<String>,
    /// Left open (with the provider) when the model is `any`.
    #[serde(default)]
    pub provider: Option<String>,
    /// A model, or `any`: the suite's executions on every model, one line.
    #[serde(default)]
    pub model: Option<String>,
    /// Null or empty: no profile; `any`: every profile, one line; absent:
    /// the latest series that fits the rest.
    #[serde(default, deserialize_with = "present")]
    pub profile: Option<Option<String>>,
    /// A stack name, `not_recorded` or `any`; absent, or one the series
    /// never ran on: `any`.
    #[serde(default)]
    pub stack: Option<String>,
    /// Only executions started at or after this RFC 3339 instant; the series
    /// and the stacks' workers are still read over all time.
    #[serde(default, deserialize_with = "bound")]
    #[schemars(with = "Option<String>")]
    pub since: Option<DateTime<Utc>>,
    /// Only executions started at or before this RFC 3339 instant.
    #[serde(default, deserialize_with = "bound")]
    #[schemars(with = "Option<String>")]
    pub until: Option<DateTime<Utc>>,
}

/// An RFC 3339 instant; null or empty is no bound.
fn bound<'de, D: Deserializer<'de>>(value: D) -> Result<Option<DateTime<Utc>>, D::Error> {
    Option::<String>::deserialize(value)?
        .filter(|value| !value.is_empty())
        .map(|value| {
            DateTime::parse_from_rfc3339(&value)
                .map(|at| at.with_timezone(&Utc))
                .map_err(|error| {
                    D::Error::custom(format!("'{value}' is not an RFC 3339 instant: {error}"))
                })
        })
        .transpose()
}

/// A field sent as null is present: `Some(None)`.
fn present<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(value).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
pub(super) struct TrendSeriesKey {
    pub suite: String,
    pub provider: String,
    pub model: String,
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct TrendSeries {
    #[serde(flatten)]
    pub key: TrendSeriesKey,
    pub suite_label: String,
    pub executions: usize,
    pub latest_at: String,
    pub r#where: Vec<Where>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub(super) struct StackCount {
    pub name: String,
    pub executions: usize,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct TrendsResponse {
    /// Every series, latest execution first.
    pub series: Vec<TrendSeries>,
    /// The request's series, else the one with the latest execution; its
    /// provider and model, or its profile, are `any` when the request left
    /// them open.
    pub selected: Option<TrendSeriesKey>,
    /// The stack filter applied.
    pub stack: String,
    /// Of the selected series, then `not_recorded` (if any) and `any`.
    pub stacks: Vec<StackCount>,
    /// Oldest first.
    pub points: Vec<TrendPoint>,
}

/// Who ran an execution, and whether it speaks for a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum TrendRole {
    /// A GitHub run Release Control started: it validates a release.
    ReleaseControl,
    /// Any other GitHub run (a pull request, a manual dispatch, a schedule).
    CiOther,
    /// Run by this worker on the machine.
    Local,
    /// Run in Docker by this worker.
    Docker,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub(super) struct TrendSource {
    /// `local`, `docker` or `github`.
    pub kind: String,
    pub role: TrendRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_control_execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub(super) struct TrendStack {
    pub name: Option<String>,
    /// Not recorded, joined by its workers' names.
    pub matched_by_workers: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub(super) struct TrendPoint {
    pub execution_id: String,
    pub label: Option<String>,
    pub started_at: String,
    /// Its own model and profile: under `any` they differ between points.
    pub provider: String,
    pub model: String,
    pub profile: Option<String>,
    pub source: TrendSource,
    pub stack: TrendStack,
    pub engine: Option<String>,
    /// Identity per worker, runner and engine left out; null: not recorded.
    pub workers: Option<BTreeMap<String, String>>,
    /// The Harness release as one plain semver, without a leading `v`; null
    /// for a commit (`@sha7`), joined builds (`a, b`) or none recorded.
    pub release: Option<String>,
    pub planned: Option<Vec<String>>,
    /// Runs observed.
    pub runs: usize,
    /// Technically valid runs.
    pub counted: usize,
    /// When nothing counted: the execution's error, else why.
    pub reason: Option<String>,
    /// Null when nothing counted.
    pub measures: Option<TrendMeasures>,
    /// Planned tests first, in plan order, then any other that ran.
    pub tests: Vec<TrendTest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub(super) struct TrendMeasures {
    pub score_mean: Option<f64>,
    pub completed: usize,
    /// The runs planned (tests × runs per test), else the runs observed:
    /// what `completed` counts.
    pub planned: usize,
    pub duration_ms_mean: Option<f64>,
    pub input_tokens_mean: Option<f64>,
    pub function_calls_mean: Option<f64>,
    pub function_calls: Option<f64>,
    pub function_call_errors: Option<f64>,
    pub turns_mean: Option<f64>,
    pub cost_usd_mean: Option<f64>,
    pub output_tokens_mean: Option<f64>,
    pub cache_read_tokens_mean: Option<f64>,
    pub cache_write_tokens_mean: Option<f64>,
    pub reasoning_tokens_mean: Option<f64>,
    pub validation_retries_mean: Option<f64>,
    pub technical_retries_mean: Option<f64>,
    /// Root-session compactions per run.
    pub compactions_mean: Option<f64>,
    /// The largest root prompt over the window the Harness fit it into, per run.
    pub peak_context_fill_mean: Option<f64>,
    /// Prefix rewrites no compaction explains, per run.
    pub prefix_divergences_mean: Option<f64>,
    /// `<key>_mean` of each of `harness_metrics::TREND_KEYS`, null when no
    /// run measured it.
    #[serde(flatten)]
    pub harness: BTreeMap<String, Option<f64>>,
    /// The counted runs behind each mean, by its name: a run without the
    /// value is left out of it, so a group weighs each mean by these.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub samples: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub(super) struct TrendTest {
    pub id: String,
    /// `scored`, `no_score`, `technical_invalid` or `not_run`.
    pub state: String,
    /// Mean of the counted runs' scores.
    pub score: Option<f64>,
    pub behavior_sha256: Option<String>,
}

/// One run of a test as the read model holds it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TrendRun {
    pub test: String,
    pub behavior_sha256: Option<String>,
    /// Orders the runs of a test as the verdict reads them.
    pub attempt_id: String,
    /// Technically valid: only these are measured.
    pub counted: bool,
    /// The run's cause as a results document writes it; None in a
    /// projection written before causes.
    pub cause: Option<String>,
    /// The subject failed it (the Harness, its provider request or a budget),
    /// not the E2E infrastructure; such a run counts unless written before
    /// run causes. The series view ignores it.
    pub harness_failed: bool,
    pub completed: bool,
    pub score: Option<f64>,
    pub duration_ms: Option<f64>,
    pub input_tokens: Option<f64>,
    pub function_calls: Option<f64>,
    pub function_call_errors: Option<f64>,
    pub turns: Option<f64>,
    pub cost_usd: Option<f64>,
    pub output_tokens: Option<f64>,
    pub cache_read_tokens: Option<f64>,
    pub cache_write_tokens: Option<f64>,
    pub reasoning_tokens: Option<f64>,
    pub validation_retries: Option<f64>,
    pub technical_retries: Option<f64>,
    pub compactions: Option<f64>,
    pub peak_context_fill: Option<f64>,
    pub prefix_divergences: Option<f64>,
    /// What `harness_metrics::measure` read from the run.
    pub harness: BTreeMap<String, f64>,
}

/// An execution of the Console that belongs to a series.
pub(super) struct Execution<'a> {
    pub summary: &'a Value,
    pub id: &'a str,
    pub started_at: &'a str,
    pub key: TrendSeriesKey,
    pub parameters: ExecutionParameters,
    pub workers: Vec<StackWorker>,
}

/// The trends of the requested series, from the executions the Console
/// lists (its own and, marked with their parent, their native runs) and the
/// runs of each native run.
pub(super) fn trends(
    request: &TrendsRequest,
    summaries: &[Value],
    runs: &BTreeMap<String, Vec<TrendRun>>,
) -> TrendsResponse {
    let children = natives(summaries);
    let mut groups = BTreeMap::<TrendSeriesKey, Vec<Execution>>::new();
    for execution in summaries.iter().filter_map(execution) {
        groups
            .entry(execution.key.clone())
            .or_default()
            .push(execution);
    }
    for executions in groups.values_mut() {
        executions.sort_by(|left, right| instant(left.started_at).cmp(&instant(right.started_at)));
    }
    let mut ordered = groups.into_values().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        let (left, right) = (left.last().unwrap(), right.last().unwrap());
        instant(right.started_at).cmp(&instant(left.started_at))
    });
    let series = ordered
        .iter()
        .map(|executions| {
            let latest = executions.last().unwrap();
            let mut r#where = Vec::new();
            for execution in executions {
                if !r#where.contains(&execution.parameters.r#where) {
                    r#where.push(execution.parameters.r#where);
                }
            }
            TrendSeries {
                key: latest.key.clone(),
                suite_label: suite_label(latest),
                executions: executions.len(),
                latest_at: latest.started_at.to_owned(),
                r#where,
            }
        })
        .collect::<Vec<_>>();
    let asked = request.suite.is_some()
        || request.provider.is_some()
        || request.model.is_some()
        || request.profile.is_some();
    // A choice left open prefers a series Release Control ran: once CI sync
    // imports the pull-request runs, the latest series is almost always theirs.
    let fits = |executions: &&Vec<Execution>| {
        if asked {
            requested(request, &executions[0].key)
        } else {
            // Nothing asked: a series that has a trend, two executions or more.
            executions.len() > 1
        }
    };
    let release_control = |executions: &&Vec<Execution>| {
        executions
            .iter()
            .any(|execution| source(execution.summary).role == TrendRole::ReleaseControl)
    };
    let chosen = ordered
        .iter()
        .filter(fits)
        .find(release_control)
        .or_else(|| ordered.iter().find(fits));
    let Some(executions) = chosen.or(ordered.first()) else {
        return TrendsResponse {
            series,
            selected: None,
            stack: ANY.into(),
            stacks: Vec::new(),
            points: Vec::new(),
        };
    };
    // `any` model or profile: every series of the suite that shares the
    // rest, as one line.
    let (any_model, any_profile) = (any_model(request), any_profile(request));
    let mut selected = executions[0].key.clone();
    let widened;
    let executions: &[Execution] = if any_model || any_profile {
        let mut joined = summaries
            .iter()
            .filter_map(execution)
            .filter(|execution| {
                let key = &execution.key;
                key.suite == selected.suite
                    && (any_model
                        || (key.provider == selected.provider && key.model == selected.model))
                    && (any_profile || key.profile == selected.profile)
            })
            .collect::<Vec<_>>();
        joined.sort_by(|left, right| instant(left.started_at).cmp(&instant(right.started_at)));
        widened = joined;
        &widened
    } else {
        executions
    };
    if any_model {
        selected.provider = ANY.into();
        selected.model = ANY.into();
    }
    if any_profile {
        selected.profile = Some(ANY.into());
    }

    let stacks = stacks_of(executions);
    let name = |stack: &TrendStack| stack.name.clone().unwrap_or_else(|| NOT_RECORDED.into());
    // Stacks are the series', over all time; they count the executions of
    // the period.
    let within = |execution: &&Execution| {
        let at = instant(execution.started_at).0;
        request
            .since
            .is_none_or(|since| at.is_some_and(|at| at >= since))
            && request
                .until
                .is_none_or(|until| at.is_some_and(|at| at <= until))
    };
    let mut counts = Vec::<StackCount>::new();
    for (execution, stack) in executions.iter().zip(&stacks).rev() {
        let (name, count) = (name(stack), usize::from(within(&execution)));
        match counts.iter_mut().find(|known| known.name == name) {
            Some(known) => known.executions += count,
            None => counts.push(StackCount {
                name,
                executions: count,
            }),
        }
    }
    // Recorded stacks first, latest first; then the unrecorded ones and all.
    counts.sort_by_key(|count| count.name == NOT_RECORDED);
    counts.push(StackCount {
        name: ANY.into(),
        executions: executions.iter().filter(within).count(),
    });
    // A stack the series never ran on filters nothing.
    let applied = request
        .stack
        .clone()
        .filter(|stack| counts.iter().any(|count| &count.name == stack))
        .unwrap_or_else(|| ANY.into());
    let points = executions
        .iter()
        .zip(stacks)
        .filter(|(execution, stack)| {
            within(execution) && (applied == ANY || name(stack) == applied)
        })
        .map(|(execution, stack)| {
            let natives = children
                .get(execution.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let runs = natives
                .iter()
                .filter_map(|native| runs.get(native["id"].as_str()?))
                .flatten()
                .collect::<Vec<_>>();
            point(execution, stack, natives, &runs)
        })
        .collect();
    TrendsResponse {
        series,
        selected: Some(selected),
        stack: applied,
        stacks: counts,
        points,
    }
}

/// The native runs the Console lists, by the execution they belong to.
pub(super) fn natives(summaries: &[Value]) -> BTreeMap<&str, Vec<&Value>> {
    let mut children = BTreeMap::<&str, Vec<&Value>>::new();
    for summary in summaries {
        if let Some(parent) = summary["parent_plan_execution_id"].as_str() {
            children.entry(parent).or_default().push(summary);
        }
    }
    children
}

/// The execution a summary lists, when it belongs to a series: an execution
/// of the Console (not one of its native runs) that names a suite and a model.
pub(super) fn execution(summary: &Value) -> Option<Execution<'_>> {
    if summary.get("parent_plan_execution_id").is_some() {
        return None;
    }
    let parameters =
        serde_json::from_value::<ExecutionParameters>(summary["parameters"].clone()).ok()?;
    let suite = parameters.suite.as_ref()?;
    let suite = suite
        .id
        .clone()
        .or_else(|| Some(suite.sha256.clone()).filter(|sha| !sha.is_empty()))?;
    if parameters.model.is_empty() {
        return None;
    }
    Some(Execution {
        summary,
        id: summary["id"].as_str()?,
        started_at: summary["started_at"].as_str().unwrap_or_default(),
        key: TrendSeriesKey {
            suite,
            provider: parameters.provider.clone(),
            model: parameters.model.clone(),
            profile: parameters.agent.clone().filter(|agent| !agent.is_empty()),
        },
        workers: serde_json::from_value(summary["stack"].clone()).unwrap_or_default(),
        parameters,
    })
}

/// The suite's label; an unsaved one has none and reads by its size.
pub(super) fn suite_label(execution: &Execution) -> String {
    let suite = execution.parameters.suite.as_ref();
    if let Some(label) = suite
        .map(|suite| &suite.label)
        .filter(|label| !label.is_empty())
    {
        return label.clone();
    }
    if suite.is_some_and(|suite| suite.id.is_some()) {
        return execution.key.suite.clone();
    }
    match execution.parameters.scenarios.len() {
        1 => "1 test, unsaved".into(),
        count => format!("{count} tests, unsaved"),
    }
}

fn any_model(request: &TrendsRequest) -> bool {
    request.model.as_deref() == Some(ANY)
}

fn any_profile(request: &TrendsRequest) -> bool {
    matches!(&request.profile, Some(Some(profile)) if profile == ANY)
}

/// Whether a series is the one asked for: every field sent matches, `any`
/// matching every model or profile.
fn requested(request: &TrendsRequest, key: &TrendSeriesKey) -> bool {
    let matches = |asked: &Option<String>, value: &str| asked.as_deref().is_none_or(|a| a == value);
    matches(&request.suite, &key.suite)
        && (any_model(request)
            || matches(&request.provider, &key.provider) && matches(&request.model, &key.model))
        && (any_profile(request)
            || request.profile.as_ref().is_none_or(|profile| {
                profile.as_deref().filter(|p| !p.is_empty()) == key.profile.as_deref()
            }))
}

/// The stack of each execution (oldest first). One not recorded joins the
/// stack whose earliest execution ran workers of the same names.
fn stacks_of(executions: &[Execution]) -> Vec<TrendStack> {
    let mut earliest = Vec::<(&str, BTreeSet<&str>)>::new();
    for execution in executions {
        if let Some(stack) = &execution.parameters.stack {
            if !earliest.iter().any(|(name, _)| *name == stack.name) {
                earliest.push((&stack.name, names(&execution.workers)));
            }
        }
    }
    executions
        .iter()
        .map(|execution| match &execution.parameters.stack {
            Some(stack) => TrendStack {
                name: Some(stack.name.clone()),
                matched_by_workers: false,
            },
            None => {
                let workers = names(&execution.workers);
                let matched = earliest
                    .iter()
                    .find(|(_, names)| !workers.is_empty() && *names == workers)
                    .map(|(name, _)| (*name).to_owned());
                TrendStack {
                    matched_by_workers: matched.is_some(),
                    name: matched,
                }
            }
        })
        .collect()
}

fn names(workers: &[StackWorker]) -> BTreeSet<&str> {
    workers.iter().map(|worker| worker.name.as_str()).collect()
}

/// The release a worker ran: the version its compose lock resolved; on this
/// harness, which runs from its compose file and no lock, the version the
/// file pinned when it names one (`latest` does not).
fn version(worker: &StackWorker, local: bool) -> Option<String> {
    worker.resolved.clone().or_else(|| {
        worker
            .requested
            .clone()
            .filter(|version| local && !version.is_empty() && version != "latest")
    })
}

/// What identifies the build a worker ran: its commit (`@` and 7 hex, `*`
/// when the checkout had uncommitted changes), else its release. Never
/// `observed`: that is the binary's own Cargo version, which releases did
/// not always move.
pub(super) fn identity(worker: &StackWorker, local: bool) -> Option<String> {
    if let Some(commit) = worker.commit.as_deref().filter(|commit| !commit.is_empty()) {
        let dirty = if worker.dirty == Some(true) { "*" } else { "" };
        return Some(format!("@{}{dirty}", &commit[..commit.len().min(7)]));
    }
    version(worker, local)
}

/// Every worker's identity, runner and engine left out; a worker that ran
/// different builds in different groups lists them all.
fn workers(rows: &[StackWorker], local: bool) -> Option<BTreeMap<String, String>> {
    let mut builds = BTreeMap::<&str, BTreeSet<String>>::new();
    for row in rows
        .iter()
        .filter(|row| ![RUNNER, ENGINE].contains(&row.name.as_str()))
    {
        if let Some(identity) = identity(row, local) {
            builds.entry(&row.name).or_default().insert(identity);
        }
    }
    (!builds.is_empty()).then(|| {
        builds
            .into_iter()
            .map(|(name, builds)| {
                (
                    name.to_owned(),
                    builds.into_iter().collect::<Vec<_>>().join(", "),
                )
            })
            .collect()
    })
}

/// A plain release: an optional leading `v`, then exactly three numbers.
/// A pre-release, a commit and joined builds are not releases.
pub(super) fn semver_key(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let mut number = || parts.next()?.parse().ok();
    let key = (number()?, number()?, number()?);
    parts.next().is_none().then_some(key)
}

/// The Harness's identity when it is one plain release, else none.
pub(super) fn release_of(workers: Option<&BTreeMap<String, String>>) -> Option<String> {
    let identity = workers?.get(HARNESS)?;
    semver_key(identity)?;
    Some(identity.strip_prefix('v').unwrap_or(identity).to_owned())
}

/// The engine its native runs reported, else the `iii:` its stack pinned,
/// else the compose row.
fn engine(execution: &Execution, natives: &[&Value]) -> Option<String> {
    natives
        .iter()
        .find_map(|native| native["engine_version"].as_str().filter(|v| !v.is_empty()))
        .map(str::to_owned)
        .or_else(|| {
            let stack = execution.parameters.stack.as_ref()?;
            let yaml = serde_yaml::from_str::<Value>(&stack.yaml).ok()?;
            yaml["iii"].as_str().map(str::to_owned)
        })
        .or_else(|| {
            let row = execution.workers.iter().find(|row| row.name == ENGINE)?;
            row.observed.clone().or_else(|| row.requested.clone())
        })
}

pub(super) fn source(summary: &Value) -> TrendSource {
    let source =
        serde_json::from_value::<ExecutionSource>(summary["source"].clone()).unwrap_or_default();
    let kind = |kind: &str, role| TrendSource {
        kind: kind.into(),
        role,
        run_id: None,
        run_attempt: None,
        release_control_execution_id: None,
        url: None,
    };
    match source {
        ExecutionSource::Local => kind("local", TrendRole::Local),
        ExecutionSource::Docker { .. } => kind("docker", TrendRole::Docker),
        ExecutionSource::Github {
            run_id,
            run_attempt,
            url,
            release_control_execution_id,
            ..
        } => {
            let role = if release_control_execution_id.is_some() {
                TrendRole::ReleaseControl
            } else {
                TrendRole::CiOther
            };
            TrendSource {
                run_id: Some(run_id),
                run_attempt: Some(run_attempt),
                release_control_execution_id,
                url: Some(url).filter(|url| !url.is_empty()),
                ..kind("github", role)
            }
        }
    }
}

pub(super) fn point(
    execution: &Execution,
    stack: TrendStack,
    natives: &[&Value],
    runs: &[&TrendRun],
) -> TrendPoint {
    let planned = &execution.parameters.scenarios;
    let counted = runs
        .iter()
        .filter(|run| run.counted)
        .copied()
        .collect::<Vec<_>>();
    let measures = measures(runs, planned_runs(&execution.parameters, runs.len()));
    let mut ids = planned.iter().map(String::as_str).collect::<Vec<_>>();
    for run in runs {
        if !ids.contains(&run.test.as_str()) {
            ids.push(&run.test);
        }
    }
    let tests = ids
        .into_iter()
        .map(|id| {
            let ran = runs.iter().filter(|run| run.test == id).collect::<Vec<_>>();
            let valid = ran
                .iter()
                .filter(|run| run.counted)
                .map(|run| **run)
                .collect::<Vec<_>>();
            let score = mean(valid.iter().map(|run| run.score));
            TrendTest {
                id: id.to_owned(),
                state: if ran.is_empty() {
                    "not_run"
                } else if valid.is_empty() {
                    "technical_invalid"
                } else if score.is_some() {
                    "scored"
                } else {
                    "no_score"
                }
                .into(),
                score,
                behavior_sha256: ran.iter().find_map(|run| run.behavior_sha256.clone()),
            }
        })
        .collect();
    let summary = execution.summary;
    let source = source(summary);
    let local = source.kind == "local";
    let workers = workers(&execution.workers, local);
    TrendPoint {
        execution_id: execution.id.to_owned(),
        label: summary["label"]
            .as_str()
            .filter(|label| !label.is_empty())
            .map(str::to_owned),
        started_at: execution.started_at.to_owned(),
        provider: execution.key.provider.clone(),
        model: execution.key.model.clone(),
        profile: execution.key.profile.clone(),
        source,
        stack,
        engine: engine(execution, natives),
        release: release_of(workers.as_ref()),
        workers,
        planned: (!planned.is_empty()).then(|| planned.clone()),
        runs: runs.len(),
        counted: counted.len(),
        reason: counted.is_empty().then(|| {
            summary["first_failure"]["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if runs.is_empty() {
                        "No run was recorded".into()
                    } else {
                        "Every run is technically invalid".into()
                    }
                })
        }),
        measures,
        tests,
    }
}

/// The planned runs (tests × runs per test), else the runs observed:
/// what `completed` counts.
pub(super) fn planned_runs(parameters: &ExecutionParameters, observed: usize) -> usize {
    if parameters.scenarios.is_empty() {
        observed
    } else {
        parameters.scenarios.len() * parameters.runs.max(1) as usize
    }
}

/// The counted runs' measures; none counted is none. A run that lacks a
/// value is left out of its mean, never counted as zero.
pub(super) fn measures(runs: &[&TrendRun], planned: usize) -> Option<TrendMeasures> {
    let counted = runs
        .iter()
        .filter(|run| run.counted)
        .copied()
        .collect::<Vec<_>>();
    if counted.is_empty() {
        return None;
    }
    let mut samples = BTreeMap::new();
    let mut mean_of = |name: &str, value: fn(&TrendRun) -> Option<f64>| {
        let present = counted.iter().filter(|run| value(run).is_some()).count();
        samples.insert(name.to_string(), present);
        mean(counted.iter().map(|run| value(run)))
    };
    Some(TrendMeasures {
        score_mean: mean_of("score_mean", |run| run.score),
        completed: counted.iter().filter(|run| run.completed).count(),
        planned,
        duration_ms_mean: mean_of("duration_ms_mean", |run| run.duration_ms),
        input_tokens_mean: mean_of("input_tokens_mean", |run| run.input_tokens),
        function_calls_mean: mean_of("function_calls_mean", |run| run.function_calls),
        function_calls: sum(counted.iter().map(|run| run.function_calls)),
        function_call_errors: sum(counted.iter().map(|run| run.function_call_errors)),
        turns_mean: mean_of("turns_mean", |run| run.turns),
        cost_usd_mean: mean_of("cost_usd_mean", |run| run.cost_usd),
        output_tokens_mean: mean_of("output_tokens_mean", |run| run.output_tokens),
        cache_read_tokens_mean: mean_of("cache_read_tokens_mean", |run| run.cache_read_tokens),
        cache_write_tokens_mean: mean_of("cache_write_tokens_mean", |run| run.cache_write_tokens),
        reasoning_tokens_mean: mean_of("reasoning_tokens_mean", |run| run.reasoning_tokens),
        validation_retries_mean: mean_of("validation_retries_mean", |run| run.validation_retries),
        technical_retries_mean: mean_of("technical_retries_mean", |run| run.technical_retries),
        compactions_mean: mean_of("compactions_mean", |run| run.compactions),
        peak_context_fill_mean: mean_of("peak_context_fill_mean", |run| run.peak_context_fill),
        prefix_divergences_mean: mean_of("prefix_divergences_mean", |run| run.prefix_divergences),
        harness: crate::harness_metrics::TREND_KEYS
            .iter()
            .map(|key| {
                let name = format!("{key}_mean");
                let values = counted.iter().map(|run| run.harness.get(*key).copied());
                samples.insert(name.clone(), values.clone().flatten().count());
                (name, mean(values))
            })
            .collect(),
        samples,
    })
}

/// The mean of the values present; none present is none.
pub(super) fn mean(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let values = values.flatten().collect::<Vec<_>>();
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

pub(super) fn sum(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    values
        .flatten()
        .fold(None, |total, value| Some(total.unwrap_or(0.0) + value))
}

/// RFC 3339 instants compare as instants, whatever their offset.
pub(super) fn instant(value: &str) -> (Option<DateTime<Utc>>, &str) {
    (
        DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|at| at.with_timezone(&Utc)),
        value,
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::plans::store::WorkerSource;
    use serde_json::json;

    /// A packaged worker as a lock that asked for `latest` records it.
    pub(in crate::dashboard) fn worker(
        name: &str,
        resolved: Option<&str>,
        observed: Option<&str>,
    ) -> StackWorker {
        StackWorker {
            name: name.into(),
            source: WorkerSource::Package,
            requested: Some("latest".into()),
            resolved: resolved.map(str::to_owned),
            observed: observed.map(str::to_owned),
            commit: None,
            dirty: None,
            groups: Vec::new(),
        }
    }

    /// An execution of the Console as `execution_summaries` lists it.
    pub(in crate::dashboard) fn listed(
        id: &str,
        at: &str,
        stack: Option<&str>,
        workers: &[&str],
    ) -> Value {
        json!({
            "id": id, "label": "", "started_at": at, "source": {"kind": "local"},
            "stack": workers.iter().map(|name| worker(name, Some("1.0.0"), None)).collect::<Vec<_>>(),
            "parameters": {
                "suite": {"id": "regression", "label": "Regression", "sha256": "sha256:r"},
                "scenarios": [], "runs": 1, "technical_retries": 0,
                "model": "flash", "provider": "deepseek", "agent": null, "where": "github",
                "stack": stack.map(|name| json!({"name": name, "yaml": "iii: 0.24.2\n", "sha256": ""})),
            },
        })
    }

    pub(in crate::dashboard) fn native(id: &str, parent: &str) -> Value {
        json!({"id": id, "parent_plan_execution_id": parent, "engine_version": "0.24.3"})
    }

    pub(in crate::dashboard) fn run(
        test: &str,
        counted: bool,
        completed: bool,
        score: Option<f64>,
    ) -> TrendRun {
        TrendRun {
            test: test.into(),
            behavior_sha256: Some(format!("sha256:{test}")),
            attempt_id: String::new(),
            counted,
            cause: None,
            harness_failed: false,
            completed,
            score,
            duration_ms: Some(1_000.0),
            input_tokens: Some(100.0),
            function_calls: Some(10.0),
            function_call_errors: Some(1.0),
            turns: Some(5.0),
            cost_usd: Some(0.25),
            output_tokens: Some(40.0),
            cache_read_tokens: Some(500.0),
            cache_write_tokens: Some(30.0),
            reasoning_tokens: Some(8.0),
            validation_retries: Some(1.0),
            technical_retries: Some(0.0),
            compactions: Some(2.0),
            peak_context_fill: Some(0.5),
            prefix_divergences: Some(1.0),
            harness: BTreeMap::from([("error_spans".to_owned(), 3.0)]),
        }
    }

    /// Software engineering on Sep 24: 15 planned, 13 ran (one of them
    /// technically invalid, one valid but incomplete), two never ran.
    fn sep_24(runs_per_test: u32) -> TrendPoint {
        let planned = (1..=15).map(|n| format!("t{n:02}")).collect::<Vec<_>>();
        let mut execution = listed(
            "plan-a",
            "2026-09-24T10:00:00Z",
            Some("default"),
            &["harness"],
        );
        execution["parameters"]["scenarios"] = json!(planned);
        execution["parameters"]["runs"] = json!(runs_per_test);
        let mut runs = planned[..11]
            .iter()
            .map(|test| run(test, true, true, Some(100.0)))
            .collect::<Vec<_>>();
        runs.push(run("t12", true, false, Some(50.0)));
        runs.push(TrendRun {
            input_tokens: Some(1_000_000.0),
            duration_ms: Some(9_000_000.0),
            function_calls: Some(1_000.0),
            turns: Some(1_000.0),
            cost_usd: Some(9.0),
            output_tokens: Some(1_000_000.0),
            validation_retries: Some(50.0),
            technical_retries: Some(2.0),
            ..run("t13", false, true, Some(0.0))
        });
        let response = trends(
            &TrendsRequest::default(),
            &[execution, native("n1", "plan-a")],
            &BTreeMap::from([("n1".to_owned(), runs)]),
        );
        response.points.into_iter().next().unwrap()
    }

    #[test]
    fn a_case_run_several_times_scores_the_mean_of_its_rounds() {
        let mut execution = listed(
            "plan-a",
            "2026-09-24T10:00:00Z",
            Some("default"),
            &["harness"],
        );
        execution["parameters"]["scenarios"] = json!(["t01"]);
        execution["parameters"]["runs"] = json!(3);
        let runs = [0.0, 100.0, 100.0]
            .map(|score| run("t01", true, true, Some(score)))
            .to_vec();
        let response = trends(
            &TrendsRequest::default(),
            &[execution, native("n1", "plan-a")],
            &BTreeMap::from([("n1".to_owned(), runs)]),
        );
        let point = response.points.into_iter().next().unwrap();
        let mean = 200.0 / 3.0;
        assert_eq!(point.tests[0].score, Some(mean));
        let measures = point.measures.unwrap();
        // The failed round weighs a third, not the whole case.
        assert_eq!(
            (measures.score_mean, measures.samples["score_mean"]),
            (Some(mean), 3)
        );
        assert_eq!((measures.completed, measures.planned), (3, 3));
    }

    #[test]
    fn an_invalid_run_is_left_out_of_every_measure() {
        let point = sep_24(1);
        assert_eq!((point.runs, point.counted, point.reason), (13, 12, None));
        let measures = point.measures.unwrap();
        assert_eq!(measures.score_mean, Some((11.0 * 100.0 + 50.0) / 12.0));
        assert_eq!(measures.duration_ms_mean, Some(1_000.0));
        assert_eq!(measures.input_tokens_mean, Some(100.0));
        assert_eq!(measures.function_calls_mean, Some(10.0));
        assert_eq!(measures.function_calls, Some(120.0));
        assert_eq!(measures.function_call_errors, Some(12.0));
        assert_eq!(measures.turns_mean, Some(5.0));
        assert_eq!(measures.cost_usd_mean, Some(0.25));
        assert_eq!(measures.output_tokens_mean, Some(40.0));
        assert_eq!(measures.cache_read_tokens_mean, Some(500.0));
        assert_eq!(measures.cache_write_tokens_mean, Some(30.0));
        assert_eq!(measures.reasoning_tokens_mean, Some(8.0));
        assert_eq!(measures.compactions_mean, Some(2.0));
        assert_eq!(measures.peak_context_fill_mean, Some(0.5));
        assert_eq!(measures.prefix_divergences_mean, Some(1.0));
        assert_eq!(measures.harness["error_spans_mean"], Some(3.0));
        // Every Harness mean is in the point, null when no run measured it.
        assert_eq!(measures.harness["reconciled_p95_ms_mean"], None);
        assert_eq!(
            measures.harness.len(),
            crate::harness_metrics::TREND_KEYS.len()
        );
        assert_eq!(measures.validation_retries_mean, Some(1.0));
        assert_eq!(measures.technical_retries_mean, Some(0.0));
        let invalid = &point.tests[12];
        assert_eq!(
            (invalid.id.as_str(), invalid.state.as_str(), invalid.score),
            ("t13", "technical_invalid", None)
        );
    }

    #[test]
    fn measures_count_only_counted_runs_and_keep_the_planned_runs_given() {
        let invalid = run("t01", false, true, Some(10.0));
        let scored = run("t01", true, true, Some(80.0));
        let unpriced = TrendRun {
            cost_usd: None,
            validation_retries: Some(3.0),
            ..run("t02", true, false, Some(40.0))
        };
        assert_eq!(measures(&[&invalid], 4), None);
        let m = measures(&[&scored, &unpriced, &invalid], 4).unwrap();
        assert_eq!((m.completed, m.planned, m.score_mean), (1, 4, Some(60.0)));
        // A run without a cost is left out of the mean, never counted as zero.
        assert_eq!(m.cost_usd_mean, Some(0.25));
        assert_eq!(m.validation_retries_mean, Some(2.0));
    }

    #[test]
    fn each_mean_says_how_many_counted_runs_it_is_over() {
        let unmeasured = TrendRun {
            peak_context_fill: None,
            ..run("t02", true, true, Some(40.0))
        };
        let m = measures(
            &[
                &run("t01", true, true, Some(80.0)),
                &unmeasured,
                &run("t03", false, true, Some(10.0)),
            ],
            3,
        )
        .unwrap();
        assert_eq!(m.samples["score_mean"], 2);
        // A group weighs this mean by the one run that measured it.
        assert_eq!(m.samples["peak_context_fill_mean"], 1);
        let means = serde_json::to_value(&m).unwrap();
        let means = means
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| key.ends_with("_mean"))
            .collect::<Vec<_>>();
        assert_eq!(m.samples.keys().collect::<Vec<_>>(), means);
    }

    #[test]
    fn tests_completed_counts_valid_completed_runs_over_the_planned_tests() {
        let point = sep_24(1);
        let measures = point.measures.unwrap();
        // t12 did not complete and t13 does not count.
        assert_eq!((measures.completed, measures.planned), (11, 15));
        assert_eq!(point.planned.unwrap().len(), 15);
        let states = point
            .tests
            .iter()
            .map(|test| (test.id.as_str(), test.state.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(states.len(), 15);
        assert_eq!(states[11], ("t12", "scored"));
        assert_eq!(&states[13..], [("t14", "not_run"), ("t15", "not_run")]);
        assert_eq!(point.tests[13].behavior_sha256, None);
        // Runs, as `completed` counts them: each planned test twice.
        assert_eq!(sep_24(2).measures.unwrap().planned, 30);
    }

    #[test]
    fn a_worker_is_its_commit_else_its_lock_version_never_what_it_observed() {
        // The binary reported a frozen Cargo version while 1.8.36 ran.
        let harness = worker("harness", Some("1.8.36"), Some("1.8.8-rc.3"));
        assert_eq!(identity(&harness, false).as_deref(), Some("1.8.36"));
        let latest = worker("state", None, Some("0.22.17"));
        assert_eq!(identity(&latest, false), None);
        assert_eq!(identity(&latest, true), None);
        // This harness runs from its compose file: a concrete pin names the
        // release there, and only there.
        let pinned = StackWorker {
            requested: Some("0.22.17".into()),
            ..latest.clone()
        };
        assert_eq!(identity(&pinned, true).as_deref(), Some("0.22.17"));
        assert_eq!(identity(&pinned, false), None);
        let built = StackWorker {
            commit: Some(format!("3f2a9c1{}", "d".repeat(33))),
            dirty: Some(true),
            ..harness.clone()
        };
        assert_eq!(identity(&built, false).as_deref(), Some("@3f2a9c1*"));

        // The runner and the engine are not workers of the stack.
        let rows = [
            harness,
            latest,
            worker(RUNNER, Some("0.17.0"), Some("0.17.0")),
            worker(ENGINE, None, Some("0.24.3")),
        ];
        assert_eq!(
            workers(&rows, false),
            Some(BTreeMap::from([("harness".into(), "1.8.36".into())]))
        );
        assert_eq!(workers(&[], false), None);
    }

    #[test]
    fn a_release_is_one_plain_semver_ordered_by_its_numbers() {
        assert_eq!(semver_key("1.9.3"), Some((1, 9, 3)));
        assert_eq!(semver_key("v1.9.3"), Some((1, 9, 3)));
        assert!(semver_key("1.10.0") > semver_key("1.9.3"));
        for not_a_release in [
            "@abc1234",
            "@abc1234*",
            "latest",
            "1.9.3, 1.9.4",
            "1.9",
            "1.9.3-rc.1",
            "",
        ] {
            assert_eq!(semver_key(not_a_release), None, "{not_a_release:?}");
        }
        let harness = |id: &str| BTreeMap::from([(HARNESS.to_owned(), id.to_owned())]);
        for (id, release) in [
            ("1.9.3", Some("1.9.3")),
            ("v1.9.3", Some("1.9.3")),
            ("@3f2a9c1", None),
            ("1.9.3, 1.9.4", None),
        ] {
            assert_eq!(release_of(Some(&harness(id))).as_deref(), release, "{id:?}");
        }
        let other = BTreeMap::from([("state".to_owned(), "1.9.3".to_owned())]);
        assert_eq!(release_of(Some(&other)), None);
        assert_eq!(release_of(None), None);
    }

    #[test]
    fn a_point_carries_its_role_and_its_release() {
        let github = json!({
            "kind": "github", "repository": "o/r", "run_id": 7, "run_attempt": 1, "url": "",
            "release_control_execution_id": "75b03d86",
        });
        let mut rc = listed("rc", "2026-09-20T10:00:00Z", None, &["harness"]);
        rc["source"] = github.clone();
        let mut pr = listed("pr", "2026-09-21T10:00:00Z", None, &["harness"]);
        pr["source"] = json!({
            "kind": "github", "repository": "o/r", "run_id": 8, "run_attempt": 1, "url": "",
            "release_control_execution_id": null,
        });
        pr["stack"][0]["commit"] = json!(format!("3f2a9c1{}", "d".repeat(33)));
        let mut docker = listed(
            "docker",
            "2026-09-22T10:00:00Z",
            None,
            &["harness", "harness"],
        );
        docker["source"] = json!({"kind": "docker", "attempt": 1, "phase": "done", "groups": []});
        docker["stack"][1]["resolved"] = json!("1.0.1");
        let local = listed("local", "2026-09-23T10:00:00Z", None, &[]);
        let response = trends(
            &TrendsRequest::default(),
            &[rc, pr, docker, local],
            &BTreeMap::new(),
        );
        let seen = response
            .points
            .iter()
            .map(|point| {
                (
                    point.execution_id.as_str(),
                    point.source.role,
                    point.release.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            seen,
            [
                ("rc", TrendRole::ReleaseControl, Some("1.0.0")),
                ("pr", TrendRole::CiOther, None),
                ("docker", TrendRole::Docker, None),
                ("local", TrendRole::Local, None),
            ]
        );
        assert_eq!(
            serde_json::to_value(TrendRole::CiOther).unwrap(),
            json!("ci_other")
        );
    }

    #[test]
    fn an_unrecorded_stack_joins_the_stack_whose_first_execution_ran_the_same_workers() {
        let summaries = [
            listed("e1", "2026-09-20T10:00:00Z", Some("default"), &["a", "b"]),
            listed(
                "e2",
                "2026-09-21T10:00:00Z",
                Some("default"),
                &["a", "b", "c"],
            ),
            listed("e3", "2026-09-22T10:00:00Z", None, &["b", "a"]),
            // Only the first execution under a stack names its workers.
            listed("e4", "2026-09-23T10:00:00Z", None, &["a", "b", "c"]),
            listed("e5", "2026-09-24T10:00:00Z", Some("18w"), &["x"]),
        ];
        let runs = BTreeMap::new();
        // No stack asked: every execution of the series.
        let latest = trends(&TrendsRequest::default(), &summaries, &runs);
        assert_eq!(latest.stack, ANY);
        assert_eq!(
            latest
                .points
                .iter()
                .map(|p| p.execution_id.as_str())
                .collect::<Vec<_>>(),
            ["e1", "e2", "e3", "e4", "e5"]
        );
        let count = |name: &str, executions| StackCount {
            name: name.into(),
            executions,
        };
        assert_eq!(
            latest.stacks,
            [
                count("18w", 1),
                count("default", 3),
                count(NOT_RECORDED, 1),
                count(ANY, 5)
            ]
        );

        let request = |stack: &str| TrendsRequest {
            stack: Some(stack.into()),
            ..TrendsRequest::default()
        };
        let default = trends(&request("default"), &summaries, &runs);
        assert_eq!(
            default
                .points
                .iter()
                .map(|p| (p.execution_id.as_str(), p.stack.matched_by_workers))
                .collect::<Vec<_>>(),
            [("e1", false), ("e2", false), ("e3", true)]
        );
        let unrecorded = trends(&request(NOT_RECORDED), &summaries, &runs);
        assert_eq!(unrecorded.points[0].execution_id, "e4");
        assert_eq!(
            unrecorded.points[0].stack,
            TrendStack {
                name: None,
                matched_by_workers: false
            }
        );
        assert_eq!(trends(&request("18w"), &summaries, &runs).points.len(), 1);
        // A stack the series never ran on filters nothing, and says so.
        let gone = trends(&request("gone"), &summaries, &runs);
        assert_eq!(gone.stack, ANY);
        assert_eq!(gone.points.len(), 5);
    }

    #[test]
    fn a_period_limits_the_points_and_the_stack_counts_not_the_series_or_the_matching() {
        let mut other = listed("other", "2026-09-25T10:00:00Z", None, &[]);
        other["parameters"]["model"] = json!("pro");
        let summaries = [
            listed("e1", "2026-09-20T10:00:00Z", Some("default"), &["a", "b"]),
            listed("e2", "2026-09-22T10:00:00Z", None, &["a", "b"]),
            listed("e3", "2026-09-24T10:00:00Z", Some("18w"), &["x"]),
            other,
        ];
        let request = serde_json::from_value::<TrendsRequest>(json!({
            "model": "flash", "since": "2026-09-21T00:00:00-03:00", "until": "2026-09-22T10:00:00Z",
        }))
        .unwrap();
        let response = trends(&request, &summaries, &BTreeMap::new());
        // Every series, over all time.
        assert_eq!(
            response
                .series
                .iter()
                .map(|series| series.executions)
                .collect::<Vec<_>>(),
            [1, 3]
        );
        // Both bounds hold; e2 matched the stack of e1, before the period.
        let [point] = response.points.as_slice() else {
            panic!("one point: {:?}", response.points);
        };
        assert_eq!(point.execution_id, "e2");
        assert_eq!(point.stack.name.as_deref(), Some("default"));
        assert!(point.stack.matched_by_workers);
        let count = |name: &str, executions| StackCount {
            name: name.into(),
            executions,
        };
        assert_eq!(
            response.stacks,
            [count("18w", 0), count("default", 1), count(ANY, 1)]
        );
        for bad in [
            json!({"since": "yesterday"}),
            json!({"until": "2026-09-22"}),
        ] {
            let error = serde_json::from_value::<TrendsRequest>(bad).unwrap_err();
            assert!(error.to_string().contains("RFC 3339"), "{error}");
        }
    }

    #[test]
    fn series_are_suite_provider_model_and_profile() {
        let at = |day: u32| format!("2026-09-{day:02}T10:00:00Z");
        let mut other_sha = listed("b", &at(2), None, &[]);
        other_sha["parameters"]["suite"]["sha256"] = json!("sha256:changed");
        let mut profiled = listed("c", &at(3), None, &[]);
        profiled["parameters"]["agent"] = json!("tech-lead");
        let mut unsaved = listed("d", &at(4), None, &[]);
        unsaved["parameters"]["suite"] = json!({"label": "", "sha256": "sha256:unsaved"});
        unsaved["parameters"]["scenarios"] =
            json!(["form_flow_build", "state_machine_canvas_build"]);
        let mut no_suite = listed("e", &at(5), None, &[]);
        no_suite["parameters"]
            .as_object_mut()
            .unwrap()
            .remove("suite");
        let mut no_model = listed("f", &at(6), None, &[]);
        no_model["parameters"]["model"] = json!("");
        let mut child = listed("g", &at(7), None, &[]);
        child["parent_plan_execution_id"] = json!("a");
        let summaries = [
            listed("a", &at(1), None, &[]),
            other_sha,
            profiled,
            unsaved,
            no_suite,
            no_model,
            child,
        ];
        let runs = BTreeMap::new();
        let response = trends(&TrendsRequest::default(), &summaries, &runs);
        let key = |suite: &str, profile: Option<&str>| TrendSeriesKey {
            suite: suite.into(),
            provider: "deepseek".into(),
            model: "flash".into(),
            profile: profile.map(str::to_owned),
        };
        assert_eq!(
            response
                .series
                .iter()
                .map(|series| (series.key.clone(), series.executions))
                .collect::<Vec<_>>(),
            [
                (key("sha256:unsaved", None), 1),
                (key("regression", Some("tech-lead")), 1),
                (key("regression", None), 2),
            ]
        );
        assert_eq!(response.series[0].suite_label, "2 tests, unsaved");
        assert_eq!(response.series[2].suite_label, "Regression");
        assert_eq!(response.series[2].latest_at, at(2));
        // Nothing asked: the latest series with a trend, not the latest one-off.
        assert_eq!(response.selected, Some(key("regression", None)));

        let asked = |request: Value| {
            let request = serde_json::from_value::<TrendsRequest>(request).unwrap();
            trends(&request, &summaries, &runs).selected
        };
        assert_eq!(
            asked(json!({"suite": "regression", "profile": null})),
            Some(key("regression", None))
        );
        assert_eq!(
            asked(json!({"suite": "regression", "profile": ""})),
            Some(key("regression", None))
        );
        // No profile sent: the suite's latest series, whatever its profile.
        assert_eq!(
            asked(json!({"suite": "regression"})),
            Some(key("regression", Some("tech-lead")))
        );
    }

    #[test]
    fn a_choice_left_open_takes_a_release_control_series_first() {
        let github = |id: &str, day: u32, suite: &str, rc: Option<&str>| {
            let mut execution = listed(id, &format!("2026-09-{day:02}T10:00:00Z"), None, &[]);
            execution["source"] = json!({
                "kind": "github", "repository": "o/r", "run_id": day, "run_attempt": 1, "url": "",
                "release_control_execution_id": rc,
            });
            execution["parameters"]["suite"]["id"] = json!(suite);
            execution
        };
        let summaries = [
            github("a", 1, "regression", Some("rc-1")),
            github("b", 2, "regression", Some("rc-2")),
            github("c", 3, "pr", None),
            github("d", 4, "pr", None),
        ];
        let runs = BTreeMap::new();
        let suite = |request: Value| {
            let request = serde_json::from_value::<TrendsRequest>(request).unwrap();
            trends(&request, &summaries, &runs).selected.unwrap().suite
        };
        assert_eq!(suite(json!({})), "regression");
        assert_eq!(
            suite(json!({"provider": "deepseek", "model": "flash"})),
            "regression"
        );
        // No Release Control series fits: the latest that does.
        assert_eq!(suite(json!({"suite": "pr"})), "pr");
    }

    #[test]
    fn any_model_or_profile_draws_the_suites_executions_on_one_line() {
        let at = |day: u32| format!("2026-09-{day:02}T10:00:00Z");
        let mut opus = listed("b", &at(2), None, &[]);
        opus["parameters"]["provider"] = json!("anthropic");
        opus["parameters"]["model"] = json!("opus");
        let mut profiled = listed("c", &at(3), None, &[]);
        profiled["parameters"]["agent"] = json!("tech-lead");
        let mut other = listed("d", &at(4), None, &[]);
        other["parameters"]["suite"] = json!({"id": "se", "label": "SE", "sha256": "sha256:s"});
        let summaries = [listed("a", &at(1), None, &[]), opus, profiled, other];
        let runs = BTreeMap::new();
        let asked = |request: Value| {
            let request = serde_json::from_value::<TrendsRequest>(request).unwrap();
            let response = trends(&request, &summaries, &runs);
            let points = response
                .points
                .iter()
                .map(|point| {
                    format!(
                        "{} {}/{} {}",
                        point.execution_id,
                        point.provider,
                        point.model,
                        point.profile.as_deref().unwrap_or("-")
                    )
                })
                .collect::<Vec<_>>();
            (response.selected.unwrap(), points, response.series.len())
        };
        let key = |provider: &str, model: &str, profile: Option<&str>| TrendSeriesKey {
            suite: "regression".into(),
            provider: provider.into(),
            model: model.into(),
            profile: profile.map(str::to_owned),
        };

        let (selected, points, series) =
            asked(json!({"suite": "regression", "model": "any", "profile": null}));
        assert_eq!(selected, key("any", "any", None));
        assert_eq!(points, ["a deepseek/flash -", "b anthropic/opus -"]);
        // The pickers still list every concrete series.
        assert_eq!(series, 4);

        let (selected, points, _) = asked(
            json!({"suite": "regression", "provider": "any", "model": "any", "profile": "any"}),
        );
        assert_eq!(selected, key("any", "any", Some("any")));
        assert_eq!(
            points,
            [
                "a deepseek/flash -",
                "b anthropic/opus -",
                "c deepseek/flash tech-lead"
            ]
        );

        let (selected, points, _) = asked(
            json!({"suite": "regression", "provider": "deepseek", "model": "flash", "profile": "any"}),
        );
        assert_eq!(selected, key("deepseek", "flash", Some("any")));
        assert_eq!(points, ["a deepseek/flash -", "c deepseek/flash tech-lead"]);

        // A concrete request is one series, as before.
        let (selected, points, _) = asked(
            json!({"suite": "regression", "provider": "anthropic", "model": "opus", "profile": null}),
        );
        assert_eq!(selected, key("anthropic", "opus", None));
        assert_eq!(points, ["b anthropic/opus -"]);
    }

    #[test]
    fn an_execution_with_no_counted_run_has_no_measures_and_says_why() {
        let mut failed = listed("failed", "2026-09-22T10:00:00Z", Some("default"), &[]);
        failed["parameters"]["scenarios"] = json!(["t01"]);
        failed["first_failure"] =
            json!({"kind": "execution", "message": "No group of this run left a native run"});
        let invalid = listed("invalid", "2026-09-23T10:00:00Z", Some("default"), &[]);
        let summaries = [failed, invalid, native("n1", "invalid")];
        let runs = BTreeMap::from([("n1".to_owned(), vec![run("t01", false, false, None)])]);
        let points = trends(&TrendsRequest::default(), &summaries, &runs).points;
        assert_eq!(
            points
                .iter()
                .map(|p| (p.runs, p.counted, p.measures.is_none(), p.reason.as_deref()))
                .collect::<Vec<_>>(),
            [
                (0, 0, true, Some("No group of this run left a native run")),
                (1, 0, true, Some("Every run is technically invalid")),
            ]
        );
        assert_eq!(points[0].tests[0].state, "not_run");
        // Without a native report the engine is the one its stack pinned.
        assert_eq!(points[0].engine.as_deref(), Some("0.24.2"));
        assert_eq!(points[1].engine.as_deref(), Some("0.24.3"));
    }
}
