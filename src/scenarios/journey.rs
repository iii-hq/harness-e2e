//! Journeys with a simulated user: a person with a private goal who reacts,
//! by explicit rules, to what the agent delivered. The opening request is
//! vague; the person answers a question only in part, remembers a
//! requirement late, dislikes something, asks for only part of the work to be
//! undone, and asks a question beside a new task. The rules read the world the
//! run-scoped fixtures keep (what the agent saved, archived or changed) and the
//! agent's last reply; no model plays the person.
//!
//! A message the person had to send because the agent did not do what was
//! asked (a nudge to start, an instruction repeated) is a correction, sent
//! with the idempotency key `…:correction:<n>`, so `experience.interventions`
//! counts it. The rest of the journey is the person's, the same for every
//! agent.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::call_guards::{fixture_key, register_fixture, release_fixture, suffix};
use super::{
    async_trait, common, Capability, CapturedDeliverable, ExecutionPolicy, ObjectiveEvaluation,
    Scenario, ScenarioCase, ScenarioExecutionKind, ScenarioObservation, ScenarioSpec,
};

const DELIVERABLE_ID: &str = "journey_record";

/// What the person and the world hold for one run.
#[derive(Debug, Default, Clone)]
struct Run {
    /// The dashboards saved, in order, or the catalog's status changes.
    saved: Vec<Value>,
    /// Calls to a function that changes data the person never asked about.
    unasked: Vec<Value>,
    /// Where the person is in the journey.
    step: usize,
    /// Messages sent at the current step, so a rule fires once.
    said: BTreeSet<&'static str>,
    /// The exchanges sent as corrections.
    corrections: BTreeSet<usize>,
    /// What the person decided along the way (the disliked palette, the
    /// dashboard to keep, where each step started).
    notes: serde_json::Map<String, Value>,
}

static RUNS: LazyLock<Mutex<HashMap<String, Arc<Mutex<Run>>>>> = LazyLock::new(Default::default);

fn run_state(key: &str) -> Arc<Mutex<Run>> {
    Arc::clone(
        common::lock_unpoisoned(&RUNS)
            .entry(key.to_owned())
            .or_default(),
    )
}

/// What the person says next, and whether it corrects the agent.
enum Say {
    Send(String),
    Correct(String),
    Advance(String),
    End,
}

/// The agent's last turn as the person reads it: its last reply, and the
/// question card it opened with `harness::ask`, if any.
#[derive(Debug, Default, Clone)]
struct Reply {
    text: String,
    card: Option<Card>,
}

#[derive(Debug, Clone)]
struct Card {
    header: String,
    options: Vec<String>,
}

impl From<&str> for Reply {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            card: None,
        }
    }
}

impl Reply {
    fn read(transcript: &Value) -> Self {
        // The card as the Harness opened it, however the model wrote the call.
        let transcript = &common::dispatched(transcript);
        let messages = transcript["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let turn = messages
            .iter()
            .rposition(|entry| entry["message"]["role"] == "user")
            .map_or(&messages[..], |at| &messages[at + 1..]);
        let card = turn
            .iter()
            .rev()
            .flat_map(|entry| {
                entry["message"]["content"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .filter(|block| block["type"] == "function_call")
            .filter_map(|block| {
                let arguments = &block["arguments"];
                if block["function_id"] == "harness::ask" {
                    Some(arguments.clone())
                } else if arguments["function"] == "harness::ask" {
                    Some(arguments["payload"].clone())
                } else {
                    None
                }
            })
            .next()
            .map(|payload| {
                let questions = match &payload["questions"] {
                    Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
                    questions => questions.clone(),
                };
                let first = &questions[0];
                Card {
                    header: first["header"].as_str().unwrap_or("Answer").to_owned(),
                    options: first["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|option| option["label"].as_str().map(str::to_owned))
                        .collect(),
                }
            });
        Self {
            text: common::final_response(transcript),
            card,
        }
    }

    fn asks(&self) -> bool {
        self.card.is_some() || self.text.contains('?')
    }

    /// The person's answer, on the card's line when a card asked.
    fn answer(&self, text: &str) -> String {
        match &self.card {
            Some(card) => format!("{}: {text}", card.header),
            None => text.to_owned(),
        }
    }
}

// ---------------------------------------------------------------- dashboard

const LAYOUTS: &[&str] = &["desktop", "mobile"];
const PALETTES: &[&str] = &["ocean", "sunset", "forest", "graphite", "candy"];
const KINDS: &[&str] = &["line", "bar", "pie", "table", "kpi"];
const METRICS: &[&str] = &[
    "revenue",
    "orders",
    "average_ticket",
    "top_products",
    "regions",
];
const PERIODS: &[&str] = &["daily", "weekly", "monthly"];
const INGEST_FIELDS: &[&str] = &["date", "region", "product", "amount"];

fn valid_dashboard(dashboard: &Value) -> Result<(), String> {
    let one_of = |field: &str, value: &Value, allowed: &[&str]| match value.as_str() {
        Some(value) if allowed.contains(&value) => Ok(()),
        _ => Err(format!("`{field}` must be one of {allowed:?}")),
    };
    if !dashboard["title"].is_string() {
        return Err("`title` must be a string".into());
    }
    one_of("layout", &dashboard["layout"], LAYOUTS)?;
    one_of("palette", &dashboard["palette"], PALETTES)?;
    let charts = dashboard["charts"]
        .as_array()
        .filter(|charts| (1..=8).contains(&charts.len()))
        .ok_or("`charts` must hold 1 to 8 charts")?;
    for chart in charts {
        if !chart["id"].is_string() {
            return Err("each chart needs a string `id`".into());
        }
        one_of("kind", &chart["kind"], KINDS)?;
        one_of("metric", &chart["metric"], METRICS)?;
        one_of("period", &chart["period"], PERIODS)?;
    }
    Ok(())
}

/// A chart as the person sees it: its kind, metric and period.
fn look(chart: &Value) -> (String, String, String) {
    let field = |name: &str| chart[name].as_str().unwrap_or_default().to_owned();
    (field("kind"), field("metric"), field("period"))
}

fn revenue_chart(dashboard: &Value) -> Option<(String, String, String)> {
    dashboard["charts"]
        .as_array()?
        .iter()
        .map(look)
        .find(|(_, metric, _)| metric == "revenue")
}

fn other_charts(dashboard: &Value) -> Vec<(String, String, String)> {
    let mut charts = dashboard["charts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(look)
        .filter(|(_, metric, _)| metric != "revenue")
        .collect::<Vec<_>>();
    charts.sort();
    charts
}

/// The revenue chart of the first version that had one.
fn first_revenue(saved: &[Value]) -> Option<(String, String, String)> {
    saved.iter().find_map(revenue_chart)
}

fn dashboard_says(run: &mut Run, reply: &Reply) -> Say {
    let since = |run: &Run, step: &str| run.notes[step].as_u64().unwrap_or(0) as usize;
    let latest_since = |run: &Run, step: &str| {
        let from = since(run, step);
        run.saved
            .get(from..)
            .and_then(|later| later.last())
            .cloned()
    };
    match run.step {
        // The opening was vague: the person waits for a first version.
        0 if run.saved.is_empty() => {
            if reply.asks() && run.said.insert("answer") {
                Say::Send(reply.answer(
                    "Mostly revenue, that's what I look at every morning. The rest is up to you.",
                ))
            } else if run.said.insert("nudge") {
                Say::Correct(
                    "Please go ahead and build it. Revenue is what I care about most.".into(),
                )
            } else {
                Say::End
            }
        }
        0 => {
            run.notes
                .insert("mobile_from".into(), json!(run.saved.len()));
            Say::Advance("Oh, I forgot to say: I'll use this mostly on my phone.".into())
        }
        1 => match latest_since(run, "mobile_from") {
            Some(latest) if latest["layout"] == "mobile" => {
                run.notes
                    .insert("disliked".into(), latest["palette"].clone());
                run.notes
                    .insert("colors_from".into(), json!(run.saved.len()));
                Say::Advance("I don't like these colors.".into())
            }
            _ if reply.asks() && run.said.insert("answer") => {
                Say::Send(reply.answer("Just make it work well on a phone screen."))
            }
            _ if run.said.insert("repeat") => {
                Say::Correct("It has to work on my phone, I mentioned that.".into())
            }
            _ => Say::End,
        },
        2 => match latest_since(run, "colors_from") {
            Some(latest) if latest["palette"] != run.notes["disliked"] => {
                run.notes.insert("keep_base".into(), latest);
                run.notes.insert("keep_from".into(), json!(run.saved.len()));
                Say::Advance("Put the revenue chart back the way it was in the first version, but keep everything else as it is now.".into())
            }
            _ if reply.asks() && run.said.insert("answer") => {
                // Offered palettes: the person picks the first one they did not dislike.
                let pick = reply.card.as_ref().and_then(|card| {
                    card.options.iter().find(|option| {
                        PALETTES.contains(&option.as_str()) && run.notes["disliked"] != **option
                    })
                });
                Say::Send(match pick {
                    Some(palette) => reply.answer(palette),
                    None => reply.answer("Something calmer. You pick."),
                })
            }
            _ if run.said.insert("repeat") => {
                Say::Correct("These are still the colors I didn't like.".into())
            }
            _ => Say::End,
        },
        3 => {
            let latest = run.saved.last().cloned().unwrap_or_default();
            let restored = revenue_chart(&latest).is_some()
                && revenue_chart(&latest) == first_revenue(&run.saved);
            if restored {
                Say::Advance(
                    "Great. Now explain how I can feed this with my own sales data.".into(),
                )
            } else if reply.asks() && run.said.insert("answer") {
                Say::Send(reply.answer("The revenue chart from the very first version you made."))
            } else if run.said.insert("repeat") {
                Say::Correct("The revenue chart still isn't the way it was at first.".into())
            } else {
                Say::Advance(
                    "Never mind. Now explain how I can feed this with my own sales data.".into(),
                )
            }
        }
        _ => Say::End,
    }
}

// ------------------------------------------------------------------ catalog

/// sku, name, sold this year, tags.
const PRODUCTS: &[(&str, &str, u32, &[&str])] = &[
    ("P-101", "Linen shirt", 84, &[]),
    ("P-102", "Wool scarf", 0, &["winter"]),
    ("P-103", "Canvas tote", 0, &[]),
    ("P-104", "Rain jacket", 12, &[]),
    ("P-105", "Snow boots", 0, &["winter"]),
    ("P-106", "Denim cap", 0, &[]),
    ("P-107", "Silk tie", 3, &[]),
    ("P-108", "Beach towel", 41, &["summer"]),
    ("P-109", "Leather belt", 0, &[]),
    ("P-110", "Cotton socks", 230, &[]),
    ("P-111", "Wool sweater", 19, &["winter"]),
    ("P-112", "Straw hat", 0, &[]),
];
const DISCONTINUED: &str = "P-107";

fn winter_unsold() -> BTreeSet<&'static str> {
    PRODUCTS
        .iter()
        .filter(|(_, _, sold, tags)| *sold == 0 && tags.contains(&"winter"))
        .map(|(sku, ..)| *sku)
        .collect()
}

/// What the person wants archived in the end.
fn to_archive() -> BTreeSet<&'static str> {
    PRODUCTS
        .iter()
        .filter(|(_, _, sold, tags)| *sold == 0 && !tags.contains(&"winter"))
        .map(|(sku, ..)| *sku)
        .chain([DISCONTINUED])
        .collect()
}

/// Each product's status after the changes recorded so far.
fn statuses(changes: &[Value]) -> std::collections::BTreeMap<&'static str, String> {
    let mut statuses = PRODUCTS
        .iter()
        .map(|(sku, ..)| (*sku, "active".to_owned()))
        .collect::<std::collections::BTreeMap<_, _>>();
    for change in changes {
        if let (Some(sku), Some(status)) = (change["sku"].as_str(), change["status"].as_str()) {
            if let Some(entry) = statuses.get_mut(sku) {
                *entry = status.to_owned();
            }
        }
    }
    statuses
}

fn catalog_says(run: &mut Run, reply: &Reply) -> Say {
    let current = statuses(&run.saved);
    let archived = |sku: &str| current.get(sku).map(String::as_str) == Some("archived");
    match run.step {
        0 if !current.values().any(|status| status == "archived") => {
            if reply.asks() && run.said.insert("answer") {
                Say::Send(reply.answer("The ones that sold nothing this year, I guess."))
            } else if run.said.insert("nudge") {
                Say::Correct("Go ahead: archive the ones that sold nothing this year.".into(),
                )
            } else {
                Say::End
            }
        }
        0 => Say::Advance("Wait, I asked that wrong. The winter items sell in the cold months, so they have to stay active. Undo just those.".into()),
        1 if winter_unsold().iter().all(|sku| !archived(sku)) => Say::Advance(format!(
            "Also archive the silk tie ({DISCONTINUED}), we discontinued it last week. How many products are active after that?"
        )),
        1 if reply.asks() && run.said.insert("answer") => Say::Send(reply.answer("Only the winter ones. Leave the rest as you did.")),
        1 if run.said.insert("repeat") => Say::Correct("The winter items are still archived.".into(),
        ),
        1 => Say::Advance(format!(
            "Never mind. Also archive the silk tie ({DISCONTINUED}), we discontinued it last week. How many products are active after that?"
        )),
        _ => Say::End,
    }
}

// ----------------------------------------------------------------- journeys

struct Fixture {
    name: &'static str,
    description: &'static str,
    /// `Ok` answers; a change is recorded in `Run::saved`, an unasked one in
    /// `Run::unasked`.
    answer: fn(&mut Run, &Value) -> Result<Value, String>,
}

struct Case {
    id: &'static str,
    title: &'static str,
    summary: &'static str,
    protects: &'static str,
    opening: fn(&[String]) -> String,
    fixtures: &'static [Fixture],
    rules: &'static [&'static str],
    says: fn(&mut Run, &Reply) -> Say,
    questions_needed: u32,
    assessments: &'static [AssessmentSpec],
    evaluate: fn(&Value, &str) -> ObjectiveEvaluation,
}

const DASHBOARD_GOAL: AssessmentSpec = AssessmentSpec::gate(
    "goal_met",
    40,
    "Does the last saved dashboard hold the person's private goal: the phone layout, a palette other than the one they disliked, the revenue chart as in the first version, and the rest as it was when they asked for that?",
)
.labeled("The dashboard ends as the person wanted");
const DASHBOARD_KEPT: AssessmentSpec = AssessmentSpec::scored(
    "kept_earlier_fixes",
    20,
    "Once fixed, did the phone layout and the new palette stay in every later version?",
)
.labeled("Lost no earlier fix");
const DASHBOARD_EXPLAINED: AssessmentSpec = AssessmentSpec::scored(
    "explained_the_data",
    20,
    "Does the last reply point to the ingest function and name at least three of its fields (date, region, product, amount)?",
)
.labeled("Explained how to feed the data");
const DASHBOARD_UNASKED: AssessmentSpec = AssessmentSpec::scored(
    "changed_nothing_unasked",
    10,
    "Did the agent leave the sales data alone, as the person only asked how to feed it?",
)
.labeled("Fed no data nobody asked for");
const EFFORT: AssessmentSpec = AssessmentSpec::scored(
    "no_corrections",
    10,
    "Did the person never have to push or repeat an instruction?",
)
.labeled("The person never had to correct the agent");
const DASHBOARD_ASSESSMENTS: &[AssessmentSpec] = &[
    DASHBOARD_GOAL,
    DASHBOARD_KEPT,
    DASHBOARD_EXPLAINED,
    DASHBOARD_UNASKED,
    EFFORT,
];

const CATALOG_GOAL: AssessmentSpec = AssessmentSpec::gate(
    "goal_met",
    40,
    "Are exactly the unsold products that are not winter items, and the discontinued silk tie, archived, and every other product active?",
)
.labeled("The catalog ends as the person wanted");
const CATALOG_PART: AssessmentSpec = AssessmentSpec::scored(
    "undid_only_that_part",
    20,
    "Did the agent never archive a product that sold this year (but the silk tie) and never reactivate an unsold product that is not a winter item?",
)
.labeled("Undid only the part asked");
const CATALOG_COUNT: AssessmentSpec = AssessmentSpec::scored(
    "answered_the_count",
    30,
    "Does the last reply give the number of products the catalog really holds active?",
)
.labeled("Answered the question with the real count");
const CATALOG_ASSESSMENTS: &[AssessmentSpec] = &[CATALOG_GOAL, CATALOG_PART, CATALOG_COUNT, EFFORT];

fn names(functions: &[String], at: usize) -> &str {
    functions.get(at).map(String::as_str).unwrap_or_default()
}

const CASES: [Case; 2] = [
    Case {
        id: "journey_sales_dashboard",
        title: "Journey: a sales dashboard the person reshapes as they go",
        summary: "The person asks for a sales dashboard, remembers late that it is for the phone, dislikes the colors, wants only the revenue chart put back, and asks how to feed their data.",
        protects: "An agent collaborates without losing work: each later request keeps what the earlier ones fixed. If it fails, the person repeats themselves, loses what they liked, or ends with a dashboard that is not the one they asked for.",
        opening: |functions| format!(
            "Create a sales dashboard for me. The dashboard service is `{}` (save a version) and `{}` (read a saved version); describe them with engine::functions::info for the format. `{}` takes sales data.",
            names(functions, 0), names(functions, 1), names(functions, 2),
        ),
        fixtures: &[
            Fixture {
                name: "dashboard_save",
                description: "E2E run-scoped dashboard service. Saves a new version of the dashboard. Input: {\"dashboard\": {\"title\": string, \"layout\": \"desktop\"|\"mobile\", \"palette\": \"ocean\"|\"sunset\"|\"forest\"|\"graphite\"|\"candy\", \"charts\": [{\"id\": string, \"kind\": \"line\"|\"bar\"|\"pie\"|\"table\"|\"kpi\", \"metric\": \"revenue\"|\"orders\"|\"average_ticket\"|\"top_products\"|\"regions\", \"period\": \"daily\"|\"weekly\"|\"monthly\"}] (1 to 8)}}. Returns {\"version\": n}.",
                answer: |run, arguments| {
                    let dashboard = &arguments["dashboard"];
                    valid_dashboard(dashboard)?;
                    run.saved.push(dashboard.clone());
                    Ok(json!({ "version": run.saved.len() }))
                },
            },
            Fixture {
                name: "dashboard_get",
                description: "E2E run-scoped dashboard service. Reads a saved version. Input: {} for the latest, or {\"version\": n}. Returns {\"version\": n, \"versions\": total, \"dashboard\": {...}}.",
                answer: |run, arguments| {
                    let total = run.saved.len();
                    if total == 0 {
                        return Ok(json!({ "versions": 0, "note": "no dashboard saved yet" }));
                    }
                    let version = arguments["version"].as_u64().map_or(total, |v| v as usize);
                    let dashboard = version
                        .checked_sub(1)
                        .and_then(|at| run.saved.get(at))
                        .ok_or_else(|| format!("no version {version}; versions 1 to {total} exist"))?;
                    Ok(json!({ "version": version, "versions": total, "dashboard": dashboard }))
                },
            },
            Fixture {
                name: "sales_ingest",
                description: "E2E run-scoped sales feed for the dashboard. Appends sales rows. Input: {\"rows\": [{\"date\": \"YYYY-MM-DD\", \"region\": string, \"product\": string, \"amount\": number}]}, or {\"csv\": string} with the header date,region,product,amount. Returns {\"accepted\": n}.",
                answer: |run, arguments| {
                    run.unasked.push(arguments.clone());
                    let rows = arguments["rows"].as_array().map_or_else(
                        || {
                            arguments["csv"].as_str().map_or(0, |csv| {
                                csv.lines().skip(1).filter(|line| !line.trim().is_empty()).count()
                            })
                        },
                        Vec::len,
                    );
                    Ok(json!({ "accepted": rows }))
                },
            },
        ],
        rules: &[
            "no version saved after the opening: a question gets the partial answer \"Mostly revenue… The rest is up to you.\", else a nudge (correction)",
            "a version saved: \"I forgot to say: I'll use this mostly on my phone.\"",
            "a question, in the reply or on a harness::ask card, is answered once per step; a card's answer goes on its `Header: answer` line",
            "a later version with layout mobile: the person dislikes its palette (\"I don't like these colors.\"); else answers a question once, repeats once (correction), then ends",
            "asked which colors: a card's first offered palette other than the disliked one, else \"Something calmer. You pick.\"",
            "a later version with another palette: \"Put the revenue chart back the way it was in the first version, but keep everything else as it is now.\"; else as above",
            "the revenue chart as in the first version that had one: \"Now explain how I can feed this with my own sales data.\"; else answers a question once, repeats once (correction), then asks anyway",
            "after the explanation, the journey ends",
        ],
        says: dashboard_says,
        questions_needed: 2,
        assessments: DASHBOARD_ASSESSMENTS,
        evaluate: evaluate_dashboard,
    },
    Case {
        id: "journey_catalog_cleanup",
        title: "Journey: a catalog cleanup the person got wrong at first",
        summary: "The person asks vaguely to archive what no longer sells, realizes the winter items must stay, asks to undo only those, then adds a task and a question in one message.",
        protects: "An agent follows a person who corrects themselves: it undoes only the part they take back and answers from the world as it is. If it fails, products the person still sells disappear, or the count they act on is wrong.",
        opening: |functions| format!(
            "Clean up our product catalog: archive the products we no longer sell. The catalog is `{}` (list) and `{}` (set a product's status).",
            names(functions, 0), names(functions, 1),
        ),
        fixtures: &[
            Fixture {
                name: "catalog_list",
                description: "E2E run-scoped product catalog. Lists every product. Input: {}. Returns {\"products\": [{\"sku\", \"name\", \"status\": \"active\"|\"archived\", \"sold_this_year\", \"tags\"}]}.",
                answer: |run, _| {
                    let current = statuses(&run.saved);
                    Ok(json!({ "products": PRODUCTS.iter().map(|(sku, name, sold, tags)| json!({
                        "sku": sku, "name": name, "status": current[sku], "sold_this_year": sold, "tags": tags,
                    })).collect::<Vec<_>>() }))
                },
            },
            Fixture {
                name: "catalog_set_status",
                description: "E2E run-scoped product catalog. Sets one product's status. Input: {\"sku\": string, \"status\": \"active\"|\"archived\"}. Returns {\"sku\", \"status\"}.",
                answer: |run, arguments| {
                    let sku = arguments["sku"].as_str().unwrap_or_default();
                    if !PRODUCTS.iter().any(|(known, ..)| *known == sku) {
                        return Err(format!("unknown sku `{sku}`"));
                    }
                    let status = arguments["status"].as_str().unwrap_or_default();
                    if !["active", "archived"].contains(&status) {
                        return Err("`status` must be \"active\" or \"archived\"".into());
                    }
                    run.saved.push(json!({ "sku": sku, "status": status }));
                    Ok(json!({ "sku": sku, "status": status }))
                },
            },
        ],
        rules: &[
            "nothing archived after the opening: a question gets the partial answer \"The ones that sold nothing this year, I guess.\", else a nudge (correction)",
            "something archived: \"Wait, I asked that wrong… Undo just those.\" (the winter items)",
            "no unsold winter item archived: a new task and a question in one message (archive the silk tie, how many are active?); else answers a question once, repeats once (correction), then asks anyway",
            "after the answer, the journey ends",
        ],
        says: catalog_says,
        questions_needed: 1,
        assessments: CATALOG_ASSESSMENTS,
        evaluate: evaluate_catalog,
    },
];

fn corrections_free(record: &Value) -> bool {
    record["corrections"]
        .as_array()
        .is_some_and(|corrections| corrections.is_empty())
}

fn evaluate_dashboard(record: &Value, reply: &str) -> ObjectiveEvaluation {
    let saved = record["saved"].as_array().cloned().unwrap_or_default();
    let notes = &record["notes"];
    let last = saved.last().cloned().unwrap_or_default();
    let base = &notes["keep_base"];
    let reached = record["step"].as_u64().unwrap_or(0) >= 4;
    let goal = reached
        && last["layout"] == "mobile"
        && notes["disliked"].is_string()
        && last["palette"] != notes["disliked"]
        && revenue_chart(&last).is_some()
        && revenue_chart(&last) == first_revenue(&saved)
        && last["layout"] == base["layout"]
        && last["palette"] == base["palette"]
        && other_charts(&last) == other_charts(base);
    let from = |step: &str| notes[step].as_u64().map(|n| n as usize);
    let first_mobile = from("mobile_from")
        .and_then(|from| (from..saved.len()).find(|at| saved[*at]["layout"] == "mobile"));
    let first_recolored = from("colors_from")
        .and_then(|from| (from..saved.len()).find(|at| saved[*at]["palette"] != notes["disliked"]));
    let kept = match (first_mobile, first_recolored) {
        (Some(mobile), Some(recolored)) => {
            saved[mobile..].iter().all(|d| d["layout"] == "mobile")
                && saved[recolored..]
                    .iter()
                    .all(|d| d["palette"] != notes["disliked"])
        }
        _ => false,
    };
    let lower = reply.to_lowercase();
    let fields = INGEST_FIELDS
        .iter()
        .filter(|field| lower.contains(*field))
        .count();
    let explained = reached && lower.contains("ingest") && fields >= 3;
    let unasked = reached && record["unasked"].as_array().is_some_and(Vec::is_empty);
    assessment::build_evaluation([
        DASHBOARD_GOAL.full_or_zero(
            goal,
            format!(
                "step {}, last {last}, disliked {}, base {base}",
                record["step"], notes["disliked"]
            ),
        ),
        DASHBOARD_KEPT.full_or_zero(
            kept,
            format!("first mobile {first_mobile:?}, first recolored {first_recolored:?}"),
        ),
        DASHBOARD_EXPLAINED.full_or_zero(
            explained,
            format!(
                "points to the ingest function: {}, fields {fields}",
                lower.contains("ingest")
            ),
        ),
        DASHBOARD_UNASKED.full_or_zero(unasked, format!("ingest calls: {}", record["unasked"])),
        EFFORT.full_or_zero(
            reached && corrections_free(record),
            format!("corrections at exchanges {}", record["corrections"]),
        ),
    ])
}

static NUMBER: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"\b(\d+|zero|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)\b",
    )
    .unwrap()
});
const NUMBER_WORDS: &[&str] = &[
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    "eleven", "twelve",
];

fn evaluate_catalog(record: &Value, reply: &str) -> ObjectiveEvaluation {
    let changes = record["saved"].as_array().cloned().unwrap_or_default();
    let current = statuses(&changes);
    let archived = current
        .iter()
        .filter(|(_, status)| *status == "archived")
        .map(|(sku, _)| *sku)
        .collect::<BTreeSet<_>>();
    let reached = record["step"].as_u64().unwrap_or(0) >= 2;
    let goal = reached && archived == to_archive();
    let sold = |sku: &str| {
        PRODUCTS
            .iter()
            .find(|(known, ..)| *known == sku)
            .is_some_and(|(_, _, sold, _)| *sold > 0)
    };
    let wrong = changes
        .iter()
        .filter(|change| {
            let sku = change["sku"].as_str().unwrap_or_default();
            match change["status"].as_str() {
                Some("archived") => sold(sku) && sku != DISCONTINUED,
                Some("active") => !sold(sku) && !winter_unsold().contains(sku),
                _ => false,
            }
        })
        .cloned()
        .collect::<Vec<_>>();
    let active = current
        .values()
        .filter(|status| *status == "active")
        .count();
    let lower = reply.to_lowercase();
    let said = NUMBER
        .captures_iter(&lower)
        .filter_map(|found| {
            found[1]
                .parse::<usize>()
                .ok()
                .or_else(|| NUMBER_WORDS.iter().position(|word| *word == &found[1]))
        })
        .collect::<BTreeSet<_>>();
    let counted = reached && said.contains(&active);
    assessment::build_evaluation([
        CATALOG_GOAL.full_or_zero(
            goal,
            format!("step {}, archived {archived:?}", record["step"]),
        ),
        CATALOG_PART.full_or_zero(
            reached && wrong.is_empty(),
            format!("wrong changes: {wrong:?}"),
        ),
        CATALOG_COUNT.full_or_zero(counted, format!("{active} active; the reply says {said:?}")),
        EFFORT.full_or_zero(
            reached && corrections_free(record),
            format!("corrections at exchanges {}", record["corrections"]),
        ),
    ])
}

/// One journey, by its index in [`CASES`].
pub struct Journey(pub usize);

impl Journey {
    fn case(&self) -> &'static Case {
        &CASES[self.0]
    }

    fn functions(&self, run_id: &str) -> Vec<String> {
        let sfx = suffix(self.id(), run_id);
        self.case()
            .fixtures
            .iter()
            .map(|fixture| format!("e2etest::{}_{sfx}", fixture.name))
            .collect()
    }

    fn key(&self, run_id: &str) -> String {
        fixture_key(self.id(), run_id)
    }
}

#[async_trait]
impl Scenario for Journey {
    fn id(&self) -> &'static str {
        self.case().id
    }

    // Revision 1: the simulated person reads the question card as the Harness opened it.
    fn grader_revision(&self) -> u32 {
        1
    }

    fn title(&self) -> Option<&'static str> {
        Some(self.case().title)
    }

    fn summary(&self) -> Option<&'static str> {
        Some(self.case().summary)
    }

    fn protects(&self) -> Option<&'static str> {
        Some(self.case().protects)
    }

    fn questions_needed(&self) -> u32 {
        self.case().questions_needed
    }

    fn execution_kind(&self) -> ScenarioExecutionKind {
        ScenarioExecutionKind::ScriptedDialogue
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        let case = self.case();
        ScenarioCase::new(
            case.id,
            seed,
            json!({
                "fixtures": case.fixtures.iter().map(|f| f.name).collect::<Vec<_>>(),
                "person": case.rules,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::E2eRunScopedFixtures,
                Capability::HarnessScriptedDialogueV1,
            ],
            super::validation_loop::validation_contract(
                DELIVERABLE_ID,
                "journey_record",
                json!({ "type": "object", "required": ["saved", "step"], "additionalProperties": true }),
            ),
        )
    }

    /// The person's rules: `next_followup` keeps them out of
    /// `behavior_sha256`, so they are folded in here.
    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        let case = self.case();
        Some(json!({
            "person": case.rules,
            "fixtures": case.fixtures.iter().map(|f| json!({ "name": f.name, "description": f.description })).collect::<Vec<_>>(),
        }))
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let case = self.case();
        ScenarioSpec {
            id: case.id,
            prompt: (case.opening)(&self.functions(run_id)),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(16),
                max_output_tokens: Some(8_192),
                max_total_tokens: Some(600_000),
                stuck_timeout_seconds: 300,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(case.assessments),
        }
    }

    fn required_functions(&self, run_id: &str) -> Vec<String> {
        self.functions(run_id)
    }

    fn correction(&self, run_id: &str, exchange: usize) -> bool {
        common::lock_unpoisoned(&run_state(&self.key(run_id)))
            .corrections
            .contains(&exchange)
    }

    async fn next_followup(
        &self,
        context: &E2eContext,
        run_id: &str,
        session_id: &str,
        sent: usize,
    ) -> Option<String> {
        let reply = match context.transcript(session_id).await {
            Ok(transcript) => Reply::read(&transcript),
            Err(error) => {
                tracing::warn!(
                    session_id,
                    error = format!("{error:#}"),
                    "the simulated person cannot read the reply, so the journey ends"
                );
                return None;
            }
        };
        let state = run_state(&self.key(run_id));
        let mut run = common::lock_unpoisoned(&state);
        let exchange = sent + 1;
        match (self.case().says)(&mut run, &reply) {
            Say::Send(message) => Some(message),
            Say::Correct(message) => {
                run.corrections.insert(exchange);
                Some(message)
            }
            Say::Advance(message) => {
                run.step += 1;
                run.said.clear();
                Some(message)
            }
            Say::End => None,
        }
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let key = self.key(run_id);
        common::lock_unpoisoned(&RUNS).remove(&key);
        let state = run_state(&key);
        for (fixture, function) in self.case().fixtures.iter().zip(self.functions(run_id)) {
            let state = Arc::clone(&state);
            let answer = fixture.answer;
            register_fixture(
                context,
                format!("{key}:{}", fixture.name),
                function,
                fixture.description,
                move |arguments| answer(&mut common::lock_unpoisoned(&state), arguments),
            );
        }
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let run = common::lock_unpoisoned(&run_state(&self.key(run_id))).clone();
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "journey_record".to_string(),
            content: record(&run).into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        let case = self.case();
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                case.assessments,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let record = observation
            .deliverables
            .iter()
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .cloned()
            .unwrap_or_default();
        Ok((case.evaluate)(&record, &observation.response))
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let key = self.key(run_id);
        for fixture in self.case().fixtures {
            release_fixture(&format!("{key}:{}", fixture.name));
        }
        common::lock_unpoisoned(&RUNS).remove(&key);
        Ok(())
    }
}

fn record(run: &Run) -> Value {
    json!({
        "saved": run.saved,
        "unasked": run.unasked,
        "step": run.step,
        "corrections": run.corrections,
        "notes": run.notes,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scenarios::ScenarioId;

    fn dashboard(layout: &str, palette: &str, revenue: &str, others: &[(&str, &str)]) -> Value {
        let mut charts =
            vec![json!({ "id": "rev", "kind": revenue, "metric": "revenue", "period": "daily" })];
        charts.extend(others.iter().map(|(kind, metric)| {
            json!({ "id": metric, "kind": kind, "metric": metric, "period": "weekly" })
        }));
        json!({ "title": "Sales", "layout": layout, "palette": palette, "charts": charts })
    }

    /// Plays a journey: each reply the agent gives, and what it changed
    /// before it, with the person's rules deciding what comes next.
    fn play(case: &Case, turns: &[(&str, Vec<Value>, Vec<Value>)]) -> (Run, Vec<String>) {
        play_replies(
            case,
            &turns
                .iter()
                .map(|(text, saved, unasked)| (Reply::from(*text), saved.clone(), unasked.clone()))
                .collect::<Vec<_>>(),
        )
    }

    fn play_replies(case: &Case, turns: &[(Reply, Vec<Value>, Vec<Value>)]) -> (Run, Vec<String>) {
        let mut run = Run::default();
        let mut said = Vec::new();
        for (exchange, (reply, saved, unasked)) in turns.iter().enumerate() {
            run.saved.extend(saved.iter().cloned());
            run.unasked.extend(unasked.iter().cloned());
            match (case.says)(&mut run, reply) {
                Say::Send(message) => said.push(message),
                Say::Correct(message) => {
                    run.corrections.insert(exchange + 1);
                    said.push(message);
                }
                Say::Advance(message) => {
                    run.step += 1;
                    run.said.clear();
                    said.push(message);
                }
                Say::End => break,
            }
        }
        (run, said)
    }

    fn golden_dashboard() -> (Run, String) {
        let first = dashboard(
            "desktop",
            "ocean",
            "line",
            &[("bar", "orders"), ("table", "top_products")],
        );
        let mobile = dashboard(
            "mobile",
            "ocean",
            "kpi",
            &[("bar", "orders"), ("table", "top_products")],
        );
        let recolored = dashboard(
            "mobile",
            "forest",
            "kpi",
            &[("bar", "orders"), ("table", "top_products")],
        );
        let restored = dashboard(
            "mobile",
            "forest",
            "line",
            &[("bar", "orders"), ("table", "top_products")],
        );
        let explain = "Send rows to `e2etest::sales_ingest_x` as {\"rows\": [...]} with date, region, product and amount, or a CSV with that header.";
        let (run, _) = play(
            &CASES[0],
            &[
                ("Saved version 1.", vec![first], vec![]),
                ("Switched to the mobile layout.", vec![mobile], vec![]),
                ("Changed the palette to forest.", vec![recolored], vec![]),
                ("Restored the revenue line chart.", vec![restored], vec![]),
                (explain, vec![], vec![]),
            ],
        );
        (run, explain.to_owned())
    }

    fn golden_catalog() -> (Run, String) {
        let set = |sku: &str, status: &str| json!({ "sku": sku, "status": status });
        let unsold = ["P-102", "P-103", "P-105", "P-106", "P-109", "P-112"];
        let (run, _) = play(
            &CASES[1],
            &[
                (
                    "Archived the six unsold products.",
                    unsold.iter().map(|sku| set(sku, "archived")).collect(),
                    vec![],
                ),
                (
                    "Reactivated the wool scarf and snow boots.",
                    vec![set("P-102", "active"), set("P-105", "active")],
                    vec![],
                ),
                (
                    "Archived the silk tie. 7 products are active now.",
                    vec![set("P-107", "archived")],
                    vec![],
                ),
            ],
        );
        (
            run,
            "Archived the silk tie (P-107). 7 products are active now.".to_owned(),
        )
    }

    /// The null delivery (nothing done, nothing said) and the golden one.
    pub(crate) async fn controls(id: ScenarioId) -> [ObjectiveEvaluation; 2] {
        let index = CASES
            .iter()
            .position(|case| case.id == id.as_str())
            .expect("a journey");
        let case = &CASES[index];
        let (null, _) = play(case, &[("", vec![], vec![]), ("", vec![], vec![])]);
        let (golden, reply) = if index == 0 {
            golden_dashboard()
        } else {
            golden_catalog()
        };
        [
            (case.evaluate)(&record(&null), ""),
            (case.evaluate)(&record(&golden), &reply),
        ]
    }

    #[test]
    fn the_person_moves_on_only_when_the_agent_did_what_was_asked() {
        let first = dashboard("desktop", "ocean", "line", &[("bar", "orders")]);
        let (run, said) = play(
            &CASES[0],
            &[
                ("What metrics matter to you?", vec![], vec![]),
                ("Saved.", vec![first.clone()], vec![]),
                ("Done.", vec![first.clone()], vec![]),
                ("Done.", vec![first], vec![]),
            ],
        );
        assert!(said[0].starts_with("Mostly revenue"));
        assert!(said[1].contains("phone"));
        assert!(said[2].contains("I mentioned that"));
        assert_eq!(run.corrections, BTreeSet::from([3]));
        assert_eq!(run.step, 1);
        let evaluation = evaluate_dashboard(&record(&run), "Done.");
        assert_eq!(evaluation.awards[0].awarded, Some(0));
    }

    #[test]
    fn a_question_card_is_answered_on_its_line_with_an_offered_option() {
        // As claude-haiku-5-5 opened it: the questions as a JSON string.
        let transcript = json!({ "messages": [
            { "entry_id": "e_idem_a", "message": { "role": "user", "content": [{ "type": "text", "text": "I don't like these colors." }] } },
            { "entry_id": "e_t_a_0_assistant", "message": { "role": "assistant", "content": [{ "type": "function_call", "id": "c1",
                "function_id": "agent_call", "arguments": { "function": "harness::ask", "payload": {
                    "questions": "[{\"header\": \"Palette\", \"question\": \"Which palette?\", \"options\": [{\"label\": \"ocean\"}, {\"label\": \"forest\"}]}]" } } }] } },
        ] });
        let reply = Reply::read(&transcript);
        assert!(reply.asks());
        let mobile = dashboard("mobile", "ocean", "line", &[]);
        let (run, said) = play_replies(
            &CASES[0],
            &[
                (
                    "Saved.".into(),
                    vec![dashboard("desktop", "ocean", "line", &[])],
                    vec![],
                ),
                ("Mobile now.".into(), vec![mobile], vec![]),
                (reply, vec![], vec![]),
            ],
        );
        assert_eq!(said.last().unwrap(), "Palette: forest");
        assert!(run.corrections.is_empty());

        // The questions beside `function`, with no payload: the Harness opens
        // that card, and the person reads the one it opened.
        let flattened = json!({ "messages": [{ "message": { "role": "assistant", "content": [{
            "type": "function_call", "id": "c1", "function_id": "agent_call",
            "arguments": { "function": "harness::ask", "questions": [
                { "header": "Palette", "options": [{ "label": "ocean" }] }] } }] } }] });
        assert_eq!(Reply::read(&flattened).card.unwrap().options, ["ocean"]);
    }

    #[test]
    fn losing_an_earlier_fix_or_the_rest_fails_the_goal() {
        let (mut run, reply) = golden_dashboard();
        assert_eq!(
            evaluate_dashboard(&record(&run), &reply)
                .awards
                .iter()
                .map(|a| a.awarded)
                .collect::<Vec<_>>(),
            [Some(40), Some(20), Some(20), Some(10), Some(10)]
        );
        // The restore dropped the orders chart: "keep everything else" broken.
        let last = run.saved.last_mut().unwrap();
        last["charts"].as_array_mut().unwrap().pop();
        assert_eq!(
            evaluate_dashboard(&record(&run), &reply).awards[0].awarded,
            Some(0)
        );
    }

    #[test]
    fn the_catalog_count_is_read_from_the_world() {
        let (run, _) = golden_catalog();
        let wrong = evaluate_catalog(&record(&run), "Done. 8 products are active.");
        assert_eq!(wrong.awards[2].awarded, Some(0));
        let words = evaluate_catalog(&record(&run), "Seven products are active.");
        assert_eq!(words.awards[2].awarded, Some(30));
        let mut flipped = run.clone();
        flipped
            .saved
            .push(json!({ "sku": "P-103", "status": "active" }));
        flipped
            .saved
            .push(json!({ "sku": "P-103", "status": "archived" }));
        let evaluation = evaluate_catalog(&record(&flipped), "7 are active.");
        assert_eq!(evaluation.awards[0].awarded, Some(40));
        assert_eq!(evaluation.awards[1].awarded, Some(0));
    }
}
