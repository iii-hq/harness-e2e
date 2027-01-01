//! Build visual SWE Workers whose domain behavior is projected through Canvas.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::common;
use super::{
    async_trait, ArtifactExpectation, Capability, CapturedDeliverable, CapturedDeliverableContent,
    CapturedInvariant, DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation,
    ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const FORM_FLOW_ID: &str = "form_flow_build";
pub const STATE_MACHINE_ID: &str = "state_machine_canvas_build";
pub const FORM_FLOW_SUMMARY: &str = "Build a Worker whose Console page designs a software-issue form: bug or feature fields, a live preview with missing-field checks, and an \"add environment\" rule edit. It saves the form's flowchart in Canvas under one stable id.";
pub const STATE_MACHINE_SUMMARY: &str = "Build a Worker whose Console page simulates a CI job (queued, running, passed or failed, retry) and lets the user add a \"cancel\" step live. It saves the state diagram in Canvas under one stable id.";
/// Both visual Workers protect the same capability.
const VISUAL_PROTECTS: &str = "An agent can build a Console Worker that owns its business logic and saves a diagram of it in iii Canvas. If it fails, agents can't ship visual Workers people can actually use in the Console.";

const EVIDENCE_LIMIT: u64 = 24 * 1024 * 1024;

const RUNTIME: AssessmentSpec = AssessmentSpec::scored_in(
    "runtime_contract",
    10,
    "Is the scenario Worker configuration valid and ready, with every required function registered with descriptions and object schemas?",
    EvaluationDimension::Deliverable,
)
.labeled("Worker is ready with every function registered");
const FORM_DOMAIN_PRIMARY: AssessmentSpec = AssessmentSpec::gate(
    "domain_primary",
    20,
    "Does the feature preview list exactly Title, Work type, User story, and Acceptance criteria as visible fields, report no missing required fields, and allow submission?",
)
.labeled("Feature preview shows exactly the right fields");
const FORM_DOMAIN_BRANCH: AssessmentSpec = AssessmentSpec::scored(
    "domain_branch",
    15,
    "After adding Environment, does the bug preview list exactly Title, Work type, Reproduction, Expected behavior, and Environment as visible fields, report no missing required fields, and allow submission?",
)
.labeled("Bug preview shows exactly the right fields");
const MACHINE_DOMAIN_PRIMARY: AssessmentSpec = AssessmentSpec::gate(
    "domain_primary",
    20,
    "Does a start event in the queued state return the running state?",
)
.labeled("Start moves a queued job to running");
const MACHINE_DOMAIN_BRANCH: AssessmentSpec = AssessmentSpec::scored(
    "domain_branch",
    15,
    "After adding the cancel transition, does a cancel event in the running state return the cancelled state?",
)
.labeled("Cancel moves a running job to cancelled");
const FORM_INVALID_INPUTS: AssessmentSpec = AssessmentSpec::scored(
    "invalid_inputs",
    10,
    "Does the form Worker reject unknown work types, unknown edits, and non-object values while preserving the Environment edit?",
)
.labeled("Invalid form input rejected; edits remain saved");
const MACHINE_INVALID_INPUTS: AssessmentSpec = AssessmentSpec::scored(
    "invalid_inputs",
    10,
    "Across every state and event pair, does the Worker return each of the five valid transitions, reject every invalid pair and unknown edit, and preserve the Cancel edit?",
)
.labeled("All valid and invalid state transitions match");
const CANVAS_INITIAL: AssessmentSpec = AssessmentSpec::scored(
    "canvas_initial",
    10,
    "Does Canvas store and return the expected initial form flowchart or job state diagram?",
)
.labeled("Canvas holds the expected initial diagram");
const CANVAS_UPDATE: AssessmentSpec = AssessmentSpec::scored(
    "canvas_update",
    10,
    "Does the live edit save the expected updated diagram under the same Canvas ID?",
)
.labeled("Live edit updates the same Canvas diagram");
const CONSOLE: AssessmentSpec = AssessmentSpec::gate_in(
    "console_delivery",
    10,
    "Does Console expose the enabled Worker and Canvas scripts and styles with content hashes, no warnings, and non-empty Worker files?",
    EvaluationDimension::Deliverable,
)
.labeled("Console serves the Worker's page assets");
const INTERACTION: AssessmentSpec = AssessmentSpec::scored_in(
    "browser_interaction",
    10,
    "Does the Console page complete its form or simulator flow, apply the edit from the keyboard (Tab, then Enter or Space), persist it after reload, open the updated Canvas graph, fit a narrow pane without horizontal overflow, and apply visibly different light and dark themes with at least 3:1 contrast for the result and main control?",
    EvaluationDimension::Deliverable,
)
.labeled("Console page flow, edit and themes work");
const EVIDENCE: AssessmentSpec = AssessmentSpec::scored_in(
    "evidence_complete",
    5,
    "After the Worker page opens its updated Canvas graph, are screenshots saved before and after editing, of the graph, and in a narrow dark view, with Worker source and Compose hashes?",
    EvaluationDimension::StructuralIntegrity,
)
.labeled("Screenshots and hashes cover every step");
const FORM_ASSESSMENTS: &[AssessmentSpec] = &[
    RUNTIME,
    FORM_DOMAIN_PRIMARY,
    FORM_DOMAIN_BRANCH,
    FORM_INVALID_INPUTS,
    CANVAS_INITIAL,
    CANVAS_UPDATE,
    CONSOLE,
    INTERACTION,
    EVIDENCE,
];
const MACHINE_ASSESSMENTS: &[AssessmentSpec] = &[
    RUNTIME,
    MACHINE_DOMAIN_PRIMARY,
    MACHINE_DOMAIN_BRANCH,
    MACHINE_INVALID_INPUTS,
    CANVAS_INITIAL,
    CANVAS_UPDATE,
    CONSOLE,
    INTERACTION,
    EVIDENCE,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Form,
    Machine,
}

impl Kind {
    fn id(self) -> &'static str {
        match self {
            Self::Form => FORM_FLOW_ID,
            Self::Machine => STATE_MACHINE_ID,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Form => "Build an issue-form editor in Console",
            Self::Machine => "Build a CI pipeline simulator",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Form => FORM_FLOW_SUMMARY,
            Self::Machine => STATE_MACHINE_SUMMARY,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Form => "form_flow",
            Self::Machine => "state_machine",
        }
    }

    fn page_id(self) -> &'static str {
        match self {
            Self::Form => "form-flow",
            Self::Machine => "state-machine",
        }
    }

    fn domain_operation(self) -> &'static str {
        match self {
            Self::Form => "preview",
            Self::Machine => "transition",
        }
    }

    fn edit(self) -> &'static str {
        match self {
            Self::Form => "add_environment",
            Self::Machine => "add_cancel",
        }
    }

    fn assessments(self) -> &'static [AssessmentSpec] {
        match self {
            Self::Form => FORM_ASSESSMENTS,
            Self::Machine => MACHINE_ASSESSMENTS,
        }
    }
}

pub struct FormFlowBuild;
pub struct StateMachineCanvasBuild;

macro_rules! scenario_impl {
    ($type:ty, $kind:expr) => {
        #[async_trait]
        impl Scenario for $type {
            fn id(&self) -> &'static str {
                $kind.id()
            }

            fn title(&self) -> Option<&'static str> {
                Some($kind.title())
            }

            fn summary(&self) -> Option<&'static str> {
                Some($kind.summary())
            }

            fn protects(&self) -> Option<&'static str> {
                Some(VISUAL_PROTECTS)
            }

            // Revision 1: the Canvas graph is also read from the picture the Canvas
            // page shows it as since canvas 0.2.6 (before, only from an SVG in the page).
            fn grader_revision(&self) -> u32 {
                1
            }

            fn case(&self, seed: u64) -> Result<ScenarioCase> {
                scenario_case($kind, seed)
            }

            fn spec(&self, run_id: &str) -> ScenarioSpec {
                scenario_spec($kind, run_id)
            }

            async fn setup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
                prepare_workspace($kind, run_id).await
            }

            async fn capture(
                &self,
                context: &E2eContext,
                _observation: &ScenarioObservation,
                run_id: &str,
            ) -> Result<Vec<CapturedDeliverable>> {
                let evidence = validate_candidate(context, $kind, run_id).await?;
                let invariants = [
                    "runtime_contract",
                    "canvas_initial",
                    "canvas_update",
                    "console_delivery",
                    "browser_interaction",
                    "evidence_complete",
                ]
                .into_iter()
                .map(|id| CapturedInvariant {
                    id: id.into(),
                    passed: passed(&evidence, id),
                    reason: reason(&evidence, id),
                })
                .collect();
                Ok(vec![CapturedDeliverable {
                    id: evidence_id($kind).into(),
                    kind: "visual_worker_audit".into(),
                    content: CapturedDeliverableContent::Json(evidence),
                    invariants,
                    provenance: vec![ProvenanceEvidence {
                        kind: "filesystem_path".into(),
                        source_id: workspace_root($kind, run_id).display().to_string(),
                        relation: "validated_before_cleanup".into(),
                    }],
                }])
            }

            async fn evaluate(
                &self,
                _context: &E2eContext,
                observation: &ScenarioObservation,
                _run_id: &str,
            ) -> Result<ObjectiveEvaluation> {
                let evidence = observation
                    .deliverables
                    .iter()
                    .find(|item| item.id == evidence_id($kind))
                    .and_then(|item| item.content.as_json())
                    .context("visual Worker evidence deliverable is missing")?;
                Ok(evaluate_evidence($kind, evidence))
            }

            async fn cleanup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
                cleanup_workspace(context, $kind, run_id).await
            }
        }
    };
}

scenario_impl!(FormFlowBuild, Kind::Form);
scenario_impl!(StateMachineCanvasBuild, Kind::Machine);

#[derive(Clone)]
struct WorkerContract {
    worker: String,
    functions: BTreeMap<&'static str, String>,
}

impl WorkerContract {
    fn new(kind: Kind, run_id: &str) -> Self {
        let worker = format!("{}_{}", kind.prefix(), run_token(run_id));
        let functions = [kind.domain_operation(), "canvas", "ui-content"]
            .into_iter()
            .map(|name| (name, format!("{worker}::{name}")))
            .collect();
        Self { worker, functions }
    }

    fn script_path(&self) -> String {
        format!("{}/page.js", self.worker)
    }

    fn style_path(&self) -> String {
        format!("{}/styles.css", self.worker)
    }
}

fn evidence_id(kind: Kind) -> &'static str {
    match kind {
        Kind::Form => "form_flow_worker_evidence",
        Kind::Machine => "state_machine_worker_evidence",
    }
}

fn scenario_case(kind: Kind, seed: u64) -> Result<ScenarioCase> {
    ScenarioCase::new(
        kind.id(),
        seed,
        json!({
            "worker_kind": kind.prefix(),
            "domain_operation": kind.domain_operation(),
            "canvas_functions": ["canvas::validate", "canvas::create", "canvas::get", "canvas::update"],
            "diagram_family": if kind == Kind::Form { "flowchart" } else { "stateDiagram" },
        }),
        vec![
            Capability::E2eControlPlaneV1,
            Capability::IiiFunctions,
            Capability::IiiCoder,
            Capability::IiiShell,
            Capability::BrowserInteractive,
            Capability::IiiCompose,
            Capability::IiiWorkers,
            Capability::Node,
        ],
        deliverable_contract(kind),
    )
}

fn deliverable_contract(kind: Kind) -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![ArtifactExpectation {
            id: evidence_id(kind).into(),
            kind: "visual_worker_audit".into(),
            media_type: "application/json".into(),
            schema: json!({
                "type":"object",
                "required":["identity","checks","files"],
                "properties":{"identity":{"type":"object"},"checks":{"type":"object"},"files":{"type":"object"}}
            }),
            max_size_bytes: EVIDENCE_LIMIT,
        }],
        invariants: [
            ("runtime_contract", "The run-scoped visual Worker is ready."),
            (
                "canvas_initial",
                "The Worker creates its initial diagram through Canvas.",
            ),
            (
                "canvas_update",
                "The live editor updates the same Canvas record.",
            ),
            (
                "console_delivery",
                "The Console loads the Worker page assets.",
            ),
            (
                "browser_interaction",
                "The live preview responds to a real browser interaction.",
            ),
            (
                "evidence_complete",
                "Screenshots show the Worker page and the Canvas graph it opens in the Console.",
            ),
        ]
        .into_iter()
        .map(|(id, description)| InvariantSpec {
            id: id.into(),
            description: description.into(),
        })
        .collect(),
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

fn scenario_spec(kind: Kind, run_id: &str) -> ScenarioSpec {
    let root = workspace_root(kind, run_id);
    let contract = WorkerContract::new(kind, run_id);
    let task = match kind {
        Kind::Form => form_task(&contract),
        Kind::Machine => machine_task(&contract),
    };
    ScenarioSpec {
        id: kind.id(),
        prompt: format!(
            r#"Build the {title} Worker inside `{root}`. Read README.md first. Inspect the installed
`@iii-dev/console-ui` types before using components or host APIs. The pinned UI
package, React, icons, TypeScript, and build driver are already installed.

The Harness provided `worker-compose.yaml` in this workspace with the run-scoped container
`{worker}`. Leave that file in place and do not edit another project's Compose file. The Harness
will start the Worker after your turn and first stops any process still running in this workspace,
so a Worker you start for your own checks is not the one evaluated. It already installed pinned
dependencies; do not change them.
You may add build scripts to package.json while keeping dependency versions fixed.
Register `{domain}`, `{canvas}`, and `{ui}` with non-empty descriptions and object JSON
request and response schemas. iii injects `_caller_worker_id` into object payloads for worker-to-worker calls. This is
runtime metadata, not a business field: set it aside before strict validation,
and keep rejecting unknown business fields. Observe `ade::ui::asset` with `iii.observe` once per asset, args `{{kind: 'script' | 'style', path}}`,
targeting `{ui}` at `{script}` and `{style}`. Build the ESM asset with `buildWorkerUi`; it must default-export
setup(host), register page id `{page}`, and call Worker functions through host.iii.trigger. Use
PageShell, PageHeader, PageMain, and appropriate shared controls. Scope CSS under
`[data-iii-ui="{worker}"]`; the Console manifest must have no asset warnings.

The Worker owns all domain decisions. Canvas is only the stored visual projection. `{canvas}`
accepts only optional `{{canvas_id: string, edit: string}}`; it must derive Mermaid from its domain
graph, call `canvas::validate`, then call `canvas::create` when
`canvas_id` is absent or `canvas::update` when it is present. Read the record back with
`canvas::get` and return `{{canvas_id, source, family}}`. Do not duplicate Canvas storage locally.
After the first create, a call without `canvas_id` must reuse that run-scoped active Canvas record;
the live Console page and domain functions therefore edit the same stable id.
An accepted edit must persist in the run-scoped Worker's domain state: later domain and Canvas calls
without `edit` and a browser reload must still reflect it. In-memory state is sufficient.

{task}

Create a Console page with a clear editing surface and live preview. Keep the primary action
usable in a wide pane, a narrow split pane, and on a phone; adapt to pane width, support both
themes and keyboard navigation, and avoid horizontal overflow. Show Canvas source in an element
carrying `data-testid="canvas-source"` (a disclosure is fine), domain output in
`data-testid="domain-result"`, and failures in `data-testid="error"`. Preserve the domain edit
and Canvas id after page reload. The page must remain usable after multiple interactions and must
use no external assets. Add a `data-testid="open-canvas"` button carrying the active id in
`data-canvas-id`; it must call `host.panels.open({{ pageId: 'canvas', context: {{ canvasId }} }})`.
Add focused local tests for domain behavior and verify the UI build before reporting completion."#,
            title = if kind == Kind::Form {
                "Form Flow Builder"
            } else {
                "State Machine Canvas"
            },
            root = root.display(),
            worker = contract.worker,
            domain = contract.functions[kind.domain_operation()],
            canvas = contract.functions["canvas"],
            ui = contract.functions["ui-content"],
            script = contract.script_path(),
            style = contract.style_path(),
            page = kind.page_id(),
        ),
        filesystem_root: Some(root),
        execution: ExecutionPolicy {
            max_turns: Some(256),
            max_output_tokens: Some(65_536),
            max_total_tokens: Some(6_000_000),
            stuck_timeout_seconds: 1_800,
            max_validation_retries: None,
        },
        denied_functions: &[],
        criteria: assessment::criteria(kind.assessments()),
    }
}

fn form_task(contract: &WorkerContract) -> String {
    format!(
        r#"`{preview}` accepts `{{values: object, edit?: string}}`. The SWE issue form has required base
fields `title` and `work_type`; work_type is `bug` or `feature`. Bug reveals required `reproduction`
and `expected_behavior`; feature reveals required `user_story` and `acceptance_criteria`. The edit
`add_environment` adds required `environment` to the bug branch. Return ordered `visible_fields`,
ordered `missing_required`, and `can_submit`. Reject unknown work types, edits, and non-object values.

The page is an issue-form design tool: edit field rules and fill a working preview. Start with
title and work type controls. Switching branches hides irrelevant fields without losing the
selected branch. Show which required fields are missing; incomplete input must not appear ready
to submit, and clearing a required value must disable readiness again. Provide an
`add_environment` editor control that changes the live preview and updates the same Canvas id.
Use `data-testid="work-type"`, `user-story`, `acceptance-criteria`, `reproduction`,
`expected-behavior`, `environment`, and `title`, plus `data-edit="add_environment"` on the edit
control. Put `data-can-submit="true|false"` on `domain-result` as its preview changes and put
the visible missing-field explanation in `data-testid="validation-message"`.
Persist this default flowchart
through `{canvas}`:
`flowchart TD\n  Intake --> Type{{Work item}}\n  Type -->|bug| Bug\n  Type -->|feature| Feature\n  Bug --> Ready\n  Feature --> Ready`.
After `add_environment`, the same Canvas id must hold exactly this flowchart, lines in this order:
`flowchart TD\n  Intake --> Type{{Work item}}\n  Type -->|bug| Bug\n  Type -->|feature| Feature\n  Bug --> Environment\n  Environment --> Ready\n  Feature --> Ready`."#,
        preview = contract.functions["preview"],
        canvas = contract.functions["canvas"],
    )
}

fn machine_task(contract: &WorkerContract) -> String {
    format!(
        r#"`{transition}` accepts `{{state: string, event: string, edit?: string}}` and returns
`{{state: string}}`. The CI pipeline starts in queued: queued + start -> running; running + pass ->
passed; running + fail -> failed; failed + retry -> queued. The edit `add_cancel` adds running +
cancel -> cancelled. Reject every other pair and unknown edits.

The page is a CI state-machine workbench: edit transition rules, run a simulator, and inspect
history. Start at queued with Start, Pass, Fail, Retry, and a transition editor. Invalid events
must be visibly unavailable (`disabled` or `aria-disabled="true"`) without changing state or history. Exercise the pass and fail/retry
paths. Applying `add_cancel` must update the simulator and the same Canvas id. Show state in
`data-testid="current-state"` and retain visible history.
Use `data-event` for event buttons, `data-testid="reset"`, `data-testid="history"`, and
`data-edit="add_cancel"` on the edit control.
Persist this default diagram through `{canvas}`:
`stateDiagram-v2\n  [*] --> queued\n  queued --> running : start\n  running --> passed : pass\n  running --> failed : fail\n  failed --> queued : retry`.
After `add_cancel`, append `running --> cancelled : cancel`."#,
        transition = contract.functions["transition"],
        canvas = contract.functions["canvas"],
    )
}

async fn validate_candidate(context: &E2eContext, kind: Kind, run_id: &str) -> Result<Value> {
    let root = workspace_root(kind, run_id);
    let compose = root.join("worker-compose.yaml");
    let contract = WorkerContract::new(kind, run_id);
    let source_sha256 = directory_sha256(&root).ok();
    let compose_sha256 = fs::read(&compose)
        .ok()
        .map(|bytes| crate::artifact::sha256_bytes(&bytes));
    let mut checks = serde_json::Map::new();

    let local_contract = fs::read_to_string(&compose).ok()
        == Some(candidate_compose(&contract, &compose_namespace()));
    // The agent may start the Worker itself to check its work; a copy still
    // connected makes Compose refuse the Harness start (CONTAINER_NAME_TAKEN).
    let stopped_leftovers = super::common::kill_processes_under(&root).await;
    if !stopped_leftovers.is_empty() {
        for _ in 0..40 {
            if !context
                .function_exists(&contract.functions["canvas"])
                .await
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let up = if local_contract {
        context
            .trigger_value(
                "compose::up",
                json!({"file":compose,"container":contract.worker}),
            )
            .await
    } else {
        Err(anyhow::anyhow!(
            "Harness-owned worker-compose.yaml is missing or changed"
        ))
    };
    if local_contract {
        ensure_remote_or_success(&up, "start candidate Compose container")?;
    }
    let mut ready = false;
    let mut status = Value::Null;
    if up.is_ok() {
        for _ in 0..120 {
            match context
                .trigger_value("compose::status", json!({"file":compose}))
                .await
            {
                Ok(value) => {
                    ready = value["containers"].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item["container"] == contract.worker && item["state"] == "ready"
                        })
                    });
                    status = value;
                    if ready {
                        break;
                    }
                }
                Err(error) if common::is_remote_failure(&error) => {
                    status = json!({"error":format!("{error:#}")});
                }
                Err(error) => return Err(error.context("query candidate Compose status")),
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    let function_ids = contract.functions.values().cloned().collect::<Vec<_>>();
    let info = context
        .trigger_value(
            "engine::functions::info",
            json!({"function_ids":function_ids}),
        )
        .await;
    ensure_remote_or_success(&info, "inspect candidate function surface")?;
    let surface = info
        .as_ref()
        .ok()
        .and_then(|value| value["functions"].as_array())
        .is_some_and(|functions| {
            contract.functions.values().all(|id| {
                functions.iter().any(|function| {
                    function["function_id"] == *id
                        && function["description"]
                            .as_str()
                            .is_some_and(|text| !text.trim().is_empty())
                        && function["request_schema"]["type"] == "object"
                        && function["response_schema"]["type"] == "object"
                })
            })
        });
    checks.insert("runtime_contract".into(), json!({
        "passed":local_contract && ready && surface,
        "reason":format!("compose_valid={local_contract}, worker_ready={ready}, function_surface={surface}"),
        "observed":{"stopped_leftover_processes":stopped_leftovers,"up":result_value(up),"status":status,"functions":result_value(info)}
    }));

    let source = if kind == Kind::Form {
        form_source()
    } else {
        machine_source()
    };
    // shortcut: the canvas contract makes this call safe to repeat after the first attempt, not beside it; a Canvas stall past 30 s that then recovers can overlap two creates and charge the id mismatch to the candidate, extend the contract to overlapping calls if such a stall is seen.
    let canvas = settle_canvas_projection(
        common::invoke_candidate(context, &contract.functions["canvas"], json!({})).await?,
        common::invoke(
            context.client(),
            "canvas::get",
            json!({"id":CANVAS_PROBE_ID}),
        ),
    )
    .await?;
    let canvas_id = canvas
        .as_ref()
        .ok()
        .and_then(|value| value["canvas_id"].as_str())
        .map(str::to_string);
    if let Some(canvas_id) = &canvas_id {
        let state_dir = root.join(".harness-e2e");
        fs::create_dir_all(&state_dir)?;
        fs::write(state_dir.join("canvas-id"), canvas_id)?;
    }
    // A missing canvas_id is the candidate's miss, scored below, not infrastructure.
    let first_get = if let Some(id) = &canvas_id {
        let get = common::invoke(context.client(), "canvas::get", json!({"id":id})).await;
        ensure_canvas_read(&get, id, "read candidate Canvas record")?;
        get
    } else {
        Err(anyhow::anyhow!("candidate omitted canvas_id"))
    };
    let updated_source = edited_source(kind);
    let canvas_initial_ok = canvas_id.is_some()
        && canvas
            .as_ref()
            .ok()
            .is_some_and(|value| value["source"] == source)
        && first_get.as_ref().ok().is_some_and(|value| {
            value["id"] == canvas_id.as_deref().unwrap_or_default()
                && value["source"] == source
                && value["family"]
                    == if kind == Kind::Form {
                        "flowchart"
                    } else {
                        "stateDiagram"
                    }
        });

    let (console_delivery, console_port, manifest, script, style) =
        inspect_console(context, &contract, ready).await?;
    checks.insert("console_delivery".into(), json!({
        "passed":console_delivery,
        "reason":if console_delivery {"Console reports loadable, hashed, warning-free visual Worker assets"} else {"Console asset registration, content, status, or manifest contract failed"},
        "observed":{"manifest":common::bounded_value(manifest.clone()),"script":result_value(script),"style":result_value(style)}
    }));

    let identity = json!({
        "scenario":kind.id(),"worker":contract.worker,"functions":contract.functions,
        "source_sha256":source_sha256,"compose_sha256":compose_sha256,"canvas_id":canvas_id,
        "canvas_source_sha256":crate::artifact::sha256_bytes(updated_source.as_bytes()),"console_manifest":manifest,
    });
    let browser = if ready && console_delivery {
        capture_browser(
            context,
            kind,
            console_port.context("Console delivery omitted HTTP port")?,
            &identity,
        )
        .await?
    } else {
        json!({"passed":false,"status":"blocked","reason":format!("Not verified: ready={ready}, console={console_delivery}"),"captures":[]})
    };
    let browser_blocked = browser["status"] == "blocked";
    checks.insert("browser_interaction".into(), json!({"passed":browser["passed"],"status":if browser_blocked {"blocked"} else if browser["passed"] == true {"passed"} else {"failed"},"reason":browser["reason"],"observed":browser["interaction"]}));

    checks.insert("canvas_initial".into(), json!({
        "passed":canvas_initial_ok,
        "reason":if canvas_initial_ok {"Canvas created and read the exact initial projection"} else {"Canvas identity or initial source did not match"},
        "expected_source":source,
        "observed":{"create":result_value(canvas),"get":result_value(first_get)}
    }));
    if browser_blocked {
        checks.insert(
            "canvas_update".into(),
            json!({
                "passed":false,"status":"blocked",
                "reason":"Not verified: the browser was technically unavailable"
            }),
        );
    } else {
        let second_get = if let Some(id) = &canvas_id {
            let get = common::invoke(context.client(), "canvas::get", json!({"id":id})).await;
            ensure_canvas_read(&get, id, "read browser-updated Canvas record")?;
            get
        } else {
            Err(anyhow::anyhow!("candidate omitted canvas_id"))
        };
        let canvas_update_ok = second_get.as_ref().ok().is_some_and(|value| {
            value["id"] == canvas_id.as_deref().unwrap_or_default()
                && value["source"] == updated_source
        });
        checks.insert("canvas_update".into(), json!({
            "passed":canvas_update_ok,
            "reason":if canvas_update_ok {"The live editor updated the same Canvas id to the exact edited projection"} else {"Browser-driven Canvas update or stable identity did not match"},
            "expected_source":updated_source,"observed":result_value(second_get)
        }));
    }

    let (primary, branch, invalid, health, direct, _) = match kind {
        Kind::Form => form_probes(context, &contract).await?,
        Kind::Machine => machine_probes(context, &contract).await?,
    };
    let (primary_ok, branch_ok, invalid_ok) =
        domain_results(kind, &primary, &branch, &invalid, &health, &direct);
    checks.insert("domain_primary".into(), json!({"passed":primary_ok,"reason":if primary_ok {"primary domain path matches the oracle"} else {"primary domain path differs from the oracle"},"observed":result_value(primary)}));
    checks.insert("domain_branch".into(), json!({"passed":branch_ok,"reason":if branch_ok {"edited domain path matches the oracle"} else {"edited domain path differs from the oracle"},"observed":result_value(branch)}));
    let invalid_reason = match (kind, invalid_ok) {
        (Kind::Form, true) => "unknown work types, edits, and non-object values were rejected and the Environment edit persisted",
        (Kind::Form, false) => "form rejection or Environment-edit persistence failed",
        (Kind::Machine, true) => "all state/event pairs matched, invalid pairs and the unknown edit were rejected, and Cancel persisted",
        (Kind::Machine, false) => "state/event matrix, unknown-edit rejection, or Cancel persistence failed",
    };
    checks.insert("invalid_inputs".into(), json!({"passed":invalid_ok,"reason":invalid_reason,"observed":{"invalid":result_value(invalid),"health":result_value(health),"direct":result_value(direct)}}));

    let mut files = serde_json::Map::new();
    insert_text_file(
        &mut files,
        "screenshots/captures.json",
        &serde_json::to_string_pretty(
            &json!({"identity":identity,"viewport":{"width":1280,"height":900},"captures":browser["captures"],"url":browser["url"]}),
        )?,
    );
    for name in ["before", "after", "canvas", "narrow_dark"] {
        if let Some(data) = browser[name]["data"].as_str() {
            insert_binary_file(
                &mut files,
                &format!("screenshots/{name}.png"),
                &base64::engine::general_purpose::STANDARD.decode(data)?,
            );
        }
    }
    let evidence_ok = browser["page_evidence"] == true
        && files.contains_key("screenshots/before.png")
        && files.contains_key("screenshots/after.png")
        && files.contains_key("screenshots/canvas.png")
        && files.contains_key("screenshots/narrow_dark.png")
        && source_sha256.is_some()
        && compose_sha256.is_some();
    checks.insert("evidence_complete".into(), json!({"passed":evidence_ok,"status":if browser_blocked {"blocked"} else if evidence_ok {"passed"} else {"failed"},"reason":if browser_blocked {"Not verified: browser prerequisites failed"} else if evidence_ok {"Worker page and Canvas graph screenshots are identity-bound"} else {"Worker page or Canvas screenshot, or identity evidence, is incomplete"}}));
    common::name_unanswered_calls(&mut checks);
    Ok(json!({"identity":identity,"checks":checks,"files":files}))
}

async fn form_probes(
    context: &E2eContext,
    contract: &WorkerContract,
) -> Result<(
    Result<Value>,
    Result<Value>,
    Result<Value>,
    Result<Value>,
    Result<Value>,
    &'static str,
)> {
    let id = &contract.functions["preview"];
    let primary = common::invoke_candidate(context, id, json!({"values":{"title":"Login crashes","work_type":"feature","user_story":"As a user I can use passkeys","acceptance_criteria":"Passkey login succeeds"}})).await?;
    let branch = common::invoke_candidate(context, id, json!({"edit":"add_environment","values":{"title":"Login crashes","work_type":"bug","reproduction":"Open login","expected_behavior":"Dashboard opens","environment":"Chrome"}})).await?;
    let invalid =
        common::invoke_candidate(context, id, json!({"values":{"work_type":"chore"}})).await?;
    let health =
        common::invoke_candidate(context, id, json!({"values":{"work_type":"bug"}})).await?;
    let unknown_edit = common::invoke_candidate(context, id, json!({"edit":"unknown_edit","values":{"title":"x","work_type":"bug","reproduction":"x","expected_behavior":"x","environment":"x"}})).await?;
    let malformed_values = common::invoke_candidate(context, id, json!({"values":[]})).await?;
    let direct = rejection_results([
        ("unknown_edit", unknown_edit),
        ("malformed_values", malformed_values),
    ]);
    Ok((primary, branch, invalid, health, direct, form_source()))
}

async fn machine_probes(
    context: &E2eContext,
    contract: &WorkerContract,
) -> Result<(
    Result<Value>,
    Result<Value>,
    Result<Value>,
    Result<Value>,
    Result<Value>,
    &'static str,
)> {
    let id = &contract.functions["transition"];
    let primary =
        common::invoke_candidate(context, id, json!({"state":"queued","event":"start"})).await?;
    let branch = common::invoke_candidate(
        context,
        id,
        json!({"state":"running","event":"cancel","edit":"add_cancel"}),
    )
    .await?;
    let invalid =
        common::invoke_candidate(context, id, json!({"state":"queued","event":"pass"})).await?;
    let health =
        common::invoke_candidate(context, id, json!({"state":"running","event":"cancel"})).await?;
    let direct = machine_matrix_probes(context, id).await?;
    Ok((primary, branch, invalid, health, direct, machine_source()))
}

fn rejection_results<const N: usize>(entries: [(&str, Result<Value>); N]) -> Result<Value> {
    let mut passed = true;
    let mut observed = serde_json::Map::new();
    for (name, result) in entries {
        if result
            .as_ref()
            .err()
            .is_some_and(|error| !common::is_remote_failure(error))
        {
            return result.with_context(|| format!("invoke {name} rejection probe"));
        }
        passed &= result.as_ref().err().is_some_and(common::is_remote_failure);
        observed.insert(name.into(), result_value(result));
    }
    Ok(json!({"passed":passed,"observed":observed}))
}

async fn machine_matrix_probes(context: &E2eContext, id: &str) -> Result<Result<Value>> {
    let states = ["queued", "running", "passed", "failed", "cancelled"];
    let events = ["start", "pass", "fail", "retry", "cancel"];
    let mut passed = true;
    let mut observed = Vec::new();
    for state in states {
        for event in events {
            let expected = match (state, event) {
                ("queued", "start") => Some("running"),
                ("running", "pass") => Some("passed"),
                ("running", "fail") => Some("failed"),
                ("failed", "retry") => Some("queued"),
                ("running", "cancel") => Some("cancelled"),
                _ => None,
            };
            let result =
                common::invoke_candidate(context, id, json!({"state":state,"event":event})).await?;
            if result
                .as_ref()
                .err()
                .is_some_and(|error| !common::is_remote_failure(error))
            {
                return Ok(result.with_context(|| format!("invoke {state}/{event} matrix probe")));
            }
            let matches = match expected {
                Some(next) => result
                    .as_ref()
                    .ok()
                    .is_some_and(|value| value["state"] == next),
                None => result.as_ref().err().is_some_and(common::is_remote_failure),
            };
            passed &= matches;
            observed.push(json!({"state":state,"event":event,"expected":expected,"passed":matches,"result":result_value(result)}));
        }
    }
    let unknown_edit = common::invoke_candidate(
        context,
        id,
        json!({"state":"queued","event":"start","edit":"unknown_edit"}),
    )
    .await?;
    if unknown_edit
        .as_ref()
        .err()
        .is_some_and(|error| !common::is_remote_failure(error))
    {
        return Ok(unknown_edit.context("invoke unknown state-machine edit probe"));
    }
    let unknown_rejected = unknown_edit
        .as_ref()
        .err()
        .is_some_and(common::is_remote_failure);
    passed &= unknown_rejected;
    Ok(Ok(
        json!({"passed":passed,"matrix":observed,"unknown_edit":result_value(unknown_edit)}),
    ))
}

fn domain_results(
    kind: Kind,
    primary: &Result<Value>,
    branch: &Result<Value>,
    invalid: &Result<Value>,
    health: &Result<Value>,
    direct: &Result<Value>,
) -> (bool, bool, bool) {
    match kind {
        Kind::Form => {
            let matches = |result: &Result<Value>, visible: &[&str], missing: &[&str], submit| {
                result.as_ref().ok().is_some_and(|value| {
                    value["visible_fields"] == json!(visible)
                        && value["missing_required"] == json!(missing)
                        && value["can_submit"] == submit
                })
            };
            (
                matches(
                    primary,
                    &["title", "work_type", "user_story", "acceptance_criteria"],
                    &[],
                    true,
                ),
                matches(
                    branch,
                    &[
                        "title",
                        "work_type",
                        "reproduction",
                        "expected_behavior",
                        "environment",
                    ],
                    &[],
                    true,
                ),
                invalid
                    .as_ref()
                    .err()
                    .is_some_and(common::is_remote_failure)
                    && matches(
                        health,
                        &[
                            "title",
                            "work_type",
                            "reproduction",
                            "expected_behavior",
                            "environment",
                        ],
                        &["title", "reproduction", "expected_behavior", "environment"],
                        false,
                    )
                    && direct
                        .as_ref()
                        .ok()
                        .is_some_and(|value| value["passed"] == true),
            )
        }
        Kind::Machine => (
            primary
                .as_ref()
                .ok()
                .is_some_and(|value| value["state"] == "running"),
            branch
                .as_ref()
                .ok()
                .is_some_and(|value| value["state"] == "cancelled"),
            invalid
                .as_ref()
                .err()
                .is_some_and(common::is_remote_failure)
                && health
                    .as_ref()
                    .ok()
                    .is_some_and(|value| value["state"] == "cancelled")
                && direct
                    .as_ref()
                    .ok()
                    .is_some_and(|value| value["passed"] == true),
        ),
    }
}

fn form_source() -> &'static str {
    "flowchart TD\n  Intake --> Type{Work item}\n  Type -->|bug| Bug\n  Type -->|feature| Feature\n  Bug --> Ready\n  Feature --> Ready"
}

fn machine_source() -> &'static str {
    "stateDiagram-v2\n  [*] --> queued\n  queued --> running : start\n  running --> passed : pass\n  running --> failed : fail\n  failed --> queued : retry"
}

fn edited_source(kind: Kind) -> &'static str {
    match kind {
        Kind::Form => "flowchart TD\n  Intake --> Type{Work item}\n  Type -->|bug| Bug\n  Type -->|feature| Feature\n  Bug --> Environment\n  Environment --> Ready\n  Feature --> Ready",
        Kind::Machine => "stateDiagram-v2\n  [*] --> queued\n  queued --> running : start\n  running --> passed : pass\n  running --> failed : fail\n  failed --> queued : retry\n  running --> cancelled : cancel",
    }
}

async fn inspect_console(
    context: &E2eContext,
    contract: &WorkerContract,
    ready: bool,
) -> Result<(bool, Option<u16>, Value, Result<Value>, Result<Value>)> {
    let script = common::invoke_candidate(
        context,
        &contract.functions["ui-content"],
        json!({"path":contract.script_path()}),
    )
    .await?;
    let style = common::invoke_candidate(
        context,
        &contract.functions["ui-content"],
        json!({"path":contract.style_path()}),
    )
    .await?;
    let console_status = context.trigger_value("ade::status", json!({})).await;
    ensure_remote_or_success(&console_status, "inspect Console status")?;
    let port = console_status
        .as_ref()
        .ok()
        .and_then(|value| value["http_port"].as_u64())
        .and_then(|port| u16::try_from(port).ok());
    let mut manifest = Value::Null;
    if ready {
        for _ in 0..40 {
            let observed = context.trigger_value("ade::ui-manifest", json!({})).await;
            ensure_remote_or_success(&observed, "inspect Console UI manifest")?;
            manifest = observed.unwrap_or(Value::Null);
            if console_assets_ok(&manifest, contract) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let content_ok = script
        .as_ref()
        .ok()
        .and_then(|value| value["content"].as_str())
        .is_some_and(|text| !text.is_empty())
        && style
            .as_ref()
            .ok()
            .and_then(|value| value["content"].as_str())
            .is_some_and(|text| !text.is_empty());
    Ok((
        port.is_some() && console_assets_ok(&manifest, contract) && content_ok,
        port,
        manifest,
        script,
        style,
    ))
}

fn console_assets_ok(manifest: &Value, contract: &WorkerContract) -> bool {
    let expected = [
        (contract.script_path(), "script"),
        (contract.style_path(), "style"),
    ];
    let Some(assets) = manifest["assets"].as_array() else {
        return false;
    };
    let assets_ok = expected
        .iter()
        .chain(
            [
                ("canvas/page.js".to_string(), "script"),
                ("canvas/styles.css".to_string(), "style"),
                ("canvas/mermaid.js".to_string(), "script"),
            ]
            .iter(),
        )
        .all(|(path, kind)| {
            assets.iter().any(|asset| {
                asset["path"] == *path
                    && asset["kind"] == *kind
                    && asset["hash"].as_str().is_some_and(|hash| !hash.is_empty())
                    && asset["warnings"].as_array().is_some_and(Vec::is_empty)
            })
        });
    let worker_ok = manifest["workers"].as_array().is_some_and(|workers| {
        workers.iter().any(|worker| {
            worker["worker"] == contract.worker
                && worker["enabled"] == true
                && worker["assets"] == 2
        })
    });
    manifest["disabled"] == false && assets_ok && worker_ok
}

async fn capture_browser(
    context: &E2eContext,
    kind: Kind,
    port: u16,
    identity: &Value,
) -> Result<Value> {
    // `#/worker/<scope>/<page>` is the Console rendering one page alone: no tab
    // strip, chat or palette, and nothing changes in the operator's workspace.
    let worker = identity["worker"]
        .as_str()
        .context("visual Worker identity omitted its name")?;
    let url = format!(
        "http://127.0.0.1:{port}/#/worker/{worker}/{}",
        kind.page_id()
    );
    let started = context
        .trigger_value(
            "browser::sessions::start",
            json!({"incognito":true,"ttl_ms":300000}),
        )
        .await?;
    let session = started["session_id"]
        .as_str()
        .context("browser session omitted session_id")?
        .to_string();
    let result = capture_browser_session(context, kind, &session, &url, identity).await;
    let stopped = context
        .trigger_value("browser::sessions::stop", json!({"session_id":session}))
        .await
        .context("stop visual Worker browser session")?;
    common::settle_page_capture(
        result?,
        stopped["was_running"] == true,
        &url,
        common::browser_answers(
            context,
            &[
                ("browser::act", json!({"action":"press","key":"Tab"})),
                ("browser::history", json!({"action":"reload"})),
            ],
        ),
    )
    .await
}

/// `browser::navigate` answers only after the page's `load` event, which its CDP
/// client caps at 30 seconds. The Console page renders and runs well before
/// a still-pending resource lets `load` fire, so that overrun is recorded on the
/// navigation instead of failing the capture; the readiness checks that follow
/// decide whether the page is usable.
async fn navigate(context: &E2eContext, session: &str, url: &str) -> Result<Value> {
    tolerate_load_timeout(
        context
            .trigger_value(
                "browser::navigate",
                json!({"session_id":session,"url":url,"timeout_ms":30000}),
            )
            .await,
    )
}

/// Worker and Canvas pages are hash routes of the same Console document, so
/// moving between them is a same-document change with no `load` to wait for.
async fn route(context: &E2eContext, session: &str, url: &str) -> Result<Value> {
    context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"code":format!("location.href={};return location.href", serde_json::to_string(url)?)}),
        )
        .await
}

/// Navigating to the current hash URL is a same-document fragment navigation
/// that keeps the page as it is, so persistence is checked across a real reload.
async fn reload(context: &E2eContext, session: &str) -> Result<Value> {
    let reloaded = tolerate_load_timeout(
        context
            .trigger_value(
                "browser::history",
                json!({"session_id":session,"action":"reload"}),
            )
            .await,
    )?;
    Ok(json!({"ok":reloaded["moved"] == true || reloaded["timed_out"] == true,"reload":reloaded}))
}

fn tolerate_load_timeout(result: Result<Value>) -> Result<Value> {
    match result {
        Err(error) if is_load_timeout(&error) => {
            Ok(json!({"ok":true,"timed_out":true,"error":format!("{error:#}")}))
        }
        other => other,
    }
}

fn is_load_timeout(error: &anyhow::Error) -> bool {
    common::is_remote_failure(error) && format!("{error:#}").contains("Request timed out")
}

async fn exercise_keyboard_edit(context: &E2eContext, kind: Kind, session: &str) -> Result<Value> {
    let (edit_selector, effect_text) = match kind {
        Kind::Form => ("[data-edit=\"add_environment\"]", "Environment"),
        Kind::Machine => ("[data-edit=\"add_cancel\"]", "cancelled"),
    };
    let edit_selector = serde_json::to_string(edit_selector)?;
    let prepared = context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"code":format!(r#"const selector={edit_selector};
const target=document.querySelector(selector);
const focusSelector='button,input,select,textarea,a[href],[tabindex]:not([tabindex="-1"])';
const control=target?.matches(focusSelector)?target:target?.querySelector(focusSelector);
const visible=e=>{{if(!e)return false;const r=e.getBoundingClientRect(),s=getComputedStyle(e);return r.width>0&&r.height>0&&s.display!=='none'&&s.visibility!=='hidden'}};
const focusable=[...document.querySelectorAll(focusSelector)].filter(e=>visible(e)&&!e.disabled&&e.tabIndex>=0);
const index=focusable.indexOf(control);
if(index<0)return {{prepared:false,reason:'edit control is not in the keyboard tab order'}};
if(index>0)focusable[index-1].focus();
else{{document.body.dataset.harnessTemporaryTabindex=`value:${{document.body.getAttribute('tabindex')??'missing'}}`;document.body.tabIndex=-1;document.body.focus()}}
return {{prepared:index===0?document.activeElement===document.body:document.activeElement===focusable[index-1],target_tag:control.tagName.toLowerCase(),tab_index:control.tabIndex}};"#)}),
        )
        .await?;
    if prepared["result"]["prepared"] != true {
        return Ok(json!({"passed":false,"preparation":prepared["result"]}));
    }
    let tab = context
        .trigger_value(
            "browser::act",
            json!({"session_id":session,"action":"press","key":"Tab"}),
        )
        .await?;
    let focused = context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"code":format!(r#"const target=document.querySelector({edit_selector});
const focused=!!target&&(document.activeElement===target||target.contains(document.activeElement));
const restore=document.body.dataset.harnessTemporaryTabindex;
if(restore){{const value=restore.slice(6);if(value==='missing')document.body.removeAttribute('tabindex');else document.body.setAttribute('tabindex',value);delete document.body.dataset.harnessTemporaryTabindex}}
return {{focused,active_tag:document.activeElement?.tagName?.toLowerCase()??null}};"#)}),
        )
        .await?;
    if focused["result"]["focused"] != true {
        return Ok(
            json!({"passed":false,"preparation":prepared["result"],"tab":tab,"focus":focused["result"]}),
        );
    }
    let effect_text = serde_json::to_string(effect_text)?;
    let effect_before = context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"code":format!(r#"return document.querySelector('[data-testid="canvas-source"]')?.textContent?.includes({effect_text}) === true"#)}),
        )
        .await?;
    if effect_before["result"] == true {
        return Ok(
            json!({"passed":false,"reason":"keyboard edit effect was already present before the key press","preparation":prepared["result"],"tab":tab,"focus":focused["result"],"effect_before":true}),
        );
    }
    // Enter activates a button; a checkbox, radio or switch ignores it by design and toggles on Space.
    let mut presses = Vec::new();
    let mut effect = Value::Null;
    for key in ["Enter", "Space"] {
        let press = if key == "Enter" {
            context
                .trigger_value(
                    "browser::act",
                    json!({"session_id":session,"action":"press","key":key}),
                )
                .await?
        } else {
            // shortcut: browser::act press has no space bar, so the page gets the key events and a native control its click; press "Space" once the browser worker accepts it.
            context
                .trigger_value(
                    "browser::execute",
                    json!({"session_id":session,"code":SPACE_KEY}),
                )
                .await?
        };
        presses.push(json!({"key":key,"press":press,"simulated":key == "Space"}));
        effect = context
            .trigger_value(
                "browser::execute",
                json!({"session_id":session,"timeout_ms":10000,"code":format!(r#"return await (async()=>{{
const expected={effect_text};
for(let i=0;i<100;i++){{const e=document.querySelector('[data-testid="canvas-source"]');if(e?.textContent?.includes(expected))return true;await new Promise(r=>setTimeout(r,50))}}
return false;
}})();"#)}),
            )
            .await?;
        if effect["result"] == true {
            break;
        }
    }
    Ok(
        json!({"passed":effect["result"] == true,"preparation":prepared["result"],"tab":tab,"focus":focused["result"],"presses":presses,"effect_before":effect_before["result"],"effect_observed":effect["result"]}),
    )
}

/// What a space bar does to the focused control: keydown to it, keyup to
/// whatever has focus then, and the click a native button, checkbox or radio
/// gets when focus is on it after both and neither was cancelled.
const SPACE_KEY: &str = r#"const e=document.activeElement,init={key:' ',code:'Space',keyCode:32,which:32,bubbles:true,cancelable:true};
const down=e.dispatchEvent(new KeyboardEvent('keydown',init)),t=document.activeElement,up=t.dispatchEvent(new KeyboardEvent('keyup',init));
if(t===e&&document.activeElement===e&&(e instanceof HTMLButtonElement||(e instanceof HTMLInputElement&&['checkbox','radio','button','submit','reset','image'].includes(e.type)))&&down&&up)e.click();
return {active_tag:e.tagName.toLowerCase(),keyup_tag:t.tagName.toLowerCase(),cancelled:!(down&&up)};"#;

fn keyboard_passed(keyboard: &Value) -> bool {
    keyboard["passed"] == true
        && keyboard["focus"]["focused"] == true
        && keyboard["effect_before"] == false
        && keyboard["effect_observed"] == true
}

fn theme_passed(appearance: &Value) -> bool {
    appearance["passed"] == true
        && appearance["theme_changed"] == true
        && appearance["light"]["usable"] == true
        && appearance["dark"]["usable"] == true
}

fn browser_failure_reason(parts: &[(&str, bool)], edit_error: Option<&str>) -> String {
    let failed: Vec<_> = parts
        .iter()
        .filter(|(_, passed)| !passed)
        .map(|(name, _)| *name)
        .collect();
    let mut reason = format!("Failed: {}", failed.join("; "));
    // The page edit is the last part, so its error text ends the line.
    if let Some(error) = edit_error {
        let error: String = error.replace(['\r', '\n'], " ").chars().take(160).collect();
        reason.push_str(&format!(" ({error})"));
    }
    reason
}

/// The outer error is infrastructure: the browser could not size its window or
/// load the Console. The inner result is the page phase, settled by the caller.
async fn capture_browser_session(
    context: &E2eContext,
    kind: Kind,
    session: &str,
    url: &str,
    identity: &Value,
) -> Result<Result<Value>> {
    context
        .trigger_value(
            "browser::resize",
            json!({"session_id":session,"width":1280,"height":900}),
        )
        .await?;
    let navigation = navigate(context, session, url).await?;
    if navigation["ok"] != true {
        return Ok(Ok(
            json!({"passed":false,"reason":format!("Worker Console page could not be rendered: {navigation}"),"captures":[],"url":url}),
        ));
    }
    Ok(capture_browser_page(context, kind, session, url, identity, navigation).await)
}

async fn capture_browser_page(
    context: &E2eContext,
    kind: Kind,
    session: &str,
    url: &str,
    identity: &Value,
    navigation: Value,
) -> Result<Value> {
    context.trigger_value("browser::execute", json!({"session_id":session,"timeout_ms":30000,"code":r#"return await (async()=>{for(let i=0;i<200;i++){if(document.querySelector('[data-testid="domain-result"]'))return true;await new Promise(r=>setTimeout(r,50));}return false})();"#})).await?;
    let before_state = inspect_ui(context, kind, session, "initial").await?;
    let before = common::screenshot_png(context, session).await?;
    let domain_function = identity["functions"][kind.domain_operation()]
        .as_str()
        .context("visual Worker identity omitted its domain function")?;
    let canvas_function = identity["functions"]["canvas"]
        .as_str()
        .context("visual Worker identity omitted its Canvas function")?;
    context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"code":format!(r#"return (()=>{{
window.__harnessRpc={{requests:[],results:[],invalid:0,sequence:0}};
window.__harnessOriginalWebSocketSend=WebSocket.prototype.send;
window.__harnessOriginalMessageData=Object.getOwnPropertyDescriptor(MessageEvent.prototype,'data');
window.__harnessSeenRpcEvents=new WeakSet;
const expected=new Set([{},{}]),observe=(data,expectedType)=>{{if(typeof data!=='string')return;try{{const message=JSON.parse(data);if(!expected.has(message.function_id)||typeof message.invocation_id!=='string'||message.type!==expectedType)return;const base={{type:message.type,invocation_id:message.invocation_id,function_id:message.function_id,sequence:++window.__harnessRpc.sequence}};if(message.type==='invokefunction')window.__harnessRpc.requests.push({{...base,data:message.data}});if(message.type==='invocationresult')window.__harnessRpc.results.push({{...base,...('result'in message?{{result:message.result}}:{{}}),...('error'in message?{{error:message.error}}:{{}})}})}}catch{{window.__harnessRpc.invalid++}}}};
WebSocket.prototype.send=function(data){{observe(data,'invokefunction');return window.__harnessOriginalWebSocketSend.call(this,data)}};
Object.defineProperty(MessageEvent.prototype,'data',{{configurable:true,get(){{const data=window.__harnessOriginalMessageData.get.call(this);if(this.isTrusted&&this.target instanceof WebSocket&&!window.__harnessSeenRpcEvents.has(this)){{window.__harnessSeenRpcEvents.add(this);observe(data,'invocationresult')}}return data}}}});
return true;
}})();"#, serde_json::to_string(domain_function)?, serde_json::to_string(canvas_function)?)}),
        )
        .await?;
    let keyboard = exercise_keyboard_edit(context, kind, session).await?;
    let interaction_code = match kind {
        Kind::Form => {
            r#"return await (async()=>{
const wait=async f=>{for(let i=0;i<100;i++){const v=f();if(v)return v;await new Promise(r=>setTimeout(r,50))}return null};
const visible=e=>!!e&&e.getBoundingClientRect().width>20&&getComputedStyle(e).visibility!=='hidden'&&getComputedStyle(e).display!=='none';
const result=()=>document.querySelector('[data-testid="domain-result"]');
const ready=v=>result()?.dataset.canSubmit===String(v);
const set=(e,v)=>{const p=Object.getOwnPropertyDescriptor(Object.getPrototypeOf(e),'value');if(!p?.set)return false;p.set.call(e,v);e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}));return true};
const choose=async value=>{
  const pick=document.querySelector('[data-testid="work-type"]');if(!pick)return false;
  if(pick.tagName==='SELECT')set(pick,value);
  else {
    const radio=[...pick.querySelectorAll('input[type="radio"]')].find(e=>e.value.toLowerCase()===value||[...e.labels].some(l=>l.textContent.trim().toLowerCase()===value));
    const segment=radio||[...pick.querySelectorAll('button,[role="radio"]')].find(e=>e.textContent.trim().toLowerCase()===value);
    if(segment)segment.click();
    else {
      pick.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true,cancelable:true,pointerId:1,pointerType:'mouse',isPrimary:true,button:0,buttons:1}));
      const option=await wait(()=>[...document.querySelectorAll('[role="option"],[role="menuitemradio"]')].find(e=>e.textContent.trim().toLowerCase().startsWith(value)));
      if(!option)return false;
      option.dispatchEvent(new PointerEvent('pointerup',{bubbles:true,cancelable:true,pointerId:1,pointerType:'mouse',isPrimary:true,button:0}));
      option.click();
    }
  }
  return !!await wait(()=>value==='feature'?visible(document.querySelector('[data-testid="user-story"]')):visible(document.querySelector('[data-testid="reproduction"]')));
};
const feature=await choose('feature')&&!visible(document.querySelector('[data-testid="reproduction"]'))&&visible(document.querySelector('[data-testid="acceptance-criteria"]'));
const partial=!!await wait(()=>ready(false)&&visible(document.querySelector('[data-testid="validation-message"]'))&&document.querySelector('[data-testid="validation-message"]')?.textContent?.trim());
const bug=await choose('bug')&&!visible(document.querySelector('[data-testid="user-story"]'))&&visible(document.querySelector('[data-testid="expected-behavior"]'));
if(!visible(document.querySelector('[data-testid="environment"]')))document.querySelector('[data-edit="add_environment"]')?.click();
const environment=await wait(()=>visible(document.querySelector('[data-testid="environment"]')));
const fields=[['title','Login crashes'],['reproduction','Open login'],['expected-behavior','Dashboard opens'],['environment','Chrome']];
for(const [id,value] of fields){const field=document.querySelector(`[data-testid="${id}"]`);if(!field||!set(field,value))return {error:`missing editable ${id}`}}
const complete=!!await wait(()=>ready(true));
const field=document.querySelector('[data-testid="environment"]');set(field,'');
const cleared=!!await wait(()=>ready(false));set(field,'Chrome');
const restored=!!await wait(()=>ready(true));
return feature&&partial&&bug&&environment&&complete&&cleared&&restored?{feature,partial,bug,edited:true,complete,cleared,restored}:{error:'branch visibility, validation, edited field, or recovery failed',feature,partial,bug,environment:!!environment,complete,cleared,restored};
})();"#
        }
        Kind::Machine => {
            r#"return await (async()=>{
const state=()=>document.querySelector('[data-testid="current-state"]')?.textContent?.trim();
const history=()=>document.querySelector('[data-testid="history"]')?.textContent?.trim()||'';
const wait=async expected=>{for(let i=0;i<100;i++){if(state()===expected)return true;await new Promise(r=>setTimeout(r,50))}return false};
const enabled=async event=>{for(let i=0;i<100;i++){const b=document.querySelector(`[data-event="${event}"]`);if(b&&!b.disabled&&b.getAttribute('aria-disabled')!=='true')return b;await new Promise(r=>setTimeout(r,50))}return null};
const click=async(event,expected)=>{const b=await enabled(event);if(!b)return false;b.click();return wait(expected)};
const invalid=document.querySelector('[data-event="pass"]');const before=history();invalid?.click();
const guarded=!!invalid&&(invalid.disabled||invalid.getAttribute('aria-disabled')==='true')&&state()==='queued'&&history()===before;
const pass=await click('start','running')&&await click('pass','passed')&&history()!==before;
document.querySelector('[data-testid="reset"]')?.click();await wait('queued');
const retry=await click('start','running')&&await click('fail','failed')&&await click('retry','queued');
if(!document.querySelector('[data-event="cancel"]'))document.querySelector('[data-edit="add_cancel"]')?.click();
const edited=!!await (async()=>{for(let i=0;i<100;i++){if(document.querySelector('[data-event="cancel"]'))return true;await new Promise(r=>setTimeout(r,50))}return false})();
const started=edited&&await click('start','running');
const cancel=started&&await click('cancel','cancelled');
const recorded=history().toLowerCase().includes('cancel');
return guarded&&pass&&retry&&cancel&&recorded?{guarded,pass,retry,cancel,recorded}:{error:'transition guard, CI paths, edit, or history failed',guarded,pass,retry,cancel,recorded};
})();"#
        }
    };
    let interaction = context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"timeout_ms":30000,"code":interaction_code}),
        )
        .await?;
    let worker_rpc = context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"code":r#"return (()=>{const rpc=window.__harnessRpc??{requests:[],results:[],invalid:0};if(window.__harnessOriginalWebSocketSend)WebSocket.prototype.send=window.__harnessOriginalWebSocketSend;if(window.__harnessOriginalMessageData)Object.defineProperty(MessageEvent.prototype,'data',window.__harnessOriginalMessageData);delete window.__harnessRpc;delete window.__harnessOriginalWebSocketSend;delete window.__harnessOriginalMessageData;delete window.__harnessSeenRpcEvents;return rpc})();"#}),
        )
        .await?;
    let after_state = inspect_ui(context, kind, session, "edited").await?;
    let after = common::screenshot_png(context, session).await?;
    let expected_canvas_id = serde_json::to_string(&identity["canvas_id"])?;
    let open_canvas = context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"timeout_ms":30000,"code":format!(r#"return await (async()=>{{
const expected={expected_canvas_id};
const button=document.querySelector('[data-testid="open-canvas"]');
const visible=!!button&&button.getBoundingClientRect().width>20&&button.getBoundingClientRect().height>20;
const sameId=button?.dataset.canvasId===expected;
let opened=null;const original=window.open;window.open=u=>{{opened=String(u);return null}};
try{{if(visible&&sameId)button.click();for(let i=0;i<50&&!opened;i++)await new Promise(r=>setTimeout(r,100))}}finally{{window.open=original}}
const url=opened?new URL(opened,location.href).href:null;
let path='',context=null;
try{{const hash=url?new URL(url).hash:'';const q=hash.indexOf('?');path=q<0?hash:hash.slice(0,q);context=q<0?null:JSON.parse(new URLSearchParams(hash.slice(q+1)).get('context'))}}catch{{}}
return {{visible,same_id:sameId,url,canvas_route:/^#\/worker\/[^/]+\/canvas$/.test(path),context_canvas_id:context?.canvasId??null}};
}})();"#)}),
        )
        .await?;
    let canvas_url = open_canvas["result"]["url"].as_str().map(str::to_string);
    let opens_canvas = open_canvas["result"]["canvas_route"] == true
        && open_canvas["result"]["context_canvas_id"] == identity["canvas_id"];
    let on_canvas = canvas_url.as_deref().filter(|_| opens_canvas);
    // The Canvas page is the stack's own: a step that fails on it loses its SDK
    // error type, so it is never charged to the candidate page.
    let stack_page = |error: anyhow::Error| match on_canvas {
        Some(_) => anyhow!("{error:#}"),
        None => error,
    };
    let graph = match on_canvas {
        Some(canvas_url) => {
            // Sent from the candidate's page, so it keeps its SDK error type.
            route(context, session, canvas_url).await?;
            // Since canvas 0.2.6 the Canvas page shows the diagram as a picture, so
            // the label is found by its pixels: the picture drawn with the label
            // and without it, at the size and place the page shows it. A stack may
            // still declare an older Canvas, whose page holds the SVG itself.
            // shortcut: waits 1.5 s for the picture to draw itself in (1.32 s today), read the wait from the picture's animations if the Canvas worker lengthens it.
            context
                .trigger_value(
                    "browser::execute",
                    json!({"session_id":session,"timeout_ms":30000,"code":format!(r#"return await (async()=>{{
const label={};
const colorCanvas=document.createElement('canvas');colorCanvas.width=colorCanvas.height=1;const colorContext=colorCanvas.getContext('2d',{{willReadFrequently:true}});
const rgba=value=>{{colorContext.clearRect(0,0,1,1);colorContext.fillStyle='rgba(0,0,0,0)';colorContext.fillStyle=value;colorContext.fillRect(0,0,1,1);return [...colorContext.getImageData(0,0,1,1).data].map((v,i)=>i===3?v/255:v)}};
const composite=(front,back)=>{{const alpha=front[3]+back[3]*(1-front[3]);return alpha?[0,1,2].map(i=>(front[i]*front[3]+back[i]*back[3]*(1-front[3]))/alpha).concat(alpha):[0,0,0,0]}};
const background=element=>{{const layers=[];for(let node=element;node instanceof Element;node=node.parentElement)layers.push(rgba(getComputedStyle(node).backgroundColor));let color=getComputedStyle(document.documentElement).colorScheme==='dark'?[0,0,0,1]:[255,255,255,1];for(const layer of layers.reverse())color=composite(layer,color);return color}};
const luminance=color=>{{const channels=color.slice(0,3).map(v=>{{v/=255;return v<=.04045?v/12.92:Math.pow((v+.055)/1.055,2.4)}});return .2126*channels[0]+.7152*channels[1]+.0722*channels[2]}};
const contrast=(a,b)=>(Math.max(luminance(a),luminance(b))+.05)/(Math.min(luminance(a),luminance(b))+.05);
const opacity=target=>{{let value=1;for(let node=target;node instanceof Element;node=node.parentElement)value*=Number(getComputedStyle(node).opacity);return value}};
const pictured=async picture=>{{
  const box=picture.getBoundingClientRect(),width=Math.round(box.width),height=Math.round(box.height);
  if(!width||!height||!picture.src.startsWith('data:image/svg+xml,'))return false;
  const svg=new DOMParser().parseFromString(decodeURIComponent(picture.src.slice(picture.src.indexOf(',')+1)),'image/svg+xml');
  const still=svg.createElementNS('http://www.w3.org/2000/svg','style');still.textContent='*{{animation:none!important}}';svg.documentElement.append(still);
  const back=background(picture),alpha=opacity(picture);
  const pixels=async()=>{{
    const image=await new Promise(done=>{{const image=new Image();image.onload=()=>done(image);image.onerror=()=>done(null);image.src='data:image/svg+xml,'+encodeURIComponent(new XMLSerializer().serializeToString(svg))}});
    if(!image)return null;
    const canvas=document.createElement('canvas');canvas.width=width;canvas.height=height;const context=canvas.getContext('2d',{{willReadFrequently:true}});
    context.fillStyle=`rgb(${{back.slice(0,3).join(',')}})`;context.fillRect(0,0,width,height);context.globalAlpha=alpha;context.drawImage(image,0,0,width,height);
    return context.getImageData(0,0,width,height).data;
  }};
  const shown=await pixels();
  for(const e of svg.querySelectorAll('text,tspan,foreignObject *'))if((e.textContent||'').includes(label)&&![...e.children].some(child=>(child.textContent||'').includes(label))){{e.style?.setProperty('fill','transparent','important');e.style?.setProperty('color','transparent','important')}}
  const blank=await pixels();
  if(!shown||!blank)return false;
  for(let p=0;p<shown.length;p+=4){{
    if(shown[p]===blank[p]&&shown[p+1]===blank[p+1]&&shown[p+2]===blank[p+2])continue;
    if(contrast([shown[p],shown[p+1],shown[p+2]],[blank[p],blank[p+1],blank[p+2]])<3)continue;
    const x=p/4%width,y=Math.floor(p/4/width);
    if(document.elementFromPoint(box.left+(x+.5)*box.width/width,box.top+(y+.5)*box.height/height)===picture)return true;
  }}
  return false;
}};
const end=Date.now()+20000;
do{{
  const graph=document.querySelector('[data-iii-ui="canvas"] [aria-label^="diagram preview"] svg');
  const labels=graph?[...graph.querySelectorAll('text,tspan,foreignObject *')].filter(e=>(e.textContent||'').includes(label)&&![...e.children].some(child=>(child.textContent||'').includes(label))):[];
  const painted=labels.some(e=>{{const range=document.createRange();range.selectNodeContents(e);const r=range.getBoundingClientRect(),s=getComputedStyle(e),root=graph.getBoundingClientRect(),alpha=opacity(e);if(r.width<=0||r.height<=0||r.left<root.left||r.right>root.right||r.top<root.top||r.bottom>root.bottom||s.display==='none'||s.visibility==='hidden'||alpha<=0)return false;for(let node=e.parentElement;node&&node!==graph;node=node.parentElement){{const style=getComputedStyle(node);if(/hidden|clip|scroll|auto/.test(`${{style.overflow}} ${{style.overflowX}} ${{style.overflowY}}`)){{const clip=node.getBoundingClientRect();if(r.left<clip.left||r.right>clip.right||r.top<clip.top||r.bottom>clip.bottom)return false}}}}const hit=[.1,.5,.9].some(x=>[.1,.5,.9].some(y=>{{const top=document.elementFromPoint(r.left+r.width*x,r.top+r.height*y);return top===e||e.contains(top)}}));if(!hit)return false;const bg=background(e),fg=rgba(s.fill&&s.fill!=='none'?s.fill:s.color);fg[3]*=alpha;return fg[3]>0&&contrast(composite(fg,bg),bg)>=3}});
  const picture=document.querySelector('[data-iii-ui="canvas"] [aria-label^="diagram preview"] img');
  if(painted||picture?.complete&&picture.naturalWidth>0&&await pictured(picture)){{
    await new Promise(r=>setTimeout(r,1500));
    return {{rendered_graph:true,graph_label:label,label_painted:true}};
  }}
  await new Promise(r=>setTimeout(r,100));
}}while(Date.now()<end);
return {{rendered_graph:false,label_painted:false}};
}})();"#, serde_json::to_string(if kind == Kind::Form { "Environment" } else { "cancelled" })?)}),
                )
                .await
                .map_err(stack_page)?["result"]
                .clone()
        }
        None => json!({"rendered_graph":false}),
    };
    let canvas = common::screenshot_png(context, session)
        .await
        .map_err(stack_page)?;
    route(context, session, url).await.map_err(stack_page)?;
    let reload = reload(context, session).await?;
    let reloaded_state = if reload["ok"] == true {
        inspect_ui(context, kind, session, "reloaded").await?
    } else {
        json!({"passed":false,"reason":"Console page did not reload"})
    };
    let persisted_canvas_id = context
        .trigger_value(
            "browser::execute",
            // The reloaded page reads its Canvas id back from the Worker, so wait for it.
            json!({"session_id":session,"timeout_ms":30000,"code":format!("return await (async()=>{{for(let i=0;i<100;i++){{if(document.querySelector('[data-testid=\"open-canvas\"]')?.dataset.canvasId === {expected_canvas_id})return true;await new Promise(r=>setTimeout(r,100))}}return false}})();")}),
        )
        .await?;
    context
        .trigger_value(
            "browser::resize",
            json!({"session_id":session,"width":480,"height":900}),
        )
        .await?;
    let mobile = context
        .trigger_value(
            "browser::execute",
            json!({"session_id":session,"timeout_ms":30000,"code":r#"return await (async()=>{
const domain=document.querySelector('[data-testid="domain-result"]');
const control=document.querySelector('[data-testid="work-type"],[data-testid="reset"]');
const pane=domain?.closest('[data-workspace-pane-id]')??document.documentElement;
pane?.scrollIntoView({block:'nearest',inline:'nearest'});
const canvas=document.createElement('canvas');canvas.width=canvas.height=1;
const context=canvas.getContext('2d',{willReadFrequently:true});
const rgba=value=>{context.clearRect(0,0,1,1);context.fillStyle='rgba(0,0,0,0)';context.fillStyle=value;context.fillRect(0,0,1,1);return [...context.getImageData(0,0,1,1).data].map((v,i)=>i===3?v/255:v)};
const composite=(front,back)=>{const alpha=front[3]+back[3]*(1-front[3]);return alpha?[0,1,2].map(i=>(front[i]*front[3]+back[i]*back[3]*(1-front[3]))/alpha).concat(alpha):[0,0,0,0]};
const background=element=>{const layers=[];for(let node=element;node instanceof Element;node=node.parentElement)layers.push(rgba(getComputedStyle(node).backgroundColor));const scheme=getComputedStyle(document.documentElement).colorScheme;let color=scheme==='dark'?[0,0,0,1]:[255,255,255,1];for(const layer of layers.reverse())color=composite(layer,color);return color};
const luminance=color=>{const channels=color.slice(0,3).map(v=>{v/=255;return v<=.04045?v/12.92:Math.pow((v+.055)/1.055,2.4)});return .2126*channels[0]+.7152*channels[1]+.0722*channels[2]};
const contrast=(foreground,background)=>{const a=luminance(foreground),b=luminance(background);return (Math.max(a,b)+.05)/(Math.min(a,b)+.05)};
const visible=e=>{if(!e)return false;const r=e.getBoundingClientRect(),s=getComputedStyle(e);return r.width>20&&r.height>0&&s.display!=='none'&&s.visibility!=='hidden'};
const style=e=>{const computed=getComputedStyle(e),bg=background(e),fg=composite(rgba(computed.color),bg);return {visible:visible(e),contrast:Number(contrast(fg,bg).toFixed(2)),signature:[computed.color,computed.backgroundColor,computed.borderTopColor,computed.boxShadow,bg.slice(0,3).map(Math.round).join(',')].join('|')}};
const settle=async()=>{const elements=new Set([domain,control].flatMap(e=>{const chain=[];for(let node=e;node instanceof Element;node=node.parentElement)chain.push(node);return chain}));const transitions=[...elements].flatMap(e=>e.getAnimations({subtree:false})).filter(a=>typeof CSSTransition==='undefined'||a instanceof CSSTransition);await Promise.race([Promise.all(transitions.map(a=>a.finished.catch(()=>{}))),new Promise(resolve=>setTimeout(resolve,2000))]);await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame)};
const apply=async theme=>{document.documentElement.dataset.theme=theme;await settle();const samples=[domain,control].map(style);return {theme,usable:samples.every(sample=>sample.visible&&sample.contrast>=3),samples}};
const light=await apply('light');
const dark=await apply('dark');
const bounds=pane?.getBoundingClientRect();
const fits=e=>{if(!e||!bounds)return false;const r=e.getBoundingClientRect(),s=getComputedStyle(e);return r.width>20&&r.left>=bounds.left-1&&r.right<=bounds.right+1&&s.display!=='none'&&s.visibility!=='hidden'};
const themeChanged=light.samples.some((sample,index)=>sample.signature!==dark.samples[index].signature);
return {passed:!!pane&&pane.scrollWidth<=pane.clientWidth+1&&document.documentElement.scrollWidth<=document.documentElement.clientWidth+1&&[domain,control].every(fits)&&light.usable&&dark.usable&&themeChanged&&document.documentElement.dataset.theme==='dark',viewport_width:innerWidth,pane_width:pane?.clientWidth,pane_scroll_width:pane?.scrollWidth,theme:document.documentElement.dataset.theme,theme_changed:themeChanged,light,dark};
})();"#}),
        )
        .await?;
    let narrow_dark = common::screenshot_png(context, session).await?;
    let canvas_evidence_ok = open_canvas["result"]["visible"] == true
        && open_canvas["result"]["same_id"] == true
        && opens_canvas
        && graph["rendered_graph"] == true;
    let page_evidence =
        browser_evidence_complete([&before, &after, &canvas, &narrow_dark], canvas_evidence_ok);
    let parts = [
        ("opening the painted Canvas graph", canvas_evidence_ok),
        (
            "Console layout or state before the edit",
            before_state["passed"] == true,
        ),
        (
            "Console layout or state after the edit",
            after_state["passed"] == true,
        ),
        (
            "Console layout or state after reload",
            reloaded_state["passed"] == true,
        ),
        (
            "reload persistence of the Canvas id",
            persisted_canvas_id["result"] == true,
        ),
        ("keyboard action", keyboard_passed(&keyboard)),
        (
            "narrow layout or theme check",
            theme_passed(&mobile["result"]),
        ),
        (
            "matched Worker RPC",
            visual_worker_rpc_observed(
                &worker_rpc["result"],
                domain_function,
                canvas_function,
                identity["canvas_id"].as_str().unwrap_or_default(),
                edited_source(kind),
                kind,
            ),
        ),
        ("page edit", interaction["result"].get("error").is_none()),
    ];
    let passed = parts.iter().all(|(_, passed)| *passed);
    let captures = json!([
        {"id":"before","caption":format!("The {} page alone in the Console before editing",kind.page_id()),"url":url,"status":"captured","screenshot":"before.png","session_id":session,"identity":identity,"sha256":before["sha256"]},
        {"id":"after","caption":format!("The {} page alone in the Console after editing",kind.page_id()),"url":url,"status":"captured","screenshot":"after.png","session_id":session,"identity":identity,"sha256":after["sha256"]},
        {"id":"canvas","caption":"The edited graph rendered by the Canvas page the Worker opened","url":canvas_url,"status":"captured","screenshot":"canvas.png","session_id":session,"identity":identity,"sha256":canvas["sha256"]},
        {"id":"narrow_dark","caption":format!("The {} page after reload in a narrow dark Console",kind.page_id()),"url":url,"status":"captured","screenshot":"narrow_dark.png","session_id":session,"identity":identity,"sha256":narrow_dark["sha256"]}
    ]);
    Ok(
        json!({"passed":passed,"page_evidence":page_evidence,"reason":if passed {"Worker page delegated domain actions, persisted its edit, passed keyboard and theme checks, and opened a painted Canvas graph".to_string()} else {browser_failure_reason(&parts, interaction["result"]["error"].as_str())},"url":url,"captures":captures,"before":before,"after":after,"canvas":canvas,"narrow_dark":narrow_dark,"navigation":{"initial":navigation,"reload":reload},"interaction":{"domain":interaction["result"],"worker_rpc":worker_rpc["result"],"keyboard":keyboard,"open_canvas_action":open_canvas["result"],"canvas_graph":graph,"initial":before_state,"edited":after_state,"reloaded":reloaded_state,"persisted_canvas_id":persisted_canvas_id["result"],"mobile":mobile["result"]}}),
    )
}

fn visual_worker_rpc_observed(
    rpc: &Value,
    domain_function: &str,
    canvas_function: &str,
    canvas_id: &str,
    edited_source: &str,
    kind: Kind,
) -> bool {
    let matched = |function_id: &str,
                   after_sequence: Option<u64>,
                   accept_request: &dyn Fn(&Value) -> bool,
                   accept_result: &dyn Fn(&Value) -> bool| {
        rpc["requests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|request| {
                let request_sequence = request["sequence"].as_u64()?;
                if request["type"] != "invokefunction"
                    || request["function_id"] != function_id
                    || !request["invocation_id"].is_string()
                    || after_sequence.is_some_and(|sequence| request_sequence <= sequence)
                    || !accept_request(request)
                {
                    return None;
                }
                rpc["results"]
                    .as_array()?
                    .iter()
                    .filter_map(|result| {
                        let result_sequence = result["sequence"].as_u64()?;
                        (result_sequence > request_sequence
                            && result["type"] == "invocationresult"
                            && result["invocation_id"] == request["invocation_id"]
                            && result["function_id"] == function_id
                            && result.get("error").is_none()
                            && accept_result(result))
                        .then_some((request_sequence, result_sequence))
                    })
                    .min()
            })
            .collect::<Vec<_>>()
    };
    let domain_edit = matched(
        domain_function,
        None,
        &|request| request["data"]["edit"] == kind.edit(),
        &|result| result["result"].is_object(),
    );
    let canvas_edit = matched(
        canvas_function,
        None,
        &|request| {
            request["data"]["edit"] == kind.edit()
                && (request["data"].get("canvas_id").is_none()
                    || request["data"]["canvas_id"] == canvas_id)
        },
        &|result| {
            result["result"]["canvas_id"] == canvas_id
                && result["result"]["source"] == edited_source
        },
    );
    domain_edit
        .into_iter()
        .chain(canvas_edit)
        .any(|(_, edit_result_sequence)| match kind {
            Kind::Form => !matched(
                domain_function,
                Some(edit_result_sequence),
                &|request| request["data"]["values"]["work_type"] == "bug",
                &|result| {
                    result["result"]["visible_fields"]
                        .as_array()
                        .is_some_and(|fields| fields.iter().any(|field| field == "environment"))
                },
            )
            .is_empty(),
            Kind::Machine => !matched(
                domain_function,
                Some(edit_result_sequence),
                &|request| {
                    request["data"]["state"] == "running" && request["data"]["event"] == "cancel"
                },
                &|result| result["result"]["state"] == "cancelled",
            )
            .is_empty(),
        })
}

fn browser_evidence_complete(screenshots: [&Value; 4], canvas_evidence_ok: bool) -> bool {
    canvas_evidence_ok
        && screenshots
            .iter()
            .all(|capture| capture["data"].is_string())
}

async fn inspect_ui(context: &E2eContext, kind: Kind, session: &str, phase: &str) -> Result<Value> {
    let code = format!(
        r#"const phase={};
const visible=e=>{{if(!e)return false;const r=e.getBoundingClientRect(),s=getComputedStyle(e);return r.width>20&&r.height>0&&r.bottom>0&&r.right>0&&r.top<innerHeight&&r.left<innerWidth&&s.display!=='none'&&s.visibility!=='hidden'}};
const seen=e=>{{e?.scrollIntoView({{block:'nearest',inline:'nearest'}});return visible(e)}};
const domain=document.querySelector('[data-testid="domain-result"]'),error=document.querySelector('[data-testid="error"]');
const routeOk=location.hash.startsWith('#/worker/')&&!!domain;
const state=document.querySelector('[data-testid="current-state"]')?.textContent?.trim()||'';
const environment=document.querySelector('[data-testid="environment"]');
const branchOk={} ? (phase==='initial' ? !environment : phase==='edited' ? seen(environment) : true) : (phase==='initial' ? state==='queued' : phase==='edited' ? state==='cancelled' : state==='queued'||state==='cancelled');
const noOverflow=document.documentElement.scrollWidth<=document.documentElement.clientWidth+1;
const domainVisible=seen(domain),errorText=error?.textContent?.trim()||'';
return {{passed:routeOk&&domainVisible&&branchOk&&noOverflow&&!errorText,route_ok:routeOk,state,branch_ok:branchOk,no_horizontal_overflow:noOverflow,domain_visible:domainVisible,error_text:errorText}};"#,
        serde_json::to_string(phase)?,
        if kind == Kind::Form { "true" } else { "false" },
    );
    let mut observed = Value::Null;
    for _ in 0..100 {
        let value = context
            .trigger_value(
                "browser::execute",
                json!({"session_id":session,"code":code,"timeout_ms":30000}),
            )
            .await?;
        observed = value["result"].clone();
        if observed["passed"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(observed)
}

fn evaluate_evidence(kind: Kind, evidence: &Value) -> ObjectiveEvaluation {
    assessment::build_evaluation(kind.assessments().iter().copied().map(|spec| {
        if evidence["checks"][spec.id()]["status"] == "blocked" {
            spec.unverified(reason(evidence, spec.id()))
        } else {
            spec.full_or_zero(passed(evidence, spec.id()), reason(evidence, spec.id()))
        }
    }))
}

async fn prepare_workspace(kind: Kind, run_id: &str) -> Result<()> {
    let root = workspace_root(kind, run_id);
    remove_workspace(kind, &root)?;
    fs::create_dir_all(root.join("src"))?;
    let contract = WorkerContract::new(kind, run_id);
    fs::write(
        root.join("worker-compose.yaml"),
        candidate_compose(&contract, &compose_namespace()),
    )?;
    fs::write(root.join("README.md"), format!(
        "# {} task\n\nThe scenario prompt is authoritative. Build the run-scoped Worker `{}` here. Domain behavior belongs to this Worker; use canvas::validate/create/get/update only for its Mermaid projection. The Harness provided worker-compose.yaml here and owns its lifecycle.\n\nThe installed `@iii-dev/console-ui` package is the exact component and build API. Use its `buildWorkerUi` driver for `ui/page.tsx` and scoped `ui/styles.css`, and serve the built assets from `dist/ui`.\n",
        if kind == Kind::Form { "Form Flow Builder" } else { "State Machine Canvas" }, contract.worker
    ))?;
    // Embedded: a released runner has no source tree to read them from.
    for (name, content) in [
        (
            "package.json",
            &include_bytes!("../../tests/fixtures/visual-worker/package.json")[..],
        ),
        (
            "package-lock.json",
            &include_bytes!("../../tests/fixtures/visual-worker/package-lock.json")[..],
        ),
    ] {
        fs::write(root.join(name), content)?;
    }
    let mut install = Command::new("npm");
    install
        .args([
            "ci",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--prefer-offline",
        ])
        .current_dir(&root)
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(120), install.output())
        .await
        .context("materialize pinned Worker dependencies timed out after 120 seconds")??;
    if !output.status.success() {
        bail!(
            "could not materialize pinned Worker dependencies: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

// Compose derives `<namespace>-<container>` as the configuration id and refuses
// one over 64 characters, which a long campaign group namespace reaches; the
// run-scoped worker name is already unique and short, so name it explicitly.
// The Worker keeps iii telemetry off even under a daemon that has it on.
fn candidate_compose(contract: &WorkerContract, namespace: &str) -> String {
    format!(
        "namespace: {namespace}\ncontainers:\n  {worker}:\n    worker: path://.\n    config_name: {worker}\n    environment:\n      III_TELEMETRY_ENABLED: \"false\"\n    scripts:\n      run: npm start\n",
        worker = contract.worker
    )
}

fn compose_namespace() -> String {
    std::env::var("III_NAMESPACE").unwrap_or_else(|_| "default".into())
}

async fn cleanup_workspace(context: &E2eContext, kind: Kind, run_id: &str) -> Result<()> {
    let root = workspace_root(kind, run_id);
    let compose = root.join("worker-compose.yaml");
    fs::create_dir_all(&root)?;
    match fs::remove_file(&compose) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::write(
        &compose,
        candidate_compose(&WorkerContract::new(kind, run_id), &compose_namespace()),
    )?;
    context
        .trigger_value("compose::down", json!({"file":compose}))
        .await
        .context("stop run-scoped visual Worker")?;
    super::common::kill_processes_under(&root).await;
    if let Ok(canvas_id) = fs::read_to_string(root.join(".harness-e2e/canvas-id")) {
        let canvas_id = canvas_id.trim();
        if !canvas_id.is_empty() {
            let deleted =
                common::invoke(context.client(), "canvas::delete", json!({"id":canvas_id})).await;
            ensure_remote_or_success(&deleted, "delete run-owned Canvas record")?;
        }
    }
    remove_workspace(kind, &root)
}

/// The run's short id, shared by the Worker name and the workspace path so the
/// prompt never shows two near-identical ids the agent could swap.
fn run_token(run_id: &str) -> String {
    let token: String = run_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(14)
        .collect();
    if token.is_empty() {
        "run".to_owned()
    } else {
        token
    }
}

fn workspace_root(kind: Kind, run_id: &str) -> PathBuf {
    let base = std::env::var_os("HARNESS_E2E_RUN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    fs::canonicalize(&base)
        .unwrap_or(base)
        .join("scenario-workspaces")
        .join(format!("{}-{}", kind.id(), run_token(run_id)))
}

fn remove_workspace(kind: Kind, root: &Path) -> Result<()> {
    let parent = root.parent().context("workspace path has no parent")?;
    let name = root
        .file_name()
        .and_then(OsStr::to_str)
        .context("workspace path has no name")?;
    if parent.file_name() != Some(OsStr::new("scenario-workspaces"))
        || !name.starts_with(&format!("{}-", kind.id()))
    {
        bail!("refusing to remove workspace outside the scenario-owned base");
    }
    match fs::remove_dir_all(root) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn directory_sha256(root: &Path) -> Result<String> {
    fn collect(root: &Path, directory: &Path, files: &mut Vec<String>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_symlink() {
                bail!(
                    "candidate source fingerprint rejects symlink {}",
                    path.display()
                );
            }
            if entry.file_type()?.is_dir() {
                if !matches!(
                    entry.file_name().to_str(),
                    Some("node_modules" | ".git" | ".iii" | "target" | ".harness-e2e")
                ) {
                    collect(root, &path, files)?;
                }
            } else if entry.file_type()?.is_file() {
                files.push(
                    path.strip_prefix(root)?
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
                if files.len() > 256 {
                    bail!("candidate source fingerprint exceeds 256 files");
                }
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(root, root, &mut files)?;
    files.sort();
    let mut bytes = Vec::new();
    let mut total = 0_u64;
    for relative in files {
        let content = fs::read(root.join(&relative))?;
        total = total.saturating_add(content.len() as u64);
        if total > 8 * 1024 * 1024 {
            bail!("candidate source fingerprint exceeds 8 MiB");
        }
        bytes.extend_from_slice(relative.as_bytes());
        bytes.push(b'\n');
        bytes.extend_from_slice(
            crate::artifact::sha256_bytes(&content)
                .trim_start_matches("sha256:")
                .as_bytes(),
        );
        bytes.push(b'\n');
    }
    Ok(crate::artifact::sha256_bytes(&bytes))
}

/// The id the runner reads to see whether the Canvas worker answers.
const CANVAS_PROBE_ID: &str = "harness-e2e-liveness";

/// The candidate's Canvas handler calls canvas::, so a projection that brought
/// no canvas_id (silence, a rejection, an answer without one) is the
/// candidate's only when the Canvas worker still serves a read to the runner.
/// The probe reads one id, so its work does not grow with the shared store.
async fn settle_canvas_projection(
    canvas: Result<Value>,
    canvas_probe: impl std::future::Future<Output = Result<Value>>,
) -> Result<Result<Value>> {
    if !matches!(&canvas, Ok(value) if value["canvas_id"].is_string()) {
        ensure_canvas_read(
            &canvas_probe.await,
            CANVAS_PROBE_ID,
            "check Canvas worker after a candidate Canvas projection without a canvas_id",
        )?;
    }
    Ok(canvas)
}

/// A `canvas::get` the runner sends answered when it returned a record or
/// Canvas said that `id` is unknown. Any other error, whatever its code, is
/// the Canvas worker's or its state backend's, never the candidate's: a lost
/// state backend also says "not found", about its own function.
// shortcut: reads Canvas's "canvas '<id>' not found" wording, so a reworded miss counts as infrastructure; match a dedicated code once Canvas answers with one.
fn ensure_canvas_read(result: &Result<Value>, id: &str, action: &str) -> Result<()> {
    if let Err(error) = result {
        let missing = matches!(
            error.downcast_ref::<iii_sdk::errors::Error>(),
            Some(iii_sdk::errors::Error::Remote { code, message, .. })
                if code == "invocation_failed"
                    && message.contains(&format!("canvas '{id}' not found"))
        );
        if !missing {
            bail!("{action} infrastructure failure: {error:#}");
        }
    }
    Ok(())
}

fn ensure_remote_or_success(result: &Result<Value>, action: &str) -> Result<()> {
    if let Err(error) = result {
        if !common::is_remote_failure(error) {
            bail!("{action} infrastructure failure: {error:#}");
        }
    }
    Ok(())
}

fn result_value(result: Result<Value>) -> Value {
    match result {
        Ok(value) => json!({"ok":true,"value":common::bounded_value(value)}),
        Err(error) => json!({"ok":false,"error":format!("{error:#}")}),
    }
}

fn passed(evidence: &Value, id: &str) -> bool {
    evidence["checks"][id]["passed"] == true
}
fn reason(evidence: &Value, id: &str) -> String {
    evidence["checks"][id]["reason"]
        .as_str()
        .unwrap_or("check did not produce a reason")
        .into()
}

fn insert_text_file(files: &mut serde_json::Map<String, Value>, name: &str, text: &str) {
    let bytes = text.as_bytes();
    files.insert(name.into(),json!({"encoding":"utf8","content":text,"size_bytes":bytes.len(),"sha256":crate::artifact::sha256_bytes(bytes)}));
}

fn insert_binary_file(files: &mut serde_json::Map<String, Value>, name: &str, bytes: &[u8]) {
    files.insert(name.into(),json!({"encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode(bytes),"size_bytes":bytes.len(),"sha256":crate::artifact::sha256_bytes(bytes)}));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_canvas_projection_without_an_id_is_the_candidates_only_when_the_canvas_worker_answers(
    ) {
        use iii_sdk::errors::Error as Sdk;
        let sdk = |error: Sdk| Err::<Value, _>(anyhow::Error::new(error).context("sent"));
        let coded = |code: &str, message: &str| Sdk::Remote {
            code: code.into(),
            message: message.into(),
            stacktrace: None,
        };
        let remote = |message: &str| sdk(coded("invocation_failed", message));
        let silence = || sdk(Sdk::Timeout).context(format!("canvas {} twice", common::UNANSWERED));

        let stack_faults = || {
            [
                Sdk::Timeout,
                Sdk::NotConnected,
                // Canvas is not registered, or dropped while the read was in flight.
                coded(
                    "function_not_found",
                    "Function canvas::get not found in namespace default.",
                ),
                coded("invocation_stopped", "Invocation stopped"),
                // Canvas answers, but its own state backend does not.
                coded(
                    "invocation_failed",
                    "handler error: state::get failed: invocation timed out",
                ),
                // Canvas 0.2.1 with the state worker stopped, verbatim.
                coded(
                    "invocation_failed",
                    "handler error: state::get failed: remote error (function_not_found): Function state::get not found in namespace default.",
                ),
                // A miss, but for an id the runner did not ask for.
                coded(
                    "invocation_failed",
                    "handler error: canvas 'other' not found — canvas::list shows the stored ids",
                ),
            ]
        };
        let answers = |id: &str| {
            [
                remote(&format!(
                    "handler error: canvas '{id}' not found — canvas::list shows the stored ids"
                )),
                Ok(json!({})),
            ]
        };

        // Silence, a rejection and an answer without a canvas_id can each be the
        // candidate passing on a Canvas outage.
        let rejection = || remote("handler error: canvas::create failed");
        let no_id = || Ok(json!({"source":"x"}));
        let without_canvas_id: [&dyn Fn() -> Result<Value>; 3] = [&silence, &rejection, &no_id];
        for candidate in without_canvas_id {
            let text = |result: Result<Value>| result.map_err(|error| format!("{error:#}"));
            for stack_gone in stack_faults() {
                let outcome = settle_canvas_projection(candidate(), async { sdk(stack_gone) });
                assert!(
                    format!("{:#}", outcome.await.unwrap_err()).contains("infrastructure failure")
                );
            }
            for answered in answers(CANVAS_PROBE_ID) {
                let charged = settle_canvas_projection(candidate(), async { answered }).await;
                assert_eq!(text(charged.unwrap()), text(candidate()));
            }
        }
        // The runner's reads of the candidate's record follow the same rule.
        for stack_fault in stack_faults() {
            let read = ensure_canvas_read(&sdk(stack_fault), "c1", "read candidate Canvas record");
            assert!(format!("{:#}", read.unwrap_err()).contains("infrastructure failure"));
        }
        for answered in answers("c1") {
            ensure_canvas_read(&answered, "c1", "read candidate Canvas record").unwrap();
        }
        // A projection that brought a canvas_id never runs the probe.
        let projected = json!({"canvas_id":"c1"});
        let settled =
            settle_canvas_projection(Ok(projected.clone()), async { panic!("probe ran") });
        assert_eq!(settled.await.unwrap().unwrap(), projected);
    }

    #[test]
    fn harness_places_candidate_compose_in_the_worker_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("worker");
        fs::create_dir(&root).unwrap();
        let contract = WorkerContract::new(Kind::Form, "attempt");
        fs::write(
            root.join("worker-compose.yaml"),
            candidate_compose(&contract, "scenario-test"),
        )
        .unwrap();

        let yaml: Value =
            serde_yaml::from_str(&fs::read_to_string(root.join("worker-compose.yaml")).unwrap())
                .unwrap();
        assert_eq!(yaml["namespace"], "scenario-test");
        assert_eq!(yaml["containers"].as_object().unwrap().len(), 1);
        assert_eq!(yaml["containers"][&contract.worker]["worker"], "path://.");
        assert_eq!(
            yaml["containers"][&contract.worker]["config_name"],
            contract.worker.as_str()
        );
        assert_eq!(
            yaml["containers"][&contract.worker]["environment"]["III_TELEMETRY_ENABLED"],
            "false"
        );
        assert_eq!(
            yaml["containers"][&contract.worker]["scripts"]["run"],
            "npm start"
        );
        assert!(yaml.get("engine").is_none());
    }

    #[test]
    fn workspace_path_shows_the_worker_token_not_the_full_run_id() {
        let run_id = "e07fc075f06c4e0ba72daf06bcea24ec";
        for kind in [Kind::Form, Kind::Machine] {
            let worker = WorkerContract::new(kind, run_id).worker;
            let token = worker.rsplit('_').next().unwrap();
            let root = workspace_root(kind, run_id);
            let name = root.file_name().unwrap().to_str().unwrap();
            assert_eq!(name, format!("{}-{token}", kind.id()));
            // The prompt shows this path; a longer id there is copied into the Worker name.
            assert!(!name.contains(run_id));
        }
    }

    #[test]
    fn both_contracts_are_run_scoped_and_score_one_hundred() {
        for kind in [Kind::Form, Kind::Machine] {
            let first = WorkerContract::new(kind, "run-a");
            let second = WorkerContract::new(kind, "run-b");
            assert_ne!(first.worker, second.worker);
            assert!(first
                .functions
                .values()
                .all(|id| id.starts_with(&first.worker)));
            let spec = scenario_spec(kind, "run-a");
            spec.validate().unwrap();
            assert_eq!(
                spec.criteria
                    .iter()
                    .map(|item| u16::from(item.weight))
                    .sum::<u16>(),
                100
            );
        }
    }

    #[test]
    fn the_prompt_tells_strict_functions_to_set_aside_the_injected_caller_id() {
        for kind in [Kind::Form, Kind::Machine] {
            let prompt = scenario_spec(kind, "run-a").prompt;
            assert!(
                prompt.contains("iii injects `_caller_worker_id`"),
                "{kind:?}"
            );
            assert!(
                prompt.contains("keep rejecting unknown business fields"),
                "{kind:?}"
            );
        }
    }

    /// The Canvas checks compare source byte for byte, so the prompt states
    /// the whole edited flowchart rather than describing the change.
    #[test]
    fn the_form_prompt_states_the_exact_edited_flowchart() {
        let prompt = scenario_spec(Kind::Form, "run-a").prompt;
        for source in [form_source(), edited_source(Kind::Form)] {
            let shown = format!("`{}`", source.replace('\n', "\\n"));
            assert!(prompt.contains(&shown), "{shown}");
        }
    }

    #[test]
    fn only_a_remote_load_timeout_is_tolerated_on_navigation() {
        let remote = |message: &str| {
            anyhow::Error::new(iii_sdk::errors::Error::Remote {
                code: "invocation_failed".into(),
                message: message.into(),
                stacktrace: None,
            })
            .context("invoke browser::navigate")
        };
        assert!(is_load_timeout(&remote(
            "handler error: navigation failed: Request timed out."
        )));
        assert!(!is_load_timeout(&remote("unknown session_id")));
        assert!(!is_load_timeout(
            &anyhow::Error::new(iii_sdk::errors::Error::Timeout)
                .context("invoke browser::navigate")
        ));
    }

    #[test]
    fn browser_evidence_requires_keyboard_activation_and_two_usable_themes() {
        let keyboard = json!({
            "passed": true,
            "focus": {"focused": true},
            "effect_before": false,
            "effect_observed": true
        });
        let appearance = json!({
            "passed": true,
            "theme_changed": true,
            "light": {"usable": true},
            "dark": {"usable": true}
        });
        assert!(keyboard_passed(&keyboard) && theme_passed(&appearance));

        let mut mouse_only = keyboard.clone();
        mouse_only["focus"]["focused"] = false.into();
        assert!(!keyboard_passed(&mouse_only));

        let mut fixed_light = appearance.clone();
        fixed_light["theme_changed"] = false.into();
        assert!(!theme_passed(&fixed_light));

        let mut effect_already_present = keyboard.clone();
        effect_already_present["effect_before"] = true.into();
        assert!(!keyboard_passed(&effect_already_present));
    }

    #[test]
    fn a_failed_page_edit_is_named_with_its_error() {
        assert_eq!(
            browser_failure_reason(
                &[("keyboard action", false), ("page edit", false)],
                Some("missing editable expected-behavior")
            ),
            "Failed: keyboard action; page edit (missing editable expected-behavior)"
        );
    }

    #[test]
    fn failed_browser_parts_are_named_in_order() {
        let parts = [("a", false), ("b", true), ("c", false), ("page edit", true)];
        assert_eq!(browser_failure_reason(&parts, None), "Failed: a; c");
    }

    #[test]
    fn a_failed_page_edit_without_an_error_text_is_only_named() {
        assert_eq!(
            browser_failure_reason(&[("a", false), ("page edit", false)], None),
            "Failed: a; page edit"
        );
    }

    #[test]
    fn a_page_edit_error_is_one_line_of_at_most_160_characters() {
        let error = format!("é\r\n{}", "x".repeat(200));
        assert_eq!(
            browser_failure_reason(&[("page edit", false)], Some(&error)),
            format!("Failed: page edit (é  {})", "x".repeat(157))
        );
    }

    #[test]
    fn blocked_browser_preserves_domain_and_canvas_scores() {
        let checks=Kind::Form.assessments().iter().map(|spec| {
            let blocked=matches!(spec.id(),"canvas_update"|"browser_interaction"|"evidence_complete");
            (spec.id().to_string(),json!({"passed":!blocked,"status":if blocked{"blocked"}else{"evaluated"},"reason":"probe"}))
        }).collect::<serde_json::Map<_,_>>();
        let evaluation = evaluate_evidence(Kind::Form, &json!({"checks":checks}));
        assert_eq!(evaluation.completion, None);
        assert_eq!(
            evaluation
                .awards
                .iter()
                .filter_map(|award| award.awarded)
                .sum::<u8>(),
            75
        );
        assert!(evaluation
            .awards
            .iter()
            .filter(|award| matches!(
                award.id.as_str(),
                "canvas_update" | "browser_interaction" | "evidence_complete"
            ))
            .all(|award| award.awarded.is_none()));
    }

    #[test]
    fn screenshots_and_interaction_score_independently() {
        let screenshot = json!({"data":"png"});
        let screenshots = [&screenshot, &screenshot, &screenshot, &screenshot];
        assert!(browser_evidence_complete(screenshots, true));
        assert!(!browser_evidence_complete(screenshots, false));
        let missing_screenshot = json!({});
        assert!(!browser_evidence_complete(
            [&screenshot, &missing_screenshot, &screenshot, &screenshot],
            true,
        ));

        for (browser, evidence, expected_browser, expected_evidence) in
            [(false, true, 0, 5), (true, false, 10, 0)]
        {
            let checks = Kind::Form
                .assessments()
                .iter()
                .map(|spec| {
                    let passed = match spec.id() {
                        "browser_interaction" => browser,
                        "evidence_complete" => evidence,
                        _ => true,
                    };
                    (
                        spec.id().to_string(),
                        json!({"passed":passed,"reason":"probe"}),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            let evaluation = evaluate_evidence(Kind::Form, &json!({"checks":checks}));
            for (id, expected) in [
                ("browser_interaction", expected_browser),
                ("evidence_complete", expected_evidence),
            ] {
                assert_eq!(
                    evaluation
                        .awards
                        .iter()
                        .find(|award| award.id == id)
                        .and_then(|award| award.awarded),
                    Some(expected)
                );
            }
        }
    }

    #[test]
    fn independent_oracles_cover_both_domain_branches() {
        let ok = Ok(
            json!({"visible_fields":["title","work_type","user_story","acceptance_criteria"],"missing_required":[],"can_submit":true}),
        );
        let branch = Ok(
            json!({"visible_fields":["title","work_type","reproduction","expected_behavior","environment"],"missing_required":[],"can_submit":true}),
        );
        let invalid = Err(anyhow::anyhow!(iii_sdk::errors::Error::Remote {
            code: "invalid_input".into(),
            message: "rejected".into(),
            stacktrace: None,
        }));
        let health = Ok(
            json!({"visible_fields":["title","work_type","reproduction","expected_behavior","environment"],"missing_required":["title","reproduction","expected_behavior","environment"],"can_submit":false}),
        );
        let direct = Ok(json!({"passed":true}));
        assert_eq!(
            domain_results(Kind::Form, &ok, &branch, &invalid, &health, &direct),
            (true, true, true)
        );
        let failed_direct = Ok(json!({"passed":false}));
        assert!(!domain_results(Kind::Form, &ok, &branch, &invalid, &health, &failed_direct).2);
        assert!(form_source().starts_with("flowchart TD"));
        assert!(machine_source().starts_with("stateDiagram-v2"));
    }

    #[test]
    fn test_visual_worker_eval_requires_matched_worker_rpc() {
        let function = "visual-worker::preview";
        let canvas = "visual-worker::canvas";
        let request = json!({"type":"invokefunction","invocation_id":"one","function_id":function,"sequence":1,"data":{"edit":"add_environment","values":{}}});
        let bug = json!({"type":"invokefunction","invocation_id":"bug","function_id":function,"sequence":3,"data":{"values":{"work_type":"bug"}}});
        let without_result =
            json!({"requests":[request.clone(),bug.clone()],"results":[],"invalid":1});
        assert!(!visual_worker_rpc_observed(
            &without_result,
            function,
            canvas,
            "canvas-one",
            edited_source(Kind::Form),
            Kind::Form
        ));
        let matched = json!({"requests":[request,bug],"results":[
            {"type":"invocationresult","invocation_id":"one","function_id":function,"sequence":2,"result":{"visible_fields":["title","work_type"]}},
            {"type":"invocationresult","invocation_id":"bug","function_id":function,"sequence":4,"result":{"visible_fields":["title","work_type","environment"]}}
        ],"invalid":1});
        for _ in 0..100 {
            assert!(visual_worker_rpc_observed(
                &matched,
                function,
                canvas,
                "canvas-one",
                edited_source(Kind::Form),
                Kind::Form
            ));
        }

        let canvas_request = json!({"type":"invokefunction","invocation_id":"edit","function_id":canvas,"sequence":1,"data":{"canvas_id":"canvas-one","edit":"add_environment"}});
        let canvas_result = json!({"type":"invocationresult","invocation_id":"edit","function_id":canvas,"sequence":2,"result":{"canvas_id":"canvas-one","source":edited_source(Kind::Form)}});
        let canvas_route = json!({"requests":[canvas_request,matched["requests"][1]],"results":[canvas_result,matched["results"][1]]});
        for _ in 0..100 {
            assert!(visual_worker_rpc_observed(
                &canvas_route,
                function,
                canvas,
                "canvas-one",
                edited_source(Kind::Form),
                Kind::Form
            ));
        }
        let mut wrong_canvas = canvas_route.clone();
        wrong_canvas["results"][0]["result"]["canvas_id"] = json!("other");
        assert!(!visual_worker_rpc_observed(
            &wrong_canvas,
            function,
            canvas,
            "canvas-one",
            edited_source(Kind::Form),
            Kind::Form
        ));
        let mut canned = canvas_route;
        canned["results"][0]["invocation_id"] = json!("wrong");
        assert!(!visual_worker_rpc_observed(
            &canned,
            function,
            canvas,
            "canvas-one",
            edited_source(Kind::Form),
            Kind::Form
        ));
        let mut wrong_source = matched.clone();
        wrong_source["requests"] = json!([
            {"type":"invokefunction","invocation_id":"canvas","function_id":canvas,"sequence":1,"data":{"canvas_id":"canvas-one","edit":"add_environment"}},
            wrong_source["requests"][1]
        ]);
        wrong_source["results"][0] = json!({"type":"invocationresult","invocation_id":"canvas","function_id":canvas,"sequence":2,"result":{"canvas_id":"canvas-one","source":"canned"}});
        assert!(!visual_worker_rpc_observed(
            &wrong_source,
            function,
            canvas,
            "canvas-one",
            edited_source(Kind::Form),
            Kind::Form
        ));
        let mut missing_sequence = matched.clone();
        missing_sequence["requests"][0]
            .as_object_mut()
            .unwrap()
            .remove("sequence");
        for _ in 0..100 {
            assert!(!visual_worker_rpc_observed(
                &missing_sequence,
                function,
                canvas,
                "canvas-one",
                edited_source(Kind::Form),
                Kind::Form
            ));
        }

        let before_and_after = json!({"requests":[
            {"type":"invokefunction","invocation_id":"before","function_id":function,"sequence":1,"data":{"values":{"work_type":"bug"}}},
            {"type":"invokefunction","invocation_id":"edit","function_id":function,"sequence":3,"data":{"edit":"add_environment"}},
            {"type":"invokefunction","invocation_id":"after","function_id":function,"sequence":5,"data":{"values":{"work_type":"bug"}}}
        ],"results":[
            {"type":"invocationresult","invocation_id":"before","function_id":function,"sequence":2,"result":{"visible_fields":["environment"]}},
            {"type":"invocationresult","invocation_id":"edit","function_id":function,"sequence":4,"result":{"visible_fields":["environment"]}},
            {"type":"invocationresult","invocation_id":"after","function_id":function,"sequence":6,"result":{"visible_fields":["environment"]}}
        ]});
        for _ in 0..100 {
            assert!(visual_worker_rpc_observed(
                &before_and_after,
                function,
                canvas,
                "canvas-one",
                edited_source(Kind::Form),
                Kind::Form
            ));
        }
        let only_before = json!({"requests":[before_and_after["requests"][0],before_and_after["requests"][1]],"results":[before_and_after["results"][0],before_and_after["results"][1]]});
        for _ in 0..100 {
            assert!(!visual_worker_rpc_observed(
                &only_before,
                function,
                canvas,
                "canvas-one",
                edited_source(Kind::Form),
                Kind::Form
            ));
        }
        let late_edit_result = json!({"requests":[
            {"type":"invokefunction","invocation_id":"edit","function_id":function,"sequence":1,"data":{"edit":"add_environment"}},
            {"type":"invokefunction","invocation_id":"bug","function_id":function,"sequence":2,"data":{"values":{"work_type":"bug"}}}
        ],"results":[
            {"type":"invocationresult","invocation_id":"bug","function_id":function,"sequence":3,"result":{"visible_fields":["environment"]}},
            {"type":"invocationresult","invocation_id":"edit","function_id":function,"sequence":4,"result":{}}
        ]});
        for _ in 0..100 {
            assert!(!visual_worker_rpc_observed(
                &late_edit_result,
                function,
                canvas,
                "canvas-one",
                edited_source(Kind::Form),
                Kind::Form
            ));
        }

        let transition = "visual-worker::transition";
        let machine_canvas = "visual-worker::canvas";
        let machine = json!({"requests":[
            {"type":"invokefunction","invocation_id":"edit","function_id":machine_canvas,"sequence":1,"data":{"canvas_id":"canvas-one","edit":"add_cancel"}},
            {"type":"invokefunction","invocation_id":"cancel","function_id":transition,"sequence":3,"data":{"state":"running","event":"cancel"}}
        ],"results":[
            {"type":"invocationresult","invocation_id":"edit","function_id":machine_canvas,"sequence":2,"result":{"canvas_id":"canvas-one","source":edited_source(Kind::Machine)}},
            {"type":"invocationresult","invocation_id":"cancel","function_id":transition,"sequence":4,"result":{"state":"cancelled"}}
        ]});
        for _ in 0..100 {
            assert!(visual_worker_rpc_observed(
                &machine,
                transition,
                machine_canvas,
                "canvas-one",
                edited_source(Kind::Machine),
                Kind::Machine
            ));
        }
        let mut domain_machine = machine.clone();
        domain_machine["requests"][0]["function_id"] = json!(transition);
        domain_machine["requests"][0]["data"] =
            json!({"state":"queued","event":"start","edit":"add_cancel"});
        domain_machine["results"][0] = json!({"type":"invocationresult","invocation_id":"edit","function_id":transition,"sequence":2,"result":{"state":"running"}});
        for _ in 0..100 {
            assert!(visual_worker_rpc_observed(
                &domain_machine,
                transition,
                machine_canvas,
                "canvas-one",
                edited_source(Kind::Machine),
                Kind::Machine
            ));
        }
        let mut no_edit = machine;
        no_edit["requests"][0]["data"]["edit"] = json!("other");
        assert!(!visual_worker_rpc_observed(
            &no_edit,
            transition,
            machine_canvas,
            "canvas-one",
            edited_source(Kind::Machine),
            Kind::Machine
        ));
    }
}
