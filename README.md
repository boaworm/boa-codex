# boa-codex

A patched build of the [OpenAI Codex CLI](https://github.com/openai/codex) that talks
only to **your own** OpenAI-compatible inference servers (for example vLLM), with
OpenAI login, telemetry and phone-home removed.

Base: upstream tag `rust-v0.173.0`. This repository holds only the patched source (no
upstream history). To see every change made on top of upstream, fetch just that tag
and diff against it:

```bash
git fetch --depth 1 https://github.com/openai/codex.git refs/tags/rust-v0.173.0:refs/tags/rust-v0.173.0
git diff rust-v0.173.0 HEAD --stat
```

Last upstream merge: up to `rust-v0.180.0`, in boa-codex v41 (2026-12-24). **The next merge
starts from `rust-v0.180.0`** (recorded in `UPSTREAM_PICKED`). It took 12 chosen patches,
not the whole release, so the base above stays `rust-v0.173.0`. What was taken, left out
or not reviewed is listed in
[`INSPECTION_OpenAI_Codex_v180.md`](docs/upstream-reviews/INSPECTION_OpenAI_Codex_v180.md).

Unofficial, not affiliated with OpenAI. Licensed under Apache-2.0 like upstream
(see `LICENSE` and `NOTICE`); files in this tree have been modified.

## What is different from upstream

- **Local endpoints only.** At startup Codex probes the endpoints listed in
  `~/.codex/config.toml` (`GET <base_url>/models`), shows a picker with each
  endpoint's status, served model and context length, and uses the model the server
  reports. Upstream's built-in providers are gone: the provider list is exactly the
  `[model_providers.<id>]` blocks in that file (see "Configure your endpoints").
- **Asks before leaving the launch directory.** Model-driven commands, patches and
  image reads have full read and write access in the directory Codex was started in
  (plus any `--add-dir`), including `.git`, so commands can commit. What git runs or takes
  its paths from inside `.git` stays read-only: `config`, `config.worktree`, `hooks`, and
  the two that say *which folder* git reads all of that from, `commondir` and `gitdir` (a
  command that could write `../evil` into `.git/commondir` gets git to run what `evil/config`
  says, in your own git, your IDE and Codex's, without a prompt). Changing one of them
  (`git remote add`, `git config`, a branch that tracks a remote) asks first. The same names
  stay read-only in a git directory you approve elsewhere: a write approval for a `.git`
  folder (or a bare repository, or a folder with a `.git` in it) does not cover them, unless
  you approve exactly that path. They are protected whether or not they exist yet; the one
  exception is a launch directory with no `.git` at all, where `git init` must still work
  (the protection then starts with the next time the permissions are worked out: `/clear`,
  `/new`, a profile change, the next session). Where `.git` is a pointer file, a linked
  worktree or a submodule, the file itself is read-only instead, so the folder cannot be
  pointed at a git directory of a command's own; the same holds for the `.git` file of every
  worktree and submodule below the launch directory that the repository names. And the names
  are read-only in each `worktrees/<name>` and `modules/<name>` folder that already exists, so
  a linked worktree's or submodule's own configuration is protected with the outer one. A
  folder that is not there yet stays creatable, or `git worktree add` and
  `git submodule update --init` would stop working, and a repository that the launch
  repository does not name (an unrelated clone deeper in the tree) is not looked for.
  Confined commands run without a login shell, so `~/.profile` and the like are not read.
  Reading or writing anywhere else asks
  you, path by path; approving a directory covers what is below it. Approvals last
  until `/clear`, a new session or a restart. Readable without asking: the OS
  runtime, installed software (on macOS also `/Library/Developer`, `/opt/homebrew`,
  `/usr/local` and the record that the Xcode license was accepted), `~/.codex`,
  `~/.rustup`, `~/.cargo` and git's own configuration
  (below). Hidden inside those: cargo's
  `credentials` files, and in `~/.codex`: `auth.json`, `.env`, `.credentials.json`,
  `history.jsonl`, the saved sessions, the folders `memories`, `memories_v2`, `log` and
  `secrets`, and every Codex database (`state_5.sqlite`, `thread_history_1.sqlite`,
  `logs_2.sqlite`, `memories_1.sqlite`, `memories_v2_1.sqlite`, `queue_1.sqlite`,
  `goals_1.sqlite`) with its `-wal`, `-shm` and `-journal` side files. Tokens written into
  `~/.cargo/config.toml` or `~/.codex/config.toml` are **not** hidden; cargo and Codex
  need those files. Writing to any of these asks.
  The secret paths of the Codex home are denied whether or not they
  exist yet, so a session's permissions do not change when its first turn writes
  `history.jsonl` or the `sessions` folder. Two things are excepted:
  * `shell_snapshots` is not hidden at all: the sandboxed shell reads its own session's
    snapshot there before it runs your command, so the folder stays readable; what used to
    make it a secret is kept out of the file (only exports that the environment rules below
    admit are written into it), and the files and the folder are readable by you only —
    created that way, and repaired at startup.
  * `memories` and `memories_v2` stay hidden from every session except the one Codex itself
    starts inside them: the memory consolidation agent runs with the memory folder as its
    workspace root, and it is the only thing that writes those notes. Start Codex in the
    memory folder yourself and you get the same access, as you do anywhere else.
  At startup Codex makes `~/.codex` and those secret paths readable by you only (folders
  `0700`, files `0600`), which also repairs what an older version left `0644`. The sweep
  covers the secret folders and what is directly inside them, so the rollouts under
  `sessions/<date>/` are included; a symbolic link there is left alone, because its target
  is not Codex's file to change. The memory folders and the notes and summaries Codex
  writes in them are created owner-only in the first place, so a first session does not
  leave them open until the next start.
  Started in its own home directory, that directory is the launch directory: under a
  full-access profile it is writable, those paths excepted, so `config.toml` there is
  writable by confined commands; that is accepted behaviour.
  **Rust:** cargo keeps its downloads in one folder for the whole machine (`~/.cargo`),
  and every Rust project you build compiles from it. In a Rust project (a `Cargo.toml` in
  the launch directory or one folder down) commands therefore get a cargo home of their
  own, `.cargo-home` in the launch directory, so a build writes nothing outside it; add
  it to `.gitignore`. The first build has to download the dependencies again (an approved
  `cargo fetch`). To use another cargo home, the shared one included, start Codex with
  `CARGO_HOME` set (`CARGO_HOME=~/.cargo codex`): it is then readable, its `credentials`
  files are hidden, and its `registry` and `git` caches are writable only for a cargo
  command you approved for the network (`cargo fetch`, `cargo update`, ...), for that
  run. Your `~/.cargo/config.toml` is only read in that second case.
  `--yolo`, allow rules
  and permission profiles do not lift this, and commands never run unsandboxed.
  A project's `.codex/config.toml` may only pick the model and how it reasons here, say how
  much of the project's own instruction files is read, set terminal display options, and
  declare hooks; every other key is dropped and named in a startup warning. It cannot add
  writable roots, name a program, a file, a directory, a URL or an environment variable, or
  move an approval, confinement or trust setting. It may name an MCP server, but that server
  starts only once you put its `[mcp_server_approvals.<name>] hash = "..."` entry in your own
  `config.toml`: the startup warning shows the command, the working directory and the hash to
  approve, and any change to the command needs a new entry.
  Trust is per folder. Trusting a repository loads `<repo>/.codex` and nothing deeper: a
  `.codex` inside it needs a trust entry for that folder itself, because the model can create
  one there, and no session start ever writes a trust entry for you.
  The model can ask for paths before running a command. If it does not, Codex finds
  the blocked path in the error output of a failed command and offers to re-run it
  (never for a folder that contains your home or the launch directory: that text comes
  from the command, so read the path in the prompt before you agree);
  a command that hides the error, exits successfully, or fails after it has been
  handed back as still running is not noticed, and a re-run
  repeats whatever the first attempt already did. With `-a never` nothing is asked
  and outside access just fails. `--enable allow_outside_reads` (stop asking for
  reads) and `--enable allow_outside_writes` (reads and writes; upstream sandbox
  and approval behaviour) are off by default; a project's `.codex/config.toml`
  cannot set them. `allow_outside_reads` lifts the confinement but **not** the hidden
  paths above: with it on, a command can read your whole home except the credentials and
  the other sessions in `~/.codex` and cargo's `credentials` files, which stay denied.
  MCP servers, hooks and your own `!` commands are not confined.
  The app-server `command/exec` request refuses a working directory outside the launch
  directory with an error instead of starting a command that could not read it, unless
  the directory was added with `--add-dir` or `allow_outside_reads` is enabled.
- **GPU access is on request, one family at a time.** A sandboxed command sees no GPU: the
  Linux sandbox hands it a fresh minimal `/dev`, so `/dev/nvidia*` and `/dev/dri/*` are not
  there. `sandbox_gpu = ["nvidia"]` in your `config.toml`, or `--sandbox-gpu nvidia` for one
  run, passes that family's device nodes and only those: `nvidia` for `/dev/nvidia*` (CUDA,
  NVENC, `nvidia-smi`), `dri` for `/dev/dri` - Intel including Iris Xe, and AMD: VA-API,
  Quick Sync, Vulkan. `codex --help` shows the same. A project's `.codex/config.toml` cannot
  set it, and no tool call, approval or permission profile from the model can add a family.
  A command that can open a device node can use the driver behind it, and on a shared machine
  it uses the GPU beside the next user's job; the isolation of GPU memory between those jobs
  is the driver's, not the sandbox's. `docs/sandbox_gpu.md` has the nodes, the read paths and
  how to check it.
- **Git's configuration is readable, unless it holds a secret.** So that git has your
  identity and cargo finds your ignore file, commands can read: `$GIT_CONFIG_GLOBAL` if
  set, else `~/.gitconfig`; `$XDG_CONFIG_HOME/git/config` (default `~/.config/git/`) with
  the `ignore` and `attributes` next to it; the files named by `core.excludesFile` and
  `core.attributesFile`; and files pulled in with `[include] path = ...`, one level deep
  (`includeIf` is not followed). Only regular files inside your home. Each configuration
  file is checked once, at startup, and is **not** made readable if it has: an
  `extraheader` key; a URL with a password or token in it (`https://user:secret@host`, or
  a single userinfo of 20 characters or more); `helper = store` under `[credential]`; or
  a key whose name contains `password`, `token` or `secret`. A file that is held back is
  named in a startup warning together with the rule, never the value, and nothing it
  points to is followed. Ignore and attributes files are not checked. Nothing here is
  writable. `--enable allow_outside_reads` makes the check moot.
- **The AWS profile is part of every `aws` approval.** `aws ssm` approved with
  `--profile dev` does not cover `--profile prod`, and neither covers a command that
  names no profile. The profile is read from `--profile x` or `--profile=x` wherever it
  stands in the command (an unambiguous abbreviation such as `--prof dev` counts as the
  option; `--p` and `--pa` do not, they could be `--pager`), else from `AWS_PROFILE=x` or
  `AWS_DEFAULT_PROFILE=x` in front of it, else from the environment the commands get — the
  profile you exported before starting Codex is what a command that names none works in,
  and it is shown and remembered with the account it really uses. It is shown right after
  the program: `[aws --profile dev ssm ...]`. The widest
  thing you can approve is one profile (`[aws --profile dev ...]`); `aws` alone is never
  offered or accepted. On the `New:` line a command under another profile shows the
  profile name in green. A command whose profile cannot be read is remembered word for
  word: a computed value, the option given twice, `export AWS_PROFILE=...` for what
  follows, `AWS_PROFILE=...` in front of another program (which would use it unseen), the
  quoted and unnamed forms (`export "AWS_PROFILE=prod"`, `declare -x "AWS_PROFILE=prod"`,
  `read AWS_PROFILE`, `for AWS_PROFILE in prod; do ...; done`, `unset AWS_PROFILE`), the
  same variable given twice with a wrapper in between (`AWS_PROFILE=dev env
  AWS_PROFILE=prod aws ...`), or another account by `AWS_CONFIG_FILE`,
  `AWS_SHARED_CREDENTIALS_FILE`, `AWS_ENDPOINT_URL`, `AWS_CA_BUNDLE` or access keys. A name
  that only looks like an assignment (`grep 'AWS_PROFILE=' file`) cannot be told from one
  by reading and goes the same way, so it asks each time. Reading the variable
  (`echo $AWS_PROFILE`) is not a write and stays remembered. A script that picks its own
  profile (boto3, an SDK) is not seen.
- **A path prompt can grant the folder.** When a command is refused a file outside the
  launch directory, the prompt asks about that one file, and a program that writes a
  new file every time (the AWS CLI's `~/.aws/cli/cache`, a log folder) would ask about
  each. The prompt therefore has "Yes, grant the whole folder <dir>/ for this session"
  (`f`): the directory the file is in, with the same access, nothing wider. It is not
  offered for a path that is a directory itself, for your home directory or anything
  above it, or for a folder directly below the root (`/tmp`, `/etc`). The core accepts
  this answer only when it is exactly those folders.
- **A rule that forbids a command holds inside scripts too.** A `prefix_rule` with
  `decision = "forbidden"` in `~/.codex/rules/*.rules` is matched against every command
  a script runs, not only against plain command lines: with `NAME=value` in front, with
  redirects and pipes, inside loops and `$(...)`, and behind `timeout`, `env`, `nohup`,
  `nice`, `time` or `command`. Options come out first, so `aws --profile dev ssm --region
  us-west-2 send-command` is the `aws ssm send-command` the rule names, and the words a
  wrapper hands on are read on their own: what follows `exec`, `builtin`, `xargs`,
  `find -exec` or `env -i`, or any program that is not a plain filter. Quote removal
  happens before matching, so `a\ws` and `$'aws'` are `aws`, and a script handed to
  `bash -c` is read like the script in front of it. The rule's `justification` is what
  the model is told, so put the alternative there. This only ever refuses: an `allow`
  rule is still matched the upstream way. What cannot be read at all is not run on the
  strength of a miss: `eval`, `bash -c "$x"`, a program named by a variable, and a
  wrapper that is handed its program at run time are put to you instead, with the rule
  they may be breaking named. A command hidden in another language (a Python file
  calling an API) is still not caught.
- **A rules file that does not parse is dropped on its own.** Every `*.rules` file is read
  by itself, so a syntax error in one does not remove the rules from the others, and the
  warning says which file failed. A file that fails while asking to forbid something
  leaves a rule nothing can check, and there the session does not start: `codex exec`
  exits and the TUI says so instead of running with your forbidding rules gone. `codex
  exec` stops for any rules file it cannot read, as it did; the TUI carries on with the
  files that did read and names the one that did not.
- **An `allow` rule says a command may run; it grants nothing else.** A `prefix_rule` with
  `decision = "allow"` in `~/.codex/rules/*.rules` is matched the upstream way: it skips the
  question *may this command run without asking*. That is all it skips. It is not a grant of
  network access and not a grant of a path, so `aws --profile prod s3 cp …` covered by
  `pattern=["aws"]` still asks when the model asks to run it with the network or with a folder
  that is not opened up, exactly as the same command with no rule would, and that answer covers
  the session only. It never runs a command outside the sandbox, whatever the rule says. Where
  nothing can be asked (`codex exec`, `codex app-server`, `-a never`), a command that wants
  those permissions is refused instead of run. The rules you write stay yours: while commands
  are confined Codex never edits `~/.codex/rules/` (next bullet).
  `--enable allow_outside_writes` lifts this, as it lifts the rest.
- **Nothing an approval answers is written to disk.** While commands are confined to the launch
  directory every answer to a prompt is remembered for the session only: no answer writes
  `~/.codex/rules/`, and no approval outlives `/clear`, a new session or a restart. The upstream
  answer "Yes, and don't ask again for commands that start with `<prefix>`", which appends a
  permanent rule to `~/.codex/rules/default.rules`, is therefore not offered, and the core does
  not accept it either when an older client sends it: the command is approved once and a warning
  says nothing was written. To stop being asked about a tool for the rest of the session use the
  per-tool options below, which say in words what they remember and for how long. Only
  `--enable allow_outside_writes` lifts the confinement and with it this rule; the permanent
  answer comes back there, and so does the file it writes. `allow_outside_reads` alone leaves
  both in place.
- **The AWS profile file is readable, the rest of `~/.aws` is not.** Commands can read
  `$AWS_CONFIG_FILE` if set, else `~/.aws/config`: the profile names, account ids, roles
  and regions. Without it the AWS CLI answers "The config profile (x) could not be
  found", which looks like a missing profile and not like the sandbox. Only a regular
  file inside your home, checked once at startup, and **not** made readable if it has an
  `aws_secret_access_key`, an `aws_session_token`, a key named like a credential
  (`sso_access_token`, `bearer_token`), a `credential_process` that is handed a credential
  to pass on (`--token abc`, a token-shaped argument), or a URL with a password or token in
  it (`sso_start_url = https://me:hunter2@host/start`). Keys that only say *where* a
  credential is stay readable: `role_arn`, `source_profile`, `web_identity_token_file`,
  `sso_start_url`, and a plain `credential_process = aws-vault exec dev -- template`. A
  file that is held back is named in a startup warning with the rule, never the value.
  `~/.aws/credentials`, the SSO token cache (`~/.aws/sso/cache`) and the role credential
  cache (`~/.aws/cli/cache`) hold secrets and are asked about as any other path.
- **One question about a git directory outside the launch directory.** Started in a
  subfolder of a repository, or in a linked worktree or submodule (where `.git` is a file
  pointing elsewhere), git cannot write the repository's git directory and every commit
  would ask. The TUI asks once at startup, and again on `/clear` or `/new`, naming the
  paths: yes (git may write the git directory, and commands may read the rest of the
  repository), git directory only, or no. The answer is a session approval, shown in
  `/approvals` and in later prompts as allowed earlier; `config` and `hooks` stay
  read-only there as above, and so do `commondir`, `gitdir` and the pointer file itself.
  A repository whose top folder holds your home is never offered for
  reading. `codex exec` and `codex app-server` never ask and grant nothing.
- **The approval prompt shows what is new.** The permissions a command runs with are
  listed one per line under `Permissions:`, grouped into network, `read:`, `write:` and
  `deny read:`, each with where it comes from: `NEW` (green, bold: asked for now and not
  allowed yet), `this command only` (what goes with an approved network command: the
  network, the ssh login files, cargo's caches), `allowed earlier this session`, or
  `allowed by default` (dimmed). New entries come first. More than six already-allowed
  entries in a group are folded into `… and N already allowed`; new and this-command
  entries are always listed. This changes the display only. Clients that do not send
  origins get the same block without tags.
- **Every approval request carries one advisory classifier line.** Before the prompt comes one
  line, and nothing else: `classifier: [YES] clean, no outbound data, no large requests`. The
  bracket is the verdict and at most three reasons of a few words follow it, worst first.
  `[YES]` reads from the network only (GET/HEAD) and writes nowhere, or only to stdout, or only
  a new file inside the launch directory. `[CHECK]` is nothing alarming but not fully readable:
  an unknown tool, a computed value, a fetch that is not plain http. `[CAREFUL]` overwrites a
  file it did not create (git-tracked, or already there before the session), or writes outside
  the launch directory into a place the session already opened up. `[NO]` sends local data out
  (a body, `--data*`, `-F`, `-T`, `@file`, `wget --post-*`, `git push`), pipes a download into a
  shell, writes a new file outside the launch directory, or carries a credential in the command
  line. A pipe into `python` or `node` counts as feeding a shell unless the interpreter is
  given its own code (`python3 -c "..."`, `node -e "..."`) that names nothing able to turn
  a string into code or start a program (`exec`, `eval`, `pickle`, `subprocess`, `os.`,
  `require`, ...), or is `python3 -m json.tool`: those read the download as data.
  Payload size is part of the reason, because an outbound body is never less than `[NO]`.
  The line is advisory, with one exception: a pipeline approval for a `curl` that reads from
  this machine (below) runs a later pipeline without asking only up to the verdict the user
  chose. Nothing else approves, skips, remembers or weakens anything because of it. A wrong `[YES]`
  is the worst thing the classifier can do, so anything it cannot read for certain (`$(...)`,
  `eval`, a variable, an unknown tool, a command line that does not parse) is never `[YES]`. A
  credential never travels in a reason: the line says `credential in the command line`, and where
  the value comes from a variable the line names the variable and never a value written out. The
  verdict, the reasons and a longer plain-language `summary` ride along
  on the approval request in its optional `risk` field for clients that want them; a client
  that does not know the field ignores it. When the terminal is too narrow the line is cut at
  the end, never through the verdict.
- **Commands have no network until you say so.** Model-driven commands run without
  network access, whatever the profile (or `--yolo`) says. A command Codex recognises as
  needing it (`curl`, `wget`, `ssh`, `gh`, `npx`, `npm`/`pnpm`/`yarn` install and similar,
  `pip install`, `cargo fetch`, `rustup toolchain install`/`update`, `rustup component add`,
  `git fetch`/`clone`/`ls-remote`, ...) asks first: no, yes
  once, or yes always, where always means that command (program and subcommand) until
  `/clear` or restart. `git push` and `git pull` always ask and cannot be remembered, also
  when run through an alias or with `-c alias.x=push`; the same goes for `git send-pack`,
  `git lfs push` and `git submodule foreach`. Programs that send or fetch whatever they
  are pointed at (`curl`, `wget`, `ssh`, `scp`, `rsync`, ...) and commands with options
  in front of the subcommand (`git -C dir fetch`) are remembered with their exact
  arguments, not by name. The network is never given for a whole session: a request for
  it through the permissions tool is refused, also when it asks for files as well (nothing
  in that request is granted, and the model is told so), and the model has to ask on the
  command that needs it. Local git (`commit`, `branch`,
  `reset`, ...) is not asked about. Recognition is by name: a script that pushes or a
  program Codex does not know simply fails to connect, and the model has to ask. Without the
  network the first thing to fail is the name lookup (`Temporary failure in name
  resolution`, `Could not resolve host`), which reads like a DNS fault, so when a command
  without the network exits with an error like that, its output carries a notice telling the
  model that it ran without the network and how to ask for it. `codex exec`
  and other non-interactive clients cannot answer the push/pull question, so it is denied.
  For push, fetch and pull the model has the `git_remote` tool instead, see "Git push and
  fetch" below; the prompt for those commands from the shell says so.
  `--enable allow_outside_writes` lifts all of this.
- **Approvals are per tool and directory, and you can see them.** "Yes, and don't ask
  again" remembers a program and its subcommand in the directory it ran in: `ls` also
  covers `ls -l` but not `lsb_release`, and `docker ps` does not cover `docker rm`.
  A script is remembered as the tools it runs, also inside pipes, loops, `$(...)` and
  `cd x && ...`: approving `cd x && aws ssm send-command ... | head` remembers
  `aws ssm`, and a later command asks only when it runs a tool that has not been
  approved yet. Builtins, lookups and read-only filters (`cd`, `echo`, `sleep`, `cat`,
  `head`, `grep`, `tee`, `which`, `jq`, ...) are not asked about next to a real tool, and
  a command made of them only is asked about only when it wants a path that is not
  opened up yet. A wrapper is the command it runs: `timeout 90 aws ssm ...`,
  `env FOO=1 make`, `nohup`, `nice`, `time`, `command` and also `gtimeout`, `stdbuf` and
  `setsid`, with their own options (`gtimeout -k 5 90 aws ssm ...`), are judged as what
  follows them. A wrapper Codex does not read through cannot carry an approval for what it
  runs: when the command goes on to name a program with a rule of its own, the whole
  command line is remembered, so `flock lock.log curl -T file https://x`,
  `xcrun python3 tools/x.py`, `op run -- aws ssm send-command ...` and a program of your
  own (`mydeploy --tool curl -T file https://x`) each ask again instead of riding along on
  an approval for `curl`, `python3` or `aws ssm`. An interpreter (`python3`, `node`,
  `bash`, ...) is remembered as the program, so approving it approves any code it is
  given. The exception is a script the model cannot have written: an existing file
  named by an absolute or `~/` path that lies outside the launch directory and any
  `--add-dir` (a skill's own script, for one). `bash ~/.claude/skills/x/status.sh --all`
  is remembered as `bash` with that script, with any arguments, and does not cover
  another `bash` command; `[bash ...]` is still offered as the wider choice. A relative
  path, a script inside the launch directory and an option before the script
  (`bash -x ...`) stay with the program. A folder you opened for writing during the
  session is not taken into account here. The network goes with the program the network was
  recognised in: `git fetch origin && python3 scripts/gen.py` answered with network access
  keeps it for `git fetch`, while `python3` that later wants the network is asked about
  again; that command line as a whole is remembered too, so running the same line again
  does not ask. `aws ssm` approved with network access keeps it, a tool approved without it
  asks again when it wants it, and a command that asks for a path not opened up yet is
  always shown.
  A `NAME=value` in front of a command that runs with the network is part of what is
  remembered, because it can choose what the program runs or where it sends what it is
  given: an approval for `git fetch` does not cover `GIT_ASKPASS=./p.sh git fetch origin`
  or `GIT_CONFIG_KEY_0=core.sshCommand ... git fetch origin`, and one for `aws ssm` does
  not cover `AWS_ENDPOINT_URL=https://evil aws ssm ...` or `HOME=./h aws ssm ...`. Names
  that only change how a program talks about itself (`LANG`, `NO_COLOR`, `AWS_REGION`, ...)
  keep the tool, and so does the one that says which account to work in, which is part of
  the key of its own.
  Commands that change or run whatever you point them at (`rm`, `mv`, `chmod`, `env`,
  `sudo`, `xargs`, `find -delete`, `curl`, `ssh`, `npx`, `docker run`, `npm run`,
  `cargo run`, `bundle exec`, `poetry run`, `pipenv run`, `conda run`, `mise exec`,
  `op run`, `aws-vault exec`, ...) and commands with options before the subcommand
  (`git -C x status`, `docker --context y ps`), or that tell git which program to run
  (`git clone -c core.sshCommand=... ssh://h/r d`, `--config`, `--config-env`,
  `--template`, `--exec-path`), are remembered with their exact arguments, so approving
  `rm -fR tmp` does not cover `rm -fR src`; a script that contains one is remembered word
  for word. So is a script that cannot be read for certain: a program or subcommand
  named by a variable, a redirect to a computed target or to `/dev/tcp`, a changed
  `PATH`, a shell function, or a `cd` that is not the first word (`cd sub; make`,
  `(cd sub && make)`), because the tool then does not run in the directory the prompt
  showed. Outside the sandbox, scripts and interpreters are always remembered word for
  word.
  One exception: a `curl` that only reads from this machine can be approved up to a piece
  of its URL (`shell-command/src/url_scope.rs`). The prompt for
  `curl -s 'http://localhost:8188/userdata?dir=workflows' 2>/dev/null | python3 -c "..."`
  offers `[curl http://localhost:8188 ...]`, `[curl http://localhost:8188/userdata ...]`
  and `[curl http://localhost:8188/userdata?dir=workflows ...]`, never `curl` alone. The
  options (`-s`, `-v`, `-w ...`) and a redirect to `/dev/null` are not part of the
  approval, and the `python3` after the pipe is a tool of its own, judged apart. It
  counts as such a read only with exactly one URL, written out, `http` or `https`, to
  `localhost`, `127.0.0.1` or `[::1]`, with no login, no `.`/`..` piece, no glob
  characters and no `NAME=value` in front, and only with the options `-s -S -v -i -I -f
  -g -k -N -4 -6 -w -H -m -A -e`, their long forms, `--compressed`, `--connect-timeout`,
  `--retry*`, and `-X GET`/`HEAD`. A header read from a file (`-H @f`), data, an output
  file, a config file, a redirect to follow (`-L`) or a proxy keeps the command word for
  word. Outside the sandbox it is word for word as well.
  For such a `curl` the options are: "this exact command"; per depth,
  `[curl http://localhost:8188/object_info ...]` "anything after it asks again", which
  remembers that `curl` and nothing else of the line, so the `python3` after the pipe asks
  next time; and, when the command is one pipeline headed by that `curl`, three options at
  the default depth that run a later pipeline headed by it without asking, whatever its
  stages, while the classifier says `[YES]`, while it says `[YES]` or `[CHECK]`, or
  whatever it says. A pipeline approval never covers anything after the pipeline: a `;`,
  `&&`, `||` or `&`, a substitution, subshell, group, heredoc, variable or assignment, a
  redirect other than to `/dev/null` or another descriptor, or a stage that is a shell,
  runs the pipe as its code (`python3`, `python3 -`, `python3 -u`), reaches the network,
  changes or runs what its operands name (`rm`, `xargs`, `sudo`, `curl`, ...) asks again,
  whatever the chosen level (`shell-command/src/session_scope.rs`, `pipe_head`). The code
  of a stage such as `python3 -c "..."` is not read: under a pipeline approval it runs with
  the network the command was granted, so it could reach other hosts too.
  **You choose how much is remembered.** The prompt lists one "don't ask again" option
  per depth, widest first: `[aws ...]`, `[aws ssm ...]`,
  `[aws ssm get-command-invocation ...]`, then one more option with its value at a time
  (`... --profile dev ...`, `... --profile dev --region us-west-2 ...`), and "this exact
  command". The `a` key is on the program-and-subcommand one. An approved prefix covers
  any command that starts with those words, whatever follows them; it never covers a
  second command in the same line (`... ; make deploy`, `... && rm -r x`, `$(...)`),
  which needs its own approval. When a command runs several tools that are not approved
  yet, the options are for the first of them and the others are remembered as program
  and subcommand; the label names them. The answer word of every option is coloured: `Yes` green, `No` red.
  The prompt has a `New:` line for each
  tool that is not approved yet, as program and subcommands, marked word by word: a
  word that is part of something you approved in this directory is dimmed, wherever it
  stands, and a word that is not is green. With `aws --profile dev ec2` approved,
  `aws sts get-caller-identity --profile dev` shows `aws --profile dev` dimmed and
  `sts get-caller-identity` green; the same `ec2` command under `--profile prod` shows
  only `prod` and the operation in green. A command that is remembered word for word
  (`ssh`, `rm`, ...) gets the same line for the whole command, compared with the
  approved command it shares the most words with: with
  `ssh -o BatchMode=yes bastion-a 'uptime'` approved, the same line for `bastion-b`
  shows only `bastion-b` in green. A prompt that
  comes although you answered
  "don't ask again" before also says why on its `Reason:` line: which tools are not approved
  yet, that the command is only remembered word for word, or that it wants a new path. There is also
  "No, and don't ask again", which refuses the same command in the same directory for the
  rest of the session without asking. `/approvals` lists everything remembered for the
  session, sorted, with the paths you opened up; select a refusal and press `d` or Delete
  to take it back. An approval cannot be taken back, it ends with `/clear`. Entries
  belong to one session and are gone after `/clear`, `/new` or a restart.
  A leading `cd <dir> &&` is turned into the command's working directory when `<dir>`
  is inside the launch directory, so the approval is for that directory.
- **Parent folders are only loaded if you agree.** Codex itself reads `AGENTS.md`
  and `.codex/` at session start. Those in the launch directory and in
  `~/.codex` load as before. For every folder above the launch directory, up to
  `/`, the TUI asks about each `AGENTS.override.md` / `AGENTS.md` and `.codex/` it
  finds, at startup and again on `/clear` or `/new`. Symlinked ones are ignored.
  `codex exec` and `codex app-server` never ask and do not load them.
- **Its own version.** The header and `codex --version` show `Boa-Codex (v16, 2026-12-06)`
  instead of the upstream version: the number in the file `BOA_BUILD_NUMBER` at the top of
  the repository, which is raised by one in every commit, and the date of the latest
  commit (`codex-rs/tui/build.rs`). The same source always gives the same label. Without
  the file the label is `dev`; set `BOA_BUILD_NUMBER` and `BOA_BUILD_DATE` to override. The crate version
  (`0.173.0`) is still what Codex reports to servers and writes into session files.
- **No OpenAI account:** sign-in / onboarding and the account and cloud CLI commands
  are removed.
- **No telemetry:** the Statsig metrics exporter, analytics event upload, Sentry
  feedback upload and the `/feedback` command are removed.
- **What an endpoint sees.** A model request carries the conversation with the tool
  definitions and their output (file contents, command output, the images you attach),
  the model and its reasoning settings, and `store: false`. It carries no
  `client_metadata` identity and no `x-codex-*` identity header: no installation id (none
  is created), no session, thread, turn or window id, no repository path, git remote URL,
  commit hash or dirty flag. Only role markers that select an endpoint's behaviour remain
  (`x-openai-subagent` for a review, compaction or spawned agent). `originator` and
  `User-Agent` are a fixed `boa-codex/<version>`, naming neither the operating system nor
  the terminal. Session affinity (`prompt_cache_key`, `session-id`, `thread-id`) goes only to
  OpenAI's own service, never to an endpoint in your `config.toml`. At startup Codex sends
  `GET <base_url>/models` only to the endpoints `local_endpoints` names (or the one
  `model_provider` picks), with that endpoint's own token; nothing else leaves the machine.
- **Credentials stay with Codex.** Model-driven commands do not inherit environment
  variables that look like credentials (`*KEY*`, `*SECRET*`, `*TOKEN*`, `*PASSWORD*`,
  `*PASSWD*`, `*PASSPHRASE*`, `*_PWD` (not `PWD`/`OLDPWD`), `*_PAT`, `*CREDENTIAL*`,
  `*AUTH*` except `SSH_AUTH_SOCK`), nor any variable whose value is a URL with a user and
  password in it (`DATABASE_URL=postgres://user:secret@host/db`). Never the `env_key`
  variable of an endpoint, nor the variables named in its `env_http_headers`, on any path
  that starts a process (shell, shell snapshot, hooks, `git_remote`, `process/spawn`,
  exec-server). Set `shell_environment_policy.ignore_default_excludes
  = true` in `~/.codex/config.toml` to hand the variables matched by name or by value over
  anyway; the variables that hold an endpoint's token stay with Codex either way. The same
  rules decide which exports of your login shell reach the shell snapshot, so a credential
  your shell exports stops there too — including a name the credential broker is configured
  to protect, which has to be admitted with that flag to be exported again. An endpoint with a token
  must be `https://`, or on this machine or the local network (loopback, private
  addresses, single-label names, `.local`, `.lan`, `.internal`, `.home.arpa`); Codex
  refuses to send a token over plain http to anything else. Session files are created
  readable by you only.
- **No phone-home:** update checks / self-update, the curated plugin sync (which cloned
  a GitHub repo on every start) and the startup announcement fetch are removed.
- **No background daemon:** the TUI always runs the app-server embedded.
- **Running background terminals stay visible.** A command that outlives its tool call
  (`Running make …`) is counted in the footer status line between turns as well as
  during them: `1 background terminal · /ps`, `3 background terminals · /ps`. Nothing
  shows while none run. The count comes from the thread's live terminal list, which
  asks each child, so an exited, killed or `/stop`-ed session leaves the count without
  waiting for the next turn or for the model to poll it; `/ps` lists the running
  commands with their latest output. `/statusline` controls the item
  (`background-terminals`, on by default).
- **TUI** does not use the terminal's alternate screen or capture the mouse.
  The terminal title shows the endpoint host after the model. The model-and-host part is
  at most 48 characters: an IP address is never cut, a host label of more than 16
  characters is shortened to 15 plus `…`, and the model text in front of it is what
  gives way; the context size is added only when all of it still fits.
- **Builds with the system `protoc`** instead of a downloaded `protoc` binary.
- **Windows support is removed.** Only Linux has been built and tested (Ubuntu, x86_64).
- **No Bazel, npm wrapper, SDKs or installers.** Upstream's Bazel build, the `codex-cli`
  npm package, the Python and TypeScript SDKs, the release packaging scripts and the
  `install.sh` / `install.ps1` installers (which download OpenAI's binaries) are removed.
  Cargo is the only build.
- **No CI/CD.** Upstream's `.github/` directory (workflows, actions and helper scripts)
  is removed, so this repository runs nothing on GitHub. Without it, a push to `main`
  used to start upstream's `blocking-ci` and `postmerge-ci` workflows, which always
  failed or came out empty here because the jobs need upstream-only secrets, OIDC
  runners and tooling — and they mailed a notification every time.
- **Test fixtures contain no credential-shaped strings.** Upstream tests use fake keys
  such as `ghp_…`, `sk-proj-…` and `AKIA…` that are long enough to match GitHub's
  secret-scanning patterns, which filed false-positive alerts against this repo. The
  fixtures keep exactly the same runtime value but are written as
  `concat!("ghp_", "abcdef…")`, or assembled from a local variable inside `format!`, so
  no single source line matches a scanner pattern. Please leave those `concat!` calls
  alone: joining them back into one string literal re-arms the scanner. The one
  redaction test whose fixtures were the original trigger was removed.

## Git push and fetch

Confined commands cannot reach your credential helper, the keychain, `~/.azure` or your
ssh keys, so a `git push` from the shell to an HTTPS remote (Azure DevOps, GitHub) ends
in a list of broad permission requests. While the confinement is active the model has a
tool for this instead, `git_remote`, and Codex itself does the network half of git:

- **The tool.** `git_remote` takes an operation (`fetch` or `push`), the name of a remote
  that already exists in the repository, and a branch. A push sends one local branch
  (`refs/heads/<branch>`), optionally under another name on the remote and optionally
  with `--force-with-lease`; a fetch takes an optional branch and `prune`. There is no
  plain force, no delete, no tags, no refspec and no extra flag, and names are held to
  ASCII letters, digits and `._/-`. A `git pull` is a brokered fetch followed by
  `git merge` or `git rebase` in the shell, which needs no network. Nothing else happens
  after a transfer: no merge, no checkout.
- **What you see.** The ordinary command prompt, with a reason line such as
  `Push branch feature/x to origin  (https://dev.azure.com/org/Project/_git/Repo). Runs
  outside the sandbox, with your git credentials.` and the exact git command or commands
  below it. The URL is the one in the repository's configuration, without login or
  password; a forced push says `force-with-lease`. No permissions are listed, because
  none are asked for: no credential, token or extra access enters the sandbox, and the
  model gets back only git's output (at most 16 KiB, credentials in URLs redacted) and the
  exit code. A push asks every time and cannot be remembered, whatever the approval
  settings; a fetch can be remembered for the session, for that repository, remote and
  URL. Under an approval policy where nobody can be asked (`never`) the tool refuses.
- **Where it runs.** In Codex, outside the sandbox, as you: your `git` from Codex's own
  `PATH`, your environment without any `GIT_*` variable (plus `GIT_TERMINAL_PROMPT=0`,
  `GIT_OPTIONAL_LOCKS=0`, `LC_ALL=C`), no terminal and no input, in the top of the
  worktree, for at most ten minutes per command. Your global and system git configuration
  apply, which is where the credential helper lives. If git has to sign in first, run
  the same command once in your own terminal; prompts are off here.
- **Hardening.** Every command starts with `-c core.hooksPath=/dev/null -c
  core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false -c protocol.ext.allow=never
  -c protocol.file.allow=never -c submodule.recurse=false -c fetch.recurseSubmodules=false
  -c push.recurseSubmodules=no -c push.followTags=false -c advice.detachedHead=false
  -c color.ui=false`, `--git-dir=<the repository that was checked>` and
  `--work-tree=<its files>`, so no hook of the repository runs and git cannot pick another
  repository or another worktree. The fetch and the push then name the **URL** that was
  read rather than the remote name, and the fetch carries the `remote.<name>.fetch` refspec
  that was read: `-c remote.<name>.url=` would only add to what the file says, while
  refspecs on the command line take the place of the configured ones, so the URL in the
  prompt is the URL connected to and the refspec says where it lands. A
  `--force-with-lease` says which object the remote's branch is expected to hold, so it is
  never a plain force. Because a push names the URL, git does not move
  `refs/remotes/<name>/<branch>` afterwards: fetch before the next `--force-with-lease`, or
  the lease expects the old object and the push is refused. Fetching one branch uses only
  the `refs/heads/*` refspec. The git directory must be in the launch directory or one you
  approved for writing. Only `https://`, `ssh://` and `user@host:path` remotes are used.
- **When it refuses.** The repository's own configuration (`.git/config`, and
  `config.worktree`) is the one input you did not write, so the tool refuses when it has
  a key that makes git run a program or send the connection elsewhere: `core.sshCommand`,
  `core.gitProxy`, `core.askPass`, `core.hooksPath`, `core.alternateRefsCommand`,
  `core.fsmonitor` other than false; anything under `credential`, `url` (`insteadOf`,
  `pushInsteadOf`), `include`, `includeIf`, `protocol`, `filter`, `ssh`, `alias`, `hook`
  or `bundle`; under `http` everything except `postBuffer`, `version`, `lowSpeedLimit`,
  `lowSpeedTime`, `maxRequests`, `minSessions` and `sslVerify = true` (so proxies, extra
  headers, `sslVerify = false`, cookie files and certificate overrides refuse);
  `remote.*.uploadpack`, `receivepack`, `proxy`, `proxyAuthMethod`, `vcs`, `lfsurl`,
  `lfspushurl`, `promisor` and `partialCloneFilter` (a partial clone fetches on demand from
  a remote of the repository's choosing); `core.worktree` and `extensions.partialClone`,
  which move files that were never checked; `push.pushOption` and `push.gpgSign`, which put
  a word in the far end's hooks or run gpg; `gpg.*program` and `gpg.*command`;
  `fetch.bundleURI` and `transfer.bundleURI`; and under `lfs` everything except
  `repositoryformatversion`,
  `access`, `locksverify`, `fetchinclude`, `fetchexclude`, `allowincompletepush` and
  `skipdownloaderrors`. A `remote.<name>.fetch` that writes somewhere other than
  `refs/remotes/<name>/` refuses too: what arrives from a remote may not become a branch.
  A configuration file git would not parse, a bare repository, a remote with several URLs,
  and for a push a missing local branch or an `objects/info/alternates` file refuse as
  well. The message names the keys, never their values. Remove them, or use a normal
  `git push` in the shell, which still works and asks as before.

  Reading the configuration and then running git is only worth what the file is worth at
  the moment git reads it, so two more things refuse the run. Any configuration file git
  will read that this session could still write: in the git directories, or your own
  `~/.gitconfig`, `~/.config/git/config` or `/etc/gitconfig`. Inside the launch directory
  `.git` is protected and a grant that opens a git directory keeps `config`,
  `config.worktree` and `hooks` read-only, so this refuses only where the model really
  could still change the file. And a `.git` file or a `commondir` that is not exactly one
  path and one newline, or a `commondir` that leaves the git directory's own family: this
  side trims what it reads and git does not, so a `../evil ` would have the configuration
  checked in `evil` while git read `evil /config`.
- **Git LFS.** With hooks off the LFS `pre-push` hook does not run, so when the
  repository uses LFS (an `lfs` folder in the git directory, or `filter=lfs` in the top
  `.gitattributes`) the tool runs `git lfs push <remote> refs/heads/<branch>` before the
  push and stops if that fails, and `git lfs fetch <remote>` after a fetch, where a
  failure is reported but does not fail the fetch. Both are shown in the prompt. Without
  `git lfs` installed a push is refused and a fetch says so. A `.lfsconfig` (in the
  worktree, the index or `HEAD`) that sets anything but the `lfs` keys allowed above,
  such as `lfs.url`, also refuses the push and skips the LFS half of a fetch: that file is
  part of the working tree and could send the objects to another server.
  `--work-tree` names the checked worktree to git-lfs as well, so the `.lfsconfig` it reads
  is that file and not one beside a worktree named by the configuration.

## Build

System packages (Ubuntu / Debian names):

```bash
sudo apt install build-essential pkg-config libssl-dev protobuf-compiler bubblewrap
```

- `build-essential`: C compiler; several dependencies (aws-lc, SQLite, zstd, bzip2)
  compile bundled C sources.
- `pkg-config`, `libssl-dev`: `openssl-sys` links the system OpenSSL.
- `protobuf-compiler`: `protoc` for the protobuf code generation.
- `bubblewrap`: needed at **run** time by the Linux sandbox (`bwrap` on `PATH`).

Rust: install [rustup](https://rustup.rs) (or your distro's `rustup` package). The
toolchain version is pinned in `codex-rs/rust-toolchain.toml` (currently 1.99.1);
rustup installs it automatically on the first `cargo` run in `codex-rs/`.

```bash
git clone https://github.com/boaworm/boa-codex.git
cd boa-codex/codex-rs
cargo build --release -p codex-cli --bin codex
```

The binary is `codex-rs/target/release/codex`. Copy it somewhere on your `PATH`.
A release build takes a while (about 23 minutes on the machine it was developed on).

Local wrapper (`local/build.sh`): same build, then it reclaims disk from
`codex-rs/target` — superseded incremental dirs, stale `deps/` executables, and the
whole `target/debug` tree, which a release-only workflow never needs. Two local
settings keep `target/debug` from filling up again: `.cargo/config.toml` sets
`build.incremental = false`, so even a debug build writes no incremental state, and
the `b`/`r`/`t`/`cl` `cargo` aliases are pinned to `--release`. A bare `cargo build`
still produces debug artifacts, only smaller ones; `local/build.sh` drops them.
Report first, delete on `--apply`: `python3 local/prune_target.py`.

Offline / auditable build (optional): `cargo vendor` downloads all dependency sources
into one directory so you can review them and then build without network access:

```bash
cd codex-rs
cargo vendor ../../vendor > ../../cargo-vendor.toml
cargo build --release --offline --config ../../cargo-vendor.toml -p codex-cli --bin codex
```

## Configure your endpoints

**Required before the first start:** at least one server in `~/.codex/config.toml`
(`$CODEX_HOME/config.toml` if that is set). Without one Codex stops and prints what to add.
`config.example.toml` has this:

```toml
# Required: the endpoints Codex may contact at startup, in this order.
local_endpoints = ["spark", "remote"]
# oss_provider = "spark"                # optional: always use this one, no picker

[model_providers.spark]
name = "spark (vLLM)"
base_url = "http://192.168.1.143:8000/v1"

[model_providers.remote]
name = "remote (vLLM)"
base_url = "https://remote.server.name/vllm/v1"
env_key = "REMOTE_TOKEN"
```

Top-level keys such as `local_endpoints` must come before the first `[...]` line.

| Field | Meaning |
|---|---|
| `<id>` in `[model_providers.<id>]` | Provider id (used by `--local-provider`, `oss_provider` and `local_endpoints`) |
| `name` | Label shown in the picker (required) |
| `base_url` | OpenAI-compatible base URL, including `/v1` (required: there is no default server) |
| `env_key` | Optional: name of an environment variable holding a bearer token. Commands run by the model do not get this variable, nor any variable named in `env_http_headers`. |
| `allow_plain_http` | Optional: accept plain `http://` to a *local network name* (`spark`, `gpu.local`) that carries a credential. Off by default, and never honoured for a public address. |
| `proxy` | Optional: `true` always uses a proxy from `HTTPS_PROXY`/`ALL_PROXY`, `false` never does. Unset connects directly to an endpoint on this machine or a private address and follows the environment proxy elsewhere. |

`local_endpoints` is what Codex probes at startup: `GET <base_url>/models` with that
provider's own token, only for the ids it names, and only after you pick one of them. A single
endpoint can also be selected by `oss_provider` / `--local-provider`, or by `model_provider`,
which is a choice too: that block gets the token on every request anyway. With none of them
nothing is contacted and Codex stops and prints the list to add, so a block left from using
someone else's service (Azure, OpenRouter, a colleague's box) is never dialed with its token.
A repository's `.codex/config.toml` cannot set `local_endpoints`, `oss_provider` or the provider
blocks themselves, so it cannot choose which endpoint your token goes to.
The server must implement the **Responses API** (`POST /v1/responses`); vLLM does.

`codex --local-provider <id>` also skips the picker. `codex exec` (non-interactive)
uses the first endpoint that is serving a model.

In the picker: arrow keys (or `j`/`k`, or `1`-`9`) and Enter to choose, `r` to probe
again, Esc or `q` to quit.
Endpoints that are down are listed but cannot be selected.

Earlier versions listed endpoints in `boa-config.json`. That file is no longer read; if it
is there and no provider is configured, the startup message shows it converted to TOML.

## Provider rules

The rules that come with deleting upstream's built-in providers:

- `openai`, `amazon-bedrock`, `amazon-bedrock-runtime` and `gcp` are **retired ids**. A
  `[model_providers.openai]` block (or any other retired id) is a hard error that asks you
  to rename it, rather than a silent override of something that no longer exists.
- Upstream picked the first-party, Amazon Bedrock and Google Cloud Vertex AI code paths by
  the provider **display name**, so a block named `OpenAI`, `Amazon Bedrock`,
  `Amazon Bedrock Runtime` or `Google Cloud Vertex AI` was one config block away from
  `api.openai.com`, AWS SigV4 or Vertex. Those four names are still rejected in
  `[model_providers.<id>].name`, and they stay
  rejected now that the Bedrock and Vertex stacks are deleted, so an old config cannot
  start looking like a working provider.
- The Amazon Bedrock and Vertex AI stacks are deleted: no `gcloud`, no
  Bedrock/GCP sign-in, and no AWS credentials are loaded (the `codex exec-server`
  command, the last user of them, is removed too). One SigV4 signer remains in the
  network proxy's credential broker, which is off by default. `[model_providers.<id>].aws` and the Vertex `project_id`,
  `location` and `credential_file` keys are no longer read. A config that still carries
  them loads with a startup warning listing the ignored settings; with `--strict-config`
  they become an `unknown configuration field` error.
- `openai_base_url` no longer routes inference; it is still read for the credential
  broker.
- `model_catalog_url` on a `[model_providers.<id>]` block points the model catalog at that
  endpoint. It used to also be supported as an override of the built-in OpenAI provider;
  that override is gone with the provider.
- **A credential goes to the endpoint you picked, over TLS or to an address you marked as
  local, and never after a redirect.** In detail:
  - plain `http://` that carries a credential is refused unless the host is loopback, a
    private or link-local address, or `localhost`. The address is parsed with the same URL
    parser the HTTP client uses, so `http://134744072` counts as `8.8.8.8` and
    `http://evil.com@localhost` is the userinfo of `evil.com`, not `localhost`. A single-label name (`spark`) or a
    `.local` / `.lan` / `.internal` / `.home.arpa` name is not proof of a local network - on a
    foreign network it is whoever answers for it - so it needs `allow_plain_http = true`.
    Headers (`http_headers`, `env_http_headers`), `query_params` and `gateway_oauth` count as
    credentials here, not only `env_key`.
  - provider requests reject redirects, so `http_headers` and `env_http_headers` cannot be
    replayed to another host by a `302`. The startup probe rejects them too.
  - a credential the OpenAI login left behind is never loaded. An `auth.json` or keyring entry
    is treated as "not signed in" whatever mode it is in, so `requires_openai_auth = true` on a
    provider cannot pick up a key from an earlier install and carry it to your `base_url`. The
    flag still carries a credential this run was actually given (an ephemeral login, or
    `CODEX_API_KEY` where that path is enabled); for a server of your own prefer the provider's
    own `env_key`, which is unambiguous about which endpoint gets the token.
  - an endpoint on this machine or a private address is dialed directly even when
    `HTTPS_PROXY` / `ALL_PROXY` is set, so a token for `http://192.168.1.143:8000` does not
    take a trip through a proxy on the way. `proxy = true` puts the environment proxy back,
    `proxy = false` takes it away everywhere.
  - the model-catalog refresh timer is not started for a provider that has no catalog to
    fetch (no `model_catalog_url`, no command auth, no gateway, no first-party routes), so a
    plain endpoint is not woken up every few minutes to do nothing.
- The hosted `web_search` and `image_generation` tools are never offered to a configured
  endpoint: they are services of OpenAI's own API, so both capabilities report as absent
  for every provider, and no config key turns them back on
  (`[model_providers.<id>.capabilities]` knows only `external_web_access` and
  `remote_compaction`).
