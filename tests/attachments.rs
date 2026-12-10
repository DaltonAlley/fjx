use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread;

use serde_json::{Value, json};

/// Run fjx against a server that answers each request with the next
/// response, and return what fjx sent.
fn run(args: &[&str], responses: Vec<(u16, Value)>) -> (Output, Vec<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| panic!("{error:?}"));
    let address = listener
        .local_addr()
        .unwrap_or_else(|error| panic!("{error:?}"));
    listener
        .set_nonblocking(true)
        .unwrap_or_else(|error| panic!("{error}"));
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, value) in responses {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            return requests;
                        }
                        thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream
                .set_nonblocking(false)
                .unwrap_or_else(|error| panic!("{error:?}"));
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap_or_else(|error| panic!("{error:?}"));
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let count = stream
                    .read(&mut buffer)
                    .unwrap_or_else(|error| panic!("{error:?}"));
                if count == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            requests.push(String::from_utf8(bytes).unwrap_or_else(|error| panic!("{error:?}")));
            let body = value.to_string();
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap_or_else(|error| panic!("{error:?}"));
        }
        requests
    });
    let output = Command::new(env!("CARGO_BIN_EXE_fjx"))
        .args(args)
        .args(["--host", &format!("http://{address}"), "-R", "owner/repo"])
        .env("FJX_TOKEN", "test-token")
        .env("FJX_CONFIG", "/nonexistent/fjx-attachments")
        .env_remove("FJX_HOST")
        .env_remove("FJX_REPO")
        .env_remove("FORGEJO_TOKEN")
        .output()
        .unwrap_or_else(|error| panic!("{error:?}"));
    (
        output,
        server.join().unwrap_or_else(|error| panic!("{error:?}")),
    )
}

fn temp_dir(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("fjx-attachments-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap_or_else(|error| panic!("{error:?}"));
    directory
}

fn write_file(directory: &std::path::Path, name: &str, contents: &str) -> String {
    let path = directory.join(name);
    fs::write(&path, contents).unwrap_or_else(|error| panic!("{error:?}"));
    path.to_string_lossy().into_owned()
}

fn fixture(name: &str) -> Value {
    let text = match name {
        "issue" => include_str!("fixtures/forgejo-15.0.7/issue.json"),
        _ => include_str!("fixtures/forgejo-15.0.7/pull-request.json"),
    };
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{error:?}"))
}

fn attachment(id: u64, name: &str) -> Value {
    // Gitea and Forgejo answer with the same shape; uuid and download_count
    // are ignored.
    json!({"id":id,"name":name,"size":5,"download_count":0,"uuid":"0b5f","created_at":"2026-12-10T12:00:00Z","browser_download_url":format!("https://forge.example/attachments/{id}")})
}

fn settings() -> (u16, Value) {
    (
        200,
        json!({"enabled":true,"allowed_types":".png,.txt","max_size":4,"max_files":5}),
    )
}

fn body_of(request: &str) -> &str {
    request.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// The multipart request must carry the file in an `attachment` field, the
/// form Forgejo and Gitea both read.
fn assert_multipart(request: &str, name: &str, contents: &str) {
    let content_type = header(request, "content-type").unwrap_or_default();
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap_or_else(|| panic!("not multipart: {content_type}"));
    let body = body_of(request);
    assert_eq!(
        header(request, "content-length"),
        Some(body.len().to_string().as_str())
    );
    assert_eq!(
        body,
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n{contents}\r\n--{boundary}--\r\n"
        )
    );
    assert!(!contents.contains(boundary));
}

#[test]
fn issue_create_uploads_each_file_then_links_them_in_the_body() {
    let directory = temp_dir("issue-create");
    let before = write_file(&directory, "before.png", "PNG-1");
    let log = write_file(&directory, "run.txt", "log");
    let body = format!("Before: ![old]({before})\n");
    let mut linked = fixture("issue");
    linked["body"] = json!("edited");
    let (output, requests) = run(
        &[
            "issue", "create", "--title", "Crash", "--body", &body, "--attach", &before,
            "--attach", &log,
        ],
        vec![
            settings(),
            (201, fixture("issue")),
            (201, attachment(1, "before.png")),
            (201, attachment(2, "run.txt")),
            (201, linked),
        ],
    );
    assert!(requests[0].starts_with("GET /api/v1/settings/attachment "));
    let requests = &requests[1..];
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "https://forge.example/dalton/monolith/issues/12\n"
    );
    assert_eq!(requests.len(), 4);
    assert!(requests[0].starts_with("POST /api/v1/repos/owner/repo/issues HTTP/1.1"));
    assert!(
        requests[1]
            .starts_with("POST /api/v1/repos/owner/repo/issues/12/assets?name=before.png HTTP/1.1")
    );
    assert_multipart(&requests[1], "before.png", "PNG-1");
    assert!(
        requests[2]
            .starts_with("POST /api/v1/repos/owner/repo/issues/12/assets?name=run.txt HTTP/1.1")
    );
    assert_multipart(&requests[2], "run.txt", "log");
    assert!(requests[3].starts_with("PATCH /api/v1/repos/owner/repo/issues/12 HTTP/1.1"));
    let edit: Value =
        serde_json::from_str(body_of(&requests[3])).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        edit,
        json!({"body": "Before: ![old](https://forge.example/attachments/1)\n\n[run.txt](https://forge.example/attachments/2)"})
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn pr_create_links_files_through_the_pull_request_route() {
    let directory = temp_dir("pr-create");
    let shot = write_file(&directory, "after.png", "PNG-2");
    let (output, requests) = run(
        &[
            "pr", "create", "--head", "feature", "--base", "main", "--title", "Fix", "--attach",
            &shot, "--json",
        ],
        vec![
            settings(),
            (201, fixture("pull")),
            (201, attachment(3, "after.png")),
            (200, fixture("pull")),
        ],
    );
    assert!(requests[0].starts_with("GET /api/v1/settings/attachment "));
    let requests = &requests[1..];
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(value["kind"], "pull_request");
    // Pull requests share issue numbers, so files go to the issue route.
    assert!(
        requests[1]
            .starts_with("POST /api/v1/repos/owner/repo/issues/8/assets?name=after.png HTTP/1.1")
    );
    assert!(requests[2].starts_with("PATCH /api/v1/repos/owner/repo/pulls/8 HTTP/1.1"));
    assert_eq!(
        body_of(&requests[2]),
        "{\"body\":\"![after.png](https://forge.example/attachments/3)\"}"
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn comments_attach_files_to_the_new_comment() {
    let directory = temp_dir("comment");
    let shot = write_file(&directory, "after.png", "PNG-3");
    let comment = json!({"id":44,"html_url":"https://forge.example/dalton/monolith/pulls/8#issuecomment-44","body":"x"});
    for group in ["issue", "pr"] {
        let (output, requests) = run(
            &[
                group,
                "comment",
                "8",
                "--body",
                "After: ![after](after.png)",
                "--attach",
                &shot,
                "--json",
            ],
            vec![
                settings(),
                (201, comment.clone()),
                (201, attachment(5, "after.png")),
                (200, comment.clone()),
            ],
        );
        assert!(requests[0].starts_with("GET /api/v1/settings/attachment "));
        let requests = &requests[1..];
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(value["id"], 44);
        assert!(requests[0].starts_with("POST /api/v1/repos/owner/repo/issues/8/comments "));
        assert!(requests[1].starts_with(
            "POST /api/v1/repos/owner/repo/issues/comments/44/assets?name=after.png HTTP/1.1"
        ));
        assert_multipart(&requests[1], "after.png", "PNG-3");
        assert!(
            requests[2].starts_with("PATCH /api/v1/repos/owner/repo/issues/comments/44 HTTP/1.1")
        );
        assert_eq!(
            body_of(&requests[2]),
            "{\"body\":\"After: ![after](https://forge.example/attachments/5)\"}"
        );
    }
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn a_failed_upload_names_what_was_written_and_stops() {
    let directory = temp_dir("failed-upload");
    let first = write_file(&directory, "a.png", "A");
    let second = write_file(&directory, "b.png", "B");
    let (output, requests) = run(
        &[
            "issue", "create", "--title", "Crash", "--attach", &first, "--attach", &second,
        ],
        vec![
            settings(),
            (201, fixture("issue")),
            (201, attachment(1, "a.png")),
            (400, json!({"message":"file type is not allowed"})),
        ],
    );
    assert!(requests[0].starts_with("GET /api/v1/settings/attachment "));
    let requests = &requests[1..];
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with(
            "fjx: issue #12 was created at https://forge.example/dalton/monolith/issues/12, but uploading b.png failed after uploading a.png: "
        ),
        "{stderr}"
    );
    assert!(stderr.contains("file type is not allowed"), "{stderr}");
    // No body edit follows a failed upload, and nothing is retried.
    assert_eq!(requests.len(), 3);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn dry_run_plans_every_write_without_sending_one() {
    let directory = temp_dir("dry-run");
    let shot = write_file(&directory, "shot.png", "PNG");
    let (output, requests) = run(
        &[
            "issue",
            "comment",
            "12",
            "--body",
            "See",
            "--attach",
            &shot,
            "--dry-run",
            "--json",
        ],
        vec![settings()],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The settings read is the only request.
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("GET /api/v1/settings/attachment "));
    let plan: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error:?}"));
    let methods: Vec<&str> = plan
        .as_array()
        .unwrap_or_else(|| panic!("expected array"))
        .iter()
        .map(|request| request["method"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(methods, ["POST", "POST", "PATCH"]);
    assert!(
        plan[1]["url"]
            .as_str()
            .unwrap_or_default()
            .ends_with("/repos/owner/repo/issues/comments/{id}/assets?name=shot.png")
    );
    assert_eq!(plan[1]["body"]["size"], 3);
    assert_eq!(
        plan[2]["body"]["body"],
        "See\n\n![shot.png]({attachment:shot.png})"
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn attach_uploads_one_file_to_an_existing_issue_or_pull_request() {
    let directory = temp_dir("attach");
    let shot = write_file(&directory, "shot.png", "PNG-4");
    for group in ["issue", "pr"] {
        let (output, requests) = run(
            &[
                group,
                "attach",
                "8",
                &shot,
                "--name",
                "ui \"after\".png",
                "--json",
            ],
            vec![(201, attachment(7, "ui \"after\".png"))],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "{\"kind\":\"attachment\",\"id\":7,\"name\":\"ui \\\"after\\\".png\",\"size\":5,\"browser_download_url\":\"https://forge.example/attachments/7\",\"created_at\":\"2026-12-10T12:00:00Z\"}\n"
        );
        assert!(requests[0].starts_with(
            "POST /api/v1/repos/owner/repo/issues/8/assets?name=ui%20%22after%22.png HTTP/1.1"
        ));
        assert_multipart(&requests[0], "ui %22after%22.png", "PNG-4");
    }
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn attach_errors_fail_before_any_write() {
    let directory = temp_dir("errors");
    let first = write_file(&directory, "same.png", "1");
    fs::create_dir_all(directory.join("other")).unwrap_or_else(|error| panic!("{error:?}"));
    let second = write_file(&directory.join("other"), "same.png", "2");
    let missing = directory.join("missing.png").to_string_lossy().into_owned();
    let folder = directory.to_string_lossy().into_owned();
    let cases: [(Vec<&str>, i32); 4] = [
        (
            vec![
                "issue", "create", "--title", "x", "--attach", &first, "--attach", &second,
            ],
            2,
        ),
        (
            vec!["issue", "create", "--title", "x", "--attach", &missing],
            8,
        ),
        (
            vec!["issue", "edit", "12", "--title", "x", "--attach", &first],
            2,
        ),
        (vec!["pr", "attach", "8", &folder], 2),
    ];
    for (arguments, code) in cases {
        let (output, requests) = run(&arguments, vec![]);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(requests.is_empty(), "{arguments:?}");
    }
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn server_settings_refuse_files_before_the_create() {
    let directory = temp_dir("settings");
    let binary = write_file(&directory, "tool.exe", "MZ");
    let large = write_file(&directory, "big.png", &"x".repeat(5 * 1024 * 1024 + 1));
    let cases = [
        (
            &binary,
            "this server does not accept tool.exe as an attachment; it accepts .png, .txt",
        ),
        (
            &large,
            "big.png is larger than this server's 4 MiB attachment limit",
        ),
    ];
    for (path, message) in cases {
        let (output, requests) = run(
            &["issue", "create", "--title", "x", "--attach", path],
            vec![settings()],
        );
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!(
                "fjx: {message}
"
            )
        );
        assert_eq!(requests.len(), 1, "only the settings read");
    }
    let (output, _) = run(
        &["pr", "comment", "8", "--body", "x", "--attach", &binary],
        vec![(
            200,
            json!({"enabled":false,"allowed_types":"","max_size":4,"max_files":5}),
        )],
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "fjx: this server has attachments turned off
"
    );
    // A server without the settings route is not checked, and content-type
    // rules are left to the server.
    let comment = json!({"id":44,"html_url":"https://forge.example/c/44","body":"x"});
    for settings in [
        (404, json!({"message":"not found"})),
        (
            200,
            json!({"enabled":true,"allowed_types":".png,application/*","max_size":0,"max_files":5}),
        ),
    ] {
        let (output, requests) = run(
            &["issue", "comment", "8", "--body", "x", "--attach", &binary],
            vec![
                settings,
                (201, comment.clone()),
                (201, attachment(1, "tool.exe")),
                (200, comment.clone()),
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(requests.len(), 4);
    }
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn attach_to_an_existing_comment_checks_its_issue_and_links_it() {
    let directory = temp_dir("existing-comment");
    let shot = write_file(&directory, "shot.png", "PNG-5");
    let comment = json!({"id":44,"body":"See ![x](shot.png)","issue_url":"https://forge.example/owner/repo/issues/1","pull_request_url":""});
    let (output, requests) = run(
        &["issue", "attach", "1", &shot, "--comment", "44", "--link"],
        vec![
            (200, comment.clone()),
            (201, attachment(6, "shot.png")),
            (200, comment),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(requests[0].starts_with("GET /api/v1/repos/owner/repo/issues/comments/44 HTTP/1.1"));
    assert!(requests[1].starts_with(
        "POST /api/v1/repos/owner/repo/issues/comments/44/assets?name=shot.png HTTP/1.1"
    ));
    assert_multipart(&requests[1], "shot.png", "PNG-5");
    assert!(requests[2].starts_with("PATCH /api/v1/repos/owner/repo/issues/comments/44 HTTP/1.1"));
    assert_eq!(
        body_of(&requests[2]),
        "{\"body\":\"See ![x](https://forge.example/attachments/6)\"}"
    );

    // Without --link the comment is only checked, and its body kept.
    let pr_comment = json!({"id":45,"body":"x","issue_url":"","pull_request_url":"https://forge.example/owner/repo/pulls/8"});
    let (output, requests) = run(
        &["pr", "attach", "8", &shot, "--comment", "45"],
        vec![(200, pr_comment), (201, attachment(7, "shot.png"))],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2);
    assert!(requests[1].contains("/issues/comments/45/assets?name=shot.png "));
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn a_comment_on_another_issue_is_refused_before_any_write() {
    let directory = temp_dir("other-comment");
    let shot = write_file(&directory, "shot.png", "PNG");
    let comment = json!({"id":44,"body":"x","issue_url":"https://forge.example/owner/repo/issues/2","pull_request_url":""});
    let (output, requests) = run(
        &["issue", "attach", "1", &shot, "--comment", "44"],
        vec![(200, comment)],
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "fjx: comment 44 is on #2, not #1\n"
    );
    assert_eq!(requests.len(), 1);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn link_appends_to_the_issue_body_and_reports_a_failed_edit() {
    let directory = temp_dir("link");
    let shot = write_file(&directory, "shot.png", "PNG");
    let mut pull = fixture("pull");
    pull["body"] = json!("Fix.");
    let (output, requests) = run(
        &["pr", "attach", "8", &shot, "--link"],
        vec![
            (200, pull.clone()),
            (201, attachment(8, "shot.png")),
            (403, json!({"message":"forbidden"})),
        ],
    );
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty());
    assert!(requests[0].starts_with("GET /api/v1/repos/owner/repo/issues/8 HTTP/1.1"));
    assert!(requests[2].starts_with("PATCH /api/v1/repos/owner/repo/issues/8 HTTP/1.1"));
    assert_eq!(
        body_of(&requests[2]),
        "{\"body\":\"Fix.\\n\\n![shot.png](https://forge.example/attachments/8)\"}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with(
            "fjx: shot.png was uploaded to #8 at https://forge.example/attachments/8, but linking it in the body failed: "
        ),
        "{stderr}"
    );

    // A dry run reads the body and plans both writes.
    let (output, requests) = run(
        &["pr", "attach", "8", &shot, "--link", "--dry-run", "--json"],
        vec![(200, pull)],
    );
    assert!(output.status.success());
    assert_eq!(requests.len(), 1);
    let plan: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(plan[0]["method"], "POST");
    assert_eq!(plan[1]["method"], "PATCH");
    assert_eq!(
        plan[1]["body"]["body"],
        "Fix.\n\n![shot.png]({attachment:shot.png})"
    );
    let _ = fs::remove_dir_all(directory);
}
