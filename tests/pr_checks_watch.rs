//! `pr checks --watch` and the shared watch loop, against a fake server with
//! canned responses and the real clock (`--poll 1`).

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// One canned reply. `Drop` closes the connection without a response.
enum Reply {
    Send(String),
    Drop,
}

struct Server {
    host: String,
    done: Arc<AtomicBool>,
    handle: thread::JoinHandle<Vec<String>>,
}

impl Server {
    /// Serves the replies in order. A request after the last reply gets
    /// HTTP 500 and is still recorded, so tests can count requests.
    fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| panic!("{error}"));
        listener
            .set_nonblocking(true)
            .unwrap_or_else(|error| panic!("{error}"));
        let address = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("{error}"));
        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&done);
        let handle = thread::spawn(move || {
            let mut replies = replies.into_iter();
            let mut requests = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                stream
                    .set_nonblocking(false)
                    .unwrap_or_else(|error| panic!("{error}"));
                requests.push(read_request(&mut stream));
                match replies.next() {
                    Some(Reply::Send(response)) => stream
                        .write_all(response.as_bytes())
                        .unwrap_or_else(|error| panic!("{error}")),
                    Some(Reply::Drop) => drop(stream),
                    None => stream
                        .write_all(response("500 Internal Server Error", "{}").as_bytes())
                        .unwrap_or_else(|error| panic!("{error}")),
                }
            }
            requests
        });
        Self {
            host: format!("http://{address}"),
            done,
            handle,
        }
    }

    fn requests(self) -> Vec<String> {
        self.done.store(true, Ordering::Relaxed);
        self.handle
            .join()
            .unwrap_or_else(|_| panic!("server panicked"))
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let count = stream
            .read(&mut buffer)
            .unwrap_or_else(|error| panic!("{error}"));
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn pull(head_sha: &str) -> Reply {
    Reply::Send(response(
        "200 OK",
        &format!(
            "{{\"number\":8,\"title\":\"change\",\"body\":\"\",\"html_url\":\"https://forge.example/dalton/monolith/pulls/8\",\"user\":{{\"login\":\"dalton\"}},\"state\":\"open\",\"draft\":false,\"mergeable\":true,\"base\":{{\"ref\":\"main\",\"sha\":\"base\"}},\"head\":{{\"ref\":\"feature\",\"sha\":\"{head_sha}\"}},\"created_at\":\"2026-08-27T00:00:00Z\",\"updated_at\":\"2026-08-27T00:00:00Z\"}}"
        ),
    ))
}

/// A combined status. `state` is the combined state, as Forgejo computes it.
fn status(sha: &str, state: &str, children: &[(&str, &str)]) -> Reply {
    let statuses = children
        .iter()
        .map(|(context, state)| {
            format!(
                "{{\"context\":\"{context}\",\"status\":\"{state}\",\"description\":\"{context} {state}\",\"target_url\":\"https://forge.example/run/{context}\"}}"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    Reply::Send(response(
        "200 OK",
        &format!(
            "{{\"sha\":\"{sha}\",\"state\":\"{state}\",\"total_count\":{},\"statuses\":[{statuses}]}}",
            children.len()
        ),
    ))
}

fn no_status() -> Reply {
    Reply::Send(response(
        "200 OK",
        include_str!("fixtures/forgejo-17.0.0/combined-status-empty.json"),
    ))
}

fn http(status: &str) -> Reply {
    Reply::Send(response(status, "{\"message\":\"unavailable\"}"))
}

fn temp_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "fjx-checks-watch-{}-{stamp}-{sequence}",
        std::process::id()
    ));
    fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error}"));
    path
}

fn fjx(arguments: &[&str], host: &str) -> Output {
    let root = temp_dir();
    let output = Command::new(env!("CARGO_BIN_EXE_fjx"))
        .env_remove("FJX_HOST")
        .env_remove("FJX_REPO")
        .env_remove("FORGEJO_TOKEN")
        .env_remove("XDG_CONFIG_HOME")
        .env("FJX_TOKEN", "test-secret")
        .env("FJX_CONFIG", root.join("hosts.json"))
        .args(arguments)
        .args(["--host", host, "-R", "dalton/monolith"])
        .output()
        .unwrap_or_else(|error| panic!("{error}"));
    fs::remove_dir_all(root).unwrap_or_else(|error| panic!("{error}"));
    output
}

/// Runs `pr checks 8` with the given extra flags against the replies.
fn checks(extra: &[&str], replies: Vec<Reply>) -> (Output, Vec<String>) {
    let server = Server::start(replies);
    let mut arguments = vec!["pr", "checks", "8"];
    arguments.extend_from_slice(extra);
    let output = fjx(&arguments, &server.host);
    (output, server.requests())
}

fn watch(extra: &[&str], replies: Vec<Reply>) -> (Output, Vec<String>) {
    let mut flags = vec!["--watch", "--poll", "1"];
    flags.extend_from_slice(extra);
    checks(&flags, replies)
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn is_pull(request: &str) -> bool {
    request.starts_with("GET /api/v1/repos/dalton/monolith/pulls/8 HTTP/1.1")
}

#[test]
fn pending_then_success_exits_zero_with_the_plain_and_json_output_of_pr_checks() {
    for json in [false, true] {
        let format: &[&str] = if json { &["--json"] } else { &[] };
        let (once, _) = checks(
            format,
            vec![pull(SHA_A), status(SHA_A, "success", &[("ci", "success")])],
        );
        assert_eq!(once.status.code(), Some(0), "{}", stderr(&once));
        let mut flags = vec!["--wait", "30"];
        flags.extend_from_slice(format);
        let (watched, requests) = watch(
            &flags,
            vec![
                pull(SHA_A),
                status(SHA_A, "pending", &[("ci", "pending")]),
                pull(SHA_A),
                status(SHA_A, "success", &[("ci", "success")]),
                pull(SHA_A),
            ],
        );
        assert_eq!(watched.status.code(), Some(0), "{}", stderr(&watched));
        assert_eq!(watched.stdout, once.stdout);
        assert_eq!(requests.len(), 5);
        assert!(is_pull(&requests[4]));
    }
}

#[test]
fn a_failure_is_reported_only_after_every_check_finishes() {
    let (output, requests) = watch(
        &["--wait", "30", "--json"],
        vec![
            pull(SHA_A),
            status(
                SHA_A,
                "failure",
                &[("lint", "failure"), ("test", "pending")],
            ),
            pull(SHA_A),
            status(
                SHA_A,
                "failure",
                &[("lint", "failure"), ("test", "success")],
            ),
            pull(SHA_A),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(requests.len(), 5);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"state\":\"failure\""));
    assert!(!stdout.contains("pending"));
}

#[test]
fn fail_fast_stops_at_the_first_failure() {
    let (output, requests) = watch(
        &["--wait", "30", "--fail-fast", "--json"],
        vec![
            pull(SHA_A),
            status(
                SHA_A,
                "failure",
                &[("lint", "failure"), ("test", "pending")],
            ),
            pull(SHA_A),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(requests.len(), 3);
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"state\":\"pending\""));
}

#[test]
fn no_statuses_are_not_an_early_pass() {
    let (output, requests) = watch(
        &["--wait", "30"],
        vec![
            pull(SHA_A),
            no_status(),
            pull(SHA_A),
            status(SHA_A, "success", &[("ci", "success")]),
            pull(SHA_A),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(requests.len(), 5);
}

#[test]
fn no_statuses_until_the_wait_ends_exits_4_with_empty_stdout() {
    let (output, requests) = watch(&["--wait", "1"], vec![pull(SHA_A), no_status()]);
    assert_eq!(output.status.code(), Some(4));
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains(&format!("no checks reported for {SHA_A}")),
        "{}",
        stderr(&output)
    );
    assert_eq!(requests.len(), 2);
}

#[test]
fn pending_until_the_wait_ends_exits_4_with_empty_stdout() {
    let (output, requests) = watch(
        &["--wait", "2", "--json"],
        vec![
            pull(SHA_A),
            status(SHA_A, "pending", &[("ci", "pending")]),
            pull(SHA_A),
            status(SHA_A, "pending", &[("ci", "pending")]),
        ],
    );
    assert_eq!(output.status.code(), Some(4));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("timed out waiting 2 seconds"));
    assert!(!stderr(&output).contains("no checks reported"));
    assert_eq!(requests.len(), 4);
}

#[test]
fn a_head_change_exits_7() {
    let (output, requests) = watch(
        &["--wait", "30"],
        vec![
            pull(SHA_A),
            status(SHA_A, "pending", &[("ci", "pending")]),
            pull(SHA_B),
        ],
    );
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("head changed"));
    assert_eq!(requests.len(), 3);
}

#[test]
fn a_head_change_seen_on_the_final_head_read_exits_7() {
    // A push cancels the old head's run: its statuses turn to failure in the
    // same second. That failure must not be reported.
    let (output, requests) = watch(
        &["--wait", "30"],
        vec![
            pull(SHA_A),
            status(SHA_A, "failure", &[("ci", "failure")]),
            pull(SHA_B),
        ],
    );
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains(&format!("from {SHA_A} to {SHA_B}")));
    assert_eq!(requests.len(), 3);
}

#[test]
fn an_unknown_status_state_exits_7() {
    let (output, _) = watch(
        &["--wait", "30"],
        vec![pull(SHA_A), status(SHA_A, "pending", &[("ci", "queued")])],
    );
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("unknown state queued"));
}

#[test]
fn a_warning_status_is_finished_and_gives_the_pr_checks_result() {
    let replies = || {
        vec![
            pull(SHA_A),
            status(SHA_A, "warning", &[("ci", "warning"), ("lint", "success")]),
        ]
    };
    let (once, _) = checks(&["--json"], replies());
    let mut watch_replies = replies();
    watch_replies.push(pull(SHA_A));
    let (watched, requests) = watch(&["--wait", "30", "--json"], watch_replies);
    assert_eq!(watched.status.code(), Some(1), "{}", stderr(&watched));
    assert_eq!(watched.status.code(), once.status.code());
    assert_eq!(watched.stdout, once.stdout);
    assert_eq!(requests.len(), 3);
}

#[test]
fn watch_flags_without_watch_are_usage_errors() {
    for flags in [
        &["--poll", "1"][..],
        &["--wait", "1"],
        &["--fail-fast"],
        &["--wait", "0", "--poll", "1"],
    ] {
        let mut arguments = vec!["pr", "checks", "8"];
        arguments.extend_from_slice(flags);
        // No server: the parser must fail before any request.
        let output = fjx(&arguments, "http://127.0.0.1:9");
        assert_eq!(output.status.code(), Some(2), "{flags:?}");
        assert!(stderr(&output).contains("requires --watch"), "{flags:?}");
    }
    for flags in [&["--watch", "--wait", "0"][..], &["--watch", "--poll", "x"]] {
        let mut arguments = vec!["pr", "checks", "8"];
        arguments.extend_from_slice(flags);
        let output = fjx(&arguments, "http://127.0.0.1:9");
        assert_eq!(output.status.code(), Some(2), "{flags:?}");
    }
    let output = fjx(&["pr", "view", "8", "--watch"], "http://127.0.0.1:9");
    assert_eq!(output.status.code(), Some(2));
    let output = fjx(&["run", "watch", "42", "--fail-fast"], "http://127.0.0.1:9");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn transient_errors_are_retried() {
    let (output, requests) = watch(
        &["--wait", "30"],
        vec![
            http("503 Service Unavailable"),
            pull(SHA_A),
            Reply::Drop,
            pull(SHA_A),
            status(SHA_A, "success", &[("ci", "success")]),
            pull(SHA_A),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(requests.len(), 6);
}

#[test]
fn four_consecutive_transient_errors_end_the_watch() {
    let (output, requests) = watch(
        &["--wait", "30"],
        vec![
            Reply::Drop,
            http("502 Bad Gateway"),
            http("503 Service Unavailable"),
            http("504 Gateway Timeout"),
        ],
    );
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("HTTP 504"));
    assert_eq!(requests.len(), 4);
}

#[test]
fn other_http_errors_are_not_retried() {
    let (output, requests) = watch(&["--wait", "30"], vec![http("500 Internal Server Error")]);
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty());
    assert_eq!(requests.len(), 1);
}

#[test]
fn retries_do_not_extend_the_wait() {
    let (output, requests) = watch(
        &["--wait", "2"],
        vec![http("502 Bad Gateway"), http("502 Bad Gateway")],
    );
    assert_eq!(output.status.code(), Some(4), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("timed out waiting 2 seconds"));
    assert_eq!(requests.len(), 2);
}

#[test]
fn run_watch_retries_transient_errors() {
    let success = include_str!("fixtures/forgejo-15.0.7/action-run.json");
    let running = success.replace("\"status\": \"success\"", "\"status\": \"running\"");
    let server = Server::start(vec![
        Reply::Send(response("200 OK", &running)),
        http("502 Bad Gateway"),
        Reply::Drop,
        Reply::Send(response("200 OK", success)),
    ]);
    let output = fjx(
        &[
            "run", "watch", "42", "--poll", "1", "--wait", "30", "--json",
        ],
        &server.host,
    );
    let requests = server.requests();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches("\"kind\":\"run\"")
            .count(),
        1
    );
    assert_eq!(requests.len(), 4);
}

#[test]
fn help_and_schema_describe_the_watch() {
    let output = fjx(&["help", "pr", "checks"], "http://127.0.0.1:9");
    assert_eq!(output.status.code(), Some(0));
    let help = String::from_utf8_lossy(&output.stdout);
    for text in [
        "--watch",
        "--poll SECONDS (default 5)",
        "--wait SECONDS (default 600)",
        "--fail-fast",
        "Up to 3 consecutive",
    ] {
        assert!(help.contains(text), "{text}: {help}");
    }
    let output = fjx(&["help", "run", "watch"], "http://127.0.0.1:9");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Up to 3 consecutive"));
    let output = fjx(&["schema", "pr", "checks", "--json"], "http://127.0.0.1:9");
    assert_eq!(output.status.code(), Some(0));
    let schema: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}"));
    let command = &schema["commands"][0];
    assert_eq!(command["name"], "pr checks");
    assert_eq!(command["write"], false);
    assert!(command["flags"].to_string().contains("--fail-fast"));
    assert!(
        command["constraints"]
            .to_string()
            .contains("--poll, --wait and --fail-fast require --watch")
    );
}
