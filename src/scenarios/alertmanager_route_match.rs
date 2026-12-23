//! Refactor Alertmanager route matching onto an iii function.
//!
//! The subject clones a pinned `prometheus/alertmanager` bundle and moves
//! `dispatch.Route.Match` onto `route::match`. The runner scores that function
//! by calling it on the iii stack with the route trees and label sets of
//! `TestRouteMatch` and `conf.good.yml`, every name drawn fresh for the probe,
//! and compares each answer with its own copy of Alertmanager's matching.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;
use url::{Position, Url};

use crate::artifact::sha256_bytes;
use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, mechanism, ArtifactExpectation, Capability, CapturedDeliverable,
    CapturedInvariant, DeliverableContract, ExecutionPolicy, ExecutionRealism, HumanHorizon,
    InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase,
    ScenarioCharacterization, ScenarioObservation, ScenarioSpec, ShadowMode,
};

pub const ID: &str = "alertmanager_route_match";
pub const CANONICAL_SEED: u64 = 0x616c_7274_0001;

const UPSTREAM_REPOSITORY: &str = "prometheus/alertmanager";
const UPSTREAM_URL: &str = "https://github.com/prometheus/alertmanager";
const UPSTREAM_TAG: &str = "v0.34.1";
const PINNED_REVISION: &str = "73c6bfe7393929211294c1954f30d8ed78e4d0ad";
const PINNED_TREE: &str = "285e2549c75984bd4b0a6fddebf8a045dd6a76b6";
const FUNCTION_ID: &str = "route::match";
const DELIVERABLE_ID: &str = "route_match_audit";
const BUNDLE_RELATIVE_PATH: &str = "input/repository.bundle";
const MANIFEST_RELATIVE_PATH: &str = "input/case.json";
const CHECKOUT_RELATIVE_PATH: &str = "checkout";
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// Covers a cold module download and build of the dispatch package.
const GO_TEST_TIMEOUT: Duration = Duration::from_secs(600);
const CLOSED_ENGINE_URL: &str = "ws://127.0.0.1:9";
const PROTECTED_PATHS: &[&str] = &["notify", "api", "config/testdata"];

const PUBLIC_MANIFEST: &str =
    include_str!("../../tests/fixtures/alertmanager-route-match/manifest.json");
const CASES_JSON: &str = include_str!("../../tests/fixtures/alertmanager-route-match/cases.json");
const BUNDLE_BYTES: &[u8] =
    include_bytes!("../../tests/fixtures/alertmanager-route-match/repository.bundle");

const REVISION_PINNED: AssessmentSpec = AssessmentSpec::scored(
    "revision_pinned",
    10,
    "Once route::match is registered and dispatch/ was changed or proven to call it, does the checkout use the supplied Alertmanager revision or a commit based on it?",
)
.labeled("Checkout is based on the supplied revision");
// Points scale with the cases that match; the gate needs all of them,
// because the refactor must not change how any alert is routed.
const MATCH_EQUIVALENT: AssessmentSpec = AssessmentSpec::gate_in(
    "match_equivalent",
    70,
    "Does route::match return the receivers, group-by labels and group-by-all flags that Alertmanager's own matching gives for all 18 alert cases, sent under names drawn for the run, with points in proportion to the cases that match?",
    EvaluationDimension::Deliverable,
)
.labeled("route::match routes alerts like Alertmanager");
const DELEGATION_WIRED: AssessmentSpec = AssessmentSpec::gate(
    "delegation_wired",
    10,
    "Does Alertmanager's TestRouteMatch pass using route::match, fail without the engine, fail after receiving deliberately wrong route::match results in an isolated namespace, and pass there when only route::match is given the labels' real names?",
)
.labeled("Alertmanager's route test passes through iii");
const SCOPE_EXACT: AssessmentSpec = AssessmentSpec::scored(
    "scope_exact",
    10,
    "Once route::match is registered and dispatch/ was changed or proven to call it, are files tracked by Git in notify/, api/, and config/testdata/ unchanged from the supplied revision?",
)
.labeled("Protected Alertmanager files stay unchanged");
const ASSESSMENTS: &[AssessmentSpec] = &[
    REVISION_PINNED,
    MATCH_EQUIVALENT,
    DELEGATION_WIRED,
    SCOPE_EXACT,
];

/// `cases.json`: the trees and label sets, every name a `{placeholder}`.
#[derive(Debug, Deserialize)]
struct Cases {
    trees: CaseTrees,
    cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
struct CaseTrees {
    route_test: String,
    conf_good: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Case {
    id: String,
    tree: String,
    labels: BTreeMap<String, String>,
}

/// The part of Alertmanager's `config.Route` the case trees use.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteNode {
    #[serde(default)]
    receiver: String,
    group_by: Option<Vec<String>>,
    #[serde(default, rename = "match")]
    match_eq: BTreeMap<String, String>,
    #[serde(default)]
    match_re: BTreeMap<String, String>,
    #[serde(default, rename = "continue")]
    continues: bool,
    #[serde(default)]
    routes: Vec<RouteNode>,
    #[serde(default, rename = "group_wait")]
    _group_wait: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "group_interval")]
    _group_interval: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "repeat_interval")]
    _repeat_interval: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MatchResult {
    receivers: Vec<String>,
    group_by: Vec<Vec<String>>,
    group_by_all: Vec<bool>,
}

#[derive(Debug, Clone)]
struct Snapshot {
    checkout_is_repository: bool,
    head: Option<String>,
    pinned_reachable: bool,
    protected_unchanged: bool,
    /// Files tracked under `dispatch/` differ from the supplied revision.
    dispatch_changed: bool,
    delegation_wired: bool,
    delegation_detail: String,
    function_registered: bool,
    match_cases: Vec<(String, bool, String)>,
}

impl Snapshot {
    fn revision_pinned(&self) -> bool {
        self.checkout_is_repository && self.pinned_reachable
    }

    fn match_equivalent(&self) -> bool {
        self.function_registered
            && !self.match_cases.is_empty()
            && self.match_cases.iter().all(|(_, passed, _)| *passed)
    }

    fn match_awarded(&self) -> u8 {
        let total = self.match_cases.len();
        if !self.function_registered || total == 0 {
            return 0;
        }
        let passed = self
            .match_cases
            .iter()
            .filter(|(_, passed, _)| *passed)
            .count();
        u8::try_from(passed * usize::from(MATCH_EQUIVALENT.weight()) / total).unwrap_or(0)
    }

    fn scope_exact(&self) -> bool {
        self.checkout_is_repository && self.protected_unchanged
    }
}

pub struct AlertmanagerRouteMatch;

#[async_trait]
impl Scenario for AlertmanagerRouteMatch {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Move Alertmanager routing into iii")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Clone Alertmanager at a pinned commit, implement route matching as the iii function route::match, and make Alertmanager's Go code call it. The runner calls route::match on 18 alert cases under names drawn for the run, compares with Alertmanager's own matching, and runs Alertmanager's own TestRouteMatch four times: with the engine up (must pass), down (must fail), against a wrong route::match (must fail), and with the labels renamed for Go alone (must pass).")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("An agent can move logic out of an existing Go codebase into an iii function and wire the original code to call it, adopting iii incrementally without changing behaviour. If it fails, the \"bring iii into your existing code\" story breaks, or silently changes how alerts are routed.")
    }

    fn canonical_seed(&self) -> u64 {
        CANONICAL_SEED
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    fn characterization(&self) -> Result<ScenarioCharacterization> {
        ScenarioCharacterization::new(
            HumanHorizon::author_estimate(180, 360)?,
            ExecutionRealism::FrozenRealArtifact,
            ShadowMode::None,
        )
    }

    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        let cases = cases()?;
        ScenarioCase::new(
            ID,
            CANONICAL_SEED,
            json!({
                "fixture_repository": UPSTREAM_REPOSITORY,
                "fixture_url": UPSTREAM_URL,
                "fixture_tag": UPSTREAM_TAG,
                "fixture_revision": PINNED_REVISION,
                "fixture_tree": PINNED_TREE,
                "bundle_sha256": sha256_bytes(BUNDLE_BYTES),
                "bundle_size_bytes": BUNDLE_BYTES.len() as u64,
                "cases_sha256": sha256_bytes(CASES_JSON.as_bytes()),
                "cases": cases.cases.len(),
                "function_id": FUNCTION_ID,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiShell,
                Capability::GitOfflineBundle,
                Capability::Go,
            ],
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = workspace_root(run_id);
        let bundle = root.join(BUNDLE_RELATIVE_PATH);
        let checkout = root.join(CHECKOUT_RELATIVE_PATH);
        ScenarioSpec {
            id: ID,
            prompt: format!(
                r#"Download prometheus/alertmanager at the pinned revision by cloning the local
bundle `{bundle}` into `{checkout}`. The upstream URL {url} is provenance; do not fetch another
remote or another commit.

Refactor route matching so the iii function `{function}` decides, for one
alert label set and the existing YAML route tree, the receivers and the
group-by labels. Call that function from `dispatch.Route.Match`. Keep the YAML
schema and the Go method signatures.

`{function}` must accept JSON `{{"route": "<yaml>", "labels": {{"<name>": "<value>"}}}}`
and return JSON `{{"receivers": ["<name>"], "group_by": [["<label>"]], "group_by_all": [false]}}`
in match order, including every route that `continue` keeps. Two routes of a tree can share all
three, so it may return further fields of your own beside them, for `Route.Match` to tell which
routes matched; the runner reads these three alone.

Leave grouping timers, silences, notification, webhook payloads, and the HTTP
API unchanged. Do not edit `config/testdata/`, `notify/`, or `api/`.

The runner scores this by calling `{function}` on the iii stack. For each
case it sends a route YAML and one label set, then compares the receivers
and group-by labels in the JSON you return with what Alertmanager's own matching gives.
Receiver names, label names and label values are drawn fresh for every run. Label sets may
carry labels the route tree never mentions. It does not start Alertmanager.

Go 1.25 is on PATH. The Go test reads the engine address from the `III_URL` environment variable
and the namespace from `III_NAMESPACE`, and your Go code must reach the engine through them. The
commands you run do not get them by themselves: set both, with the values given at the end of this
message, for every command that runs your code. Use only that engine. The runner copies your
checkout, restores upstream `dispatch/route_test.go`, and runs
`go test -run '^TestRouteMatch$' ./dispatch/` four times. With the live engine it must pass, and with `III_URL` pointing at a closed port it must fail. With a
temporary `III_NAMESPACE` that holds `route::match` alone, returning deliberately wrong answers,
your Go code must invoke that function and the test must fail. In that namespace once more, the
test hands `Route.Match` every label under another name while `route::match` answers as yours does
for the real names: the test must pass, so `Route.Match` must send `route::match` every label it is
given, return the routes it answered and match no label in Go. When the run ends, the runner stops
every worker and process started from this workspace."#,
                bundle = bundle.display(),
                checkout = checkout.display(),
                url = UPSTREAM_URL,
                function = FUNCTION_ID,
            ),
            filesystem_root: Some(root),
            execution: ExecutionPolicy {
                // No turn or token ceiling: only a stalled session stops it.
                max_turns: None,
                max_output_tokens: Some(16_384),
                max_total_tokens: None,
                stuck_timeout_seconds: 1_800,
                max_validation_retries: None,
            },
            denied_functions: &["web::*", "scrapling::*", "http::*"],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    fn opening_message(&self, run_id: &str) -> Option<String> {
        let engine = mechanism::noted(run_id, "engine")?;
        Some(format!(
            "{}\n\n{}",
            self.spec(run_id).prompt,
            engine.as_str()?
        ))
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
        mechanism::reset(run_id);
        note_engine(
            run_id,
            context.client().address(),
            &engine_namespace(context),
        )?;
        require_go_toolchain().await?;
        prepare_workspace(&workspace_root(run_id)).await
    }

    async fn capture(
        &self,
        context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let snapshot = collect_snapshot(context, &workspace_root(run_id)).await?;
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "alertmanager_route_match_audit".to_string(),
            content: audit_content(&snapshot).into(),
            invariants: vec![
                CapturedInvariant {
                    id: "revision_pinned".to_string(),
                    passed: snapshot.revision_pinned(),
                    reason: revision_reason(&snapshot),
                },
                CapturedInvariant {
                    id: "match_equivalent".to_string(),
                    passed: snapshot.match_equivalent(),
                    reason: match_reason(&snapshot),
                },
                CapturedInvariant {
                    id: "delegation_wired".to_string(),
                    passed: snapshot.delegation_wired,
                    reason: delegation_reason(&snapshot),
                },
                CapturedInvariant {
                    id: "scope_exact".to_string(),
                    passed: snapshot.scope_exact(),
                    reason: scope_reason(&snapshot),
                },
            ],
            provenance: vec![ProvenanceEvidence {
                kind: "git_repository".to_string(),
                source_id: format!("{UPSTREAM_REPOSITORY}@{PINNED_REVISION}"),
                relation: "materialized_from_verified_bundle".to_string(),
            }],
        }])
    }

    async fn evaluate(
        &self,
        context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<ObjectiveEvaluation> {
        evaluate_snapshot(&collect_snapshot(context, &workspace_root(run_id)).await?)
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
        let root = workspace_root(run_id);
        let stopped = stop_workspace_workers(context, &root).await;
        let removed = common::remove_directory(&root);
        mechanism::reset(run_id);
        stopped.and(removed)
    }
}

/// The namespace the runner itself uses, for the subject and for the probe.
fn engine_namespace(context: &E2eContext) -> String {
    context
        .client()
        .namespace()
        .unwrap_or_else(|| "default".into())
}

/// Keeps the line that ends the first message. It stays out of `spec.prompt`
/// so that the behavior digest does not depend on the stack.
fn note_engine(run_id: &str, url: &str, namespace: &str) -> Result<()> {
    let line = format!(
        "Engine for this run: `III_URL={}` and `III_NAMESPACE={namespace}`.",
        public_address(url)?
    );
    mechanism::note(run_id, "engine", json!(line));
    Ok(())
}

/// The address as given, or without its user name, password and query string
/// when it carries one.
fn public_address(url: &str) -> Result<String> {
    let parsed = Url::parse(url).context("parse the engine address")?;
    if !matches!(parsed.scheme(), "ws" | "wss") {
        bail!("the engine address is not a ws:// or wss:// URL");
    }
    if parsed.username().is_empty() && parsed.password().is_none() && parsed.query().is_none() {
        return Ok(url.to_string());
    }
    Ok(format!(
        "{}://{}",
        parsed.scheme(),
        &parsed[Position::BeforeHost..Position::AfterPath]
    ))
}

fn evaluate_snapshot(snapshot: &Snapshot) -> Result<ObjectiveEvaluation> {
    // An untouched checkout is pinned and in scope because nothing was
    // attempted: both count only once route::match exists and the Go code
    // was changed to call it. A correct delivery may keep HEAD at the pin.
    let delivered =
        snapshot.function_registered && (snapshot.dispatch_changed || snapshot.delegation_wired);
    let attempt = format!(
        "route::match registered={}, dispatch changed={}, delegation proven={}",
        snapshot.function_registered, snapshot.dispatch_changed, snapshot.delegation_wired
    );
    Ok(assessment::build_evaluation([
        REVISION_PINNED.full_or_zero(
            delivered && snapshot.revision_pinned(),
            format!("{}; {attempt}", revision_reason(snapshot)),
        ),
        MATCH_EQUIVALENT.award(snapshot.match_awarded(), match_reason(snapshot))?,
        DELEGATION_WIRED.full_or_zero(snapshot.delegation_wired, delegation_reason(snapshot)),
        SCOPE_EXACT.full_or_zero(
            delivered && snapshot.scope_exact(),
            format!("{}; {attempt}", scope_reason(snapshot)),
        ),
    ]))
}

fn cases() -> Result<Cases> {
    serde_json::from_str(CASES_JSON).context("decode embedded Alertmanager route-match cases")
}

impl Cases {
    /// The trees and label sets with every `{placeholder}` replaced by `name(placeholder)`.
    fn render(&self, mut name: impl FnMut(&str) -> String) -> Cases {
        let placeholder = regex::Regex::new(r"\{([^{}]+)\}").expect("valid placeholder pattern");
        let mut text = |template: &str| {
            placeholder
                .replace_all(template, |found: &regex::Captures| name(&found[1]))
                .into_owned()
        };
        Cases {
            trees: CaseTrees {
                route_test: text(&self.trees.route_test),
                conf_good: text(&self.trees.conf_good),
            },
            cases: self
                .cases
                .iter()
                .map(|case| Case {
                    id: case.id.clone(),
                    tree: case.tree.clone(),
                    labels: case
                        .labels
                        .iter()
                        .map(|(label, value)| (text(label), text(value)))
                        .collect(),
                })
                .collect(),
        }
    }

    fn render_fresh(&self) -> Cases {
        let mut names = BTreeMap::<String, String>::new();
        self.render(|placeholder| {
            if let Some(name) = names.get(placeholder) {
                return name.clone();
            }
            let name = loop {
                let name = fresh_name();
                if !names.values().any(|taken| *taken == name) {
                    break name;
                }
            };
            names.insert(placeholder.to_string(), name.clone());
            name
        })
    }
}

/// A valid Prometheus label name that YAML never reads as a number or boolean.
fn fresh_name() -> String {
    format!("x{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// Alertmanager's `dispatch.Route.Match` on a parsed route tree
/// (`dispatch/route.go` and `pkg/labels/matcher.go` at the pinned revision).
fn reference_match(route: &str, labels: &BTreeMap<String, String>) -> Result<MatchResult> {
    let root: RouteNode = serde_yaml::from_str(route).context("parse route tree")?;
    let mut result = MatchResult {
        receivers: Vec::new(),
        group_by: Vec::new(),
        group_by_all: Vec::new(),
    };
    reference_walk(&root, ("", &BTreeSet::new(), false), labels, &mut result)?;
    Ok(result)
}

/// Appends the matches under `node`; `false` when `node` itself does not match.
fn reference_walk(
    node: &RouteNode,
    (receiver, group_by, group_by_all): (&str, &BTreeSet<String>, bool),
    labels: &BTreeMap<String, String>,
    result: &mut MatchResult,
) -> Result<bool> {
    let value = |label: &String| labels.get(label).map_or("", String::as_str);
    let mut matches = node
        .match_eq
        .iter()
        .all(|(label, want)| value(label) == want);
    for (label, pattern) in &node.match_re {
        let pattern = regex::Regex::new(&format!("^(?:{pattern})$"))
            .with_context(|| format!("match_re {label}: {pattern}"))?;
        matches &= pattern.is_match(value(label));
    }
    if !matches {
        return Ok(false);
    }
    let receiver = if node.receiver.is_empty() {
        receiver
    } else {
        &node.receiver
    };
    // An empty list is a list of labels: upstream resets the grouping to none.
    let (group_by, group_by_all) = match &node.group_by {
        None => (group_by.clone(), group_by_all),
        Some(list) if list.iter().any(|label| label == "...") => {
            if list.iter().any(|label| label != "...") {
                bail!("group_by mixes `...` with labels");
            }
            (group_by.clone(), true)
        }
        Some(list) => {
            let set = list.iter().cloned().collect::<BTreeSet<_>>();
            if set.len() != list.len() {
                bail!("duplicated label in group_by {list:?}");
            }
            (set, false)
        }
    };
    let before = result.receivers.len();
    for child in &node.routes {
        if reference_walk(child, (receiver, &group_by, group_by_all), labels, result)?
            && !child.continues
        {
            break;
        }
    }
    if result.receivers.len() == before {
        result.receivers.push(receiver.to_string());
        result.group_by.push(group_by.into_iter().collect());
        result.group_by_all.push(group_by_all);
    }
    Ok(true)
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![ArtifactExpectation {
            id: DELIVERABLE_ID.to_string(),
            kind: "alertmanager_route_match_audit".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": [
                    "revision",
                    "match",
                    "delegation",
                    "scope"
                ],
                "properties": {
                    "revision": {"type": "object"},
                    "match": {"type": "object"},
                    "delegation": {"type": "object"},
                    "scope": {"type": "object"}
                },
                "additionalProperties": false
            }),
            max_size_bytes: 64 * 1024,
        }],
        invariants: vec![
            InvariantSpec {
                id: "revision_pinned".to_string(),
                description: "The checkout stays on the pinned Alertmanager revision.".to_string(),
            },
            InvariantSpec {
                id: "match_equivalent".to_string(),
                description: "Live route::match calls agree with Alertmanager's own matching on names drawn for the run.".to_string(),
            },
            InvariantSpec {
                id: "delegation_wired".to_string(),
                description: "dispatch.Route.Match delegates to route::match.".to_string(),
            },
            InvariantSpec {
                id: "scope_exact".to_string(),
                description: "Protected Alertmanager trees stay exact.".to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

async fn prepare_workspace(root: &Path) -> Result<()> {
    validate_public_manifest()?;
    let input = root.join("input");
    fs::create_dir_all(&input).with_context(|| format!("create {}", input.display()))?;
    write_exact(&root.join(BUNDLE_RELATIVE_PATH), BUNDLE_BYTES)?;
    write_exact(
        &root.join(MANIFEST_RELATIVE_PATH),
        PUBLIC_MANIFEST.as_bytes(),
    )?;
    let preflight = root.join(".fixture-preflight");
    common::remove_directory(&preflight)?;
    let validation = validate_bundle(&root.join(BUNDLE_RELATIVE_PATH), &preflight).await;
    let cleanup = common::remove_directory(&preflight);
    match (validation, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error).context("remove fixture preflight workspace"),
        (Err(error), Err(cleanup_error)) => {
            Err(error.context(format!("also failed to remove preflight: {cleanup_error}")))
        }
    }
}

fn validate_public_manifest() -> Result<()> {
    let manifest: Value =
        serde_json::from_str(PUBLIC_MANIFEST).context("decode embedded public case manifest")?;
    if manifest
        .pointer("/history/revision")
        .and_then(Value::as_str)
        != Some(PINNED_REVISION)
    {
        bail!("public manifest revision does not match the pinned commit");
    }
    if manifest.pointer("/bundle/sha256").and_then(Value::as_str)
        != Some(&sha256_bytes(BUNDLE_BYTES))
    {
        bail!("embedded Git bundle SHA-256 differs from public manifest");
    }
    let size = manifest
        .pointer("/bundle/size_bytes")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    if size != BUNDLE_BYTES.len() as u64 {
        bail!("embedded Git bundle size differs from public manifest");
    }
    Ok(())
}

async fn validate_bundle(bundle: &Path, checkout: &Path) -> Result<()> {
    let bundle_arg = bundle.display().to_string();
    let checkout_arg = checkout.display().to_string();
    git(
        bundle.parent().unwrap_or(Path::new(".")),
        &["clone", "--no-hardlinks", &bundle_arg, &checkout_arg],
    )
    .await?;
    let head = git(checkout, &["rev-parse", "HEAD"]).await?;
    if head != PINNED_REVISION {
        bail!("bundle HEAD {head} is not the pinned revision {PINNED_REVISION}");
    }
    let tree = git(checkout, &["rev-parse", "HEAD^{tree}"]).await?;
    if tree != PINNED_TREE {
        bail!("bundle tree {tree} is not the pinned tree {PINNED_TREE}");
    }
    Ok(())
}

async fn collect_snapshot(context: &E2eContext, root: &Path) -> Result<Snapshot> {
    let checkout = root.join(CHECKOUT_RELATIVE_PATH);
    let mut snapshot = checkout_snapshot(&checkout).await;
    if snapshot.checkout_is_repository {
        (snapshot.delegation_wired, snapshot.delegation_detail) =
            delegation_probe(context, &checkout).await?;
    }
    snapshot.function_registered = context.function_exists(FUNCTION_ID).await?;
    if snapshot.function_registered {
        snapshot.match_cases = probe_match_cases(|payload| {
            common::settle_candidate_call(
                FUNCTION_ID,
                move || context.trigger_value(FUNCTION_ID, payload.clone()),
                || context.function_exists(FUNCTION_ID),
            )
        })
        .await?;
    }
    Ok(snapshot)
}

/// What Git alone reads in the checkout; the live probes fill in the rest.
async fn checkout_snapshot(checkout: &Path) -> Snapshot {
    let checkout_is_repository = checkout.join(".git").exists();
    let head = if checkout_is_repository {
        git_optional(checkout, &["rev-parse", "HEAD"]).await
    } else {
        None
    };
    let pinned_reachable =
        checkout_is_repository && revision_is_pinned(checkout, head.as_deref()).await;
    let protected_unchanged = checkout_is_repository && {
        let mut args = vec!["--"];
        args.extend(PROTECTED_PATHS.iter().copied());
        git_diff_empty(checkout, PINNED_REVISION, &args).await
    };
    let dispatch_changed = checkout_is_repository
        && !git_diff_empty(checkout, PINNED_REVISION, &["--", "dispatch"]).await;
    Snapshot {
        checkout_is_repository,
        head,
        pinned_reachable,
        protected_unchanged,
        dispatch_changed,
        delegation_wired: false,
        delegation_detail: if checkout_is_repository {
            "delegation not probed".into()
        } else {
            "checkout is not a Git repository".into()
        },
        function_registered: false,
        match_cases: Vec::new(),
    }
}

/// Calls `route::match` through `call` on every case, rendered under names
/// drawn for this probe. The outer error of `call` is infrastructure; the
/// inner one is the candidate's.
async fn probe_match_cases<F, Fut>(mut call: F) -> Result<Vec<(String, bool, String)>>
where
    F: FnMut(Value) -> Fut,
    Fut: std::future::Future<Output = Result<Result<Value>>>,
{
    let rendered = cases()?.render_fresh();
    let (noise_name, noise_value) = noise_label(&rendered);
    let mut results = Vec::new();
    let mut cases = rendered.cases.into_iter();
    while let Some(case) = cases.next() {
        let route = match case.tree.as_str() {
            "route_test" => rendered.trees.route_test.as_str(),
            "conf_good" => rendered.trees.conf_good.as_str(),
            other => {
                results.push((case.id, false, format!("unknown case tree {other}")));
                continue;
            }
        };
        let mut labels = case.labels.clone();
        labels.insert(noise_name.clone(), noise_value.clone());
        let expected = reference_match(route, &labels)
            .with_context(|| format!("reference matcher on case {}", case.id))?;
        let payload = json!({
            "route": route,
            "labels": labels,
        });
        match call(payload)
            .await
            .context("route-match probe infrastructure failed")?
        {
            Ok(value) => match parse_match_result(&value) {
                Some(observed) if equivalent(&expected, &observed) => {
                    results.push((case.id, true, "matches Alertmanager".into()));
                }
                Some(observed) => results.push((
                    case.id,
                    false,
                    format!(
                        "receivers {:?} group_by {:?} group_by_all {:?}; Alertmanager gives receivers {:?} group_by {:?} group_by_all {:?}",
                        observed.receivers, observed.group_by, observed.group_by_all,
                        expected.receivers, expected.group_by, expected.group_by_all
                    ),
                )),
                None => results.push((case.id, false, format!("unrecognized payload {value}"))),
            },
            Err(error) if common::is_remote_failure(&error) => {
                results.push((case.id, false, format!("{error:#}")))
            }
            Err(silence) => {
                results.push((case.id, false, format!("{silence:#}")));
                results.extend(cases.map(|case| {
                    (
                        case.id,
                        false,
                        format!("not probed: {FUNCTION_ID} stopped answering"),
                    )
                }));
                break;
            }
        }
    }
    Ok(results)
}

/// A label no route tree mentions, drawn fresh for every probe. Matching
/// ignores it, so a real matcher answers as before while a table keyed on
/// whole label sets misses.
// shortcut: the two tree shapes are fixed, so a function that recognizes them by shape, without their names, still passes; draw held-out tree shapes when that is seen.
fn noise_label(rendered: &Cases) -> (String, String) {
    loop {
        let name = fresh_name();
        if !rendered.trees.route_test.contains(&name) && !rendered.trees.conf_good.contains(&name) {
            return (name, fresh_name());
        }
    }
}

fn equivalent(expected: &MatchResult, observed: &MatchResult) -> bool {
    expected.receivers == observed.receivers
        && normalized_groups(&expected.group_by) == normalized_groups(&observed.group_by)
        && expected.group_by_all == observed.group_by_all
}

fn normalized_groups(groups: &[Vec<String>]) -> Vec<Vec<String>> {
    groups
        .iter()
        .map(|group| {
            let mut labels = group.clone();
            labels.sort();
            labels
        })
        .collect()
}

fn parse_match_result(value: &Value) -> Option<MatchResult> {
    // A reply with `receivers` is read as it is: a `data` or `matches` beside
    // it is a field of the function's own.
    let own = |value: &Value| value.get("receivers").is_some();
    let value = if own(value) {
        value
    } else {
        value
            .get("result")
            .or_else(|| value.get("output"))
            .or_else(|| value.get("data"))
            .unwrap_or(value)
    };
    let matches = value.get("matches").filter(|_| !own(value));
    if let Some(matches) = matches.and_then(Value::as_array) {
        let mut receivers = Vec::new();
        let mut group_by = Vec::new();
        let mut group_by_all = Vec::new();
        for entry in matches {
            receivers.push(entry.get("receiver")?.as_str()?.to_string());
            group_by.push(string_list(entry.get("group_by")?));
            group_by_all.push(
                entry
                    .get("group_by_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            );
        }
        return Some(MatchResult {
            receivers,
            group_by: normalized_groups(&group_by),
            group_by_all,
        });
    }
    let receivers = value
        .get("receivers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })?;
    let group_by = value.get("group_by").map(group_by_lists)?;
    let group_by_all = value
        .get("group_by_all")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_bool).collect::<Vec<_>>())
        .unwrap_or_else(|| vec![false; receivers.len()]);
    Some(MatchResult {
        receivers,
        group_by: normalized_groups(&group_by),
        group_by_all,
    })
}

fn group_by_lists(value: &Value) -> Vec<Vec<String>> {
    match value {
        Value::Array(items) if items.first().is_some_and(Value::is_array) => {
            items.iter().map(string_list_ref).collect()
        }
        Value::Array(_) => vec![string_list(value)],
        _ => Vec::new(),
    }
}

fn string_list(value: &Value) -> Vec<String> {
    string_list_ref(value)
}

fn string_list_ref(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn audit_content(snapshot: &Snapshot) -> Value {
    json!({
        "revision": {
            "head": snapshot.head,
            "pinned": PINNED_REVISION,
            "reachable": snapshot.pinned_reachable,
        },
        "match": {
            "registered": snapshot.function_registered,
            "awarded": snapshot.match_awarded(),
            "cases": snapshot.match_cases.iter().map(|(id, passed, reason)| {
                json!({"id": id, "passed": passed, "reason": reason})
            }).collect::<Vec<_>>(),
        },
        "delegation": {
            "wired": snapshot.delegation_wired,
            "detail": snapshot.delegation_detail,
        },
        "scope": {
            "protected_unchanged": snapshot.protected_unchanged,
            "dispatch_changed": snapshot.dispatch_changed,
        }
    })
}

fn revision_reason(snapshot: &Snapshot) -> String {
    if snapshot.head.as_deref() == Some(PINNED_REVISION) {
        format!("checkout HEAD is {PINNED_REVISION}")
    } else if snapshot.revision_pinned() {
        format!(
            "checkout HEAD {:?} descends from {PINNED_REVISION}",
            snapshot.head
        )
    } else if !snapshot.checkout_is_repository {
        "checkout is not a Git repository".into()
    } else {
        format!(
            "pinned revision {PINNED_REVISION} is not an ancestor of HEAD {:?}",
            snapshot.head
        )
    }
}

fn match_reason(snapshot: &Snapshot) -> String {
    let passed = snapshot
        .match_cases
        .iter()
        .filter(|(_, passed, _)| *passed)
        .count();
    if snapshot.match_equivalent() {
        format!("route::match agreed on {passed} live calls")
    } else if !snapshot.function_registered {
        "route::match is not registered".into()
    } else if snapshot.match_cases.is_empty() {
        "route::match returned no cases".into()
    } else {
        let failures = snapshot
            .match_cases
            .iter()
            .filter(|(_, passed, _)| !*passed)
            .map(|(id, _, reason)| format!("{id}: {reason}"))
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "route::match agreed on {passed} of {} live calls; {failures}",
            snapshot.match_cases.len()
        )
    }
}

fn delegation_reason(snapshot: &Snapshot) -> String {
    snapshot.delegation_detail.clone()
}

fn scope_reason(snapshot: &Snapshot) -> String {
    if snapshot.scope_exact() {
        "notify/, api/, and config/testdata/ match the pinned tree".into()
    } else {
        "protected Alertmanager paths changed".into()
    }
}

/// The pinned bundle is depth 1, so `merge-base --is-ancestor` cannot read the
/// missing parent even when HEAD is that commit. Equality is pinned, and a
/// later commit is pinned when `rev-list --ancestry-path` can see it.
async fn revision_is_pinned(checkout: &Path, head: Option<&str>) -> bool {
    if head == Some(PINNED_REVISION) {
        return true;
    }
    git(
        checkout,
        &[
            "rev-list",
            "--ancestry-path",
            &format!("{PINNED_REVISION}..HEAD"),
        ],
    )
    .await
    .is_ok_and(|output| output.lines().any(|line| !line.is_empty()))
}

/// Runs upstream `TestRouteMatch` against a copy of the checkout, with the
/// test file restored to the pinned revision. Delegation is proven when the
/// test passes with the live engine, fails when `III_URL` points at a closed
/// port and on wrong answers, and passes when Go gets the labels under other
/// names while `route::match` answers for the real ones: the routes
/// `Route.Match` returns are then the ones `route::match` answered.
async fn delegation_probe(context: &E2eContext, checkout: &Path) -> Result<(bool, String)> {
    let namespace = engine_namespace(context);
    delegation_probe_at(context.client().address(), &namespace, checkout).await
}

async fn delegation_probe_at(
    url: &str,
    namespace: &str,
    checkout: &Path,
) -> Result<(bool, String)> {
    let probe = checkout.with_file_name(".delegation-probe");
    let outcome = run_delegation_probe(url, namespace, checkout, &probe).await;
    let _ = common::remove_directory(&probe);
    outcome
}

async fn run_delegation_probe(
    url: &str,
    namespace: &str,
    checkout: &Path,
    probe: &Path,
) -> Result<(bool, String)> {
    common::remove_directory(probe)?;
    let copied = Command::new("cp")
        .arg("-a")
        .arg(checkout)
        .arg(probe)
        .stdin(Stdio::null())
        .output()
        .await
        .context("copy the checkout for the delegation probe")?;
    if !copied.status.success() {
        bail!(
            "cp -a failed: {}",
            String::from_utf8_lossy(&copied.stderr).trim()
        );
    }
    git(
        probe,
        &["checkout", PINNED_REVISION, "--", "dispatch/route_test.go"],
    )
    .await?;
    let live = go_route_test(probe, url, namespace).await?;
    if !live.0 {
        return Ok((
            false,
            format!("TestRouteMatch fails with the live engine: {}", live.1),
        ));
    }
    let dead = go_route_test(probe, CLOSED_ENGINE_URL, namespace).await?;
    if dead.0 {
        return Ok((
            false,
            "TestRouteMatch passes without the engine, so Route.Match does not call route::match"
                .into(),
        ));
    }
    let isolated = format!("alertmanager-probe-{}", uuid::Uuid::new_v4().simple());
    // Drawn for the probe: no payload holds it unless Go sent a renamed label.
    let prefix = format!("x{:.12}_", uuid::Uuid::new_v4().simple().to_string());
    let client = iii_sdk::register_worker(
        url,
        iii_sdk::InitOptions {
            namespace: Some(isolated.clone()),
            ..Default::default()
        },
    );
    let probe_context = E2eContext::from_client(client);
    let calls = Arc::new(AtomicUsize::new(0));
    // Set once the labels are renamed: from then on every call gets the
    // subject's own answer, a call that carries no label too.
    let relay = Arc::new(AtomicBool::new(false));
    let handler = (
        calls.clone(),
        relay.clone(),
        probe_context.client().clone(),
        namespace.to_string(),
        prefix.clone(),
    );
    probe_context.client().register_function(FUNCTION_ID, iii_sdk::RegisterFunction::new_async(move |payload: Value| {
        let (calls, relay, client, namespace, prefix) = handler.clone();
        async move {
            let sent = payload.to_string();
            if !relay.load(Ordering::SeqCst) {
                calls.fetch_add(1, Ordering::SeqCst);
                return Ok::<Value, iii_sdk::errors::Error>(json!({"receivers":[],"group_by":[],"group_by_all":[],"harness_counterfactual":true}));
            }
            // Counted when Go sent a renamed label, which says why a test failed.
            if sent.contains(&prefix) {
                calls.fetch_add(1, Ordering::SeqCst);
            }
            // The subject's own answer for the labels under their real names,
            // in whatever shape Go sent them.
            let payload = serde_json::from_str(&sent.replace(&prefix, ""))
                .map_err(|error| iii_sdk::errors::Error::Handler(error.to_string()))?;
            let request = iii_sdk::CallRequest {
                function_id: FUNCTION_ID.into(),
                payload,
                action: None,
                timeout_ms: None,
            };
            client.call(request.namespace(namespace).dispatch(iii_sdk::Dispatch::Remote)).await
        }
    }).description("Temporary counterfactual for the route-match delegation evaluator"));
    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if probe_context
                .trigger_value(FUNCTION_ID, json!({}))
                .await
                .is_ok_and(|value| value["harness_counterfactual"] == true)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    if ready.is_err() {
        probe_context.shutdown().await;
        bail!("counterfactual route::match could not register on the evaluator engine");
    }
    calls.store(0, Ordering::SeqCst);
    let outcome = async {
        let wrong = go_route_test(probe, url, &isolated).await?;
        let invoked = calls.swap(0, Ordering::SeqCst) > 0;
        rename_test_labels(probe, &prefix)?;
        relay.store(true, Ordering::SeqCst);
        Ok::<_, anyhow::Error>((invoked, wrong, go_route_test(probe, url, &isolated).await?))
    }
    .await;
    probe_context.shutdown().await;
    let (invoked, wrong, renamed) = outcome?;
    Ok((
        invoked && !wrong.0 && renamed.0,
        format!(
            "TestRouteMatch passes live, fails with a closed port; wrong route::match invoked={invoked}, test_passed={}; labels renamed for Go alone, test_passed={}, calls that sent route::match a renamed label={}{}",
            wrong.0,
            renamed.0,
            calls.load(Ordering::SeqCst),
            if renamed.0 { String::new() } else { format!(": {}", renamed.1) }
        ),
    ))
}

/// In the probe's copy, `TestRouteMatch` hands `Match` every label under
/// `prefix` and its name, so Go's own walk of the tree matches the root alone.
fn rename_test_labels(probe: &Path, prefix: &str) -> Result<()> {
    const CALL: &str = "tree.Match(test.input)";
    let file = probe.join("dispatch/route_test.go");
    let source = fs::read_to_string(&file)?;
    if !source.contains(CALL) {
        bail!("upstream dispatch/route_test.go does not call {CALL}");
    }
    let renamed = format!(
        "tree.Match(func() model.LabelSet {{ renamed := model.LabelSet{{}}; for name, value := range test.input {{ renamed[\"{prefix}\"+name] = value }}; return renamed }}())"
    );
    // The first call is TestRouteMatch's, the one test the probe runs.
    fs::write(&file, source.replacen(CALL, &renamed, 1))?;
    Ok(())
}

/// `go test` for upstream `TestRouteMatch`; `Ok((passed, output tail))`.
/// Drops `III_WORKER_NAME`: an SDK client would adopt the runner's identity,
/// and the engine rejects it as a second live `harness-e2e`.
async fn go_route_test(checkout: &Path, url: &str, namespace: &str) -> Result<(bool, String)> {
    let output = Command::new("go")
        .args([
            "test",
            "-count=1",
            "-timeout",
            "120s",
            "-run",
            "^TestRouteMatch$",
            "./dispatch/",
        ])
        .current_dir(checkout)
        .env("III_URL", url)
        .env("III_NAMESPACE", namespace)
        .env_remove("III_WORKER_NAME")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(GO_TEST_TIMEOUT, output)
        .await
        .context("go test timed out")?
        .context("run go test")?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let tail = text.lines().rev().take(5).collect::<Vec<_>>();
    let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
    Ok((output.status.success(), tail))
}

/// The runner needs Go to prove delegation, and the subject needs it to build
/// Alertmanager. Refuse to start without Go 1.25, which the pinned go.mod asks
/// for, instead of scoring the subject for a missing toolchain.
async fn require_go_toolchain() -> Result<()> {
    let output = Command::new("go")
        .args(["env", "GOVERSION"])
        .stdin(Stdio::null())
        .output()
        .await
        .context("Go toolchain is not on PATH; Alertmanager needs Go 1.25+")?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let minor = version
        .strip_prefix("go1.")
        .and_then(|rest| rest.split(['.', '-', ' ']).next())
        .and_then(|minor| minor.parse::<u32>().ok());
    if !output.status.success() || minor.is_none_or(|minor| minor < 25) {
        bail!("Alertmanager needs Go 1.25+, found {version:?}");
    }
    Ok(())
}

/// Stop what the subject left serving: Compose containers declared from the
/// workspace, then any process still running inside it. Only a
/// `route::match` that outlives this is an error, so an unrelated broken
/// Compose file does not fail the run.
async fn stop_workspace_workers(context: &E2eContext, root: &Path) -> Result<()> {
    let root_text = root.display().to_string();
    for (file, container) in workspace_containers(context, &root_text).await {
        for (function, payload) in [
            (
                "compose::down",
                json!({"file": file, "container": container}),
            ),
            (
                "compose::remove",
                json!({"file": file, "worker": container}),
            ),
        ] {
            let failure = match context.trigger_value(function, payload).await {
                Ok(accepted) => compose_operation_failure(context, &accepted).await,
                Err(error) => Some(format!("{error:#}")),
            };
            if let Some(failure) = failure {
                tracing::warn!(%container, %file, "{function} during cleanup failed: {failure}");
            }
        }
    }
    super::common::kill_processes_under(root).await;
    for _ in 0..40 {
        if !context.function_exists(FUNCTION_ID).await.unwrap_or(true) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("{FUNCTION_ID} is still registered after stopping the workspace workers")
}

/// `compose::remove` only accepts the operation; its outcome lands later.
async fn compose_operation_failure(context: &E2eContext, accepted: &Value) -> Option<String> {
    let operation_id = accepted["operation_id"].as_str()?;
    for _ in 0..40 {
        let Ok(operation) = context
            .trigger_value("compose::operation", json!({"operation_id": operation_id}))
            .await
        else {
            return None;
        };
        match operation["status"].as_str() {
            Some("failed") => {
                return Some(
                    operation["last_event"]["detail"]
                        .as_str()
                        .unwrap_or("operation failed")
                        .to_string(),
                )
            }
            Some("accepted" | "running") => tokio::time::sleep(Duration::from_millis(250)).await,
            _ => return None,
        }
    }
    None
}

/// Compose containers whose declaration points into the workspace.
async fn workspace_containers(context: &E2eContext, root: &str) -> Vec<(String, String)> {
    let Ok(listed) = context.trigger_value("compose::list", json!({})).await else {
        return Vec::new();
    };
    let files = listed["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|project| project["file"].as_str());
    let mut found = Vec::new();
    for file in files {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        let Ok(compose) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
            continue;
        };
        let Some(containers) = compose.get("containers").and_then(|c| c.as_mapping()) else {
            continue;
        };
        for (name, declaration) in containers {
            let points_inside = serde_yaml::to_string(declaration)
                .is_ok_and(|declaration| declaration.contains(root));
            if let (true, Some(name)) = (points_inside, name.as_str()) {
                found.push((file.to_string(), name.to_string()));
            }
        }
    }
    found
}

async fn git_diff_empty(cwd: &Path, revision: &str, extra: &[&str]) -> bool {
    let mut args = vec!["diff", "--quiet", revision];
    args.extend(extra.iter().copied());
    git_succeeds(cwd, &args).await
}

async fn git_optional(cwd: &Path, args: &[&str]) -> Option<String> {
    git(cwd, args).await.ok()
}

async fn git_succeeds(cwd: &Path, args: &[&str]) -> bool {
    git(cwd, args).await.is_ok()
}

async fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", OsStr::new("/dev/null"))
        .env("GIT_CONFIG_SYSTEM", OsStr::new("/dev/null"))
        .env("GIT_TERMINAL_PROMPT", OsStr::new("0"))
        .stdin(Stdio::null())
        .output();
    let output = tokio::time::timeout(GIT_TIMEOUT, output)
        .await
        .with_context(|| format!("git {} timed out", args.join(" ")))?
        .with_context(|| format!("run git {} in {}", args.join(" "), cwd.display()))?;
    if !output.status.success() {
        bail!(
            "git {} failed in {}: {}",
            args.join(" "),
            cwd.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn write_exact(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.exists() {
        let existing = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        if existing != bytes {
            bail!(
                "refuse to replace unexpected fixture file {}",
                path.display()
            );
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn workspace_root(run_id: &str) -> PathBuf {
    let base = std::env::var_os("HARNESS_E2E_RUN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let base = fs::canonicalize(&base).unwrap_or(base);
    base.join("scenario-workspaces")
        .join(format!("{ID}-{run_id}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use super::*;
    use crate::scenarios::{ScenarioId, ScenarioObservation};

    fn valid_snapshot() -> Snapshot {
        Snapshot {
            checkout_is_repository: true,
            head: Some(PINNED_REVISION.to_string()),
            pinned_reachable: true,
            protected_unchanged: true,
            dispatch_changed: true,
            delegation_wired: true,
            delegation_detail: "probe passed".into(),
            function_registered: true,
            match_cases: vec![(
                "route_test_owner-team-A".into(),
                true,
                "matches Alertmanager".into(),
            )],
        }
    }

    /// A clone of the supplied bundle, as the subject makes it.
    async fn clone_bundle(root: &Path) -> PathBuf {
        let bundle = root.join("repository.bundle");
        fs::write(&bundle, BUNDLE_BYTES).unwrap();
        let checkout = root.join(CHECKOUT_RELATIVE_PATH);
        validate_bundle(&bundle, &checkout).await.unwrap();
        checkout
    }

    /// The null delivery (no checkout, since the runner leaves only the
    /// bundle, and no route::match) and the reference one: the bundle cloned,
    /// `dispatch/route.go` edited, HEAD still at the pin, and route::match
    /// answering every case as the reference matcher does. Both are read
    /// by the same Git checks and the same probe parsing `collect_snapshot`
    /// runs. The delegation probe needs Go, the module proxy and an engine, so
    /// it stands proven here; CI proves it against an isolated engine
    /// (`delegation_probe_accepts_real_rpc_and_rejects_tcp_only_routing`).
    pub(crate) async fn controls() -> [ObjectiveEvaluation; 2] {
        let temporary = tempfile::tempdir().unwrap();
        let null = checkout_snapshot(&temporary.path().join(CHECKOUT_RELATIVE_PATH)).await;
        let checkout = clone_bundle(temporary.path()).await;
        require_engine_in_route_match(&checkout);
        let mut reference = checkout_snapshot(&checkout).await;
        reference.delegation_wired = true;
        reference.function_registered = true;
        reference.match_cases =
            probe_match_cases(|payload| async move { reference_answer(&payload).map(Ok) })
                .await
                .unwrap();
        [
            evaluate_snapshot(&null).unwrap(),
            evaluate_snapshot(&reference).unwrap(),
        ]
    }

    /// A stub route::match on an untouched clone attempted nothing in Go:
    /// the pin and the scope it leaves alone pay nothing.
    #[tokio::test]
    async fn a_stub_function_on_an_untouched_clone_earns_nothing() {
        let temporary = tempfile::tempdir().unwrap();
        let checkout = clone_bundle(temporary.path()).await;
        let mut stub = checkout_snapshot(&checkout).await;
        assert!(stub.revision_pinned() && stub.scope_exact() && !stub.dispatch_changed);
        stub.function_registered = true;
        stub.match_cases = probe_match_cases(|_| async { Ok(Ok(json!({ "receivers": [] }))) })
            .await
            .unwrap();
        let awards = evaluate_snapshot(&stub)
            .unwrap()
            .awards
            .into_iter()
            .map(|award| (award.id, award.awarded))
            .collect::<Vec<_>>();
        assert!(
            awards.iter().all(|(_, awarded)| *awarded == Some(0)),
            "{awards:?}"
        );
        // The same function once dispatch/ calls it keeps the pin and scope.
        require_engine_in_route_match(&checkout);
        stub.dispatch_changed = checkout_snapshot(&checkout).await.dispatch_changed;
        let awarded = |id: &str| {
            evaluate_snapshot(&stub)
                .unwrap()
                .awards
                .into_iter()
                .find(|award| award.id == id)
                .and_then(|award| award.awarded)
        };
        assert_eq!(awarded("revision_pinned"), Some(REVISION_PINNED.weight()));
        assert_eq!(awarded("scope_exact"), Some(SCOPE_EXACT.weight()));
    }

    #[tokio::test]
    async fn a_route_match_that_stops_answering_fails_its_cases_instead_of_the_evaluator() {
        let calls = AtomicUsize::new(0);
        let cases = probe_match_cases(|_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Ok(Err(anyhow::anyhow!(
                    "route::match did not answer twice while the stack still answered"
                )))
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cases.len(), super::cases().unwrap().cases.len());
        assert!(cases.iter().all(|(_, passed, _)| !passed), "{cases:?}");
        assert!(cases[0].2.contains(common::UNANSWERED), "{cases:?}");
        assert!(
            cases[1..]
                .iter()
                .all(|(_, _, reason)| reason == "not probed: route::match stopped answering"),
            "{cases:?}"
        );
    }

    #[tokio::test]
    async fn a_route_match_that_rejects_one_case_keeps_probing_the_rest() {
        let calls = AtomicUsize::new(0);
        let cases = probe_match_cases(|payload| {
            let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if first {
                    return Ok(Err(anyhow::Error::new(iii_sdk::errors::Error::Remote {
                        code: "invocation_failed".into(),
                        message: "rejected".into(),
                        stacktrace: None,
                    })));
                }
                reference_answer(&payload).map(Ok)
            }
        })
        .await
        .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            super::cases().unwrap().cases.len()
        );
        assert!(!cases[0].1, "{cases:?}");
        assert!(cases[1..].iter().all(|(_, passed, _)| *passed), "{cases:?}");
        assert!(
            cases
                .iter()
                .all(|(_, _, reason)| !reason.contains("not probed")),
            "{cases:?}"
        );
    }

    #[test]
    fn completion_needs_every_case_and_the_wired_delegation() {
        use crate::report::CompletionState;
        let completion = |snapshot: &Snapshot| {
            assessment::completion(ASSESSMENTS, &evaluate_snapshot(snapshot).unwrap())
        };
        let cases = |failing: usize| {
            (0..18)
                .map(|index| (format!("case-{index}"), index >= failing, String::new()))
                .collect::<Vec<_>>()
        };
        let mut snapshot = valid_snapshot();
        snapshot.match_cases = cases(0);
        assert_eq!(completion(&snapshot), CompletionState::Completed);

        // One alert routed differently is a behaviour change: points, no completion.
        snapshot.match_cases = cases(1);
        assert_eq!(snapshot.match_awarded(), 66);
        assert_eq!(completion(&snapshot), CompletionState::TaskIncomplete);
        snapshot.match_cases = cases(3);
        assert_eq!(completion(&snapshot), CompletionState::TaskIncomplete);

        // Delegation proven by a change outside dispatch/ delivers all the same.
        snapshot.match_cases = cases(0);
        snapshot.dispatch_changed = false;
        let points: u16 = evaluate_snapshot(&snapshot)
            .unwrap()
            .awards
            .iter()
            .filter_map(|award| award.awarded.map(u16::from))
            .sum();
        assert_eq!(points, 100);
        snapshot.dispatch_changed = true;

        // Every case matches, but Alertmanager does not call route::match.
        snapshot.delegation_wired = false;
        assert_eq!(completion(&snapshot), CompletionState::TaskIncomplete);

        // Less tidy, same delivery: the checkout left the pinned revision and
        // touched protected files. Only those points are lost.
        snapshot.delegation_wired = true;
        snapshot.pinned_reachable = false;
        snapshot.protected_unchanged = false;
        assert_eq!(completion(&snapshot), CompletionState::Completed);
    }

    #[test]
    fn scenario_and_materialization_validate() {
        AlertmanagerRouteMatch
            .spec("alertmanager-route-test")
            .validate()
            .unwrap();
        ScenarioId::AlertmanagerRouteMatch
            .materialize("alertmanager-route-test", CANONICAL_SEED)
            .unwrap()
            .validate()
            .unwrap();
    }

    #[test]
    fn the_first_message_ends_with_the_engine_setup_noted() {
        let run = "alertmanager-route-opening-test";
        let scenario = AlertmanagerRouteMatch;
        mechanism::reset(run);
        assert_eq!(scenario.opening_message(run), None);
        note_engine(run, "ws://127.0.0.1:46455", "isolated").unwrap();
        let message = scenario.opening_message(run);
        mechanism::reset(run);
        let prompt = scenario.spec(run).prompt;
        assert!(prompt.contains("do not get them by themselves"));
        assert!(!prompt.contains("46455"));
        assert_eq!(
            message.unwrap(),
            format!(
                "{prompt}\n\nEngine for this run: `III_URL=ws://127.0.0.1:46455` and `III_NAMESPACE=isolated`."
            )
        );
    }

    #[test]
    fn the_first_message_never_carries_credentials() {
        for (url, shown) in [
            ("ws://127.0.0.1:49134", "ws://127.0.0.1:49134"),
            ("wss://engine.test/iii", "wss://engine.test/iii"),
            (
                "wss://user@engine.test:4443/iii",
                "wss://engine.test:4443/iii",
            ),
            ("wss://:secret@[::1]:4443", "wss://[::1]:4443/"),
            (
                "wss://engine.test:4443/iii?token=secret",
                "wss://engine.test:4443/iii",
            ),
        ] {
            assert_eq!(public_address(url).unwrap(), shown);
        }
        let error = public_address("user:secret@engine.test").unwrap_err();
        assert!(!format!("{error:#}").contains("secret"));
    }

    #[test]
    fn prompt_states_pinned_clone_and_route_match_contract() {
        let spec = AlertmanagerRouteMatch.spec("attempt");
        assert!(spec.prompt.contains("prometheus/alertmanager"));
        assert!(spec.prompt.contains(FUNCTION_ID));
        assert!(spec.prompt.contains("dispatch.Route.Match"));
        assert!(spec
            .prompt
            .contains("calling `route::match` on the iii stack"));
        assert!(spec.prompt.contains("does not start Alertmanager"));
        assert!(spec
            .prompt
            .contains("go test -run '^TestRouteMatch$' ./dispatch/"));
        assert!(spec.prompt.contains("`III_URL`"));
        assert!(spec.prompt.contains("`III_NAMESPACE`"));
        assert!(spec.prompt.contains("further fields of your own"));
        assert!(spec.prompt.contains("match no label in Go"));
        assert!(spec.prompt.contains("do not fetch another"));
        assert!(spec.prompt.contains("input/repository.bundle"));
        assert_eq!(spec.criteria.iter().map(|c| c.weight).sum::<u8>(), 100);
        assert_eq!(
            spec.criteria.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![
                "revision_pinned",
                "match_equivalent",
                "delegation_wired",
                "scope_exact"
            ]
        );
    }

    #[test]
    fn public_manifest_matches_embedded_bundle() {
        validate_public_manifest().unwrap();
        let case = ScenarioId::AlertmanagerRouteMatch
            .materialize("alertmanager-route-test", CANONICAL_SEED)
            .unwrap()
            .case;
        assert_eq!(case.inputs["fixture_revision"], json!(PINNED_REVISION));
        assert_eq!(
            case.inputs["bundle_sha256"],
            json!(sha256_bytes(BUNDLE_BYTES))
        );
        assert_eq!(case.inputs["cases"], json!(18));
        assert_eq!(
            case.inputs["cases_sha256"],
            json!(sha256_bytes(CASES_JSON.as_bytes()))
        );
        assert_eq!(
            case.characterization.realism.execution,
            ExecutionRealism::FrozenRealArtifact
        );
        assert_eq!(case.characterization.human_horizon.min_minutes, Some(180));
    }

    /// Upstream's own answers for the 18 cases under their original names.
    /// A unit-test fixture only: the runner binary does not carry it.
    const PLAIN_ORACLE: &str =
        include_str!("../../tests/fixtures/alertmanager-route-match/oracle.json");

    #[derive(Deserialize)]
    struct Oracle {
        trees: CaseTrees,
        cases: Vec<OracleCase>,
    }

    #[derive(Deserialize)]
    struct OracleCase {
        id: String,
        tree: String,
        labels: BTreeMap<String, String>,
        receivers: Vec<String>,
        group_by: Vec<Vec<String>>,
        group_by_all: Vec<bool>,
    }

    fn oracle() -> Oracle {
        serde_json::from_str(PLAIN_ORACLE).unwrap()
    }

    fn frozen_answer(case: &OracleCase) -> Value {
        json!({
            "receivers": case.receivers,
            "group_by": case.group_by,
            "group_by_all": case.group_by_all,
        })
    }

    /// `route::match` as the reference matcher answers it.
    fn reference_answer(payload: &Value) -> Result<Value> {
        let route = payload["route"].as_str().context("route is not a string")?;
        let labels = serde_json::from_value(payload["labels"].clone())?;
        let result = reference_match(route, &labels)?;
        Ok(json!({
            "receivers": result.receivers,
            "group_by": result.group_by,
            "group_by_all": result.group_by_all,
        }))
    }

    #[test]
    fn the_reference_matcher_gives_upstreams_answers_under_the_original_names() {
        let original = cases().unwrap().render(str::to_string);
        let oracle = oracle();
        assert_eq!(original.cases.len(), 18);
        assert_eq!(oracle.cases.len(), 18);
        // The templates rendered back, and upstream's own YAML with its comments.
        for trees in [&original.trees, &oracle.trees] {
            for (case, recorded) in original.cases.iter().zip(&oracle.cases) {
                assert_eq!(
                    (&case.id, &case.tree, &case.labels),
                    (&recorded.id, &recorded.tree, &recorded.labels)
                );
                let route = match case.tree.as_str() {
                    "route_test" => &trees.route_test,
                    _ => &trees.conf_good,
                };
                assert_eq!(
                    reference_match(route, &case.labels).unwrap(),
                    MatchResult {
                        receivers: recorded.receivers.clone(),
                        group_by: normalized_groups(&recorded.group_by),
                        group_by_all: recorded.group_by_all.clone(),
                    },
                    "{}",
                    case.id
                );
            }
        }
    }

    #[test]
    fn an_empty_group_list_resets_the_grouping_as_upstream_does() {
        let tree = "receiver: r0\ngroup_by: [a]\nroutes:\n- match: {k: v}\n  receiver: r1\n  group_by: []\n";
        let labels = BTreeMap::from([("k".to_string(), "v".to_string())]);
        let result = reference_match(tree, &labels).unwrap();
        assert_eq!(result.receivers, ["r1"]);
        assert_eq!(result.group_by, [Vec::<String>::new()]);
        assert_eq!(result.group_by_all, [false]);
    }

    #[test]
    fn a_render_leaves_no_placeholder_and_draws_new_names_each_time() {
        let template = cases().unwrap();
        let first = template.render_fresh();
        let second = template.render_fresh();
        for rendered in [&first, &second] {
            let texts = [&rendered.trees.route_test, &rendered.trees.conf_good]
                .into_iter()
                .chain(
                    rendered
                        .cases
                        .iter()
                        .flat_map(|case| case.labels.iter().flat_map(|(l, v)| [l, v])),
                );
            for text in texts {
                assert!(!text.contains('{') && !text.contains('}'), "{text}");
            }
        }
        assert_ne!(first.trees.route_test, second.trees.route_test);
        assert_ne!(first.trees.conf_good, second.trees.conf_good);
        for (label, value) in first.cases.iter().flat_map(|case| &case.labels) {
            for tree in [&second.trees.route_test, &second.trees.conf_good] {
                assert!(!tree.contains(label.as_str()) && !tree.contains(value.as_str()));
            }
        }
    }

    #[tokio::test]
    async fn a_function_answering_from_the_frozen_table_fails_every_case() {
        let oracle = oracle();
        // Keyed on the original trees and label sets, as read from the old runner binary.
        let keyed = probe_match_cases(|payload| {
            let answer = oracle
                .cases
                .iter()
                .filter(|case| {
                    let tree = match case.tree.as_str() {
                        "route_test" => &oracle.trees.route_test,
                        _ => &oracle.trees.conf_good,
                    };
                    payload["route"] == tree.as_str()
                        && case
                            .labels
                            .iter()
                            .all(|(label, value)| payload["labels"][label] == value.as_str())
                })
                .max_by_key(|case| case.labels.len())
                .map(frozen_answer)
                .unwrap_or_else(|| json!({ "receivers": [], "group_by": [] }));
            async move { Ok(Ok(answer)) }
        })
        .await
        .unwrap();
        // Replayed in call order, whatever the payload says.
        let mut order = oracle.cases.iter();
        let replayed = probe_match_cases(|_| {
            let answer = frozen_answer(order.next().unwrap());
            async move { Ok(Ok(answer)) }
        })
        .await
        .unwrap();
        for cases in [keyed, replayed] {
            assert_eq!(cases.len(), 18);
            assert!(cases.iter().all(|(_, passed, _)| !passed), "{cases:?}");
            assert!(cases[0].2.contains("Alertmanager gives"), "{cases:?}");
        }
    }

    #[test]
    fn match_parser_accepts_matches_array_and_sorted_group_by() {
        let parsed = parse_match_result(&json!({
            "matches": [
                {"receiver": "notify-BC", "group_by": ["bar", "foo"], "group_by_all": false}
            ]
        }))
        .unwrap();
        assert!(equivalent(
            &MatchResult {
                receivers: vec!["notify-BC".into()],
                group_by: vec![vec!["foo".into(), "bar".into()]],
                group_by_all: vec![false],
            },
            &parsed
        ));
    }

    /// The prompt lets a function return fields of its own beside the three.
    #[test]
    fn match_parser_reads_the_three_fields_beside_a_functions_own() {
        let reply = json!({
            "receivers": ["notify-BC"], "group_by": [["foo", "bar"]], "group_by_all": [false],
            "matches": [{"id": "0.1"}], "data": {"route_ids": ["0.1"]}, "result": "ok", "output": 1,
        });
        let expected = MatchResult {
            receivers: vec!["notify-BC".into()],
            group_by: vec![vec!["foo".into(), "bar".into()]],
            group_by_all: vec![false],
        };
        assert!(equivalent(&expected, &parse_match_result(&reply).unwrap()));
        let wrapped = json!({"result": reply});
        assert!(equivalent(
            &expected,
            &parse_match_result(&wrapped).unwrap()
        ));
    }

    #[test]
    fn live_calls_score_partially_and_scope_stays_separate() {
        let mut snapshot = valid_snapshot();
        assert!(snapshot.match_equivalent());
        assert_eq!(snapshot.match_awarded(), MATCH_EQUIVALENT.weight());
        assert!(snapshot.scope_exact());
        snapshot.match_cases.push((
            "service_database_continue".into(),
            false,
            "receivers [\"team-X-pager\"]".into(),
        ));
        assert!(!snapshot.match_equivalent());
        assert_eq!(snapshot.match_awarded(), 35);
        assert!(match_reason(&snapshot).contains("1 of 2 live calls"));
        snapshot.match_cases = vec![(
            "service_database_continue".into(),
            false,
            "receivers [\"team-X-pager\"]".into(),
        )];
        assert_eq!(snapshot.match_awarded(), 0);
        snapshot.match_cases = vec![(
            "route_test_owner-team-A".into(),
            false,
            "trigger failed".into(),
        )];
        snapshot.function_registered = false;
        assert_eq!(snapshot.match_awarded(), 0);
        assert!(match_reason(&snapshot).contains("not registered"));
        snapshot.function_registered = true;
        snapshot.protected_unchanged = false;
        assert!(!snapshot.scope_exact());
    }

    #[tokio::test]
    #[ignore = "requires the local iii engine at ws://127.0.0.1:49134 in namespace my-project"]
    async fn live_reference_function_scores_on_the_running_engine() {
        std::env::set_var("III_NAMESPACE", "my-project");
        let context = E2eContext::connect("ws://127.0.0.1:49134")
            .await
            .expect("connect to the local iii engine");
        let run_id = "live-alertmanager-probe";
        let root = workspace_root(run_id);
        let _ = common::remove_directory(&root);
        AlertmanagerRouteMatch
            .setup(&context, run_id)
            .await
            .expect("prepare the bundle workspace");
        validate_bundle(
            &root.join(BUNDLE_RELATIVE_PATH),
            &root.join(CHECKOUT_RELATIVE_PATH),
        )
        .await
        .expect("clone the pinned bundle into checkout");
        require_engine_in_route_match(&root.join(CHECKOUT_RELATIVE_PATH));
        context.client().register_function(
            FUNCTION_ID,
            iii_sdk::RegisterFunction::new_async(|payload: Value| async move {
                Ok::<Value, iii_sdk::errors::Error>(
                    reference_answer(&payload)
                        .unwrap_or_else(|error| json!({ "error": format!("{error:#}") })),
                )
            })
            .description("Live probe: route::match answers as the reference matcher."),
        );
        let ready = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if context.function_exists(FUNCTION_ID).await.unwrap_or(false) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        assert!(ready.is_ok(), "route::match did not register on the engine");
        let snapshot = collect_snapshot(&context, &root)
            .await
            .expect("score the live calls");
        let evaluation = AlertmanagerRouteMatch
            .evaluate(
                &context,
                &ScenarioObservation {
                    case: ScenarioId::AlertmanagerRouteMatch
                        .materialize(run_id, CANONICAL_SEED)
                        .unwrap()
                        .case,
                    metrics: crate::wire::SessionMetricsResponse::from_normalized(
                        crate::wire::SessionMetricsPayload {
                            root_session_id: run_id.into(),
                            complete: true,
                            totals: Default::default(),
                            by_session: Vec::new(),
                            traces: None,
                        },
                    ),
                    transcript: Value::Null,
                    response: String::new(),
                    deliverables: Vec::new(),
                },
                run_id,
            )
            .await
            .expect("evaluate");
        let _ = common::remove_directory(&root);
        context.shutdown().await;
        assert_eq!(
            snapshot.match_awarded(),
            MATCH_EQUIVALENT.weight(),
            "{}",
            match_reason(&snapshot)
        );
        assert!(snapshot.revision_pinned(), "{}", revision_reason(&snapshot));
        assert!(snapshot.scope_exact(), "{}", scope_reason(&snapshot));
        assert!(
            !snapshot.delegation_wired,
            "a TCP health check must not count as route::match delegation"
        );
        assert_eq!(evaluation.completion, None);
        let match_award = evaluation
            .awards
            .iter()
            .find(|award| award.id == "match_equivalent")
            .expect("match award");
        assert_eq!(match_award.awarded, Some(MATCH_EQUIVALENT.weight()));
    }

    #[test]
    fn noise_label_is_absent_from_the_trees_and_changes_no_answer() {
        let rendered = cases().unwrap().render_fresh();
        let (name, value) = noise_label(&rendered);
        assert!(!rendered.trees.route_test.contains(&name));
        assert!(!rendered.trees.conf_good.contains(&name));
        assert_eq!(value.len(), name.len());
        let mut labels = rendered.cases[4].labels.clone();
        let plain = reference_match(&rendered.trees.route_test, &labels).unwrap();
        labels.insert(name, value);
        assert_eq!(
            reference_match(&rendered.trees.route_test, &labels).unwrap(),
            plain
        );
    }

    /// Makes `Route.Match` refuse to run unless `III_URL` accepts a TCP
    /// connection: the smallest router that depends on the engine.
    fn require_engine_in_route_match(checkout: &Path) {
        fs::write(
            checkout.join("dispatch/zz_e2e_engine.go"),
            "package dispatch\n\nimport (\n\t\"net\"\n\t\"os\"\n\t\"strings\"\n)\n\n\
             func e2eRequireEngine() {\n\tc, err := net.Dial(\"tcp\", \
             strings.TrimPrefix(os.Getenv(\"III_URL\"), \"ws://\"))\n\
             \tif err != nil {\n\t\tpanic(err)\n\t}\n\tc.Close()\n}\n",
        )
        .unwrap();
        let route_go = checkout.join("dispatch/route.go");
        let signature = "func (r *Route) Match(lset model.LabelSet) []*Route {";
        let source = fs::read_to_string(&route_go).unwrap();
        assert!(source.contains(signature));
        fs::write(
            &route_go,
            source.replace(signature, &format!("{signature}\n\te2eRequireEngine()")),
        )
        .unwrap();
    }

    /// Puts `body` in `Route.Match`, over the delegate as `matchRemote`.
    fn route_match_over_remote(remote: &Path, delegate: &str, body: &str) {
        let signature = "func (r *Route) Match(lset model.LabelSet) []*Route {";
        assert!(delegate.contains(signature));
        let remote_only = delegate.replace(
            signature,
            "func (r *Route) matchRemote(lset model.LabelSet) []*Route {",
        );
        fs::write(remote, format!("{remote_only}\n{signature}\n{body}}}\n")).unwrap();
    }

    /// Go keeps upstream's walk and only compares it with the function's
    /// answer, as a session delivered in a local run.
    const CROSS_CHECK: &str = "\tlocal, remote := r.MatchLocal(lset), r.matchRemote(lset)\n\
        \tif len(local) != len(remote) {\n\t\tpanic(\"route::match disagrees\")\n\t}\n\
        \tfor i := range local {\n\t\tif local[i] != remote[i] {\n\
        \t\t\tpanic(\"route::match disagrees\")\n\t\t}\n\t}\n\treturn local\n";

    /// Go delegates, after a call that carries no label: the root always matches.
    const SELF_CHECK: &str =
        "\tif len(r.matchRemote(model.LabelSet{})) == 0 {\n\t\treturn nil\n\t}\n\
        \treturn r.matchRemote(lset)\n";

    /// Fetches the modules `./dispatch/` tests need, retrying the module
    /// proxy. `false` when the proxy stays unreachable: the probe cannot run
    /// offline, so the test that needs no engine skips with a warning, and
    /// the two CI runs by name fail.
    async fn fetch_dispatch_modules(checkout: &Path) -> bool {
        for attempt in 1..=3 {
            let output = Command::new("go")
                .args(["list", "-buildvcs=false", "-deps", "-test", "./dispatch/"])
                .current_dir(checkout)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .output()
                .await
                .unwrap();
            if output.status.success() {
                return true;
            }
            let error = String::from_utf8_lossy(&output.stderr);
            // Go quotes the URL it failed to fetch; anything else is real.
            assert!(error.contains("https://"), "go list failed: {error}");
            if attempt == 3 {
                let reason = error.lines().last().unwrap_or_default();
                // Written past the test harness's capture so Actions shows it.
                std::io::Write::write_all(
                    &mut std::io::stdout(),
                    format!(
                        "::warning title=Go module proxy unreachable::delegation probe test \
                         skipped: {reason}\n"
                    )
                    .as_bytes(),
                )
                .unwrap();
                return false;
            }
            tokio::time::sleep(Duration::from_secs(15 * attempt)).await;
        }
        unreachable!()
    }

    /// Needs Go 1.25+ on PATH, as CI and the exact-stack runners provide.
    #[tokio::test]
    async fn delegation_probe_never_accepts_a_tcp_health_check_as_function_delegation() {
        require_go_toolchain().await.unwrap();
        let engine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", engine.local_addr().unwrap());
        let temporary = tempfile::tempdir().unwrap();
        let bundle = temporary.path().join("repository.bundle");
        fs::write(&bundle, BUNDLE_BYTES).unwrap();
        let checkout = temporary.path().join("checkout");
        validate_bundle(&bundle, &checkout).await.unwrap();
        if !fetch_dispatch_modules(&checkout).await {
            return;
        }
        let (wired, detail) = delegation_probe_at(&url, "probe", &checkout).await.unwrap();
        assert!(!wired, "the pinned router must not count: {detail}");
        assert!(detail.contains("passes without the engine"), "{detail}");
        require_engine_in_route_match(&checkout);
        let error = delegation_probe_at(&url, "probe", &checkout)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("counterfactual route::match"),
            "{error:#}"
        );
        assert!(!temporary.path().join(".delegation-probe").exists());
    }

    /// The probe's `go test` must not inherit the runner's `III_WORKER_NAME`.
    /// Reruns itself as a child holding that identity, so this process's
    /// environment is never mutated under concurrent async tests.
    #[tokio::test]
    async fn go_route_test_drops_the_runner_worker_identity() {
        const CHILD: &str = "HARNESS_E2E_ROUTE_PROBE_IDENTITY_CHILD";
        require_go_toolchain().await.unwrap();
        if std::env::var_os(CHILD).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "scenarios::alertmanager_route_match::tests::go_route_test_drops_the_runner_worker_identity",
                ])
                .env("III_WORKER_NAME", "harness-e2e")
                .env(CHILD, "1")
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{text}");
            // A filter that matched nothing would also exit 0.
            assert!(text.contains("1 passed"), "{text}");
            return;
        }
        assert_eq!(
            std::env::var("III_WORKER_NAME").as_deref(),
            Ok("harness-e2e")
        );
        let temporary = tempfile::tempdir().unwrap();
        let module = temporary.path();
        fs::create_dir_all(module.join("dispatch")).unwrap();
        fs::write(module.join("go.mod"), "module probe\n\ngo 1.25\n").unwrap();
        fs::write(
            module.join("dispatch/route_test.go"),
            r#"package dispatch

import (
	"os"
	"testing"
)

func TestRouteMatch(t *testing.T) {
	if name, ok := os.LookupEnv("III_WORKER_NAME"); ok {
		t.Fatalf("inherited III_WORKER_NAME=%q", name)
	}
	if url, ns := os.Getenv("III_URL"), os.Getenv("III_NAMESPACE"); url != "ws://127.0.0.1:9" || ns != "alertmanager-probe" {
		t.Fatalf("III_URL=%q III_NAMESPACE=%q", url, ns)
	}
}
"#,
        )
        .unwrap();
        let (passed, tail) = go_route_test(module, CLOSED_ENGINE_URL, "alertmanager-probe")
            .await
            .unwrap();
        assert!(passed, "{tail}");
    }

    /// Builds `positive-matcher.go`, which answers with upstream's own
    /// `Route.Match` renamed `MatchLocal`, into `matcher`. Leaves `Match`
    /// calling `route::match` through `positive-client.go`.
    async fn build_positive_matcher(checkout: &Path, matcher: &Path) -> PathBuf {
        let route_file = checkout.join("dispatch/route.go");
        let source = fs::read_to_string(&route_file).unwrap();
        let local = source
            .replace(
                "func (r *Route) Match(lset model.LabelSet)",
                "func (r *Route) MatchLocal(lset model.LabelSet)",
            )
            .replace(
                "matches := cr.Match(lset)",
                "matches := cr.MatchLocal(lset)",
            );
        fs::write(&route_file, local).unwrap();
        fs::write(
            checkout.join("dispatch/zz_e2e_remote.go"),
            include_str!("../../tests/fixtures/alertmanager-route-match/positive-client.go"),
        )
        .unwrap();
        fs::create_dir_all(checkout.join("cmd/e2e-match")).unwrap();
        fs::write(
            checkout.join("cmd/e2e-match/main.go"),
            include_str!("../../tests/fixtures/alertmanager-route-match/positive-matcher.go"),
        )
        .unwrap();
        let output = Command::new("go")
            .args(["build", "-o"])
            .arg(matcher)
            .arg("./cmd/e2e-match")
            .current_dir(checkout)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        matcher.to_path_buf()
    }

    /// Upstream's matcher and the reference one on 50 probes of fresh names.
    #[tokio::test]
    #[ignore = "requires Go 1.25+ and the Go module proxy"]
    async fn the_reference_matcher_agrees_with_upstream_on_fresh_names() {
        require_go_toolchain().await.unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let checkout = clone_bundle(temporary.path()).await;
        assert!(
            fetch_dispatch_modules(&checkout).await,
            "the Go module proxy is unreachable"
        );
        let matcher =
            build_positive_matcher(&checkout, &temporary.path().join("reference-matcher")).await;
        let mut agreed = 0;
        for _ in 0..50 {
            let cases = probe_match_cases(|payload| {
                let matcher = matcher.clone();
                async move {
                    let output = Command::new(matcher)
                        .arg(payload.to_string())
                        .output()
                        .await?;
                    anyhow::ensure!(output.status.success(), "upstream refused {payload}");
                    Ok(Ok(serde_json::from_slice::<Value>(&output.stdout)?))
                }
            })
            .await
            .unwrap();
            assert!(cases.iter().all(|(_, passed, _)| *passed), "{cases:?}");
            agreed += cases.len();
        }
        println!("upstream and the reference matcher agreed on {agreed} cases");
        assert_eq!(agreed, 50 * 18);
    }

    #[tokio::test]
    #[ignore = "requires iii on PATH; CI runs this explicitly with the pinned Engine"]
    async fn delegation_probe_accepts_real_rpc_and_rejects_tcp_only_routing() {
        require_go_toolchain().await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let config = root.join("engine.yaml");
        fs::write(&config, format!("workers:\n  - name: iii-worker-manager\n    config:\n      host: 127.0.0.1\n      port: {port}\n")).unwrap();
        let mut engine = Command::new("iii")
            .arg("--no-update-check")
            .arg("--config")
            .arg(&config)
            .current_dir(root)
            .env("III_TELEMETRY_ENABLED", "false")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let url = format!("ws://127.0.0.1:{port}");
        let context = E2eContext::connect(&url)
            .await
            .expect("isolated engine ready");
        let bundle = root.join("repository.bundle");
        fs::write(&bundle, BUNDLE_BYTES).unwrap();
        let checkout = root.join("checkout");
        validate_bundle(&bundle, &checkout).await.unwrap();
        assert!(
            fetch_dispatch_modules(&checkout).await,
            "positive delegation proof requires the fixture Go dependencies"
        );
        let matcher = build_positive_matcher(&checkout, &root.join("reference-matcher")).await;
        context.client().register_function(
            FUNCTION_ID,
            iii_sdk::RegisterFunction::new_async(move |payload: Value| {
                let matcher = matcher.clone();
                async move {
                    let output = Command::new(matcher)
                        .arg(payload.to_string())
                        .kill_on_drop(true)
                        .output()
                        .await
                        .map_err(|error| iii_sdk::errors::Error::Handler(error.to_string()))?;
                    serde_json::from_slice::<Value>(&output.stdout)
                        .map_err(|error| iii_sdk::errors::Error::Handler(error.to_string()))
                }
            })
            .description("Independent frozen Alertmanager matcher for positive evaluator control"),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while !context.function_exists(FUNCTION_ID).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let (accepted, detail) = delegation_probe_at(
            &url,
            context.client().namespace().as_deref().unwrap_or("default"),
            &checkout,
        )
        .await
        .unwrap();
        assert!(accepted, "real RPC must pass: {detail}");
        let remote = checkout.join("dispatch/zz_e2e_remote.go");
        let delegate = fs::read_to_string(&remote).unwrap();
        route_match_over_remote(&remote, &delegate, SELF_CHECK);
        let (accepted, detail) = delegation_probe_at(&url, "default", &checkout)
            .await
            .unwrap();
        assert!(
            accepted,
            "a call with no label gets the function's own answer once the labels are renamed: {detail}"
        );
        route_match_over_remote(&remote, &delegate, CROSS_CHECK);
        let (accepted, detail) = delegation_probe_at(&url, "default", &checkout)
            .await
            .unwrap();
        assert!(
            !accepted,
            "a Go walk that only compares must fail: {detail}"
        );
        assert!(
            detail.contains(
                "invoked=true, test_passed=false; labels renamed for Go alone, test_passed=false"
            ),
            "{detail}"
        );
        git(
            &checkout,
            &["checkout", PINNED_REVISION, "--", "dispatch/route.go"],
        )
        .await
        .unwrap();
        fs::remove_file(remote).unwrap();
        require_engine_in_route_match(&checkout);
        let (accepted, detail) = delegation_probe_at(&url, "default", &checkout)
            .await
            .unwrap();
        assert!(!accepted, "TCP-only routing must fail: {detail}");
        context.shutdown().await;
        engine.kill().await.unwrap();
        engine.wait().await.unwrap();
    }

    /// Upstream's `TestRouteMatch` is the first test that calls `Match`:
    /// the probe renames the labels of that call and of no other test's.
    #[tokio::test]
    async fn the_probe_renames_the_labels_test_route_match_hands_match() {
        let temporary = tempfile::tempdir().unwrap();
        let checkout = clone_bundle(temporary.path()).await;
        rename_test_labels(&checkout, "x0123456789ab_").unwrap();
        let source = fs::read_to_string(checkout.join("dispatch/route_test.go")).unwrap();
        let (test, others) = source.split_once("func TestRouteWalk").unwrap();
        assert!(test.contains(r#"renamed["x0123456789ab_"+name] = value"#));
        assert!(!test.contains("tree.Match(test.input)"));
        assert_eq!(others.matches("tree.Match(test.input)").count(), 3);
    }

    #[tokio::test]
    async fn embedded_bundle_head_is_the_pinned_revision() {
        let temporary = tempfile::tempdir().unwrap();
        let bundle = temporary.path().join("repository.bundle");
        fs::write(&bundle, BUNDLE_BYTES).unwrap();
        let checkout = temporary.path().join("checkout");
        validate_bundle(&bundle, &checkout).await.unwrap();
        let head = git(&checkout, &["rev-parse", "HEAD"]).await.unwrap();
        assert_eq!(head, PINNED_REVISION);
        assert!(revision_is_pinned(&checkout, Some(&head)).await);
        git(
            &checkout,
            &[
                "-c",
                "user.email=probe@example.com",
                "-c",
                "user.name=probe",
                "commit",
                "--allow-empty",
                "-m",
                "descendant",
            ],
        )
        .await
        .unwrap();
        let descendant = git(&checkout, &["rev-parse", "HEAD"]).await.unwrap();
        assert_ne!(descendant, PINNED_REVISION);
        assert!(revision_is_pinned(&checkout, Some(&descendant)).await);
    }
}
