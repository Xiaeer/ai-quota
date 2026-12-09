use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ai-quota-cli"))
}

fn feed(command: &mut Command) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap()
        .write_all(br#"{"quota":{"gemini-rolling-weekly":{"remainingPercentage":1,"fixtureOnly":"secret"}}}"#).unwrap();
    child.wait_with_output().unwrap()
}

fn feed_path(path: &Path) -> Output {
    feed(cli().args(["statusline", "--live-file"]).arg(path))
}

#[test]
fn statusline_reports_write_failure_and_recovers_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("custom live.json");
    assert!(feed_path(&target).status.success());
    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    let failed = feed_path(&target);
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    assert!(String::from_utf8(failed.stderr)
        .unwrap()
        .contains("写入 AGY 实时额度快照失败"));
    fs::remove_dir(&target).unwrap();
    assert!(feed_path(&target).status.success());
    let written = fs::read_to_string(target).unwrap();
    assert!(!written.contains("raw_quota"));
    assert!(!written.contains("fixtureOnly"));
}

#[cfg(windows)]
#[test]
fn statusline_replaces_snapshot_while_it_is_being_read() {
    use std::io::Read;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("live.json");
    fs::write(&target, "{}").unwrap();
    let mut reader = fs::File::open(&target).unwrap();

    let output = feed_path(&target);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.stdout.is_empty());

    let mut previous_snapshot = String::new();
    reader.read_to_string(&mut previous_snapshot).unwrap();
    assert_eq!(previous_snapshot, "{}");
    let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(
        snapshot["buckets"]["gemini-rolling-weekly"]["remaining_fraction"],
        0.01
    );
}

#[cfg(windows)]
#[test]
fn concurrent_statuslines_retry_a_busy_snapshot() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::thread;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("live.json");
    fs::write(&target, "{}").unwrap();
    let reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&target)
        .unwrap();

    thread::scope(|scope| {
        let first = scope.spawn(|| feed_path(&target));
        let second = scope.spawn(|| feed_path(&target));

        // Keep the snapshot open until a writer has started creating its replacement.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && !first.is_finished()
            && !second.is_finished()
            && fs::read_dir(dir.path()).unwrap().count() == 1
        {
            thread::sleep(Duration::from_millis(2));
        }
        thread::sleep(Duration::from_millis(30));
        drop(reader);

        for writer in [first, second] {
            let output = writer.join().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!output.stdout.is_empty());
        }
    });

    let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(
        snapshot["buckets"]["gemini-rolling-weekly"]["remaining_fraction"],
        0.01
    );
}

#[test]
fn setup_updates_the_legacy_hook_and_runs_through_agys_shell() {
    let dir = tempfile::tempdir().unwrap();
    let install_dir = dir.path().join("AI Quota");
    fs::create_dir(&install_dir).unwrap();
    let built_cli = Path::new(env!("CARGO_BIN_EXE_ai-quota-cli"));
    let installed_cli = install_dir.join(built_cli.file_name().unwrap());
    fs::copy(built_cli, &installed_cli).unwrap();

    let target = dir.path().join("自定义 live & quota.json");
    let config = dir.path().join("config.toml");
    let settings = dir.path().join("settings.json");
    fs::write(
        &config,
        format!("[antigravity]\nliveFile = '{}'\n", target.display()),
    )
    .unwrap();
    let legacy_command = format!(
        r#""{}" statusline --live-file "{}""#,
        installed_cli.display(),
        target.display()
    );
    fs::write(
        &settings,
        serde_json::to_vec(&serde_json::json!({
            "theme": "system",
            "statusLine": { "type": "command", "command": legacy_command }
        }))
        .unwrap(),
    )
    .unwrap();
    let configured = Command::new(&installed_cli)
        .arg("setup-statusline")
        .arg("--config")
        .arg(&config)
        .arg("--settings-path")
        .arg(&settings)
        .output()
        .unwrap();
    assert!(
        configured.status.success(),
        "{}",
        String::from_utf8_lossy(&configured.stderr)
    );
    let settings_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    let command = settings_json["statusLine"]["command"].as_str().unwrap();
    #[cfg(windows)]
    let mut shell = {
        let mut shell = Command::new("cmd.exe");
        shell.args(["/d", "/c", command]);
        shell
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut shell = Command::new("sh");
        shell.args(["-c", command]);
        shell
    };
    let output = feed(shell.env("AI_QUOTA_CONFIG", dir.path().join("missing.toml")));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(
        snapshot["buckets"]["gemini-rolling-weekly"]["remaining_fraction"],
        0.01
    );

    let result = Command::new(&installed_cli)
        .arg("setup-statusline")
        .arg("--uninstall")
        .arg("--settings-path")
        .arg(&settings)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&settings).unwrap()).unwrap(),
        serde_json::json!({"theme":"system"})
    );
}
