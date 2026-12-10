//! Files attached to issues, pull requests and comments.
//!
//! Forgejo and Gitea take these uploads as `multipart/form-data` with the
//! file in an `attachment` field; the `name` query parameter sets the stored
//! name on both. The response's `browser_download_url` is what a Markdown
//! body links to.

use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{Cursor, Read};
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::Error;
use crate::output::{Outcome, plain_field};

use super::triage::PlannedRequest;
use super::typed::{RepoClient, encode_path};

#[derive(Deserialize)]
pub(crate) struct AttachmentResponse {
    id: u64,
    name: String,
    size: u64,
    pub(crate) browser_download_url: String,
    created_at: String,
}

#[derive(Serialize)]
pub(crate) struct AttachmentRecord {
    kind: &'static str,
    id: u64,
    name: String,
    size: u64,
    browser_download_url: String,
    created_at: String,
}

impl AttachmentRecord {
    pub(crate) fn new(kind: &'static str, value: AttachmentResponse) -> Self {
        Self {
            kind,
            id: value.id,
            name: value.name,
            size: value.size,
            browser_download_url: value.browser_download_url,
            created_at: value.created_at,
        }
    }
}

pub(crate) fn render(json: bool, record: &AttachmentRecord) -> Result<Outcome, Error> {
    if json {
        Outcome::json(record)
    } else {
        Ok(Outcome::text(format!(
            "{}\t{}\t{}\t{}\n",
            record.id,
            plain_field(&record.name),
            record.size,
            plain_field(&record.browser_download_url)
        )))
    }
}

/// A local file checked before any write, so a missing file fails before
/// fjx creates the issue or comment it belongs to.
pub(crate) struct LocalFile {
    /// The path as given on the command line.
    pub(crate) path: OsString,
    /// The stored name: the file name unless `--name` replaced it.
    pub(crate) name: String,
    pub(crate) size: u64,
}

impl LocalFile {
    pub(crate) fn inspect(path: &OsString, name: Option<&str>) -> Result<Self, Error> {
        let metadata = fs::metadata(path).map_err(|error| {
            Error::local(format!(
                "could not inspect attachment {}: {error}",
                Path::new(path).display()
            ))
        })?;
        if !metadata.is_file() {
            return Err(Error::usage(format!(
                "attachment {} must be a regular file",
                Path::new(path).display()
            )));
        }
        let name = match name {
            Some(name) => name.to_owned(),
            None => crate::args::attachment_name(path)?,
        };
        Ok(Self {
            path: path.clone(),
            name,
            size: metadata.len(),
        })
    }

    pub(crate) fn inspect_all(paths: &[OsString]) -> Result<Vec<Self>, Error> {
        paths.iter().map(|path| Self::inspect(path, None)).collect()
    }

    fn plan_body(&self) -> serde_json::Value {
        json!({"path": self.path.to_string_lossy(), "name": self.name, "size": self.size})
    }
}

/// Upload one file to `target` (`issues/12` or `issues/comments/34`).
pub(crate) fn upload(
    repo: &RepoClient,
    target: &str,
    file: &LocalFile,
) -> Result<AttachmentResponse, Error> {
    let path = assets_path(repo, target, &file.name);
    let boundary = boundary();
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",
        quoted(&file.name)
    )
    .into_bytes();
    let tail = format!("\r\n--{boundary}--\r\n").into_bytes();
    let length = (head.len() as u64)
        .checked_add(file.size)
        .and_then(|length| length.checked_add(tail.len() as u64))
        .ok_or_else(|| Error::usage("attachment is too large"))?;
    let reader = fs::File::open(&file.path).map_err(|error| {
        Error::local(format!(
            "could not open attachment {}: {error}",
            Path::new(&file.path).display()
        ))
    })?;
    let body = Cursor::new(head)
        .chain(reader.take(file.size))
        .chain(Cursor::new(tail));
    let response = repo.client.send_stream(
        "POST",
        &path,
        &format!("multipart/form-data; boundary={boundary}"),
        length,
        body,
    )?;
    super::typed::decode(&response.bytes, "attachment")
}

/// The dry-run record of [`upload`].
pub(crate) fn plan_upload(repo: &RepoClient, target: &str, file: &LocalFile) -> PlannedRequest {
    PlannedRequest {
        method: "POST",
        path: assets_path(repo, target, &file.name),
        body: file.plan_body(),
    }
}

fn assets_path(repo: &RepoClient, target: &str, name: &str) -> String {
    repo.path(&format!("{target}/assets?name={}", encode_path(name)))
}

/// Upload every file to `target`, then return `body` with each file linked.
/// An error names the files that were already uploaded.
pub(crate) fn upload_all(
    repo: &RepoClient,
    target: &str,
    body: &str,
    files: &[LocalFile],
) -> Result<String, Error> {
    let mut links: Vec<(&LocalFile, String)> = Vec::with_capacity(files.len());
    for file in files {
        let uploaded = upload(repo, target, file).map_err(|error| {
            let done = if links.is_empty() {
                String::new()
            } else {
                let names: Vec<&str> = links.iter().map(|(file, _)| file.name.as_str()).collect();
                format!(" after uploading {}", names.join(", "))
            };
            error.with_prefix(format!("uploading {} failed{done}: ", file.name))
        })?;
        links.push((file, uploaded.browser_download_url));
    }
    Ok(link(body, &links))
}

#[derive(Deserialize)]
struct Settings {
    enabled: bool,
    allowed_types: String,
    max_size: u64,
}

/// Refuse files the server's attachment settings would reject, before the
/// create that they would otherwise follow. A server without the settings
/// route is not checked. Content-type rules need the server's sniffing, so a
/// file is only refused by extension when every rule is an extension.
pub(crate) fn preflight(repo: &RepoClient, files: &[LocalFile]) -> Result<(), Error> {
    let settings = match repo.get::<Settings>("settings/attachment", "attachment settings") {
        Ok((settings, _)) => settings,
        Err(error) if error.http_status() == Some(404) => return Ok(()),
        Err(error) => return Err(error),
    };
    if !settings.enabled {
        return Err(Error::usage("this server has attachments turned off"));
    }
    let rules: Vec<String> = settings
        .allowed_types
        .split(',')
        .map(|rule| rule.trim().to_ascii_lowercase())
        .filter(|rule| !rule.is_empty())
        .collect();
    let any_type = rules.is_empty() || rules.iter().any(|rule| rule == "*/*" || rule.contains('/'));
    let limit = settings.max_size.saturating_mul(1024 * 1024);
    for file in files {
        if settings.max_size > 0 && file.size > limit {
            return Err(Error::usage(format!(
                "{} is larger than this server's {} MiB attachment limit",
                file.name, settings.max_size
            )));
        }
        let extension = Path::new(&file.name)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!(".{}", extension.to_ascii_lowercase()));
        if !any_type && !extension.is_some_and(|extension| rules.contains(&extension)) {
            return Err(Error::usage(format!(
                "this server does not accept {} as an attachment; it accepts {}",
                file.name,
                rules.join(", ")
            )));
        }
    }
    Ok(())
}

/// After `created` (such as `issue #12`) exists at `url`, upload each file to
/// `target` and send the linked body with PATCH to `edit`. Each step is one
/// write; an error says which writes already happened, because a retry would
/// repeat them.
#[allow(
    clippy::too_many_arguments,
    reason = "the routes differ for issues, pull requests and comments"
)]
pub(crate) fn attach_after_create<T: DeserializeOwned>(
    repo: &RepoClient,
    created: &str,
    url: Option<&str>,
    target: &str,
    edit: &str,
    body: &str,
    files: &[LocalFile],
    noun: &str,
) -> Result<T, Error> {
    let created = match url {
        Some(url) => format!("{created} was created at {url}"),
        None => format!("{created} was created"),
    };
    let text = upload_all(repo, target, body, files)
        .map_err(|error| error.with_prefix(format!("{created}, but ")))?;
    repo.write("PATCH", &repo.path(edit), &json!({ "body": text }), noun)
        .map_err(|error| {
            error.with_prefix(format!(
                "{created} and its files were uploaded, but linking them in the body failed: "
            ))
        })
}

/// The dry-run plan of a create request followed by
/// [`attach_after_create`]. `target` and `edit` hold `{number}` or `{id}`
/// for what the server has not assigned yet.
pub(crate) fn plan_after_create(
    repo: &RepoClient,
    create: PlannedRequest,
    target: &str,
    edit: &str,
    body: &str,
    files: &[LocalFile],
) -> Vec<PlannedRequest> {
    let mut plan = Vec::with_capacity(files.len() + 2);
    plan.push(create);
    plan.extend(files.iter().map(|file| plan_upload(repo, target, file)));
    plan.push(PlannedRequest {
        method: "PATCH",
        path: repo.path(edit),
        body: json!({ "body": planned_body(body, files) }),
    });
    plan
}

#[derive(Deserialize)]
struct Existing {
    #[serde(default)]
    body: String,
    #[serde(default)]
    issue_url: Option<String>,
    #[serde(default)]
    pull_request_url: Option<String>,
}

impl Existing {
    /// The issue or pull request number a comment belongs to, from the web
    /// URL that Forgejo and Gitea set for one of the two.
    fn number(&self) -> Option<u64> {
        [&self.issue_url, &self.pull_request_url]
            .into_iter()
            .flatten()
            .find(|url| !url.is_empty())
            .and_then(|url| url.trim_end_matches('/').rsplit('/').next())
            .and_then(|number| number.parse().ok())
    }
}

/// `issue attach` and `pr attach`: one upload to the issue or one of its
/// comments, then with `--link` one body edit.
pub(crate) fn run(
    common: &crate::args::Args,
    command: &str,
    args: &crate::args::AttachArgs,
) -> Result<Outcome, Error> {
    super::typed::reject_yes(common, command)?;
    let number = args.number;
    let file = LocalFile::inspect(&args.path, args.name.as_deref())?;
    let repo = RepoClient::resolve(common)?;
    let (target, what) = match args.comment {
        Some(id) => (
            format!("issues/comments/{id}"),
            format!("comment {id} on #{number}"),
        ),
        None => (format!("issues/{number}"), format!("#{number}")),
    };
    // A comment ID is repository-wide, so check that it is on NUMBER before
    // writing to it. --link needs the current body either way.
    let existing = if args.comment.is_some() || args.link {
        let (existing, _) = repo.get::<Existing>(&repo.path(&target), "issue or comment")?;
        if let Some(id) = args.comment {
            match existing.number() {
                Some(owner) if owner == number => {}
                Some(owner) => {
                    return Err(Error::usage(format!(
                        "comment {id} is on #{owner}, not #{number}"
                    )));
                }
                None => {
                    return Err(Error::data(format!(
                        "Forgejo returned comment {id} without its issue or pull request URL"
                    )));
                }
            }
        }
        Some(existing)
    } else {
        None
    };
    let body = existing.map(|existing| existing.body).unwrap_or_default();
    if common.dry_run {
        let upload = plan_upload(&repo, &target, &file);
        if !args.link {
            return repo.dry_run(common.json, upload.method, &upload.path, &upload.body);
        }
        let edit = PlannedRequest {
            method: "PATCH",
            path: repo.path(&target),
            body: json!({ "body": planned_body(&body, std::slice::from_ref(&file)) }),
        };
        return super::triage::dry_run_plan(&repo, common.json, &[upload, edit]);
    }
    let uploaded = upload(&repo, &target, &file)?;
    if args.link {
        let text = link(&body, &[(&file, uploaded.browser_download_url.clone())]);
        repo.write_empty("PATCH", &repo.path(&target), &json!({ "body": text }))
            .map_err(|error| {
                error.with_prefix(format!(
                    "{} was uploaded to {what} at {}, but linking it in the body failed: ",
                    file.name, uploaded.browser_download_url
                ))
            })?;
    }
    render(common.json, &AttachmentRecord::new("attachment", uploaded))
}

/// The body fjx would send in a dry run, with `{attachment:NAME}` standing
/// in for each URL the server has not assigned yet.
fn planned_body(body: &str, files: &[LocalFile]) -> String {
    let links: Vec<_> = files
        .iter()
        .map(|file| (file, format!("{{attachment:{}}}", file.name)))
        .collect();
    link(body, &links)
}

/// Point every Markdown link whose target is exactly a file's path as given
/// or its name at the uploaded URL, and append a link for each file the body
/// does not mention. Image files are appended as images.
fn link(body: &str, files: &[(&LocalFile, String)]) -> String {
    let mut text = body.to_owned();
    let mut appended = Vec::new();
    for (file, url) in files {
        let destination = destination(url);
        let mut referenced = false;
        let given = file.path.to_string_lossy();
        let mut targets = vec![file.name.as_str()];
        if given != file.name {
            targets.push(given.as_ref());
        }
        for target in targets {
            let pattern = format!("]({target})");
            if text.contains(&pattern) {
                text = text.replace(&pattern, &format!("]({destination})"));
                referenced = true;
            }
        }
        if !referenced {
            let bang = if is_image(&file.name) { "!" } else { "" };
            appended.push(format!(
                "{bang}[{}]({destination})",
                escape_label(&file.name)
            ));
        }
    }
    if appended.is_empty() {
        return text;
    }
    let trimmed = text.trim_end();
    let mut result = String::with_capacity(trimmed.len() + 2 + appended.len() * 64);
    result.push_str(trimmed);
    if !trimmed.is_empty() {
        result.push_str("\n\n");
    }
    result.push_str(&appended.join("\n\n"));
    result
}

fn destination(url: &str) -> String {
    if url.contains(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>')) {
        format!("<{}>", url.replace('<', "%3C").replace('>', "%3E"))
    } else {
        url.to_owned()
    }
}

fn escape_label(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for character in name.chars() {
        if matches!(character, '\\' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn is_image(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png" | "apng" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "svg" | "bmp"
            )
        })
}

/// A `Content-Disposition` quoted-string. The `name` query parameter is
/// what the server stores, so this only has to parse.
fn quoted(name: &str) -> String {
    let mut text = String::with_capacity(name.len());
    for character in name.chars() {
        match character {
            '"' => text.push_str("%22"),
            '\\' => text.push_str("\\\\"),
            character if character.is_control() => {}
            character => text.push(character),
        }
    }
    text
}

/// A multipart boundary from the process's randomly keyed hasher, so file
/// content cannot predict it.
fn boundary() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let mut first = RandomState::new().build_hasher();
    first.write_u128(nanos);
    let mut second = RandomState::new().build_hasher();
    second.write_u64(first.finish());
    second.write_u32(std::process::id());
    format!("fjx-{:016x}{:016x}", first.finish(), second.finish())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{LocalFile, link, quoted};

    fn file(path: &str, name: &str) -> LocalFile {
        LocalFile {
            path: OsString::from(path),
            name: name.to_owned(),
            size: 1,
        }
    }

    #[test]
    fn links_point_named_targets_at_uploads_and_append_the_rest() {
        let before = file("shots/before.png", "before.png");
        let after = file("after.png", "after.png");
        let log = file("logs/run.txt", "run.txt");
        let body = "Before: ![old](shots/before.png)\nAgain: [x](before.png)\n";
        let text = link(
            body,
            &[
                (&before, "https://f.example/attachments/1".to_owned()),
                (&after, "https://f.example/attachments/2".to_owned()),
                (&log, "https://f.example/attachments/3".to_owned()),
            ],
        );
        assert_eq!(
            text,
            "Before: ![old](https://f.example/attachments/1)\nAgain: [x](https://f.example/attachments/1)\n\n![after.png](https://f.example/attachments/2)\n\n[run.txt](https://f.example/attachments/3)"
        );
    }

    #[test]
    fn an_empty_body_holds_only_the_links() {
        let shot = file("a [1].PNG", "a [1].PNG");
        assert_eq!(
            link("", &[(&shot, "https://f.example/a b".to_owned())]),
            "![a \\[1\\].PNG](<https://f.example/a b>)"
        );
    }

    #[test]
    fn content_disposition_names_stay_one_quoted_string() {
        assert_eq!(quoted("a\"b\\c\nd.png"), "a%22b\\\\cd.png");
    }
}
