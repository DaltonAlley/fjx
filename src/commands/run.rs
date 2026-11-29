use std::fmt::Write;

use serde::{Deserialize, Serialize};

use crate::args::{Args, PageArgs, RunArgs, RunFilters};
use crate::error::Error;
use crate::output::{Outcome, plain_field};

use super::poll::poll_until;
use super::typed::{AdvertisedTotal, MAX_ITEMS, RepoClient, encode_path, reject_read_flags};

#[derive(Deserialize)]
struct ActionRunResponse {
    id: u64,
    title: String,
    event: String,
    status: String,
    #[serde(default)]
    prettyref: Option<String>,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    created: Option<String>,
    #[serde(default)]
    updated: Option<String>,
}

#[derive(Deserialize)]
struct ActionRunList {
    total_count: u64,
    workflow_runs: Vec<ActionRunResponse>,
}

#[derive(Serialize)]
struct RunRecord {
    kind: &'static str,
    id: u64,
    name: String,
    event: String,
    status: &'static str,
    conclusion: Option<&'static str>,
    head_branch: Option<String>,
    head_sha: Option<String>,
    html_url: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

impl RunRecord {
    fn from_response(value: ActionRunResponse) -> Self {
        let (status, conclusion) = normalize_status(&value.status);
        Self {
            kind: "run",
            id: value.id,
            name: value.title,
            event: value.event,
            status,
            conclusion,
            head_branch: value.prettyref,
            head_sha: value.commit_sha,
            html_url: value.html_url,
            created_at: value.created,
            updated_at: value.updated,
        }
    }

    fn terminal_code(&self) -> Option<u8> {
        match self.conclusion {
            Some("success") => Some(0),
            Some(_) => Some(1),
            None => None,
        }
    }
}

pub(crate) fn run(common: &Args, args: &RunArgs) -> Result<Outcome, Error> {
    match args {
        RunArgs::List { paging, filters } => list(common, paging, filters),
        RunArgs::View { id } => view(common, *id),
        RunArgs::Watch { id, poll, wait } => watch(common, *id, *poll, *wait),
        RunArgs::Logs { id, job, failed } => logs(common, *id, job.as_deref(), *failed),
    }
}

fn list(common: &Args, paging: &PageArgs, filters: &RunFilters) -> Result<Outcome, Error> {
    reject_read_flags(common, "run list")?;
    let repo = RepoClient::resolve(common)?;
    let mut values = Vec::new();
    let mut page = paging.page;
    let mut total = AdvertisedTotal::default();
    let query = filter_query(filters);
    loop {
        let path = repo.path(&format!(
            "actions/runs?page={page}&limit={}{}",
            paging.limit, query
        ));
        let (response, headers) = repo.get::<ActionRunList>(&path, "action run list")?;
        let body_total = usize::try_from(response.total_count)
            .map_err(|_| Error::data("action run list total does not fit this platform"))?;
        let collected = values
            .len()
            .checked_add(response.workflow_runs.len())
            .ok_or_else(|| Error::data("action run list count overflow"))?;
        let has_next = total.has_next(
            Some(body_total),
            headers.total_count,
            collected,
            headers.has_next,
            "action run list",
        )?;
        if collected > MAX_ITEMS || (collected == MAX_ITEMS && has_next) {
            return Err(Error::data("action run list exceeds 1,000 items"));
        }
        let received = response.workflow_runs.len();
        values.extend(response.workflow_runs);
        if paging.all && has_next && received == 0 {
            return Err(Error::data(
                "action run list is empty but reports another page",
            ));
        }
        if !paging.all || !has_next || received == 0 {
            break;
        }
        page = page
            .checked_add(1)
            .ok_or_else(|| Error::data("page number overflow"))?;
    }
    render_list(common.json, values)
}

fn filter_query(filters: &RunFilters) -> String {
    let mut query = String::new();
    for (name, value) in [
        ("status", &filters.status),
        ("event", &filters.event),
        ("ref", &filters.reference),
        ("head_sha", &filters.head_sha),
        ("workflow_id", &filters.workflow),
    ] {
        if let Some(value) = value {
            query.push('&');
            query.push_str(name);
            query.push('=');
            query.push_str(&encode_path(value));
        }
    }
    query
}

fn view(common: &Args, id: u64) -> Result<Outcome, Error> {
    reject_read_flags(common, "run view")?;
    let repo = RepoClient::resolve(common)?;
    let value = get_run(&repo, id)?;
    render(common.json, &RunRecord::from_response(value), 0)
}

fn watch(common: &Args, id: u64, poll: u64, wait: u64) -> Result<Outcome, Error> {
    reject_read_flags(common, "run watch")?;
    let repo = RepoClient::resolve(common)?;
    let finished = poll_until(poll, wait, || {
        let record = RunRecord::from_response(get_run(&repo, id)?);
        Ok(record.terminal_code().map(|code| (record, code)))
    })?;
    let (record, code) = finished.ok_or_else(|| {
        Error::network(format!(
            "timed out waiting {wait} seconds for action run {id}"
        ))
    })?;
    render(common.json, &record, code)
}

#[derive(Deserialize)]
struct ActionJobResponse {
    id: u64,
    name: String,
    status: String,
    #[serde(default)]
    attempt: Option<u64>,
    /// 0 when the job did not run (skipped, waiting, cancelled before start).
    #[serde(default)]
    task_id: u64,
    #[serde(default)]
    html_url: Option<String>,
}

#[derive(Serialize)]
struct JobLogRecord {
    kind: &'static str,
    run_id: u64,
    job_id: u64,
    name: String,
    status: String,
    attempt: Option<u64>,
    html_url: Option<String>,
    log: Option<String>,
}

/// Print the logs of a run's jobs. The jobs list and job log routes exist
/// only in Forgejo 16 and newer.
fn logs(common: &Args, id: u64, job: Option<&str>, failed: bool) -> Result<Outcome, Error> {
    reject_read_flags(common, "run logs")?;
    let repo = RepoClient::resolve(common)?;
    // Read the run first, so a 404 from the jobs route means an old Forgejo.
    get_run(&repo, id)?;
    let path = repo.path(&format!("actions/runs/{id}/jobs"));
    let jobs: Vec<ActionJobResponse> = match repo.get(&path, "action run jobs") {
        Ok((jobs, _)) => jobs,
        Err(error) if error.http_status() == Some(404) => {
            return Err(Error::data(format!(
                "{} has no action jobs API: run {id} exists but its jobs route returned HTTP 404. fjx run logs needs Forgejo 16 or newer",
                repo.client.host().as_str()
            )));
        }
        Err(error) => return Err(error),
    };
    let mut notes = Vec::new();
    let selected = select_jobs(id, jobs, job, failed, &mut notes)?;
    let mut records = Vec::with_capacity(selected.len());
    for job in selected {
        let log = if job.task_id == 0 {
            None
        } else {
            let path = repo.path(&format!("actions/jobs/{}/logs", job.id));
            let response = repo.client.send("GET", &path, None)?;
            if job.status.eq_ignore_ascii_case("running") {
                notes.push(format!(
                    "job {} ({}) is still running; its log is partial",
                    job.id,
                    plain_field(&job.name)
                ));
            }
            Some(String::from_utf8_lossy(&response.bytes).into_owned())
        };
        records.push(JobLogRecord {
            kind: "job_log",
            run_id: id,
            job_id: job.id,
            name: job.name,
            status: job.status,
            attempt: job.attempt,
            html_url: job.html_url,
            log,
        });
    }
    // Notes go out only after every request succeeded, like stdout.
    for note in notes {
        eprintln!("fjx: {note}");
    }
    if common.json {
        Outcome::json(&records)
    } else {
        render_logs(&records)
    }
}

/// `--job` matches an exact name or a numeric job ID; `--failed` keeps
/// status `failure` only, not cancelled jobs.
fn select_jobs(
    id: u64,
    jobs: Vec<ActionJobResponse>,
    job: Option<&str>,
    failed: bool,
    notes: &mut Vec<String>,
) -> Result<Vec<ActionJobResponse>, Error> {
    if let Some(wanted) = job {
        let number = wanted.parse::<u64>().ok();
        let names: Vec<String> = jobs.iter().map(|job| format!("{:?}", job.name)).collect();
        let matched: Vec<_> = jobs
            .into_iter()
            .filter(|job| job.name == wanted || number == Some(job.id))
            .collect();
        if matched.is_empty() {
            let names = if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            };
            return Err(Error::usage(format!(
                "run {id} has no job named {wanted:?}; jobs: {names}"
            )));
        }
        return Ok(matched);
    }
    if failed {
        let matched: Vec<_> = jobs
            .into_iter()
            .filter(|job| job.status.eq_ignore_ascii_case("failure"))
            .collect();
        if matched.is_empty() {
            notes.push(format!("run {id} has no failed job"));
        }
        return Ok(matched);
    }
    if jobs.is_empty() {
        notes.push(format!("run {id} has no jobs"));
    }
    Ok(jobs)
}

/// One header line per job, then its raw log text.
fn render_logs(records: &[JobLogRecord]) -> Result<Outcome, Error> {
    let mut text = String::new();
    for record in records {
        write!(
            &mut text,
            "==> {} (job {}, {})",
            plain_field(&record.name),
            record.job_id,
            plain_field(&record.status)
        )
        .map_err(|error| Error::data(format!("could not format log output: {error}")))?;
        match &record.log {
            None => text.push_str(": no log\n"),
            Some(log) => {
                text.push('\n');
                text.push_str(log);
                if !log.is_empty() && !log.ends_with('\n') {
                    text.push('\n');
                }
            }
        }
    }
    Ok(Outcome::text(text))
}

fn get_run(repo: &RepoClient, id: u64) -> Result<ActionRunResponse, Error> {
    let path = repo.path(&format!("actions/runs/{id}"));
    repo.get(&path, "action run").map(|(value, _)| value)
}

fn normalize_status(value: &str) -> (&'static str, Option<&'static str>) {
    match value.to_ascii_lowercase().as_str() {
        "queued" | "pending" | "requested" => ("queued", None),
        "running" | "in_progress" => ("in_progress", None),
        "waiting" | "blocked" => ("waiting", None),
        "success" => ("completed", Some("success")),
        "failure" | "error" => ("completed", Some("failure")),
        "cancelled" => ("completed", Some("cancelled")),
        "skipped" => ("completed", Some("skipped")),
        "neutral" => ("completed", Some("neutral")),
        "timed_out" => ("completed", Some("timed_out")),
        "action_required" => ("completed", Some("action_required")),
        _ => ("unknown", None),
    }
}

fn render_list(json: bool, values: Vec<ActionRunResponse>) -> Result<Outcome, Error> {
    let records: Vec<RunRecord> = values.into_iter().map(RunRecord::from_response).collect();
    if json {
        Outcome::json(&records)
    } else {
        let mut text = String::new();
        for record in records {
            writeln!(
                &mut text,
                "{}\t{}\t{}\t{}\t{}",
                record.id,
                record.status,
                record.conclusion.unwrap_or(""),
                plain_field(&record.name),
                plain_field(record.html_url.as_deref().unwrap_or(""))
            )
            .map_err(|error| Error::data(format!("could not format run output: {error}")))?;
        }
        Ok(Outcome::text(text))
    }
}

fn render(json: bool, record: &RunRecord, code: u8) -> Result<Outcome, Error> {
    let outcome = if json {
        Outcome::json(&record)?
    } else {
        Outcome::text(format!(
            "{}\t{}\t{}\t{}\t{}\n",
            record.id,
            record.status,
            record.conclusion.unwrap_or(""),
            plain_field(&record.name),
            plain_field(record.html_url.as_deref().unwrap_or(""))
        ))
    };
    Ok(outcome.with_code(code))
}

#[cfg(test)]
mod tests {
    use super::{ActionJobResponse, ActionRunResponse, RunRecord, normalize_status};

    #[test]
    fn forgejo_17_jobs_fixture_decodes() {
        let jobs: Vec<ActionJobResponse> = serde_json::from_str(include_str!(
            "../../tests/fixtures/forgejo-17.0.2/action-run-jobs.json"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        let summary: Vec<_> = jobs
            .iter()
            .map(|job| (job.id, job.status.as_str(), job.task_id, job.attempt))
            .collect();
        assert_eq!(
            summary,
            [
                (4200, "success", 3142, Some(1)),
                (4201, "failure", 3143, Some(1)),
                (4202, "skipped", 0, Some(1)),
            ]
        );
        assert!(jobs.iter().all(|job| job.html_url.is_some()));
        assert_eq!(jobs[1].name, "Build and publish release");
    }

    #[test]
    fn forgejo_run_fixture_decodes() {
        let value: ActionRunResponse = serde_json::from_str(include_str!(
            "../../tests/fixtures/forgejo-15.0.7/action-run.json"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        let record = RunRecord::from_response(value);
        assert_eq!(record.conclusion, Some("success"));
    }

    #[test]
    fn maps_forgejo_action_states() {
        assert_eq!(normalize_status("running"), ("in_progress", None));
        assert_eq!(
            normalize_status("cancelled"),
            ("completed", Some("cancelled"))
        );
    }
}
