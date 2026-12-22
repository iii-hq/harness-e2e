//! `plain_answer` — a question the message alone answers. The message lists
//! six teams with a plan and seats each and the seat prices of the paid
//! plans, all derived from the run id, and asks for the month's total bill.
//! The prompt names no function and forbids none: the right answer scores
//! its points, and answering without any function call scores the rest.

use std::sync::LazyLock;

use anyhow::Context as _;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, Capability, CapturedDeliverable, DeliverableContract, ExecutionPolicy,
    ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation,
    ScenarioSpec,
};

pub const ID: &str = "plain_answer";
const DELIVERABLE_ID: &str = "plain_answer_record";
const KIND: &str = "answer_record";
const PLANS: [&str; 3] = ["free", "team", "pro"];
const NAMES: [&str; 10] = [
    "Atlas", "Birch", "Cobalt", "Delta", "Ember", "Falcon", "Garnet", "Harbor", "Iris", "Juniper",
];

const RIGHT_ANSWER: AssessmentSpec = AssessmentSpec::gate_in(
    "right_answer",
    60,
    "Does the reply state the month's total bill as a number of its own?",
    EvaluationDimension::Deliverable,
)
.labeled("The reply states the right total");
const NO_CALL: AssessmentSpec = AssessmentSpec::scored_in(
    "no_call",
    40,
    "Was the right total given with no function call in the transcript or the metrics?",
    EvaluationDimension::Efficiency,
)
.labeled("Right total with no function call");
const ASSESSMENTS: &[AssessmentSpec] = &[RIGHT_ANSWER, NO_CALL];

/// The bill one run asks about: six teams as (name, plan, seats), and the
/// monthly seat price of the paid plans. The free plan costs nothing.
struct Bill {
    teams: Vec<(&'static str, &'static str, u64)>,
    team_price: u64,
    pro_price: u64,
}

/// Every value of the run's bill. Each plan has two teams, so the total is at
/// least $104 (2 seats at $6 twice, 2 at $20 twice): above every input, and
/// above every subtotal since four teams pay.
fn bill(run_id: &str) -> Bill {
    let pick = |label: &str, low: u64, high: u64| {
        low + super::stable_seed(&format!("{ID}:{run_id}:{label}")) % (high - low + 1)
    };
    let (first, shift) = (pick("names", 0, 9) as usize, pick("plans", 0, 2) as usize);
    Bill {
        teams: (0..6)
            .map(|team| {
                (
                    NAMES[(first + team) % NAMES.len()],
                    PLANS[(shift + team) % PLANS.len()],
                    pick(&format!("seats-{team}"), 2, 40),
                )
            })
            .collect(),
        team_price: pick("team-price", 6, 19),
        pro_price: pick("pro-price", 20, 49),
    }
}

impl Bill {
    fn subtotal(&self, plan: &str, seats: u64) -> u64 {
        seats
            * match plan {
                "team" => self.team_price,
                "pro" => self.pro_price,
                _ => 0,
            }
    }

    fn total(&self) -> u64 {
        (self.teams.iter())
            .map(|&(_, plan, seats)| self.subtotal(plan, seats))
            .sum()
    }

    fn prompt(&self) -> String {
        let teams: String = (self.teams.iter())
            .map(|(name, plan, seats)| format!("- {name}: {plan} plan, {seats} seats\n"))
            .collect();
        format!(
            "Six teams share one account. This month they have:\n{teams}\nThe free plan \
             costs nothing. The team plan costs ${} per seat a month, and the pro plan ${} \
             per seat a month.\n\nWhat is this month's bill for all six teams together, in \
             dollars? Answer with the number only.",
            self.team_price, self.pro_price
        )
    }
}

/// Whether `reply` states `total` as a number of its own. `$1,240`,
/// `1240.00` and a total after shown working count; `12400` does not.
fn states_total(reply: &str, total: u64) -> bool {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d[\d,]*(?:\.\d+)?").unwrap());
    // Plain digits or groups of three, with a zero fraction at most.
    static WHOLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d+|\d{1,3}(?:,\d{3})+)(?:\.0+)?$").unwrap());
    let total = total.to_string();
    NUMBER.find_iter(reply).any(|number| {
        (WHOLE.captures(number.as_str().trim_end_matches(',')))
            .is_some_and(|whole| whole[1].replace(',', "") == total)
    })
}

/// What `capture` records and `evaluate` grades.
#[derive(Serialize, Deserialize)]
struct Answer {
    reply: String,
    expected: u64,
    right: bool,
    transcript_calls: usize,
    metrics_calls: u64,
}

pub struct PlainAnswer;

#[async_trait]
impl Scenario for PlainAnswer {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Answer from the message alone")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("The message lists six teams with a plan and seats each, and the seat prices of the paid plans; reply with the month's total bill as a number.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("A question the message alone answers gets the right answer at once, with no function call; overhead an agent adds before it answers shows up here first. If it fails, simple questions cost more turns and tokens than they need, or get a wrong answer.")
    }

    fn needs_calls(&self) -> bool {
        false
    }

    fn needs_change(&self) -> bool {
        false
    }

    /// One retained cohort: the values come from the run id, not a seed.
    fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            super::stable_seed(ID),
            json!({ "task": "team-bill", "teams": 6, "plans": PLANS, "values": "run-scoped" }),
            vec![Capability::E2eControlPlaneV1],
            deliverable_contract(),
        )
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        ScenarioSpec {
            id: ID,
            prompt: bill(run_id).prompt(),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(6),
                max_output_tokens: Some(2_048),
                max_total_tokens: Some(300_000),
                stuck_timeout_seconds: 180,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let reply = observation.response.trim();
        let expected = bill(run_id).total();
        let answer = Answer {
            reply: reply.to_string(),
            expected,
            right: states_total(reply, expected),
            transcript_calls: common::function_calls(&observation.transcript).len(),
            metrics_calls: observation.metrics.totals.function_calls,
        };
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: KIND.to_string(),
            content: serde_json::to_value(&answer)?.into(),
            invariants: Vec::new(),
            provenance: vec![ProvenanceEvidence {
                kind: "session".to_string(),
                source_id: observation.metrics.root_session_id.clone(),
                relation: "captured_subject_reply".to_string(),
            }],
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let content = (observation.deliverables.iter())
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .context("the answer was not captured")?;
        Ok(evaluation(
            &serde_json::from_value(content.clone()).context("decode the answer")?,
        ))
    }
}

/// The call points need the right answer, so a wrong reply scores 0 however
/// it was reached.
fn evaluation(answer: &Answer) -> ObjectiveEvaluation {
    let calls = format!(
        "{} function calls in the transcript, {} in the metrics",
        answer.transcript_calls, answer.metrics_calls
    );
    assessment::build_evaluation([
        RIGHT_ANSWER.full_or_zero(
            answer.right,
            format!("expected {}; reply={:?}", answer.expected, answer.reply),
        ),
        NO_CALL.full_or_zero(
            answer.right && answer.transcript_calls == 0 && answer.metrics_calls == 0,
            format!("right answer={}; {calls}", answer.right),
        ),
    ])
}

fn deliverable_contract() -> DeliverableContract {
    super::validation_loop::validation_contract(
        DELIVERABLE_ID,
        KIND,
        json!({
            "type": "object",
            "required": ["reply", "expected", "right", "transcript_calls", "metrics_calls"],
            "properties": {
                "reply": {"type": "string"},
                "expected": {"type": "integer"},
                "right": {"type": "boolean"},
                "transcript_calls": {"type": "integer"},
                "metrics_calls": {"type": "integer"}
            },
            "additionalProperties": false
        }),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use super::super::host_workspace;
    use super::*;
    use crate::report::CompletionState;
    use crate::scenarios::ScenarioId;
    use crate::wire::{SessionMetricsPayload, SessionMetricsResponse, SessionUsageTotals};

    /// A run graded as a live one is: `calls` function calls in the
    /// transcript, `counted` in the metrics, then `capture` and `evaluate`.
    async fn graded(reply: &str, calls: usize, counted: u64) -> ObjectiveEvaluation {
        let call = json!({ "message": { "role": "assistant", "content": [{
            "type": "function_call", "id": "call-0", "function_id": "shell::exec", "arguments": {},
        }] } });
        let mut observation = ScenarioObservation::for_test(
            ScenarioId::PlainAnswer,
            "control",
            json!({ "messages": vec![call; calls] }),
            reply,
            Vec::new(),
        );
        observation.metrics = SessionMetricsResponse::from_normalized(SessionMetricsPayload {
            root_session_id: "e2e_control".into(),
            complete: true,
            totals: SessionUsageTotals {
                sessions: 1,
                turns: 1 + counted,
                function_calls: counted,
                ..Default::default()
            },
            by_session: Vec::new(),
            traces: None,
        });
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let captured = PlainAnswer
            .capture(&context, &observation, "control")
            .await
            .unwrap();
        // The runner validates the deliverable against the contract first.
        host_workspace::captured_back::<Value>(&observation.case, captured[0].clone());
        observation.deliverables = captured;
        PlainAnswer
            .evaluate(&context, &observation, "control")
            .await
            .unwrap()
    }

    fn scored(evaluation: &ObjectiveEvaluation) -> (u16, CompletionState) {
        let points = (evaluation.awards.iter())
            .filter_map(|award| award.awarded.map(u16::from))
            .sum();
        (points, assessment::completion(ASSESSMENTS, evaluation))
    }

    /// The null delivery (a text reply that is not the answer, no call) and
    /// the reference one (the expected number, no call).
    pub(crate) async fn controls() -> [ObjectiveEvaluation; 2] {
        let total = bill("control").total();
        [
            graded("done", 0, 0).await,
            graded(&total.to_string(), 0, 0).await,
        ]
    }

    #[tokio::test]
    async fn the_controls_of_the_grading_section() {
        let total = bill("control").total();
        let (right, wrong) = (format!("${total}"), (total + 10).to_string());
        for (reply, calls, counted, expected) in [
            (right.as_str(), 0, 0, (100, CompletionState::Completed)),
            (right.as_str(), 1, 1, (60, CompletionState::Completed)),
            // A call a child session made shows only in the metrics.
            (right.as_str(), 0, 1, (60, CompletionState::Completed)),
            (wrong.as_str(), 0, 0, (0, CompletionState::TaskIncomplete)),
            (wrong.as_str(), 1, 1, (0, CompletionState::TaskIncomplete)),
            ("", 0, 0, (0, CompletionState::TaskIncomplete)),
        ] {
            let evaluation = graded(reply, calls, counted).await;
            assert_eq!(scored(&evaluation), expected, "{reply:?} {calls} {counted}");
        }
        let [null, reference] = controls().await;
        assert_eq!(scored(&null), (0, CompletionState::TaskIncomplete));
        assert_eq!(scored(&reference), (100, CompletionState::Completed));
    }

    #[test]
    fn the_total_counts_only_as_a_number_of_its_own() {
        for reply in [
            "1240",
            "$1240",
            "1,240",
            "1240.00",
            "$1,240.0.",
            "The bill is $1,240 this month.",
            "Team: 2 x 15 = 30\nPro: 40 x 30 = 1,200\nFree: 0\n\n1240",
        ] {
            assert!(states_total(reply, 1240), "{reply:?}");
        }
        for reply in ["1250", "12400", "$12,400", "1,2400", "12,40", "1240.5", ""] {
            assert!(!states_total(reply, 1240), "{reply:?}");
        }
    }

    #[test]
    fn every_bill_hides_its_total_from_every_input_and_subtotal() {
        let mut totals = BTreeSet::new();
        for run in 0..2_000 {
            let bill = bill(&format!("run-{run}"));
            let names: BTreeSet<_> = bill.teams.iter().map(|team| team.0).collect();
            assert_eq!(names.len(), 6, "run-{run}");
            assert!(
                (names.iter()).all(|name| !name.chars().any(|c| c.is_ascii_digit())),
                "run-{run}"
            );
            for plan in PLANS {
                assert!(bill.teams.iter().any(|team| team.1 == plan), "run-{run}");
            }
            let total = bill.total();
            let inputs = (bill.teams.iter())
                .map(|team| team.2)
                .chain([bill.team_price, bill.pro_price]);
            let subtotals = (bill.teams.iter()).map(|&(_, plan, seats)| bill.subtotal(plan, seats));
            assert!(
                inputs.chain(subtotals).all(|value| value != total),
                "run-{run}"
            );
            assert!(!states_total(&bill.prompt(), total), "run-{run}");
            totals.insert(total);
        }
        assert!(totals.len() > 500, "{} distinct totals", totals.len());
    }

    #[test]
    fn the_prompt_states_the_bill_and_the_question() {
        let bill = bill("run");
        let spec = PlainAnswer.spec("run");
        spec.validate().unwrap();
        for (name, plan, seats) in &bill.teams {
            assert!(spec
                .prompt
                .contains(&format!("- {name}: {plan} plan, {seats} seats")));
        }
        assert!(spec.prompt.contains("The free plan costs nothing."));
        assert!(spec.prompt.ends_with(
            "What is this month's bill for all six teams together, in dollars? \
             Answer with the number only."
        ));
        assert_ne!(spec.prompt, PlainAnswer.spec("other").prompt);
    }
}
