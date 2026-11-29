# fjx

`fjx` runs Forgejo from the terminal: issues, pull requests, CI runs and
releases. It is one binary with stable output for scripts and agents, a dry run
for every write, and private token storage.

**For people**

- Review, check and merge pull requests. Triage issues and move cards on Gitea
  project boards.
- Wait for a CI run, or for all checks of a pull request, to finish. Read the
  job logs of a run, dispatch workflows, and publish releases with assets.
- Manage labels, milestones, branches, webhooks, organizations and teams.
- Inside a clone, fjx reads the host and repository from the Git or jj remote.

**For scripts**

- Plain output has one record per line and tab-separated fields. `--json`
  prints the full record; `--fields` keeps only the fields you name.
- Exit codes have fixed meanings. For example, `pr checks` and `run watch` exit
  0 only on success. Errors go to stderr and leave stdout empty.
- `--dry-run` prints the request and sends nothing. Merges and deletes also need
  `--yes`. Writes are never retried, and redirects are never followed.
- `fjx api PATH` calls any endpoint that has no command.

**For agents**

- `fjx help COMMAND` and `fjx schema COMMAND --json` need no token, repository
  or network. The schema lists flags, output fields, and whether a command
  writes.
- `fjx mcp serve` is a read-only MCP server over stdio that uses your fjx login.
  `fjx mcp config` prints the entry for your MCP client.

fjx is tested against Forgejo 15.0.7 and 17.0 API data. `fjx run logs` needs
Forgejo 16 or newer. Board commands need Gitea (checked with 28.2.0).

## Preview

Sample data in fjx's real output formats:

![fjx demo: issue list, JSON output, pr create, run watch, pr merge and release create in a terminal](docs/images/fjx-demo.gif)

## Install (recommended)

Download the archive for your system and its `.sha256` file from
[Forgejo Releases](https://dyad.tail77425.ts.net/forgejo/dalton/fjx/releases)
or the [GitHub mirror](https://github.com/DaltonAlley/fjx/releases).

| System | Archive target |
| --- | --- |
| Linux x86-64 or ARM64, glibc | `x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu` |
| Linux x86-64 or ARM64, musl (static) | `x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl` |
| macOS Apple Silicon | `aarch64-apple-darwin` |
| Windows x86-64 | `x86_64-pc-windows-gnu` (`.zip`) |

Check the archive, then extract it. For example, on Linux x86-64 with glibc:

```sh
sha256sum --check fjx-0.8.0-x86_64-unknown-linux-gnu.tar.gz.sha256
tar -xzf fjx-0.8.0-x86_64-unknown-linux-gnu.tar.gz
./fjx --version
```

Move `fjx` to a directory on `PATH`. On macOS, check with `shasum -a 256 -c`.
On Windows, compare `Get-FileHash -Algorithm SHA256` with the `.sha256` file,
then put `fjx.exe` on `PATH`.

## Build from source

Install Git and Rust 1.97.1 (pinned in [rust-toolchain.toml](rust-toolchain.toml)).

```sh
git clone https://dyad.tail77425.ts.net/forgejo/dalton/fjx.git
cd fjx
cargo install --path . --locked
fjx --version
```

Cargo installs to `$HOME/.cargo/bin`; make sure it is on `PATH`. To build
without installing, run `cargo build --locked --release` and use
`target/release/fjx`. fjx is not published to crates.io.

## Quick start

```sh
fjx auth login --host https://forgejo.example
fjx issue list -R owner/repo --json --fields number,title,state
fjx pr checks -R owner/repo 12 --watch
fjx issue create -R owner/repo --title "Bug" --body-file report.md --dry-run
fjx schema pr merge --json
```

`auth login` opens the browser. No app registration is needed on a standard
Forgejo or Gitea server. To paste a token instead, use
`fjx auth login --with-token`. In CI, set `FJX_TOKEN` or `FORGEJO_TOKEN`.
`fjx auth setup-git` lets Git and jj use the same login.

Run `fjx` for the command list, `fjx COMMAND` (for example `fjx issue`) for its
actions, and `fjx help COMMAND ACTION` for flags and examples.

## Documentation

- [CLI workflows and reference](docs/cli-workflows.md): login, commands, safety
  rules, output format, boards and MCP
- [Architecture](docs/architecture.md)
- [Release maintenance](docs/releasing.md) and [repository maintenance](docs/repository-maintenance.md)
- [Benchmarks](docs/benchmarks.md)
- [MIT license](LICENSE)

## Development and releases

Use Rust 1.97.1 and [just](https://github.com/casey/just). Tests also need Git,
Bash and `script` (util-linux). They use local fixtures and need no Forgejo
account.

```sh
just check        # build and tests (GitHub CI gate)
just check-full   # also fmt, Clippy, docs, release tools (Forgejo CI gate)
just              # list all commands
```

`just check-full` also needs Python 3.11 or newer with PyYAML, GNU coreutils,
`tar`, `gzip`, `zip`, `unzip` and `file`. On Linux with Nix,
[shell.nix](shell.nix) provides all tools: `nix-shell --run 'just check-full'`.

When a version increase merges to `main`, Forgejo CI builds and publishes the
release for all six targets, then copies it to GitHub. See
[release maintenance](docs/releasing.md).
