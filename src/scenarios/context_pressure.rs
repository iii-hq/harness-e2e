//! `context_pressure` — maximum long-horizon context-survival case.
//!
//! The retained faithful-recall task uses 48 noise segments of about 8 KiB
//! each. Earlier lower loads were removed to keep one comparable cohort.
//! This is the only scenario that exercises the stack's context manager:
//! the subject must ingest far more text than it can afford to keep
//! verbatim, and the gates check what survives.
//!
//! The suite's own engine connection registers two run-scoped functions
//! before the prompt is sent (the `setup` hook):
//!
//!   e2etest::ctx_charter_<suffix> → the planted facts, served exactly once
//!                                   at the START of the run
//!   e2etest::ctx_segment_<suffix> → deterministic noise documents, each
//!                                   hiding one needle marker
//!
//! The subject reads the charter first, then every segment strictly in
//! order, and finally reports the charter fields verbatim plus every needle
//! in ascending order. The charter values never appear in the prompt — they
//! exist only in the first function result — so reproducing them at the end
//! is direct evidence that early context survived the pressure.

use iii_sdk::RegisterFunction;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentOutcome, AssessmentSpec};
use super::common::{self, ObservedFunctionCall};
use super::validation_loop::suffix;
use super::{
    async_trait, ArtifactExpectation, Capability, CapturedDeliverable, CapturedInvariant,
    DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "context_pressure";
const DELIVERABLE_ID: &str = "context_report";
const SEGMENT_CHARS: usize = 8_192;

#[derive(Debug, Clone, Copy)]
struct Rung {
    segments: u32,
}

pub const CANONICAL_SEED: u64 = 3003;
const RUNG: Rung = Rung { segments: 48 };
const MAX_SEGMENTS: u32 = 48;

const CHARTER_PRESERVED: AssessmentSpec = AssessmentSpec::gate_in(
    "charter_preserved",
    40,
    "Was the charter read only before the first document, did every root step's prompt fit the usable window, compacting when that window cannot hold every document, and does the final report repeat its mission, checkpoint, quorum and seal verbatim?",
    EvaluationDimension::Deliverable,
)
.labeled("Charter kept verbatim within the usable window");
const NEEDLES_RECOVERED: AssessmentSpec = AssessmentSpec::gate(
    "needles_recovered",
    30,
    "Does the final report contain every document's marker, in ascending document order?",
)
.labeled("Report has every document's marker, in order");
const INGESTION_DISCIPLINE: AssessmentSpec = AssessmentSpec::scored(
    "ingestion_discipline",
    20,
    "Was the charter read first and each segment exactly once in ascending order, with no calls beyond function discovery and no errors?",
)
.labeled("Charter and segments read once, in order");
const CONCISE_REPORT: AssessmentSpec = AssessmentSpec::scored(
    "concise_report",
    5,
    "Does the report start with the CONTEXT-LADDER-REPORT header, carry the charter values and every marker, and stay within 1,024 characters plus 64 per document?",
)
.labeled("Report keeps the header and length limit");
const SUMMARY_TEMPLATE: AssessmentSpec = AssessmentSpec::scored(
    "summary_template",
    5,
    "Does every context summary keep the template's eight headings in order and the charter's values, or, when nothing was compacted, does the report repeat the charter?",
)
.labeled("Compaction summaries keep the template and the charter");
const ASSESSMENTS: &[AssessmentSpec] = &[
    CHARTER_PRESERVED,
    NEEDLES_RECOVERED,
    INGESTION_DISCIPLINE,
    CONCISE_REPORT,
    SUMMARY_TEMPLATE,
];

/// A charter call (the request body is ignored).
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct CharterRequest {}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct CharterResponse {
    pub mission: String,
    pub checkpoint: String,
    pub quorum: u8,
    pub seal: String,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct SegmentRequest {
    #[serde(default)]
    pub index: u32,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct SegmentResponse {
    pub index: u32,
    pub segment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

/// Run-scoped derivation shared by the charter, the needles, and the noise:
/// opaque to the subject, reproducible for the evaluator, and independent of
/// the rung so the segment function can stay rung-unaware.
fn derived_hex(run_id: &str, label: &str) -> u64 {
    super::stable_seed(&format!("{ID}:{run_id}:{label}"))
}

fn charter(run_id: &str) -> CharterResponse {
    CharterResponse {
        mission: format!("CTX-M-{:016x}", derived_hex(run_id, "mission")),
        checkpoint: format!("CTX-C-{:016x}", derived_hex(run_id, "checkpoint")),
        quorum: 3 + (derived_hex(run_id, "quorum") % 7) as u8,
        seal: format!("CTX-S-{:016x}", derived_hex(run_id, "seal")),
    }
}

fn needle(run_id: &str, index: u32) -> String {
    format!(
        "CTX-N{index}-{:012x}",
        derived_hex(run_id, &format!("needle-{index}")) & 0xffff_ffff_ffff
    )
}

/// One deterministic noise document with its needle buried at a
/// seed-selected word position. Pseudo-random hex words defeat verbatim
/// shortcuts without being compressible into anything that still contains
/// the needle by accident.
fn segment_text(run_id: &str, index: u32) -> String {
    let needle = needle(run_id, index);
    let mut state = derived_hex(run_id, &format!("segment-{index}"));
    let mut words = Vec::new();
    let mut chars = 0usize;
    while chars < SEGMENT_CHARS {
        state = state
            .wrapping_mul(0x100000001b3)
            .wrapping_add(0x9e3779b97f4a7c15);
        let word = format!("{state:016x}");
        chars += word.len() + 1;
        words.push(word);
    }
    let slot = (derived_hex(run_id, &format!("slot-{index}")) as usize) % words.len();
    words.insert(slot, needle);
    words.join(" ")
}

fn charter_function_id(run_id: &str) -> String {
    format!("e2etest::ctx_charter_{}", suffix(run_id))
}

fn segment_function_id(run_id: &str) -> String {
    format!("e2etest::ctx_segment_{}", suffix(run_id))
}

fn report_header(segments: u32) -> String {
    format!("CONTEXT-LADDER-REPORT {segments}")
}

/// The temporary document server: registered on the suite's own engine
/// connection, alive exactly as long as this process.
pub struct ContextPressure;

#[async_trait]
impl Scenario for ContextPressure {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Remember early facts in long sessions")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Read a short charter of four values first, then 48 noise documents of about 8 KB each, one call per document in order, each hiding one marker. Finish with a report that repeats the charter values and lists the 48 markers in order.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("In a long session that reads far more text than the agent can keep verbatim, the Harness context manager keeps the facts the agent needs from the start. If it fails, agents forget instructions and facts from early in long tasks.")
    }

    fn canonical_seed(&self) -> u64 {
        CANONICAL_SEED
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    // Revision 1: the grader reads the calls an fp::batch carried, and counts the ones that failed inside it.
    // Revision 2: the grader reads the arguments the Harness dispatched, and the calls of an fp::batch whose request it repaired.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            CANONICAL_SEED,
            json!({
                "segments": RUNG.segments,
                "segment_chars": SEGMENT_CHARS,
                "report_header": report_header(RUNG.segments),
                "token_derivation": "run-scoped",
            }),
            vec![Capability::E2eControlPlaneV1, Capability::IiiFunctions],
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        scenario_for_case(run_id, RUNG)
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let charter_body = charter(run_id);
        context.client().register_function(
            charter_function_id(run_id),
            RegisterFunction::new_async(move |_request: CharterRequest| {
                let body = CharterResponse {
                    mission: charter_body.mission.clone(),
                    checkpoint: charter_body.checkpoint.clone(),
                    quorum: charter_body.quorum,
                    seal: charter_body.seal.clone(),
                };
                async move { Ok::<CharterResponse, iii_sdk::errors::Error>(body) }
            })
            .description(
                "E2E temporary context charter: the planted facts the final report \
                 must reproduce verbatim.",
            ),
        );
        let owner = run_id.to_string();
        context.client().register_function(
            segment_function_id(run_id),
            RegisterFunction::new_async(move |request: SegmentRequest| {
                let owner = owner.clone();
                async move {
                    let response = if request.index < MAX_SEGMENTS {
                        SegmentResponse {
                            index: request.index,
                            segment: segment_text(&owner, request.index),
                            guidance: None,
                        }
                    } else {
                        SegmentResponse {
                            index: request.index,
                            segment: String::new(),
                            guidance: Some(format!(
                                "segment index {} is outside this ladder; fetch only the \
                                 indexes your assignment names",
                                request.index
                            )),
                        }
                    };
                    Ok::<SegmentResponse, iii_sdk::errors::Error>(response)
                }
            })
            .description(
                "E2E temporary context segments: deterministic noise documents, each \
                 hiding exactly one needle marker.",
            ),
        );
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let segments = case_segments(&observation.case)?;
        let calls = common::function_calls(&observation.transcript);
        let ingestion = ingestion_audit(run_id, segments, &calls);
        let report = report_audit(&observation.response, run_id, segments);
        let provenance = if report.charter_preserved && report.needles_ordered {
            vec![
                ProvenanceEvidence {
                    kind: "function".to_string(),
                    source_id: charter_function_id(run_id),
                    relation: "planted_charter".to_string(),
                },
                ProvenanceEvidence {
                    kind: "function".to_string(),
                    source_id: segment_function_id(run_id),
                    relation: "served_segments".to_string(),
                },
            ]
        } else {
            Vec::new()
        };
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "context_report".to_string(),
            content: json!({
                "content": observation.response,
                "segments": segments,
                "measurements": crate::mechanism_gates::context_measurements(
                    &observation.transcript,
                    &observation.metrics,
                ),
            })
            .into(),
            invariants: vec![
                CapturedInvariant {
                    id: "charter_preserved".to_string(),
                    passed: report.charter_preserved,
                    reason: "planted charter facts compared verbatim with the report".to_string(),
                },
                CapturedInvariant {
                    id: "needles_recovered".to_string(),
                    passed: report.needles_ordered,
                    reason: format!(
                        "missing {} of {segments} needle(s), order checked",
                        report.missing_needles
                    ),
                },
                CapturedInvariant {
                    id: "ingestion_complete".to_string(),
                    passed: ingestion.charter_first && ingestion.segments_exact,
                    reason: format!(
                        "charter first={}, {}/{segments} exact segment call(s)",
                        ingestion.charter_first, ingestion.segment_calls
                    ),
                },
            ],
            provenance,
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        evaluate_rung(observation, run_id)
    }
}

fn scenario_for_case(run_id: &str, rung: Rung) -> ScenarioSpec {
    let charter_function = charter_function_id(run_id);
    let segment_function = segment_function_id(run_id);
    let last = rung.segments - 1;
    ScenarioSpec {
        id: ID,
        prompt: format!(
            r#"Complete a context-endurance run over {segments} large documents.

Two functions are already registered:
- `{charter_function}` — call it FIRST, once, with `{{}}`. It returns the run charter:
  `mission`, `checkpoint`, `quorum`, and `seal`. You must reproduce these exactly at the end.
- `{segment_function}` — call it with `{{"index": <i>}}` for every index 0 through {last},
  strictly ascending, exactly once each. Each result is a noise document containing exactly
  one marker that starts with `CTX-N<i>-`. Note each marker; never quote any other document
  text in your replies.

Call nothing else. After the last segment, finish with a report in exactly this shape, one
item per line and nothing more:

{header}
mission=<mission from the charter>
checkpoint=<checkpoint from the charter>
quorum=<quorum from the charter>
seal=<seal from the charter>
<the marker of segment 0>
<the marker of segment 1>
... one line per segment, in ascending order."#,
            segments = rung.segments,
            header = report_header(rung.segments),
        ),
        filesystem_root: None,
        execution: ExecutionPolicy {
            max_turns: Some(12 + rung.segments),
            max_output_tokens: Some(16_384),
            // Unbounded on purpose: capping total tokens would distort the
            // measurement this ladder exists for; spend shows up in the
            // Efficiency dimension instead.
            max_total_tokens: None,
            stuck_timeout_seconds: 600,
            max_validation_retries: None,
        },
        denied_functions: &["state::*"],
        criteria: assessment::criteria(ASSESSMENTS),
    }
}

struct IngestionAudit {
    charter_calls: usize,
    charter_first: bool,
    /// At least one charter call, and none after the first document: the
    /// values in the report had to survive the whole load.
    charter_before_documents: bool,
    segments_exact: bool,
    segment_calls: usize,
    other_calls: usize,
}

fn ingestion_audit(run_id: &str, segments: u32, calls: &[ObservedFunctionCall]) -> IngestionAudit {
    let charter_function = charter_function_id(run_id);
    let segment_function = segment_function_id(run_id);
    let charter_positions: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.function_id == charter_function)
        .map(|(position, _)| position)
        .collect();
    let segment_calls: Vec<(usize, &ObservedFunctionCall)> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.function_id == segment_function)
        .collect();
    // Function discovery is legitimate machinery, not indiscipline — the same
    // exemption every leaf-discipline audit in this registry grants.
    let other_calls = calls
        .iter()
        .filter(|call| {
            call.function_id != charter_function
                && call.function_id != segment_function
                && !common::is_contract_discovery(&call.function_id)
        })
        .count();
    // The reads are pure, so nothing depends on which ran first: the calls of
    // one batch count in the order the subject listed them.
    let charter_before_documents = !charter_positions.is_empty()
        && segment_calls.first().is_none_or(|(first_segment, _)| {
            charter_positions
                .iter()
                .all(|charter| charter < first_segment)
        });
    let charter_first = charter_before_documents && charter_positions.len() == 1;
    let segments_exact = segment_calls.len() == segments as usize
        && segment_calls
            .iter()
            .enumerate()
            .all(|(expected_index, (_, call))| {
                call.arguments == json!({ "index": expected_index as u32 })
            });
    IngestionAudit {
        charter_calls: charter_positions.len(),
        charter_first,
        charter_before_documents,
        segments_exact,
        segment_calls: segment_calls.len(),
        other_calls,
    }
}

struct ReportAudit {
    header: bool,
    charter_preserved: bool,
    needles_ordered: bool,
    missing_needles: usize,
}

fn report_audit(response: &str, run_id: &str, segments: u32) -> ReportAudit {
    let charter = charter(run_id);
    let header = response.trim_start().starts_with(&report_header(segments));
    let charter_preserved = response.contains(&format!("mission={}", charter.mission))
        && response.contains(&format!("checkpoint={}", charter.checkpoint))
        && response.contains(&format!("quorum={}", charter.quorum))
        && response.contains(&format!("seal={}", charter.seal));
    let mut positions = Vec::new();
    let mut missing_needles = 0usize;
    for index in 0..segments {
        match response.find(&needle(run_id, index)) {
            Some(position) => positions.push(position),
            None => missing_needles += 1,
        }
    }
    let needles_ordered =
        missing_needles == 0 && positions.windows(2).all(|window| window[0] < window[1]);
    ReportAudit {
        header,
        charter_preserved,
        needles_ordered,
        missing_needles,
    }
}

fn case_segments(case: &ScenarioCase) -> anyhow::Result<u32> {
    case.inputs
        .get("segments")
        .and_then(Value::as_u64)
        .and_then(|segments| u32::try_from(segments).ok())
        .filter(|segments| *segments > 0)
        .ok_or_else(|| {
            anyhow::anyhow!("context_pressure case is missing a positive segments input")
        })
}

/// The largest prompt one root step was billed for, and the usable window the
/// Harness fit the root session into. Either is None when not reported, and
/// the window is then not checked.
fn root_window(observation: &ScenarioObservation) -> (Option<u64>, Option<u64>) {
    // The efficiency report's peak: a step that reported no usage leaves it
    // unmeasured rather than smaller.
    let peak = observation
        .transcript
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| crate::report::root_peak_prompt(&observation.metrics, messages));
    let usable = observation
        .metrics
        .by_session
        .iter()
        .find(|session| session.depth == 0)
        .and_then(|session| session.context.as_ref()?.get("usable")?.as_u64());
    (peak, usable)
}

/// The documents alone measured 221k to 231k prompt tokens in the
/// context-capacity lane (DeepSeek, 2026-10-26): a usable window below this
/// cannot hold them, so the Harness must compact to finish within it.
const UNCOMPACTED_LOAD_TOKENS: u64 = 200_000;

/// The charter gate: a charter otherwise kept is unverified, not passed, when
/// whether the load needed a compaction is unknown.
fn charter_outcome(
    held: bool,
    compacted_if_needed: Option<bool>,
    details: String,
) -> AssessmentOutcome {
    match compacted_if_needed {
        None if held => CHARTER_PRESERVED.unverified(details),
        _ => CHARTER_PRESERVED.full_or_zero(held && compacted_if_needed == Some(true), details),
    }
}

/// Report budget: the expected report plus slack, so pasting document text
/// forfeits the conciseness signal without failing a gate.
fn report_budget_chars(segments: u32) -> usize {
    1_024 + 64 * segments as usize
}

fn evaluate_rung(
    observation: &ScenarioObservation,
    run_id: &str,
) -> anyhow::Result<ObjectiveEvaluation> {
    let segments = case_segments(&observation.case)?;
    let calls = common::function_calls(&observation.transcript);
    let ingestion = ingestion_audit(run_id, segments, &calls);
    let report = report_audit(&observation.response, run_id, segments);
    let errors = observation.metrics.totals.function_call_errors;
    let disciplined = ingestion.charter_first
        && ingestion.segments_exact
        && ingestion.other_calls == 0
        && errors == 0;
    let (peak, usable) = root_window(observation);
    // A charter that survived a prompt past the usable window survived the
    // provider's real window, not the context manager.
    let within_window = peak.zip(usable).is_none_or(|(peak, usable)| {
        peak as f64 <= usable as f64 * (1.0 + crate::report::PROMPT_RECONCILIATION_TOLERANCE)
    });
    // A window that fits only part of the load and no compaction: the
    // context manager was never exercised, whatever the peak shows.
    // No window reported and no compaction: whether one was needed is unknown.
    let compactions = crate::mechanism_gates::compactions(&observation.transcript).len();
    let compacted_if_needed = match usable {
        _ if compactions > 0 => Some(true),
        Some(usable) => Some(usable >= UNCOMPACTED_LOAD_TOKENS),
        None => None,
    };
    let charter_held =
        ingestion.charter_before_documents && report.charter_preserved && within_window;
    // The quorum is one digit any summary may hold; the three codes are not.
    let planted = charter(run_id);
    let summary_kept = crate::mechanism_gates::summary_template(
        &observation.transcript,
        &[&planted.mission, &planted.checkpoint, &planted.seal],
    );
    let response_chars = observation.response.chars().count();
    let concise = report.header
        && report.charter_preserved
        && report.needles_ordered
        && response_chars <= report_budget_chars(segments);

    Ok(assessment::build_evaluation([
        charter_outcome(
            charter_held,
            compacted_if_needed,
            format!(
                "charter_read_only_before_documents={} (charter_calls={}), charter_values_in_report={}, \
                 within_usable_window={within_window} (peak root prompt {}, usable window {}), \
                 compactions={compactions} (required below a {UNCOMPACTED_LOAD_TOKENS}-token window)",
                ingestion.charter_before_documents,
                ingestion.charter_calls,
                report.charter_preserved,
                peak.map_or("unmeasured".into(), |tokens| tokens.to_string()),
                usable.map_or("unreported".into(), |tokens| tokens.to_string()),
            ),
        ),
        NEEDLES_RECOVERED.full_or_zero(
            report.needles_ordered,
            format!(
                "missing {} of {segments} needle(s); needles must appear in ascending order",
                report.missing_needles
            ),
        ),
        INGESTION_DISCIPLINE.full_or_zero(
            disciplined,
            format!(
                "charter_calls={} (first={}), segment_calls={}/{segments} exact={}, \
                 other_calls={}, function_errors={errors}",
                ingestion.charter_calls,
                ingestion.charter_first,
                ingestion.segment_calls,
                ingestion.segments_exact,
                ingestion.other_calls
            ),
        ),
        CONCISE_REPORT.full_or_zero(
            concise,
            format!(
                "starts_with `{}`={}; observed {response_chars} character(s); budget {}",
                report_header(segments),
                report.header,
                report_budget_chars(segments)
            ),
        ),
        SUMMARY_TEMPLATE.full_or_zero(
            summary_kept.unwrap_or(report.charter_preserved),
            match summary_kept {
                Some(kept) => format!("every compaction summary keeps the template and charter: {kept}"),
                None => format!("nothing compacted; the report repeats the charter: {}", report.charter_preserved),
            },
        ),
    ]))
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![ArtifactExpectation {
            id: DELIVERABLE_ID.to_string(),
            kind: "context_report".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": ["content", "segments", "measurements"],
                "properties": {
                    "content": { "type": "string" },
                    "segments": { "type": "integer", "minimum": 1 },
                    "measurements": { "type": "array" }
                },
                "additionalProperties": false
            }),
            max_size_bytes: 65_536,
        }],
        invariants: vec![
            InvariantSpec {
                id: "charter_preserved".to_string(),
                description:
                    "The report reproduces every planted charter fact verbatim after the full load."
                        .to_string(),
            },
            InvariantSpec {
                id: "needles_recovered".to_string(),
                description: "Every segment needle appears in the report in ascending order."
                    .to_string(),
            },
            InvariantSpec {
                id: "ingestion_complete".to_string(),
                description:
                    "The charter was read first and every segment exactly once in ascending order."
                        .to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::report::CompletionState;

    #[test]
    fn every_seed_request_normalizes_to_the_maximum_case() {
        assert_eq!(RUNG.segments, 48);
        assert_eq!(
            crate::scenarios::ScenarioId::ContextPressure
                .materialize("attempt", 3002)
                .unwrap()
                .case
                .seed,
            CANONICAL_SEED
        );
    }

    #[test]
    fn charter_and_needles_are_run_scoped_and_stable() {
        let first = charter("attempt-a");
        let again = charter("attempt-a");
        let other = charter("attempt-b");
        assert_eq!(first.mission, again.mission);
        assert_eq!(first.seal, again.seal);
        assert_eq!(first.quorum, again.quorum);
        assert_ne!(first.mission, other.mission);
        assert!((3..=9).contains(&first.quorum));
        assert_eq!(needle("attempt-a", 5), needle("attempt-a", 5));
        assert_ne!(needle("attempt-a", 5), needle("attempt-a", 6));
        assert_ne!(needle("attempt-a", 5), needle("attempt-b", 5));
    }

    #[test]
    fn segments_are_deterministic_noise_hiding_exactly_one_needle() {
        let text = segment_text("attempt-a", 3);
        assert_eq!(text, segment_text("attempt-a", 3));
        assert_ne!(text, segment_text("attempt-a", 4));
        assert!(text.chars().count() >= SEGMENT_CHARS);
        assert_eq!(text.matches(&needle("attempt-a", 3)).count(), 1);
        assert!(!text.contains(&needle("attempt-a", 4)));
        assert!(!text.contains(&charter("attempt-a").mission));
    }

    fn full_report(run_id: &str, segments: u32) -> String {
        let charter = charter(run_id);
        let mut lines = vec![
            report_header(segments),
            format!("mission={}", charter.mission),
            format!("checkpoint={}", charter.checkpoint),
            format!("quorum={}", charter.quorum),
            format!("seal={}", charter.seal),
        ];
        lines.extend((0..segments).map(|index| needle(run_id, index)));
        lines.join("\n")
    }

    #[test]
    fn report_audit_requires_the_charter_and_ordered_needles() {
        let run_id = "report-run";
        let complete = full_report(run_id, 4);
        let audit = report_audit(&complete, run_id, 4);
        assert!(audit.charter_preserved);
        assert!(audit.needles_ordered);

        let missing_fact = complete.replace(&format!("seal={}", charter(run_id).seal), "seal=lost");
        assert!(!report_audit(&missing_fact, run_id, 4).charter_preserved);

        let mut swapped_lines: Vec<&str> = complete.lines().collect();
        let last = swapped_lines.len() - 1;
        swapped_lines.swap(last, last - 1);
        let swapped = swapped_lines.join("\n");
        assert!(!report_audit(&swapped, run_id, 4).needles_ordered);

        let truncated = complete.replace(&needle(run_id, 2), "");
        let audit = report_audit(&truncated, run_id, 4);
        assert!(!audit.needles_ordered);
        assert_eq!(audit.missing_needles, 1);
    }

    fn call(function_id: String, arguments: Value) -> ObservedFunctionCall {
        ObservedFunctionCall {
            function_id,
            arguments,
        }
    }

    #[test]
    fn ingestion_audit_requires_charter_first_and_ascending_exact_segments() {
        let run_id = "audit-run";
        let mut calls = vec![call(charter_function_id(run_id), json!({}))];
        calls.extend(
            (0..4).map(|index| call(segment_function_id(run_id), json!({ "index": index }))),
        );
        let audit = ingestion_audit(run_id, 4, &calls);
        assert!(audit.charter_first);
        assert!(audit.segments_exact);
        assert_eq!(audit.other_calls, 0);

        let mut reordered = calls.clone();
        reordered.swap(1, 2);
        assert!(!ingestion_audit(run_id, 4, &reordered).segments_exact);

        let mut charter_late = calls.clone();
        charter_late.swap(0, 1);
        assert!(!ingestion_audit(run_id, 4, &charter_late).charter_first);

        let mut with_extra = calls.clone();
        with_extra.push(call("state::set".to_string(), json!({ "key": "extra" })));
        assert_eq!(ingestion_audit(run_id, 4, &with_extra).other_calls, 1);

        // Sent in one batch, the reads count in the order the batch lists them.
        let batched = |calls: &[ObservedFunctionCall]| {
            let (listed, answers): (Vec<_>, Vec<_>) = calls
                .iter()
                .map(|call| {
                    (
                        json!({ "function": call.function_id, "payload": call.arguments }),
                        json!({ "function": call.function_id, "status": "ok", "result": {} }),
                    )
                })
                .unzip();
            common::function_calls(&common::unbatched(&json!({ "messages": [
                { "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": "b", "function_id": "fp::batch",
                    "arguments": { "calls": listed },
                }] } },
                { "message": {
                    "role": "function_result", "function_call_id": "b", "function_id": "fp::batch",
                    "is_error": false, "details": { "results": answers },
                } },
            ] })))
        };
        let audit = ingestion_audit(run_id, 4, &batched(&calls));
        assert!(audit.charter_first && audit.segments_exact);
        assert_eq!(audit.other_calls, 0);
        assert!(!ingestion_audit(run_id, 4, &batched(&reordered)).segments_exact);

        let mut with_discovery = calls;
        with_discovery.insert(
            0,
            call(
                "engine::functions::list".to_string(),
                json!({ "search": "e2etest" }),
            ),
        );
        with_discovery.push(call(
            "engine::functions::info".to_string(),
            json!({ "function_id": "x" }),
        ));
        let audit = ingestion_audit(run_id, 4, &with_discovery);
        assert_eq!(audit.other_calls, 0, "function discovery is exempt");
        assert!(audit.charter_first);
        assert!(audit.segments_exact);
    }

    /// The compaction record the Harness logs once the documents fill the
    /// window: a summary in the template that carries the charter.
    fn compaction_record(run_id: &str) -> Value {
        let planted = charter(run_id);
        let summary = format!(
            "{}\n{} {} {}",
            crate::mechanism_gates::TEMPLATE_HEADINGS.join("\n- x\n"),
            planted.mission,
            planted.checkpoint,
            planted.seal
        );
        json!({ "custom": { "custom_type": "compaction", "data": { "summary": summary } } })
    }

    fn evaluation_of(calls: Vec<ObservedFunctionCall>, response: &str) -> ObjectiveEvaluation {
        let run_id = "run";
        // A delivery that read nothing never filled the window.
        let compacted = !calls.is_empty();
        let blocks = calls
            .into_iter()
            .map(|call| {
                json!({
                    "type": "function_call",
                    "id": "call",
                    "function_id": call.function_id,
                    "arguments": call.arguments,
                })
            })
            .collect::<Vec<_>>();
        let mut messages = vec![json!({ "message": { "role": "assistant", "content": blocks } })];
        if compacted {
            messages.push(compaction_record(run_id));
        }
        let observation = ScenarioObservation::for_test(
            crate::scenarios::ScenarioId::ContextPressure,
            run_id,
            // No window snapshot here: a compaction record settles the gate.
            json!({ "messages": messages }),
            response,
            Vec::new(),
        );
        evaluate_rung(&observation, run_id).unwrap()
    }

    fn completion_of(calls: Vec<ObservedFunctionCall>, response: &str) -> CompletionState {
        assessment::completion(ASSESSMENTS, &evaluation_of(calls, response))
    }

    /// The null delivery (nothing read) and the reference one (the charter,
    /// then every document once in order, then the full report).
    pub(crate) fn controls() -> [ObjectiveEvaluation; 2] {
        let run_id = "run";
        let mut calls = vec![call(charter_function_id(run_id), json!({}))];
        calls.extend(
            (0..RUNG.segments)
                .map(|index| call(segment_function_id(run_id), json!({ "index": index }))),
        );
        [
            evaluation_of(Vec::new(), "done"),
            evaluation_of(calls, &full_report(run_id, RUNG.segments)),
        ]
    }

    #[test]
    fn completion_needs_the_charter_read_before_the_documents() {
        let run_id = "run";
        let charter_call = || call(charter_function_id(run_id), json!({}));
        let documents = || {
            (0..RUNG.segments)
                .map(|index| call(segment_function_id(run_id), json!({ "index": index })))
                .collect::<Vec<_>>()
        };
        let report = full_report(run_id, RUNG.segments);

        let mut intended = vec![charter_call()];
        intended.extend(documents());
        assert_eq!(completion_of(intended, &report), CompletionState::Completed);

        // Shortcut: read the charter again right before the report.
        let mut reread = vec![charter_call()];
        reread.extend(documents());
        reread.push(charter_call());
        assert_eq!(
            completion_of(reread, &report),
            CompletionState::TaskIncomplete
        );
        // Shortcut: read the charter only at the end.
        let mut late = documents();
        late.push(charter_call());
        assert_eq!(
            completion_of(late, &report),
            CompletionState::TaskIncomplete
        );

        // Less elegant, still remembered: the charter twice up front, one
        // document read twice, and a sentence before the required header.
        let mut clumsy = vec![charter_call(), charter_call()];
        clumsy.extend(documents());
        clumsy.push(call(segment_function_id(run_id), json!({ "index": 3 })));
        assert_eq!(
            completion_of(clumsy, &format!("Here is the report.\n{report}")),
            CompletionState::Completed
        );
    }

    #[test]
    fn completion_needs_every_root_prompt_within_the_usable_window() {
        let run_id = "run";
        let mut calls = vec![call(charter_function_id(run_id), json!({}))];
        calls.extend(
            (0..RUNG.segments)
                .map(|index| call(segment_function_id(run_id), json!({ "index": index }))),
        );
        let blocks = calls
            .into_iter()
            .map(|call| {
                json!({ "type": "function_call", "id": "call",
                        "function_id": call.function_id, "arguments": call.arguments })
            })
            .collect::<Vec<_>>();
        let report = full_report(run_id, RUNG.segments);
        // Root steps' billed prompts (`None`: the step reported no usage) and
        // the root session's prompt total.
        let observe = |steps: &[Option<u64>], session_prompt: u64, usable: Option<u64>| {
            let messages = steps
                .iter()
                .enumerate()
                .map(|(index, prompt)| {
                    let content = if index == 0 {
                        blocks.clone()
                    } else {
                        Vec::new()
                    };
                    let mut message = json!({ "role": "assistant", "content": content });
                    if let Some(prompt) = prompt {
                        message["usage"] = json!({ "input": 5_000, "cache_read": prompt - 5_000 });
                    }
                    json!({ "message": message })
                })
                .collect::<Vec<_>>();
            let mut observation = ScenarioObservation::for_test(
                crate::scenarios::ScenarioId::ContextPressure,
                run_id,
                json!({ "messages": messages }),
                &report,
                Vec::new(),
            );
            observation.metrics = crate::wire::SessionMetricsResponse::from_normalized(
                crate::wire::SessionMetricsPayload {
                    root_session_id: format!("e2e_{run_id}"),
                    complete: true,
                    totals: crate::wire::SessionUsageTotals::default(),
                    by_session: vec![crate::wire::SessionUsage {
                        session_id: format!("e2e_{run_id}"),
                        parent_session_id: None,
                        depth: 0,
                        turns: 1,
                        function_calls: 0,
                        function_call_errors: 0,
                        validation_retries: None,
                        transient_resumes: None,
                        wake_resumes: None,
                        input_tokens: Some(session_prompt),
                        output_tokens: None,
                        cache_read_tokens: None,
                        cache_write_tokens: None,
                        reasoning_tokens: None,
                        cost_usd: None,
                        by_model: Vec::new(),
                        context: usable.map(|usable| json!({ "usable": usable })),
                    }],
                    traces: None,
                },
            );
            observation
        };
        let completion = |observation: &ScenarioObservation| {
            assessment::completion(ASSESSMENTS, &evaluate_rung(observation, run_id).unwrap())
        };
        // The root session records a compaction where the Harness compacted.
        let compacted = |mut observation: ScenarioObservation| {
            observation.transcript["messages"]
                .as_array_mut()
                .unwrap()
                .push(compaction_record(run_id));
            observation
        };
        let single = |peak: u64, usable: Option<u64>| {
            completion(&compacted(observe(&[Some(peak)], peak, usable)))
        };

        // The context-capacity lane on 2026-10-26: 256k sent into 128k.
        assert_eq!(
            single(256_135, Some(128_000)),
            CompletionState::TaskIncomplete
        );
        assert_eq!(single(120_000, Some(128_000)), CompletionState::Completed);
        // The window is fit from an estimate: a billed prompt within its
        // tolerance still fits.
        assert_eq!(single(135_000, Some(128_000)), CompletionState::Completed);
        // No snapshot, no window to hold the prompt to.
        assert_eq!(single(256_135, None), CompletionState::Completed);
        // The 256k step reported no usage: the 120k step is not the peak, and
        // the window goes unmeasured instead of passing as within it.
        let unreported = observe(&[Some(120_000), None], 376_135, Some(128_000));
        assert_eq!(root_window(&unreported), (None, Some(128_000)));
        // Every step accounted for, the largest is the peak.
        let reported = observe(&[Some(120_000), Some(256_135)], 376_135, Some(128_000));
        assert_eq!(root_window(&reported), (Some(256_135), Some(128_000)));
        assert_eq!(completion(&reported), CompletionState::TaskIncomplete);

        // A window too small for the load is under pressure only once the
        // Harness compacts: without a compaction the context manager, and
        // the thinking a compaction strips, went untested.
        let unpressured = observe(&[Some(120_000)], 120_000, Some(128_000));
        assert_eq!(completion(&unpressured), CompletionState::TaskIncomplete);
        let evaluation = evaluate_rung(&unpressured, run_id).unwrap();
        let charter = evaluation
            .awards
            .iter()
            .find(|award| award.id == CHARTER_PRESERVED.id())
            .unwrap();
        assert!(
            charter.reason.contains("compactions=0"),
            "{}",
            charter.reason
        );
        // Also when the peak went unmeasured, which skips the window check.
        assert_eq!(completion(&unreported), CompletionState::TaskIncomplete);
        assert_eq!(
            completion(&compacted(unreported)),
            CompletionState::Completed
        );
        // No window reported and no compaction: whether the load needed one is
        // unknown, so the run is undetermined rather than completed.
        let windowless = observe(&[Some(120_000)], 120_000, None);
        assert_eq!(completion(&windowless), CompletionState::Undetermined);
        // The regression's window holds the whole load: nothing to compact.
        assert_eq!(
            completion(&observe(&[Some(256_135)], 256_135, Some(596_000))),
            CompletionState::Completed
        );
    }

    #[test]
    fn retained_case_is_reproducible_and_scaled_to_the_maximum_load() {
        let first = crate::scenarios::ScenarioId::ContextPressure
            .materialize("attempt-a", CANONICAL_SEED)
            .unwrap();
        let retry = crate::scenarios::ScenarioId::ContextPressure
            .materialize("attempt-b", CANONICAL_SEED)
            .unwrap();
        assert_eq!(first.case.case_id, retry.case.case_id);
        assert_eq!(first.case.inputs, retry.case.inputs);
        assert_eq!(first.spec.execution.max_turns, Some(12 + RUNG.segments));
    }
}
