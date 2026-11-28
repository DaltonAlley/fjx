use std::env;

use crate::args::Args;
use crate::config::{self, Config, Token};
use crate::error::Error;
use crate::host::Host;
use crate::repo::{self, Prefer, Repo};

#[derive(Clone, Copy, Debug)]
pub(crate) enum TokenSource {
    Fjx,
    Forgejo,
    Config,
}

impl TokenSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Fjx => "FJX_TOKEN",
            Self::Forgejo => "FORGEJO_TOKEN",
            Self::Config => "config",
        }
    }
}

pub(crate) struct Context {
    pub(crate) host: Host,
    pub(crate) repo: Option<Repo>,
    pub(crate) token: Option<Token>,
    pub(crate) token_source: Option<TokenSource>,
    pub(crate) config: Config,
    pub(crate) config_path: Option<std::path::PathBuf>,
}

impl Context {
    pub(crate) fn resolve(args: &Args, need_repo: bool, need_token: bool) -> Result<Self, Error> {
        let config_path = config::path_for_context()?;
        #[cfg(any(unix, windows))]
        let mut config = match config_path.as_deref() {
            Some(path) => Config::load(path)?,
            None => Config::empty(),
        };
        #[cfg(not(any(unix, windows)))]
        let mut config = Config::empty();
        let explicit_repo = args
            .repo
            .as_deref()
            .map(Repo::parse)
            .transpose()?
            .or_else(|| {
                env_nonempty("FJX_REPO")
                    .map(|value| Repo::parse(&value))
                    .transpose()
                    .ok()
                    .flatten()
            });
        let repo_env_invalid =
            args.repo.is_none() && env::var_os("FJX_REPO").is_some() && explicit_repo.is_none();
        if repo_env_invalid {
            return Err(Error::context("FJX_REPO is not a valid OWNER/REPO"));
        }
        let explicit_host = args
            .host
            .as_deref()
            .map(Host::parse)
            .transpose()?
            .or_else(|| {
                env_nonempty("FJX_HOST")
                    .map(|value| Host::parse(&value))
                    .transpose()
                    .ok()
                    .flatten()
            });
        let host_env_invalid =
            args.host.is_none() && env::var_os("FJX_HOST").is_some() && explicit_host.is_none();
        if host_env_invalid {
            return Err(Error::context("FJX_HOST is not a valid host URL"));
        }
        let remote = if (need_repo && explicit_repo.is_none()) || explicit_host.is_none() {
            let prefer = remote_preference(explicit_host.as_ref(), need_token);
            repo::infer(&config, explicit_repo.as_ref(), prefer)?
        } else {
            None
        };
        let repository = explicit_repo.or_else(|| remote.as_ref().map(|value| value.repo.clone()));
        if need_repo && repository.is_none() {
            return Err(Error::context(
                "repository context is required; use -R OWNER/REPO",
            ));
        }
        let (remote_host, unmatched_ssh_host) = remote.map_or((None, None), |value| {
            (Some(value.host), value.unmatched_ssh_host)
        });
        let unmatched_ssh_host = unmatched_ssh_host.filter(|_| explicit_host.is_none());
        let selected_host = explicit_host.or(remote_host);
        let host = match selected_host {
            Some(host) => host,
            None => config
                .default_host()?
                .ok_or_else(|| Error::context("host context is required; use --host URL"))?,
        };
        let (token, token_source) = if let Some(token) = token_from_env("FJX_TOKEN")? {
            (Some(token), Some(TokenSource::Fjx))
        } else if let Some(token) = token_from_env("FORGEJO_TOKEN")? {
            (Some(token), Some(TokenSource::Forgejo))
        } else if let Some(value) = if need_token {
            saved_token(&mut config, &host, config_path.as_deref())?
        } else {
            config.token(&host)
        } {
            (Some(value), Some(TokenSource::Config))
        } else {
            (None, None)
        };
        if need_token && token.is_none() {
            // The remote's SSH name was only assumed to serve HTTPS as well.
            let hint = unmatched_ssh_host.map_or_else(String::new, |name| {
                format!(
                    "; if {name} is an SSH alias for a host you are logged in to, run fjx auth add-ssh-alias {name} --host URL"
                )
            });
            return Err(Error::context(format!(
                "no token is available for {}{hint}",
                host.as_str()
            )));
        }
        Ok(Self {
            host,
            repo: repository,
            token,
            token_source,
            config,
            config_path,
        })
    }
}

/// Refresh before the command runs, never by replaying a failed API operation.
pub(crate) fn saved_token(
    config: &mut Config,
    host: &Host,
    path: Option<&std::path::Path>,
) -> Result<Option<Token>, Error> {
    if let Some(saved) = config.oauth(host)
        && saved.expires_at <= crate::oauth::now()?.saturating_add(30)
    {
        let path = path.ok_or_else(|| Error::context("saved token path is unavailable"))?;
        let _lock = config::auth_lock(path)?;
        // Another CLI or Git invocation may already have rotated this token.
        *config = Config::load(path)?;
        let Some(saved) = config.oauth(host) else {
            return Ok(config.token(host));
        };
        if saved.expires_at > crate::oauth::now()?.saturating_add(30) {
            return Ok(config.token(host));
        }
        let (token, oauth) = crate::oauth::refresh(host, saved)?;
        config.save_oauth(host, token, oauth)?;
        config.save(path)?;
    }
    Ok(config.token(host))
}

/// Only a command that sends a token skips a remote with no saved login, and
/// an environment token serves any host.
fn remote_preference(explicit_host: Option<&Host>, need_token: bool) -> Prefer<'_> {
    match explicit_host {
        Some(host) => Prefer::Host(host),
        None if need_token
            && env::var_os("FJX_TOKEN").is_none()
            && env::var_os("FORGEJO_TOKEN").is_none() =>
        {
            Prefer::Login
        }
        None => Prefer::Order,
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

fn token_from_env(name: &str) -> Result<Option<Token>, Error> {
    let Some(value) = env::var_os(name) else {
        return Ok(None);
    };
    let value = value
        .into_string()
        .map_err(|_| Error::context(format!("{name} must be valid UTF-8")))?;
    Token::parse(value)
        .map(Some)
        .map_err(|_| Error::context(format!("{name} is not a valid token")))
}
