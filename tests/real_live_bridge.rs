//! Opt-in tests against a real Monocurl desktop app and the `monocurl live` CLI.
//!
//! These tests are ignored during the normal test run.  To run them, start with
//! `MCLD_REAL_LIVE=1` and optionally set `MONOCURL_BIN` (the default is
//! `monocurl`).  The harness creates its own temporary `MONOCURL_LIVE_DIR`,
//! launches a dedicated desktop app with that directory and isolated XDG
//! config/data/state directories, and removes both the app process and
//! directory when the test finishes.
//!
//! Example:
//! ```text
//! MCLD_REAL_LIVE=1 MONOCURL_BIN=monocurl \
//!   cargo test --test real_live_bridge -- --ignored --test-threads=1
//! ```

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{ChildStdout, Command};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const CLI_TIMEOUT: Duration = Duration::from_secs(8);
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn require_real_live() {
    if std::env::var_os("MCLD_REAL_LIVE").as_deref() != Some(std::ffi::OsStr::new("1")) {
        panic!(
            "real live tests are opt-in; set MCLD_REAL_LIVE=1 and ensure a desktop Monocurl can be launched"
        );
    }
}

fn monocurl_bin() -> OsString {
    std::env::var_os("MONOCURL_BIN")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("monocurl"))
}

fn temporary_directory(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "mcld-real-live-{label}-{}-{nanos}-{sequence}",
        std::process::id()
    ))
}

struct AppProcess {
    child: std::process::Child,
}

impl AppProcess {
    fn stop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

impl Drop for AppProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

struct RealLiveHarness {
    base: PathBuf,
    live_dir: PathBuf,
    bin: OsString,
    pid: u32,
    app: AppProcess,
}

impl RealLiveHarness {
    async fn start() -> Result<Self, String> {
        let base = temporary_directory("harness");
        let live_dir = base.join("live");
        let config_dir = base.join("config");
        let data_dir = base.join("data");
        let state_dir = base.join("state");
        for directory in [&live_dir, &config_dir, &data_dir, &state_dir] {
            std::fs::create_dir_all(directory).map_err(|error| {
                format!(
                    "creating temporary app directory {}: {error}",
                    directory.display()
                )
            })?;
        }
        let bin = monocurl_bin();
        let child = std::process::Command::new(&bin)
            .current_dir(&base)
            .env("MONOCURL_LIVE_DIR", &live_dir)
            .env("MONOCURL_LIVE", "1")
            .env("XDG_CONFIG_HOME", &config_dir)
            .env("XDG_DATA_HOME", &data_dir)
            .env("XDG_STATE_HOME", &state_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("launching Monocurl app with '{:?}': {error}", bin))?;
        let pid = child.id();
        let mut harness = Self {
            base,
            live_dir,
            bin,
            pid,
            app: AppProcess { child },
        };
        if let Err(error) = harness.wait_until_ready().await {
            return Err(error);
        }
        Ok(harness)
    }

    async fn wait_until_ready(&mut self) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + STARTUP_TIMEOUT;
        let pid = self.pid.to_string();
        loop {
            if let Some(status) = self
                .app
                .child
                .try_wait()
                .map_err(|error| error.to_string())?
            {
                return Err(format!("Monocurl app exited during startup with {status}"));
            }
            match self.run_cli(&["live", "status", "--pid", &pid]).await {
                Ok(output)
                    if output.status.success()
                        && !String::from_utf8_lossy(&output.stdout)
                            .contains("no running Monocurl app") =>
                {
                    return Ok(());
                }
                _ => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for dedicated Monocurl app (pid {pid}); \
                     set MONOCURL_BIN to a desktop-capable executable"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn cli_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.bin);
        command
            .args(args)
            .current_dir(&self.base)
            .env("MONOCURL_LIVE_DIR", &self.live_dir)
            .env("MONOCURL_LIVE", "1")
            .env("XDG_CONFIG_HOME", self.base.join("config"))
            .env("XDG_DATA_HOME", self.base.join("data"))
            .env("XDG_STATE_HOME", self.base.join("state"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    async fn run_cli(&self, args: &[&str]) -> Result<Output, String> {
        let mut command = self.cli_command(args);
        tokio::time::timeout(CLI_TIMEOUT, command.output())
            .await
            .map_err(|_| format!("timed out running monocurl live {}", args.join(" ")))?
            .map_err(|error| format!("running monocurl live {}: {error}", args.join(" ")))
    }

    async fn run_cli_ok(&self, args: &[&str]) -> Result<Output, String> {
        let output = self.run_cli(args).await?;
        if !output.status.success() {
            return Err(format!(
                "monocurl live {} failed: {}",
                args.join(" "),
                output_text(&output)
            ));
        }
        Ok(output)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Output, String> {
        let params = params.to_string();
        let pid = self.pid.to_string();
        self.run_cli(&["live", "call", method, &params, "--pid", &pid])
            .await
    }

    async fn call_ok(&self, method: &str, params: Value) -> Result<Value, String> {
        let params = params.to_string();
        let pid = self.pid.to_string();
        let output = self
            .run_cli_ok(&["live", "call", method, &params, "--pid", &pid])
            .await?;
        parse_json_output(&output)
    }

    async fn snapshot(&self, scene: &Path) -> Result<Value, String> {
        let path = scene.to_string_lossy().into_owned();
        let params = json!({"path": path, "wait": true, "timeoutMs": 15000});
        let params = params.to_string();
        let pid = self.pid.to_string();
        let output = self
            .run_cli_ok(&["live", "call", "document/get", &params, "--pid", &pid])
            .await?;
        parse_json_output(&output)
    }

    async fn open_scene(&self, scene: &Path) -> Result<Value, String> {
        let scene = scene.to_string_lossy().into_owned();
        let pid = self.pid.to_string();
        self.run_cli_ok(&["live", "open", &scene, "--background", "--pid", &pid])
            .await?;
        self.snapshot(Path::new(&scene)).await
    }

    fn write_scene(&self, name: &str, contents: &str) -> PathBuf {
        let scene = self.scene_path(name);
        std::fs::write(&scene, contents)
            .unwrap_or_else(|error| panic!("writing scene {}: {error}", scene.display()));
        scene
    }

    fn scene_path(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }
}

impl Drop for RealLiveHarness {
    fn drop(&mut self) {
        self.app.stop();
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn output_text(output: &Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn parse_json_output(output: &Output) -> Result<Value, String> {
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "parsing monocurl JSON output: {error}\n{}",
            output_text(output)
        )
    })
}

async fn next_notification(reader: &mut BufReader<ChildStdout>) -> Value {
    let mut line = String::new();
    let read = tokio::time::timeout(CLI_TIMEOUT, reader.read_line(&mut line))
        .await
        .expect("timed out waiting for live watch notification")
        .expect("reading live watch notification");
    assert!(read > 0, "live watch closed its output stream");
    serde_json::from_str(line.trim_end()).expect("live watch emitted invalid JSON")
}

#[tokio::test]
#[ignore = "requires MCLD_REAL_LIVE=1 and a desktop-capable Monocurl executable"]
async fn real_live_cli_opens_a_scene_and_reads_its_snapshot() {
    require_real_live();
    let harness = RealLiveHarness::start()
        .await
        .expect("start dedicated Monocurl app");
    let scene = harness.write_scene("scene.mcs", "slide \"one\"\nprint 1\n");
    let pid = harness.pid.to_string();

    let status = harness
        .run_cli_ok(&["live", "status", "--pid", &pid])
        .await
        .expect("run live status");
    assert!(
        String::from_utf8_lossy(&status.stdout).contains(&pid),
        "status did not identify the dedicated app: {}",
        output_text(&status)
    );

    let snapshot = harness.open_scene(&scene).await.expect("open scene");
    assert_eq!(
        snapshot["document"]["path"].as_str(),
        scene.to_str(),
        "snapshot did not contain the opened scene"
    );
    assert_eq!(snapshot["sync"]["settled"], json!(true));
    assert_eq!(snapshot["playback"]["slideCount"], json!(1));
    assert!(snapshot["diagnostics"]
        .as_array()
        .is_some_and(Vec::is_empty));
}

#[tokio::test]
#[ignore = "requires MCLD_REAL_LIVE=1 and a desktop-capable Monocurl executable"]
async fn real_live_cli_lists_and_closes_documents() {
    require_real_live();
    let harness = RealLiveHarness::start()
        .await
        .expect("start dedicated Monocurl app");
    let first = harness.write_scene("first.mcs", "slide \"first\"\n");
    let second = harness.write_scene("second.mcs", "slide \"second\"\n");
    harness.open_scene(&first).await.expect("open first scene");
    harness
        .open_scene(&second)
        .await
        .expect("open second scene");

    let documents = harness
        .call_ok("documents/list", json!({}))
        .await
        .expect("list documents");
    let documents = documents["documents"].as_array().expect("documents array");
    assert!(documents
        .iter()
        .any(|document| { document["path"].as_str() == first.to_str() }));
    assert!(documents
        .iter()
        .any(|document| { document["path"].as_str() == second.to_str() }));

    harness
        .call_ok(
            "document/close",
            json!({"path": second.to_str().expect("UTF-8 scene path")}),
        )
        .await
        .expect("close second scene");
    let documents = harness
        .call_ok("documents/list", json!({}))
        .await
        .expect("list documents after close");
    assert!(!documents["documents"]
        .as_array()
        .expect("documents array")
        .iter()
        .any(|document| document["path"].as_str() == second.to_str()));
}

#[tokio::test]
#[ignore = "requires MCLD_REAL_LIVE=1 and a desktop-capable Monocurl executable"]
async fn real_live_cli_reports_valid_and_invalid_diagnostics() {
    require_real_live();
    let harness = RealLiveHarness::start()
        .await
        .expect("start dedicated Monocurl app");
    let valid = harness.write_scene("valid.mcs", "slide \"one\"\nprint 1\n");
    let invalid = harness.write_scene("invalid.mcs", "slide \"one\"\nprint missing\n");
    harness.open_scene(&valid).await.expect("open valid scene");
    harness
        .open_scene(&invalid)
        .await
        .expect("open invalid scene");
    let pid = harness.pid.to_string();

    let valid_output = harness
        .run_cli_ok(&[
            "live",
            "diagnostics",
            valid.to_str().expect("UTF-8 scene path"),
            "--wait",
            "--json",
            "--pid",
            &pid,
        ])
        .await
        .expect("read valid diagnostics");
    let valid_json = parse_json_output(&valid_output).expect("valid diagnostics JSON");
    assert!(valid_json["diagnostics"]
        .as_array()
        .is_some_and(Vec::is_empty));

    let invalid_output = harness
        .run_cli(&[
            "live",
            "diagnostics",
            invalid.to_str().expect("UTF-8 scene path"),
            "--wait",
            "--json",
            "--pid",
            &pid,
        ])
        .await
        .expect("read invalid diagnostics");
    assert!(
        !invalid_output.status.success(),
        "invalid scene unexpectedly passed diagnostics: {}",
        output_text(&invalid_output)
    );
    let invalid_json = parse_json_output(&invalid_output).expect("invalid diagnostics JSON");
    let diagnostics = invalid_json["diagnostics"]
        .as_array()
        .expect("invalid diagnostics array");
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.contains("missing"))
        }),
        "invalid diagnostics did not mention the unknown name: {invalid_json}"
    );
}

#[tokio::test]
#[ignore = "requires MCLD_REAL_LIVE=1 and a desktop-capable Monocurl executable"]
async fn real_live_cli_watch_receives_diagnostic_notifications() {
    require_real_live();
    let harness = RealLiveHarness::start()
        .await
        .expect("start dedicated Monocurl app");
    let scene = harness.write_scene("watch.mcs", "slide \"one\"\nprint 1\n");
    harness
        .open_scene(&scene)
        .await
        .expect("open watched scene");
    let scene_arg = scene.to_str().expect("UTF-8 scene path");
    let pid = harness.pid.to_string();
    let mut command = harness.cli_command(&[
        "live",
        "watch",
        "--path",
        scene_arg,
        "--topic",
        "diagnostics",
        "--pid",
        &pid,
    ]);
    command.kill_on_drop(true);
    let mut child = command.spawn().expect("spawn live watch");
    let stdout = child.stdout.take().expect("live watch stdout");
    let mut reader = BufReader::new(stdout);

    let initial = next_notification(&mut reader).await;
    assert_eq!(initial["method"], json!("diagnostics/changed"));
    assert_eq!(initial["params"]["path"].as_str(), scene.to_str());

    harness
        .call_ok(
            "document/setText",
            json!({
                "path": scene_arg,
                "text": "slide \"one\"\nprint missing\n"
            }),
        )
        .await
        .expect("push invalid text");
    let mut saw_invalid_diagnostic = false;
    for _ in 0..20 {
        let notification = next_notification(&mut reader).await;
        if notification["method"] == json!("diagnostics/changed")
            && notification["params"]["path"].as_str() == scene.to_str()
            && notification["params"]["diagnostics"]
                .as_array()
                .is_some_and(|diagnostics| {
                    diagnostics.iter().any(|diagnostic| {
                        diagnostic["message"]
                            .as_str()
                            .is_some_and(|message| message.contains("missing"))
                    })
                })
        {
            saw_invalid_diagnostic = true;
            break;
        }
    }
    assert!(
        saw_invalid_diagnostic,
        "watch did not receive the updated diagnostic"
    );
    child.kill().await.expect("stop live watch");
}

#[tokio::test]
#[ignore = "requires MCLD_REAL_LIVE=1 and a desktop-capable Monocurl executable"]
async fn real_live_cli_seeks_reads_transcript_and_captures_png() {
    require_real_live();
    let harness = RealLiveHarness::start()
        .await
        .expect("start dedicated Monocurl app");
    let scene = harness.write_scene(
        "playback.mcs",
        "slide \"one\"\nprint \"hello\"\nslide \"two\"\nprint \"world\"\n",
    );
    let snapshot = harness
        .open_scene(&scene)
        .await
        .expect("open playback scene");
    assert_eq!(snapshot["playback"]["slideCount"], json!(2));
    let scene_arg = scene.to_str().expect("UTF-8 scene path");
    let pid = harness.pid.to_string();

    harness
        .run_cli_ok(&["live", "seek", scene_arg, "1", "--pid", &pid])
        .await
        .expect("seek to first slide");
    let snapshot = harness.snapshot(&scene).await.expect("read seek snapshot");
    assert_eq!(snapshot["playback"]["slide"], json!(1));
    assert!(snapshot["transcript"].as_array().is_some_and(|transcript| {
        transcript.iter().any(|entry| {
            entry["text"]
                .as_str()
                .is_some_and(|text| text.contains("hello"))
        })
    }));

    let output = harness.scene_path("frame.png");
    harness
        .run_cli_ok(&[
            "live",
            "capture",
            scene_arg,
            "--slide",
            "1",
            "-o",
            output.to_str().expect("UTF-8 output path"),
            "--pid",
            &pid,
        ])
        .await
        .expect("capture PNG");
    let png = std::fs::read(&output).expect("read captured PNG");
    assert!(
        png.starts_with(b"\x89PNG\r\n\x1a\n"),
        "capture is not a PNG"
    );
}

#[tokio::test]
#[ignore = "requires MCLD_REAL_LIVE=1 and a desktop-capable Monocurl executable"]
async fn real_live_cli_propagates_rpc_errors() {
    require_real_live();
    let harness = RealLiveHarness::start()
        .await
        .expect("start dedicated Monocurl app");
    let missing = harness.scene_path("missing.mcs");
    let missing_output = harness
        .call(
            "document/get",
            json!({"path": missing.to_str().expect("UTF-8 scene path")}),
        )
        .await
        .expect("call document/get for an unopened path");
    assert!(!missing_output.status.success());
    let missing_text = output_text(&missing_output);
    assert!(
        missing_text.contains("not open") || missing_text.contains("-32002"),
        "unexpected unopened-path error: {missing_text}"
    );

    let unknown_output = harness
        .call("no/suchMethod", json!({}))
        .await
        .expect("call unknown method");
    assert!(!unknown_output.status.success());
    let unknown_text = output_text(&unknown_output);
    assert!(
        unknown_text.contains("unknown method") || unknown_text.contains("-32601"),
        "unexpected unknown-method error: {unknown_text}"
    );
}
