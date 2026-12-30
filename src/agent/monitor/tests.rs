use super::*;
use crate::agent::tests::{scratch, test_ctx};
use crate::tools::PermissionMode;
use std::fs;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

fn spec(source: Source) -> Spec {
    Spec {
        source,
        interval: Duration::from_secs(1),
        limit: 50,
        lifetime: Duration::from_secs(60),
    }
}

async fn tick(seconds: u64) {
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::task::yield_now().await;
}

struct Script {
    live: Arc<AtomicUsize>,
    delay: Duration,
    states: VecDeque<Result<Event, String>>,
}

impl Script {
    fn slow() -> Self {
        Self {
            live: Arc::default(),
            delay: Duration::from_secs(8),
            states: VecDeque::new(),
        }
    }
}

impl Probe for Script {
    async fn check(&mut self, _: &ToolCtx, _: &Source) -> Result<Event, String> {
        struct Flight(Arc<AtomicUsize>);
        impl Drop for Flight {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        assert_eq!(
            self.live.fetch_add(1, Ordering::SeqCst),
            0,
            "overlapping checks"
        );
        let _flight = Flight(self.live.clone());
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        self.states.pop_front().unwrap_or(Ok(Event::Quiet))
    }
}

#[tokio::test(start_paused = true)]
async fn ci_running_running_success_is_quiet_then_announces_once_and_stops() {
    let probe = Script {
        delay: Duration::ZERO,
        states: VecDeque::from([
            Ok(Event::Progress("running · run #42".into())),
            Ok(Event::Progress("running · run #42".into())),
            Ok(Event::Done(
                "success".into(),
                "CI · success · run #42".into(),
            )),
        ]),
        ..Script::slow()
    };
    let spec = Spec {
        interval: Duration::from_secs(300),
        lifetime: Duration::from_secs(3600),
        ..spec(Source::Ci)
    };
    let m = Monitor::launch(1, spec, test_ctx(), probe).unwrap();
    tick(299).await;
    assert_eq!(m.snapshot().count, 1);
    tick(1).await;
    assert_eq!(m.snapshot().count, 2);
    assert_eq!(m.snapshot().history.len(), 1);
    assert!(m.notices().is_empty());
    tick(300).await;
    assert_eq!(m.notices(), ["CI · success · run #42"]);
    tick(900).await;
    m.shutdown().await;
    assert!(m.notices().is_empty());
    let report = m.snapshot();
    assert_eq!(report.reason, "success");
    assert_eq!(report.count, 3);
    assert_eq!(
        report,
        serde_json::from_str::<Snapshot>(&serde_json::to_string(&report).unwrap()).unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn slow_checks_are_serial_and_controls_interrupt_the_active_future() {
    let probe = Script::slow();
    let active = probe.live.clone();
    let m = Monitor::launch(1, spec(Source::Ci), test_ctx(), probe).unwrap();
    tick(5).await;
    assert_eq!(m.snapshot().count, 1);
    assert_eq!(active.load(Ordering::SeqCst), 1);
    m.control(Control::Pause);
    tick(12).await;
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(m.snapshot().count, 1);
    m.control(Control::Resume);
    tick(8).await;
    assert_eq!(m.snapshot().count, 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    tick(1).await;
    assert_eq!(active.load(Ordering::SeqCst), 1);
    m.control(Control::Cancel);
    m.shutdown().await;
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(m.snapshot().reason, "cancelled");
    m.control(Control::Resume);
    tick(20).await;
    assert_eq!(m.snapshot().count, 3);
}

#[tokio::test(start_paused = true)]
async fn permission_revocation_deadline_and_shutdown_release_inflight_checks() {
    let ctx = test_ctx();
    let probe = Script::slow();
    let active = probe.live.clone();
    let m = Monitor::launch(1, spec(Source::Ci), ctx.clone(), probe).unwrap();
    tick(1).await;
    ctx.permission.set(PermissionMode::ReadOnly);
    assert!(Monitor::start(2, spec(Source::Ci), ctx).is_err());
    tick(1).await;
    assert_eq!(m.snapshot().reason, "permission denied");
    assert_eq!(active.load(Ordering::SeqCst), 0);
    let ctx = test_ctx();
    let waiting = Monitor::launch(
        2,
        Spec {
            interval: Duration::from_secs(30),
            ..spec(Source::Ci)
        },
        ctx.clone(),
        Script {
            delay: Duration::ZERO,
            ..Script::slow()
        },
    )
    .unwrap();
    tick(1).await;
    ctx.permission.set(PermissionMode::Plan);
    tick(1).await;
    assert_eq!(waiting.snapshot().reason, "permission denied");
    assert_eq!(waiting.snapshot().count, 1);
    for (id, action, expected) in [(3, false, "lifetime reached"), (4, true, "terminal closed")] {
        let probe = Script::slow();
        let active = probe.live.clone();
        let spec = Spec {
            lifetime: Duration::from_secs(2),
            ..spec(Source::Ci)
        };
        let m = Monitor::launch(id, spec, test_ctx(), probe).unwrap();
        tick(1).await;
        assert_eq!(active.load(Ordering::SeqCst), 1);
        if !action {
            tick(1).await;
        }
        m.shutdown().await;
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(m.snapshot().reason, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn timeouts_back_off_before_terminal_failure() {
    let mut ctx = test_ctx();
    ctx.timeout = Duration::from_secs(1);
    let m = Monitor::launch(1, spec(Source::Ci), ctx, Script::slow()).unwrap();
    tick(1).await;
    assert!(m.snapshot().latest.contains("retry 1/3"));
    tick(1).await;
    tick(1).await;
    assert!(m.snapshot().latest.contains("retry 2/3"));
    tick(1).await;
    assert_eq!(m.snapshot().count, 2);
    assert!(m.notices().is_empty());
    tick(1).await;
    tick(1).await;
    assert_eq!(m.snapshot().count, 3);
    assert!(m.snapshot().reason.starts_with("3 consecutive failures"));
    assert_eq!(m.notices().len(), 1);
}

fn project(name: &str) -> ToolCtx {
    let mut ctx = test_ctx();
    ctx.cwd = scratch().join(format!("monitor-{name}"));
    fs::create_dir_all(&ctx.cwd).unwrap();
    ctx.sandbox_root = Some(ctx.cwd.clone());
    ctx.permission.set(PermissionMode::ReadOnly);
    ctx
}

#[tokio::test(start_paused = true)]
async fn independent_read_only_sessions_match_only_status_first_word_and_file_content() {
    let a = project("a");
    let b = project("b");
    let path = |ctx: &ToolCtx| ctx.cwd.join("sync");
    fs::write(path(&a), "running secret\nfailed").unwrap();
    fs::write(path(&b), "running").unwrap();
    assert!(Monitor::start(1, spec(Source::File(path(&b))), a.clone()).is_err());
    assert!(Monitor::start(1, spec(Source::File("../b".into())), a.clone()).is_err());
    let status = Monitor::start(1, spec(Source::Status("sync".into())), a.clone()).unwrap();
    let file = Monitor::start(
        1,
        Spec {
            limit: 2,
            ..spec(Source::File("sync".into()))
        },
        b.clone(),
    )
    .unwrap();
    tick(1).await;
    assert_eq!(status.snapshot().latest, "running");
    assert!(file.notices().is_empty());
    fs::write(path(&a), "failed private\nrunning").unwrap();
    fs::write(path(&b), "private").unwrap();
    tick(1).await;
    assert_eq!(status.notices(), ["Status · failed"]);
    assert_eq!(file.snapshot().reason, "check limit reached");
    assert!(file.notices().iter().any(|s| s == "File changed"));
    assert!(!format!("{:?}{:?}", status.snapshot(), file.snapshot()).contains("private"));
}

#[tokio::test(start_paused = true)]
async fn log_eof_partial_lines_rotation_duplicates_and_recovery() {
    let ctx = project("log");
    let path = ctx.cwd.join("app.log");
    fs::write(&path, "ERROR pre-existing\n").unwrap();
    let append = |s: &str| {
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(s.as_bytes())
            .unwrap()
    };
    let m = Monitor::start(1, spec(Source::Log("app.log".into(), "error".into())), ctx).unwrap();
    append("normal\nERROR fir");
    tick(1).await;
    assert!(m.notices().is_empty());
    append("st\nERROR first\n");
    tick(1).await;
    assert_eq!(m.notices(), ["Log · ERROR first"]);
    let archived = path.with_extension("old");
    fs::rename(&path, &archived).unwrap();
    tick(1).await;
    assert!(m.snapshot().latest.contains("unavailable"));
    fs::write(&path, "").unwrap();
    tick(1).await;
    assert!(m.notices().is_empty());
    fs::copy(&archived, &path).unwrap();
    append("ERROR first\nERROR second\n");
    tick(1).await;
    assert_eq!(m.notices(), ["Log · ERROR second"]);
    fs::write(&path, "recovered\nERROR first\n").unwrap();
    tick(1).await;
    assert_eq!(m.notices(), ["Log · ERROR first"]);
    assert!(!m.snapshot().history.join(" ").contains("pre-existing"));
}

#[tokio::test(start_paused = true)]
async fn log_never_hides_negative_health_messages_or_rearms_on_an_unrelated_ping() {
    let ctx = project("health");
    let path = ctx.cwd.join("health.log");
    fs::write(&path, "").unwrap();
    let m = Monitor::start(
        1,
        spec(Source::Log("health.log".into(), "ERROR".into())),
        ctx,
    )
    .unwrap();
    let append = |s: &str| {
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(s.as_bytes())
            .unwrap()
    };
    append("ERROR service not healthy\nERROR response was not OK\nERROR failed after success\n");
    tick(1).await;
    let batch = m.notices().join(" ");
    for event in [
        "ERROR service not healthy",
        "ERROR response was not OK",
        "ERROR failed after success",
    ] {
        assert!(batch.contains(event), "{batch}");
    }
    append(
        "INFO ping ok\nINFO another step reported success\n12:01:42 ERROR service not healthy\n",
    );
    tick(1).await;
    assert!(m.notices().is_empty());
    append("[12:03:00] INFO error resolved\n12:04:00 ERROR service not healthy\n");
    tick(1).await;
    assert_eq!(m.notices(), ["Log · 12:04:00 ERROR service not healthy"]);
}
