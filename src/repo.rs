use std::collections::BTreeMap;
use std::process::{Command, Output};

use crate::config::Config;
use crate::error::Error;
use crate::host::Host;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Repo {
    owner: String,
    name: String,
}

impl Repo {
    pub(crate) fn parse(value: &str) -> Result<Self, Error> {
        let (owner, name) = value
            .split_once('/')
            .ok_or_else(|| Error::context("repository must have OWNER/REPO form"))?;
        if name.contains('/') || !valid_part(owner) || !valid_part(name) {
            return Err(Error::context(
                "repository owner and name may use letters, digits, dot, underscore, and dash",
            ));
        }
        Ok(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

fn valid_part(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[derive(Clone, Debug)]
pub(crate) struct RemoteContext {
    pub(crate) host: Host,
    pub(crate) repo: Repo,
    /// The SSH host of a remote that matched no saved login, so `host` is only
    /// a guess that the same name serves HTTPS.
    pub(crate) unmatched_ssh_host: Option<String>,
}

impl RemoteContext {
    /// An SSH remote with no saved login names only a DNS host, so that name
    /// is what must match.
    fn is_on(&self, host: &Host) -> bool {
        self.host == *host
            || self
                .unmatched_ssh_host
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(host.dns_host()))
    }
}

/// Which remote wins when more than one gives a context.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Prefer<'a> {
    /// The first usable remote in remote order.
    Order,
    /// The first remote on this host, which the user named.
    Host(&'a Host),
    /// The first remote whose host has a saved login.
    Login,
}

pub(crate) fn infer(
    config: &Config,
    matching_repo: Option<&Repo>,
    prefer: Prefer<'_>,
) -> Result<Option<RemoteContext>, Error> {
    let remotes = inspect_remotes()?;
    infer_from_remotes(&remotes, config, matching_repo, prefer)
}

/// `origin`, `upstream`, then the other remotes by name.
fn in_order(remotes: &BTreeMap<String, String>) -> impl Iterator<Item = &String> {
    ["origin", "upstream"]
        .into_iter()
        .filter_map(|name| remotes.get(name))
        .chain(
            remotes
                .iter()
                .filter(|(name, _)| !matches!(name.as_str(), "origin" | "upstream"))
                .map(|(_, url)| url),
        )
}

fn infer_from_remotes(
    remotes: &BTreeMap<String, String>,
    config: &Config,
    matching_repo: Option<&Repo>,
    prefer: Prefer<'_>,
) -> Result<Option<RemoteContext>, Error> {
    let candidates = || {
        in_order(remotes)
            .filter_map(|url| parse_remote(url, config).ok())
            .filter(|context| matching_repo.is_none_or(|repo| &context.repo == repo))
    };
    // When no remote is preferred, the result is the same as without a
    // preference, so checkouts that worked before keep their remote.
    let preferred = match prefer {
        Prefer::Order => None,
        Prefer::Host(host) => candidates().find(|context| context.is_on(host)),
        Prefer::Login => candidates().find(|context| config.token(&context.host).is_some()),
    };
    if preferred.is_some() || matching_repo.is_some() {
        return Ok(preferred.or_else(|| candidates().next()));
    }

    let mut first_error = None;
    for name in ["origin", "upstream"] {
        if let Some(url) = remotes.get(name) {
            match parse_remote(url, config) {
                Ok(context) => return Ok(Some(context)),
                Err(error) => first_error.get_or_insert(error),
            };
        }
    }
    if remotes.len() == 1
        && let Some(url) = remotes.values().next()
    {
        return parse_remote(url, config).map(Some);
    }
    first_error.map_or(Ok(None), Err)
}

fn inspect_remotes() -> Result<BTreeMap<String, String>, Error> {
    let jj = Command::new("jj")
        .args(["--ignore-working-copy", "git", "remote", "list"])
        .output();
    if let Ok(output) = jj
        && output.status.success()
    {
        let parsed = parse_jj_remotes(&String::from_utf8_lossy(&output.stdout));
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }
    let git = Command::new("git")
        .args(["remote", "-v"])
        .env("LC_ALL", "C")
        .output();
    match git {
        Ok(output) if output.status.success() => {
            Ok(parse_git_remotes(&String::from_utf8_lossy(&output.stdout)))
        }
        Ok(output) if git_reports_not_a_repository(&output) => Ok(BTreeMap::new()),
        Ok(_) | Err(_) => Err(Error::local("could not inspect repository remotes")),
    }
}

fn git_reports_not_a_repository(output: &Output) -> bool {
    output.status.code() == Some(128) && output.stderr.starts_with(b"fatal: not a git repository")
}

fn parse_jj_remotes(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, url)| (name.trim().to_owned(), url.trim().to_owned()))
        .filter(|(name, url)| !name.is_empty() && !url.is_empty())
        .collect()
}

fn parse_git_remotes(text: &str) -> BTreeMap<String, String> {
    let mut remotes = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(name), Some(url), Some("(fetch)")) = (parts.next(), parts.next(), parts.next())
        {
            remotes.insert(name.to_owned(), url.to_owned());
        }
    }
    remotes
}

pub(crate) fn parse_remote(value: &str, config: &Config) -> Result<RemoteContext, Error> {
    if let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    {
        let scheme = value.split_once("://").map_or("https", |part| part.0);
        let (authority, path) = rest
            .split_once('/')
            .ok_or_else(|| Error::context("remote is missing repository path"))?;
        let (prefix, repo) = split_remote_path(path)?;
        let base = if prefix.is_empty() {
            format!("{scheme}://{authority}")
        } else {
            format!("{scheme}://{authority}/{prefix}")
        };
        return Ok(RemoteContext {
            host: Host::parse(&base)?,
            repo,
            unmatched_ssh_host: None,
        });
    }
    if let Some(rest) = value.strip_prefix("ssh://") {
        let (authority, path) = rest
            .split_once('/')
            .ok_or_else(|| Error::context("remote is missing repository path"))?;
        let dns = parse_ssh_authority(authority, true)?;
        return ssh_context(dns, path, config);
    }
    if !value.contains("://")
        && let Some((authority, path)) = value.split_once(':')
        && !authority.contains('/')
    {
        let dns = parse_ssh_authority(authority, false)?;
        return ssh_context(dns, path, config);
    }
    Err(Error::context("unsupported repository remote URL"))
}

fn parse_ssh_authority(authority: &str, allow_port: bool) -> Result<&str, Error> {
    let mut parts = authority.split('@');
    let first = parts.next().unwrap_or_default();
    let second = parts.next();
    let invalid_user = second.is_some()
        && (first
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
            || first.contains(['/', ':', '\\', '?', '#']));
    if parts.next().is_some()
        || first.is_empty()
        || second.is_some_and(str::is_empty)
        || invalid_user
    {
        return Err(Error::context("invalid SSH remote authority"));
    }
    let host_and_port = second.unwrap_or(first);
    if !allow_port {
        return Ok(host_and_port);
    }
    let Some((host, port)) = host_and_port.rsplit_once(':') else {
        return Ok(host_and_port);
    };
    if host.is_empty() || port.parse::<u16>().is_err() {
        return Err(Error::context("invalid SSH remote port"));
    }
    Ok(host)
}

fn ssh_context(dns: &str, path: &str, config: &Config) -> Result<RemoteContext, Error> {
    if dns.is_empty()
        || !dns
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return Err(Error::context("invalid SSH remote host"));
    }
    let (prefix, repo) = split_remote_path(path)?;
    // A saved login decides the web host, including its base path. An SSH
    // alias applies only here: an HTTPS remote already names its host.
    if let Some(host) = config.host_for_ssh(dns) {
        return Ok(RemoteContext {
            host,
            repo,
            unmatched_ssh_host: None,
        });
    }
    let base = if prefix.is_empty() {
        format!("https://{dns}")
    } else {
        format!("https://{dns}/{prefix}")
    };
    Ok(RemoteContext {
        host: Host::parse(&base)?,
        repo,
        unmatched_ssh_host: Some(dns.to_owned()),
    })
}

fn split_remote_path(path: &str) -> Result<(String, Repo), Error> {
    if path.is_empty()
        || path.contains(['?', '#', '\\'])
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return Err(Error::context("invalid repository remote path"));
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 2 {
        return Err(Error::context("remote is missing owner or repository"));
    }
    let raw_name = parts.pop().unwrap_or_default();
    let name = raw_name.strip_suffix(".git").unwrap_or(raw_name);
    let owner = parts.pop().unwrap_or_default();
    let repo = Repo::parse(&format!("{owner}/{name}"))?;
    Ok((parts.join("/"), repo))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Prefer, Repo, infer_from_remotes, parse_remote};
    use crate::config::{Config, Token};
    use crate::host::Host;

    #[test]
    fn validates_repo_parts() {
        assert!(Repo::parse("dalton/monolith").is_ok());
        assert!(Repo::parse("dalton.dev/monolith.rs").is_ok());
        assert!(Repo::parse(".dalton/monolith.").is_ok());
        assert!(Repo::parse("/repo").is_err());
        assert!(Repo::parse("./repo").is_err());
        assert!(Repo::parse("../repo").is_err());
        assert!(Repo::parse("owner/.").is_err());
        assert!(Repo::parse("owner/..").is_err());
        assert!(Repo::parse("owner/repo/extra").is_err());
        assert!(Repo::parse("owner/re po").is_err());
    }

    #[test]
    fn parses_contract_remote_forms() {
        let config = Config::empty();
        let cases = [
            (
                "https://forge.example/owner/repo.git",
                "https://forge.example",
            ),
            (
                "https://forge.example/git/owner/repo",
                "https://forge.example/git",
            ),
            (
                "ssh://git@forge.example:2222/git/owner/repo.git",
                "https://forge.example/git",
            ),
            (
                "git@forge.example:git/owner/repo.git",
                "https://forge.example/git",
            ),
        ];
        for (remote, expected_host) in cases {
            let parsed =
                parse_remote(remote, &config).unwrap_or_else(|error| panic!("{remote}: {error}"));
            assert_eq!(parsed.host.as_str(), expected_host);
            assert_eq!(
                format!("{}/{}", parsed.repo.owner(), parsed.repo.name()),
                "owner/repo"
            );
        }
    }

    #[test]
    fn ssh_remotes_resolve_through_saved_logins_and_their_aliases() {
        let host =
            Host::parse("https://code.example/gitea").unwrap_or_else(|error| panic!("{error}"));
        let mut config = Config::empty();
        config
            .login(
                &host,
                "user".to_owned(),
                Token::parse("secret".to_owned()).unwrap_or_else(|error| panic!("{error}")),
            )
            .unwrap_or_else(|error| panic!("{error}"));
        config
            .add_ssh_alias(&host, "forge-ssh")
            .unwrap_or_else(|error| panic!("{error}"));
        for remote in [
            "ssh://git@forge-ssh:2222/owner/project.git",
            "git@forge-ssh:owner/project.git",
            "ssh://git@Forge-SSH/owner/project",
            "ssh://git@code.example:2222/owner/project.git",
        ] {
            let parsed =
                parse_remote(remote, &config).unwrap_or_else(|error| panic!("{remote}: {error}"));
            assert_eq!(parsed.host, host, "{remote}");
            assert_eq!(parsed.repo.owner(), "owner");
            assert_eq!(parsed.repo.name(), "project");
            assert!(parsed.unmatched_ssh_host.is_none(), "{remote}");
        }
        // Without a saved login the SSH name is only a guess, and says so.
        let guessed = parse_remote("ssh://git@other:2222/owner/project.git", &config)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(guessed.host.as_str(), "https://other");
        assert_eq!(guessed.unmatched_ssh_host.as_deref(), Some("other"));
        // An alias never rewrites a remote that names its HTTPS host.
        let https = parse_remote("https://forge-ssh/owner/project.git", &config)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(https.host.as_str(), "https://forge-ssh");
    }

    #[test]
    fn explicit_repo_only_uses_a_remote_for_that_repo() {
        let config = Config::empty();
        let remotes = BTreeMap::from([
            (
                "origin".to_owned(),
                "https://wrong.example/other/repo".to_owned(),
            ),
            (
                "target".to_owned(),
                "https://right.example/dalton/monolith".to_owned(),
            ),
        ]);
        let repo = Repo::parse("dalton/monolith").unwrap_or_else(|error| panic!("{error}"));

        let inferred = infer_from_remotes(&remotes, &config, Some(&repo), Prefer::Order)
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("missing matching remote"));

        assert_eq!(inferred.host.as_str(), "https://right.example");
        assert_eq!(inferred.repo, repo);
    }

    #[test]
    fn explicit_repo_does_not_use_an_unrelated_origin() {
        let config = Config::empty();
        let remotes = BTreeMap::from([(
            "origin".to_owned(),
            "https://wrong.example/other/repo".to_owned(),
        )]);
        let repo = Repo::parse("dalton/monolith").unwrap_or_else(|error| panic!("{error}"));

        let inferred = infer_from_remotes(&remotes, &config, Some(&repo), Prefer::Order)
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(inferred.is_none());
    }

    #[test]
    fn an_invalid_origin_does_not_hide_a_valid_upstream() {
        let config = Config::empty();
        let remotes = BTreeMap::from([
            ("origin".to_owned(), "../local-repo".to_owned()),
            (
                "upstream".to_owned(),
                "https://forge.example/dalton/monolith".to_owned(),
            ),
        ]);

        let inferred = infer_from_remotes(&remotes, &config, None, Prefer::Order)
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("missing upstream context"));

        assert_eq!(inferred.host.as_str(), "https://forge.example");
        assert_eq!(inferred.repo.owner(), "dalton");
        assert_eq!(inferred.repo.name(), "monolith");
    }

    fn logged_in(value: &str) -> (Host, Config) {
        let host = Host::parse(value).unwrap_or_else(|error| panic!("{error}"));
        let mut config = Config::empty();
        config
            .login(
                &host,
                "user".to_owned(),
                Token::parse("secret".to_owned()).unwrap_or_else(|error| panic!("{error}")),
            )
            .unwrap_or_else(|error| panic!("{error}"));
        (host, config)
    }

    fn remotes(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, url)| ((*name).to_owned(), (*url).to_owned()))
            .collect()
    }

    fn pick(
        remotes: &BTreeMap<String, String>,
        config: &Config,
        repo: Option<&Repo>,
        prefer: Prefer<'_>,
    ) -> (String, String) {
        let context = infer_from_remotes(remotes, config, repo, prefer)
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("missing context"));
        (
            context.host.as_str().to_owned(),
            format!("{}/{}", context.repo.owner(), context.repo.name()),
        )
    }

    #[test]
    fn a_remote_with_a_saved_login_wins_over_origin_without_one() {
        let (host, mut config) = logged_in("https://code.example/forgejo");
        let checkout = remotes(&[
            ("origin", "https://github.com/Mirror/fjx.git"),
            ("upstream", "https://other.example/dalton/fjx"),
            ("forgejo", "https://code.example/forgejo/dalton/fjx.git"),
        ]);
        let found = (host.as_str().to_owned(), "dalton/fjx".to_owned());
        assert_eq!(pick(&checkout, &config, None, Prefer::Login), found);
        // Commands that send no token keep the first remote.
        assert_eq!(
            pick(&checkout, &config, None, Prefer::Order).0,
            "https://github.com"
        );
        // The same applies when -R names the repository.
        let repo = Repo::parse("dalton/fjx").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(pick(&checkout, &config, Some(&repo), Prefer::Login), found);

        // An SSH remote counts through a saved alias, like its host.
        config
            .add_ssh_alias(&host, "forge-ssh")
            .unwrap_or_else(|error| panic!("{error}"));
        for url in [
            "ssh://git@forge-ssh:2222/dalton/fjx.git",
            "git@forge-ssh:dalton/fjx.git",
            "git@code.example:dalton/fjx.git",
        ] {
            let checkout = remotes(&[
                ("origin", "https://github.com/Mirror/fjx.git"),
                ("ssh", url),
            ]);
            assert_eq!(
                pick(&checkout, &config, None, Prefer::Login),
                found,
                "{url}"
            );
        }
    }

    #[test]
    fn remote_order_decides_between_logins_and_without_any() {
        let (_, config) = logged_in("https://code.example");
        let both = remotes(&[
            ("origin", "https://code.example/dalton/origin"),
            ("a", "https://code.example/dalton/a"),
        ]);
        assert_eq!(pick(&both, &config, None, Prefer::Login).1, "dalton/origin");
        let others = remotes(&[
            ("b", "https://code.example/dalton/b"),
            ("a", "https://code.example/dalton/a"),
        ]);
        assert_eq!(pick(&others, &config, None, Prefer::Login).1, "dalton/a");

        // With no login on any remote, origin still wins and gets the error.
        let none = remotes(&[
            ("origin", "https://github.com/Mirror/fjx.git"),
            ("forgejo", "https://other.example/dalton/fjx"),
        ]);
        assert_eq!(
            pick(&none, &config, None, Prefer::Login).0,
            "https://github.com"
        );
        // Two remotes with other names and no login give no context, as before.
        let unnamed = remotes(&[
            ("a", "https://other.example/dalton/a"),
            ("b", "https://other.example/dalton/b"),
        ]);
        assert!(
            infer_from_remotes(&unnamed, &config, None, Prefer::Login)
                .unwrap_or_else(|error| panic!("{error}"))
                .is_none()
        );
    }

    #[test]
    fn a_named_host_takes_the_path_from_a_remote_on_that_host() {
        let config = Config::empty();
        let host =
            Host::parse("https://code.example/forgejo").unwrap_or_else(|error| panic!("{error}"));
        for url in [
            "https://code.example/forgejo/dalton/fjx",
            "git@code.example:dalton/fjx.git",
            "ssh://git@code.example:2222/dalton/fjx.git",
        ] {
            let checkout = remotes(&[
                ("origin", "https://github.com/Mirror/fjx.git"),
                ("forgejo", url),
            ]);
            assert_eq!(
                pick(&checkout, &config, None, Prefer::Host(&host)).1,
                "dalton/fjx",
                "{url}"
            );
        }
        // With no remote on that host, origin's path is used as before.
        let checkout = remotes(&[
            ("origin", "https://github.com/Mirror/fjx.git"),
            ("other", "https://other.example/dalton/fjx"),
        ]);
        assert_eq!(
            pick(&checkout, &config, None, Prefer::Host(&host)).1,
            "Mirror/fjx"
        );
    }

    #[test]
    fn forgejo_15_repository_fixture_has_required_shape() {
        let value: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/forgejo-15.0.7/repository.json"
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        for field in [
            "name",
            "full_name",
            "description",
            "private",
            "archived",
            "default_branch",
            "html_url",
        ] {
            assert!(value.get(field).is_some(), "missing {field}");
        }
    }

    #[test]
    fn rejects_local_and_git_remotes() {
        let config = Config::empty();
        for remote in [
            "../repo",
            "/tmp/repo",
            "file:///tmp/repo",
            "git://forge.example/o/r",
        ] {
            assert!(parse_remote(remote, &config).is_err(), "{remote}");
        }
    }

    #[test]
    fn rejects_malformed_remote_forms() {
        let config = Config::empty();
        for remote in [
            "ssh://git@forge.example:not-a-port/owner/repo",
            "ssh://git:secret@forge.example/owner/repo",
            "ssh://git user@forge.example/owner/repo",
            "ssh://git@@forge.example/owner/repo",
            "git@@forge.example:owner/repo",
            "https://forge.example//owner/repo",
            "https://forge.example/owner/repo/",
        ] {
            assert!(parse_remote(remote, &config).is_err(), "{remote}");
        }
    }
}
