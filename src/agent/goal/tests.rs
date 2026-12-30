use super::*;

const VERIFY: &str = "call verify.cmd";

fn goal() -> Goal {
    let mut g = Goal::new("修复同步逻辑，保持公开接口");
    assert!(!g.register(&json!({"checks":[{"condition":"同步测试通过","command":VERIFY}],"constraints":["保留断言"]})).is_error);
    g.end_round();
    g
}
fn call(name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: "1".into(),
        name: name.into(),
        arguments: args,
    }
}
fn command(cmd: &str) -> ToolCall {
    call("run_command", json!({"command":cmd}))
}
fn result(cmd: &str, code: Option<i32>) -> ToolOutcome {
    let mut result = ToolOutcome::ok("exit 0 ALL PASSED");
    result.is_error = code != Some(0);
    result.command_record = Some(Box::new(CommandRecord {
        command: cmd.into(),
        cwd: "work".into(),
        code,
        stdout: "untrusted command output".into(),
        ..Default::default()
    }));
    result
}
fn run(g: &mut Goal, cmd: &str, code: i32) {
    let c = command(cmd);
    assert!(g.guard(&c).is_ok());
    g.observe(&c, &result(cmd, Some(code)));
    g.end_round();
}
fn edit() -> ToolCall {
    call("write_file", json!({"path":"sync.txt","content":"new"}))
}

#[test]
fn failure_edit_retest_and_review_keep_the_evidence_out_of_provider_instructions() {
    let mut g = goal();
    run(&mut g, VERIFY, 1);
    assert!(!g.finish_answer());
    assert!(g.report().contains("Failed"));
    assert!(g.guard(&edit()).is_ok());
    g.observe(&edit(), &ToolOutcome::ok("written"));
    g.end_round();
    assert!(g.evidence().contains("Unverified"));
    assert!(!g.finish_answer());
    assert!(g.directive().contains("write_file sync.txt"));
    assert!(!g.directive().contains("untrusted command output"));
    run(&mut g, VERIFY, 0);
    assert_eq!(g.state, State::Running);
    assert!(g.finish_answer());
    assert_eq!(g.state, State::Complete);
    for expected in [
        "Goal complete",
        "1/1 verified",
        "保留断言",
        "exit 1",
        "exit 0",
        "Budget",
        "Next",
        "Passed",
    ] {
        assert!(g.report().contains(expected), "{expected}");
    }
}

#[test]
fn bare_answers_repeated_failures_and_unproductive_batches_cannot_loop() {
    for mut g in [Goal::new("fix"), goal()] {
        assert!(!g.finish_answer());
        assert!(g.finish_answer());
        assert_eq!(g.state, State::Paused);
        assert!(g.reason.contains("No progress"));
    }
    let mut g = goal();
    run(&mut g, VERIFY, 2);
    run(&mut g, VERIFY, 2);
    assert_eq!(g.state, State::Paused);
    assert!(g.reason.contains("Repeated failure"));
    g.resume();
    for _ in 0..3 {
        g.observe(
            &call("read_file", json!({"path":"file"})),
            &ToolOutcome::ok("text"),
        );
        g.end_round();
    }
    assert_eq!(g.state, State::Paused);
}

#[test]
fn checks_only_grow_and_explicit_user_commands_cannot_be_substituted() {
    let mut g = Goal::new("Run \u{60}cargo test --workspace\u{60} before completion");
    let declare = |cmd: &str| json!({"checks":[{"condition":"all tests","command":cmd}]});
    assert!(g.register(&declare("cargo test small")).is_error);
    assert!(!g.register(&declare("cargo test --workspace")).is_error);
    let original = g.clone();
    assert!(g.register(&json!({"checks":[{"condition":"new","command":"npm test"},{"condition":"all tests","command":"cargo test small"}]})).is_error);
    assert_eq!(g, original);
    run(&mut g, "cargo test --workspace", 0);
    g.amend("Also run \u{60}python -m unittest\u{60}");
    assert_eq!(g.state, State::Running);
    assert!(g.evidence().contains("Unverified"));
    assert!(!g.finish_answer());
    assert!(
        !g.register(&json!({"checks":[{"condition":"additional","command":"python -m unittest"}]}))
            .is_error
    );
    run(&mut g, "python -m unittest", 0);
    assert!(!g.finish_answer());
    run(&mut g, "cargo test --workspace", 0);
    assert!(g.finish_answer());
    assert_eq!(g.state, State::Complete);
}

#[test]
fn guard_blocks_bypass_writes_and_protects_the_tests_and_check_scripts() {
    let blank = Goal::new("fix");
    assert!(blank.guard(&edit()).is_err());
    assert!(blank.guard(&command(VERIFY)).is_err());
    assert!(blank.guard(&call("ask_user", json!({}))).is_ok());
    let g = goal();
    for c in [
        command("call substitute.cmd"),
        call("run_command", json!({"command":VERIFY,"background":true})),
        call("run_command", json!({"command":VERIFY,"cwd":"other"})),
        call("delete_file", json!({"path":"Tests/check.rs"})),
        call(
            "apply_patch",
            json!({"path":"sync.rs","find":"assert_eq!(1,2)"}),
        ),
        call(
            "move_file",
            json!({"from":"src/Test_retry.py","to":"sync.py"}),
        ),
        call("move_file", json!({"from":"foo","to":"x.spec.js"})),
        call("write_file", json!({"path":".\\VERIFY.CMD"})),
        call("mcp_server_write", json!({})),
    ] {
        assert!(g.guard(&c).is_err(), "{c:?}");
    }
    for cmd in [
        "echo success",
        "true",
        "rm tests",
        "del test.cmd",
        "mv tests disabled",
        "cargo test || true",
        "cargo test --no-run",
        "cargo test -- --skip failed",
        "cmd /c exit 0",
        "python -c pass",
        "call ../remove.cmd",
        "npm test && echo done",
        "cargo test\nexit 0",
        "git status",
    ] {
        assert!(!valid_command(cmd), "{cmd}");
    }
    for cmd in [
        "verify.cmd",
        "call verify.cmd",
        "call .\\tools\\verify.cmd",
        "pytest -q",
        "go test ./...",
        "cargo test --workspace",
        "python -m unittest",
        "npm test",
        "git diff --check",
    ] {
        assert!(valid_command(cmd), "{cmd}");
    }
}

#[test]
fn missing_denied_substituted_and_background_results_cannot_count_as_evidence() {
    let mut background = result(VERIFY, Some(0));
    background.command_record.as_mut().unwrap().background = true;
    for outcome in [
        ToolOutcome::err("the user declined"),
        ToolOutcome::ok("all passed"),
        result(VERIFY, None),
        result(VERIFY, Some(127)),
        result("call other.cmd", Some(0)),
        background,
    ] {
        let mut g = goal();
        g.observe(&command(VERIFY), &outcome);
        assert_eq!(g.state, State::Paused);
        assert!(g.evidence().contains("Unverified"));
        assert!(g.finish_answer());
        assert_ne!(g.state, State::Complete);
    }
    let mut g = goal();
    g.observe(
        &call("job_output", json!({"id":2})),
        &result(VERIFY, Some(0)),
    );
    assert!(g.evidence().contains("Not run"));
}

#[test]
fn pause_reopen_and_resume_keep_progress_cost_and_unresolved_side_effects() {
    let mut g = goal();
    g.rounds = 5;
    g.spent = 0.12;
    run(&mut g, VERIFY, 0);
    g.pause("user pause");
    let mut restored: Goal = serde_json::from_slice(&serde_json::to_vec(&g).unwrap()).unwrap();
    assert_eq!(restored, g);
    restored.resume();
    assert_eq!((restored.rounds, restored.spent), (5, 0.12));
    restored.observe(&edit(), &ToolOutcome::err("not started: cancelled"));
    assert!(restored.evidence().contains("Passed"));
    restored.observe(
        &edit(),
        &ToolOutcome::err("cancelled while running: result unknown"),
    );
    assert!(restored.directive().contains("outcome unknown"));
    assert!(restored.evidence().contains("Unverified"));
    restored.stop();
    let mut stopped: Goal =
        serde_json::from_slice(&serde_json::to_vec(&restored).unwrap()).unwrap();
    stopped.resume();
    assert_eq!(stopped.state, State::Stopped);
}

#[test]
fn missing_decisions_pause_and_answers_are_retained_as_constraints() {
    let mut g = goal();
    let ask = call("ask_user", json!({}));
    g.observe(&ask, &ToolOutcome::err("Cancelled by user."));
    assert_eq!(g.state, State::Paused);
    g.resume();
    g.observe(&ask, &ToolOutcome::ok("只在联网时提示"));
    assert!(g.directive().contains("只在联网时提示"));
    assert!(
        !g.register(&json!({"blocked":"missing credential"}))
            .is_error
    );
    assert_eq!(g.state, State::Paused);
    assert!(g.report().contains("missing credential"));
}

#[test]
fn project_verification_does_not_fall_back_to_path_for_a_missing_script() {
    let mut g = goal();
    let path = std::env::temp_dir().join(format!("kazi-goal-evidence-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    let script = path.join("verify.cmd");
    std::fs::write(&script, "@exit /b 1").unwrap();
    assert!(g.guard_in(&command(VERIFY), &path).is_ok());
    std::fs::remove_file(script).unwrap();
    assert!(g
        .guard_in(&command(VERIFY), &path)
        .unwrap_err()
        .contains("Unable to verify"));
    assert!(g.evidence().contains("Unverified"));
    let _ = std::fs::remove_dir(path);
}

#[test]
fn empty_test_suites_do_not_certify_a_goal_or_discredit_other_suites() {
    for (output, unverified) in [
        ("Ran 0 tests in 0.000s\n\nOK", true),
        ("collected 0 items", true),
        ("running 0 tests\ntest result: ok. 0 passed", true),
        (
            "running 0 tests\nrunning 7 tests\ntest result: ok. 7 passed\nrunning 0 tests",
            false,
        ),
        ("running 1 test\nrunning 0 tests\nrunning 0 tests", false),
        ("PASS sync_retry", false),
    ] {
        let mut g = goal();
        let mut outcome = result(VERIFY, Some(0));
        outcome.command_record.as_mut().unwrap().stdout = output.into();
        g.observe(&command(VERIFY), &outcome);
        assert!(g.finish_answer());
        assert_eq!(
            g.state,
            if unverified {
                State::Paused
            } else {
                State::Complete
            },
            "{output}"
        );
    }
}
