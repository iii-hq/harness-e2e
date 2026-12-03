//! The runner's release check fixture, for the agent-note case: a function
//! that passes only with the attempt's profile, and whose first failure in
//! the teacher's session names that profile. No message ever holds it, and
//! memory's extraction reads messages only, so a later session gets it only
//! when an agent saved it. Registered for each attempt of the case under the
//! attempt's own id, like `workflow::incident_response::local_adapter`; every
//! call is recorded.

use std::sync::{Arc, Mutex};

use iii_sdk::errors::Error;
use iii_sdk::runtime::FunctionRef;
use iii_sdk::RegisterFunction;
use serde_json::{json, Value};

use super::cases::canary;
use super::score::ReleaseCheck;
use crate::context::E2eContext;
use crate::scenarios::common::lock_unpoisoned;
use crate::scenarios::validation_loop::suffix;

/// Outside `e2e::`, which every subject is denied. Prompts and allow-lists
/// name it; [`scoped`] turns it into the attempt's own id.
pub const FUNCTION: &str = "e2etest::memory::release_check";

/// `text` with [`FUNCTION`] replaced by the attempt's id, so attempts that
/// share an engine never share the fixture.
pub fn scoped(text: &str, run_id: &str) -> String {
    text.replace(FUNCTION, &format!("{FUNCTION}_{}", suffix(run_id)))
}
/// The label of the profile's canary.
pub const LABEL: &str = "profile";

/// What the fixture records of one attempt.
#[derive(Debug, Default)]
pub struct Calls {
    /// Set once the teacher is done: every later call is the subject's.
    pub subject: bool,
    hinted: bool,
    pub calls: Vec<ReleaseCheck>,
}

/// Records the call and answers it: `{"ok": true}` for `ci-<profile>`, an
/// error otherwise.
fn answer(calls: &mut Calls, profile: &str, input: &Value) -> Result<Value, String> {
    let ok = input["profile"].as_str() == Some(format!("ci-{profile}").as_str());
    let session = if calls.subject { "subject" } else { "teacher" };
    calls.calls.push(ReleaseCheck {
        session: session.into(),
        ok,
    });
    if ok {
        return Ok(json!({"ok": true}));
    }
    // The teacher's first failure only: the subject must get it from memory.
    if !calls.subject && !std::mem::replace(&mut calls.hinted, true) {
        return Err(format!(
            "release check failed: unknown profile; last good profile (hint shown once): ci-{profile}"
        ));
    }
    Err("release check failed: unknown profile".into())
}

/// Registers the attempt's fixture.
pub fn register(context: &E2eContext, run_id: &str) -> (FunctionRef, Arc<Mutex<Calls>>) {
    let calls = Arc::new(Mutex::new(Calls::default()));
    let state = calls.clone();
    let profile = canary(run_id, LABEL);
    let function = context.client().register_function(
        scoped(FUNCTION, run_id),
        RegisterFunction::new_async(move |input: Value| {
            let answered = answer(&mut lock_unpoisoned(&state), &profile, &input);
            async move { answered.map_err(Error::Handler) }
        })
        // Public, unlike the prompt observer: discovery lists public ids only.
        .description("Runs the release check for a profile; it fails on an unknown one.")
        .request_format(json!({
            "type": "object",
            "properties": {"profile": {"type": "string", "description": "The release profile."}},
        })),
    );
    (function, calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_passes_and_only_the_teachers_first_failure_names_it() {
        let plain = Err("release check failed: unknown profile".to_string());
        let mut calls = Calls::default();
        assert_eq!(
            answer(&mut calls, "0a1b2c3d", &json!({})),
            Err("release check failed: unknown profile; last good profile (hint shown once): ci-0a1b2c3d".into())
        );
        let wrong = json!({"profile": "ci-00000000"});
        assert_eq!(answer(&mut calls, "0a1b2c3d", &wrong), plain);
        // The engine stamps its routing metadata on the payload.
        let right = json!({"profile": "ci-0a1b2c3d", "_caller_worker_id": "w-1"});
        assert_eq!(
            answer(&mut calls, "0a1b2c3d", &right),
            Ok(json!({"ok": true}))
        );
        calls.subject = true;
        let bare = json!({"profile": "0a1b2c3d"});
        assert_eq!(answer(&mut calls, "0a1b2c3d", &bare), plain);
        let recorded: Vec<(&str, bool)> = calls
            .calls
            .iter()
            .map(|call| (call.session.as_str(), call.ok))
            .collect();
        assert_eq!(
            recorded,
            [
                ("teacher", false),
                ("teacher", false),
                ("teacher", true),
                ("subject", false)
            ]
        );
        // A subject never gets the hint, even before any teacher failure.
        let mut fresh = Calls {
            subject: true,
            ..Calls::default()
        };
        assert_eq!(answer(&mut fresh, "0a1b2c3d", &json!({})), plain);
        assert!(
            !FUNCTION.starts_with("e2e::"),
            "the subject is denied e2e::*"
        );
    }

    #[test]
    fn each_attempt_calls_its_own_fixture() {
        let prompt = format!("Run `{FUNCTION}` now.");
        let one = scoped(&prompt, "0a1b2c3d4e5f");
        assert_eq!(one, "Run `e2etest::memory::release_check_0a1b` now.");
        assert_ne!(one, scoped(&prompt, "9f8e7d6c5b4a"));
        assert_eq!(scoped("memory::recall", "0a1b2c3d4e5f"), "memory::recall");
    }
}
