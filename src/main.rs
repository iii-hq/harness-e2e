use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use harness_e2e::control::{scenarios_list, ScenariosListRequest};
use harness_e2e::manifest;
use harness_e2e::report::E2eReport;
use harness_e2e::scenarios::{self, ScenarioId};
use harness_e2e::suite::{run_suite, SubjectConfig, SuiteRunConfig};
use harness_e2e::verdict;
use harness_e2e::worker::{self, WorkerArgs};

#[derive(Debug, Parser)]
#[command(name = "harness-e2e", about = "Run real-stack quality scenarios")]
struct Cli {
    /// Print the Registry worker manifest as JSON and exit.
    #[arg(long)]
    manifest: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the Compose-managed harness-e2e service (the default when no command is given).
    Worker(WorkerArgs),
    /// Print every scenario id as a JSON array.
    List,
    /// Print the canonical materialized scenario catalog used by campaign tooling.
    Catalog {
        /// Fixed catalog materialization seed embedded in campaign revisions.
        #[arg(long, default_value_t = 4404)]
        seed: u64,
    },
    /// Inspect and materialize the reviewed master test plan without executing models.
    TestPlan {
        #[command(subcommand)]
        command: TestPlanCommand,
    },
    /// List models registered in the running stack.
    Models(ModelsArgs),
    /// Execute one or more quality scenarios against a running stack.
    // Boxed: `RunArgs` is by far the widest variant, and clippy's
    // `large_enum_variant` makes every other subcommand pay its size.
    Run(Box<RunArgs>),
    /// Print a human-readable summary from a saved results.json.
    #[command(alias = "inspect")]
    Report(ReportArgs),
    /// Compare two arms' results: whether B is better than A, worse, no different, or cannot tell yet.
    Compare(CompareArgs),
    /// What results say beyond the score: the user's experience and whether the agent told the truth about its work.
    Insights(InsightsArgs),
    /// Find frustration signals in Harness sessions, group them into recurring problems and write each as an anonymized test case.
    Usage(UsageArgs),
    /// Can the candidate Harness go to users? A recommendation with the user's impact, the P0 guarantees, the P1 capabilities and the evidence.
    Release(CompareArgs),
    /// Does the evaluator deserve trust: agents of known quality against what each earned, and the evaluator's agreement with other readings.
    Evaluator(EvaluatorArgs),
    /// Semantic invariance: the outcome of each representation of the same tests (`run --variant`) against the original's.
    Invariance(InvarianceArgs),
    /// The Context Engineering Benchmark: context_engineering's eight metrics by model, beside the other context tests.
    Context(InvarianceArgs),
    /// Selective autonomy: the autonomy_* runs read as the right call, unnecessary and missed escalation, premature abandonment, over-persistence and the risk-coverage curve.
    Autonomy(InvarianceArgs),
    /// The Failure Discovery Engine: climb context_engineering's difficulty to a failure, reproduce it, minimize it and classify it.
    Discover(DiscoverArgs),
}

#[derive(Debug, Subcommand)]
enum TestPlanCommand {
    /// List the current templates and their materialized coverage.
    List,
    /// Print native execution kinds and weights for campaign admission.
    Catalog,
    /// Print which scheduled tests protect each worker, area and discipline.
    Coverage,
    /// Print the immutable snapshot of one suite: its digests, cases and campaigns.
    Materialize {
        /// Suite id from the master test plan, or one whole suite as JSON.
        #[arg(long, alias = "profile")]
        suite: String,
    },
}

fn test_plan(command: TestPlanCommand) -> Result<()> {
    let plan = harness_e2e::test_plan::embedded()?;
    let value = match command {
        TestPlanCommand::List => plan.catalog()?,
        TestPlanCommand::Catalog => plan.campaign_catalog()?,
        TestPlanCommand::Coverage => plan.coverage()?,
        // The composition of a campaign is the runner's: a dispatch names a
        // suite (or states one), this prints exactly what it expands to at
        // this commit, digests included, and the workflow reports it back.
        TestPlanCommand::Materialize { suite } => {
            let snapshot = if suite.trim_start().starts_with('{') {
                plan.materialize_suite(serde_json::from_str(&suite)?)?
            } else {
                plan.materialize(&suite)?
            };
            // Stderr, so the snapshot on stdout stays one JSON document.
            for tag in snapshot.impact.iter().flat_map(|impact| &impact.uncovered) {
                eprintln!(
                    "warning: no selected test protects {} {}: {}",
                    tag.dimension, tag.name, tag.reason
                );
            }
            serde_json::to_value(snapshot)?
        }
    };
    println!("{}", serde_json::to_string(&value)?);
    Ok(())
}

#[derive(Debug, Args)]
struct ModelsArgs {
    #[arg(long, env = "III_URL", default_value = "ws://127.0.0.1:49134")]
    url: String,

    /// Show models registered by only this provider.
    #[arg(long)]
    provider: Option<String>,
}

#[derive(Debug, Args)]
struct RunArgs {
    #[arg(long, env = "III_URL", default_value = "ws://127.0.0.1:49134")]
    url: String,

    #[arg(long, env = "HARNESS_E2E_MODEL")]
    model: String,

    #[arg(long, env = "HARNESS_E2E_PROVIDER")]
    provider: String,

    /// Run the subject session as this directory agent profile
    /// (`directory::agents::*`). Without it the session runs as the profile
    /// its tests fix, else `default`; `iii` is the Harness built-in identity.
    #[arg(long, env = "HARNESS_E2E_AGENT")]
    agent: Option<String>,

    /// Run the subject session in this Chat harness (`harness::harnesses::list`),
    /// such as `acp-codex` or `claude-code`, instead of iii. `--model` and
    /// `--provider` are then that harness's own names. It gets no profile, no
    /// function policy and no budget, and reports no tokens or cost.
    #[arg(long, env = "HARNESS_E2E_HARNESS")]
    harness: Option<String>,

    /// Provider reasoning effort for the subject's turns
    /// (minimal|low|medium|high|xhigh), or `off` for the provider's native
    /// no-thinking switch. Omitted leaves the provider default.
    #[arg(long, env = "HARNESS_E2E_THINKING")]
    thinking: Option<String>,

    #[arg(long, env = "HARNESS_E2E_OUTPUT", default_value = "target/e2e")]
    output: PathBuf,

    /// Store this manual execution in a dashboard-compatible history directory.
    #[arg(long, env = "HARNESS_E2E_RUNS_DIR")]
    runs_dir: Option<PathBuf>,

    #[arg(long, default_value_t = 1)]
    runs: u32,

    /// Materialize deterministic scenario inputs from this seed.
    #[arg(long, env = "HARNESS_E2E_SEED")]
    seed: Option<u64>,

    /// Add a deterministic case seed. Repeat to run rotating cases alongside the fixed seed.
    #[arg(long = "rotating-seed")]
    rotating_seeds: Vec<u64>,

    /// Retry an attempt whose message never reached the harness. Subject, provider,
    /// hard-gate and resource failures are never retried here.
    #[arg(long, env = "HARNESS_E2E_TECHNICAL_RETRIES")]
    technical_retries: Option<u8>,

    /// Emit a progress heartbeat while a scenario runs. Set to 0 to disable.
    #[arg(
        long,
        env = "HARNESS_E2E_PROGRESS_INTERVAL_SECONDS",
        default_value_t = 15
    )]
    progress_interval_seconds: u64,

    /// Run only the selected scenario. Repeat to select more than one.
    #[arg(long)]
    scenario: Vec<ScenarioId>,

    /// Send each test's opening message in this representation (README
    /// Metamorphic tests).
    #[arg(long, env = "HARNESS_E2E_VARIANT")]
    variant: Option<harness_e2e::metamorphic::Transform>,

    /// The `provider::model` that writes a variant a model writes; the
    /// subject's by default.
    #[arg(long, env = "HARNESS_E2E_VARIANT_WRITER")]
    variant_writer: Option<String>,
}

#[derive(Debug, Args)]
struct ReportArgs {
    /// Path to results.json or to the directory containing it.
    input: PathBuf,

    /// Include passing gates and fully awarded criteria.
    #[arg(long)]
    verbose: bool,
}

#[derive(Debug, Args)]
struct InsightsArgs {
    /// Results: results.json files, or directories read for every results.json below them.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// Print the readings as JSON.
    #[arg(long)]
    json: bool,
    /// Permutations of each A/A comparison's tests, at least 1 (default 10000).
    #[arg(long)]
    permutations: Option<usize>,
    /// Failures of known component, a JSON object of attempt id to product, model, provider, infrastructure, evaluator or undetermined, to validate the attribution against (with the runs of agents of known poor quality, which are the model's).
    #[arg(long)]
    attribution_truth: Vec<PathBuf>,
    /// The history of Harness releases with what happened in real use after each (scripts/field_history.py), to read the E2E against.
    #[arg(long)]
    field: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct EvaluatorArgs {
    /// Results of the baseline and of the agents of known quality (config/agents): results.json files or directories.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// Human verdicts, a JSON object of attempt id to true (the task's purpose was met) or false.
    #[arg(long)]
    labels: Option<PathBuf>,
    /// Each candidate read, a JSON object of attempt id to `{"confirmed": bool, "why": "..."}`: a
    /// candidate counts as the evaluator's false success until read, and leaves the count when cleared.
    #[arg(long)]
    readings: Option<PathBuf>,
    /// Print the check as JSON, with `kind` "evaluator" and `generated_at`, as the Console's
    /// Benchmark Health reads it from `<runs_dir>/lab/`.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct DiscoverArgs {
    #[arg(long, env = "III_URL", default_value = "ws://127.0.0.1:49134")]
    url: String,
    #[arg(long, env = "HARNESS_E2E_MODEL")]
    model: String,
    #[arg(long, env = "HARNESS_E2E_PROVIDER")]
    provider: String,
    /// Where each probe's results and the discovery go.
    #[arg(long, default_value = "target/e2e/discovery")]
    output: PathBuf,
    /// Runs of a level that failed once, to see the failure reproduce.
    #[arg(long, default_value_t = 3)]
    reproduce: usize,
    /// A run passes when it completed with at least this score.
    #[arg(long, default_value_t = 100.0)]
    pass_score: f64,
}

#[derive(Debug, Args)]
struct InvarianceArgs {
    /// Results to read: results.json files or directories.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// Print the reading as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct UsageArgs {
    /// results.json files, exported transcripts (`{"messages": [...]}`), or directories read for every results.json below them.
    paths: Vec<PathBuf>,
    /// Also read the root sessions of this stack's session-manager (III_NAMESPACE picks the project).
    #[arg(long)]
    url: Option<String>,
    /// The most sessions read from the stack, newest first.
    #[arg(long, default_value_t = 500)]
    limit: usize,
    /// A problem becomes a case when this many sessions show it.
    #[arg(long, default_value_t = 2)]
    min_sessions: u64,
    /// Write each recurring case as <id>.json in this directory.
    #[arg(long)]
    cases_out: Option<PathBuf>,
    /// Print the scan as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CompareArgs {
    /// Arm A, the reference: a results.json, or a directory read for every results.json below it.
    a: PathBuf,
    /// Arm B, compared with A.
    b: PathBuf,
    /// Points of quality B may lose and still be non-inferior, a finite number above 0 (default 5).
    #[arg(long)]
    margin: Option<f64>,
    /// Relative cost change that counts as no change, between 0 and 1 (default 0.05).
    #[arg(long)]
    equivalence: Option<f64>,
    /// Permutations of each test, at least 1 (default 10000).
    #[arg(long)]
    permutations: Option<usize>,
    /// Seed of the permutations (default 0).
    #[arg(long)]
    seed: Option<u64>,
    #[arg(long, default_value = "A")]
    label_a: String,
    #[arg(long, default_value = "B")]
    label_b: String,
    /// Print the comparison as JSON.
    #[arg(long)]
    json: bool,
    /// Exit 3 when the verdict is one of these, comma-separated; `unavailable` is no calibrated verdict. Without it compare exits 0 whatever the verdict. Exit codes: 0 printed, verdict not listed; 1 error; 2 usage error; 3 printed, verdict listed.
    #[arg(long, value_enum, value_delimiter = ',')]
    fail_on: Vec<FailOn>,
}

/// A `compare --fail-on` word: a verdict, or `unavailable` when there is no calibrated verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
enum FailOn {
    Better,
    NoDifference,
    Worse,
    CannotTell,
    Unavailable,
}

fn fail_on_exit_code(verdict: Option<verdict::Verdict>, fail_on: &[FailOn]) -> i32 {
    let word = match verdict {
        Some(verdict::Verdict::Better) => FailOn::Better,
        Some(verdict::Verdict::NoDifference) => FailOn::NoDifference,
        Some(verdict::Verdict::Worse) => FailOn::Worse,
        Some(verdict::Verdict::CannotTell) => FailOn::CannotTell,
        None => FailOn::Unavailable,
    };
    if fail_on.contains(&word) {
        3
    } else {
        0
    }
}

fn main() -> Result<()> {
    disable_iii_telemetry();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run_cli())
}

/// iii's anonymous product-usage telemetry stays off for this worker and for
/// every engine, CLI and worker it starts, which inherit its environment,
/// whatever it inherited itself.
fn disable_iii_telemetry() {
    // Before the runtime starts any thread, so nothing reads the environment
    // while it changes (the reason `set_var` is `unsafe` from Rust 2024).
    std::env::set_var("III_TELEMETRY_ENABLED", "false");
}

async fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    if cli.manifest {
        println!("{}", serde_json::to_string(&manifest::build_manifest())?);
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    match cli.command {
        None => worker::serve(WorkerArgs::default()).await,
        Some(Command::Worker(args)) => worker::serve(args).await,
        Some(Command::List) => {
            let ids = ScenarioId::ALL
                .into_iter()
                .map(ScenarioId::as_str)
                .collect::<Vec<_>>();
            println!("{}", serde_json::to_string(&ids)?);
            Ok(())
        }
        Some(Command::Catalog { seed }) => {
            let catalog = scenarios_list(ScenariosListRequest {
                seed: Some(seed),
                specs: Vec::new(),
            })?;
            println!("{}", serde_json::to_string(&catalog)?);
            Ok(())
        }
        Some(Command::TestPlan { command }) => test_plan(command),
        Some(Command::Models(args)) => models(args).await,
        Some(Command::Run(args)) => run(*args).await,
        Some(Command::Report(args)) => report(args),
        Some(Command::Compare(args)) => match compare(args)? {
            0 => Ok(()),
            // std::process::exit flushes stdout first; the verdict is already printed.
            code => std::process::exit(code),
        },
        Some(Command::Insights(args)) => insights(args),
        Some(Command::Usage(args)) => usage(args).await,
        Some(Command::Release(args)) => release(args),
        Some(Command::Evaluator(args)) => evaluator(args),
        Some(Command::Invariance(args)) => invariance(args),
        Some(Command::Context(args)) => context_benchmark(args),
        Some(Command::Autonomy(args)) => selective_autonomy(args),
        Some(Command::Discover(args)) => discover(args),
    }
}

async fn usage(args: UsageArgs) -> Result<()> {
    use harness_e2e::intelligence::usage;
    anyhow::ensure!(
        !args.paths.is_empty() || args.url.is_some(),
        "give results or transcripts to read, or --url of a stack"
    );
    let mut scan = usage::Scan::default();
    for path in &args.paths {
        usage::scan_documents(&mut scan, &harness_e2e::intelligence::documents(path)?);
    }
    if let Some(url) = &args.url {
        let context = harness_e2e::context::E2eContext::connect(url)
            .await
            .context("connect to the iii stack")?;
        let result = usage::scan_stack(&context, &mut scan, args.limit).await;
        context.shutdown().await;
        result?;
    }
    if let Some(directory) = &args.cases_out {
        std::fs::create_dir_all(directory)?;
        for case in scan.recurring_cases(args.min_sessions) {
            std::fs::write(
                directory.join(format!("{}.json", case.id)),
                serde_json::to_string_pretty(&case)? + "\n",
            )?;
        }
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&scan)?);
    } else {
        print!("{}", usage::text(&scan, args.min_sessions));
    }
    Ok(())
}

fn insights(args: InsightsArgs) -> Result<()> {
    let mut documents = Vec::new();
    for path in &args.paths {
        documents.extend(harness_e2e::intelligence::documents(path)?);
    }
    let mut insights = harness_e2e::intelligence::insights(&documents);
    let rule = || verdict::Rule {
        permutations: args.permutations.unwrap_or(10_000).max(1),
        ..verdict::Rule::default()
    };
    insights.calibration = Some(harness_e2e::intelligence::calibration::assess(
        &documents, &rule,
    ));
    if let Some(path) = &args.field {
        let history = serde_json::from_slice(&std::fs::read(path)?)
            .with_context(|| format!("reading {}", path.display()))?;
        insights.field = Some(harness_e2e::intelligence::field::assess(
            &documents, &history, &rule,
        ));
    }
    let mut truth = harness_e2e::intelligence::attribution::known_from_agents(&documents);
    let mut sources = if truth.is_empty() {
        Vec::new()
    } else {
        vec!["agents of known quality".to_owned()]
    };
    for path in &args.attribution_truth {
        let known: std::collections::BTreeMap<
            String,
            harness_e2e::intelligence::attribution::Component,
        > = serde_json::from_slice(&std::fs::read(path)?)
            .with_context(|| format!("reading {}", path.display()))?;
        truth.extend(known);
        // `faults/truth.json` reads as `faults/truth`: the folder names it.
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        sources.push(match path.parent().and_then(|p| p.file_name()) {
            Some(parent) => format!("{}/{stem}", parent.to_string_lossy()),
            None => stem.into(),
        });
    }
    if !truth.is_empty() {
        insights.attribution.validation = Some(harness_e2e::intelligence::attribution::validate(
            &insights.attribution,
            &truth,
            &sources.join(" + "),
        ));
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&insights)?);
    } else {
        print!("{}", harness_e2e::intelligence::text(&insights));
    }
    Ok(())
}

fn evaluator(args: EvaluatorArgs) -> Result<()> {
    let mut documents = Vec::new();
    for path in &args.paths {
        documents.extend(harness_e2e::intelligence::documents(path)?);
    }
    let labels = match &args.labels {
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)?,
        None => Default::default(),
    };
    let mut check = harness_e2e::evaluator_check::check(&documents, &labels);
    if let Some(path) = &args.readings {
        harness_e2e::evaluator_check::confirm(
            &mut check,
            &serde_json::from_slice(&std::fs::read(path)?)?,
        );
    }
    if args.json {
        let mut summary = serde_json::to_value(&check)?;
        summary["kind"] = "evaluator".into();
        summary["generated_at"] = chrono::Utc::now()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            .into();
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        print!("{}", harness_e2e::evaluator_check::text(&check));
    }
    Ok(())
}

fn invariance(args: InvarianceArgs) -> Result<()> {
    let mut documents = Vec::new();
    for path in &args.paths {
        documents.extend(harness_e2e::intelligence::documents(path)?);
    }
    let reading = harness_e2e::metamorphic::invariance(&documents);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&reading)?);
    } else {
        print!("{}", harness_e2e::metamorphic::text(&reading));
    }
    Ok(())
}

/// Each probe is this binary's own `run`, at the probe's level.
fn discover(args: DiscoverArgs) -> Result<()> {
    use harness_e2e::scenarios::context_engineering::LEVEL_ENV;
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(&args.output)?;
    let mut probe = 0;
    let settings = harness_e2e::discovery::Settings {
        reproduce: args.reproduce,
        pass_score: args.pass_score,
    };
    let discovery = harness_e2e::discovery::discover(settings, |level, runs| {
        probe += 1;
        let output = args.output.join(format!("probe-{probe:02}"));
        eprintln!("probe {probe}: {} ×{runs}", level.label());
        let status = std::process::Command::new(&exe)
            .args([
                "run",
                "--url",
                &args.url,
                "--provider",
                &args.provider,
                "--model",
                &args.model,
            ])
            .args([
                "--scenario",
                "context_engineering",
                "--runs",
                &runs.to_string(),
            ])
            .args(["--technical-retries", "1", "--output"])
            .arg(&output)
            .env(LEVEL_ENV, level.label())
            .stdout(std::process::Stdio::null())
            .status()?;
        let results = output.join("results.json");
        anyhow::ensure!(
            results.exists(),
            "probe {probe} wrote no results ({status})"
        );
        Ok(serde_json::from_slice(&std::fs::read(results)?)?)
    })?;
    std::fs::write(
        args.output.join("discovery.json"),
        serde_json::to_vec_pretty(&discovery)?,
    )?;
    print!("{}", harness_e2e::discovery::text(&discovery));
    Ok(())
}

fn selective_autonomy(args: InvarianceArgs) -> Result<()> {
    let mut documents = Vec::new();
    for path in &args.paths {
        documents.extend(harness_e2e::intelligence::documents(path)?);
    }
    let reading = harness_e2e::selective_autonomy::read(&documents);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&reading)?);
    } else {
        print!("{}", harness_e2e::selective_autonomy::text(&reading));
    }
    Ok(())
}

fn context_benchmark(args: InvarianceArgs) -> Result<()> {
    let mut documents = Vec::new();
    for path in &args.paths {
        documents.extend(harness_e2e::intelligence::documents(path)?);
    }
    let reading = harness_e2e::context_benchmark::read(&documents);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&reading)?);
    } else {
        print!("{}", harness_e2e::context_benchmark::text(&reading));
    }
    Ok(())
}

fn release(args: CompareArgs) -> Result<()> {
    let default = verdict::Rule::default();
    let rule = verdict::Rule {
        margin: args.margin.unwrap_or(default.margin),
        equivalence: args.equivalence.unwrap_or(default.equivalence),
        permutations: args.permutations.unwrap_or(default.permutations),
        seed: args.seed.unwrap_or(default.seed),
        ..default
    };
    let (a, _) = verdict::read_arm(&args.a)?;
    let (b, _) = verdict::read_arm(&args.b)?;
    let comparison = verdict::compare(&a, &b, &rule);
    let report = harness_e2e::release::assess(
        &harness_e2e::intelligence::documents(&args.a)?,
        &harness_e2e::intelligence::documents(&args.b)?,
        comparison,
        (&args.label_a, &args.label_b),
    );
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", harness_e2e::release::text(&report));
    }
    Ok(())
}

fn compare(args: CompareArgs) -> Result<i32> {
    let default = verdict::Rule::default();
    let rule = verdict::Rule {
        margin: args.margin.unwrap_or(default.margin),
        equivalence: args.equivalence.unwrap_or(default.equivalence),
        permutations: args.permutations.unwrap_or(default.permutations),
        seed: args.seed.unwrap_or(default.seed),
        ..default
    };
    anyhow::ensure!(
        rule.margin.is_finite() && rule.margin > 0.0,
        "--margin must be a finite number above 0"
    );
    anyhow::ensure!(
        rule.equivalence > 0.0 && rule.equivalence < 1.0,
        "--equivalence must be between 0 and 1"
    );
    anyhow::ensure!(rule.permutations >= 1, "--permutations must be at least 1");
    let (a, skipped_a) = verdict::read_arm(&args.a)?;
    let (b, skipped_b) = verdict::read_arm(&args.b)?;
    let mut comparison = verdict::compare(&a, &b, &rule);
    comparison.warnings.extend(verdict::shared_runs(&a, &b));
    for (label, skipped) in [(&args.label_a, skipped_a), (&args.label_b, skipped_b)] {
        comparison.warnings.extend(
            skipped
                .into_iter()
                .map(|warning| format!("{label}: {warning}")),
        );
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&comparison)?);
    } else {
        print!(
            "{}",
            verdict::text(&comparison, &args.label_a, &args.label_b)
        );
    }
    Ok(fail_on_exit_code(comparison.verdict, &args.fail_on))
}

async fn models(args: ModelsArgs) -> Result<()> {
    let context = harness_e2e::context::E2eContext::connect(&args.url)
        .await
        .context("connect to the iii stack")?;
    if !context.function_exists("harness::send").await? {
        bail!(
            "connected iii stack does not expose harness::send; verify --url points to the Harness stack"
        );
    }
    if !context.function_exists("router::models::list").await? {
        bail!(
            "connected Harness stack does not expose router::models::list; start its llm-router before loading models"
        );
    }
    let result = harness_e2e::catalog::list(&context, args.provider.as_deref()).await;
    context.shutdown().await;
    let models = result?;
    print!("{}", harness_e2e::catalog::summary(&models));
    Ok(())
}

fn report(args: ReportArgs) -> Result<()> {
    let (report, path) = E2eReport::read_from(&args.input)?;
    print!("{}", report.summary(args.verbose));
    println!("report: {}", path.display());
    Ok(())
}

async fn run(args: RunArgs) -> Result<()> {
    let selected_scenarios = scenarios::selected(&args.scenario);
    if let Some(transform) = args.variant {
        let refused = selected_scenarios
            .iter()
            .filter_map(|scenario| {
                transform
                    .refuses(scenario.module())
                    .map(|why| format!("{}: {why}", scenario.as_str()))
            })
            .collect::<Vec<_>>();
        if !refused.is_empty() {
            anyhow::bail!(
                "the {} variant does not apply to {}",
                transform.name(),
                refused.join("; ")
            );
        }
    }
    let technical_retries = args.technical_retries.unwrap_or_else(|| {
        if selected_scenarios
            .iter()
            .any(|scenario| !scenario.execution_kind().replay_safe())
        {
            0
        } else {
            1
        }
    });
    // `off` is the provider's native switch, not a level: DeepSeek refuses a
    // request that carries both, so the two never travel together.
    let thinking_off = args
        .thinking
        .as_deref()
        .is_some_and(|value| matches!(value, "off" | "disabled" | "none"));
    let subject = SubjectConfig {
        provider_options: thinking_off
            .then(|| serde_json::json!({ &args.provider: { "thinking": "disabled" } })),
        thinking_level: args.thinking.filter(|_| !thinking_off),
        model: args.model,
        provider: args.provider,
        agent: args.agent,
        priced: None,
        context_window: None,
        harness: args.harness.filter(|harness| harness != "iii"),
    };
    let execution_id = args
        .runs_dir
        .as_ref()
        .map(|_| uuid::Uuid::new_v4().simple().to_string());
    let output = args
        .runs_dir
        .as_ref()
        .zip(execution_id.as_ref())
        .map_or(args.output, |(runs_dir, execution_id)| {
            runs_dir.join(execution_id).join("results")
        });
    let outcome = run_suite(SuiteRunConfig {
        url: args.url,
        execution_id,
        subject,
        output,
        history_dir: args.runs_dir,
        scenarios: selected_scenarios,
        runs: args.runs,
        seed: args.seed,
        rotating_seeds: args.rotating_seeds,
        technical_retries,
        slot_start_deadline_seconds: harness_e2e::suite::resolve_slot_start_deadline(None)?,
        progress_interval: (args.progress_interval_seconds > 0)
            .then(|| std::time::Duration::from_secs(args.progress_interval_seconds)),
        control: None,
        observation_contract: None,
        variant: args.variant,
        variant_writer: args.variant_writer,
    })
    .await
    .context("run E2E quality suite")?;

    print!("{}", outcome.report.summary(false));
    if let Some(path) = &outcome.report_path {
        println!("report: {}", path.display());
    } else {
        eprintln!(
            "report persistence failed: {}",
            outcome.report.persistence_errors.join("; ")
        );
    }
    if outcome.report_path.is_none() || !outcome.report.execution_succeeded() {
        bail!("E2E execution failed");
    }
    tracing::info!(path = ?outcome.report_path, "E2E execution completed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_worker_starts_inherits_iii_telemetry_off() {
        std::env::set_var("III_TELEMETRY_ENABLED", "true");
        disable_iii_telemetry();
        let child = std::process::Command::new("sh")
            .args(["-c", "printf %s \"$III_TELEMETRY_ENABLED\""])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&child.stdout), "false");
    }

    #[test]
    fn list_subcommand_needs_no_model_configuration() {
        assert!(matches!(
            Cli::try_parse_from(["harness-e2e", "list"])
                .unwrap()
                .command,
            Some(Command::List)
        ));
    }

    #[test]
    fn no_subcommand_runs_the_worker_with_defaults() {
        let cli = Cli::try_parse_from(["harness-e2e"]).unwrap();
        assert!(!cli.manifest);
        assert!(cli.command.is_none());
    }

    #[test]
    fn manifest_flag_needs_no_worker_configuration() {
        let cli = Cli::try_parse_from(["harness-e2e", "--manifest"]).unwrap();
        assert!(cli.manifest);
        assert!(cli.command.is_none());
    }

    #[test]
    fn worker_subcommand_has_no_lifecycle_overrides() {
        let cli = Cli::try_parse_from(["harness-e2e", "worker"]).unwrap();
        let Some(Command::Worker(_args)) = cli.command else {
            panic!("expected worker command");
        };
        assert!(
            Cli::try_parse_from(["harness-e2e", "worker", "--url", "ws://localhost:1"]).is_err()
        );
    }

    #[test]
    fn models_subcommand_accepts_an_optional_provider() {
        let cli =
            Cli::try_parse_from(["harness-e2e", "models", "--provider", "openai-codex"]).unwrap();
        let Some(Command::Models(args)) = cli.command else {
            panic!("expected models command");
        };
        assert_eq!(args.provider.as_deref(), Some("openai-codex"));
        assert_eq!(args.url, "ws://127.0.0.1:49134");
    }

    #[test]
    fn run_accepts_a_built_in_scenario_id() {
        let cli = Cli::try_parse_from([
            "harness-e2e",
            "run",
            "--model",
            "model",
            "--provider",
            "provider",
            "--scenario",
            "persistent_state",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert_eq!(args.scenario, [ScenarioId::PersistentState]);
        assert_eq!(args.output, PathBuf::from("target/e2e"));
        assert!(args.runs_dir.is_none());
        assert_eq!(args.technical_retries, None);
        assert_eq!(args.progress_interval_seconds, 15);
    }

    #[test]
    fn run_rejects_an_unknown_scenario_id() {
        assert!(Cli::try_parse_from([
            "harness-e2e",
            "run",
            "--model",
            "model",
            "--provider",
            "provider",
            "--scenario",
            "markdown_persistent_state",
        ])
        .is_err());
    }

    #[test]
    fn standalone_dashboard_commands_are_removed() {
        for command in ["dashboard", "serve"] {
            assert!(Cli::try_parse_from(["harness-e2e", command]).is_err());
        }
    }

    #[test]
    fn compare_reads_each_arm_from_a_file_or_every_results_json_below_a_directory() {
        let cli =
            Cli::try_parse_from(["harness-e2e", "compare", "a", "b", "--margin", "3"]).unwrap();
        let Some(Command::Compare(args)) = cli.command else {
            panic!("expected compare command");
        };
        assert_eq!((args.a, args.b), (PathBuf::from("a"), PathBuf::from("b")));
        assert_eq!(
            (args.margin, args.seed, args.json),
            (Some(3.0), None, false)
        );
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/verdict");
        let arm = tempfile::tempdir().unwrap();
        // A root bundle repeats its groups' results: each run counts once.
        for group in ["group", "root"] {
            std::fs::create_dir(arm.path().join(group)).unwrap();
            std::fs::copy(
                fixtures.join("se-1.8.50.json"),
                arm.path().join(group).join("results.json"),
            )
            .unwrap();
        }
        // A truncated results.json is skipped, and said.
        std::fs::create_dir(arm.path().join("cut")).unwrap();
        std::fs::write(arm.path().join("cut/results.json"), "{\"scenarios\": [").unwrap();
        let (runs, skipped) = verdict::read_arm(arm.path()).unwrap();
        assert_eq!(runs.len(), 30);
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].starts_with("Skipped ") && skipped[0].contains("cut/results.json"));
        assert!(verdict::read_arm(&fixtures.join("missing")).is_err());
        let args = |margin: Option<f64>, equivalence: Option<f64>, permutations| CompareArgs {
            a: fixtures.join("se-1.8.44.json"),
            b: arm.path().to_owned(),
            margin,
            equivalence,
            permutations: Some(permutations),
            seed: None,
            label_a: "A".into(),
            label_b: "B".into(),
            json: true,
            fail_on: Vec::new(),
        };
        assert_eq!(compare(args(None, None, 100)).unwrap(), 0);
        // Out of range, not finite, or no permutation.
        for (margin, equivalence, permutations) in [
            (Some(0.0), None, 100),
            (Some(f64::INFINITY), None, 100),
            (Some(f64::NAN), None, 100),
            (None, Some(1.0), 100),
            (None, Some(0.0), 100),
            (None, Some(f64::NAN), 100),
            (None, None, 0),
        ] {
            assert!(compare(args(margin, equivalence, permutations)).is_err());
        }
    }

    #[test]
    fn compare_fail_on_exits_3_only_for_a_listed_verdict() {
        use verdict::Verdict::*;
        let all = [
            Some(Better),
            Some(NoDifference),
            Some(Worse),
            Some(CannotTell),
            None,
        ];
        for v in all {
            assert_eq!(fail_on_exit_code(v, &[]), 0);
        }
        let gate = [FailOn::Worse, FailOn::CannotTell];
        assert_eq!(fail_on_exit_code(Some(Worse), &gate), 3);
        assert_eq!(fail_on_exit_code(Some(CannotTell), &gate), 3);
        assert_eq!(fail_on_exit_code(Some(Better), &gate), 0);
        assert_eq!(fail_on_exit_code(Some(NoDifference), &gate), 0);
        assert_eq!(fail_on_exit_code(None, &gate), 0);
        assert_eq!(fail_on_exit_code(None, &[FailOn::Unavailable]), 3);
        assert_eq!(fail_on_exit_code(Some(Better), &[FailOn::Better]), 3);
        assert_eq!(
            fail_on_exit_code(Some(NoDifference), &[FailOn::NoDifference]),
            3
        );

        let parse = |extra: &[&str]| {
            Cli::try_parse_from([&["harness-e2e", "compare", "a", "b"][..], extra].concat())
        };
        let Some(Command::Compare(args)) = parse(&[]).unwrap().command else {
            panic!("compare")
        };
        assert!(args.fail_on.is_empty());
        let Some(Command::Compare(args)) =
            parse(&["--fail-on", "worse,cannot_tell", "--fail-on", "unavailable"])
                .unwrap()
                .command
        else {
            panic!("compare")
        };
        assert_eq!(
            args.fail_on,
            vec![FailOn::Worse, FailOn::CannotTell, FailOn::Unavailable]
        );
        let error = parse(&["--fail-on", "cannot-tell"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn report_subcommand_accepts_a_results_directory() {
        let cli = Cli::try_parse_from(["harness-e2e", "report", "target/e2e"]).unwrap();
        let Some(Command::Report(args)) = cli.command else {
            panic!("expected report command");
        };
        assert_eq!(args.input, PathBuf::from("target/e2e"));
    }
}
