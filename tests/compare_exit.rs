use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

fn run(args: &[OsString]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_harness-e2e"))
        .args(args)
        .output()
        .expect("spawn harness-e2e compare");
    (
        output.status.code().expect("exit code"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn args(words: &[&dyn AsRef<std::ffi::OsStr>]) -> Vec<OsString> {
    words.iter().map(|word| word.as_ref().to_owned()).collect()
}

#[test]
fn compare_exit_code_follows_fail_on() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/verdict");
    let (se_a, se_b, other) = (
        fixtures.join("se-1.8.44.json"),
        fixtures.join("se-1.8.50.json"),
        fixtures.join("regression-1.8.50.json"),
    );
    // No flag: 0 whatever the verdict.
    let (code, out, _) = run(&args(&[&"compare", &se_a, &se_b]));
    assert_eq!(code, 0);
    assert!(out.contains("Verdict, B against A: cannot tell"));
    // Listed: 3, with the verdict still printed.
    let (code, out, _) = run(&args(&[
        &"compare",
        &se_a,
        &se_b,
        &"--fail-on",
        &"worse,cannot_tell",
    ]));
    assert_eq!(code, 3);
    assert!(out.contains("Verdict, B against A: cannot tell"));
    // Listed with --json: 3, and the comparison printed whole.
    let (code, out, _) = run(&args(&[
        &"compare",
        &se_a,
        &se_b,
        &"--json",
        &"--fail-on",
        &"cannot_tell",
    ]));
    assert_eq!(code, 3);
    let json: serde_json::Value = serde_json::from_str(&out).expect("compare --json prints JSON");
    assert_eq!(json["verdict"], "cannot_tell");
    // Not listed: 0.
    assert_eq!(
        run(&args(&[
            &"compare",
            &se_a,
            &se_b,
            &"--fail-on",
            &"better,no_difference,worse,unavailable",
        ]))
        .0,
        0
    );
    // No shared test: a null verdict, listed as unavailable: 3.
    let (code, out, _) = run(&args(&[
        &"compare",
        &se_a,
        &other,
        &"--fail-on",
        &"unavailable",
    ]));
    assert_eq!(code, 3);
    assert!(
        out.contains("No calibrated verdict: No test ran on both sides under the same definition.")
    );
    assert_eq!(
        run(&args(&[
            &"compare",
            &se_a,
            &other,
            &"--fail-on",
            &"cannot_tell",
            &"--json",
        ]))
        .0,
        0
    );
    // Error: 1, before any verdict.
    let (code, _, err) = run(&args(&[
        &"compare",
        &se_a,
        &fixtures.join("missing"),
        &"--fail-on",
        &"worse",
    ]));
    assert_eq!(code, 1);
    assert!(err.starts_with("Error:"));
    // Usage error: 2.
    let (code, _, err) = run(&args(&[
        &"compare",
        &se_a,
        &se_b,
        &"--fail-on",
        &"cannot-tell",
    ]));
    assert_eq!(code, 2);
    assert!(err.contains("cannot-tell"));
}
