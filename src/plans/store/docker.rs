//! Executions run in Docker: the phases of the exact-stack workflow, each in
//! the executor image through `scripts/run_in_image.sh`, from a folder of the
//! data directory, then imported with the code that imports a GitHub run.
//!
//! `docker-executions/<execution id>/` holds
//!
//! - `inputs.json`: what `prepare` reads as `DISPATCH_*`: the suite (an id of
//!   the master plan, or the whole suite as JSON), the stack's YAML, the
//!   model and the agent profile. Credentials never go here: `prepare
//!   assemble`, each group and each packaging get this Console's (see
//!   `credentials`) in a private temporary file that goes after the phase. A
//!   group of a subscription provider (`openai-codex`, `claude-code`) and its
//!   packaging also get the access token of this machine's login (see
//!   `subscription`), refreshed first when it would not last the group.
//! - `checkout/`: what the wrapper mounts, at the same path: the Dockerfile
//!   this worker embeds (it names the image), the scripts it embeds or a copy
//!   of `scripts_dir`, both frozen for the execution, and `target/`, every
//!   phase's work as on a runner. `target/artifacts/` keeps the bundles under
//!   the workflow's artifact names: `e2e-contract-<id>-gh-1`,
//!   `e2e-observation-<id>-<campaign>-<group>-gh-<attempt>` and
//!   `e2e-observation-<id>-gh-<attempt>`.
//! - `logs/`: each phase's output.
//!
//! `worker-builds/<entry>/` beside it keeps the workers stacks pin to a
//! `commit:`, one entry per set of pinned commits (what `prepare resolve`
//! names), mounted into `prepare build` alone: a build only ever reaches the
//! entry of the commits it was asked to build.
//!
//! `prepare` (resolve, build when the stack pins a commit, materialize,
//! assemble, fixtures), one `group` container per
//! group, `docker_parallel_groups` at a time across executions, each packaged
//! and its native runs installed as soon as it ended, then `finalize`, whose
//! root bundle is imported once every group ended, installing them again with
//! what only the root knows. Running a scenario again runs its groups as the
//! next attempt, installed as each ends, finalizes again and imports again:
//! the last attempt counts, as a re-run job's does on GitHub.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;
use tokio::sync::{watch, Semaphore};

use super::github::{directories, highest_attempt, read_json};
use super::{
    canonical, finish, now, sequential_groups, ExecutionParameters, ExecutionSource, PlanExecution,
    PlanStore, Rerun, Slot,
};
use crate::artifact;
use crate::plans::credentials::{self, Credentials};
use crate::plans::stacks;
use crate::subscription::{Access, Subscription};
use crate::test_plan::{self, MasterPlan};

/// The scripts every phase runs, extracted into each execution's checkout.
#[derive(rust_embed::Embed)]
#[folder = "scripts/"]
#[exclude = "*.pyc"]
#[exclude = "__pycache__/*"]
#[exclude = "*/__pycache__/*"]
struct Scripts;

/// Runner-owned profiles copied into the isolated Directory by the executor.
#[derive(rust_embed::Embed)]
#[folder = "config/agents/"]
#[include = "*.md"]
#[exclude = "*/*"]
struct Agents;

/// The executor image's definition: its digest names the image.
const DOCKERFILE: &str = include_str!("../../../Dockerfile");

/// Files of this repository the scripts read beside them: the result
/// contract the aggregator checks, the Kanban catalog the bootstrap compares
/// its fixture with.
const SUPPORT: &[(&str, &str)] = &[
    (
        "config/results-contract.json",
        include_str!("../../../config/results-contract.json"),
    ),
    (
        "schemas/results.json",
        include_str!("../../../schemas/results.json"),
    ),
    (
        "src/scenarios/kanban/catalog.json",
        include_str!("../../../src/scenarios/kanban/catalog.json"),
    ),
    (
        "config/provider-credentials.json",
        include_str!("../../../config/provider-credentials.json"),
    ),
];

/// What the workflow gives a group job: ten minutes for polling, capture and
/// packaging past the suite's deadline.
const GROUP_DEADLINES: [(&str, &str); 2] = [
    ("HARNESS_E2E_SUITE_DEADLINE_SECONDS", "10200"),
    ("HARNESS_E2E_RUN_TIMEOUT_SECONDS", "10800"),
];

/// How long a group's access token must last: its run timeout and fifteen
/// minutes to start its stack.
const SUBSCRIPTION_BUDGET: Duration = Duration::from_secs(10800 + 900);

/// How this worker runs Docker executions (worker configuration).
#[derive(Debug, Clone)]
pub(crate) struct DockerSettings {
    /// Groups running at once, across executions.
    pub parallel_groups: usize,
    /// An env file of provider credentials under this Console's own (see
    /// `credentials`): where both name one, the Console's wins.
    pub provider_env_file: Option<PathBuf>,
    /// A checkout's `scripts/` to run instead of the embedded scripts, copied
    /// into each new execution.
    pub scripts_dir: Option<PathBuf>,
    /// A pull-through cache per registry for each group's Docker daemon,
    /// handed to the group as `HARNESS_E2E_REGISTRY_MIRRORS`.
    pub registry_mirrors: BTreeMap<String, String>,
    /// Where the subscription providers' CLI logins are read, as a home
    /// (`.codex/auth.json`, `.claude/.credentials.json`); `None` reads them
    /// where the CLIs keep them for this process (`CODEX_HOME`,
    /// `CLAUDE_CONFIG_DIR`, `HOME`).
    pub logins: Option<PathBuf>,
}

impl Default for DockerSettings {
    fn default() -> Self {
        Self {
            parallel_groups: 2,
            provider_env_file: None,
            scripts_dir: None,
            registry_mirrors: BTreeMap::new(),
            logins: None,
        }
    }
}

/// One group of a Docker execution and where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct DockerGroup {
    pub round: u32,
    /// Empty until the stack's runner materialized the suite.
    #[serde(default)]
    pub campaign_id: String,
    pub group_id: String,
    pub scenarios: Vec<String>,
    /// `queued`, `running`, `done`, `failed`, `cancelled` or `interrupted`.
    pub state: String,
    /// The attempt its latest run carries.
    pub attempt: u32,
    /// The attempt the execution counts: the last one whose run ended, done
    /// or failed; 0 until one did. A run cancelled or interrupted keeps the
    /// one before.
    #[serde(default)]
    pub counted: u32,
    #[serde(default)]
    pub error: Option<String>,
}

/// One phase to run: `scripts/run_in_image.sh [--env-file FILE] ARGS...`.
pub(super) struct Phase {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_file: Option<PathBuf>,
    pub log: PathBuf,
}

/// Runs phases in the executor image; tests stand in for Docker.
#[async_trait]
pub(super) trait Launcher: Send + Sync {
    /// Run one phase of `execution` from `checkout`; `true` when it
    /// succeeded. Once `cancel` holds `true`, the execution's containers are
    /// stopped and the phase ends as they do.
    async fn run(
        &self,
        checkout: &Path,
        execution: &str,
        phase: Phase,
        cancel: watch::Receiver<bool>,
    ) -> Result<bool>;
    /// Remove every container of `execution`, running or not.
    async fn remove(&self, execution: &str);
}

/// The host side: bash runs the checkout's wrapper, Docker the rest.
struct ImageLauncher {
    /// The Docker CLI that lists and stops containers; tests stand in for it.
    docker: PathBuf,
}

/// What a phase keeps of the worker's environment: where Docker and a
/// temporary directory are, nothing else. Credentials come from the env
/// file, the rest from the phase.
const HOST_ENVIRONMENT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "DOCKER_HOST",
    "DOCKER_CONFIG",
    "DOCKER_CONTEXT",
];

#[async_trait]
impl Launcher for ImageLauncher {
    async fn run(
        &self,
        checkout: &Path,
        execution: &str,
        phase: Phase,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<bool> {
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&phase.log)
            .with_context(|| format!("open {}", phase.log.display()))?;
        let mut command = Command::new("bash");
        command.arg(checkout.join("scripts/run_in_image.sh"));
        if let Some(file) = &phase.env_file {
            command.arg("--env-file").arg(file);
        }
        command
            .args(&phase.args)
            .current_dir(checkout)
            .env_clear()
            .envs(
                HOST_ENVIRONMENT
                    .iter()
                    .filter_map(|name| std::env::var_os(name).map(|value| (*name, value))),
            )
            .envs(phase.env.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .context("start scripts/run_in_image.sh with bash")?;
        // Only this phase's own container stops: never another group's, and
        // never a package or finalize, which what finished depends on.
        let filters = stop_filters(execution, &phase);
        let mut watching = !filters.is_empty();
        let mut stopping = watching && *cancel.borrow();
        loop {
            if stopping {
                // Again until the phase ends: its container may still be
                // starting when the first stop looks for it.
                self.stop(&filters).await;
            }
            tokio::select! {
                status = child.wait() => return Ok(status?.success()),
                changed = cancel.changed(), if watching && !stopping => match changed {
                    Ok(()) => stopping = *cancel.borrow(),
                    // No one can cancel it any more.
                    Err(_) => watching = false,
                },
                () = tokio::time::sleep(Duration::from_secs(5)), if stopping => {}
            }
        }
    }

    async fn remove(&self, execution: &str) {
        let filters = [format!("label=harness-e2e.execution={execution}")];
        let containers = self.containers("-aq", &filters).await;
        if !containers.is_empty() {
            // With the volume a group's Docker daemon keeps its images in.
            let _ = Command::new(&self.docker)
                .arg("rm")
                .arg("-fv")
                .args(&containers)
                .output()
                .await;
        }
    }
}

impl ImageLauncher {
    /// The containers `docker ps <flags>` lists with every label filter.
    async fn containers(&self, flags: &str, filters: &[String]) -> Vec<String> {
        let mut command = Command::new(&self.docker);
        command.args(["ps", flags]);
        for filter in filters {
            command.args(["--filter", filter]);
        }
        match command.output().await {
            Ok(output) => String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            Err(error) => {
                tracing::warn!(?filters, %error, "cannot list the execution's containers");
                Vec::new()
            }
        }
    }

    /// Stop the running containers the filters name; each launcher inside
    /// takes its stack down before it exits.
    async fn stop(&self, filters: &[String]) {
        let containers = self.containers("-q", filters).await;
        if !containers.is_empty() {
            let _ = Command::new(&self.docker)
                .args(["stop", "--time", "30"])
                .args(&containers)
                .output()
                .await;
        }
    }
}

/// The labels of the one container a cancel stops for this phase: a group's
/// by its group, a preparation's by its phase. Nothing for the phases what
/// finished depends on (`package`, `finalize`).
fn stop_filters(execution: &str, phase: &Phase) -> Vec<String> {
    let name = phase.args.first().map(String::as_str).unwrap_or_default();
    if !matches!(name, "group" | "prepare") {
        return Vec::new();
    }
    let mut filters = vec![
        format!("label=harness-e2e.execution={execution}"),
        format!("label=harness-e2e.phase={name}"),
    ];
    if let Some((_, group)) = phase
        .env
        .iter()
        .find(|(key, _)| key == "HARNESS_E2E_CAMPAIGN_GROUP_ID")
    {
        filters.push(format!("label=harness-e2e.group={group}"));
    }
    filters
}

/// The Docker side of the plan store: settings, the launcher, the group
/// slots shared by every execution, and how to cancel a running one.
pub(super) struct Docker {
    pub(super) settings: DockerSettings,
    launcher: Arc<dyn Launcher>,
    groups: Arc<Semaphore>,
    cancels: std::sync::Mutex<HashMap<String, Arc<watch::Sender<bool>>>>,
    /// The access token each running execution's groups sign in with, by
    /// execution: reused while it lasts a group, so one group refreshing
    /// the login never rotates the token another group runs with.
    accesses: std::sync::Mutex<HashMap<String, Access>>,
}

impl Docker {
    pub(super) fn new(settings: DockerSettings) -> Self {
        Self::with_launcher(
            settings,
            Arc::new(ImageLauncher {
                docker: "docker".into(),
            }),
        )
    }

    pub(super) fn with_launcher(settings: DockerSettings, launcher: Arc<dyn Launcher>) -> Self {
        Self {
            groups: Arc::new(Semaphore::new(settings.parallel_groups.max(1))),
            settings,
            launcher,
            cancels: std::sync::Mutex::new(HashMap::new()),
            accesses: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// A channel of its own for each drive of an execution: a drive that is
    /// still ending neither hands its cancel to the next nor takes the next
    /// one's away.
    fn watch(&self, id: &str) -> (Arc<watch::Sender<bool>>, watch::Receiver<bool>) {
        let (sender, receiver) = watch::channel(false);
        let sender = Arc::new(sender);
        self.cancels
            .lock()
            .unwrap()
            .insert(id.to_owned(), sender.clone());
        (sender, receiver)
    }

    pub(super) fn cancel(&self, id: &str) {
        if let Some(sender) = self.cancels.lock().unwrap().get(id) {
            sender.send_replace(true);
        }
    }

    /// Forget a drive's channel, unless a newer drive holds the execution.
    fn forget(&self, id: &str, sender: &Arc<watch::Sender<bool>>) {
        let mut cancels = self.cancels.lock().unwrap();
        if cancels
            .get(id)
            .is_some_and(|held| Arc::ptr_eq(held, sender))
        {
            cancels.remove(id);
        }
    }
}

/// A receiver no one cancels: what finishes an execution always runs.
fn uncancellable() -> watch::Receiver<bool> {
    watch::channel(false).1
}

async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    if cancel.wait_for(|cancelled| *cancelled).await.is_err() {
        std::future::pending::<()>().await;
    }
}

impl PlanStore {
    /// This Console's provider credentials, the worker's `provider_env_file`
    /// and then its environment under them.
    pub(crate) fn credentials(&self) -> Credentials {
        Credentials::new(&self.root, self.docker.settings.provider_env_file.clone())
    }

    fn docker_folder(&self, id: &str) -> PathBuf {
        self.root.join("docker-executions").join(id)
    }

    /// Where a Docker execution keeps its bundles.
    pub(super) fn docker_artifacts(&self, id: &str) -> PathBuf {
        self.docker_folder(id).join("checkout/target/artifacts")
    }

    /// Start an execution, validated and materialized here, in Docker: its
    /// folder is written and it runs in the background. The stack is sent as
    /// YAML; only YAML that is not a stack is refused.
    pub(super) async fn start_docker(
        self: &Arc<Self>,
        mut execution: PlanExecution,
        master: &MasterPlan,
    ) -> Result<PlanExecution> {
        let parameters = execution
            .parameters
            .as_mut()
            .context("a Docker execution needs its parameters")?;
        let stack = parameters
            .stack
            .as_mut()
            .context("Pick the stack the execution runs on in Docker.")?;
        stack.sha256 = artifact::sha256_bytes(stack.yaml.as_bytes());
        let parameters = &*parameters;
        let stack = parameters.stack.as_ref().context("stack")?;
        let summary = stacks::summarize(&stack.yaml)?;
        let inputs = json!({
            "suite": dispatch_suite(parameters, master)?,
            "stack": stack.yaml,
            "model": format!("{}/{}", parameters.provider, parameters.model),
            "profile": parameters.agent,
        });
        let mut warnings = summary
            .warnings
            .iter()
            .map(|warning| format!("Stack {}: {warning}", stack.name))
            .collect::<Vec<_>>();
        if let Some(file) = &self.docker.settings.provider_env_file {
            if !file.is_file() {
                warnings.push(format!(
                    "provider_env_file {} does not exist; only this Console's credentials and the worker's environment reach the providers.",
                    file.display()
                ));
            }
        }
        let credentials = self.credentials();
        let values = credentials.merged()?;
        warnings.extend(credentials.warnings(&values)?);
        warnings.extend(credential_warning(&parameters.provider, &values));
        execution.warnings.extend(warnings);
        let groups = placeholder_groups(&execution.slots);
        execution.slots = group_slots(&groups);
        execution.source = ExecutionSource::Docker {
            attempt: 1,
            phase: "prepare".into(),
            image: None,
            groups,
        };
        let folder = self.docker_folder(&execution.id);
        self.write_checkout(&folder).await?;
        artifact::write_atomic(
            &folder.join("inputs.json"),
            &serde_json::to_vec_pretty(&inputs)?,
        )?;
        self.write_execution(&execution).await?;
        self.spawn_docker(&execution.id, None);
        Ok(execution)
    }

    /// The checkout the wrapper mounts: the embedded Dockerfile, stacks and
    /// the files the scripts read beside them, and the embedded scripts or a
    /// copy of `scripts_dir` as it is now.
    async fn write_checkout(&self, folder: &Path) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let checkout = folder.join("checkout");
        fs::create_dir_all(checkout.join("target/artifacts"))
            .with_context(|| format!("create {}", checkout.display()))?;
        fs::create_dir_all(folder.join("logs"))?;
        fs::write(checkout.join("Dockerfile"), DOCKERFILE)?;
        let stacks = stacks::repository()
            .into_iter()
            .map(|(id, yaml)| (format!("stacks/{id}.yaml"), yaml.into_bytes()));
        let agents = Agents::iter().map(|name| {
            let file = Agents::get(&name).expect("embedded agent profile");
            (format!("config/agents/{name}"), file.data.into_owned())
        });
        for (path, content) in SUPPORT
            .iter()
            .map(|(path, content)| ((*path).to_owned(), content.as_bytes().to_vec()))
            .chain(stacks)
            .chain(agents)
        {
            let path = checkout.join(path);
            fs::create_dir_all(path.parent().context("support file path")?)?;
            fs::write(path, content)?;
        }
        if let Some(scripts) = &self.docker.settings.scripts_dir {
            return copy_tree(scripts, &checkout.join("scripts")).await;
        }
        for name in Scripts::iter() {
            let file = Scripts::get(&name).context("embedded script")?;
            let path = checkout.join("scripts").join(name.as_ref());
            fs::create_dir_all(path.parent().context("script path")?)?;
            fs::write(&path, file.data)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    pub(super) async fn remove_docker_folder(&self, id: &str) {
        let folder = self.docker_folder(id);
        if let Ok(Err(error)) =
            tokio::task::spawn_blocking(move || fs::remove_dir_all(folder)).await
        {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(execution_id = %id, %error, "cannot remove the Docker execution's folder");
            }
        }
    }

    /// Drive an execution in the background; whatever stops it ends it with
    /// the reason, keeping what finished.
    fn spawn_docker(self: &Arc<Self>, id: &str, stopped: Option<String>) {
        let store = self.clone();
        let id = id.to_owned();
        // Subscribed now, so a cancel that arrives before the drive starts counts.
        let (sender, cancel) = self.docker.watch(&id);
        tokio::spawn(async move {
            if let Err(error) = store.drive_docker(&id, cancel, stopped).await {
                let reason = format!("{error:#}");
                tracing::warn!(execution_id = %id, error = %reason, "Docker execution stopped");
                if let Err(error) = store.end_docker(&id, Some(reason)).await {
                    tracing::error!(execution_id = %id, error = %format!("{error:#}"), "cannot record the end of a Docker execution");
                }
            }
            store.docker.forget(&id, &sender);
            store.docker.accesses.lock().unwrap().remove(&id);
        });
    }

    async fn drive_docker(
        &self,
        id: &str,
        cancel: watch::Receiver<bool>,
        stopped: Option<String>,
    ) -> Result<()> {
        let checkout = self
            .docker_folder(id)
            .join("checkout")
            .canonicalize()
            .context("the execution's checkout is gone")?;
        if docker_phase(&self.read_execution(id).await?) == "prepare"
            && !self.prepare_docker(id, &checkout, cancel.clone()).await?
        {
            return self.end_docker(id, None).await;
        }
        self.run_docker_groups(id, &checkout, &cancel).await?;
        // No group left a bundle: nothing to finalize or import.
        if !group_bundles(&checkout.join("target/artifacts"), id) {
            return self.end_docker(id, stopped).await;
        }
        self.finalize_docker(id, &checkout).await?;
        self.import_docker(id, stopped).await
    }

    /// Materialize the suite and assemble the stack, then check out the
    /// groups' fixtures. `false` when it was cancelled.
    async fn prepare_docker(
        &self,
        id: &str,
        checkout: &Path,
        cancel: watch::Receiver<bool>,
    ) -> Result<bool> {
        let folder = self.docker_folder(id);
        let inputs = read_json(&folder.join("inputs.json"))?;
        let key = || vec![("EXECUTION_KEY".to_owned(), id.to_owned())];
        let mut dispatch = key();
        for name in ["suite", "stack", "model", "profile"] {
            dispatch.push((
                format!("DISPATCH_{}", name.to_uppercase()),
                inputs[name].as_str().unwrap_or_default().to_owned(),
            ));
        }
        // The worker's own token (its environment's, else the signed-in
        // `gh`'s, as for the fixtures) spares the API's anonymous limit.
        if let Some(token) = self.github_token().await {
            dispatch.push(("GITHUB_TOKEN".into(), token));
        }
        let mut warnings = Vec::new();
        for step in ["resolve", "build", "materialize", "assemble"] {
            let env = match step {
                "resolve" => dispatch.clone(),
                "build" => {
                    let resolved =
                        read_json(&checkout.join("target/harness-e2e-contract/execution.json"))?;
                    warnings.extend(off_default_branch(&resolved));
                    // Nothing pinned to a commit, nothing to build.
                    let Some(entry) = resolved["builds"].as_str() else {
                        continue;
                    };
                    ensure!(
                        entry
                            .strip_prefix("worker-builds-")
                            .is_some_and(|digest| !digest.is_empty()
                                && digest.bytes().all(|byte| byte.is_ascii_hexdigit())),
                        "prepare resolve named an unexpected build cache entry {entry:?}"
                    );
                    let cache = self.root.join("worker-builds").join(entry);
                    let mut env = key();
                    env.push((
                        "HARNESS_E2E_WORKER_BUILDS".into(),
                        cache.display().to_string(),
                    ));
                    env
                }
                _ => key(),
            };
            let log = folder.join(format!("logs/prepare-{step}.log"));
            // Held until the phase ends, then removed.
            let credentials = match step {
                "assemble" => {
                    let credentials = self.credentials();
                    credentials.phase_file(&credentials.merged()?)?
                }
                _ => None,
            };
            let phase = Phase {
                args: vec!["prepare".into(), step.into()],
                env,
                env_file: credentials.as_ref().map(|file| file.path().to_owned()),
                log: log.clone(),
            };
            if !self
                .docker
                .launcher
                .run(checkout, id, phase, cancel.clone())
                .await?
            {
                if *cancel.borrow() {
                    return Ok(false);
                }
                bail!(
                    "Preparing the execution failed at `prepare {step}`; see {}",
                    log.display()
                );
            }
        }
        let (groups, image) = prepared_groups(checkout)?;
        copy_tree(
            &checkout.join("target/harness-e2e-contract"),
            &checkout.join(format!("target/artifacts/e2e-contract-{id}-gh-1")),
        )
        .await?;
        let mut env = key();
        if groups.iter().any(|group| private_fixtures(&group.group_id)) {
            if let Some(token) = self.github_token().await {
                env.push(("GITHUB_TOKEN".into(), token));
            }
        }
        let log = folder.join("logs/prepare-fixtures.log");
        let fixtures = Phase {
            args: vec!["prepare".into(), "fixtures".into()],
            env,
            env_file: None,
            log: log.clone(),
        };
        let fetched = self
            .docker
            .launcher
            .run(checkout, id, fixtures, cancel.clone())
            .await?;
        if !fetched && *cancel.borrow() {
            return Ok(false);
        }
        let _guard = self.lock.lock().await;
        let mut execution = self.read_execution(id).await?;
        execution.warnings.extend(warnings);
        if !fetched {
            execution.warnings.push(format!(
                "Checking out the groups' fixtures failed (see {}); a group that needs one says so.",
                log.display()
            ));
        }
        execution.slots = group_slots(&groups);
        if let ExecutionSource::Docker {
            phase,
            image: prepared,
            groups: current,
            ..
        } = &mut execution.source
        {
            *phase = "groups".into();
            *prepared = image;
            *current = groups;
        }
        execution.updated_at = now();
        self.write_execution(&execution).await?;
        Ok(true)
    }

    /// The worker's GitHub token, for the private fixture sources: its
    /// environment's, else the signed-in `gh`'s.
    async fn github_token(&self) -> Option<String> {
        if let Some(token) = std::env::var("GITHUB_TOKEN")
            .ok()
            .filter(|token| !token.is_empty())
        {
            return Some(token);
        }
        self.gh(self.github.api_timeout, &["auth", "token"])
            .await
            .ok()
            .map(|token| String::from_utf8_lossy(&token).trim().to_owned())
            .filter(|token| !token.is_empty())
    }

    /// Run every queued group, `parallel_groups` at a time across executions.
    async fn run_docker_groups(
        &self,
        id: &str,
        checkout: &Path,
        cancel: &watch::Receiver<bool>,
    ) -> Result<()> {
        let queued = match &self.read_execution(id).await?.source {
            ExecutionSource::Docker { groups, .. } => groups
                .iter()
                .enumerate()
                .filter(|(_, group)| group.state == "queued")
                .map(|(index, _)| index)
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        self.update_docker(id, |_, phase, _| *phase = "groups".into())
            .await?;
        // ponytail: Kanban groups share the fixture's node_modules install,
        // so they run one at a time; a checkout per group would lift this.
        let kanban = &tokio::sync::Mutex::new(());
        let runs = queued.into_iter().map(|index| async move {
            let ran = self
                .run_docker_group(id, checkout, index, cancel.clone(), kanban)
                .await;
            (index, ran)
        });
        for (index, ran) in futures_util::future::join_all(runs).await {
            // One group's error is that group's: what the others finished is
            // still finalized and imported.
            if let Err(error) = ran {
                let error = format!("{error:#}");
                tracing::warn!(execution_id = %id, %error, "a Docker group failed");
                self.set_group(id, index, "failed", Some(error)).await?;
            }
        }
        Ok(())
    }

    async fn run_docker_group(
        &self,
        id: &str,
        checkout: &Path,
        index: usize,
        mut cancel: watch::Receiver<bool>,
        kanban: &tokio::sync::Mutex<()>,
    ) -> Result<()> {
        let group = match &self.read_execution(id).await?.source {
            ExecutionSource::Docker { groups, .. } => groups[index].clone(),
            _ => bail!("execution {id} is not a Docker execution"),
        };
        // The Kanban turn first, so a group waiting for it holds no slot.
        let kanban = async {
            if group.group_id.starts_with("case-kanban-") {
                Some(kanban.lock().await)
            } else {
                None
            }
        };
        let started = tokio::select! {
            biased;
            () = cancelled(&mut cancel) => None,
            started = async {
                let kanban = kanban.await;
                (kanban, self.docker.groups.clone().acquire_owned().await)
            } => Some(started),
        };
        // Cancelled while it waited, even if its turn came at the same time.
        let Some((_kanban, permit)) = started.filter(|_| !*cancel.borrow()) else {
            return self.set_group(id, index, "cancelled", None).await;
        };
        let _permit = permit?;
        self.set_group(id, index, "running", None).await?;
        let name = format!(
            "e2e-observation-{id}-{}-{}-gh-{}",
            group.campaign_id, group.group_id, group.attempt
        );
        let artifacts = checkout.join("target/artifacts").join(&name);
        if artifacts.exists() {
            fs::remove_dir_all(&artifacts)?;
        }
        let mut env = vec![
            ("EXECUTION_KEY".to_owned(), id.to_owned()),
            (
                "HARNESS_E2E_CONTRACT".into(),
                format!(
                    "target/harness-e2e-contract/contracts/{}.json",
                    group.campaign_id
                ),
            ),
            (
                "HARNESS_E2E_CAMPAIGN_GROUP_ID".into(),
                group.group_id.clone(),
            ),
            (
                "HARNESS_E2E_ARTIFACTS_DIR".into(),
                artifacts.to_string_lossy().into_owned(),
            ),
        ];
        env.extend(
            GROUP_DEADLINES
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        let mirrors = &self.docker.settings.registry_mirrors;
        if !mirrors.is_empty() {
            env.push((
                "HARNESS_E2E_REGISTRY_MIRRORS".into(),
                mirrors
                    .iter()
                    .map(|(registry, mirror)| format!("{registry}={mirror}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ));
        }
        let folder = self.docker_folder(id);
        let log = folder.join(format!(
            "logs/group-{}-{}-{}.log",
            group.campaign_id, group.group_id, group.attempt
        ));
        // One set for the group and the packaging that checks its evidence:
        // a credential changed meanwhile is still looked for, and so is the
        // access token a subscription provider signs in with. What else its
        // login holds is no secret, and goes by name.
        let mut values = self.credentials().merged()?;
        if let Some(access) = self.subscription_access(id).await? {
            values.insert(access.token.0, access.token.1);
            env.extend(access.env);
        }
        let credentials = self.credentials().phase_file(&values)?;
        let succeeded = self
            .docker
            .launcher
            .run(
                checkout,
                id,
                Phase {
                    args: vec!["group".into()],
                    env,
                    env_file: credentials.as_ref().map(|file| file.path().to_owned()),
                    log: log.clone(),
                },
                cancel.clone(),
            )
            .await?;
        drop(credentials);
        let workflow = json!({"runner": "harness-e2e console", "execution_id": id,
            "group_id": group.group_id, "attempt": group.attempt, "job": "group"});
        let packaged = self
            .package(
                id,
                checkout,
                &workflow,
                &[&artifacts],
                ("Group", &name),
                Some(&values),
            )
            .await?;
        let (state, error) = if !packaged {
            (
                "failed",
                Some(format!(
                    "Its evidence did not pass the packaging checks and was not kept; see {}.",
                    folder.join(format!("logs/package-{name}.log")).display()
                )),
            )
        } else if succeeded {
            ("done", None)
        } else if *cancel.borrow() {
            ("cancelled", None)
        } else {
            let failure = read_json(&artifacts.join("failure.json")).unwrap_or(Value::Null);
            (
                "failed",
                Some(failure["error"].as_str().map_or_else(
                    || format!("The group failed; see {}", log.display()),
                    str::to_owned,
                )),
            )
        };
        let ended = matches!(state, "done" | "failed");
        // Its slot and the Kanban turn go to the next group while its runs
        // are installed, before it reads as ended: a group that ended always
        // shows its results.
        drop((_kanban, _permit));
        if ended {
            if let Err(error) = self.import_group(id, &group).await {
                tracing::warn!(execution_id = %id, group_id = %group.group_id, error = %format!("{error:#}"), "cannot install a Docker group's runs; the import at the end tries again");
            }
        }
        self.update_docker(id, |_, _, groups| {
            let current = &mut groups[index];
            (current.state, current.error) = (state.into(), error);
            if ended {
                current.counted = group.attempt;
            }
        })
        .await
        .map(drop)
    }

    /// Install an attempt of a group that ended, as the import at the end
    /// installs it again: its tests report while the other groups run, and
    /// an attempt run again replaces the one before. A group that left no
    /// readable run is left to that import, which says why.
    async fn import_group(&self, id: &str, group: &DockerGroup) -> Result<()> {
        let runner = self.runner()?;
        let execution = self.read_execution(id).await?;
        let bundle = self.docker_artifacts(id).join(format!(
            "e2e-observation-{id}-{}-{}-gh-{}",
            group.campaign_id, group.group_id, group.attempt
        ));
        // A group that left no run (its failure.json says why) has nothing to
        // install: the import at the end says so.
        if directories(&bundle.join("native"))
            .unwrap_or_default()
            .is_empty()
        {
            tracing::info!(execution_id = %id, group_id = %group.group_id, "a Docker group left no run to install");
            return Ok(());
        }
        let previous = execution
            .slots
            .iter()
            .map(|slot| slot.execution_id.clone())
            .filter(|id| !id.is_empty())
            .collect::<BTreeSet<_>>();
        let scratch = self.scratch()?;
        let directory = scratch.path().join("group");
        // Linked: installing moves its native run out, and the import at the
        // end reads the bundle again.
        let installed = async {
            link_tree(&bundle, &directory).await?;
            self.install_group(
                runner,
                &directory,
                (group.round, &group.group_id),
                &previous,
                Some(id),
            )
            .await
        }
        .await;
        let _ = tokio::task::spawn_blocking(move || drop(scratch)).await;
        let (slots, _, _) = installed?;
        let own = |slot: &Slot| slot.round == group.round && slot.group_id == group.group_id;
        let replaced = {
            let _guard = self.lock.lock().await;
            let mut execution = self.read_execution(id).await?;
            let replaced = execution
                .slots
                .iter()
                .filter(|slot| own(slot) && !slot.execution_id.is_empty())
                .map(|slot| slot.execution_id.clone())
                .collect::<BTreeSet<_>>();
            let at = execution
                .slots
                .iter()
                .position(own)
                .unwrap_or(execution.slots.len());
            execution.slots.retain(|slot| !own(slot));
            execution.slots.splice(at..at, slots);
            execution.updated_at = now();
            self.write_execution(&execution).await?;
            replaced
                .into_iter()
                .filter(|native| {
                    execution
                        .slots
                        .iter()
                        .all(|slot| &slot.execution_id != native)
                })
                .collect::<Vec<_>>()
        };
        for native in replaced {
            if let Err(error) = runner.remove(&native).await {
                tracing::warn!(execution_id = %id, native_id = %native, error = %format!("{error:#}"), "cannot remove a run its group's next attempt replaced");
            }
        }
        Ok(())
    }

    /// For a subscription provider, the access token of this machine's login:
    /// the one the execution's groups already got while it lasts a group,
    /// else the login's, refreshed first if it would not. What cannot be had,
    /// or may not last, is a warning; the group runs either way.
    async fn subscription_access(&self, id: &str) -> Result<Option<Access>> {
        let execution = self.read_execution(id).await?;
        let Some(subscription) = execution
            .parameters
            .as_ref()
            .and_then(|parameters| Subscription::from_provider(&parameters.provider))
        else {
            return Ok(None);
        };
        let held = self.docker.accesses.lock().unwrap().get(id).cloned();
        if let Some(access) = held.filter(|access| access.covers(SUBSCRIPTION_BUDGET)) {
            return Ok(Some(access));
        }
        let got = subscription
            .access(self.docker.settings.logins.as_deref(), SUBSCRIPTION_BUDGET)
            .await;
        let note = match &got {
            Ok(access) => access.warning.clone(),
            Err(error) => Some(format!(
                "provider-{} starts without credentials: {error:#}",
                subscription.provider()
            )),
        };
        if let Some(note) = note {
            let _guard = self.lock.lock().await;
            let mut execution = self.read_execution(id).await?;
            if !execution.warnings.contains(&note) {
                execution.warnings.push(note);
                self.write_execution(&execution).await?;
            }
        }
        let access = got.ok();
        if let Some(access) = &access {
            self.docker
                .accesses
                .lock()
                .unwrap()
                .insert(id.to_owned(), access.clone());
        }
        Ok(access)
    }

    /// Hash each root into its bundle-manifest.json, as the workflow does
    /// before it uploads one, checking it for `credentials` (the group's).
    /// A root that holds something unsafe, or that could not be checked, is
    /// replaced by the diagnostic alone: `false` then.
    async fn package(
        &self,
        id: &str,
        checkout: &Path,
        workflow: &Value,
        roots: &[&Path],
        (kind, name): (&str, &str),
        credentials: Option<&BTreeMap<String, String>>,
    ) -> Result<bool> {
        let mut args = vec!["package".to_owned(), workflow.to_string()];
        args.extend(roots.iter().map(|root| root.to_string_lossy().into_owned()));
        let log = self
            .docker_folder(id)
            .join(format!("logs/package-{name}.log"));
        // Whatever stops the check, the tree is not kept unchecked.
        let checked = async {
            let file = match credentials {
                Some(values) => self.credentials().phase_file(values)?,
                None => None,
            };
            self.docker
                .launcher
                .run(
                    checkout,
                    id,
                    Phase {
                        args,
                        env: vec![("EXECUTION_KEY".into(), id.into())],
                        env_file: file.as_ref().map(|file| file.path().to_owned()),
                        log: log.clone(),
                    },
                    uncancellable(),
                )
                .await
        };
        let packaged = match checked.await {
            Ok(packaged) => packaged,
            Err(error) => {
                tracing::warn!(execution_id = %id, error = %format!("{error:#}"), "cannot check {name}");
                let _ = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log)
                    .and_then(|mut file| {
                        std::io::Write::write_all(&mut file, format!("\n{error:#}\n").as_bytes())
                    });
                false
            }
        };
        if !packaged {
            for root in roots {
                if root.exists() {
                    fs::remove_dir_all(root)?;
                }
                fs::create_dir_all(root)?;
                fs::write(
                    root.join("failure.json"),
                    json!({"phase": "artifact_packaging", "outcome": "infra_failed",
                        "error": format!("{kind} artifact validation failed; the unsafe tree was not kept. See {}.", log.display())})
                    .to_string(),
                )?;
            }
        }
        Ok(packaged)
    }

    /// Lay the groups' last attempts out and aggregate them, then package the
    /// root bundle under the execution's attempt.
    async fn finalize_docker(&self, id: &str, checkout: &Path) -> Result<()> {
        let (attempt, groups) = self
            .update_docker(id, |_, phase, _| *phase = "finalize".into())
            .await?;
        let artifacts = checkout.join("target/artifacts");
        let names = directories(&artifacts)?
            .iter()
            .map(|path| super::github::file_name(path))
            .collect::<Vec<_>>();
        // Each group's counted attempt: the last one whose run ended. A group
        // none of whose runs ended shows its last one, whatever it left.
        let mut selected = serde_json::Map::new();
        for group in &groups {
            let stem = format!(
                "e2e-observation-{id}-{}-{}",
                group.campaign_id, group.group_id
            );
            let counted = format!("{stem}-gh-{}", group.counted);
            let chosen = names
                .iter()
                .find(|name| group.counted > 0 && **name == counted)
                .map(String::as_str)
                .or_else(|| {
                    highest_attempt(names.iter().map(String::as_str), |found| found == stem)
                        .map(|(name, _)| name)
                });
            if let Some(name) = chosen {
                // A group whose drive stopped (a worker restart) left its
                // bundle unchecked: it is checked as any other first.
                let bundle = artifacts.join(name);
                if !bundle.join("bundle-manifest.json").is_file() {
                    let workflow = json!({"runner": "harness-e2e console", "execution_id": id,
                        "group_id": group.group_id, "attempt": group.attempt, "job": "finalize"});
                    // Its own set went with the stopped drive: the current one.
                    let values = self.credentials().merged()?;
                    self.package(
                        id,
                        checkout,
                        &workflow,
                        &[&bundle],
                        ("Group", name),
                        Some(&values),
                    )
                    .await?;
                }
                selected.insert(
                    format!("{} · {}", group.campaign_id, group.group_id),
                    json!({"name": name}),
                );
            }
        }
        fs::write(
            checkout.join("target/selected-group-artifacts.json"),
            serde_json::to_vec_pretty(&selected)?,
        )?;
        let log = self
            .docker_folder(id)
            .join(format!("logs/finalize-{attempt}.log"));
        let aggregated = self
            .docker
            .launcher
            .run(
                checkout,
                id,
                Phase {
                    args: vec!["finalize".into()],
                    env: vec![
                        ("EXECUTION_KEY".into(), id.into()),
                        (
                            "HARNESS_E2E_GROUP_ARTIFACTS".into(),
                            "target/artifacts".into(),
                        ),
                    ],
                    env_file: None,
                    log: log.clone(),
                },
                uncancellable(),
            )
            .await?;
        let campaigns = checkout.join("target/harness-e2e-campaign");
        let root = artifacts.join(format!("e2e-observation-{id}-gh-{attempt}"));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let roots = directories(&campaigns).unwrap_or_default();
        if roots.is_empty() {
            fs::create_dir_all(&root)?;
            fs::write(
                root.join("failure.json"),
                json!({"phase": "finalize", "outcome": "infra_failed",
                    "error": format!("The finalizer laid out no campaign; see {}.", log.display())})
                .to_string(),
            )?;
            return Ok(());
        }
        let workflow = json!({"runner": "harness-e2e console", "execution_id": id,
            "attempt": attempt, "job": "finalize"});
        let roots_ref = roots.iter().map(PathBuf::as_path).collect::<Vec<_>>();
        // As on GitHub, the root holds no credential: each group was checked
        // with its own when it was packaged.
        self.package(
            id,
            checkout,
            &workflow,
            &roots_ref,
            ("Root", &format!("root-{attempt}")),
            None,
        )
        .await?;
        fs::rename(&campaigns, &root).context("keep the root bundle")?;
        if !aggregated {
            let _guard = self.lock.lock().await;
            let mut execution = self.read_execution(id).await?;
            let note = format!(
                "The finalizer did not aggregate attempt {attempt} (see {}); its groups were imported without the campaign summary.",
                log.display()
            );
            if !execution.warnings.contains(&note) {
                execution.warnings.push(note);
            }
            self.write_execution(&execution).await?;
        }
        Ok(())
    }

    /// Import the folder as a GitHub run is imported; `stopped` says why the
    /// execution did not run to its end.
    async fn import_docker(&self, id: &str, stopped: Option<String>) -> Result<()> {
        let (attempt, _) = self
            .update_docker(id, |_, phase, _| *phase = "import".into())
            .await?;
        // The import reads the highest root bundle, the one finalize just
        // wrote: the roots before it are never read again, and go before
        // the import makes the execution terminal. Its groups' bundles stay.
        let artifacts = self.docker_artifacts(id);
        let stem = format!("e2e-observation-{id}");
        for path in directories(&artifacts).unwrap_or_default() {
            let superseded = super::github::file_name(&path)
                .rsplit_once("-gh-")
                .is_some_and(|(found, n)| {
                    found == stem && n.parse().is_ok_and(|n: u32| n < attempt)
                });
            if superseded {
                fs::remove_dir_all(&path)
                    .with_context(|| format!("remove the superseded {}", path.display()))?;
            }
        }
        if let Err(error) = self.download_and_install(id, stopped).await {
            return self
                .end_docker(id, Some(format!("Importing its results failed: {error:#}")))
                .await;
        }
        Ok(())
    }

    /// End an execution that will import nothing more: what never ran is
    /// said so, and `reason` is why it stopped.
    async fn end_docker(&self, id: &str, reason: Option<String>) -> Result<()> {
        let _guard = self.lock.lock().await;
        let mut execution = self.read_execution(id).await?;
        let cancelled = execution.cancel_requested;
        if let ExecutionSource::Docker { phase, groups, .. } = &mut execution.source {
            for group in groups
                .iter_mut()
                .filter(|group| matches!(group.state.as_str(), "queued" | "running"))
            {
                group.state = if cancelled {
                    "cancelled"
                } else {
                    "interrupted"
                }
                .into();
            }
            *phase = "done".into();
        }
        follow_groups(&mut execution);
        finish(&mut execution, reason, &self.root)?;
        self.write_execution(&execution).await
    }

    /// Change a Docker execution's attempt, phase or groups under the lock;
    /// answers with its attempt and groups.
    async fn update_docker(
        &self,
        id: &str,
        change: impl FnOnce(&mut u32, &mut String, &mut Vec<DockerGroup>),
    ) -> Result<(u32, Vec<DockerGroup>)> {
        let _guard = self.lock.lock().await;
        let mut execution = self.read_execution(id).await?;
        let ExecutionSource::Docker {
            attempt,
            phase,
            groups,
            ..
        } = &mut execution.source
        else {
            bail!("execution {id} is not a Docker execution");
        };
        change(attempt, phase, groups);
        let answer = (*attempt, groups.clone());
        follow_groups(&mut execution);
        execution.updated_at = now();
        self.write_execution(&execution).await?;
        Ok(answer)
    }

    async fn set_group(
        &self,
        id: &str,
        index: usize,
        state: &str,
        error: Option<String>,
    ) -> Result<()> {
        self.update_docker(id, |_, _, groups| {
            groups[index].state = state.into();
            groups[index].error = error;
        })
        .await
        .map(drop)
    }

    /// Run the groups of a scenario of a finished Docker execution again, in
    /// every round, as the execution's next attempt: then finalize and import
    /// again. The last attempt counts.
    pub(super) async fn rerun_docker(
        self: &Arc<Self>,
        id: &str,
        scenario_id: &str,
    ) -> Result<PlanExecution> {
        let _guard = self.lock.lock().await;
        let mut execution = self.read_execution(id).await?;
        ensure!(
            !execution.active() && execution.state != "importing",
            "Only a finished execution can run a scenario again."
        );
        let ExecutionSource::Docker {
            attempt,
            phase,
            groups,
            ..
        } = &mut execution.source
        else {
            bail!("execution {id} is not a Docker execution");
        };
        ensure!(
            groups.iter().all(|group| !group.campaign_id.is_empty()),
            "This execution stopped before its stack was prepared; Run again starts it anew."
        );
        let matched = groups
            .iter()
            .enumerate()
            .filter(|(_, group)| group.scenarios.iter().any(|id| id == scenario_id))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        ensure!(
            !matched.is_empty(),
            "This execution did not run the scenario '{scenario_id}'."
        );
        *attempt += 1;
        let mut scenarios = Vec::<String>::new();
        for index in matched {
            let group = &mut groups[index];
            (group.state, group.attempt, group.error) = ("queued".into(), *attempt, None);
            for scenario in &group.scenarios {
                if !scenarios.contains(scenario) {
                    scenarios.push(scenario.clone());
                }
            }
        }
        *phase = "groups".into();
        if scenarios.len() > 1 {
            let note = format!(
                "{} run only together, in this order; running one again runs the whole group.",
                scenarios.join(" then ")
            );
            if !execution.warnings.contains(&note) {
                execution.warnings.push(note);
            }
        }
        execution.rerun = Some(Rerun {
            scenarios,
            runs: Vec::new(),
            started_at: now(),
            state: std::mem::replace(&mut execution.state, "running".into()),
            error: execution.error.take(),
            finished_at: execution.finished_at.take(),
        });
        execution.cancel_requested = false;
        execution.updated_at = now();
        self.write_execution(&execution).await?;
        self.spawn_docker(id, None);
        Ok(execution)
    }

    /// The worker restarted during this execution: its containers go, and
    /// what finished is finalized and imported; the rest is interrupted.
    pub(super) async fn restart_docker(
        self: &Arc<Self>,
        mut execution: PlanExecution,
    ) -> Result<()> {
        self.docker.launcher.remove(&execution.id).await;
        let reason = "The worker restarted during this execution; its containers were removed and what did not finish was interrupted. Run a scenario again to run it.".to_owned();
        let ExecutionSource::Docker { phase, groups, .. } = &mut execution.source else {
            return Ok(());
        };
        for group in groups
            .iter_mut()
            .filter(|group| matches!(group.state.as_str(), "queued" | "running"))
        {
            group.state = "interrupted".into();
        }
        if !group_bundles(&self.docker_artifacts(&execution.id), &execution.id) {
            self.write_execution(&execution).await?;
            return self.end_docker(&execution.id, Some(reason)).await;
        }
        *phase = "finalize".into();
        self.write_execution(&execution).await?;
        self.spawn_docker(&execution.id, Some(reason));
        Ok(())
    }
}

/// What an execution says when its model's provider starts without a key:
/// it still runs. A subscription provider signs in with this machine's login
/// instead, and says so when its group cannot.
fn credential_warning(provider: &str, credentials: &BTreeMap<String, String>) -> Option<String> {
    if Subscription::from_provider(provider).is_some() {
        return None;
    }
    match credentials::provider_key(provider) {
        Some(key) if !credentials.contains_key(&key) => Some(format!(
            "{key} is not set (Stacks, provider credentials): provider-{provider} starts without a credential."
        )),
        None if credentials.is_empty() => Some(
            "No provider credential is set (Stacks, provider credentials): the providers start without one."
                .into(),
        ),
        _ => None,
    }
}

fn docker_phase(execution: &PlanExecution) -> &str {
    match &execution.source {
        ExecutionSource::Docker { phase, .. } => phase,
        _ => "",
    }
}

/// A warning for each commit pinned that its repository's default branch
/// does not have, which may be a fork's.
fn off_default_branch(execution: &Value) -> Vec<String> {
    execution["commits"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, pin)| pin["on_default_branch"] == false)
        .map(|(name, pin)| {
            format!(
                "{name} pins {}@{}, which its default branch does not have: it may come from a fork.",
                pin["repository"].as_str().unwrap_or_default(),
                pin["commit"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// What `prepare` sends as `DISPATCH_SUITE`: a suite of the master plan by
/// its id when it runs as reviewed, so its digest is the workflow's for that
/// suite; any other suite whole, as JSON, with every scenario given.
pub(super) fn dispatch_suite(
    parameters: &ExecutionParameters,
    master: &MasterPlan,
) -> Result<String> {
    let suite = parameters.suite.as_ref();
    let scenarios = &parameters.scenarios;
    if let Some(id) = suite.and_then(|suite| suite.id.as_ref()) {
        if master.suites.iter().any(|reviewed| &reviewed.id == id) {
            let snapshot = master.materialize(id)?;
            if canonical(&snapshot.scenario_ids) == canonical(scenarios)
                && snapshot.profile.repetitions == parameters.runs
                && snapshot.profile.technical_retries == parameters.technical_retries
            {
                return Ok(id.clone());
            }
        }
    }
    Ok(serde_json::to_string(&test_plan::Suite {
        id: suite
            .and_then(|suite| suite.id.clone())
            .unwrap_or_else(|| "unnamed".into()),
        label: suite.map(|suite| suite.label.clone()).unwrap_or_default(),
        purpose: String::new(),
        metrics: Vec::new(),
        modules: Vec::new(),
        scenarios: scenarios.clone(),
        scenario_groups: sequential_groups(master)
            .into_iter()
            .filter(|group| group.iter().all(|id| scenarios.contains(id)))
            .collect(),
        repetitions: parameters.runs,
        technical_retries: parameters.technical_retries,
        specs: Vec::new(),
        lane: String::new(),
        workers: Vec::new(),
        areas: Vec::new(),
        disciplines: Vec::new(),
    })?)
}

/// The groups as this worker materialized the suite, until the stack's
/// runner does.
fn placeholder_groups(slots: &[Slot]) -> Vec<DockerGroup> {
    let mut groups: Vec<DockerGroup> = Vec::new();
    for slot in slots {
        match groups
            .iter_mut()
            .find(|group| group.round == slot.round && group.group_id == slot.group_id)
        {
            Some(group) => group.scenarios.push(slot.scenario_id.clone()),
            None => groups.push(DockerGroup {
                round: slot.round,
                campaign_id: String::new(),
                group_id: slot.group_id.clone(),
                scenarios: vec![slot.scenario_id.clone()],
                state: "queued".into(),
                attempt: 1,
                counted: 0,
                error: None,
            }),
        }
    }
    groups
}

/// The groups the stack's runner materialized, from the contracts `prepare`
/// wrote, with the executor image they were prepared in.
fn prepared_groups(checkout: &Path) -> Result<(Vec<DockerGroup>, Option<String>)> {
    let contracts = checkout.join("target/harness-e2e-contract/contracts");
    let resolution = read_json(&contracts.join("resolution.json"))?;
    let mut campaigns = resolution["campaign_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    // Rounds in the order an import reads the campaigns.
    campaigns.sort();
    let mut groups = Vec::new();
    for entry in resolution["matrix"]["include"]
        .as_array()
        .context("resolution.json has no group matrix")?
    {
        let campaign = entry["campaign_id"]
            .as_str()
            .context("a matrix entry names no campaign")?;
        let group_id = entry["group_id"]
            .as_str()
            .context("a matrix entry names no group")?;
        let contract = read_json(&contracts.join(format!("{campaign}.json")))?;
        let scenarios = contract["suite"]["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|group| group["id"] == group_id)
            .and_then(|group| group["scenarios"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        groups.push(DockerGroup {
            round: campaigns.iter().position(|id| id == campaign).unwrap_or(0) as u32 + 1,
            campaign_id: campaign.to_owned(),
            group_id: group_id.to_owned(),
            scenarios,
            state: "queued".into(),
            attempt: 1,
            counted: 0,
            error: None,
        });
    }
    let image = resolution["executor_image"].as_str().map(str::to_owned);
    Ok((groups, image))
}

/// Slots before anything is imported: one per scenario of each group, in
/// its group's state, without a native run.
fn group_slots(groups: &[DockerGroup]) -> Vec<Slot> {
    groups
        .iter()
        .flat_map(|group| {
            group.scenarios.iter().map(|scenario| {
                let mut slot = super::github::slot(group.round, &group.group_id, scenario);
                slot.state = match group.state.as_str() {
                    "queued" => "pending",
                    "running" => "running",
                    "done" | "failed" => "finished",
                    _ => "not_run",
                }
                .into();
                slot.error.clone_from(&group.error);
                slot
            })
        })
        .collect()
}

/// Whether a group of the execution left a bundle, in any attempt.
fn group_bundles(artifacts: &Path, id: &str) -> bool {
    let prefix = format!("e2e-observation-{id}-");
    directories(artifacts)
        .unwrap_or_default()
        .iter()
        .any(|path| {
            super::github::file_name(path)
                .strip_prefix(&prefix)
                .is_some_and(|rest| !rest.starts_with("gh-"))
        })
}

/// Until an execution's first import, and while nothing is installed, its
/// slots follow its groups: a group's installed runs, else one slot per
/// scenario in the group's state. A scenario run again keeps what the last
/// import said until its group's next attempt is installed.
fn follow_groups(execution: &mut PlanExecution) {
    let ExecutionSource::Docker { groups, .. } = &execution.source else {
        return;
    };
    if execution.rerun.is_some() && !placeholders(&execution.slots) {
        return;
    }
    execution.slots = groups
        .iter()
        .flat_map(|group| {
            let installed = execution
                .slots
                .iter()
                .filter(|slot| {
                    slot.round == group.round
                        && slot.group_id == group.group_id
                        && !slot.execution_id.is_empty()
                })
                .cloned()
                .collect::<Vec<_>>();
            if installed.is_empty() {
                group_slots(std::slice::from_ref(group))
            } else {
                installed
            }
        })
        .collect();
}

/// Nothing was imported yet: the slots stand for the groups.
fn placeholders(slots: &[Slot]) -> bool {
    slots.iter().all(|slot| slot.execution_id.is_empty())
}

/// Groups whose fixtures are private repositories.
fn private_fixtures(group_id: &str) -> bool {
    group_id.starts_with("case-registry-") || group_id == "case-trending-topics-build"
}

/// Copy a directory tree, as `cp -a` does, to `destination`, which must not
/// exist yet.
pub(super) async fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    cp("-a", source, destination).await
}

/// `copy_tree` with hard links where the file system allows them: for a
/// tree that stays where it is and whose files are never changed in place
/// (bundles), without taking its size again.
pub(super) async fn link_tree(source: &Path, destination: &Path) -> Result<()> {
    if cp("-al", source, destination).await.is_ok() {
        return Ok(());
    }
    if destination.exists() {
        fs::remove_dir_all(destination)?;
    }
    copy_tree(source, destination).await
}

async fn cp(flags: &str, source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let output = Command::new("cp")
        .arg(flags)
        .arg(source)
        .arg(destination)
        .output()
        .await
        .context("run cp")?;
    ensure!(
        output.status.success(),
        "copy {} to {}: {}",
        source.display(),
        destination.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use tokio::sync::Mutex;

    use super::super::tests::{database, exact_stack_bundle, suite_parameters, FakeRunner};
    use super::super::{github, ExecutionStack, Runner, Where};
    use super::*;
    use crate::control::{execution_id_for_key, RunRequest};

    /// One phase as the fake Docker saw it.
    #[derive(Debug, Clone)]
    struct Call {
        args: Vec<String>,
        env: HashMap<String, String>,
        env_file: Option<PathBuf>,
        /// The env file's content and mode while the phase ran.
        credentials: Option<(String, u32)>,
    }

    type DuringGroup = Box<dyn Fn(&str) + Send>;

    /// Stands in for Docker: each phase leaves what the real one leaves.
    #[derive(Default)]
    struct FakeLauncher {
        calls: std::sync::Mutex<Vec<Call>>,
        running: AtomicUsize,
        most: AtomicUsize,
        /// Groups that run until they are cancelled.
        hold: std::sync::Mutex<BTreeSet<String>>,
        /// Groups whose run errs before it ends (the disk is full).
        broken: std::sync::Mutex<BTreeSet<String>>,
        /// Groups whose packaging errs.
        broken_package: std::sync::Mutex<BTreeSet<String>>,
        /// Called while a group runs, with its group id.
        during_group: std::sync::Mutex<Option<DuringGroup>>,
        removed: std::sync::Mutex<Vec<String>>,
    }

    impl FakeLauncher {
        fn calls(&self, phase: &str) -> Vec<Call> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|call| call.args[0] == phase)
                .cloned()
                .collect()
        }
    }

    #[async_trait]
    impl Launcher for FakeLauncher {
        async fn run(
            &self,
            checkout: &Path,
            execution: &str,
            phase: Phase,
            mut cancel: watch::Receiver<bool>,
        ) -> Result<bool> {
            use std::os::unix::fs::PermissionsExt;
            let env = phase.env.iter().cloned().collect::<HashMap<_, _>>();
            let credentials = match &phase.env_file {
                Some(file) => Some((
                    fs::read_to_string(file)?,
                    fs::metadata(file)?.permissions().mode() & 0o777,
                )),
                None => None,
            };
            self.calls.lock().unwrap().push(Call {
                args: phase.args.clone(),
                env: env.clone(),
                env_file: phase.env_file.clone(),
                credentials,
            });
            fs::write(&phase.log, phase.args.join(" "))?;
            let contracts = checkout.join("target/harness-e2e-contract");
            match phase.args[1..]
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["resolve"] => {
                    fs::create_dir_all(&contracts)?;
                    let suite = &env["DISPATCH_SUITE"];
                    let mut execution =
                        json!({"suite": suite, "stack": "inline", "model": env["DISPATCH_MODEL"]});
                    if env["DISPATCH_STACK"].contains("commit:") {
                        execution["builds"] = json!("worker-builds-0123abcd");
                        execution["commits"] = json!({"harness": {"commit": "3f2a9c1".repeat(5),
                            "repository": "someone/fork", "on_default_branch": false}});
                    }
                    fs::write(contracts.join("execution.json"), execution.to_string())?;
                    fs::write(contracts.join("stack.yaml"), &env["DISPATCH_STACK"])?;
                }
                ["build"] => {}
                ["materialize"] => {
                    let master = test_plan::embedded()?;
                    let execution = read_json(&contracts.join("execution.json"))?;
                    let suite = execution["suite"].as_str().unwrap_or_default();
                    let snapshot = if suite.starts_with('{') {
                        master.materialize_suite(serde_json::from_str(suite)?)?
                    } else {
                        master.materialize(suite)?
                    };
                    fs::write(contracts.join("suite.json"), serde_json::to_vec(&snapshot)?)?;
                }
                ["assemble"] => {
                    let snapshot = read_json(&contracts.join("suite.json"))?;
                    write_contracts(&contracts, &snapshot)?;
                    let requested = fs::read_to_string(contracts.join("stack.yaml"))?;
                    fs::write(
                        contracts.join("stack.yaml"),
                        format!("# assembled\n{requested}"),
                    )?;
                }
                ["fixtures"] => {}
                [] if phase.args[0] == "group" => {
                    let group = env["HARNESS_E2E_CAMPAIGN_GROUP_ID"].clone();
                    let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
                    self.most.fetch_max(running, Ordering::SeqCst);
                    let artifacts = PathBuf::from(&env["HARNESS_E2E_ARTIFACTS_DIR"]);
                    if let Some(during) = self.during_group.lock().unwrap().as_ref() {
                        during(&group);
                    }
                    let held = self.hold.lock().unwrap().contains(&group);
                    if self.broken.lock().unwrap().contains(&group) {
                        self.running.fetch_sub(1, Ordering::SeqCst);
                        bail!("write the group's log: no space left on device");
                    }
                    let succeeded = if held {
                        cancelled(&mut cancel).await;
                        fs::create_dir_all(&artifacts)?;
                        fs::write(
                            artifacts.join("failure.json"),
                            json!({"phase": "execution", "error": "stopped"}).to_string(),
                        )?;
                        false
                    } else {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        let contract = checkout.join(&env["HARNESS_E2E_CONTRACT"]);
                        write_group_bundle(&artifacts, &contract, execution, &group)?;
                        true
                    };
                    self.running.fetch_sub(1, Ordering::SeqCst);
                    return Ok(succeeded);
                }
                [_, roots @ ..] if phase.args[0] == "package" => {
                    if self
                        .broken_package
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|group| roots.iter().any(|root| root.contains(group.as_str())))
                    {
                        bail!("create the credentials file for a phase: no space left on device");
                    }
                    for root in roots {
                        fs::write(Path::new(root).join("bundle-manifest.json"), "{}")?;
                    }
                }
                [] if phase.args[0] == "finalize" => {
                    restore(checkout, &env["HARNESS_E2E_GROUP_ARTIFACTS"]).await?;
                }
                other => bail!("unexpected phase {other:?}"),
            }
            Ok(true)
        }

        async fn remove(&self, execution: &str) {
            self.removed.lock().unwrap().push(execution.into());
        }
    }

    /// The contracts `prepare assemble` writes for a materialized suite.
    fn write_contracts(contracts: &Path, snapshot: &Value) -> Result<()> {
        let campaigns = snapshot["campaigns"].as_array().context("campaigns")?;
        let mut include = Vec::new();
        for campaign in campaigns {
            let id = campaign["campaign_id"].as_str().context("campaign id")?;
            fs::create_dir_all(contracts.join("contracts"))?;
            fs::write(
                contracts.join(format!("contracts/{id}.json")),
                json!({"suite": {"groups": campaign["groups"]}}).to_string(),
            )?;
            for group in campaign["groups"].as_array().context("groups")? {
                include.push(json!({"campaign_id": id, "group_id": group["id"]}));
            }
        }
        fs::write(
            contracts.join("contracts/resolution.json"),
            json!({"campaign_ids": campaigns.iter().map(|c| &c["campaign_id"]).collect::<Vec<_>>(),
                "matrix": {"include": include},
                "executor_image": "ghcr.io/iii-hq/harness-e2e@sha256:dd"})
            .to_string(),
        )?;
        fs::write(contracts.join("worker-compose.lock"), "containers: {}\n")?;
        Ok(())
    }

    /// The native run one group leaves beside the contract it ran. Keyed as
    /// `exact_stack_campaign.py` keys it, by what it runs and never by the
    /// attempt: a group run again runs under the same native id.
    fn write_group_bundle(
        artifacts: &Path,
        contract: &Path,
        execution: &str,
        group: &str,
    ) -> Result<String> {
        let scenarios = read_json(contract)?["suite"]["groups"]
            .as_array()
            .context("groups")?
            .iter()
            .find(|entry| entry["id"] == group)
            .context("group")?["scenarios"]
            .clone();
        let digest = |c: &str| format!("sha256:{}", c.repeat(64));
        // As exact_stack_campaign.py writes it: the plan is the execution's.
        let run_contract = json!({
            "mode": {"environment": "demonstration", "decision": "observe_only"},
            "target": {"application": "harness", "version": "1.8.0", "stack": {"mode": "source",
                "workers_repository": "iii-hq/workers", "workers_revision": "0".repeat(40)}},
            "plan": {"id": execution, "revision": "1", "sha256": digest("a"), "catalog_sha256": digest("b")},
            "runner": {"name": "harness-e2e", "version": "0.17.0", "revision": "1".repeat(40)},
            "attempt": 1,
            "selected_cases": scenarios.as_array().context("scenarios")?.iter().enumerate()
                .map(|(seed, scenario)| json!({"scenario_id": scenario, "behavior_sha256": digest("c"),
                    "case_id": format!("{}:v1:seed-{seed}", scenario.as_str().unwrap_or_default()),
                    "seed": seed, "inputs_sha256": digest("d"), "contract_sha256": digest("e")}))
                .collect::<Vec<_>>(),
            "correlation": {"system": "release-control", "deployment_id": "pr-r01", "operation_id": "pr-r01"},
        });
        let request: RunRequest = serde_json::from_value(json!({
            "idempotency_key": format!("{execution}:{group}"), "label": group,
            "lane": "local", "model": "model", "provider": "provider",
            "scenarios": scenarios, "runs": 1, "technical_retries": 0,
            "run_contract": run_contract,
        }))?;
        fs::create_dir_all(artifacts.join("stack"))?;
        let native = FakeRunner::new(artifacts.join("native")).native_record(request.clone())?;
        fs::write(
            artifacts.join("run-request.json"),
            serde_json::to_vec(&request)?,
        )?;
        fs::copy(contract, artifacts.join("stack-lock.json"))?;
        Ok(native.execution_id)
    }

    /// What `finalize restore` lays out: each campaign's selected groups.
    async fn restore(checkout: &Path, bundles: &str) -> Result<()> {
        let selected = read_json(&checkout.join("target/selected-group-artifacts.json"))?;
        let contracts = checkout.join("target/harness-e2e-contract/contracts");
        let campaigns = checkout.join("target/harness-e2e-campaign");
        for contract in directories(&contracts)
            .unwrap_or_default()
            .into_iter()
            .chain(
                fs::read_dir(&contracts)?
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<std::io::Result<Vec<_>>>()?,
            )
        {
            let name = github::file_name(&contract);
            let Some(campaign) = name.strip_suffix(".json").filter(|n| *n != "resolution") else {
                continue;
            };
            let root = campaigns.join(campaign);
            fs::create_dir_all(root.join("groups"))?;
            fs::copy(&contract, root.join("stack-lock.json"))?;
            for group in read_json(&contract)?["suite"]["groups"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let group = group["id"].as_str().context("group id")?;
                let destination = root.join("groups").join(group);
                match selected[format!("{campaign} · {group}")]["name"].as_str() {
                    Some(name) => {
                        link_tree(&checkout.join(bundles).join(name), &destination).await?
                    }
                    None => {
                        fs::create_dir_all(&destination)?;
                        fs::write(
                            destination.join("failure.json"),
                            json!({"error": "group observation artifact was not available"})
                                .to_string(),
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    fn docker_store(
        root: &Path,
        runner: Arc<FakeRunner>,
        launcher: Arc<FakeLauncher>,
        settings: DockerSettings,
    ) -> Arc<PlanStore> {
        Arc::new(PlanStore {
            root: root.into(),
            persistence: Some(database(root).persistence()),
            runner: Some(runner),
            github: github::GithubCli::default(),
            docker: Docker::with_launcher(settings, launcher),
            changes: tokio::sync::broadcast::channel(64).0,
            lock: Mutex::new(()),
            attempts: AtomicU64::new(0),
            saved: Default::default(),
            saved_writes: Mutex::new(()),
            saved_revision: AtomicU64::new(0),
            saved_stale: Default::default(),
        })
    }

    /// The repository's `default` stack, to run `pr` on in Docker.
    fn docker_parameters(suite: &str) -> ExecutionParameters {
        ExecutionParameters {
            r#where: Where::Docker,
            stack: Some(ExecutionStack {
                name: "default".into(),
                yaml: stacks::repository().remove("default").unwrap(),
                sha256: "sha256:ignored".into(),
            }),
            ..suite_parameters(suite)
        }
    }

    /// Wait until `done` holds for the execution.
    async fn until(
        store: &PlanStore,
        id: &str,
        done: impl Fn(&PlanExecution) -> bool,
    ) -> PlanExecution {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let execution = store.read_execution(id).await.unwrap();
                if done(&execution) {
                    return execution;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the Docker execution did not get there")
    }

    fn settled(execution: &PlanExecution) -> bool {
        !execution.active() && docker_phase(execution) == "done"
    }

    fn groups(execution: &PlanExecution) -> Vec<(String, String, u32)> {
        match &execution.source {
            ExecutionSource::Docker { groups, .. } => groups
                .iter()
                .map(|group| (group.group_id.clone(), group.state.clone(), group.attempt))
                .collect(),
            other => panic!("not a Docker execution: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_docker_execution_prepares_runs_its_groups_two_at_a_time_and_imports_its_folder() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let runner = Arc::new(FakeRunner::new(data.clone()));
        let launcher = Arc::new(FakeLauncher::default());
        let providers = root.path().join("providers.env");
        fs::write(
            &providers,
            "DEEPSEEK_API_KEY=sk-file-9f1c\nZAI_API_KEY=sk-zai-9f1c\n",
        )
        .unwrap();
        let store = docker_store(
            &data,
            runner.clone(),
            launcher.clone(),
            DockerSettings {
                provider_env_file: Some(providers.clone()),
                registry_mirrors: BTreeMap::from([
                    ("mcr.microsoft.com".into(), "http://mirror:5001".into()),
                    ("docker.io".into(), "http://mirror:5000".into()),
                ]),
                ..DockerSettings::default()
            },
        );
        // The Console's credentials over the worker's file.
        let credentials = store.credentials();
        credentials
            .set("DEEPSEEK_API_KEY", "sk-console-9f1c")
            .unwrap();
        credentials.set("OPENAI_API_KEY", "sk-openai-9f1c").unwrap();
        let started = store
            .start_execution(docker_parameters("pr"), "In Docker")
            .await
            .unwrap();
        let id = started.id.clone();
        // At once: its groups as this worker materializes the suite, queued.
        let placeholders = groups(&started);
        assert_eq!(placeholders.len(), 4);
        assert!(placeholders.iter().all(|(_, state, _)| state == "queued"));
        assert!(started
            .slots
            .iter()
            .all(|slot| slot.state == "pending" && slot.execution_id.is_empty()));
        let folder = data.join("docker-executions").join(&id);
        let inputs = read_json(&folder.join("inputs.json")).unwrap();
        assert_eq!(inputs["suite"], "pr");
        assert_eq!(inputs["model"], "provider/model");
        assert_eq!(inputs["stack"], stacks::repository()["default"]);
        assert!(!fs::read_to_string(folder.join("inputs.json"))
            .unwrap()
            .contains("9f1c"));
        assert_eq!(
            fs::read_to_string(folder.join("checkout/Dockerfile")).unwrap(),
            DOCKERFILE
        );
        for support in [
            "config/results-contract.json",
            "schemas/results.json",
            "src/scenarios/kanban/catalog.json",
            "stacks/default.yaml",
        ] {
            assert!(folder.join("checkout").join(support).is_file(), "{support}");
        }
        // The aggregator's result contract loads from the checkout alone.
        let loaded = std::process::Command::new("python3")
            .args(["-c", "import result_contract"])
            .current_dir(folder.join("checkout/scripts"))
            .status()
            .unwrap();
        assert!(loaded.success());
        for script in ["executor.sh", "run_in_image.sh", "kanban_eval/bootstrap.py"] {
            let mode = fs::metadata(folder.join("checkout/scripts").join(script))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "{script}");
        }

        let done = until(&store, &id, settled).await;
        assert_eq!(done.state, "completed", "{:?}", done.error);
        let ExecutionSource::Docker {
            attempt,
            image,
            groups: ran,
            ..
        } = &done.source
        else {
            panic!("{:?}", done.source);
        };
        assert_eq!(*attempt, 1);
        assert_eq!(
            image.as_deref(),
            Some("ghcr.io/iii-hq/harness-e2e@sha256:dd")
        );
        assert!(ran
            .iter()
            .all(|group| group.state == "done" && group.campaign_id == "pr-r01"));
        // Imported as a GitHub run is: every slot an ordinary retained run.
        assert_eq!(done.slots.len(), 4);
        for slot in &done.slots {
            assert_eq!(slot.state, "finished");
            assert!(runner.record(&slot.execution_id).await.is_some());
        }
        assert!(done.measurements.is_some());
        let parameters = done.parameters.as_ref().unwrap();
        assert_eq!(parameters.r#where, Where::Docker);
        assert_eq!(parameters.suite.as_ref().unwrap().id.as_deref(), Some("pr"));
        assert_eq!(
            parameters.suite.as_ref().unwrap().sha256,
            test_plan::embedded()
                .unwrap()
                .materialize("pr")
                .unwrap()
                .profile_sha256
        );
        // The stack as its contract recorded it, named as it was picked.
        let stack = parameters.stack.as_ref().unwrap();
        let recorded = format!("# assembled\n{}", stacks::repository()["default"]);
        assert_eq!(
            (stack.name.as_str(), stack.yaml.as_str()),
            ("default", recorded.as_str())
        );
        assert_eq!(stack.sha256, artifact::sha256_bytes(recorded.as_bytes()));
        assert_eq!(done.label.as_deref(), Some("In Docker"));

        // Two groups at a time, each with the provider credentials by file.
        assert_eq!(launcher.most.load(Ordering::SeqCst), 2);
        let merged = "DEEPSEEK_API_KEY=sk-console-9f1c\nOPENAI_API_KEY=sk-openai-9f1c\nZAI_API_KEY=sk-zai-9f1c\n";
        let phases = launcher
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| match call.args[0].as_str() {
                "prepare" => call.args.join(" "),
                phase => phase.to_owned(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            &phases[..4],
            [
                "prepare resolve",
                "prepare materialize",
                "prepare assemble",
                "prepare fixtures"
            ]
        );
        // A stack that pins no commit has nothing to build.
        assert!(launcher
            .calls("prepare")
            .iter()
            .all(|call| !call.env.contains_key("HARNESS_E2E_WORKER_BUILDS")));
        // Each group packaged after it ran, then the root after the finalizer.
        assert_eq!(phases[phases.len() - 2..], ["finalize", "package"]);
        assert_eq!(phases.iter().filter(|phase| *phase == "package").count(), 5);
        let root_package = launcher.calls("package").pop().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&root_package.args[1]).unwrap(),
            json!({"runner": "harness-e2e console", "execution_id": id, "attempt": 1, "job": "finalize"})
        );
        for call in launcher.calls.lock().unwrap().iter() {
            // What the stack starts with and what a group's packaging checks
            // its evidence for; each in a private file of its own in the data
            // directory, gone once the phase ended. The root holds none, as
            // on GitHub.
            let group_package = call.args[0] == "package" && call.args[1].contains("group_id");
            let credentials = call.args[0] == "group"
                || group_package
                || call.args[..] == ["prepare", "assemble"];
            assert_eq!(call.env_file.is_some(), credentials, "{:?}", call.args);
            if let Some(file) = &call.env_file {
                assert_eq!(call.credentials, Some((merged.to_owned(), 0o600)));
                assert!(
                    file.starts_with(data.join(".phase-credentials")),
                    "{}",
                    file.display()
                );
                assert!(!file.exists(), "{} outlived its phase", file.display());
            }
            assert_eq!(call.env["EXECUTION_KEY"], id);
            // Only a group runs a Docker daemon to pull through them.
            assert_eq!(
                call.env
                    .get("HARNESS_E2E_REGISTRY_MIRRORS")
                    .map(String::as_str),
                (call.args[0] == "group")
                    .then_some("docker.io=http://mirror:5000 mcr.microsoft.com=http://mirror:5001"),
                "{:?}",
                call.args
            );
        }
        let group = &launcher.calls("group")[0];
        assert_eq!(
            group.env["HARNESS_E2E_CONTRACT"],
            "target/harness-e2e-contract/contracts/pr-r01.json"
        );
        assert_eq!(group.env["HARNESS_E2E_SUITE_DEADLINE_SECONDS"], "10200");
        // No value is anywhere in the data directory but the store's file.
        let mut folders = vec![data.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path != data.join(credentials::FILE) {
                    // Whole values: "9f1c" alone turns up in random hex ids.
                    let bytes = fs::read(&path).unwrap();
                    for secret in [
                        "sk-file-9f1c",
                        "sk-zai-9f1c",
                        "sk-console-9f1c",
                        "sk-openai-9f1c",
                    ] {
                        assert!(
                            !bytes
                                .windows(secret.len())
                                .any(|window| window == secret.as_bytes()),
                            "{} holds a credential",
                            path.display()
                        );
                    }
                }
            }
        }
        // Every artifact under the name the workflow gives it.
        let mut names = directories(&store.docker_artifacts(&id))
            .unwrap()
            .iter()
            .map(|path| github::file_name(path))
            .collect::<Vec<_>>();
        names.sort();
        let mut expected = vec![
            format!("e2e-contract-{id}-gh-1"),
            format!("e2e-observation-{id}-gh-1"),
        ];
        for group in [
            "case-minimal-path",
            "case-persistent-state",
            "case-shell-coder-sandbox",
            "case-tool-contract-recovery",
        ] {
            expected.push(format!("e2e-observation-{id}-pr-r01-{group}-gh-1"));
        }
        expected.sort();
        assert_eq!(names, expected);

        // Running a scenario again runs its group as attempt 2, finalizes
        // and imports again: the last attempt counts.
        let before = done.slots.clone();
        let rerun = store.rerun_scenario(&id, "minimal_path").await.unwrap();
        assert_eq!(rerun.state, "running");
        assert_eq!(
            rerun.rerun.as_ref().unwrap().scenarios,
            vec!["minimal_path".to_owned()]
        );
        let again = until(&store, &id, |execution| {
            settled(execution) && execution.rerun.is_none()
        })
        .await;
        assert_eq!(again.state, "completed", "{:?}", again.error);
        assert!(matches!(
            again.source,
            ExecutionSource::Docker { attempt: 2, .. }
        ));
        let reran = launcher.calls("group");
        assert_eq!(reran.len(), 5);
        assert!(
            reran[4].env["HARNESS_E2E_ARTIFACTS_DIR"].ends_with("pr-r01-case-minimal-path-gh-2")
        );
        let artifacts = store.docker_artifacts(&id);
        // The root it no longer reads goes; every group's bundle stays.
        assert!(artifacts
            .join(format!("e2e-observation-{id}-gh-2"))
            .is_dir());
        assert!(!artifacts
            .join(format!("e2e-observation-{id}-gh-1"))
            .exists());
        assert!(artifacts
            .join(format!(
                "e2e-observation-{id}-pr-r01-case-minimal-path-gh-1"
            ))
            .is_dir());
        // The same native id, as a re-run job's on GitHub, now holding the
        // new attempt's evidence, linked rather than copied.
        let native = execution_id_for_key(&format!("{id}:case-minimal-path"));
        for (old, new) in before.iter().zip(&again.slots) {
            assert_eq!(new.execution_id, old.execution_id);
        }
        assert_eq!(again.slots[0].execution_id, native);
        assert!(runner.record(&native).await.is_some());
        let installed = fs::metadata(data.join(&native).join("results.json")).unwrap();
        let bundle = |attempt: u32| {
            fs::metadata(artifacts.join(format!(
                "e2e-observation-{id}-pr-r01-case-minimal-path-gh-{attempt}/native/{native}/results.json"
            )))
            .unwrap()
        };
        use std::os::unix::fs::MetadataExt;
        assert_eq!(installed.ino(), bundle(2).ino());
        assert_ne!(installed.ino(), bundle(1).ino());
        assert_eq!(
            groups(&again)
                .iter()
                .map(|(group, _, attempt)| (group.as_str(), *attempt))
                .collect::<Vec<_>>(),
            vec![
                ("case-minimal-path", 2),
                ("case-persistent-state", 1),
                ("case-tool-contract-recovery", 1),
                ("case-shell-coder-sandbox", 1),
            ]
        );

        // Run again and cancelled before its group ended, the attempt that
        // ended still counts.
        launcher
            .hold
            .lock()
            .unwrap()
            .insert("case-minimal-path".into());
        store.rerun_scenario(&id, "minimal_path").await.unwrap();
        until(&store, &id, |execution| {
            groups(execution)
                .iter()
                .any(|(group, state, _)| group == "case-minimal-path" && state == "running")
        })
        .await;
        store.cancel(&id).await.unwrap();
        let kept = until(&store, &id, |execution| {
            settled(execution) && execution.rerun.is_none()
        })
        .await;
        assert_eq!(kept.state, "completed", "{:?}", kept.error);
        assert!(kept.warnings.contains(
            &"Running minimal_path again was cancelled; what it did not run keeps its previous attempt."
                .to_owned()
        ));
        assert!(matches!(
            kept.source,
            ExecutionSource::Docker { attempt: 3, .. }
        ));
        let slot = &kept.slots[0];
        assert_eq!(
            (
                slot.execution_id.as_str(),
                slot.state.as_str(),
                slot.error.as_deref()
            ),
            (native.as_str(), "finished", None)
        );
        assert!(slot.eligible);
        let installed = fs::metadata(data.join(&native).join("results.json")).unwrap();
        assert_eq!(installed.ino(), bundle(2).ino());
    }

    #[tokio::test]
    async fn cancelling_stops_the_running_group_and_keeps_what_finished() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let launcher = Arc::new(FakeLauncher::default());
        launcher
            .hold
            .lock()
            .unwrap()
            .insert("case-persistent-state".into());
        let runner = Arc::new(FakeRunner::new(data.clone()));
        let store = docker_store(
            &data,
            runner.clone(),
            launcher.clone(),
            DockerSettings {
                parallel_groups: 1,
                ..DockerSettings::default()
            },
        );
        let id = store
            .start_execution(docker_parameters("pr"), "")
            .await
            .unwrap()
            .id;
        let running = until(&store, &id, |execution| {
            groups(execution)
                .iter()
                .any(|(group, state, _)| group == "case-persistent-state" && state == "running")
                && !execution.slots[0].execution_id.is_empty()
        })
        .await;
        // While it runs, its slots follow its groups; the group that ended
        // is installed already, long before anything is finalized.
        let native = running.slots[0].execution_id.clone();
        assert_eq!(running.slots[0].state, "finished");
        assert_eq!(running.slots[0].observed, 1);
        assert!(runner.record(&native).await.is_some());
        assert!(launcher.calls("finalize").is_empty());
        assert_eq!(running.slots[1].state, "running");
        assert!(running.slots[1].execution_id.is_empty());
        // What the Console reads: the ended group's report, the running
        // one's and the queued ones' states.
        let detail = store.execution_detail(&id, &[]).await.unwrap().unwrap();
        let reports = detail["reports"].as_array().unwrap();
        assert_eq!(reports[0]["available"], true);
        assert_eq!(reports[0]["native_execution_id"], native.as_str());
        assert_eq!(reports[1]["state"], "running");
        assert!(reports[2..]
            .iter()
            .all(|report| report["state"] == "queued" && report["available"] == false));
        store.cancel(&id).await.unwrap();
        let cancelled = until(&store, &id, settled).await;
        assert_eq!(cancelled.state, "cancelled");
        assert_eq!(
            groups(&cancelled)
                .into_iter()
                .map(|(_, state, _)| state)
                .collect::<Vec<_>>(),
            ["done", "cancelled", "cancelled", "cancelled"]
        );
        // The two queued groups never started.
        assert_eq!(launcher.calls("group").len(), 2);
        let [finished, stopped, never, _] = cancelled.slots.as_slice() else {
            panic!("{:?}", cancelled.slots);
        };
        // What it installed before the cancel stays, the import at the end
        // installing it again under the same id.
        assert_eq!(finished.state, "finished");
        assert_eq!(finished.execution_id, native);
        assert!(runner.record(&native).await.is_some());
        assert_eq!(stopped.error.as_deref(), Some("stopped"));
        assert!(stopped.execution_id.is_empty());
        assert_eq!(
            never.error.as_deref(),
            Some("group observation artifact was not available")
        );
    }

    #[tokio::test]
    async fn a_worker_restart_removes_the_containers_and_imports_what_finished() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let runner = Arc::new(FakeRunner::new(data.clone()));
        let launcher = Arc::new(FakeLauncher::default());
        let store = docker_store(
            &data,
            runner.clone(),
            launcher.clone(),
            DockerSettings::default(),
        );
        // As the stopped worker left it: prepared, one group done, one running.
        let id = "plan-restarted".to_owned();
        let folder = store.docker_folder(&id);
        let contracts = folder.join("checkout/target/harness-e2e-contract");
        let snapshot =
            serde_json::to_value(test_plan::embedded().unwrap().materialize("pr").unwrap())
                .unwrap();
        write_contracts(&contracts, &snapshot).unwrap();
        fs::write(
            contracts.join("stack.yaml"),
            "iii: 0.24.2\ncontainers: {}\n",
        )
        .unwrap();
        copy_tree(
            &contracts,
            &store
                .docker_artifacts(&id)
                .join(format!("e2e-contract-{id}-gh-1")),
        )
        .await
        .unwrap();
        fs::create_dir_all(folder.join("logs")).unwrap();
        let native = write_group_bundle(
            &store.docker_artifacts(&id).join(format!(
                "e2e-observation-{id}-pr-r01-case-minimal-path-gh-1"
            )),
            &contracts.join("contracts/pr-r01.json"),
            &id,
            "case-minimal-path",
        )
        .unwrap();
        // And one running again as attempt 2 after its attempt 1 ended.
        let artifacts = store.docker_artifacts(&id);
        let rerun_native = write_group_bundle(
            &artifacts.join(format!(
                "e2e-observation-{id}-pr-r01-case-tool-contract-recovery-gh-1"
            )),
            &contracts.join("contracts/pr-r01.json"),
            &id,
            "case-tool-contract-recovery",
        )
        .unwrap();
        let partial = artifacts.join(format!(
            "e2e-observation-{id}-pr-r01-case-tool-contract-recovery-gh-2"
        ));
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("failure.json"), r#"{"error": "stopped"}"#).unwrap();
        // The stopped drive had moved the finished group's run in without
        // recording it: the import at the end replaces it as its own.
        copy_tree(
            &artifacts.join(format!(
                "e2e-observation-{id}-pr-r01-case-minimal-path-gh-1/native/{native}"
            )),
            &data.join(&native),
        )
        .await
        .unwrap();
        let (mut prepared, _) = prepared_groups(&folder.join("checkout")).unwrap();
        (prepared[0].state, prepared[0].counted) = ("done".into(), 1);
        prepared[1].state = "running".into();
        (prepared[2].state, prepared[2].attempt, prepared[2].counted) = ("running".into(), 2, 1);
        let mut execution = PlanExecution {
            id: id.clone(),
            idempotency_key: "execution:restarted".into(),
            label: None,
            parameters: Some(docker_parameters("pr")),
            slots: group_slots(&prepared),
            source: ExecutionSource::Docker {
                attempt: 1,
                phase: "groups".into(),
                image: None,
                groups: prepared,
            },
            stack: Vec::new(),
            warnings: Vec::new(),
            state: "running".into(),
            started_at: now(),
            updated_at: now(),
            finished_at: None,
            cancel_requested: false,
            error: None,
            measurements: None,
            system_under_test: None,
            rerun: None,
        };
        store.write_execution(&execution).await.unwrap();
        // One that stopped while it prepared its stack.
        execution.id = "plan-preparing".into();
        execution.idempotency_key = "execution:preparing".into();
        execution.source = ExecutionSource::Docker {
            attempt: 1,
            phase: "prepare".into(),
            image: None,
            groups: placeholder_groups(&execution.slots),
        };
        store.write_execution(&execution).await.unwrap();

        store.reconcile().await.unwrap();
        let preparing = store.read_execution("plan-preparing").await.unwrap();
        assert_eq!(preparing.state, "interrupted");
        assert!(preparing.error.unwrap().contains("worker restarted"));
        let restarted = until(&store, &id, |execution| {
            settled(execution) && execution.error.is_some()
        })
        .await;
        // Each once, in whatever order the executions are listed.
        let mut removed = launcher.removed.lock().unwrap().clone();
        removed.sort();
        assert_eq!(
            removed,
            vec![id.clone(), "plan-preparing".into()]
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        );
        assert_eq!(restarted.state, "interrupted");
        assert!(restarted
            .error
            .as_deref()
            .unwrap()
            .contains("worker restarted"));
        assert_eq!(
            groups(&restarted)
                .into_iter()
                .map(|(_, state, _)| state)
                .take(3)
                .collect::<Vec<_>>(),
            ["done", "interrupted", "interrupted"]
        );
        // The attempt that ended counts, not the one the restart stopped.
        let kept = &restarted.slots[2];
        assert_eq!(
            (
                kept.execution_id.as_str(),
                kept.state.as_str(),
                kept.error.as_deref()
            ),
            (rerun_native.as_str(), "finished", None)
        );
        // No group ran again; the finished one was checked and imported.
        assert!(launcher.calls("group").is_empty());
        let packaged = launcher.calls("package");
        assert!(packaged[0].args[2].ends_with("pr-r01-case-minimal-path-gh-1"));
        assert_eq!(restarted.slots[0].execution_id, native);
        assert!(runner.record(&native).await.is_some());
        assert_eq!(restarted.slots[1].state, "not_run");
    }

    #[tokio::test]
    async fn the_import_reads_a_folder_as_it_reads_a_github_run() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let runner = Arc::new(FakeRunner::new(data.clone()));
        let store = docker_store(
            &data,
            runner.clone(),
            Arc::new(FakeLauncher::default()),
            DockerSettings::default(),
        );
        let id = "plan-folder".to_owned();
        let artifacts = store.docker_artifacts(&id);
        let mut natives = Vec::new();
        for attempt in [1, 2] {
            let (bundle, contract, native) = exact_stack_bundle(
                &root.path().join(format!("attempt-{attempt}")),
                &format!("rc:e2e:{attempt}"),
                "1.8.8",
            );
            fs::write(
                contract.join("stack.yaml"),
                format!("iii: 0.24.{attempt}\n"),
            )
            .unwrap();
            copy_tree(
                &bundle,
                &artifacts.join(format!("e2e-observation-{id}-gh-{attempt}")),
            )
            .await
            .unwrap();
            if attempt == 1 {
                copy_tree(
                    &contract,
                    &artifacts.join(format!("e2e-contract-{id}-gh-1")),
                )
                .await
                .unwrap();
            }
            natives.push(native);
        }
        let mut execution = PlanExecution {
            id: id.clone(),
            idempotency_key: "execution:folder".into(),
            label: None,
            parameters: Some(docker_parameters("pr")),
            source: ExecutionSource::Docker {
                attempt: 1,
                phase: "import".into(),
                image: None,
                groups: Vec::new(),
            },
            stack: Vec::new(),
            warnings: Vec::new(),
            state: "running".into(),
            started_at: now(),
            updated_at: now(),
            finished_at: None,
            cancel_requested: false,
            error: None,
            slots: Vec::new(),
            measurements: None,
            system_under_test: None,
            rerun: None,
        };
        store.write_execution(&execution).await.unwrap();
        store.download_and_install(&id, None).await.unwrap();
        execution = store.read_execution(&id).await.unwrap();
        // The highest attempt, as from GitHub; the folder keeps its copy.
        assert_eq!(execution.slots[0].execution_id, natives[1]);
        assert!(runner.record(&natives[1]).await.is_some());
        assert!(matches!(
            execution.source,
            ExecutionSource::Docker { attempt: 2, ref phase, .. } if phase == "done"
        ));
        assert!(artifacts
            .join(format!(
                "e2e-observation-{id}-gh-2/smoke-r01/groups/case-context/native"
            ))
            .join(&natives[1])
            .is_dir());
        let stack = execution.parameters.unwrap().stack.unwrap();
        assert_eq!(
            (stack.name.as_str(), stack.yaml.as_str()),
            ("default", "iii: 0.24.1\n")
        );
    }

    #[tokio::test]
    async fn a_group_is_installed_from_its_counted_attempt_and_its_next_one_replaces_it() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let runner = Arc::new(FakeRunner::new(data.clone()));
        let store = docker_store(
            &data,
            runner.clone(),
            Arc::new(FakeLauncher::default()),
            DockerSettings::default(),
        );
        let id = "plan-grouped".to_owned();
        let checkout = store.docker_folder(&id).join("checkout");
        let contracts = checkout.join("target/harness-e2e-contract");
        let snapshot =
            serde_json::to_value(test_plan::embedded().unwrap().materialize("pr").unwrap())
                .unwrap();
        write_contracts(&contracts, &snapshot).unwrap();
        let artifacts = store.docker_artifacts(&id);
        let bundle = |group: &str, attempt: u32| {
            artifacts.join(format!("e2e-observation-{id}-pr-r01-{group}-gh-{attempt}"))
        };
        let mut natives = Vec::new();
        for attempt in [1, 2] {
            natives.push(
                write_group_bundle(
                    &bundle("case-minimal-path", attempt),
                    &contracts.join("contracts/pr-r01.json"),
                    &id,
                    "case-minimal-path",
                )
                .unwrap(),
            );
        }
        let native = natives[0].clone();
        assert_eq!(natives[1], native);
        let (mut prepared, _) = prepared_groups(&checkout).unwrap();
        prepared[0].state = "running".into();
        prepared[1].state = "running".into();
        let group = |index: usize, attempt: u32| DockerGroup {
            attempt,
            ..prepared[index].clone()
        };
        let (first, failed, again) = (group(0, 1), group(1, 1), group(0, 2));
        store
            .write_execution(&PlanExecution {
                id: id.clone(),
                idempotency_key: "execution:grouped".into(),
                label: None,
                parameters: Some(docker_parameters("pr")),
                slots: group_slots(&prepared),
                source: ExecutionSource::Docker {
                    attempt: 1,
                    phase: "groups".into(),
                    image: None,
                    groups: prepared,
                },
                stack: Vec::new(),
                warnings: Vec::new(),
                state: "running".into(),
                started_at: now(),
                updated_at: now(),
                finished_at: None,
                cancel_requested: false,
                error: None,
                measurements: None,
                system_under_test: None,
                rerun: None,
            })
            .await
            .unwrap();
        let inode = |path: PathBuf| fs::metadata(path).unwrap().ino();
        let evidence = || inode(data.join(&native).join("results.json"));
        let bundled = |attempt| {
            inode(
                bundle("case-minimal-path", attempt)
                    .join("native")
                    .join(&native)
                    .join("results.json"),
            )
        };

        // A drive that stopped once the run was moved in, before its slots
        // were recorded, left it without them: this execution's own, it is
        // replaced; under another execution's plan it is left untouched.
        let runner_ref: Arc<dyn Runner> = runner.clone();
        let moved_in = |owner: &'static str| {
            let (store, runner, bundle) = (
                store.clone(),
                runner_ref.clone(),
                bundle("case-minimal-path", 1),
            );
            async move {
                let scratch = store.scratch().unwrap();
                link_tree(&bundle, &scratch.path().join("group"))
                    .await
                    .unwrap();
                store
                    .install_group(
                        &runner,
                        &scratch.path().join("group"),
                        (1, "case-minimal-path"),
                        &BTreeSet::new(),
                        Some(owner),
                    )
                    .await
                    .map(drop)
            }
        };
        moved_in("plan-grouped").await.unwrap();
        assert!(data.join(&native).is_dir());
        let refused = moved_in("plan-another").await.unwrap_err();
        assert!(format!("{refused:#}").contains("already retained by another execution"));
        assert!(store.read_execution(&id).await.unwrap().slots[0]
            .execution_id
            .is_empty());

        // Installed at once: its test reports, the Console hears of it, and
        // the other groups' slots still follow them.
        let mut changes = store.changes();
        store.import_group(&id, &first).await.unwrap();
        assert_eq!(changes.try_recv().unwrap(), id);
        let installed = store.read_execution(&id).await.unwrap();
        assert_eq!(installed.slots.len(), 4);
        let slot = &installed.slots[0];
        assert_eq!(
            (
                slot.execution_id.as_str(),
                slot.state.as_str(),
                slot.observed
            ),
            (native.as_str(), "finished", 1)
        );
        assert!(runner.record(&native).await.is_some());
        assert_eq!(evidence(), bundled(1));
        assert_eq!(installed.slots[1].state, "running");
        assert!(installed.slots[1].execution_id.is_empty());
        let moved = store
            .update_docker(&id, |_, _, groups| groups[2].state = "running".into())
            .await
            .unwrap();
        assert_eq!(moved.1[2].state, "running");
        let moved = store.read_execution(&id).await.unwrap();
        assert_eq!(moved.slots[0].execution_id, native);
        assert_eq!(moved.slots[2].state, "running");

        // A group that left no run has nothing to install: the import at
        // the end says why.
        let left = bundle("case-persistent-state", 1);
        fs::create_dir_all(&left).unwrap();
        fs::write(
            left.join("failure.json"),
            r#"{"error": "compose::add failed"}"#,
        )
        .unwrap();
        store.import_group(&id, &failed).await.unwrap();
        let kept = store.read_execution(&id).await.unwrap();
        assert!(kept.slots[1].execution_id.is_empty());
        // One whose run cannot be read is an error (logged as a warning).
        fs::create_dir_all(left.join("native/0123")).unwrap();
        let unreadable = store.import_group(&id, &failed).await.unwrap_err();
        assert!(format!("{unreadable:#}").contains("is not an E2E execution id"));
        assert!(store.read_execution(&id).await.unwrap().slots[1]
            .execution_id
            .is_empty());

        // Run again, its next attempt replaces the one before under the
        // same id, without another slot.
        store.import_group(&id, &again).await.unwrap();
        let replaced = store.read_execution(&id).await.unwrap();
        assert_eq!(replaced.slots.len(), 4);
        assert_eq!(replaced.slots[0].execution_id, native);
        assert!(runner.record(&native).await.is_some());
        assert_eq!(evidence(), bundled(2));

        // Cancelled while the rest still ends: what the Console reads is the
        // installed report, and the stopped group's tests as cancelled.
        store
            .update_docker(&id, |_, _, groups| groups[3].state = "cancelled".into())
            .await
            .unwrap();
        let mut cancelling = store.read_execution(&id).await.unwrap();
        (cancelling.state, cancelling.cancel_requested) = ("cancelling".into(), true);
        store.write_execution(&cancelling).await.unwrap();
        let detail = store.execution_detail(&id, &[]).await.unwrap().unwrap();
        let reports = detail["reports"].as_array().unwrap();
        assert_eq!(reports[0]["available"], true);
        assert_eq!(reports[1]["state"], "running");
        assert_eq!(reports[3]["state"], "cancelled");
    }

    #[tokio::test]
    async fn running_a_scenario_again_leaves_what_the_last_import_said_of_the_other_groups() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            Arc::new(FakeLauncher::default()),
            DockerSettings::default(),
        );
        let id = "plan-again".to_owned();
        let checkout = store.docker_folder(&id).join("checkout");
        let snapshot =
            serde_json::to_value(test_plan::embedded().unwrap().materialize("pr").unwrap())
                .unwrap();
        write_contracts(&checkout.join("target/harness-e2e-contract"), &snapshot).unwrap();
        let (mut groups, _) = prepared_groups(&checkout).unwrap();
        // The last import: the first group left no run (failed), the second
        // was cancelled before it ran, both said so as not run; the last two
        // ran.
        let mut slots = group_slots(&groups);
        for (index, state) in [(0, "failed"), (1, "cancelled"), (2, "done"), (3, "done")] {
            groups[index].state = state.into();
        }
        for slot in &mut slots[..2] {
            (slot.state, slot.error) = ("not_run".into(), Some("compose::add failed".into()));
        }
        for slot in &mut slots[2..] {
            (slot.state, slot.execution_id) =
                ("finished".into(), format!("native-{}", slot.group_id));
        }
        // Now the third group's scenario runs again, and was cancelled
        // before it ran; the fourth is the one it runs again after.
        groups[2].state = "cancelled".into();
        let again = groups[2].scenarios.clone();
        let execution = PlanExecution {
            id: id.clone(),
            idempotency_key: "execution:again".into(),
            label: None,
            parameters: Some(docker_parameters("pr")),
            slots,
            source: ExecutionSource::Docker {
                attempt: 2,
                phase: "groups".into(),
                image: None,
                groups,
            },
            stack: Vec::new(),
            warnings: Vec::new(),
            state: "cancelling".into(),
            started_at: now(),
            updated_at: now(),
            finished_at: None,
            cancel_requested: true,
            error: None,
            measurements: None,
            system_under_test: None,
            rerun: Some(Rerun {
                scenarios: again,
                runs: Vec::new(),
                started_at: now(),
                state: "completed".into(),
                error: None,
                finished_at: None,
            }),
        };
        store.write_execution(&execution).await.unwrap();
        let detail = store.execution_detail(&id, &[]).await.unwrap().unwrap();
        let reports = detail["reports"].as_array().unwrap();
        // Neither the group that left no run nor the one an earlier cancel
        // stopped reads as stopped by this one: what the import said stays.
        for report in &reports[..2] {
            assert!(report.get("state").is_none(), "{report}");
            assert_eq!(report["error"], "compose::add failed");
        }
        // The one running again keeps its last attempt's run.
        assert!(reports[2].get("state").is_none(), "{}", reports[2]);
        assert_eq!(
            reports[2]["native_execution_id"],
            "native-case-tool-contract-recovery"
        );
    }

    #[test]
    fn an_execution_warns_when_its_models_provider_has_no_key_and_still_runs() {
        let set = BTreeMap::from([("ZAI_API_KEY".to_owned(), "k".to_owned())]);
        assert_eq!(credential_warning("zai", &set), None);
        assert_eq!(
            credential_warning("openai", &set).as_deref(),
            Some("OPENAI_API_KEY is not set (Stacks, provider credentials): provider-openai starts without a credential.")
        );
        // A provider the catalog does not know: only none at all is said.
        assert_eq!(credential_warning("ollama", &set), None);
        assert!(credential_warning("ollama", &BTreeMap::new())
            .unwrap()
            .starts_with("No provider credential is set"));
        // A subscription provider needs no key.
        for provider in ["openai-codex", "claude-code"] {
            assert_eq!(credential_warning(provider, &BTreeMap::new()), None);
        }
    }

    #[tokio::test]
    async fn a_subscription_group_and_its_packaging_get_the_access_token_alone() {
        use base64::Engine as _;
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let launcher = Arc::new(FakeLauncher::default());
        let providers = root.path().join("providers.env");
        fs::write(&providers, "ZAI_API_KEY=sk-zai-0123456789\n").unwrap();
        // This machine's Codex login, good for ten days: handed over as it is.
        let logins = root.path().join("home");
        let codex = logins.join(".codex");
        fs::create_dir_all(&codex).unwrap();
        let claims = json!({"exp": chrono::Utc::now().timestamp() + 864_000});
        let access = format!(
            "eyJhbGciOiJub25lIn0.{}.signature",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let login = json!({"auth_mode": "chatgpt", "tokens": {"access_token": access,
            "refresh_token": "refresh-never-leaves", "id_token": "id-never-leaves", "account_id": "acct-1"}});
        fs::write(codex.join("auth.json"), login.to_string()).unwrap();
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            launcher.clone(),
            DockerSettings {
                provider_env_file: Some(providers.clone()),
                logins: Some(logins),
                ..DockerSettings::default()
            },
        );
        // A stack pinned to a commit, so its build runs too.
        let mut parameters = ExecutionParameters {
            provider: "openai-codex".into(),
            ..docker_parameters("pr")
        };
        if let Some(stack) = parameters.stack.as_mut() {
            stack.yaml =
                "containers:\n  harness:\n    worker: package://harness\n    commit: 3f2a9c1\n"
                    .into();
        }
        let id = store.start_execution(parameters, "").await.unwrap().id;
        let done = until(&store, &id, settled).await;
        assert_eq!(done.state, "completed", "{:?}", done.error);
        assert!(
            done.warnings
                .iter()
                .all(|warning| !warning.contains("credential")),
            "{:?}",
            done.warnings
        );
        assert!(launcher
            .calls("prepare")
            .iter()
            .any(|call| call.args[1] == "build"));
        // The token alone is a credential; the account goes by name.
        let with_token = format!("CODEX_ACCESS_TOKEN={access}\nZAI_API_KEY=sk-zai-0123456789\n");
        let calls = launcher.calls.lock().unwrap().clone();
        let groups = calls.iter().filter(|call| call.args[0] == "group").count();
        assert_eq!(groups, 4);
        for call in &calls {
            // Each group and the packaging that checks its evidence; nothing
            // else: not the stack's assembly, never a commit's build.
            let group_package = call.args[0] == "package" && call.args[1].contains("group_id");
            let expected = match call.args[0].as_str() {
                "group" => Some(with_token.as_str()),
                "package" if group_package => Some(with_token.as_str()),
                "prepare" if call.args[1] == "assemble" => Some("ZAI_API_KEY=sk-zai-0123456789\n"),
                _ => None,
            };
            assert_eq!(
                call.credentials
                    .as_ref()
                    .map(|(content, mode)| (content.as_str(), *mode)),
                expected.map(|content| (content, 0o600)),
                "{:?}",
                call.args
            );
            if let Some(file) = &call.env_file {
                assert!(file.starts_with(data.join(".phase-credentials")));
                assert!(!file.exists(), "{} outlived its phase", file.display());
            }
            assert_eq!(
                call.env.get("CODEX_ACCOUNT_ID").map(String::as_str),
                (call.args[0] == "group").then_some("acct-1"),
                "{:?}",
                call.args
            );
        }
        // Held for no execution once its drive ended.
        tokio::time::timeout(Duration::from_secs(10), async {
            while !store.docker.accesses.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the execution's access token outlived its drive");
        // Neither the refresh nor the id token is anywhere in the data
        // directory, nor any access token once the groups ended.
        let mut folders = vec![data.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if let Ok(bytes) = fs::read(&path) {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    for secret in ["never-leaves", access.as_str()] {
                        assert!(!text.contains(secret), "{} holds a token", path.display());
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn a_subscription_login_that_cannot_be_had_is_a_warning_and_the_groups_still_run() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let launcher = Arc::new(FakeLauncher::default());
        // A home where no one signed in.
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            launcher.clone(),
            DockerSettings {
                logins: Some(root.path().join("home")),
                ..DockerSettings::default()
            },
        );
        let parameters = ExecutionParameters {
            provider: "claude-code".into(),
            ..docker_parameters("pr")
        };
        let id = store.start_execution(parameters, "").await.unwrap().id;
        let done = until(&store, &id, settled).await;
        assert_eq!(done.state, "completed", "{:?}", done.error);
        // Said once, and not that no key is set: this one had a login to try.
        assert_eq!(done.warnings.len(), 1, "{:?}", done.warnings);
        assert!(
            done.warnings[0].starts_with("provider-claude-code starts without credentials: ")
                && done.warnings[0].ends_with("; run `claude`"),
            "{}",
            done.warnings[0]
        );
        let groups = launcher.calls("group");
        assert_eq!(groups.len(), 4);
        assert!(groups.iter().all(|group| group.env_file.is_none()));
    }

    #[tokio::test]
    async fn an_executions_groups_share_its_token_while_it_lasts_a_group() {
        use base64::Engine as _;
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let home = root.path().join("home");
        fs::create_dir_all(home.join(".codex")).unwrap();
        let login = |hours: i64, tag: &str| {
            let claims = json!({"exp": chrono::Utc::now().timestamp() + hours * 3600, "tag": tag});
            let token = format!(
                "eyJhbGciOiJub25lIn0.{}.signature",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
            );
            fs::write(
                home.join(".codex/auth.json"),
                json!({"auth_mode": "chatgpt", "tokens": {"access_token": token, "account_id": "acct-1"}})
                    .to_string(),
            )
            .unwrap();
            token
        };
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            Arc::new(FakeLauncher::default()),
            DockerSettings {
                logins: Some(home.clone()),
                ..DockerSettings::default()
            },
        );
        let mut execution = store
            .start_execution(
                ExecutionParameters {
                    provider: "openai-codex".into(),
                    ..docker_parameters("pr")
                },
                "",
            )
            .await
            .unwrap();
        // Read as another execution, whose drive this test is.
        execution.id = "plan-shared".into();
        execution.idempotency_key = "execution:shared".into();
        store.write_execution(&execution).await.unwrap();
        let first = login(5, "first");
        let got = store.subscription_access("plan-shared").await.unwrap();
        assert_eq!(got.unwrap().token.1, first);
        // The CLI renews the login meanwhile: the groups keep the first.
        login(240, "renewed");
        let got = store.subscription_access("plan-shared").await.unwrap();
        assert_eq!(got.unwrap().token.1, first);
        // Once it would not last a group, the login's again.
        store
            .docker
            .accesses
            .lock()
            .unwrap()
            .get_mut("plan-shared")
            .unwrap()
            .expires_at = Some(chrono::Utc::now().timestamp() + 600);
        let renewed = login(240, "renewed");
        let got = store.subscription_access("plan-shared").await.unwrap();
        assert_eq!(got.unwrap().token.1, renewed);
    }

    #[test]
    fn a_reviewed_suite_is_sent_by_id_and_any_other_whole() {
        // A sequential group, which the master plan holds none of today.
        let mut master = test_plan::embedded().unwrap();
        master
            .suites
            .iter_mut()
            .find(|suite| suite.id == "software-engineering")
            .unwrap()
            .scenario_groups
            .push(vec![
                "registry_implementation".into(),
                "alertmanager_route_match".into(),
            ]);
        let mut parameters = suite_parameters("software-engineering");
        assert_eq!(
            dispatch_suite(&parameters, &master).unwrap(),
            "software-engineering"
        );
        // Changed, it runs whole under its name, sequential groups kept.
        parameters.runs = 2;
        let sent: Value =
            serde_json::from_str(&dispatch_suite(&parameters, &master).unwrap()).unwrap();
        assert_eq!(sent["id"], "software-engineering");
        assert_eq!(sent["repetitions"], 2);
        assert_eq!(
            sent["scenario_groups"],
            json!([["registry_implementation", "alertmanager_route_match"]])
        );
        master
            .materialize_suite(serde_json::from_value(sent).unwrap())
            .unwrap();
        // Ticked by hand: unnamed.
        parameters.suite = None;
        parameters.scenarios = vec!["minimal_path".into(), "a_scenario_it_may_know".into()];
        let sent: Value =
            serde_json::from_str(&dispatch_suite(&parameters, &master).unwrap()).unwrap();
        assert_eq!(sent["id"], "unnamed");
        assert_eq!(
            sent["scenarios"],
            json!(["minimal_path", "a_scenario_it_may_know"])
        );
    }

    #[tokio::test]
    async fn a_cancel_stops_only_the_phases_own_container() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        fs::create_dir_all(checkout.join("scripts")).unwrap();
        let executable = |path: &Path, body: &str| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        // The phase ends on its own a moment after the cancel.
        executable(
            &checkout.join("scripts/run_in_image.sh"),
            "sleep 0.3\nexit 143\n",
        );
        let calls = root.path().join("docker.log");
        let docker = root.path().join("docker");
        executable(
            &docker,
            &format!("#!/bin/sh\necho \"$*\" >>{}\n", calls.display()),
        );
        let launcher = ImageLauncher { docker };
        let phase = |args: &[&str], group: Option<&str>| Phase {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: group
                .map(|group| ("HARNESS_E2E_CAMPAIGN_GROUP_ID".to_owned(), group.to_owned()))
                .into_iter()
                .collect(),
            env_file: None,
            log: root.path().join("phase.log"),
        };
        let (sender, cancelled) = watch::channel(true);
        assert!(!launcher
            .run(
                &checkout,
                "plan-1",
                phase(&["group"], Some("case-a")),
                cancelled.clone()
            )
            .await
            .unwrap());
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "ps -q --filter label=harness-e2e.execution=plan-1 \
             --filter label=harness-e2e.phase=group --filter label=harness-e2e.group=case-a\n"
        );
        fs::remove_file(&calls).unwrap();
        assert!(!launcher
            .run(
                &checkout,
                "plan-1",
                phase(&["prepare", "assemble"], None),
                cancelled.clone()
            )
            .await
            .unwrap());
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "ps -q --filter label=harness-e2e.execution=plan-1 --filter label=harness-e2e.phase=prepare\n"
        );
        fs::remove_file(&calls).unwrap();
        // What finished depends on these: a cancel never stops them.
        for args in [&["package", "{}", "target/a"][..], &["finalize"][..]] {
            launcher
                .run(
                    &checkout,
                    "plan-1",
                    phase(args, Some("case-b")),
                    cancelled.clone(),
                )
                .await
                .unwrap();
        }
        assert!(!calls.exists());
        drop(sender);
    }

    #[tokio::test]
    async fn removing_an_execution_takes_its_containers_volumes_too() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let calls = root.path().join("docker.log");
        let docker = root.path().join("docker");
        fs::write(
            &docker,
            format!(
                "#!/bin/sh\necho \"$*\" >>{}\n[ \"$1\" != ps ] || echo cid-1\n",
                calls.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
        ImageLauncher { docker }.remove("plan-1").await;
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "ps -aq --filter label=harness-e2e.execution=plan-1\nrm -fv cid-1\n"
        );
    }

    #[test]
    fn each_drive_has_its_own_cancel() {
        let docker =
            Docker::with_launcher(DockerSettings::default(), Arc::new(FakeLauncher::default()));
        let (first, first_cancel) = docker.watch("plan-x");
        docker.cancel("plan-x");
        assert!(*first_cancel.borrow());
        // Run again before the cancelled drive forgot its channel.
        let (second, second_cancel) = docker.watch("plan-x");
        assert!(!*second_cancel.borrow(), "a new drive inherits no cancel");
        docker.forget("plan-x", &first);
        docker.cancel("plan-x");
        assert!(
            *second_cancel.borrow(),
            "the ending drive took no one's cancel"
        );
        docker.forget("plan-x", &second);
        assert!(docker.cancels.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_group_that_errs_fails_alone() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let launcher = Arc::new(FakeLauncher::default());
        launcher
            .broken
            .lock()
            .unwrap()
            .insert("case-persistent-state".into());
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            launcher,
            DockerSettings::default(),
        );
        let id = store
            .start_execution(docker_parameters("pr"), "")
            .await
            .unwrap()
            .id;
        let done = until(&store, &id, settled).await;
        let ExecutionSource::Docker { groups, .. } = &done.source else {
            panic!("{:?}", done.source);
        };
        let broken = &groups[1];
        assert_eq!(broken.state, "failed");
        assert!(broken
            .error
            .as_deref()
            .unwrap()
            .contains("no space left on device"));
        // What the others finished was finalized and imported.
        for index in [0, 2, 3] {
            assert!(done.slots[index].eligible, "{:?}", done.slots[index]);
        }
        assert_eq!(done.slots[1].state, "not_run");
    }

    #[tokio::test]
    async fn a_group_and_its_packaging_get_one_set_even_if_it_changes_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let launcher = Arc::new(FakeLauncher::default());
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            launcher.clone(),
            DockerSettings {
                parallel_groups: 1,
                ..DockerSettings::default()
            },
        );
        store
            .credentials()
            .set("OPENAI_API_KEY", "sk-before-0123456789")
            .unwrap();
        // Replaced while the first group runs.
        let credentials = data.clone();
        *launcher.during_group.lock().unwrap() = Some(Box::new(move |group| {
            if group == "case-minimal-path" {
                Credentials::new(&credentials, None)
                    .set("OPENAI_API_KEY", "sk-after-0123456789")
                    .unwrap();
            }
        }));
        let id = store
            .start_execution(docker_parameters("pr"), "")
            .await
            .unwrap()
            .id;
        until(&store, &id, settled).await;
        let seen = |phase: &str, group: &str| {
            launcher
                .calls(phase)
                .into_iter()
                .find(|call| {
                    call.env
                        .get("HARNESS_E2E_CAMPAIGN_GROUP_ID")
                        .map(String::as_str)
                        == Some(group)
                        || call
                            .args
                            .iter()
                            .any(|arg| arg.ends_with(&format!("{group}-gh-1")))
                })
                .and_then(|call| call.credentials)
                .map(|(values, _)| values)
                .unwrap()
        };
        let before = "OPENAI_API_KEY=sk-before-0123456789\n";
        assert_eq!(seen("group", "case-minimal-path"), before);
        assert_eq!(seen("package", "case-minimal-path"), before);
        // The next group starts with the new one.
        let after = "OPENAI_API_KEY=sk-after-0123456789\n";
        assert_eq!(seen("group", "case-persistent-state"), after);
        assert_eq!(seen("package", "case-persistent-state"), after);
    }

    #[tokio::test]
    async fn a_stack_pinned_to_a_commit_builds_it_on_its_own_with_its_cache_entry() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let launcher = Arc::new(FakeLauncher::default());
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            launcher.clone(),
            DockerSettings::default(),
        );
        store
            .credentials()
            .set("OPENAI_API_KEY", "sk-openai-0123456789")
            .unwrap();
        let mut parameters = docker_parameters("pr");
        if let Some(stack) = parameters.stack.as_mut() {
            stack.yaml =
                "containers:\n  harness:\n    worker: package://harness\n    commit: 3f2a9c1\n"
                    .into();
        }
        let id = store.start_execution(parameters, "").await.unwrap().id;
        let done = until(&store, &id, settled).await;
        let prepared = launcher
            .calls("prepare")
            .into_iter()
            .map(|call| {
                let cache = call.env.get("HARNESS_E2E_WORKER_BUILDS").cloned();
                (
                    call.args[1].clone(),
                    cache,
                    call.env.contains_key("GITHUB_TOKEN") || call.credentials.is_some(),
                )
            })
            .collect::<Vec<_>>();
        let entry = data.join("worker-builds/worker-builds-0123abcd");
        assert_eq!(
            prepared
                .iter()
                .map(|(step, cache, _)| (step.as_str(), cache.clone()))
                .collect::<Vec<_>>(),
            [
                ("resolve", None),
                ("build", Some(entry.display().to_string())),
                ("materialize", None),
                ("assemble", None),
                ("fixtures", None),
            ]
        );
        // The build holds neither the token nor the credentials.
        assert!(!prepared[1].2);
        assert!(done.warnings.iter().any(|warning| warning
            == &format!("harness pins someone/fork@{}, which its default branch does not have: it may come from a fork.", "3f2a9c1".repeat(5))), "{:?}", done.warnings);
    }

    #[tokio::test]
    async fn a_packaging_that_errs_fails_its_group_and_the_rest_is_imported() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let launcher = Arc::new(FakeLauncher::default());
        launcher
            .broken_package
            .lock()
            .unwrap()
            .insert("case-persistent-state".into());
        let store = docker_store(
            &data,
            Arc::new(FakeRunner::new(data.clone())),
            launcher,
            DockerSettings::default(),
        );
        store
            .credentials()
            .set("OPENAI_API_KEY", "sk-openai-0123456789")
            .unwrap();
        let id = store
            .start_execution(docker_parameters("pr"), "")
            .await
            .unwrap()
            .id;
        let done = until(&store, &id, settled).await;
        assert_eq!(done.state, "completed", "{:?}", done.error);
        let ExecutionSource::Docker { groups, .. } = &done.source else {
            panic!("{:?}", done.source);
        };
        let broken = &groups[1];
        assert_eq!(broken.state, "failed");
        assert!(broken
            .error
            .as_deref()
            .unwrap()
            .contains("did not pass the packaging checks"));
        // Its unchecked evidence was not kept; the others were imported.
        let bundle = store.docker_artifacts(&id).join(format!(
            "e2e-observation-{id}-pr-r01-case-persistent-state-gh-1"
        ));
        assert_eq!(
            directories(&bundle).unwrap_or_default(),
            Vec::<PathBuf>::new()
        );
        assert!(bundle.join("failure.json").is_file());
        for index in [0, 2, 3] {
            assert!(done.slots[index].eligible, "{:?}", done.slots[index]);
        }
        assert_eq!(done.slots[1].state, "not_run");
    }

    #[tokio::test]
    async fn checkout_packages_all_stacks_and_profiles_outside_the_repository() {
        const CHILD_ROOT: &str = "HARNESS_E2E_CHECKOUT_ASSETS_TEST_ROOT";
        let Some(root) = std::env::var_os(CHILD_ROOT) else {
            // Isolate the working directory change from parallel Rust tests.
            let root = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "plans::store::docker::tests::checkout_packages_all_stacks_and_profiles_outside_the_repository",
                    "--nocapture",
                ])
                .current_dir(root.path())
                .env(CHILD_ROOT, root.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(root
                .path()
                .join("override/checkout/config/agents/deepwork-e2e.md")
                .is_file());
            return;
        };
        let root = PathBuf::from(root);
        assert_eq!(std::env::current_dir().unwrap(), root);
        let scripts = root.join("custom-scripts");
        fs::create_dir(&scripts).unwrap();
        fs::write(scripts.join("executor.sh"), "echo custom\n").unwrap();
        for (name, scripts_dir) in [("embedded", None), ("override", Some(scripts.clone()))] {
            let folder = root.join(name);
            let data = folder.join("data");
            let store = docker_store(
                &data,
                Arc::new(FakeRunner::new(data.clone())),
                Arc::new(FakeLauncher::default()),
                DockerSettings {
                    scripts_dir,
                    ..DockerSettings::default()
                },
            );
            store.write_checkout(&folder).await.unwrap();
            for (directory, extension) in [("stacks", "yaml"), ("config/agents", "md")] {
                let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory);
                let mut expected = fs::read_dir(&source)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| {
                        path.is_file() && path.extension().is_some_and(|ext| ext == extension)
                    })
                    .map(|path| path.file_name().unwrap().to_owned())
                    .collect::<Vec<_>>();
                expected.sort();
                let destination = folder.join("checkout").join(directory);
                let mut exported = fs::read_dir(&destination)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect::<Vec<_>>();
                exported.sort();
                assert_eq!(exported, expected, "{name}/{directory}");
                for file in expected {
                    assert_eq!(
                        fs::read(source.join(&file)).unwrap(),
                        fs::read(destination.join(&file)).unwrap(),
                        "{file:?}"
                    );
                }
            }
            if name == "override" {
                assert_eq!(
                    fs::read_to_string(folder.join("checkout/scripts/executor.sh")).unwrap(),
                    "echo custom\n"
                );
                assert!(!folder.join("checkout/scripts/run_in_image.sh").exists());
            } else {
                assert!(folder.join("checkout/scripts/run_in_image.sh").is_file());
            }
        }
    }

    #[tokio::test]
    async fn a_scripts_dir_is_copied_into_each_new_execution() {
        let root = tempfile::tempdir().unwrap();
        let scripts = root.path().join("scripts");
        fs::create_dir_all(&scripts).unwrap();
        fs::write(scripts.join("executor.sh"), "echo edited\n").unwrap();
        let store = docker_store(
            &root.path().join("data"),
            Arc::new(FakeRunner::new(root.path().join("data"))),
            Arc::new(FakeLauncher::default()),
            DockerSettings {
                scripts_dir: Some(scripts.clone()),
                ..DockerSettings::default()
            },
        );
        let folder = root.path().join("execution");
        store.write_checkout(&folder).await.unwrap();
        assert_eq!(
            fs::read_to_string(folder.join("checkout/scripts/executor.sh")).unwrap(),
            "echo edited\n"
        );
        assert!(!folder.join("checkout/scripts/run_in_image.sh").exists());
        // The next execution reads it again.
        fs::write(scripts.join("executor.sh"), "echo again\n").unwrap();
        let next = root.path().join("next");
        store.write_checkout(&next).await.unwrap();
        assert_eq!(
            fs::read_to_string(next.join("checkout/scripts/executor.sh")).unwrap(),
            "echo again\n"
        );
    }

    #[tokio::test]
    async fn the_wrapper_gets_the_phase_its_env_file_and_none_of_the_workers_environment() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        fs::create_dir_all(checkout.join("scripts")).unwrap();
        let wrapper = checkout.join("scripts/run_in_image.sh");
        fs::write(
            &wrapper,
            "printf '%s\\n' \"$@\" \"KEY=${EXECUTION_KEY:-}\"\n\
             env | cut -d= -f1 | sort >\"$0.env\"\n[ \"${!#}\" != fail ]\n",
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        let log = root.path().join("phase.log");
        let phase = |args: &[&str]| Phase {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: vec![("EXECUTION_KEY".into(), "plan-1".into())],
            env_file: Some(root.path().join("providers.env")),
            log: log.clone(),
        };
        let launcher = ImageLauncher {
            docker: "docker".into(),
        };
        assert!(launcher
            .run(&checkout, "plan-1", phase(&["group"]), uncancellable())
            .await
            .unwrap());
        assert!(!launcher
            .run(
                &checkout,
                "plan-1",
                phase(&["prepare", "fail"]),
                uncancellable()
            )
            .await
            .unwrap());
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            format!(
                "--env-file\n{0}\ngroup\nKEY=plan-1\n--env-file\n{0}\nprepare\nfail\nKEY=plan-1\n",
                root.path().join("providers.env").display()
            )
        );
        // Nothing of this process's environment but where Docker and a
        // temporary directory are, and what bash sets itself.
        let seen = fs::read_to_string(checkout.join("scripts/run_in_image.sh.env")).unwrap();
        for name in seen.lines() {
            assert!(
                HOST_ENVIRONMENT.contains(&name)
                    || ["EXECUTION_KEY", "PWD", "OLDPWD", "SHLVL", "_"].contains(&name),
                "{name} reached the wrapper"
            );
        }
    }
}
