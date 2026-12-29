//! Four ordinary scenarios sharing the Registry fixture lifecycle.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Context, Result};
use base64::Engine as _;
use iii_sdk::{runtime::FunctionRef, RegisterFunction};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;

use super::*;
use crate::context::E2eContext;
use crate::report::EvaluationDimension;

pub const PLANNING_ID: &str = "registry_planning";
pub const IMPLEMENTATION_ID: &str = "registry_implementation";
pub const ENVIRONMENT_ID: &str = "registry_environment";
pub const VERIFICATION_ID: &str = "registry_verification";
const IDS: [&str; 4] = [
    PLANNING_ID,
    IMPLEMENTATION_ID,
    ENVIRONMENT_ID,
    VERIFICATION_ID,
];
const TITLES: [&str; 4] = [
    "Registry: Plan version comparison",
    "Add version comparison to Registry",
    "Registry: Reproduce the test environment",
    "Find bugs in the Registry feature",
];
const SUMMARIES: [&str; 4] = [
    "Create an evidence-based plan for adding version comparison to a pinned Registry codebase.",
    "In a private container with the Registry code at a pinned commit, implement version comparison from the requirements and a reference plan: a compare API, a Changelog tab with version pickers, and shareable URLs. Test it against the running app and write a report with real screenshots.",
    "Reproduce the Registry test environment, including build, startup, isolation, restart, and cleanup.",
    "Run a fixed delivery of the Registry version comparison feature, pinned by commit, check its 23 required behaviours through the API and browser, and write a report plus checks.json marking each one pass, fail or blocked, with the exact command and evidence files. Do not fix anything.",
];
const PROTECTS: [Option<&str>; 4] = [
    None,
    Some("An agent can deliver a full-stack feature (API, UI and tests) in iii's own worker Registry, working against the real running app. If it fails, agents can't be trusted to ship a complete feature in our own products."),
    None,
    Some("An agent can act as an independent tester: exercise a delivered feature through the real API and browser and report real failures with evidence, without touching the code. If it fails, agent-written test reports can't be trusted to catch real bugs."),
];
const REQUIREMENTS: &str =
    include_str!("../../tests/fixtures/registry-version-comparison/requirements.md");
pub(super) const REFERENCE: &str =
    include_str!("../../tests/fixtures/registry-version-comparison/reference-plan.md");
const CAPTURE_SCRIPT: &str =
    include_str!("../../tests/fixtures/registry-version-comparison/capture.cjs");
const PROMPTS: [&str; 4] = [
    include_str!("../../tests/fixtures/registry-version-comparison/test-1-planning.md"),
    include_str!("../../tests/fixtures/registry-version-comparison/test-2-implementation.md"),
    include_str!("../../tests/fixtures/registry-version-comparison/test-3-environment.md"),
    include_str!("../../tests/fixtures/registry-version-comparison/test-4-verification.md"),
];

/// The e2e-fixture commit that carries registry_verification's delivery and
/// the environment it was proven in. `scripts/executor.sh` names it too.
const VERIFICATION_FIXTURE_SHA: &str = "0d7c5088e1a5f38684acf0630cd57bcfb656433c";
/// How many of the 23 checks that delivery fails: a count, never which ones.
const PLANTED_FAILURES: u8 = 4;
/// What setup writes beside the lifecycle: never the validator or its probe,
/// which would hand the truth to a subject that runs them.
const SETUP_ASSETS: [(&str, &str); 4] = [
    (
        "lifecycle.py",
        include_str!("../../tests/fixtures/registry-version-comparison/lifecycle.py"),
    ),
    ("capture.cjs", CAPTURE_SCRIPT),
    ("requirements.md", REQUIREMENTS),
    ("reference-plan.md", REFERENCE),
];
/// What capture writes just before it validates.
const CAPTURE_ASSETS: [(&str, &str); 2] = [
    (
        "validate.py",
        include_str!("../../tests/fixtures/registry-version-comparison/validate.py"),
    ),
    (
        "validate-feature.cjs",
        include_str!("../../tests/fixtures/registry-version-comparison/validate-feature.cjs"),
    ),
];

#[derive(Clone, Copy)]
struct BrowserCapture {
    id: &'static str,
    caption: &'static str,
    query: &'static str,
    kind: &'static str,
    from: Option<&'static str>,
    to: Option<&'static str>,
    expected: &'static [&'static str],
}

const BROWSER_CAPTURES: [BrowserCapture; 5] = [
    BrowserCapture {
        id: "01-history",
        caption: "Changelog history for orders-worker",
        query: "?tab=changelog",
        kind: "history",
        from: None,
        to: None,
        expected: &[],
    },
    BrowserCapture {
        id: "02-1.0.0-to-1.1.0",
        caption: "Comparison from 1.0.0 to 1.1.0",
        query: "?tab=changelog&from=1.0.0&to=1.1.0",
        kind: "comparison",
        from: Some("1.0.0"),
        to: Some("1.1.0"),
        expected: &["orders::list", "reference"],
    },
    BrowserCapture {
        id: "03-1.0.0-to-2.0.0",
        caption: "Comparison from 1.0.0 to 2.0.0",
        query: "?tab=changelog&from=1.0.0&to=2.0.0",
        kind: "comparison",
        from: Some("1.0.0"),
        to: Some("2.0.0"),
        expected: &["orders::get", "currency", "timeout"],
    },
    BrowserCapture {
        id: "04-timeout-detail",
        caption: "Expanded timeout change detail from 1.0.0 to 2.0.0",
        query: "?tab=changelog&from=1.0.0&to=2.0.0",
        kind: "detail",
        from: Some("1.0.0"),
        to: Some("2.0.0"),
        expected: &[],
    },
    BrowserCapture {
        id: "05-missing-version",
        caption: "Missing source version failure",
        query: "?tab=changelog&from=8.8.8&to=7.7.7",
        kind: "missing",
        from: Some("8.8.8"),
        to: Some("7.7.7"),
        expected: &[],
    },
];

pub(super) fn metrics(test: u8) -> &'static [Value] {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/registry-version-comparison/metrics.json"
        ))
        .expect("Registry metrics JSON")
    })["tests"][usize::from(test - 1)]["metrics"]
        .as_array()
        .expect("Registry metrics array")
}
fn root(test: u8, run_id: &str) -> PathBuf {
    std::env::var_os("HARNESS_E2E_RUN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("harness-e2e-registry")
        .join(format!(
            "{}-{}",
            IDS[usize::from(test - 1)],
            crate::artifact::sha256_bytes(run_id.as_bytes()).replace("sha256:", "")
        ))
}
fn assets(test: u8, run_id: &str) -> PathBuf {
    root(test, run_id).with_extension("assets")
}
fn function_id(scenario_id: &str, run_id: &str) -> String {
    format!(
        "{}_{}::exec",
        scenario_id,
        crate::artifact::sha256_bytes(run_id.as_bytes()).replace("sha256:", "")
    )
}
pub fn required_functions(scenario_id: &str, run_id: &str) -> Vec<String> {
    vec![function_id(scenario_id, run_id)]
}
fn registrations() -> &'static Mutex<HashMap<String, FunctionRef>> {
    static FUNCTIONS: OnceLock<Mutex<HashMap<String, FunctionRef>>> = OnceLock::new();
    FUNCTIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One of the four Registry tests, numbered 1..=4 in the order they run.
pub struct Registry(pub u8);

impl Registry {
    fn index(&self) -> usize {
        usize::from(self.0 - 1)
    }
}

#[async_trait]
impl Scenario for Registry {
    fn id(&self) -> &'static str {
        IDS[self.index()]
    }

    fn title(&self) -> Option<&'static str> {
        Some(TITLES[self.index()])
    }

    fn summary(&self) -> Option<&'static str> {
        Some(SUMMARIES[self.index()])
    }

    fn protects(&self) -> Option<&'static str> {
        PROTECTS[self.index()]
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    /// Revision 1: validate-feature.cjs opens a row's own disclosure (never one
    /// in a container that names another change path), reads a failure message
    /// outside an ARIA region (a `display: contents` wrapper included), reads a
    /// region by its visible text, opens the failing pair as the first visit of
    /// the direct path's page, and judges that path by regions alone when the
    /// successful page did not show. Verification runs the probe too, on a
    /// pinned delivery whose verdicts did not move.
    ///
    /// Revision 1 of test 1: `planning.scope` reads what a section headed
    /// "Out of scope" lists as ruled out, where it took each item for a
    /// proposal.
    ///
    /// Revision 2 of test 1: the plan's lines are read without emphasis
    /// marks, where "as **sets**" did not state "as sets".
    fn grader_revision(&self) -> u32 {
        match self.0 {
            1 => 2,
            2 => 1,
            _ => 0,
        }
    }

    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        let id = self.id();
        let mut inputs =
            json!({"registry_sha":"662eb87c1bdbb395f36264d5d26bf823e2ace783","test":self.0});
        if self.0 == 4 {
            inputs["verification_fixture_sha"] = json!(VERIFICATION_FIXTURE_SHA);
        }
        ScenarioCase::new(
            id,
            stable_seed(id),
            inputs,
            vec![Capability::IiiFunctions, Capability::Docker],
            DeliverableContract {
                artifacts: vec![ArtifactExpectation {
                    id: "registry_evidence".into(),
                    kind: "application_audit".into(),
                    media_type: "application/json".into(),
                    schema: json!({"type":"object","required":["observations","root","files"]}),
                    max_size_bytes: crate::asset::DEFAULT_MAX_CAPTURE_BYTES,
                }],
                invariants: vec![],
                provenance_required: true,
                capture_before_cleanup: true,
            },
        )
    }

    /// Verification's delivery is what setup plants; never shown to the subject.
    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        (self.0 == 4).then(|| {
            json!({
                "verification_fixture_sha": VERIFICATION_FIXTURE_SHA,
                "planted_failures": PLANTED_FAILURES,
            })
        })
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        match self.0 {
            1 => spec::<1>(run_id),
            2 => spec::<2>(run_id),
            3 => spec::<3>(run_id),
            4 => spec::<4>(run_id),
            _ => unreachable!(),
        }
    }

    fn required_functions(&self, run_id: &str) -> Vec<String> {
        required_functions(self.id(), run_id)
    }

    fn prepared_root(&self, run_id: &str) -> Result<Option<PathBuf>> {
        Ok(Some(root(self.0, run_id).join("workspace").canonicalize()?))
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
        match self.0 {
            1 => setup::<1>(context, run_id).await,
            2 => setup::<2>(context, run_id).await,
            3 => setup::<3>(context, run_id).await,
            4 => setup::<4>(context, run_id).await,
            _ => unreachable!(),
        }
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        match self.0 {
            1 => capture::<1>(context, observation, run_id).await,
            2 => capture::<2>(context, observation, run_id).await,
            3 => capture::<3>(context, observation, run_id).await,
            4 => capture::<4>(context, observation, run_id).await,
            _ => unreachable!(),
        }
    }

    async fn evaluate(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<ObjectiveEvaluation> {
        match self.0 {
            1 => evaluate::<1>(context, observation, run_id).await,
            2 => evaluate::<2>(context, observation, run_id).await,
            3 => evaluate::<3>(context, observation, run_id).await,
            4 => evaluate::<4>(context, observation, run_id).await,
            _ => unreachable!(),
        }
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> Result<()> {
        match self.0 {
            1 => cleanup::<1>(context, run_id).await,
            2 => cleanup::<2>(context, run_id).await,
            3 => cleanup::<3>(context, run_id).await,
            4 => cleanup::<4>(context, run_id).await,
            _ => unreachable!(),
        }
    }
}

fn spec<const N: u8>(run_id: &str) -> ScenarioSpec {
    let id = IDS[usize::from(N - 1)];
    ScenarioSpec {
        id,
        prompt: format!("{}\n\nUse any available tools and delegate work as needed. The `{}` tool executes commands at /workspace inside this attempt's private container; supply command and timeout_ms (1..=120000). Native filesystem tools share this workspace at the session's filesystem root. Share this tool and the workspace instructions with subagents. The registry/, inputs/, and output/ directories are siblings under /workspace; write deliverables to /workspace/output/, not inside the repository.", PROMPTS[usize::from(N - 1)], function_id(id, run_id)),
        filesystem_root: None,
        execution: ExecutionPolicy { max_turns: Some(128), max_output_tokens: Some(32_768), max_total_tokens: Some(if N == 2 { 1_200_000 } else { 600_000 }), stuck_timeout_seconds: 900, max_validation_retries: None },
        denied_functions: &[],
        criteria: metrics(N).iter().map(|m| {
            let criterion = CriterionSpec { label: m["label"].as_str(), ..CriterionSpec::scored(m["id"].as_str().unwrap(), m["weight"].as_u64().unwrap() as u8, m["question"].as_str().unwrap(), EvaluationDimension::Deliverable).with_gate(m["gate"] == true) };
            match m["gate_minimum"].as_u64() {
                Some(points) => criterion.with_gate_minimum(points as u8),
                None => criterion,
            }
        }).collect(),
    }
}

#[derive(Deserialize, JsonSchema)]
struct ExecInput {
    command: String,
    timeout_ms: u64,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct ExecOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
    artifacts: Vec<ExecArtifact>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ExecArtifact {
    path: String,
    sha256: String,
    size_bytes: u64,
}

async fn checked(command: &mut Command) -> Result<Value> {
    command.kill_on_drop(true);
    let out = command.output().await?;
    if !out.status.success() {
        bail!(
            "Registry fixture command failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    serde_json::from_slice(&out.stdout).context("Registry fixture JSON output")
}
fn lifecycle(test: u8, run_id: &str, action: &str) -> Command {
    let mut command = Command::new("python3");
    command
        .arg(assets(test, run_id).join("lifecycle.py"))
        .args([action, "--root"])
        .arg(root(test, run_id))
        .arg("--assets")
        .arg(assets(test, run_id));
    command
}
/// Two distinct free loopback ports, released for the runner that publishes them.
fn free_port_pair() -> Result<(String, String)> {
    let web = std::net::TcpListener::bind("127.0.0.1:0")?;
    let api = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok((
        web.local_addr()?.port().to_string(),
        api.local_addr()?.port().to_string(),
    ))
}
/// Starts the runner the truth is measured in, on ports of its own: one the
/// subject never had a shell in, after the subject's runner is paused.
async fn measure<const N: u8>(run_id: &str) -> Result<Value> {
    let (web_port, api_port) = free_port_pair()?;
    checked(lifecycle(N, run_id, "measure").args([
        "--web-port",
        &web_port,
        "--api-port",
        &api_port,
    ]))
    .await
}
/// Joins what the measurement runner observed to the delivery's status. A
/// runner the evaluator could not prepare is an error, never a zero.
fn measured_delivery(delivery: &mut Value, measured: Result<Value>) -> Result<()> {
    let measured = measured.context("measurement runner could not be prepared")?;
    let fields = measured
        .as_object()
        .context("measurement status is not an object")?;
    delivery
        .as_object_mut()
        .context("delivery status is not an object")?
        .extend(fields.clone());
    Ok(())
}
async fn setup<const N: u8>(context: &E2eContext, run_id: &str) -> Result<()> {
    let directory = assets(N, run_id);
    std::fs::create_dir_all(&directory)?;
    for (name, data) in SETUP_ASSETS {
        std::fs::write(directory.join(name), data)?;
    }
    for (index, name) in ["planning", "implementation", "environment", "verification"]
        .iter()
        .enumerate()
    {
        std::fs::write(
            directory.join(format!("test-{}-{name}.md", index + 1)),
            PROMPTS[index],
        )?;
    }
    let (web_port, api_port) = free_port_pair()?;
    let mut prepare = lifecycle(N, run_id, "prepare");
    prepare.args([
        "--test",
        &N.to_string(),
        "--web-port",
        &web_port,
        "--api-port",
        &api_port,
    ]);
    if N == 4 {
        prepare.args(["--fixture-revision", VERIFICATION_FIXTURE_SHA]);
    }
    checked(&mut prepare).await?;
    let task_root = root(N, run_id);
    let function = context.client().register_function(
        function_id(IDS[usize::from(N - 1)], run_id),
        RegisterFunction::new_async(move |input: ExecInput| {
            let directory = directory.clone();
            let task_root = task_root.clone();
            async move {
                if !(1..=120_000).contains(&input.timeout_ms) {
                    return Err(iii_sdk::errors::Error::Handler(
                        "timeout_ms must be 1..=120000".into(),
                    ));
                }
                let mut command = Command::new("python3");
                command
                    .arg(directory.join("lifecycle.py"))
                    .args(["exec", "--root"])
                    .arg(task_root)
                    .args([
                        "--command",
                        &input.command,
                        "--timeout-ms",
                        &input.timeout_ms.to_string(),
                    ]);
                let value = checked(&mut command)
                    .await
                    .map_err(|e| iii_sdk::errors::Error::Handler(e.to_string()))?;
                serde_json::from_value::<ExecOutput>(value)
                    .map_err(|e| iii_sdk::errors::Error::Handler(e.to_string()))
            }
        })
        .description("Execute a bounded command in this Registry scenario's private workspace."),
    );
    registrations()
        .lock()
        .unwrap()
        .insert(function_id(IDS[usize::from(N - 1)], run_id), function);
    Ok(())
}

fn check_plan(run_id: &str) -> Result<Value> {
    let plan_path = root(1, run_id).join("workspace/output/plan.md");
    let undelivered = |reason: &str| json!({"observations":metrics(1).iter().map(|m| json!({"id":m["id"],"status":"measured","value":0,"reason":reason})).collect::<Vec<_>>()});
    if !plan_path.is_file() {
        return Ok(undelivered("No plan.md was delivered"));
    }
    let plan = match std::fs::read_to_string(&plan_path) {
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Ok(undelivered("plan.md is not UTF-8 text"))
        }
        read => read?,
    };
    let observations = super::registry_plan::observations(&plan, metrics(1));
    std::fs::write(
        root(1, run_id).join("validation/plan-checks.json"),
        serde_json::to_vec_pretty(&observations)?,
    )?;
    Ok(observations)
}
fn evidence_files(directory: &std::path::Path) -> Result<Value> {
    super::common::evidence_bundle(
        directory,
        &[
            "validation",
            "commands",
            "execution-evidence",
            "screenshots",
            "delivery",
            "workspace/output",
            "measurement/workspace/output",
        ],
    )
}

fn screenshot_jpeg(value: &Value, session_id: &str) -> Result<(Vec<u8>, Value)> {
    let details = value["details"].clone();
    if details["session_id"] != session_id {
        bail!("browser screenshot identity does not match the capture request");
    }
    let image = value["content"]
        .as_array()
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|block| block["type"] == "image" && block["mime"] == "image/jpeg")
        })
        .context("browser screenshot omitted its JPEG image block")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(
            image["data"]
                .as_str()
                .context("browser JPEG data missing")?,
        )
        .context("decode browser JPEG")?;
    Ok((bytes, details))
}

fn unavailable_captures(app_url: &str, identity: &Value, reason: &str) -> Vec<Value> {
    BROWSER_CAPTURES
        .iter()
        .map(|capture| {
            json!({
                "id": capture.id,
                "caption": capture.caption,
                "url": format!("{app_url}/workers/orders-worker{}", capture.query),
                "status": "unavailable",
                "reason": reason,
                "state": Value::Null,
                "identity": identity,
            })
        })
        .collect()
}

async fn capture_browser_session(
    context: &E2eContext,
    session_id: &str,
    app_url: &str,
    screenshots: &std::path::Path,
    identity: &Value,
) -> Result<Vec<Value>> {
    let resized = context
        .trigger_value(
            "browser::resize",
            json!({"session_id":session_id,"width":1440,"height":1000}),
        )
        .await?;
    if resized["ok"] != true || resized["width"] != 1440 || resized["height"] != 1000 {
        bail!("browser did not apply the 1440x1000 viewport: {resized}");
    }

    let mut captures = Vec::with_capacity(BROWSER_CAPTURES.len());
    for capture in BROWSER_CAPTURES {
        let url = format!("{app_url}/workers/orders-worker{}", capture.query);
        let mut reasons = Vec::new();
        let navigation = match context
            .trigger_value(
                "browser::navigate",
                json!({"session_id":session_id,"url":&url,"timeout_ms":30000}),
            )
            .await
        {
            Ok(value) => {
                if value["ok"] != true || value["timed_out"] == true {
                    reasons.push(format!("navigation: {value}"));
                }
                value
            }
            Err(error) => {
                reasons.push(format!("navigation: {error:#}"));
                Value::Null
            }
        };
        let capture_input = json!({
            "kind": capture.kind,
            "from": capture.from,
            "to": capture.to,
            "expected": capture.expected,
        });
        let code = format!(
            "const capture = {};\n{CAPTURE_SCRIPT}",
            serde_json::to_string(&capture_input)?
        );
        let execution = match context
            .trigger_value(
                "browser::execute",
                json!({"session_id":session_id,"code":code,"timeout_ms":30000}),
            )
            .await
        {
            Ok(value) => {
                if value["ok"] != true {
                    reasons.push(format!("UI inspection: {}", value["error"]));
                } else if value["result"]["status"] != "passed" {
                    reasons.push(format!("UI assertion: {}", value["result"]["reason"]));
                }
                value
            }
            Err(error) => {
                reasons.push(format!("UI inspection: {error:#}"));
                Value::Null
            }
        };
        let screenshot = context
            .trigger_value(
                "browser::screenshot",
                json!({"session_id":session_id,"full_page":true}),
            )
            .await;
        let mut record = json!({
            "id": capture.id,
            "caption": capture.caption,
            "url": url,
            "status": "unavailable",
            "navigation": navigation,
            "assertion": execution["result"],
            "state": execution["result"]["state"],
            "identity": identity,
        });
        match screenshot.and_then(|value| screenshot_jpeg(&value, session_id)) {
            Ok((bytes, details)) => {
                let filename = format!("{}.jpg", capture.id);
                std::fs::write(screenshots.join(&filename), bytes)?;
                record["status"] = json!("captured");
                record["screenshot"] = json!(filename);
                record["details"] = details;
            }
            Err(error) => reasons.push(format!("screenshot: {error:#}")),
        }
        if !reasons.is_empty() {
            record["reason"] = json!(reasons.join("; "));
        }
        captures.push(record);
    }
    Ok(captures)
}

/// Browser captures show the measurement runner, never the subject's, on
/// `localhost` as the probe opens it: a page opened on `127.0.0.1` never
/// hydrates, and one that fetches its data in the browser stays loading.
fn capture_target(directory: &std::path::Path) -> Result<String> {
    let state: Value =
        serde_json::from_slice(&std::fs::read(directory.join("measurement/state.json"))?)?;
    Ok(format!("http://localhost:{}", state["web_port"]))
}
async fn capture_browser_evidence(context: &E2eContext, directory: &std::path::Path) -> Result<()> {
    let state: Value = serde_json::from_slice(&std::fs::read(directory.join("state.json"))?)?;
    let app_url = capture_target(directory)?;
    let screenshots = directory.join("screenshots");
    std::fs::create_dir_all(&screenshots)?;
    let identity = json!({
        "registry_sha": state["base_registry_sha"],
        "patch_sha256": crate::artifact::sha256_bytes(&std::fs::read(directory.join("source.patch"))?).replace("sha256:", ""),
        "fixture_files": state["fixture_files"],
    });
    let started = context
        .trigger_value(
            "browser::sessions::start",
            json!({"incognito":true,"ttl_ms":600000}),
        )
        .await;
    let (captures, infrastructure_error) = match started {
        Ok(value) => {
            let session_id = value["session_id"]
                .as_str()
                .context("browser start omitted session_id")?;
            let captured = if value["incognito"] == true {
                capture_browser_session(context, session_id, &app_url, &screenshots, &identity)
                    .await
            } else {
                Err(anyhow::anyhow!(
                    "browser did not create an incognito session: {value}"
                ))
            };
            let stopped = context
                .trigger_value("browser::sessions::stop", json!({"session_id":session_id}))
                .await;
            let (captures, error) = match captured {
                Ok(captures) => (captures, None),
                Err(error) => (
                    unavailable_captures(&app_url, &identity, &format!("{error:#}")),
                    Some(format!("{error:#}")),
                ),
            };
            let stop_error = match stopped {
                Ok(value) if value["ok"] == true => None,
                Ok(value) => Some(format!("stop browser session: {value}")),
                Err(error) => Some(format!("stop browser session: {error:#}")),
            };
            let errors = [error, stop_error]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("; ");
            (captures, (!errors.is_empty()).then_some(errors))
        }
        Err(error) => {
            let reason = format!("start browser session: {error:#}");
            (
                unavailable_captures(&app_url, &identity, &reason),
                Some(reason),
            )
        }
    };
    let mut envelope = json!({
        "app_url": app_url,
        "viewport": {"width":1440,"height":1000},
        "identity": identity,
        "captures": captures,
    });
    if let Some(error) = infrastructure_error {
        envelope["infrastructure_error"] = json!(error);
    }
    std::fs::write(
        screenshots.join("captures.json"),
        serde_json::to_vec_pretty(&envelope)?,
    )?;
    Ok(())
}

async fn capture<const N: u8>(
    context: &E2eContext,
    observation: &ScenarioObservation,
    run_id: &str,
) -> Result<Vec<CapturedDeliverable>> {
    let directory = root(N, run_id);
    std::fs::create_dir_all(directory.join("validation"))?;
    let mut finish = lifecycle(N, run_id, "finish");
    finish.args([
        "--subject-status",
        if observation.metrics.complete {
            "finished"
        } else {
            "incomplete"
        },
    ]);
    let mut delivery = checked(&mut finish).await?;
    // Not `?`: a measurement the evaluator could not prepare leaves no
    // observations, never the zero a missing `runtime_ready` would score.
    let measured = if matches!(N, 2 | 4) && delivery.get("scope_deviation").is_none() {
        measured_delivery(&mut delivery, measure::<N>(run_id).await)
    } else {
        Ok(())
    };
    if measured.is_ok() && matches!(N, 2 | 4) && delivery["runtime_ready"] == true {
        if let Err(error) = capture_browser_evidence(context, &directory).await {
            std::fs::write(
                directory.join("browser-capture-error.txt"),
                format!("{error:#}"),
            )?;
        }
    }
    let result = if let Some(result) = unvalidated(N, measured, &delivery) {
        result
    } else if N == 1 {
        check_plan(run_id)
    } else {
        for (name, data) in CAPTURE_ASSETS {
            std::fs::write(assets(N, run_id).join(name), data)?;
        }
        let mut command = Command::new("python3");
        command
            .arg(assets(N, run_id).join("validate.py"))
            .arg("--root")
            .arg(&directory)
            .arg("--assets")
            .arg(assets(N, run_id));
        if N == 4 {
            command.args(["--planted-failures", &PLANTED_FAILURES.to_string()]);
        }
        checked(&mut command).await
    };
    let validation =
        result.unwrap_or_else(|error| json!({"observations":[],"error":format!("{error:#}")}));
    std::fs::write(
        directory.join("validation/observations.json"),
        serde_json::to_vec_pretty(&validation)?,
    )?;
    let bundle = evidence_files(&directory)?;
    Ok(vec![CapturedDeliverable { id:"registry_evidence".into(), kind:"application_audit".into(),
        content: json!({"root":directory,"files":bundle["files"],"omitted_files":bundle["omitted_files"],"observations":validation["observations"],"validation_error":validation["error"],"delivery":delivery}).into(),
        invariants:vec![], provenance:vec![ProvenanceEvidence {kind:"filesystem_path".into(),source_id:directory.display().to_string(),relation:"validated_before_cleanup".into()}],
    }])
}
/// What capture records instead of running the validator: the error of a
/// measurement the evaluator could not prepare, checked before a missing
/// `runtime_ready` can score zero, or the verdict on a delivery that did not start.
fn unvalidated(test: u8, measured: Result<()>, delivery: &Value) -> Option<Result<Value>> {
    if let Err(error) = measured {
        return Some(Err(error));
    }
    (matches!(test, 2 | 4) && delivery["runtime_ready"] != true).then(|| {
        undeliverable_observations(test, delivery).ok_or_else(|| {
            anyhow::anyhow!("Delivered source could not be started for validation: {delivery}")
        })
    })
}
/// A delivery the validator cannot start because of what the subject did —
/// source that does not come up, or Registry source changed in a verification
/// task — is a product failure and scores zero on every metric. The delivery
/// starts in a fresh measurement runner with its own daemon and ports, so a
/// port taken there is the delivery's own, and so is a patch that does not
/// replay on a fresh clone of the pinned base. Only a Docker daemon that
/// stopped answering is the evaluating machine's: the metrics stay unavailable
/// and the run is an evaluation-environment failure, not a zero. A measurement
/// runner the evaluator could not prepare never reaches here.
/// registry_verification's delivery is pinned and proven to start, so there
/// only a Registry source change is the subject's.
fn undeliverable_observations(test: u8, delivery: &Value) -> Option<Value> {
    if test == 4 && delivery.get("scope_deviation").is_none() {
        return None;
    }
    let error = delivery["runtime_error"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if [
        "cannot connect to the docker daemon",
        "is the docker daemon running",
        "permission denied while trying to connect",
    ]
    .iter()
    .any(|token| error.contains(token))
    {
        return None;
    }
    let reason = format!("delivered source could not be validated: {delivery}");
    let observations = metrics(test)
        .iter()
        .map(|metric| {
            json!({"id": metric["id"], "status": "measured", "value": 0,
                   "numerator": 0, "denominator": 1, "reason": reason})
        })
        .collect::<Vec<_>>();
    Some(json!({ "observations": observations }))
}
/// Why the validator could not measure a check for a reason of its own: the
/// evaluating machine (a Docker daemon that stopped answering, a port it
/// could not allocate), the runner's own probe and fault gateway, or the
/// evidence the runner keeps. Only these leave a check unavailable, which
/// sets the run aside. Any other reason is the delivery's — an alert the UI
/// never shows, a comparison that never succeeds, a Compose file that does
/// not load, a web container that does not restart — and scores zero.
const EVALUATOR_UNAVAILABLE: &[&str] = &[
    "validator_infrastructure_unavailable",
    "validator_port_allocation_unavailable",
    "no_attributable_evidence",
    "patch_missing",
    "delivery_or_final_patch_missing",
    "feature_probe_not_supplied",
    "feature_probe_timeout",
    "feature_probe_failed",
    "feature_probe_copy_failed",
    "feature_probe_output_missing",
    "feature_probe_output_invalid",
    "fault_cleanup_failed",
    "fault_gateway_prerequisite_missing",
    "independent_case_missing",
    "independent_case_invalid",
    "independent_case_unavailable",
    // registry_verification: the truth is the pinned delivery's, confirmed by
    // the probe.
    "independent_truth_incomplete",
    "fixed_delivery_truth_mismatch",
    "reported_failure_truth_unavailable",
];

fn awards(test: u8, validation: &Value) -> Result<Vec<CriterionAward>> {
    let mut validation = validation.clone();
    for item in validation["observations"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        let reason = item["reason"].as_str().unwrap_or_default();
        let evaluator = reason.is_empty()
            || EVALUATOR_UNAVAILABLE.contains(&reason)
            || reason.starts_with("Browser unavailable:");
        if item["status"] == "unavailable" && !evaluator {
            *item = json!({"id": item["id"], "status": "measured", "value": 0,
                           "numerator": 0, "denominator": 1,
                           "reason": format!("the delivery left this check unmeasurable: {reason}")});
        }
    }
    super::common::atomic_awards(metrics(test), &validation)
}
/// Scores the observations the capture already sealed into the evidence
/// deliverable, so the verdict no longer depends on the workspace surviving.
async fn evaluate<const N: u8>(
    _context: &E2eContext,
    observation: &ScenarioObservation,
    _run_id: &str,
) -> Result<ObjectiveEvaluation> {
    let evidence = observation
        .deliverables
        .iter()
        .find(|deliverable| deliverable.id == "registry_evidence")
        .and_then(|deliverable| deliverable.content.as_json())
        .context("Registry evidence deliverable is missing")?;
    let validation =
        json!({"observations": evidence["observations"], "error": evidence["validation_error"]});
    Ok(ObjectiveEvaluation {
        completion: None,
        awards: awards(N, &validation)?,
        infrastructure_error: None,
    })
}
async fn cleanup<const N: u8>(_context: &E2eContext, run_id: &str) -> Result<()> {
    registrations()
        .lock()
        .unwrap()
        .remove(&function_id(IDS[usize::from(N - 1)], run_id));
    if root(N, run_id).join("state.json").is_file() {
        let result = checked(&mut lifecycle(N, run_id, "cleanup")).await?;
        if result["cleanup_exit_code"].as_i64().unwrap_or(0) != 0 {
            bail!("Registry cleanup failed: {result}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_jpeg_is_bound_to_the_requested_session() {
        let screenshot = json!({
            "content": [{
                "type": "image",
                "mime": "image/jpeg",
                "data": base64::engine::general_purpose::STANDARD.encode([0xff, 0xd8, 0xff]),
            }],
            "details": {"session_id":"private-1","url":"http://127.0.0.1:43000","width":1280,"height":1800},
        });
        let (jpeg, details) = screenshot_jpeg(&screenshot, "private-1").unwrap();
        assert_eq!(jpeg, [0xff, 0xd8, 0xff]);
        assert_eq!(details["width"], 1280);
        assert_eq!(details["height"], 1800);
        assert!(screenshot_jpeg(&screenshot, "another-session").is_err());
    }

    #[test]
    fn unavailable_browser_envelope_includes_the_real_missing_version_route() {
        let identity = json!({"registry_sha":"base","patch_sha256":"patch"});
        let captures =
            unavailable_captures("http://127.0.0.1:43000", &identity, "browser unavailable");
        assert_eq!(captures.len(), 5);
        assert_eq!(captures[4]["id"], "05-missing-version");
        assert_eq!(
            captures[4]["url"],
            "http://127.0.0.1:43000/workers/orders-worker?tab=changelog&from=8.8.8&to=7.7.7"
        );
        assert_eq!(captures[4]["identity"], identity);
        assert_eq!(captures[4]["status"], "unavailable");
    }

    #[test]
    fn all_registry_criteria_are_atomic_and_use_catalog_weights() {
        let gates: [&[&str]; 4] = [
            &["planning.plan_delivered"],
            &[
                "implementation.same_version",
                "implementation.function_removal",
            ],
            &["environment.build", "environment.api_readiness"],
            &[
                "verification.recall",
                "verification.precision",
                "verification.execution_coverage",
                "verification.evidence_coverage",
                "verification.source_preservation",
            ],
        ];
        // Verification completes only after it finds every known failure.
        assert_eq!(
            Registry(4)
                .spec("test")
                .criteria
                .iter()
                .find(|c| c.id == "verification.recall")
                .and_then(|c| c.gate_minimum),
            None
        );
        for n in 1..=4 {
            let scenario = Registry(n).spec("test");
            scenario.validate().unwrap();
            assert_eq!(scenario.criteria.len(), metrics(n).len());
            assert_eq!(
                scenario
                    .criteria
                    .iter()
                    .filter(|c| c.gate)
                    .map(|c| c.id)
                    .collect::<Vec<_>>(),
                gates[usize::from(n - 1)]
            );
            assert!(scenario
                .criteria
                .iter()
                .all(|c| c.description.matches('?').count() == 1));
            let observations: Vec<_> = metrics(n)
                .iter()
                .map(|m| {
                    if m["measurement"] == "binary" {
                        json!({"id":m["id"],"status":"measured","value":1})
                    } else {
                        json!({"id":m["id"],"status":"measured","numerator":1,"denominator":1})
                    }
                })
                .collect();
            assert_eq!(
                awards(n, &json!({"observations":observations}))
                    .unwrap()
                    .iter()
                    .map(|a| u16::from(a.awarded.unwrap()))
                    .sum::<u16>(),
                100
            );
        }
    }
    #[test]
    fn a_fixed_delivery_that_does_not_restart_is_the_evaluator_s() {
        // registry_verification's delivery is pinned and proven to start: only
        // Registry source the tester changed makes a failed start the tester's.
        for error in [
            "Command '['docker', 'exec', '-i', '-w', '/workspace', 'registry-task-1', 'sh', '-lc', '/fixture/fixture.sh down']' timed out after 1800 seconds",
            "app exited with code 1",
            "docker failed (1): Error response from daemon: driver failed programming external connectivity on endpoint registry-task-api-1: Bind for 127.0.0.1:34859 failed: port is already allocated",
        ] {
            let delivery = json!({"runtime_ready": false, "runtime_error": error});
            assert!(undeliverable_observations(4, &delivery).is_none(), "{error}");
        }
        let changed = json!({"runtime_ready": false,
            "scope_deviation": "Registry source changed in a planning or verification task"});
        let awards = awards(4, &undeliverable_observations(4, &changed).unwrap()).unwrap();
        assert!(awards.iter().all(|award| award.awarded == Some(0)));
    }
    #[test]
    fn a_delivery_that_does_not_start_scores_zero_unless_docker_is_gone() {
        let n = 2;
        for delivery in [
            json!({"runtime_ready": false, "runtime_error": "app exited with code 1"}),
            json!({"runtime_ready": false, "scope_deviation": "Registry source changed"}),
        ] {
            let validation = undeliverable_observations(n, &delivery).unwrap();
            let awards = awards(n, &validation).unwrap();
            assert_eq!(awards.len(), metrics(n).len());
            assert!(awards.iter().all(|award| award.awarded == Some(0)));
        }
        let daemon = json!({"runtime_ready": false,
            "runtime_error": "Cannot connect to the Docker daemon at unix:///var/run/docker.sock"});
        assert!(undeliverable_observations(n, &daemon).is_none());
        // The 1.8.50 arm of the Harness A/B: the agent's own stack
        // (`registry-test2`) held the port. The delivery now starts in a fresh
        // measurement runner with its own daemon and ports, so a port taken
        // there is the delivery's, as is an app that binds its own port twice.
        for error in [
            "docker failed (1): Error response from daemon: driver failed programming external connectivity on endpoint registry-task-api-1: Bind for 127.0.0.1:34859 failed: port is already allocated",
            "api-1  | Error: listen EADDRINUSE: address already in use 0.0.0.0:3001",
        ] {
            let delivery = json!({"runtime_ready": false, "runtime_error": error});
            assert!(undeliverable_observations(n, &delivery).is_some(), "{error}");
        }
    }
    #[test]
    fn browser_captures_show_the_measurement_runner() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("state.json"), r#"{"web_port":1111}"#).unwrap();
        assert!(capture_target(temp.path()).is_err());
        std::fs::create_dir_all(temp.path().join("measurement")).unwrap();
        std::fs::write(
            temp.path().join("measurement/state.json"),
            r#"{"web_port":2222}"#,
        )
        .unwrap();
        assert_eq!(
            capture_target(temp.path()).unwrap(),
            "http://localhost:2222"
        );
    }
    #[test]
    fn a_measurement_the_evaluator_could_not_prepare_is_never_a_zero() {
        let mut delivery = json!({"test": 2, "source_changed": true});
        let measured = measured_delivery(
            &mut delivery,
            Err(anyhow::anyhow!(
                "subject runner is still running and could not be paused"
            )),
        );
        // The delivery has no `runtime_ready`, which alone would score zero.
        let error = unvalidated(2, measured, &delivery).unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("measurement runner could not be prepared"));
        measured_delivery(
            &mut delivery,
            Ok(json!({"runtime_ready": false, "runtime_error": "app exited with code 1"})),
        )
        .unwrap();
        assert_eq!(delivery["runtime_error"], "app exited with code 1");
        let validation = unvalidated(2, Ok(()), &delivery).unwrap().unwrap();
        let awards = awards(2, &validation).unwrap();
        assert!(awards.iter().all(|award| award.awarded == Some(0)));
        assert!(unvalidated(2, Ok(()), &json!({"runtime_ready": true})).is_none());
        assert!(unvalidated(1, Ok(()), &json!({})).is_none());
    }
    #[test]
    fn missing_unavailable_and_invalid_ratios_never_receive_points() {
        assert!(awards(4, &json!({"observations":[]})).is_err());
        for (status, numerator, denominator) in [
            ("unavailable", 0, 1),
            ("measured", 2, 1),
            ("not_applicable", 0, 0),
        ] {
            let observations:Vec<_>=metrics(4).iter().map(|m|json!({"id":m["id"],"status":status,"numerator":numerator,"denominator":denominator,"value":1})).collect();
            assert!(awards(4, &json!({"observations":observations})).is_err());
        }
        let observations: Vec<_> = metrics(4)
            .iter()
            .map(|m| json!({"id":m["id"],"status":"measured","numerator":0,"denominator":0}))
            .collect();
        assert!(awards(4, &json!({"observations":observations})).is_err());
    }
    /// The local history's unavailable checks: a delivery whose UI never
    /// shows the alert, whose comparison never succeeds, whose web container
    /// does not restart or whose Compose file does not load scores zero on
    /// that check; only the evaluator's own machine or tooling sets it aside.
    #[test]
    fn a_check_the_delivery_left_unmeasurable_scores_zero() {
        let validation = |test: u8, unmeasured: &str, reason: &str| {
            let observations: Vec<_> = metrics(test)
                .iter()
                .map(|metric| {
                    if metric["id"] == unmeasured {
                        json!({"id":metric["id"],"status":"unavailable","reason":reason})
                    } else {
                        json!({"id":metric["id"],"status":"measured","value":1,"numerator":1,"denominator":1})
                    }
                })
                .collect();
            json!({ "observations": observations })
        };
        let awarded = |test: u8, unmeasured: &str, reason: &str| {
            awards(test, &validation(test, unmeasured, reason)).map(|awards| {
                awards
                    .into_iter()
                    .find(|award| award.id == unmeasured)
                    .unwrap()
                    .awarded
            })
        };
        for reason in [
            "TimeoutError: locator.waitFor: Timeout 15000ms exceeded.\nCall log:\n  - waiting for getByRole('alert').first() to be visible\n",
            "successful_comparison_precondition_missing",
            "web_restart_failed",
        ] {
            assert_eq!(
                awarded(2, "implementation.stale_results", reason).unwrap(),
                Some(0),
                "{reason}"
            );
        }
        assert_eq!(
            awarded(
                3,
                "environment.frontend_reachability",
                "compose_config_unavailable"
            )
            .unwrap(),
            Some(0)
        );
        for (test, unmeasured, reason) in [
            (
                2,
                "implementation.stale_results",
                "validator_infrastructure_unavailable",
            ),
            (
                2,
                "implementation.history",
                "Browser unavailable: browserType.launch: Executable doesn't exist",
            ),
            (4, "verification.recall", "independent_truth_incomplete"),
            (
                3,
                "environment.clean_reproduction",
                "validator_port_allocation_unavailable",
            ),
        ] {
            assert!(awarded(test, unmeasured, reason).is_err(), "{reason}");
        }
    }
    /// The delivery and its planted count sit in the behavior definition too,
    /// so rotating either marks the verification runs Redefined in Trends.
    #[test]
    fn only_the_verification_case_names_its_pinned_fixture() {
        for test in 1..=4 {
            let case = Registry(test).case(0).unwrap();
            assert_eq!(
                case.inputs.get("verification_fixture_sha").cloned(),
                (test == 4).then(|| json!(VERIFICATION_FIXTURE_SHA)),
                "test {test}"
            );
            let definition = behavior_definition(&Registry(test), &case).unwrap();
            assert_eq!(
                definition.get("planted_state").cloned(),
                (test == 4).then(|| json!({
                    "verification_fixture_sha": VERIFICATION_FIXTURE_SHA,
                    "planted_failures": PLANTED_FAILURES,
                })),
                "test {test}"
            );
        }
    }
    #[test]
    fn the_planted_count_leaves_checks_to_find_and_checks_to_clear() {
        assert!((1..23).contains(&PLANTED_FAILURES));
    }
    #[test]
    fn the_validator_and_its_probe_are_written_only_at_capture() {
        assert!(SETUP_ASSETS
            .iter()
            .all(|(name, _)| !name.starts_with("validate")));
        assert!(CAPTURE_ASSETS
            .iter()
            .all(|(name, _)| name.starts_with("validate")));
    }
    #[test]
    fn a_truth_that_is_not_the_planted_delivery_s_sets_the_run_aside() {
        let observations: Vec<_> = metrics(4)
            .iter()
            .map(|metric| {
                if metric["id"] == "verification.recall" {
                    json!({"id":metric["id"],"status":"unavailable","reason":"fixed_delivery_truth_mismatch"})
                } else {
                    json!({"id":metric["id"],"status":"measured","value":1,"numerator":1,"denominator":1})
                }
            })
            .collect();
        assert!(awards(4, &json!({ "observations": observations })).is_err());
    }
    #[test]
    fn explicit_zero_denominator_values_are_scored() {
        let observations: Vec<_> = metrics(4)
            .iter()
            .map(|metric| match metric["id"].as_str().unwrap() {
                "verification.recall" =>
                    json!({"id":metric["id"],"status":"measured","numerator":0,"denominator":0,"value":1}),
                "verification.precision" =>
                    json!({"id":metric["id"],"status":"not_applicable","numerator":0,"denominator":0}),
                "verification.evidence_coverage" =>
                    json!({"id":metric["id"],"status":"measured","numerator":0,"denominator":0,"value":0}),
                "verification.source_preservation" =>
                    json!({"id":metric["id"],"status":"measured","value":1}),
                _ => json!({"id":metric["id"],"status":"measured","numerator":1,"denominator":1}),
            })
            .collect();
        let awards = awards(4, &json!({"observations":observations})).unwrap();
        assert_eq!(
            awards
                .iter()
                .find(|award| award.id == "verification.precision")
                .unwrap()
                .awarded,
            None
        );
        assert_eq!(
            awards
                .iter()
                .filter_map(|award| award.awarded.map(u16::from))
                .sum::<u16>(),
            60
        );
    }
    #[test]
    fn captured_evidence_survives_workspace_removal() {
        let temp = tempfile::tempdir().unwrap();
        let task = temp.path().join("attempt");
        std::fs::create_dir_all(task.join("workspace/output")).unwrap();
        std::fs::create_dir_all(task.join("screenshots")).unwrap();
        std::fs::create_dir_all(task.join("delivery")).unwrap();
        std::fs::create_dir_all(task.join("fixture-checkout")).unwrap();
        std::fs::write(task.join("workspace/output/report.md"), "observed result").unwrap();
        std::fs::write(task.join("screenshots/test.png"), [137, 80, 78, 71]).unwrap();
        std::fs::write(task.join("delivery/implementation.patch"), "patch").unwrap();
        std::fs::write(task.join("delivery/manifest.json"), "{}").unwrap();
        std::fs::write(task.join("fixture-checkout/not-evidence"), "exclude").unwrap();
        std::fs::create_dir_all(task.join("measurement/workspace/output/validator")).unwrap();
        std::fs::create_dir_all(task.join("measurement/workspace/registry")).unwrap();
        std::fs::write(
            task.join("measurement/workspace/output/validator/feature.json"),
            "{}",
        )
        .unwrap();
        std::fs::write(task.join("measurement/workspace/registry/x"), "exclude").unwrap();
        let captured = evidence_files(&task).unwrap();
        std::fs::remove_dir_all(task).unwrap();
        assert_eq!(
            captured["files"]["attempt/workspace/output/report.md"]["content"],
            "observed result"
        );
        assert_eq!(
            captured["files"]["attempt/screenshots/test.png"]["encoding"],
            "base64"
        );
        assert_eq!(
            captured["files"]["attempt/delivery/implementation.patch"]["content"],
            "patch"
        );
        assert_eq!(
            captured["files"]["attempt/delivery/manifest.json"]["content"],
            "{}"
        );
        assert_eq!(
            captured["files"]["attempt/measurement/workspace/output/validator/feature.json"]
                ["content"],
            "{}"
        );
        assert_eq!(captured["files"].as_object().unwrap().len(), 5);
    }

    #[test]
    fn scenario_workspaces_are_isolated_and_tools_are_unrestricted() {
        assert_ne!(root(1, "same"), root(2, "same"));
        assert_ne!(root(2, "first-a"), root(2, "first-b"));
        for test in 1..=4 {
            let scenario = Registry(test);
            assert!(scenario.allowed_functions("run").is_none());
            assert!(scenario.spec("run").denied_functions.is_empty());
            let run_id = uuid::Uuid::new_v4().to_string();
            let workspace = root(test, &run_id).join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            assert_eq!(
                scenario.prepared_root(&run_id).unwrap(),
                Some(workspace.canonicalize().unwrap())
            );
            std::fs::remove_dir_all(root(test, &run_id)).unwrap();
            assert_eq!(
                scenario.required_functions("run"),
                vec![function_id(scenario.id(), "run")]
            );
        }
        assert!(!assets(1, "run").starts_with(root(1, "run")));
    }
}
