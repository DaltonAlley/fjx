//! `fjx run logs` against canned Forgejo 17 and Gitea 28.4.0 responses.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

const RUN: &str = include_str!("fixtures/forgejo-15.0.7/action-run.json");
const JOBS: &str = include_str!("fixtures/forgejo-17.0.2/action-run-jobs.json");
const LOG: &str = include_str!("fixtures/forgejo-17.0.2/action-job-log.txt");
const GITEA_RUN: &str = include_str!("fixtures/gitea-28.4.0/action-run.json");
const GITEA_JOBS: &str = include_str!("fixtures/gitea-28.4.0/action-run-jobs.json");

/// Answers requests in order; a request past the last reply gets HTTP 500.
struct Mock {
    host: String,
    root: PathBuf,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<Vec<String>>>,
}

impl Mock {
    fn new(replies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| panic!("{error}"));
        listener
            .set_nonblocking(true)
            .unwrap_or_else(|error| panic!("{error}"));
        let host = format!(
            "http://{}",
            listener.local_addr().unwrap_or_else(|e| panic!("{e}"))
        );
        let root = std::env::temp_dir().join(format!(
            "fjx-run-logs-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap_or_else(|error| panic!("{error}"));
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !stopped.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_nonblocking(false)
                            .unwrap_or_else(|error| panic!("{error}"));
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap_or_else(|error| panic!("{error}"));
                        let request = read_request(&mut stream);
                        let index = requests.len();
                        requests.push(request);
                        let response = replies.get(index).map_or(
                            "HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            String::as_str,
                        );
                        stream
                            .write_all(response.as_bytes())
                            .unwrap_or_else(|error| panic!("{error}"));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("{error}"),
                }
            }
            requests
        });
        Self {
            host,
            root,
            stop,
            worker: Some(worker),
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_fjx"))
            .args(args)
            .args(["--host", &self.host, "-R", "dalton/monolith"])
            .env_remove("FJX_HOST")
            .env_remove("FJX_REPO")
            .env_remove("FORGEJO_TOKEN")
            .env("FJX_TOKEN", "fake-test-token")
            .env("FJX_CONFIG", self.root.join("config.json"))
            .current_dir(&self.root)
            .output()
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// The request lines, for example `GET /api/v1/... HTTP/1.1`.
    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::Relaxed);
        self.worker
            .take()
            .unwrap_or_else(|| panic!("missing mock worker"))
            .join()
            .unwrap_or_else(|error| panic!("{error:?}"))
            .iter()
            .map(|request| request.lines().next().unwrap_or_default().to_owned())
            .collect()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = stream
            .read(&mut buffer)
            .unwrap_or_else(|error| panic!("{error}"));
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
        if bytes.windows(4).any(|part| part == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|error| panic!("{error}"))
}

fn reply(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn json(body: &str) -> String {
    reply("200 OK", "application/json", body)
}

fn text(body: &str) -> String {
    reply("200 OK", "text/plain; charset=utf-8", body)
}

fn get(path: &str) -> String {
    format!("GET /api/v1/repos/dalton/monolith/{path} HTTP/1.1")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap_or_else(|error| panic!("{error}"))
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn all_jobs_print_a_header_and_raw_log_and_skip_jobs_that_did_not_run() {
    let mock = Mock::new(vec![
        json(RUN),
        json(JOBS),
        text("build ok\n"),
        // A log without a final newline still ends its section on a new line.
        text(LOG.trim_end()),
    ]);
    let output = mock.run(&["run", "logs", "42"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "==> Build and E2E (job 4200, success)\nbuild ok\n==> Build and publish release (job 4201, failure)\n{LOG}==> Copy releases to GitHub (job 4202, skipped): no log\n"
        )
    );
    assert!(output.stderr.is_empty(), "{}", stderr(&output));
    // The skipped job has task_id 0: no log request is sent for it.
    assert_eq!(
        mock.finish(),
        [
            get("actions/runs/42"),
            get("actions/runs/42/jobs"),
            get("actions/jobs/4200/logs"),
            get("actions/jobs/4201/logs"),
        ]
    );
}

#[test]
fn failed_prints_only_failure_jobs() {
    let cancelled = JOBS.replacen("\"success\"", "\"cancelled\"", 1);
    let mock = Mock::new(vec![json(RUN), json(&cancelled), text(LOG)]);
    let output = mock.run(&["run", "logs", "42", "--failed"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("==> Build and publish release (job 4201, failure)\n{LOG}")
    );
    assert_eq!(
        mock.finish(),
        [
            get("actions/runs/42"),
            get("actions/runs/42/jobs"),
            get("actions/jobs/4201/logs"),
        ]
    );
}

#[test]
fn failed_without_a_failed_job_prints_a_note_and_exits_zero() {
    let passing = JOBS.replace("\"failure\"", "\"success\"");
    for json_flag in [false, true] {
        let mock = Mock::new(vec![json(RUN), json(&passing)]);
        let mut args = vec!["run", "logs", "42", "--failed"];
        if json_flag {
            args.push("--json");
        }
        let output = mock.run(&args);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(stdout(&output), if json_flag { "[]\n" } else { "" });
        assert_eq!(stderr(&output), "fjx: run 42 has no failed job\n");
        assert_eq!(mock.finish().len(), 2);
    }
}

#[test]
fn job_selects_by_exact_name_or_numeric_id() {
    for wanted in ["Build and publish release", "4201"] {
        let mock = Mock::new(vec![json(RUN), json(JOBS), text(LOG)]);
        let output = mock.run(&["run", "logs", "42", "--job", wanted]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(
            stdout(&output),
            format!("==> Build and publish release (job 4201, failure)\n{LOG}")
        );
        assert_eq!(mock.finish().last(), Some(&get("actions/jobs/4201/logs")));
    }
}

#[test]
fn job_prints_every_job_with_a_repeated_name() {
    let repeated = JOBS.replace("\"Build and E2E\"", "\"Build and publish release\"");
    let mock = Mock::new(vec![
        json(RUN),
        json(&repeated),
        text("one\n"),
        text("two\n"),
    ]);
    let output = mock.run(&["run", "logs", "42", "--job", "Build and publish release"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "==> Build and publish release (job 4200, success)\none\n==> Build and publish release (job 4201, failure)\ntwo\n"
    );
    assert_eq!(mock.finish().len(), 4);
}

#[test]
fn job_without_a_match_lists_the_job_names() {
    for wanted in ["build and e2e", "9999"] {
        let mock = Mock::new(vec![json(RUN), json(JOBS)]);
        let output = mock.run(&["run", "logs", "42", "--job", wanted]);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_eq!(
            stderr(&output),
            format!(
                "fjx: run 42 has no job named {wanted:?}; jobs: \"Build and E2E\", \"Build and publish release\", \"Copy releases to GitHub\"\n"
            )
        );
        assert_eq!(mock.finish().len(), 2);
    }
}

#[test]
fn a_running_job_prints_its_partial_log_with_a_note() {
    let running = JOBS.replace("\"failure\"", "\"running\"");
    let mock = Mock::new(vec![json(RUN), json(&running), text("partial\n")]);
    let output = mock.run(&["run", "logs", "42", "--job", "4201"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "==> Build and publish release (job 4201, running)\npartial\n"
    );
    assert_eq!(
        stderr(&output),
        "fjx: job 4201 (Build and publish release) is still running; its log is partial\n"
    );
    assert_eq!(mock.finish().len(), 3);
}

#[test]
fn json_gives_one_job_log_record_per_job() {
    let mock = Mock::new(vec![json(RUN), json(JOBS), text("build ok\n"), text(LOG)]);
    let output = mock.run(&["run", "logs", "42", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let value: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        value[2],
        serde_json::json!({
            "kind": "job_log",
            "run_id": 42,
            "job_id": 4202,
            "name": "Copy releases to GitHub",
            "status": "skipped",
            "attempt": 1,
            "html_url": "https://forge.example/dalton/monolith/actions/runs/42/jobs/2/attempt/1",
            "log": null,
        })
    );
    assert_eq!(value[0]["log"], "build ok\n");
    assert_eq!(value[1]["log"], LOG);
    assert_eq!(value.as_array().map(Vec::len), Some(3));
    assert_eq!(mock.finish().len(), 4);

    let mock = Mock::new(vec![json(RUN), json(JOBS), text(LOG)]);
    let output = mock.run(&[
        "run",
        "logs",
        "42",
        "--failed",
        "--json",
        "--fields",
        "job_id,log",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let value: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(value, serde_json::json!([{ "job_id": 4201, "log": LOG }]));
}

#[test]
fn a_jobs_404_on_an_existing_run_says_forgejo_16_is_needed() {
    let mock = Mock::new(vec![
        json(RUN),
        reply(
            "404 Not Found",
            "application/json",
            r#"{"message":"not found"}"#,
        ),
    ]);
    let output = mock.run(&["run", "logs", "42"]);
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains("fjx run logs needs Forgejo 16 or newer"),
        "{}",
        stderr(&output)
    );
    assert_eq!(mock.finish().len(), 2);
}

#[test]
fn a_missing_run_is_a_plain_http_error() {
    let mock = Mock::new(vec![reply(
        "404 Not Found",
        "application/json",
        r#"{"message":"run with id 42: resource does not exist"}"#,
    )]);
    let output = mock.run(&["run", "logs", "42"]);
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty());
    assert!(!stderr(&output).contains("Forgejo 16"));
    assert_eq!(mock.finish(), [get("actions/runs/42")]);
}

#[test]
fn header_fields_use_the_plain_output_encoding() {
    let odd = JOBS.replace("\"Build and E2E\"", r#""a\tb\u001b[31m""#);
    let mock = Mock::new(vec![json(RUN), json(&odd), text("x\n")]);
    let output = mock.run(&["run", "logs", "42", "--job", "4200"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "==> a\\tb\\u{1B}[31m (job 4200, success)\nx\n"
    );
}

#[test]
fn flags_are_checked_before_any_request() {
    let mock = Mock::new(Vec::new());
    for args in [
        vec!["run", "logs", "42", "--job", "a", "--failed"],
        vec!["run", "logs", "42", "--job", ""],
        vec!["run", "logs", "0"],
        vec!["run", "logs"],
        vec!["run", "view", "42", "--failed"],
        vec!["run", "logs", "42", "--dry-run"],
    ] {
        let output = mock.run(&args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&output)
        );
        assert!(output.stdout.is_empty());
    }
    assert!(mock.finish().is_empty());
}

#[test]
fn help_and_schema_describe_run_logs() {
    let help = Command::new(env!("CARGO_BIN_EXE_fjx"))
        .args(["run", "logs", "--job", "x", "--failed", "--help"])
        .output()
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(help.status.code(), Some(0), "{}", stderr(&help));
    let help = stdout(&help);
    for part in [
        "Usage: fjx run logs ID",
        "--job NAME|ID",
        "--failed",
        "Forgejo 16 or newer, or Gitea (checked with 28.4.0)",
        "conclusion failure",
        "Output fields: kind, run_id, job_id, name, status, attempt, html_url, log",
    ] {
        assert!(help.contains(part), "{part}: {help}");
    }
    let schema = Command::new(env!("CARGO_BIN_EXE_fjx"))
        .args(["schema", "run", "logs", "--json"])
        .output()
        .unwrap_or_else(|error| panic!("{error}"));
    let schema: Value =
        serde_json::from_slice(&schema.stdout).unwrap_or_else(|error| panic!("{error}"));
    let command = &schema["commands"][0];
    assert_eq!(command["name"], "run logs");
    assert_eq!(command["write"], false);
    assert_eq!(
        command["positionals"],
        serde_json::json!([{ "name": "id", "required": true }])
    );
    assert!(
        command["mutually_exclusive"]
            .as_array()
            .is_some_and(|groups| groups.contains(&serde_json::json!(["--job", "--failed"])))
    );
}

#[test]
fn gitea_jobs_object_prints_each_conclusion_and_log() {
    let mock = Mock::new(vec![
        json(GITEA_RUN),
        json(GITEA_JOBS),
        text("lint\n"),
        text("test\n"),
        text("check\n"),
        text("package\n"),
    ]);
    let output = mock.run(&["run", "logs", "10498"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "==> lint (job 139095, failure)\nlint\n==> test (job 139096, failure)\ntest\n==> check (job 139097, success)\ncheck\n==> package (job 139098, failure)\npackage\n"
    );
    assert!(output.stderr.is_empty(), "{}", stderr(&output));
    assert_eq!(
        mock.finish(),
        [
            get("actions/runs/10498"),
            get("actions/runs/10498/jobs"),
            get("actions/jobs/139095/logs"),
            get("actions/jobs/139096/logs"),
            get("actions/jobs/139097/logs"),
            get("actions/jobs/139098/logs"),
        ]
    );
}

#[test]
fn gitea_failed_matches_the_failure_conclusion() {
    let mock = Mock::new(vec![
        json(GITEA_RUN),
        json(GITEA_JOBS),
        text("a\n"),
        text("b\n"),
        text("c\n"),
    ]);
    let output = mock.run(&["run", "logs", "10498", "--failed", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let value: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        value[0],
        serde_json::json!({
            "kind": "job_log",
            "run_id": 10498,
            "job_id": 139_095,
            "name": "lint",
            "status": "failure",
            "attempt": 1,
            "html_url": "https://gitea.example/owner/project/actions/runs/10498/jobs/139095",
            "log": "a\n",
        })
    );
    let ids: Vec<_> = value
        .as_array()
        .map(|jobs| jobs.iter().map(|job| job["job_id"].clone()).collect())
        .unwrap_or_default();
    assert_eq!(ids, [139_095, 139_096, 139_098]);
    assert_eq!(
        mock.finish()[2..],
        [
            get("actions/jobs/139095/logs"),
            get("actions/jobs/139096/logs"),
            get("actions/jobs/139098/logs"),
        ]
    );
}

#[test]
fn gitea_jobs_that_never_started_have_no_log() {
    for (fixture, header) in [
        (
            include_str!("fixtures/gitea-28.4.0/action-run-jobs-cancelled.json"),
            "==> release (job 139472, cancelled): no log\n",
        ),
        (
            include_str!("fixtures/gitea-28.4.0/action-run-jobs-skipped.json"),
            "==> mirror (job 139656, skipped): no log\n",
        ),
    ] {
        let mock = Mock::new(vec![json(GITEA_RUN), json(fixture)]);
        let output = mock.run(&["run", "logs", "10498"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(stdout(&output), header);
        // started_at is the Unix epoch: no log request is sent.
        assert_eq!(mock.finish().len(), 2);
    }
}

#[test]
fn gitea_in_progress_job_prints_its_partial_log_with_a_note() {
    let running = include_str!("fixtures/gitea-28.4.0/action-run-jobs-running.json");
    let mock = Mock::new(vec![json(GITEA_RUN), json(running), text("partial\n")]);
    let output = mock.run(&["run", "logs", "10498", "--job", "test"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "==> test (job 139640, in_progress)\npartial\n"
    );
    assert_eq!(
        stderr(&output),
        "fjx: job 139640 (test) is still running; its log is partial\n"
    );
    assert_eq!(mock.finish().last(), Some(&get("actions/jobs/139640/logs")));
}

#[test]
fn gitea_jobs_on_later_pages_are_read_too() {
    // Two jobs per page, as Gitea pages at its default size.
    let jobs: Value = serde_json::from_str(GITEA_JOBS).unwrap_or_else(|error| panic!("{error}"));
    let page = |range: std::ops::Range<usize>| {
        serde_json::json!({ "jobs": jobs["jobs"].as_array().map(|all| all[range].to_vec()), "total_count": 4 })
            .to_string()
    };
    let mock = Mock::new(vec![
        json(GITEA_RUN),
        json(&page(0..2)),
        json(&page(2..4)),
        text("a\n"),
        text("b\n"),
        text("c\n"),
    ]);
    let output = mock.run(&["run", "logs", "10498", "--failed"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "==> lint (job 139095, failure)\na\n==> test (job 139096, failure)\nb\n==> package (job 139098, failure)\nc\n"
    );
    assert_eq!(
        mock.finish()[..3],
        [
            get("actions/runs/10498"),
            get("actions/runs/10498/jobs"),
            get("actions/runs/10498/jobs?page=2"),
        ]
    );
}

#[test]
fn gitea_jobs_short_of_their_total_are_a_data_error() {
    let short = r#"{"jobs":[],"total_count":4}"#;
    let mock = Mock::new(vec![
        json(GITEA_RUN),
        json(
            GITEA_JOBS
                .replace("\"total_count\": 4", "\"total_count\": 5")
                .as_str(),
        ),
        json(short),
    ]);
    let output = mock.run(&["run", "logs", "10498"]);
    assert_eq!(output.status.code(), Some(7), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains("page 2 is empty but the run reports 5 jobs"),
        "{}",
        stderr(&output)
    );
    assert_eq!(mock.finish().len(), 3);
}

#[test]
fn gitea_failed_without_a_failed_job_prints_a_note() {
    let running = include_str!("fixtures/gitea-28.4.0/action-run-jobs-running.json");
    let mock = Mock::new(vec![json(GITEA_RUN), json(running)]);
    let output = mock.run(&["run", "logs", "10498", "--failed"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
    assert_eq!(stderr(&output), "fjx: run 10498 has no failed job\n");
    assert_eq!(mock.finish().len(), 2);
}
