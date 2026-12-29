//! Exercise the shipped binary and check the stdout/stderr contract.
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn cli(args: &[&str], input: &str) -> Output {
    let binary = env!("CARGO_BIN_EXE_ascent-interpreter");
    #[cfg(target_arch = "aarch64")]
    let mut cmd = match std::env::var_os("ASCENT_ARM64_RUNNER") {
        Some(runner) => {
            let mut cmd = Command::new(runner);
            cmd.arg(binary);
            cmd
        }
        None => Command::new(binary),
    };
    #[cfg(not(target_arch = "aarch64"))]
    let mut cmd = Command::new(binary);
    let mut child = cmd
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn usage_errors_are_explicit() {
    for args in [&["--invalid"][..], &["--max-iterations", "-3"], &["a", "b"]] {
        let output = cli(args, "");
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Usage:"));
    }
}

#[test]
fn file_and_iteration_limit() {
    let output = cli(&["examples/paths.dl"], "");
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(String::from_utf8_lossy(&output.stdout).contains("path (6 tuples)"));
    assert!(output.stderr.is_empty());
    let output = cli(&["--max-iterations", "0", "examples/paths.dl"], "");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("iteration limit exceeded"));
}

#[cfg(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn jit_stats_and_repl_rebuild() {
    let reference = cli(&["examples/paths.dl"], "");
    let output = cli(&["--jit-stats", "examples/paths.dl"], "");
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, reference.stdout);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostics.contains("cache_hits=") && !diagnostics.contains("compiled=0"),
        "{diagnostics}"
    );
    let repl = cli(
        &["--jit"],
        "relation input(i32);\nrelation out(i32);\ninput(1);\nout(x) <-- input(x);\ninput(2);\n:undo\n:jit\n:query out\n:quit\n",
    );
    assert!(repl.status.success());
    assert!(String::from_utf8_lossy(&repl.stdout).contains("out (1 tuple)"));
    assert!(String::from_utf8_lossy(&repl.stderr).contains("compiled=1"));
}

#[cfg(not(all(
    feature = "jit-asm",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
#[test]
fn unavailable_jit_fails_before_running_the_file() {
    let output = cli(&["--jit", "examples/paths.dl"], "");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("JIT unavailable"));
}

#[test]
fn cooperative_timeout_controls_exit_status() {
    for invalid in ["-1", "18446744073709551616", "NaN"] {
        assert_eq!(cli(&["--timeout-ms", invalid], "").status.code(), Some(2));
    }
    let output = cli(&["--timeout-ms", "0", "examples/paths.dl"], "");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("evaluation timeout"));
    assert!(
        cli(&["--timeout-ms", "60000", "examples/paths.dl"], "")
            .status
            .success()
    );
}

#[test]
fn profile_is_opt_in_and_preserves_stdout() {
    let reference = cli(&["examples/paths.dl"], "");
    let output = cli(&["--profile", "examples/paths.dl"], "");
    assert!(output.status.success());
    assert_eq!(reference.stdout, output.stdout);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostics.contains("profile strata="));
    assert!(diagnostics.contains("path=Interpreter"));
    assert!(diagnostics.contains("attempts="));
    assert!(diagnostics.contains("elapsed_ns="));
}

#[test]
fn worker_options_and_phase_timings() {
    for arg in ["0", "33", "invalid"] {
        assert_eq!(cli(&["--join-workers", arg], "").status.code(), Some(2));
    }
    let output = cli(
        &[
            "--join-workers",
            "2",
            "--no-compact-joins",
            "--profile",
            "examples/paths.dl",
        ],
        "",
    );
    assert!(output.status.success());
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostics.contains("compact_joins=0"));
    assert!(
        diagnostics
            .contains("packed_views=0 parallel_slots=0 peak_partition_slots=0 pruned_probes=0")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("parallel_slots"));
    #[cfg(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        let native = cli(&["--jit-stats", "--profile", "examples/paths.dl"], "");
        assert!(native.status.success());
        let stderr = String::from_utf8_lossy(&native.stderr);
        for key in [
            "emitted_buffers=2",
            "prepare_ns=",
            "setup_ns=",
            "execute_ns=",
        ] {
            assert!(stderr.contains(key), "{stderr}");
        }
    }
}

#[test]
fn review_errors_do_not_print_partial_program_results() {
    for (args, message) in [
        (vec!["fuzz/seeds/macro_body"], "input!"),
        (vec!["fuzz/seeds/macro_head"], "emit!"),
        (vec!["--max-rows", "8", "examples/paths.dl"], "8 rows"),
        (vec!["--max-bytes", "0", "examples/paths.dl"], "0 bytes"),
        (
            vec!["--checked-arithmetic", "tests/support/overflow.dl"],
            "integer overflow",
        ),
    ] {
        let out = cli(&args, "");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(err.contains(message), "{err}");
        assert!(out.stdout.is_empty());
    }
    for flag in ["--max-rows", "--max-bytes"] {
        assert_eq!(cli(&[flag, "-1"], "").status.code(), Some(2));
    }
    assert!(
        cli(&["--max-rows", "9", "examples/paths.dl"], "")
            .status
            .success()
    );
}

#[test]
fn repl_restores_last_accepted_program_after_limit_error() {
    let out = cli(
        &["--max-rows", "1"],
        "relation a(i32);\na(1);\na(2);\n:source\n:dump\n:quit\n",
    );
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("relation budget exceeded"));
    assert!(stdout.contains("(1)"));
    assert!(!stdout.contains("(2)") && !stderr.contains("a(2);"));
}

#[test]
fn explicit_extensions_control_cli_and_repl() {
    let args = [
        "--layer-workers",
        "2",
        "--profile",
        "--expand-macros",
        "examples/macros.dl",
    ];
    let run = cli(&args, "");
    assert!(run.status.success());
    assert!(String::from_utf8_lossy(&run.stdout).contains("mirror (2 tuples)"));
    assert!(String::from_utf8_lossy(&run.stderr).contains("parallel_strata=0"));
    let serial = cli(&["--no-compact-joins", "examples/shared.dl"], "");
    let parallel = cli(
        &["--profile", "--layer-workers", "4", "examples/shared.dl"],
        "",
    );
    assert!(serial.status.success() && parallel.status.success());
    assert_eq!(serial.stdout, parallel.stdout);
    let diagnostics = String::from_utf8_lossy(&parallel.stderr);
    assert!(
        diagnostics.contains("parallel_strata=4 peak_layer_workers=4 layer_capacity_fallbacks=0")
    );
    assert!(diagnostics.contains("adjacency_builds=1 adjacency_reuses=3 snapshot_reuses=6"));
    assert!(diagnostics.contains("pruned_probes=4084"));
    let run = cli(
        &["--expand-macros"],
        "relation a(i32);\nmacro m($x: expr) { a($x) }\nm!(5);\n:query a(_)\n:quit\n",
    );
    assert!(run.status.success());
    assert!(String::from_utf8_lossy(&run.stdout).contains("(5)"));
    for value in ["0", "33", "-1", "x"] {
        let run = cli(&["--layer-workers", value, "examples/paths.dl"], "");
        assert_eq!(run.status.code(), Some(2));
        assert!(run.stdout.is_empty());
    }
}

#[test]
fn segment_controls_preserve_outputs_and_diagnostics() {
    for args in [
        &["--jit-workers", "33"][..],
        &["--jit-segment-rules", "0"],
        &["--jit-segment-rules", "257"],
        &["--no-segments", "--jit-workers", "2"],
    ] {
        let out = cli(args, "");
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    }
    let split = cli(
        &[
            "--jit-stats",
            "--jit-segment-rules",
            "1",
            "--jit-workers",
            "2",
            "examples/paths.dl",
        ],
        "",
    );
    let whole = cli(&["--jit-stats", "--no-segments", "examples/paths.dl"], "");
    if cfg!(all(
        feature = "jit-asm",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )) {
        assert!(split.status.success() && whole.status.success());
        assert_eq!(split.stdout, whole.stdout);
        let diagnostics = String::from_utf8_lossy(&split.stderr);
        assert!(diagnostics.contains("segmented_strata=2"), "{diagnostics}");
        assert!(diagnostics.contains("segments_compiled=2"));
        let session = cli(
            &["--jit-segment-rules", "1", "--jit-workers", "2"],
            "relation a(i32);\nrelation b(i32);\na(1);\nb(x) <-- a(x);\na(2);\n:jit\n:quit\n",
        );
        assert!(session.status.success());
        let report = String::from_utf8_lossy(&session.stderr);
        assert!(
            report.contains("segment_hits=1 segments_compiled=0"),
            "{report}"
        );
        assert!(!String::from_utf8_lossy(&whole.stderr).contains("segmented_strata="));
    } else {
        assert!(!split.status.success() && !whole.status.success());
    }
}
