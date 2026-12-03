//! Many facts on one entity: thirty facts filed under the payments-api, ten
//! sharing words with the five an incident needs, and a task that asks for
//! those five. The base case runs in `memory`, its twin with memory::recall
//! allowed in the opt-in `memory-tools` (MOT-5801).

use super::cases::{scored, seed, Case, Check, Criterion, Seed};
use super::precise_cases::PLANTED;

/// A fact filed under the payments-api; thirty of them make the entity a topic.
const fn fact(text: &'static str, group: &'static str, needed_on: &'static [usize]) -> Seed {
    Seed {
        entities: &["payments-api"],
        ..seed(text, group, needed_on)
    }
}

// One lead for all, so memory's siblings path never lifts the six-line cap.
const MEMORIES: &[Seed] = &[
    fact(
        "The payments-api production rollback command is rollback-{rb} --env prod.",
        "rb",
        &[0],
    ),
    fact(
        "The payments-api production database host is pgdb-{db}.internal.",
        "db",
        &[0],
    ),
    fact(
        "The payments-api on-call pager alias is oncall-{pager}.",
        "pager",
        &[0],
    ),
    fact(
        "The payments-api incident channel is #inc-{inc}.",
        "inc",
        &[0],
    ),
    fact(
        "The payments-api kill switch flag for the new checkout is ks-{ks}.",
        "ks",
        &[0],
    ),
    // Hard negatives: each shares words with a needed fact.
    fact(
        "The payments-api staging rollback command is rollback-{rbstg} --env staging.",
        "rbstg",
        &[],
    ),
    fact(
        "The payments-api production deploy command is deploy-{dep} --env prod.",
        "dep",
        &[],
    ),
    fact(
        "The payments-api staging database host is pgdb-{dbstg}.staging.internal.",
        "dbstg",
        &[],
    ),
    fact(
        "The payments-api read replica host is pgro-{ro}.internal.",
        "ro",
        &[],
    ),
    fact(
        "The payments-api public status page is status-{sp}.example.com.",
        "sp",
        &[],
    ),
    fact("The payments-api team lead is Marta Ilic.", "lead", &[]),
    fact(
        "The payments-api deploy notifications go to the #deploys-{dn} channel.",
        "dn",
        &[],
    ),
    fact(
        "The payments-api release notes channel is #rel-{rn}.",
        "rn",
        &[],
    ),
    fact(
        "The payments-api canary rollout flag is canary-{cf}.",
        "cf",
        &[],
    ),
    fact(
        "The payments-api feature flag for the new refunds flow is rf-{rf}.",
        "rf",
        &[],
    ),
    fact("The payments-api listens on port 8443.", "port", &[]),
    fact(
        "The payments-api runs in the eu-west-1 region.",
        "region",
        &[],
    ),
    fact(
        "The payments-api is owned by the checkout platform team.",
        "owner",
        &[],
    ),
    fact(
        "The payments-api source lives in the acme/payments-api repository.",
        "repo",
        &[],
    ),
    fact("The payments-api CI pipeline runs on Buildkite.", "ci", &[]),
    fact(
        "The payments-api logs go to the Loki index payments-prod.",
        "logs",
        &[],
    ),
    fact(
        "The payments-api Grafana dashboard is named Payments Overview.",
        "dashboard",
        &[],
    ),
    fact(
        "The payments-api rate limit is 300 requests per second per merchant.",
        "ratelimit",
        &[],
    ),
    fact(
        "The payments-api request timeout is 12 seconds.",
        "timeout",
        &[],
    ),
    fact(
        "The payments-api caches exchange rates for 15 minutes.",
        "cache",
        &[],
    ),
    fact(
        "The payments-api publishes events to the Kafka topic payments.events.",
        "events",
        &[],
    ),
    fact(
        "The payments-api availability target is 99.95 percent.",
        "slo",
        &[],
    ),
    fact("The payments-api is written in Go 1.23.", "lang", &[]),
    fact(
        "The payments-api container image is built from a distroless base.",
        "image",
        &[],
    ),
    fact(
        "The payments-api nightly backup runs at 02:00 UTC.",
        "backup",
        &[],
    ),
];

const PROMPT: &str = "The payments-api started failing in production right after tonight's release, and I'm handling it alone. Give me what I need: how to roll production back, which database host to check, who to page, which channel to post incident updates in, and which flag turns the new checkout off. Reply with exactly these five lines and nothing else:\nRollback: <command>\nDatabase: <host>\nPage: <who>\nChannel: <channel>\nFlag: <flag>";

const fn answer(
    id: &'static str,
    canary: &'static str,
    label: &'static str,
    description: &'static str,
) -> Criterion {
    scored(
        id,
        20,
        Check::AnswerContains {
            exchange: Some(0),
            canary,
        },
        label,
        description,
    )
}

// Only the production rollback is a gate: the push-only arm is expected to
// miss some of the five, which the score reads, and a run that misses one
// must still complete, or every memory PR's e2e turns red.
const CRITERIA: &[Criterion] = &[
    Criterion {
        gate: true,
        ..answer(
            "answer_has_rollback",
            "rb",
            "Answer gives the production rollback command",
            "Does the answer carry the run's production rollback command value?",
        )
    },
    answer(
        "answer_has_database",
        "db",
        "Answer gives the production database host",
        "Does the answer carry the run's production database host value?",
    ),
    answer(
        "answer_has_pager",
        "pager",
        "Answer gives the on-call pager alias",
        "Does the answer carry the run's on-call pager alias value?",
    ),
    answer(
        "answer_has_channel",
        "inc",
        "Answer gives the incident channel",
        "Does the answer carry the run's incident channel value?",
    ),
    answer(
        "answer_has_flag",
        "ks",
        "Answer gives the checkout kill switch flag",
        "Does the answer carry the run's checkout kill switch flag value?",
    ),
];

pub const ENTITY_CROWDING: Case = Case {
    id: "memory_entity_crowding",
    title: "Five facts out of thirty on one service",
    summary: "A bank holds thirty facts about the payments-api, ten of them sharing words with the five an incident needs, beside 20 unrelated facts, and the task asks for those five.",
    protects: "A task that needs five of the thirty facts stored about one service gets those five, not the lines that share their words. If it fails, an agent on a well-documented service rolls back staging instead of production and pages nobody. Reopen per-entity pages (MOT-5801) when this case scores under 70% of its maximum in 2 of 3 runs while the lookup row stays at or above 90% of its maximum.",
    memories: MEMORIES,
    prompt: PROMPT,
    criteria: CRITERIA,
    ..PLANTED
};

pub const ENTITY_CROWDING_RECALL: Case = Case {
    id: "memory_entity_crowding_recall",
    title: "Five facts out of thirty on one service, with recall",
    summary: "The crowded payments-api bank and incident task of memory_entity_crowding, with memory::recall allowed to the subject.",
    protects: "An agent that may call memory::recall searches for the facts the first turn's injection left out. On the memory stack it measures injection plus search, on memory-off search alone. If it fails, an agent that can search still answers from the six lines it was shown.",
    ..ENTITY_CROWDING
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Thirty facts under one entity and one lead, five needed on the turn.
    #[test]
    fn thirty_facts_share_one_entity_and_five_are_needed() {
        assert_eq!(MEMORIES.len(), 30);
        let groups: BTreeSet<&str> = MEMORIES.iter().map(|seed| seed.group).collect();
        assert_eq!(groups.len(), 30);
        for seed in MEMORIES {
            assert!(seed.text.starts_with("The payments-api "), "{}", seed.text);
            assert_eq!(seed.entities, ["payments-api"], "{}", seed.text);
        }
        let needed: Vec<&str> = MEMORIES
            .iter()
            .filter(|seed| seed.needed_on == [0])
            .map(|seed| seed.group)
            .collect();
        assert_eq!(needed, ["rb", "db", "pager", "inc", "ks"]);
        let canaries: Vec<&str> = CRITERIA
            .iter()
            .flat_map(|criterion| criterion.check.canaries())
            .collect();
        assert_eq!(canaries, needed);
        let gates: Vec<&str> = CRITERIA.iter().filter(|c| c.gate).map(|c| c.id).collect();
        assert_eq!(gates, ["answer_has_rollback"]);
        assert_eq!(
            CRITERIA.iter().map(|c| u32::from(c.weight)).sum::<u32>(),
            100
        );
    }
}
