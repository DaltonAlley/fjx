use std::fmt::{self, Write};

use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::args::{Args, PageArgs, RunArgs, RunFilters};
use crate::error::Error;
use crate::output::{Outcome, plain_field};

use super::poll::poll_until;
use super::typed::{AdvertisedTotal, MAX_ITEMS, RepoClient, encode_path, reject_read_flags};

/// An action run as Forgejo or Gitea sends it. Forgejo names a field
/// `title`, `prettyref`, `commit_sha`, `created` or `updated`; Gitea sends
/// the GitHub names (`display_title`, `head_branch`, `head_sha`,
/// `created_at`, `updated_at`) and splits a finished `status` into
/// `completed` plus a `conclusion`. Each name is its own field, not a serde
/// alias, so a server that sends both spellings still decodes.
#[derive(Deserialize)]
struct ActionRunResponse {
    id: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    display_title: Option<String>,
    event: String,
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    prettyref: Option<String>,
    #[serde(default)]
    head_branch: Option<String>,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    created: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    updated: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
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
    fn from_response(value: ActionRunResponse) -> Result<Self, Error> {
        let (status, conclusion) = normalize_state(&value.status, value.conclusion.as_deref());
        let name = value
            .title
            .or(value.display_title)
            .ok_or_else(|| Error::data(format!("action run {} has no title", value.id)))?;
        Ok(Self {
            kind: "run",
            id: value.id,
            name,
            event: value.event,
            status,
            conclusion,
            head_branch: value.prettyref.or(value.head_branch),
            head_sha: value.commit_sha.or(value.head_sha),
            html_url: value.html_url,
            created_at: value.created.or(value.created_at),
            updated_at: value.updated.or(value.updated_at),
        })
    }

    /// A completed run is finished even when its conclusion is missing or
    /// unrecognised; only `success` exits 0.
    fn terminal_code(&self) -> Option<u8> {
        match (self.status, self.conclusion) {
            (_, Some("success")) => Some(0),
            (_, Some(_)) | ("completed", None) => Some(1),
            _ => None,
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
    render(common.json, &RunRecord::from_response(value)?, 0)
}

fn watch(common: &Args, id: u64, poll: u64, wait: u64) -> Result<Outcome, Error> {
    reject_read_flags(common, "run watch")?;
    let repo = RepoClient::resolve(common)?;
    let finished = poll_until(poll, wait, || {
        let record = RunRecord::from_response(get_run(&repo, id)?)?;
        Ok(record.terminal_code().map(|code| (record, code)))
    })?;
    let (record, code) = finished.ok_or_else(|| {
        Error::network(format!(
            "timed out waiting {wait} seconds for action run {id}"
        ))
    })?;
    render(common.json, &record, code)
}

/// A run's job. Forgejo sends one `status` such as `success`, an `attempt`
/// and a `task_id`; Gitea sends `status` `completed` plus a `conclusion`,
/// a `run_attempt` and `started_at`, and no `task_id`.
#[derive(Deserialize)]
struct ActionJobResponse {
    id: u64,
    name: String,
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    attempt: Option<u64>,
    #[serde(default)]
    run_attempt: Option<u64>,
    /// Forgejo: 0 when the job did not run (skipped, waiting, cancelled
    /// before start).
    #[serde(default)]
    task_id: u64,
    /// Gitea: the Unix epoch when the job did not run.
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
}

impl ActionJobResponse {
    /// Forgejo's status, or Gitea's conclusion once the job has completed,
    /// so both servers report `success`, `failure`, `skipped` and so on.
    fn state(&self) -> &str {
        match &self.conclusion {
            Some(conclusion)
                if !conclusion.is_empty() && self.status.eq_ignore_ascii_case("completed") =>
            {
                conclusion
            }
            _ => &self.status,
        }
    }

    fn attempt(&self) -> Option<u64> {
        self.attempt.or(self.run_attempt)
    }

    /// Whether the job ran and so has a log: Forgejo gives it a task,
    /// Gitea a start time.
    fn ran(&self) -> bool {
        self.task_id != 0 || self.started_at.as_deref().is_some_and(is_set_time)
    }

    fn running(&self) -> bool {
        let state = self.state();
        state.eq_ignore_ascii_case("running") || state.eq_ignore_ascii_case("in_progress")
    }
}

/// Gitea writes an unset time as the Unix epoch in the server's time zone,
/// for example `1970-01-01T00:00:00Z` or `1969-12-31T19:00:00-05:00`.
fn is_set_time(value: &str) -> bool {
    !(value.is_empty()
        || value.starts_with("1970-01-01")
        || value.starts_with("1969-12-31")
        || value.starts_with("0001-01-01"))
}

/// The jobs route answers with a bare array on Forgejo and with one page of
/// `{"jobs": [...], "total_count": N}` on Gitea.
struct ActionJobList {
    jobs: Vec<ActionJobResponse>,
    /// Gitea only: the number of jobs across every page.
    total_count: Option<u64>,
}

impl<'de> Deserialize<'de> for ActionJobList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct JobsVisitor;

        #[derive(Deserialize)]
        struct Wrapped {
            jobs: Vec<ActionJobResponse>,
            #[serde(default)]
            total_count: Option<u64>,
        }

        impl<'de> Visitor<'de> for JobsVisitor {
            type Value = ActionJobList;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a list of jobs or an object with a jobs list")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                Vec::deserialize(SeqAccessDeserializer::new(seq)).map(|jobs| ActionJobList {
                    jobs,
                    total_count: None,
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                Wrapped::deserialize(MapAccessDeserializer::new(map)).map(|value| ActionJobList {
                    jobs: value.jobs,
                    total_count: value.total_count,
                })
            }
        }

        deserializer.deserialize_any(JobsVisitor)
    }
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
/// in Forgejo 16 and newer and in Gitea (checked with 28.4.0).
fn logs(common: &Args, id: u64, job: Option<&str>, failed: bool) -> Result<Outcome, Error> {
    reject_read_flags(common, "run logs")?;
    let repo = RepoClient::resolve(common)?;
    // Read the run first, so a 404 from the jobs route means a server
    // without the jobs API.
    get_run(&repo, id)?;
    let path = repo.path(&format!("actions/runs/{id}/jobs"));
    let first = match repo.get::<ActionJobList>(&path, "action run jobs") {
        Ok((jobs, _)) => jobs,
        Err(error) if error.http_status() == Some(404) => {
            return Err(Error::data(format!(
                "{} has no action jobs API: run {id} exists but its jobs route returned HTTP 404. fjx run logs needs Forgejo 16 or newer, or a Gitea with the actions jobs API",
                repo.client.host().as_str()
            )));
        }
        Err(error) => return Err(error),
    };
    let jobs = remaining_jobs(&repo, id, first)?;
    let mut notes = Vec::new();
    let selected = select_jobs(id, jobs, job, failed, &mut notes)?;
    let mut records = Vec::with_capacity(selected.len());
    for job in selected {
        let log = if job.ran() {
            let path = repo.path(&format!("actions/jobs/{}/logs", job.id));
            let response = repo.client.send("GET", &path, None)?;
            if job.running() {
                notes.push(format!(
                    "job {} ({}) is still running; its log is partial",
                    job.id,
                    plain_field(&job.name)
                ));
            }
            Some(String::from_utf8_lossy(&response.bytes).into_owned())
        } else {
            None
        };
        records.push(JobLogRecord {
            kind: "job_log",
            run_id: id,
            job_id: job.id,
            status: job.state().to_owned(),
            attempt: job.attempt(),
            name: job.name,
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

/// Gitea pages the jobs route at its default page size and reports the
/// full count; read the later pages at that same size. Forgejo sends every
/// job in one bare array.
fn remaining_jobs(
    repo: &RepoClient,
    id: u64,
    first: ActionJobList,
) -> Result<Vec<ActionJobResponse>, Error> {
    let mut jobs = first.jobs;
    let Some(total) = first.total_count else {
        return Ok(jobs);
    };
    let total = usize::try_from(total)
        .map_err(|_| Error::data("action run jobs total does not fit this platform"))?;
    if total > MAX_ITEMS {
        return Err(Error::data("action run jobs exceed 1,000 items"));
    }
    let mut page: u64 = 2;
    while jobs.len() < total {
        let path = repo.path(&format!("actions/runs/{id}/jobs?page={page}"));
        let (next, _) = repo.get::<ActionJobList>(&path, "action run jobs")?;
        if next.jobs.is_empty() {
            return Err(Error::data(format!(
                "action run jobs page {page} is empty but the run reports {total} jobs"
            )));
        }
        jobs.extend(next.jobs);
        if jobs.len() > MAX_ITEMS {
            return Err(Error::data("action run jobs exceed 1,000 items"));
        }
        page = page
            .checked_add(1)
            .ok_or_else(|| Error::data("page number overflow"))?;
    }
    Ok(jobs)
}

/// `--job` matches an exact name or a numeric job ID; `--failed` keeps
/// status `failure` only (Gitea: conclusion `failure`), not cancelled jobs.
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
            .filter(|job| job.state().eq_ignore_ascii_case("failure"))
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

/// Forgejo sends one status such as `success`; Gitea sends `completed` and
/// puts the outcome in `conclusion`.
fn normalize_state(status: &str, conclusion: Option<&str>) -> (&'static str, Option<&'static str>) {
    if status.eq_ignore_ascii_case("completed") {
        return match conclusion.map(normalize_status) {
            Some(("completed", conclusion)) => ("completed", conclusion),
            _ => ("completed", None),
        };
    }
    normalize_status(status)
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
    let records = values
        .into_iter()
        .map(RunRecord::from_response)
        .collect::<Result<Vec<_>, _>>()?;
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
    use super::{
        ActionJobList, ActionJobResponse, ActionRunList, ActionRunResponse, RunRecord, is_set_time,
        normalize_state, normalize_status,
    };

    fn gitea_jobs(fixture: &str) -> Vec<ActionJobResponse> {
        serde_json::from_str::<ActionJobList>(fixture)
            .unwrap_or_else(|error| panic!("{error}"))
            .jobs
    }

    fn job_summary(jobs: &[ActionJobResponse]) -> Vec<(u64, &str, bool, Option<u64>)> {
        jobs.iter()
            .map(|job| (job.id, job.state(), job.ran(), job.attempt()))
            .collect()
    }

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
        let record = RunRecord::from_response(value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(record.conclusion, Some("success"));
        assert_eq!(record.head_branch.as_deref(), Some("main"));
        assert_eq!(record.created_at.as_deref(), Some("2026-08-27T12:00:00Z"));
    }

    #[test]
    fn forgejo_17_jobs_fixture_decodes_through_the_job_list() {
        let jobs = gitea_jobs(include_str!(
            "../../tests/fixtures/forgejo-17.0.2/action-run-jobs.json"
        ));
        assert_eq!(
            job_summary(&jobs),
            [
                (4200, "success", true, Some(1)),
                (4201, "failure", true, Some(1)),
                (4202, "skipped", false, Some(1)),
            ]
        );
    }

    #[test]
    fn gitea_28_run_fixture_decodes() {
        let value: ActionRunResponse = serde_json::from_str(include_str!(
            "../../tests/fixtures/gitea-28.4.0/action-run.json"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        let record = RunRecord::from_response(value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(record.id, 10498);
        assert_eq!(record.name, "Run 10498");
        assert_eq!(record.event, "pull_request");
        assert_eq!(
            (record.status, record.conclusion),
            ("completed", Some("failure"))
        );
        assert_eq!(record.terminal_code(), Some(1));
        // Gitea leaves head_branch out of a pull request run.
        assert_eq!(record.head_branch, None);
        assert_eq!(
            record.head_sha.as_deref(),
            Some("0000000000000000000000000000000000010498")
        );
        assert_eq!(
            record.html_url.as_deref(),
            Some("https://gitea.example/owner/project/actions/runs/10498")
        );
        assert_eq!(
            record.created_at.as_deref(),
            Some("2026-12-12T10:31:48-05:00")
        );
        assert_eq!(
            record.updated_at.as_deref(),
            Some("2026-12-12T10:41:14-05:00")
        );
    }

    #[test]
    fn gitea_28_run_list_fixture_maps_each_state() {
        let list: ActionRunList = serde_json::from_str(include_str!(
            "../../tests/fixtures/gitea-28.4.0/action-runs.json"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(list.total_count, 4);
        let states: Vec<_> = list
            .workflow_runs
            .into_iter()
            .map(|value| {
                let record =
                    RunRecord::from_response(value).unwrap_or_else(|error| panic!("{error}"));
                (
                    record.id,
                    record.status,
                    record.conclusion,
                    record.terminal_code(),
                )
            })
            .collect();
        assert_eq!(
            states,
            [
                (10579, "in_progress", None, None),
                (10498, "completed", Some("failure"), Some(1)),
                (10539, "completed", Some("cancelled"), Some(1)),
                (10587, "completed", Some("skipped"), Some(1)),
            ]
        );
    }

    #[test]
    fn gitea_28_jobs_fixtures_decode_with_state_attempt_and_whether_they_ran() {
        let failed = gitea_jobs(include_str!(
            "../../tests/fixtures/gitea-28.4.0/action-run-jobs.json"
        ));
        assert_eq!(
            job_summary(&failed),
            [
                (139_095, "failure", true, Some(1)),
                (139_096, "failure", true, Some(1)),
                (139_097, "success", true, Some(1)),
                (139_098, "failure", true, Some(1)),
            ]
        );
        assert!(failed.iter().all(|job| job.html_url.is_some()));
        let running = gitea_jobs(include_str!(
            "../../tests/fixtures/gitea-28.4.0/action-run-jobs-running.json"
        ));
        assert_eq!(
            job_summary(&running)[1],
            (139_640, "in_progress", true, Some(1))
        );
        assert!(running[1].running());
        // Cancelled before a runner took it, and skipped: started_at is the
        // epoch, so neither has a log.
        let cancelled = gitea_jobs(include_str!(
            "../../tests/fixtures/gitea-28.4.0/action-run-jobs-cancelled.json"
        ));
        assert_eq!(
            job_summary(&cancelled),
            [(139_472, "cancelled", false, Some(1))]
        );
        let skipped = gitea_jobs(include_str!(
            "../../tests/fixtures/gitea-28.4.0/action-run-jobs-skipped.json"
        ));
        assert_eq!(
            job_summary(&skipped),
            [(139_656, "skipped", false, Some(1))]
        );
    }

    #[test]
    fn a_malformed_job_keeps_its_field_error() {
        let error =
            serde_json::from_str::<ActionJobList>(r#"{"jobs":[{"id":1,"status":"queued"}]}"#)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
        assert!(error.contains("missing field `name`"), "{error}");
        let error = serde_json::from_str::<ActionJobList>(r#""jobs""#)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(
            error.contains("a list of jobs or an object with a jobs list"),
            "{error}"
        );
    }

    #[test]
    fn both_field_spellings_decode_and_prefer_forgejo() {
        let value: ActionRunResponse = serde_json::from_str(
            r#"{"id":1,"title":"a","display_title":"b","event":"push","status":"success",
                "prettyref":"main","head_branch":"dev","commit_sha":"c1","head_sha":"c2",
                "created":"t1","created_at":"t2","updated":"t3","updated_at":"t4"}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let record = RunRecord::from_response(value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(record.name, "a");
        assert_eq!(record.head_branch.as_deref(), Some("main"));
        assert_eq!(record.head_sha.as_deref(), Some("c1"));
        assert_eq!(record.created_at.as_deref(), Some("t1"));
        assert_eq!(record.updated_at.as_deref(), Some("t3"));
    }

    #[test]
    fn a_run_without_any_title_is_a_data_error() {
        let value: ActionRunResponse =
            serde_json::from_str(r#"{"id":7,"event":"push","status":"queued"}"#)
                .unwrap_or_else(|error| panic!("{error}"));
        let error = RunRecord::from_response(value)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(error.contains("action run 7 has no title"), "{error}");
    }

    #[test]
    fn maps_forgejo_action_states() {
        assert_eq!(normalize_status("running"), ("in_progress", None));
        assert_eq!(
            normalize_status("cancelled"),
            ("completed", Some("cancelled"))
        );
        // Forgejo sends no conclusion; its status alone decides.
        assert_eq!(
            normalize_state("success", None),
            ("completed", Some("success"))
        );
    }

    #[test]
    fn maps_gitea_action_states() {
        assert_eq!(normalize_state("queued", None), ("queued", None));
        assert_eq!(normalize_state("in_progress", None), ("in_progress", None));
        assert_eq!(normalize_state("waiting", None), ("waiting", None));
        for (conclusion, expected) in [
            ("success", "success"),
            ("failure", "failure"),
            ("cancelled", "cancelled"),
            ("skipped", "skipped"),
        ] {
            assert_eq!(
                normalize_state("completed", Some(conclusion)),
                ("completed", Some(expected))
            );
        }
        // A completed run with no or an unknown conclusion is still finished.
        for conclusion in [None, Some("mystery"), Some("in_progress")] {
            assert_eq!(
                normalize_state("completed", conclusion),
                ("completed", None)
            );
        }
    }

    #[test]
    fn gitea_unset_times_in_any_zone_mean_the_job_did_not_run() {
        for unset in [
            "",
            "1970-01-01T00:00:00Z",
            "1969-12-31T19:00:00-05:00",
            "1970-01-01T05:30:00+05:30",
            "0001-01-01T00:00:00Z",
        ] {
            assert!(!is_set_time(unset), "{unset}");
        }
        assert!(is_set_time("2026-12-12T21:22:49Z"));
        let queued: ActionJobResponse = serde_json::from_str(
            r#"{"id":1,"name":"build","status":"queued","conclusion":null,
                "started_at":"1970-01-01T00:00:00Z","run_attempt":2}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            (queued.state(), queued.ran(), queued.attempt()),
            ("queued", false, Some(2))
        );
    }

    #[test]
    fn a_completed_job_with_an_empty_conclusion_keeps_its_status() {
        let job: ActionJobResponse =
            serde_json::from_str(r#"{"id":1,"name":"build","status":"completed","conclusion":""}"#)
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(job.state(), "completed");
    }

    #[test]
    fn the_job_list_keeps_the_gitea_total() {
        let wrapped = serde_json::from_str::<ActionJobList>(include_str!(
            "../../tests/fixtures/gitea-28.4.0/action-run-jobs.json"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(wrapped.total_count, Some(4));
        let bare = serde_json::from_str::<ActionJobList>(include_str!(
            "../../tests/fixtures/forgejo-17.0.2/action-run-jobs.json"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(bare.total_count, None);
    }

    #[test]
    fn a_completed_run_without_a_conclusion_is_terminal() {
        let value: ActionRunResponse = serde_json::from_str(
            r#"{"id":1,"display_title":"x","event":"push","status":"completed","conclusion":null}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let record = RunRecord::from_response(value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(record.terminal_code(), Some(1));
    }
}
