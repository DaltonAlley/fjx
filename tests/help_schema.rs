#![allow(
    dead_code,
    reason = "test harness imports private binary modules directly"
)]

#[path = "../src/args.rs"]
mod args;
#[path = "../src/error.rs"]
mod error;
#[path = "../src/help.rs"]
mod help;
#[path = "../src/output.rs"]
mod output;

use serde_json::Value;
use std::collections::BTreeSet;
use std::process::{Command, Stdio};

fn path(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn schema(words: &[&str]) -> Value {
    let outcome = help::schema(&path(words)).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(outcome.code, 0);
    serde_json::from_slice(&outcome.bytes).unwrap_or_else(|error| panic!("{error}"))
}

fn text(words: &[&str]) -> String {
    let outcome = help::render(&path(words)).unwrap_or_else(|error| panic!("{error}"));
    String::from_utf8(outcome.bytes).unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn concise_root_preserves_version_and_api_contract() {
    let root = text(&[]);
    assert!(root.starts_with(concat!(
        "fjx ",
        env!("CARGO_PKG_VERSION"),
        " - a Forgejo CLI for people, scripts and agents\n"
    )));
    assert!(root.contains("fjx api PATH"));
    assert!(root.len() < 1200);
    assert!(!root.contains("--match-head"));
}

#[test]
fn all_group_and_leaf_help_comes_from_schema_metadata() {
    let root = schema(&[]);
    assert_eq!(root["schema_version"], 1);
    let commands = root["commands"]
        .as_array()
        .unwrap_or_else(|| panic!("commands array"));
    let mut names = BTreeSet::new();
    for command in commands {
        let name = command["name"]
            .as_str()
            .unwrap_or_else(|| panic!("command name"));
        assert!(names.insert(name));
        let words: Vec<_> = name.split_whitespace().collect();
        let leaf = schema(&words);
        assert_eq!(leaf["commands"].as_array().map(Vec::len), Some(1));
        let rendered = text(&words);
        assert!(
            rendered.contains(command["usage"].as_str().unwrap_or_default()),
            "{name}"
        );
        assert!(rendered.contains("Example:"), "{name}");
        assert!(command["flags"].is_array());
        assert!(command["examples"].is_array());
        assert!(command["write"].is_boolean());
        assert!(command["destructive"].is_boolean());
        let fields = command["output_fields"]
            .as_array()
            .unwrap_or_else(|| panic!("fields array"));
        let mut seen = BTreeSet::new();
        for field in fields {
            let field = field.as_str().unwrap_or_else(|| panic!("field name"));
            assert!(!field.is_empty());
            assert!(field.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
            assert!(seen.insert(field));
            assert!(!field.contains("token"));
            assert!(rendered.contains(field));
        }
    }
    for group in [
        "auth",
        "repo",
        "issue",
        "pr",
        "run",
        "release",
        "label",
        "milestone",
        "branch",
        "workflow",
    ] {
        let group_schema = schema(&[group]);
        let rendered = text(&[group]);
        for command in group_schema["commands"]
            .as_array()
            .unwrap_or_else(|| panic!("group commands"))
        {
            assert!(
                command["name"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with(&format!("{group} "))
            );
            assert!(rendered.contains(command["usage"].as_str().unwrap_or_default()));
        }
        assert!(!rendered.contains("fjx api PATH"));
    }
}

#[test]
fn leaf_help_explains_filters_defaults_and_safety() {
    let list = text(&["issue", "list"]);
    for flag in [
        "--search",
        "--since",
        "--before",
        "--sort",
        "default 30",
        "default open",
    ] {
        assert!(list.contains(flag), "{flag}");
    }
    let merge = text(&["pr", "merge"]);
    for flag in [
        "--match-head",
        "--auto",
        "--yes",
        "--dry-run",
        "never retried",
    ] {
        assert!(merge.contains(flag), "{flag}");
    }
    assert!(!merge.contains("--with-token"));
    assert!(text(&["pr", "review"]).contains("--comments-file"));
    assert!(text(&["issue", "view"]).contains("--human"));
}

#[test]
fn unknown_paths_are_usage_errors_with_scoped_hints() {
    for words in [
        &["unknown"][..],
        &["issue", "unknown"],
        &["pr", "merge", "extra"],
    ] {
        let error = help::render(&path(words))
            .err()
            .unwrap_or_else(|| panic!("expected error"));
        assert_eq!(error.code(), 2);
        assert!(error.to_string().contains("fjx help"));
        assert!(help::schema(&path(words)).is_err());
    }
}

#[test]
fn projection_uses_typed_metadata_and_rejects_raw_commands() {
    let fields = help::output_fields(&args::Command::Issue(args::IssueArgs::View { number: 1 }))
        .unwrap_or_else(|| panic!("issue fields"));
    assert_eq!(
        fields,
        help::output_fields_for("issue", "view").unwrap_or_default()
    );
    assert!(fields.contains(&"title"));
    assert!(help::output_fields(&args::Command::Help { path: vec![] }).is_none());
    assert!(help::output_fields_for("missing", "view").is_none());
    assert!(
        help::output_fields_for("pr", "files")
            .unwrap_or_default()
            .contains(&"filename")
    );
    assert!(
        help::output_fields_for("issue", "comment")
            .unwrap_or_default()
            .contains(&"id")
    );
}

#[test]
fn structured_arguments_expose_requirements_without_parsing_usage() {
    let create = schema(&["issue", "create"]);
    assert_eq!(
        create["commands"][0]["required_flags"],
        serde_json::json!(["--title"])
    );
    assert_eq!(create["commands"][0]["positionals"], serde_json::json!([]));
    assert!(text(&["issue", "create"]).contains("Required flags: --title"));
    let review = schema(&["pr", "review"]);
    assert_eq!(
        review["commands"][0]["required_flags"],
        serde_json::json!(["--event"])
    );
    assert_eq!(
        review["commands"][0]["enum_values"]["--event"],
        serde_json::json!(["approve", "request-changes", "comment"])
    );
    assert_eq!(
        review["commands"][0]["positionals"],
        serde_json::json!([{ "name": "number", "required": true }])
    );
    let merge = schema(&["pr", "merge"]);
    assert_eq!(
        merge["commands"][0]["required_flags"],
        serde_json::json!(["--yes"])
    );
    assert_eq!(
        merge["commands"][0]["enum_values"]["--style"],
        serde_json::json!(["merge", "rebase", "rebase-merge", "squash"])
    );
    for group in [
        "issue",
        "pr",
        "run",
        "release",
        "label",
        "milestone",
        "branch",
    ] {
        assert_eq!(
            schema(&[group, "list"])["commands"][0]["required_flags"],
            serde_json::json!([])
        );
    }
    let comment = schema(&["issue", "comment"]);
    assert_eq!(
        comment["commands"][0]["required_flags"],
        serde_json::json!([])
    );
    assert_eq!(
        comment["commands"][0]["required_one_of"],
        serde_json::json!([["--body", "--body-file"]])
    );
    assert_eq!(
        schema(&["pr", "review-comments"])["commands"][0]["positionals"],
        serde_json::json!([{ "name": "number", "required": true }, { "name": "review_id", "required": true }])
    );
    let issue = help::output_fields_for("issue", "view").unwrap_or_default();
    assert!(issue.contains(&"milestone"));
    let reviews = help::output_fields_for("pr", "reviews").unwrap_or_default();
    assert!(reviews.contains(&"submitted_at"));
    assert!(!reviews.contains(&"path"));
    assert!(!reviews.contains(&"created_at"));
    assert!(
        help::output_fields_for("pr", "comment")
            .unwrap_or_default()
            .contains(&"id")
    );
}

#[test]
fn command_help_and_schema_skip_context_stdin_and_network() {
    for words in [
        &["help", "issue", "create"][..],
        &["pr", "review", "--help"],
        &["schema", "pr", "files", "--json"],
    ] {
        let result = run_offline(words);
        assert!(
            result.status.success(),
            "{words:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(result.stderr.is_empty());
        assert!(!result.stdout.is_empty());
    }
}

fn run_offline(words: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_fjx"))
        .args(words)
        .env("FJX_HOST", "not a valid URL")
        .env("FJX_REPO", "invalid/repo/extra")
        .env_remove("FJX_TOKEN")
        .env_remove("FORGEJO_TOKEN")
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("{error}"))
}

fn assert_prints_help(words: &[&str]) {
    let bare = run_offline(words);
    let help = run_offline(&[words, &["--help"]].concat());
    assert_eq!(bare.status.code(), Some(0), "{words:?}");
    assert_eq!(help.status.code(), Some(0), "{words:?} --help");
    assert!(
        bare.stderr.is_empty(),
        "{words:?}: {}",
        String::from_utf8_lossy(&bare.stderr)
    );
    assert!(!bare.stdout.is_empty(), "{words:?}");
    assert_eq!(bare.stdout, help.stdout, "{words:?}");
}

#[test]
fn bare_command_and_bare_groups_print_their_help() {
    assert_prints_help(&[]);
    // Every group in the schema, so a new group is covered automatically.
    let root = schema(&[]);
    let groups: BTreeSet<_> = root["commands"]
        .as_array()
        .unwrap_or_else(|| panic!("commands array"))
        .iter()
        .filter_map(|command| command["name"].as_str()?.split_once(' '))
        .map(|(group, _)| group)
        .collect();
    assert!(
        groups.contains("issue") && groups.contains("mcp"),
        "{groups:?}"
    );
    for group in groups {
        assert_prints_help(&[group]);
    }
    // Only a bare group changes: unknown commands and actions, flags without
    // a command, a group with flags, and `api` without PATH stay usage errors.
    for (words, hint) in [
        (&["nope"][..], "run fjx --help"),
        (&["issue", "nope"], "run fjx issue --help"),
        (&["issue", "--json"], "run fjx issue --help"),
        (&["--json"], "run fjx --help"),
        (&["-R", "o/r"], "run fjx --help"),
        (&["api"], "run fjx api --help"),
    ] {
        let output = run_offline(words);
        assert_eq!(output.status.code(), Some(2), "{words:?}");
        assert!(output.stdout.is_empty(), "{words:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(hint), "{words:?}: {stderr}");
    }
}

#[test]
fn client_integration_commands_and_flags_are_documented() {
    let list = schema(&["auth", "list"]);
    assert_eq!(
        list["commands"][0]["output_fields"],
        serde_json::json!(["kind", "host", "user", "default", "ssh_aliases"])
    );
    assert_eq!(list["commands"][0]["write"], false);
    assert!(text(&["auth"]).contains("fjx auth list"));
    assert!(text(&["auth", "list"]).contains("no request"));
    for create in [&["issue", "create"][..], &["pr", "create"]] {
        assert!(text(create).contains(
            "Stdout: plain output after a successful create is only the new URL on one line"
        ));
        assert!(
            schema(create)["commands"][0]["constraints"]
                .to_string()
                .contains("only the new URL on one line")
        );
    }
}

#[test]
fn api_include_is_documented_in_help_and_schema() {
    let api = schema(&["api"]);
    assert!(
        api["commands"][0]["flags"]
            .to_string()
            .contains("--include")
    );
    assert!(
        api["commands"][0]["constraints"]
            .to_string()
            .contains("every page with --paginate")
    );
    let help = text(&["api"]);
    assert!(help.contains("--include"));
    assert!(help.contains("Set-Cookie is dropped"));
}
