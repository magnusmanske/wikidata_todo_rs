#![cfg(target_os = "linux")]

//! Linux-only integration tests for the Landlock sandbox.
//!
//! A restriction is permanent, so every check that needs an unrestricted
//! process (or a just-restricted one) re-executes this test binary with an
//! environment variable selecting the child case. The child applies the same
//! `sandbox::policy` the service uses, then spawns a worker thread (and a
//! Tokio runtime) and checks that the restriction covers them.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use wikidata_todo_rs::{config::Config, sandbox};
use wikimisc::sandbox::{self as shared, SandboxStatus};

const CHILD_CASE_ENV: &str = "WIKIDATA_TODO_SANDBOX_TEST_CASE";
const CHILD_DIR_ENV: &str = "WIKIDATA_TODO_SANDBOX_TEST_DIR";
const CHILD_PORT_ENV: &str = "WIKIDATA_TODO_SANDBOX_TEST_PORT";
const CHILD_CONNECT_DENIED_ENV: &str = "WIKIDATA_TODO_SANDBOX_TEST_CONNECT_DENIED_PORT";
const CHILD_BIND_DENIED_ENV: &str = "WIKIDATA_TODO_SANDBOX_TEST_BIND_DENIED_PORT";
const CHILD_CASE: &str = "sandbox_child";

fn temp_dir(name: &str) -> PathBuf {
    // Not `std::env::temp_dir()`: the web policy grants that directory for
    // SPARQL result files, and the fixture must stay outside it.
    let dir =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("wikidata_todo_rs_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_fixture(dir: &Path) {
    for sub in ["public_html/wp_no_image", "data/stats/data", "state"] {
        std::fs::create_dir_all(dir.join(sub)).expect("create fixture directory");
    }
    std::fs::write(dir.join("public_html/page.txt"), "public page").expect("write public page");
    std::fs::write(dir.join("public_html/wp_no_image/cawiki.html"), "").expect("write wp_no_image list");
    std::fs::write(dir.join("data/stats/data/20211027.json"), "{}").expect("write stats snapshot");
    std::fs::write(dir.join("state/state.txt"), "state").expect("write state file");
    std::fs::write(dir.join("replica.my.cnf"), "[client]\nuser='u12345'\npassword='s3cret'\n").expect("write my.cnf");
    let oauth = "consumerKey=key\nconsumerSecret=secret\nagent=Agent/1.0 ground@example.org\n";
    std::fs::write(dir.join("oauth.ini"), oauth).expect("write oauth ini");
    std::fs::write(dir.join("reinheitsgebot.conf"), "user=Bot@species\npassword=secret\n")
        .expect("write bot credentials");
    std::fs::write(
        dir.join("config.json"),
        r#"{
            "public_html": "public_html",
            "data_dir": "data",
            "state_dir": "state",
            "replica_credentials": "replica.my.cnf",
            "oauth": "oauth.ini",
            "bot_credentials": "reinheitsgebot.conf"
        }"#,
    )
    .expect("write config");
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind free port");
    listener.local_addr().expect("free port address").port()
}

fn run_child(dir: &Path, allowed: u16, connect_denied: u16, bind_denied: u16) -> Output {
    let exe = std::env::current_exe().expect("current test binary");
    Command::new(exe)
        .arg("--exact")
        .arg(CHILD_CASE)
        .arg("--nocapture")
        .env(CHILD_CASE_ENV, "all")
        .env(CHILD_DIR_ENV, dir)
        .env(CHILD_PORT_ENV, allowed.to_string())
        .env(CHILD_CONNECT_DENIED_ENV, connect_denied.to_string())
        .env(CHILD_BIND_DENIED_ENV, bind_denied.to_string())
        .env_remove("RUST_LOG")
        .output()
        .expect("run child test binary")
}

#[allow(clippy::panic, reason = "the test fails if the operation was allowed")]
fn assert_denied<T: std::fmt::Debug>(result: std::io::Result<T>) {
    match result {
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "expected permission denied, got {error}")
        }
        Ok(value) => panic!("expected permission denied, got {value:?}"),
    }
}

/// Runs inside a child process; does nothing in the parent, where the
/// environment variable is not set.
#[test]
fn sandbox_child() {
    let Ok(_case) = std::env::var(CHILD_CASE_ENV) else {
        return;
    };
    let dir = PathBuf::from(std::env::var_os(CHILD_DIR_ENV).expect("test directory"));
    let allowed_port: u16 = std::env::var(CHILD_PORT_ENV).expect("allowed port").parse().expect("numeric port");
    let connect_denied_port: u16 =
        std::env::var(CHILD_CONNECT_DENIED_ENV).expect("connect port").parse().expect("numeric port");
    let bind_denied_port: u16 = std::env::var(CHILD_BIND_DENIED_ENV).expect("bind port").parse().expect("numeric port");

    let config_path = dir.join("config.json");
    let config = Config::load(&config_path).expect("load config");
    let abi = shared::support().abi();
    let policy = sandbox::policy(&config, None, allowed_port);
    let status = shared::apply(&policy).expect("apply sandbox");
    assert_ne!(status, SandboxStatus::NotEnforced, "sandbox not enforced: {status}");

    // Everything below runs on a thread created after the restriction, and
    // the HTTP client's runtime creates its own worker threads.
    let worker = std::thread::spawn(move || {
        for secret in ["config.json", "oauth.ini", "replica.my.cnf", "reinheitsgebot.conf"] {
            assert_denied(std::fs::read_to_string(dir.join(secret)));
        }
        assert_denied(std::fs::read_to_string("/proc/self/environ"));
        assert_eq!(
            std::fs::read_to_string(dir.join("public_html/page.txt")).expect("public_html stays readable"),
            "public page"
        );
        assert_denied(std::fs::write(dir.join("public_html/new.txt"), "x"));
        assert_eq!(
            std::fs::read_to_string(dir.join("data/stats/data/20211027.json")).expect("stats data stays readable"),
            "{}"
        );

        // State files are replaced atomically: write, then rename in the state dir.
        let temporary = dir.join("state/new.txt");
        std::fs::write(&temporary, "x").expect("state dir stays writable");
        std::fs::rename(&temporary, dir.join("state/renamed.txt")).expect("rename in state dir works");

        std::fs::write(dir.join("public_html/wp_no_image/new.has_image"), "A\n").expect("wp_no_image stays writable");
        let temporary = std::env::temp_dir().join(format!("wikidata_todo_sandbox_write_{}", std::process::id()));
        std::fs::write(&temporary, "x").expect("temp dir stays writable");
        let _ = std::fs::remove_file(&temporary);

        let error = Command::new("/bin/true").status().expect_err("execve must be denied");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");

        let addresses: Vec<_> = ("example.org", 80).to_socket_addrs().expect("DNS lookup succeeds").collect();
        assert!(!addresses.is_empty(), "example.org did not resolve");

        let runtime =
            tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("build runtime after the sandbox");
        runtime.block_on(async {
            let response = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("HTTP client")
                .get("https://example.org/")
                .send()
                .await
                .expect("HTTPS request succeeds");
            assert!(response.status().is_success(), "HTTP status {}", response.status());
        });

        if abi >= 4 {
            let address = SocketAddr::from(([127, 0, 0, 1], connect_denied_port));
            assert_denied(TcpStream::connect_timeout(&address, Duration::from_secs(5)));
            let allowed = TcpListener::bind(("127.0.0.1", allowed_port)).expect("the configured port stays bindable");
            drop(allowed);
            assert_denied(TcpListener::bind(("127.0.0.1", bind_denied_port)));
        }
    });
    worker.join().expect("worker thread panicked");
}

#[test]
fn test_sandbox_applies_to_worker_threads() {
    let dir = temp_dir("sandbox_child");
    write_fixture(&dir);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let connect_denied = listener.local_addr().expect("listener address").port();
    let output = run_child(&dir, free_port(), connect_denied, free_port());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    drop(listener);
}

/// Starts the real binary with the required sandbox and checks that it serves
/// a health request. This pins that `main` applies the sandbox before building
/// the Tokio runtime and that the web service starts without reading the
/// credential files later.
#[test]
fn test_binary_web_service_with_required_sandbox() {
    if shared::support().abi() == 0 {
        return;
    }
    let dir = temp_dir("sandbox_binary");
    write_fixture(&dir);
    let port = free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wikidata_todo_rs"))
        .arg("--config")
        .arg(dir.join("config.json"))
        .arg("--port")
        .arg(port.to_string())
        .env("WIKIDATA_TODO_SANDBOX", "require")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start wikidata_todo_rs");

    let stderr = child.stderr.take().expect("child stderr");
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut log = String::new();
    let mut listening = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                log.push_str(&line);
                log.push('\n');
                if line.contains("listening on") {
                    listening = true;
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let mut health = String::new();
    if listening && let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        health = String::from_utf8_lossy(&response).into_owned();
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(log.contains("Sandbox (require): fully enforced"), "log:\n{log}");
    assert!(listening, "server did not start:\n{log}");
    assert!(health.starts_with("HTTP/1.1 200"), "health response:\n{health}\nlog:\n{log}");
}
