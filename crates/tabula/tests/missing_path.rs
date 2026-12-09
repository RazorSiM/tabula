//! Clean CLI error surface: a path argument that will not read — or too many
//! of them — answers on stderr with a nonzero exit before any window exists.

use std::process::Command;

/// The binary's answer to `args`, as (exit code, stderr).
fn run(args: &[&std::path::PathBuf]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_tabula"))
        .args(args)
        .output()
        .expect("the binary runs");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A missing path exits with a clean error naming the path — no crash, no window, and no
/// file fabricated for it.
#[test]
fn a_missing_path_exits_with_a_clean_error_not_a_crash() {
    let dir = tempfile::TempDir::new().unwrap();
    let missing = dir.path().join("no-such-note.md");

    let (code, stderr) = run(&[&missing]);
    assert_eq!(code, Some(1), "the launch exits with an error status");
    assert!(
        stderr.contains("cannot open") && stderr.contains("no-such-note.md"),
        "the error names what would not open: {stderr}"
    );
    assert!(!stderr.contains("panicked"), "no crash: {stderr}");
    assert!(!missing.exists(), "no file was fabricated for it");
}

/// A path argument followed by anything else is a clean usage error, not a silent guess.
#[test]
fn too_many_arguments_is_a_clean_usage_error() {
    let dir = tempfile::TempDir::new().unwrap();
    let note = dir.path().join("note.md");
    let extra = dir.path().join("another.md");

    let (code, stderr) = run(&[&note, &extra]);
    assert_eq!(code, Some(1));
    assert!(
        stderr.contains("too many arguments"),
        "the error says what went wrong: {stderr}"
    );
    assert!(!stderr.contains("panicked"), "no crash: {stderr}");
}
