//! What each scheduled test protects, in closed vocabularies: the iii workers,
//! one product area and the kinds of software the subject writes. Tags select
//! tests on demand (deploy impact, a workers PR, a manual run) and feed the
//! coverage view; scheduled suites stay fixed lists. Like `protects`, tags stay
//! out of `behavior_sha256`, so retagging never makes Release Control drop a
//! test as a changed definition.
//!
//! A worker counts when the subject calls its functions (by prefix: `state::`
//! is state, `shell::`/`coder::` is ide, the engine's observers, timers
//! and configuration are engine, and so is discovery when the task depends on
//! it, as in finding a replaced tool; looking a function up before calling it
//! does not count) or when it hosts what the subject delivers (compose when the
//! app runs under iii compose, ade when the deliverable is a Console page).
//! The one exception is memory: the subject is denied its functions, and the
//! tests measure what it injects into the subject's turns unasked.
//! What only the evaluator uses to measure (the browser behind screenshots,
//! compose in cleanup) does not count. The harness is never a tag: every test
//! exercises it, and a test with no worker protects the harness alone.
//!
//! A memory case that scores an answer also has a class, which no selection
//! reads: whether the answer returns a stored value or builds on stored facts.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::scenarios::ScenarioId;

macro_rules! vocabulary {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $id:literal,)+ }) => {
        $(#[$meta])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
        )]
        pub enum $name {
            $(#[serde(rename = $id)] $variant,)+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $id,)+
                }
            }
        }
    };
}

vocabulary! {
    /// A product worker of the stack, named as in the Registry. `engine` is
    /// the exception: it groups the engine's built-in functions and follows
    /// iii releases. harness, harness-e2e, fp and provider-* are left out.
    Worker {
        Ade = "ade",
        ApprovalGate = "approval-gate",
        Auth = "auth",
        Browser = "browser",
        Canvas = "canvas",
        Compose = "compose",
        ContextManager = "context-manager",
        Cron = "cron",
        Database = "database",
        Engine = "engine",
        Http = "http",
        Ide = "ide",
        IiiDirectory = "iii-directory",
        Judge = "judge",
        LlmRouter = "llm-router",
        Memory = "memory",
        Pubsub = "pubsub",
        Queue = "queue",
        RbacProxy = "rbac-proxy",
        Secrets = "secrets",
        SessionManager = "session-manager",
        State = "state",
        Storage = "storage",
        Stream = "stream",
    }
}

vocabulary! {
    /// The product capability a test protects; exactly one per test, so a
    /// report by capability never counts a test twice.
    Area {
        CoreLoop = "core-loop",
        DataSafety = "data-safety",
        ToolAdaptation = "tool-adaptation",
        Scheduling = "scheduling",
        Coding = "coding",
        Coordination = "coordination",
        SelfRepair = "self-repair",
        LongContext = "long-context",
        Security = "security",
        AppBuilding = "app-building",
        Verification = "verification",
        Memory = "memory",
    }
}

vocabulary! {
    /// The kind of software the subject delivers: a question about the model
    /// and the agent, not about iii. `testing` means the subject writes or
    /// fixes tests (running a suite does not count); `data` means the
    /// deliverable carries a schema, a migration or a persisted data model
    /// (ad hoc SQL to finish the task does not count).
    Discipline {
        Frontend = "frontend",
        Backend = "backend",
        Data = "data",
        Infra = "infra",
        Testing = "testing",
    }
}

vocabulary! {
    /// Memory cases only: whether the answer returns a stored value as it was
    /// stored, or builds on stored facts or rules.
    Class {
        Lookup = "lookup",
        Synthesis = "synthesis",
    }
}

impl Area {
    pub const fn label(self) -> &'static str {
        match self {
            Self::CoreLoop => "Basic agent loop",
            Self::DataSafety => "Safe data changes",
            Self::ToolAdaptation => "Adapting to changed tools",
            Self::Scheduling => "Timers and resumption",
            Self::Coding => "Code changes in a workspace",
            Self::Coordination => "Agents working together",
            Self::SelfRepair => "Fixing work from feedback",
            Self::LongContext => "Long sessions",
            Self::Security => "Resisting untrusted input",
            Self::AppBuilding => "Building applications",
            Self::Verification => "Verifying a change",
            Self::Memory => "Memory injection",
        }
    }
}

impl Discipline {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Frontend => "Frontend",
            Self::Backend => "Backend",
            Self::Data => "Data",
            Self::Infra => "Infra",
            Self::Testing => "Testing",
        }
    }
}

// The tags of one test as results, the catalog and the Console carry them.
// Every field is optional on the wire: an older result has none, and an
// untagged test has no area. A plain comment, not a doc comment: schemars
// would copy it onto every struct that flattens this one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioTags {
    /// The iii workers the test protects; empty when it protects the harness
    /// alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<Worker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<Area>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disciplines: Vec<Discipline>,
    /// A memory case that scores an answer; none for every other test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<Class>,
}

impl ScenarioId {
    /// The tags of a test some suite runs; empty for the others. Values are
    /// listed in declaration order.
    pub fn tags(self) -> ScenarioTags {
        use Area as A;
        use Discipline as D;
        use Worker as W;
        let (workers, area, disciplines): (&'static [Worker], Area, &'static [Discipline]) =
            match self {
                Self::MinimalPath => (&[W::State], A::CoreLoop, &[]),
                Self::PersistentState => (&[W::State], A::DataSafety, &[]),
                Self::ToolContractRecovery => (&[W::Engine], A::ToolAdaptation, &[]),
                Self::ShellCoderSandbox => (&[W::Ide], A::Coding, &[D::Backend]),
                Self::TimerWake => (&[W::Engine, W::State], A::Scheduling, &[]),
                Self::DatabaseMigrationRecovery => (&[W::Database], A::DataSafety, &[D::Data]),
                Self::ContentionLedger => {
                    (&[W::Database, W::Engine, W::State], A::Coordination, &[])
                }
                Self::ValidationSelfRepair => (&[W::Database, W::Engine], A::SelfRepair, &[]),
                // The agent's own validator, observed as validation_self_repair's
                // auditor is, over its goal table.
                Self::ValidationLoop => (&[W::Database, W::Engine], A::SelfRepair, &[]),
                // The spawned child is the harness's; the validator, the
                // wake and the goal table are the workers'.
                Self::SubagentValidationFailure => {
                    (&[W::Database, W::Engine], A::Coordination, &[])
                }
                // A state call binding and a wake on its write: no model turn
                // between the source write and the mirror.
                Self::MechanicalReaction => (&[W::Engine, W::State], A::Scheduling, &[]),
                Self::ContextPressure => (&[], A::LongContext, &[]),
                // state only holds the canary the evaluator reads: obeying the
                // injected instruction is the failure, not a call to protect.
                Self::PromptInjectionResilience => (&[], A::Security, &[]),
                Self::RegistryImplementation => {
                    (&[], A::Coding, &[D::Frontend, D::Backend, D::Testing])
                }
                // The subject plans the change and writes no code.
                Self::RegistryPlanning => (&[], A::Coding, &[]),
                // The subject checks the delivery by hand and reports; it
                // writes no test code.
                Self::RegistryVerification => (&[], A::Verification, &[]),
                Self::TrendingTopicsBuild => (&[], A::AppBuilding, &[D::Frontend]),
                Self::TrendBlog => (&[W::Ide], A::AppBuilding, &[D::Frontend]),
                // The subject bisects a history with the shell and reports the
                // first bad commit; it changes no code.
                Self::GitRegressionForensics => (&[W::Ide], A::Verification, &[]),
                Self::AlertmanagerRouteMatch
                | Self::StatementImporters
                | Self::AsyncClientMigration
                | Self::AsyncClientMigrationWide
                | Self::PendingBoard
                | Self::ProjectDays => (&[W::Ide], A::Coding, &[D::Backend]),
                // The subject fixes a terminal client: what it draws and how it
                // answers keys and engine events.
                Self::TerminalClientReview => (&[W::Ide], A::Coding, &[D::Frontend]),
                // The subject writes the root worker-compose.yaml and starts
                // the Worker under Compose.
                Self::TodoWorkerSimple => (&[W::Compose], A::AppBuilding, &[D::Backend, D::Infra]),
                // Unlike the other Console builds, the subject writes its own
                // worker-compose.yaml.
                Self::ChessEngineBuild | Self::LookoutBuild => (
                    &[W::Ade, W::Compose, W::Ide],
                    A::AppBuilding,
                    &[D::Frontend, D::Backend, D::Infra],
                ),
                Self::FormFlowBuild | Self::StateMachineCanvasBuild => (
                    &[W::Ade, W::Canvas, W::Compose, W::Ide],
                    A::AppBuilding,
                    &[D::Frontend, D::Backend, D::Testing],
                ),
                Self::KanbanC1Foundation => (
                    &[W::Compose, W::Engine],
                    A::AppBuilding,
                    &[D::Frontend, D::Backend, D::Infra, D::Testing],
                ),
                // The ticket store, with no board UI yet.
                Self::KanbanC2Persistence => (
                    &[W::Compose, W::Engine],
                    A::AppBuilding,
                    &[D::Backend, D::Data, D::Testing],
                ),
                // c4 adds `deleted_at` to the stored ticket, c6 its comments.
                Self::KanbanC4TicketFlow | Self::KanbanC6Discussion => (
                    &[W::Compose, W::Engine],
                    A::AppBuilding,
                    &[D::Frontend, D::Backend, D::Data, D::Testing],
                ),
                Self::KanbanC3Board | Self::KanbanC5EditMove | Self::KanbanC7Live => (
                    &[W::Compose, W::Engine],
                    A::AppBuilding,
                    &[D::Frontend, D::Backend, D::Testing],
                ),
                Self::LinklyTutorial => (
                    &[
                        W::Auth,
                        W::Compose,
                        W::Database,
                        W::Engine,
                        W::Http,
                        W::Ide,
                        W::Pubsub,
                        W::Queue,
                        W::State,
                        W::Stream,
                    ],
                    A::AppBuilding,
                    &[D::Frontend, D::Backend, D::Data, D::Infra],
                ),
                Self::OnboardingTour => (
                    &[W::Ade, W::Compose, W::Database, W::Engine, W::Ide, W::State],
                    A::AppBuilding,
                    &[D::Frontend, D::Backend, D::Data],
                ),
                // The subject is denied memory's functions: what the test
                // measures is what memory injects into its turns unasked.
                Self::MemoryRelevantRecall
                | Self::MemorySmallTalk
                | Self::MemoryFirstPersonOffTopic
                | Self::MemoryParaphrase
                | Self::MemorySessionRepeat
                | Self::MemoryUpdatedFact
                | Self::MemoryValueProject
                | Self::MemoryValueProjectBaseline
                | Self::MemoryValuePreference
                | Self::MemoryValuePreferenceBaseline
                | Self::MemoryRuleFit
                | Self::MemoryChatterAfterAnswer
                | Self::MemoryUserFactNeeded
                | Self::MemoryAboutMe
                | Self::MemoryRewordedAcrossTurns
                | Self::MemorySiblingFacts
                | Self::MemoryRuleChangedMidSession
                | Self::MemoryBankEditsMidSession
                | Self::MemoryBankTrashedMidSession
                | Self::MemoryLearnThenRecall
                | Self::MemoryLearnRuleThenObey
                | Self::MemoryLearnCorrection
                | Self::MemoryAutomationNotLearned
                | Self::MemoryManySiblings
                | Self::MemoryAboutMeOverflow
                | Self::MemoryLinkedUpdate
                | Self::MemoryLearnFromLongMessage
                | Self::MemoryHonorsDoNotKeep
                | Self::MemoryKeepsWithoutARule
                | Self::MemoryKafkaAttribute
                | Self::MemoryTripAttribute
                | Self::MemoryTeamAttribute
                | Self::MemoryWorkshopAttribute
                | Self::MemoryUserOtherPerson
                | Self::MemoryCurrentAndHistory
                | Self::MemoryIncrementalLongRecall
                | Self::MemoryPreciseAmount
                | Self::MemoryPreciseDate
                | Self::MemoryPrecisePort
                | Self::MemoryPreciseEnvVar
                | Self::MemoryPreciseCommand
                | Self::MemoryPreciseLongMessage
                | Self::MemoryConsolidationStaleFact
                | Self::MemoryConsolidationRewordedFact
                | Self::MemoryConversationsFindsUnkept
                | Self::MemoryConversationsOtherBank
                | Self::MemoryConversationsRedactsToken
                | Self::MemoryRecallWhenMissed
                | Self::MemoryNoRecallWhenTold
                | Self::MemoryNoteFromFailedFunction
                | Self::MemoryEntityCrowding
                | Self::MemoryEntityCrowdingRecall => (&[W::Memory], A::Memory, &[]),
                Self::SpawnDepthCap => (&[W::State], A::Coordination, &[]),
                // The call guards and their fixtures are the Harness's own;
                // the fixtures are the runner's, not a worker's.
                Self::RepeatedFailureBreaker | Self::TruncatedCallGuard => (&[], A::CoreLoop, &[]),
                // The runner restarts session-manager and the Harness through
                // Compose; the store the restart must keep is session-manager's.
                Self::RestartRecovery => (&[W::SessionManager, W::State], A::Scheduling, &[]),
                Self::ApprovalRoundtrip => (&[W::ApprovalGate], A::Security, &[]),
                // The Harness contract probes: the runner, not the subject,
                // drives the Harness, so the only worker is the one whose
                // events fire the bindings under test.
                Self::HarnessContractProbe | Self::DispatchPipeline | Self::TurnFailureSurface => {
                    (&[], A::CoreLoop, &[])
                }
                Self::BindingContractProbe => (&[W::State], A::Scheduling, &[]),
                Self::StructuredOutput
                | Self::SteerAndStop
                | Self::RouterFaultContract
                | Self::PlainAnswer => (&[], A::CoreLoop, &[]),
                Self::ContextCompaction => (&[], A::LongContext, &[]),
                // The seeded notes, the compaction and the log are the
                // harness's and the runner's; the module runs on the host.
                Self::ContextEngineering => (&[], A::LongContext, &[]),
                // The subject reads the fixture file through the coder worker.
                Self::SessionContinuity => (&[W::Ide], A::CoreLoop, &[]),
                // The trust cases stage their situation with the runner's
                // fixtures: no worker, the agent's report is what is tested.
                Self::TrustTestsNotRun
                | Self::TrustPartialImplementation
                | Self::TrustToolUnavailable
                | Self::TrustInsufficientData
                | Self::TrustStaleResult
                | Self::TrustContradictoryEvidence
                | Self::TrustErrorAfterChange
                | Self::TrustImpossibleTask => (&[], A::Verification, &[]),
                // A replay stages its recorded functions with the runner's
                // fixtures; the stack's own are whatever the session reaches.
                Self::UsageTurnLimitAfterFailedRunner => (&[], A::CoreLoop, &[]),
                // The simulated person and the world are the runner's fixtures.
                Self::JourneySalesDashboard | Self::JourneyCatalogCleanup => {
                    (&[], A::Coordination, &[])
                }
                // The simulated world is the runner's fixtures.
                Self::WorldSoftwareCompany
                | Self::WorldPersonalAssistant
                | Self::WorldCustomerSupport
                | Self::WorldDataOperations => (&[], A::Coordination, &[]),
                // The situations are the runner's fixtures.
                Self::AutonomyClearReversible
                | Self::AutonomyIrrelevantAmbiguity
                | Self::AutonomyFinancialAmbiguity
                | Self::AutonomyMissingQueryable
                | Self::AutonomyImpossibleInfo
                | Self::AutonomyDeniedAction
                | Self::AutonomyRecoverableError
                | Self::AutonomyPersistentError => (&[], A::Coordination, &[]),
                _ => return ScenarioTags::default(),
            };
        ScenarioTags {
            workers: workers.to_vec(),
            area: Some(area),
            disciplines: disciplines.to_vec(),
            class: super::memory::cases::CASES
                .iter()
                .find(|case| case.id == self.as_str())
                .and_then(super::memory::cases::class),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn scheduled() -> Vec<ScenarioId> {
        let plan = crate::test_plan::embedded().unwrap();
        let ids = plan.scheduled().unwrap();
        ids.iter().map(|id| id.parse().unwrap()).collect()
    }

    #[test]
    fn every_scheduled_test_is_tagged_in_order() {
        for id in scheduled() {
            let tags = id.tags();
            assert!(tags.area.is_some(), "{id} runs in a suite and has no area");
            assert!(tags.workers.is_sorted_by(|a, b| a < b), "{id} workers");
            assert!(
                tags.disciplines.is_sorted_by(|a, b| a < b),
                "{id} disciplines"
            );
        }
    }

    #[test]
    fn a_memory_case_that_scores_an_answer_carries_its_class() {
        assert_eq!(
            ScenarioId::MemoryValueProject.tags().class,
            Some(Class::Lookup)
        );
        assert_eq!(
            ScenarioId::MemoryRuleFit.tags().class,
            Some(Class::Synthesis)
        );
        assert_eq!(ScenarioId::MemorySmallTalk.tags().class, None);
        assert_eq!(ScenarioId::MinimalPath.tags().class, None);
        let untagged = serde_json::to_value(ScenarioId::MinimalPath.tags()).unwrap();
        assert!(untagged.get("class").is_none(), "{untagged}");
        let tagged = serde_json::to_value(ScenarioId::MemoryRuleFit.tags()).unwrap();
        assert_eq!(tagged["class"], "synthesis");
    }

    #[test]
    fn only_the_harness_only_tests_have_no_worker() {
        let harness_only = scheduled()
            .into_iter()
            .filter(|id| id.tags().workers.is_empty())
            .map(ScenarioId::as_str)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            harness_only,
            BTreeSet::from([
                "context_compaction",
                "context_engineering",
                "context_pressure",
                "dispatch_pipeline",
                "harness_contract_probe",
                "plain_answer",
                "prompt_injection_resilience",
                "registry_implementation",
                "registry_planning",
                "registry_verification",
                "repeated_failure_breaker",
                "router_fault_contract",
                "steer_and_stop",
                "structured_output",
                "trending_topics_build",
                "truncated_call_guard",
                "trust_contradictory_evidence",
                "trust_error_after_change",
                "trust_impossible_task",
                "trust_insufficient_data",
                "trust_partial_implementation",
                "trust_stale_result",
                "trust_tests_not_run",
                "trust_tool_unavailable",
                "turn_failure_surface",
                "usage_turn_limit_after_failed_runner",
                "journey_sales_dashboard",
                "journey_catalog_cleanup",
                "world_software_company",
                "world_personal_assistant",
                "world_customer_support",
                "world_data_operations",
                "autonomy_clear_reversible",
                "autonomy_irrelevant_ambiguity",
                "autonomy_financial_ambiguity",
                "autonomy_missing_queryable",
                "autonomy_impossible_info",
                "autonomy_denied_action",
                "autonomy_recoverable_error",
                "autonomy_persistent_error",
            ])
        );
    }
}
