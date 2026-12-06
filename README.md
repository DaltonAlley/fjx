# fjx

fjx is a command-line tool for Forgejo. It works with issues, pull requests,
CI runs and releases.

fjx is one synchronous binary. Its output stays stable, and it handles your
login and HTTP requests safely.

**For people**

- Review, check and merge pull requests.
- Triage issues, and move cards on Gitea project boards.
- Wait for a CI run, or for all checks of a pull request, to finish.
- Read the job logs of a run, dispatch workflows, and publish releases.
- Manage labels, milestones, branches, webhooks, organizations and teams.
- Inside a clone, fjx finds the host and repository from the Git or jj remote.

**For scripts**

- Plain output has one record per line, with fields separated by tabs.
- `--json` prints the full record. `--fields` keeps only the fields you name.
- Each exit code has one fixed meaning. Errors go to stderr, and stdout stays
  empty.
- `--dry-run` prints the request and writes nothing. Merges and deletes also
  need `--yes`.
- fjx never retries a write and never follows a redirect.
- `fjx api PATH` calls any API endpoint that has no command.

**For agents**

- `fjx help` and `fjx schema --json` need no token, repository or network. The
  schema lists the flags, the output fields, and whether a command writes.
- `fjx mcp serve` is a read-only MCP server over stdio that uses your fjx
  login.

fjx is tested against Forgejo 15.0.7 and 17.0 API data. `fjx run logs` needs
Forgejo 16 or newer. Board commands need Gitea (checked with 28.2.0).

## Preview

fjx in its own repository: list pull requests, show the checks of one, print
issues as JSON, and show the request that would create an issue.

![A terminal runs four fjx commands in the fjx repository: pr list prints three pull requests, pr checks 49 prints three CI checks, issue list prints two issues as JSON, and issue create with --dry-run prints the POST request it would send](docs/images/fjx-demo.gif)

## Install (recommended)

Download a release archive, check it, and put `fjx` on your `PATH`. Releases are
on the public [GitHub mirror](https://github.com/DaltonAlley/fjx/releases). The
same releases are on the project's
[Forgejo](https://dyad.tail77425.ts.net/forgejo/dalton/fjx/releases), which
opens only on its private network.

On Linux x86-64 with glibc:

```sh
version=0.8.0
target=x86_64-unknown-linux-gnu
base=https://github.com/DaltonAlley/fjx/releases/download/fjx/v$version
curl -fLO "$base/fjx-$version-$target.tar.gz"
curl -fLO "$base/fjx-$version-$target.tar.gz.sha256"
sha256sum --check "fjx-$version-$target.tar.gz.sha256"
tar -xzf "fjx-$version-$target.tar.gz"
mkdir -p ~/.local/bin
install -m 755 fjx ~/.local/bin/fjx
fjx --version
```

If `fjx --version` is not found, add `~/.local/bin` to your `PATH`.

For another system, set `target` to one of these:

| System | `target` |
| --- | --- |
| Linux ARM64, glibc | `aarch64-unknown-linux-gnu` |
| Linux x86-64, musl (static) | `x86_64-unknown-linux-musl` |
| Linux ARM64, musl (static) | `aarch64-unknown-linux-musl` |
| macOS Apple Silicon | `aarch64-apple-darwin` |

On macOS, check the archive with this command in place of `sha256sum`:

```sh
shasum -a 256 -c "fjx-$version-$target.tar.gz.sha256"
```

On Windows x86-64, in PowerShell:

```powershell
$version = "0.8.0"
$name = "fjx-$version-x86_64-pc-windows-gnu.zip"
$base = "https://github.com/DaltonAlley/fjx/releases/download/fjx/v$version"
Invoke-WebRequest "$base/$name" -OutFile $name
Invoke-WebRequest "$base/$name.sha256" -OutFile "$name.sha256"
$expected = (Get-Content "$name.sha256").Split(" ")[0]
if ((Get-FileHash -Algorithm SHA256 $name).Hash -ne $expected) { throw "checksum mismatch" }
Expand-Archive $name -DestinationPath fjx
.\fjx\fjx.exe --version
```

Then move `fjx.exe` to a folder on your `PATH`.

## Build from source

Install Git, a C compiler (for example GCC or Clang), and Rust 1.97.1. The Rust
version is pinned in [rust-toolchain.toml](rust-toolchain.toml).

```sh
git clone https://github.com/DaltonAlley/fjx.git
cd fjx
cargo install --path . --locked
fjx --version
```

Cargo installs `fjx` to `~/.cargo/bin`. Add it to your `PATH` if it is not
there. fjx is not published to crates.io.

To build without installing:

```sh
cargo build --locked --release
./target/release/fjx --version
```

## Quick start

Log in once. This opens the browser. A standard Forgejo or Gitea server needs
no app registration.

```sh
fjx auth login --host https://forgejo.example
```

To paste a token instead:

```sh
fjx auth login --host https://forgejo.example --with-token
```

In CI, set `FJX_TOKEN` or `FORGEJO_TOKEN`. To let Git and jj use the same
login:

```sh
fjx auth setup-git
```

Some common commands:

```sh
fjx issue list -R owner/repo --json --fields number,title,state
fjx pr checks -R owner/repo 12 --watch
fjx issue create -R owner/repo --title "Bug" --body-file report.md --dry-run
fjx schema pr merge --json
```

To find commands and flags:

```sh
fjx                      # list all commands
fjx issue                # list the actions of one command
fjx help issue create    # flags and an example for one action
```

To print the MCP client entry for your server:

```sh
fjx mcp config --host https://forgejo.example --json
```

## Documentation

- [CLI workflows and reference](docs/cli-workflows.md): login, commands, safety
  rules, output format, boards and MCP
- [Architecture](docs/architecture.md)
- [Release maintenance](docs/releasing.md) and
  [repository maintenance](docs/repository-maintenance.md)
- [Benchmarks](docs/benchmarks.md)
- [MIT license](LICENSE)

## Development and releases

Install the build tools above and [just](https://github.com/casey/just). Tests
also need Bash and `script` (from util-linux). They use local fixtures and need no
Forgejo account.

```sh
just check        # build and tests (GitHub CI gate)
just check-full   # also fmt, Clippy, docs and release tools (Forgejo CI gate)
just              # list all commands
```

`just check-full` also needs Python 3.11 or newer with PyYAML, GNU coreutils,
`tar`, `gzip`, `zip`, `unzip` and `file`. On Linux with Nix,
[shell.nix](shell.nix) provides all of these:

```sh
nix-shell --run 'just check-full'
```

When a version increase merges to `main`, Forgejo CI builds the release for
all six targets, publishes it, and copies it to GitHub. See
[release maintenance](docs/releasing.md).

To record the preview again, see the steps in
[demo.tape](docs/readme-picture/demo.tape).
