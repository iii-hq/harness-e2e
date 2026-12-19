//! What the scenarios that hand a session a generated workspace on the
//! runner's host share: the workspace and its runner-only siblings under the
//! run directory, their guarded removal, a bounded command runner, the one
//! commit a workspace starts from, and the diff a session left since it. Not a
//! scenario.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::validation_loop::suffix;
use super::{
    ArtifactExpectation, CapturedDeliverable, CapturedDeliverableContent, ProvenanceEvidence,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// The most of a workspace diff a capture keeps.
const MAX_DIFF: u64 = 1 << 20;
const DIFF_KIND: &str = "workspace_diff";
/// The runner's variables a command keeps: none of its secrets, and no
/// `PYTHON*` or `GIT_*` setting of the host changes what the command does.
const KEPT_ENV: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE"];
/// The most of each output stream kept, from its end: far more than any
/// report, and a runaway writer cannot fill the runner's memory.
const MAX_OUTPUT: usize = 8 << 20;
/// How long the output is still read once the command has ended: a process
/// it left behind may hold its pipes open.
const OUTPUT_GRACE: Duration = Duration::from_secs(5);

/// The folder under the run directory (`HARNESS_E2E_RUN_DIR`, else the temp
/// dir) that holds one scenario's attempts.
#[derive(Debug, Clone, Copy)]
pub(super) struct HostFolder(pub &'static str);

impl HostFolder {
    fn parent(self) -> PathBuf {
        std::env::var_os("HARNESS_E2E_RUN_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(self.0)
    }

    /// The session's filesystem root.
    pub(super) fn workspace(self, run_id: &str) -> PathBuf {
        self.parent().join(suffix(run_id))
    }

    /// `<suffix>-<role>`: a runner-only folder beside the workspace, outside
    /// the session's root.
    pub(super) fn sibling(self, run_id: &str, role: &str) -> PathBuf {
        self.parent().join(format!("{}-{role}", suffix(run_id)))
    }

    /// Removes a workspace or a sibling of this folder, and refuses any other path.
    pub(super) fn remove(self, root: &Path) -> Result<()> {
        let parent = self.parent();
        if root.parent() != Some(parent.as_path()) {
            bail!(
                "refusing workspace operation outside {}: {}",
                parent.display(),
                root.display()
            );
        }
        let Some(leaf) = root.file_name().and_then(|leaf| leaf.to_str()) else {
            bail!("workspace root has no UTF-8 leaf: {}", root.display());
        };
        if leaf.is_empty()
            || !leaf
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            bail!("workspace root leaf is unsafe: {leaf:?}");
        }
        let Ok(metadata) = fs::symlink_metadata(root) else {
            return Ok(());
        };
        if metadata.file_type().is_symlink() || metadata.is_file() {
            fs::remove_file(root)
                .with_context(|| format!("failed removing workspace link {}", root.display()))
        } else {
            fs::remove_dir_all(root)
                .with_context(|| format!("failed removing workspace {}", root.display()))
        }
    }
}

/// A path as a command argument.
pub(super) fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("path is not UTF-8: {}", path.display()))
}

#[derive(Debug)]
pub(super) struct Outcome {
    /// `None` when the command outlived its timeout and was killed.
    pub status: Option<ExitStatus>,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    pub(super) fn success(&self) -> bool {
        self.status.is_some_and(|status| status.success())
    }

    /// How the command ended, with the end of its error output.
    pub(super) fn failure(&self) -> String {
        let ended = match self.status {
            Some(status) => status.to_string(),
            None => "timed out".to_string(),
        };
        format!("{ended}: {}", tail(&self.stderr, 2_000))
    }
}

/// Runs `program` in `cwd` with `env` added to the kept variables and `stdin`
/// piped in, and kills it once it outlives `timeout`. Fails only when the
/// program cannot be started.
pub(super) async fn run(
    program: &str,
    args: &[&str],
    cwd: &Path,
    env: &[(&str, &str)],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<Outcome> {
    let kept = (KEPT_ENV.iter()).filter_map(|key| Some((key, std::env::var_os(key)?)));
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(kept)
        .envs(env.iter().copied())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("failed launching {program} in {}", cwd.display()))?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let input = input.to_vec();
        // Written beside the wait, so a child that answers before it has read
        // everything cannot block; one that never reads just loses the rest.
        tokio::spawn(async move {
            let _ = pipe.write_all(&input).await;
        });
    }
    let pipes = (child.stdout.take(), child.stderr.take());
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = {
        let mut reading = std::pin::pin!(async {
            tokio::join!(drain(pipes.0, &mut stdout), drain(pipes.1, &mut stderr));
        });
        let mut read = false;
        let waited = tokio::time::timeout(timeout, async {
            loop {
                tokio::select! {
                    status = child.wait() => break status,
                    () = &mut reading, if !read => read = true,
                }
            }
        })
        .await;
        let status = match waited {
            Ok(status) => Some(status.with_context(|| format!("failed waiting for {program}"))?),
            Err(_) => {
                let _ = child.start_kill();
                None
            }
        };
        if !read {
            let _ = tokio::time::timeout(OUTPUT_GRACE, &mut reading).await;
        }
        status
    };
    let text = |bytes: &[u8]| {
        String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(MAX_OUTPUT)..]).into_owned()
    };
    Ok(Outcome {
        status,
        stdout: text(&stdout),
        stderr: text(&stderr),
    })
}

/// Reads `pipe` to its end into `kept`, which holds at most twice
/// `MAX_OUTPUT` bytes, the newest.
async fn drain(pipe: Option<impl AsyncRead + Unpin>, kept: &mut Vec<u8>) {
    let Some(mut pipe) = pipe else {
        return;
    };
    let mut chunk = vec![0; 64 << 10];
    while let Ok(read @ 1..) = pipe.read(&mut chunk).await {
        kept.extend_from_slice(&chunk[..read]);
        if kept.len() > 2 * MAX_OUTPUT {
            kept.drain(..kept.len() - MAX_OUTPUT);
        }
    }
}

/// `floor(weight * part / whole)`, the points of a criterion paid per part.
pub(super) fn share(spec: super::assessment::AssessmentSpec, part: usize, whole: usize) -> u8 {
    (usize::from(spec.weight()) * part)
        .checked_div(whole)
        .map_or(0, |points| u8::try_from(points).unwrap_or(u8::MAX))
}

/// The last `max` bytes of `text`, cut at a character boundary.
pub(super) fn tail(text: &str, max: usize) -> &str {
    let text = text.trim();
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Makes `root` a Git repository with one commit of everything in it and
/// returns that commit. The author and dates are fixed and the host's Git
/// configuration is left out (no hook, signing or line-ending rule), so every
/// host makes the same commit.
pub(super) async fn commit_all(root: &Path, message: &str) -> Result<String> {
    const ENV: &[(&str, &str)] = &[
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_AUTHOR_NAME", "Harness E2E"),
        ("GIT_AUTHOR_EMAIL", "harness-e2e@example.invalid"),
        ("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z"),
        ("GIT_COMMITTER_NAME", "Harness E2E"),
        ("GIT_COMMITTER_EMAIL", "harness-e2e@example.invalid"),
        ("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z"),
    ];
    let mut head = String::new();
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["add", "--all"],
        &["commit", "--quiet", "--message", message],
        &["rev-parse", "HEAD"],
    ] {
        let outcome = run("git", args, root, ENV, None, GIT_TIMEOUT).await?;
        if !outcome.success() {
            bail!("git {} failed: {}", args[0], outcome.failure());
        }
        head = outcome.stdout.trim().to_string();
    }
    Ok(head)
}

/// What the session changed in `root` since `base`, the commit setup made, as
/// `git diff` prints it: new files included (`*.pyc` left out), cut at 1 MiB
/// with a note. A private index in `scratch`, read from `base`, stages the
/// files, so the workspace's own index is left alone. A diff that cannot be
/// taken is a note.
pub(super) async fn workspace_diff(root: &Path, base: Option<&str>, scratch: &Path) -> String {
    let (index, patch) = (scratch.join("diff.index"), scratch.join("diff.patch"));
    let taken = async {
        let base = base.context("setup recorded no commit")?;
        let output = format!("--output={}", utf8(&patch)?);
        let env = [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            // A workspace whose .git is gone must not reach a repository above it.
            (
                "GIT_CEILING_DIRECTORIES",
                root.parent().map_or(Ok(""), utf8)?,
            ),
            ("GIT_INDEX_FILE", utf8(&index)?),
        ];
        for args in [
            // Seeded from the base, so a tracked file the session ignores stays in the diff.
            &["read-tree", base][..],
            &["add", "--all", "--", ".", ":(exclude)*.pyc"],
            &[
                "diff",
                "--cached",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                &output,
                base,
                "--",
            ],
        ] {
            let outcome = run("git", args, root, &env, None, GIT_TIMEOUT).await?;
            if !outcome.success() {
                bail!("git {} failed: {}", args[0], outcome.failure());
            }
        }
        let size = fs::metadata(&patch)?.len();
        let mut kept = Vec::new();
        fs::File::open(&patch)?
            .take(MAX_DIFF)
            .read_to_end(&mut kept)?;
        let mut text = String::from_utf8_lossy(&kept).into_owned();
        if size > MAX_DIFF {
            text.push_str(&format!("\n[diff cut at {MAX_DIFF} of {size} bytes]\n"));
        }
        anyhow::Ok(text)
    };
    taken
        .await
        .unwrap_or_else(|error| format!("[no diff: {error:#}]\n"))
}

/// A [`workspace_diff`] as a captured deliverable.
pub(super) fn diff_deliverable(id: &str, root: &Path, diff: String) -> CapturedDeliverable {
    CapturedDeliverable {
        id: id.to_string(),
        kind: DIFF_KIND.to_string(),
        content: CapturedDeliverableContent::TextUtf8(diff),
        invariants: Vec::new(),
        provenance: vec![ProvenanceEvidence {
            kind: "filesystem_path".to_string(),
            source_id: root.display().to_string(),
            relation: "diffed_against_the_setup_commit_before_cleanup".to_string(),
        }],
    }
}

/// The contract entry of a [`diff_deliverable`].
pub(super) fn diff_artifact(id: &str) -> ArtifactExpectation {
    ArtifactExpectation {
        id: id.to_string(),
        kind: DIFF_KIND.to_string(),
        media_type: "text/x-diff; charset=utf-8".to_string(),
        schema: json!({}),
        // A lossy UTF-8 reading can triple the bytes kept.
        max_size_bytes: 4 * MAX_DIFF,
    }
}

/// The digest the fixtures' `tree_digest` prints for a folder: SHA-256 over
/// each file, in the order of its relative path's parts, as the path, NUL,
/// the bytes, NUL.
#[cfg(test)]
pub(super) fn tree_digest(root: &Path) -> Result<String> {
    let mut paths = super::common::collect_files(root)?;
    paths.sort_by(|left, right| left.split('/').cmp(right.split('/')));
    let mut bytes = Vec::new();
    for path in paths {
        bytes.extend_from_slice(path.as_bytes());
        bytes.push(0);
        bytes.extend(fs::read(root.join(&path))?);
        bytes.push(0);
    }
    Ok(crate::artifact::sha256_bytes(&bytes))
}

/// What `evaluate` decodes of `captured`, once the runner's asset validation
/// has found it well formed (schema, size, kind, provenance, invariant ids).
#[cfg(test)]
pub(super) fn captured_back<A: serde::de::DeserializeOwned>(
    case: &super::ScenarioCase,
    captured: super::CapturedDeliverable,
) -> A {
    let id = captured.id.clone();
    captured_back_from(case, vec![captured], &id)
}

/// [`captured_back`] for a capture of several deliverables, validated
/// together: decodes the one with id `id`.
#[cfg(test)]
pub(super) fn captured_back_from<A: serde::de::DeserializeOwned>(
    case: &super::ScenarioCase,
    captured: Vec<super::CapturedDeliverable>,
    id: &str,
) -> A {
    let mut checked = captured.clone();
    // A failed invariant is a finding about the delivery, not a malformed capture.
    (checked
        .iter_mut()
        .flat_map(|deliverable| &mut deliverable.invariants))
    .for_each(|invariant| invariant.passed = true);
    let limits = crate::asset::AssetCaptureLimits::default();
    let validated = crate::asset::evaluate_assets(case, checked, limits).unwrap();
    assert!(
        (validated.assessments.iter()).all(
            |assessment| assessment.outcome == crate::assessment::AssetValidationOutcome::Valid
        ),
        "{:?}",
        validated.assessments
    );
    let captured = captured
        .into_iter()
        .find(|deliverable| deliverable.id == id);
    serde_json::from_value(captured.unwrap().content.as_json().unwrap().clone()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_refuses_paths_outside_the_folder() {
        let folder = HostFolder("harness-e2e-host-workspace-test");
        // Four hex digits, all kept by `suffix`: another test process on this
        // host gets another workspace.
        let id = format!("{:04x}", std::process::id() & 0xffff);
        let root = folder.workspace(&id);
        assert_eq!(
            folder.sibling(&id, "verify").file_name().unwrap(),
            format!("{id}-verify").as_str()
        );
        for outside in [
            root.join("nested"),
            std::env::temp_dir().join(&id),
            root.parent().unwrap().join("bad leaf"),
        ] {
            assert!(folder.remove(&outside).is_err(), "{}", outside.display());
        }
        fs::create_dir_all(root.join("nested")).unwrap();
        folder.remove(&root).unwrap();
        assert!(!root.exists());
        folder.remove(&root).unwrap();
        // Only when empty: another test process may be using the folder.
        let _ = fs::remove_dir(root.parent().unwrap());
    }

    #[tokio::test]
    async fn a_command_gets_its_input_and_is_killed_at_its_timeout() {
        let here = std::env::temp_dir();
        // `cargo test` sets CARGO_MANIFEST_DIR; the command must not see it.
        let echoed = run(
            "sh",
            &[
                "-c",
                "cat; echo \"$GREETING ${CARGO_MANIFEST_DIR-unset}\" >&2",
            ],
            &here,
            &[("GREETING", "hello")],
            Some(b"piped"),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(echoed.success());
        assert_eq!(
            (echoed.stdout.as_str(), echoed.stderr.trim()),
            ("piped", "hello unset")
        );
        let slow = run(
            "sleep",
            &["30"],
            &here,
            &[],
            None,
            Duration::from_millis(200),
        )
        .await
        .unwrap();
        assert!(slow.status.is_none() && !slow.success(), "{slow:?}");
        assert!(run(
            "harness-e2e-no-such-program",
            &[],
            &here,
            &[],
            None,
            Duration::from_secs(1)
        )
        .await
        .is_err());
    }

    /// A process the command leaves holding its pipes does not turn a
    /// success into a timeout, and a flood keeps only its end.
    #[tokio::test]
    async fn output_is_bounded_and_not_held_by_a_leftover_process() {
        let here = std::env::temp_dir();
        let started = std::time::Instant::now();
        let left = run(
            "sh",
            &["-c", "sleep 30 & echo done"],
            &here,
            &[],
            None,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert!(left.success() && left.stdout.trim() == "done", "{left:?}");
        assert!(started.elapsed() < Duration::from_secs(20), "{started:?}");
        let flood = run(
            "sh",
            &["-c", "yes | head -c 20000000"],
            &here,
            &[],
            None,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert!(flood.success(), "{}", flood.failure());
        assert_eq!(flood.stdout.len(), MAX_OUTPUT);
    }

    #[test]
    fn a_tail_never_splits_a_character() {
        assert_eq!(tail(" ação ", 3), "ão");
        assert_eq!(tail("short", 100), "short");
    }

    #[tokio::test]
    async fn the_commit_is_the_same_on_every_host() {
        let temporary = tempfile::tempdir().unwrap();
        fs::write(temporary.path().join("file.txt"), "content\n").unwrap();
        commit_all(temporary.path(), "Fixture").await.unwrap();
        let head = run(
            "git",
            &["rev-parse", "HEAD"],
            temporary.path(),
            &[],
            None,
            GIT_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(
            head.stdout.trim(),
            "2bed65f3862f2288a83ac271a99340ae5b7d2bf8",
            "{head:?}"
        );
    }

    #[tokio::test]
    async fn a_diff_holds_new_files_is_cut_at_its_limit_and_leaves_the_index_alone() {
        let temporary = tempfile::tempdir().unwrap();
        let (root, scratch) = (
            temporary.path().join("root"),
            temporary.path().join("scratch"),
        );
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::write(root.join("kept.txt"), "kept\n").unwrap();
        let base = commit_all(&root, "Fixture").await.unwrap();
        fs::write(root.join("a.pyc"), "bytecode").unwrap();
        fs::write(root.join("new.txt"), "x\n".repeat(600_000)).unwrap();
        let diff = workspace_diff(&root, Some(&base), &scratch).await;
        assert!(
            diff.starts_with("diff --git a/new.txt b/new.txt\n"),
            "{}",
            tail(&diff, 200)
        );
        assert!(
            diff.ends_with("\n[diff cut at 1048576 of 1800124 bytes]\n"),
            "{}",
            tail(&diff, 200)
        );
        let status = run(
            "git",
            &["status", "--porcelain"],
            &root,
            &[],
            None,
            GIT_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(status.stdout, "?? a.pyc\n?? new.txt\n");
        assert_eq!(
            workspace_diff(&root, None, &scratch).await,
            "[no diff: setup recorded no commit]\n"
        );
    }

    #[tokio::test]
    async fn a_tracked_file_the_session_ignores_is_not_shown_deleted() {
        let temporary = tempfile::tempdir().unwrap();
        let (root, scratch) = (
            temporary.path().join("root"),
            temporary.path().join("scratch"),
        );
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::write(root.join("kept.txt"), "kept\n").unwrap();
        let base = commit_all(&root, "Fixture").await.unwrap();
        fs::write(root.join(".gitignore"), "kept.txt\n").unwrap();
        let diff = workspace_diff(&root, Some(&base), &scratch).await;
        assert!(
            diff.starts_with("diff --git a/.gitignore b/.gitignore\n"),
            "{diff}"
        );
        assert!(!diff.contains("a/kept.txt"), "{diff}");
    }
}
