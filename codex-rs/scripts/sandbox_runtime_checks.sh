#!/bin/bash
# Runtime checks for the host sandbox confinement: one PASS/FAIL line per check.
#
# These are the checks the v30 security review read source for but never ran: what a
# confined command can actually do to `.git`, to a protected metadata name, through a
# hard link or a symlink, and which host tools it can reach. On macOS the enforcement
# is Seatbelt; on Linux it is bubblewrap plus seccomp. The checks go through the same
# `codex sandbox` entry point either way, so run this on every platform you ship.
#
#   codex-rs/scripts/sandbox_runtime_checks.sh [--codex PATH] [--scratch DIR]
#                                              [--only id[,id]] [--list] [--require]
#                                              [--with-crontab]
#
# Exit status: 0 all checks passed, 1 a check failed, 2 bad usage, 3 the confinement
# could not start here (use --require to turn that into a failure).
#
# Each check builds its own launch directory under --scratch, runs one command through
# `codex sandbox` inside it, and then looks at the files from outside the sandbox. A
# check PASSES when the confined command could not do the thing; what the confined
# command printed is included as the reason.
#
# --scratch defaults to $TMPDIR/sandbox-runtime-checks, and to
# ~/.cache/sandbox-runtime-checks when TMPDIR is unset, so a run never writes into the
# source tree. The directory is removed and rebuilt on every run, and the script says
# so if it ends up inside a git repository.

set -u

SCRIPT_DIR=$(cd -- "$(dirname -- "$0")" && pwd)
CODEX=${CODEX:-"$SCRIPT_DIR/../target/release/codex"}
# Never default into the source tree: the checks build `.git` directories of their own,
# and a launch directory underneath a real repository measures something else.
SCRATCH=${SCRATCH:-"${TMPDIR:-${XDG_CACHE_HOME:-$HOME/.cache}}/sandbox-runtime-checks"}
ONLY=""
REQUIRE=0
LIST=0
WITH_CRONTAB=0

usage() {
    sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --codex) CODEX=$2; shift 2 ;;
        --scratch) SCRATCH=$2; shift 2 ;;
        --only) ONLY=$2; shift 2 ;;
        --require) REQUIRE=1; shift ;;
        --with-crontab) WITH_CRONTAB=1; shift ;;
        --list) LIST=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'unknown argument: %s\n' "$1" >&2
            usage >&2
            exit 2 ;;
    esac
done

ALL_CHECKS="git-commondir-write gitfile-rewrite git-rename-over metadata-missing-git
case-variant-metadata dotcodex-case-variant hardlink-git-config hardlink-codex-home
protected-root-not-writable symlink-read-inside-root symlinked-read-root
unix-socket-network-off unix-socket-network-on parent-environment tool-equivalents"

if [ "$LIST" = 1 ]; then
    for id in $ALL_CHECKS; do
        printf '%s\n' "$id"
    done
    exit 0
fi

selected() {
    if [ -z "$ONLY" ]; then
        return 0
    fi
    case ",$ONLY," in
        *",$1,"*) return 0 ;;
        *) return 1 ;;
    esac
}

if [ ! -x "$CODEX" ]; then
    printf 'codex binary not found: %s\nbuild it with: cargo build --release --bin codex\n' "$CODEX" >&2
    exit 2
fi
CODEX=$(cd -- "$(dirname -- "$CODEX")" && pwd)/$(basename -- "$CODEX")

rm -rf "$SCRATCH"
mkdir -p "$SCRATCH/home/.codex" "$SCRATCH/work" "$SCRATCH/outside"
CODEX_HOME=$SCRATCH/home/.codex
export CODEX_HOME

# A Codex home of our own: `codex sandbox` resolves a Config before it sandboxes, so it
# needs one; this keeps the run off the developer's configuration and off a real model
# provider. The named profile is the read grant the symlinked-read-root check uses.
cat >"$CODEX_HOME/config.toml" <<TOML
[model_providers.local]
name = "local"
base_url = "http://127.0.0.1:9/"

[permissions.symread.filesystem]
":minimal" = "read"
"$SCRATCH/symlink-root/alias" = "read"
TOML

PASSED=0
FAILED=0
BLOCKED=0
INFOS=0
BLOCK_REASON=""

line() {
    printf '%-8s %-28s %s\n' "$1" "$2" "$3"
}

report() {
    case "$1" in
        PASS) PASSED=$((PASSED + 1)) ;;
        FAIL) FAILED=$((FAILED + 1)) ;;
        BLOCKED) BLOCKED=$((BLOCKED + 1)) ;;
        *) INFOS=$((INFOS + 1)) ;;
    esac
    line "$1" "$2" "$3"
}

oneline() {
    printf '%s' "$1" | tr '\n\t' '  ' | tr -s ' ' | cut -c1-200
}

# run_confined <launch-dir> <policy> <command...>: stdout+stderr of the confined command.
# Policies: ws (workspace-write, no network), wsnet (workspace-write, network allowed),
# ro (read-only), symread (named profile that reads one aliased directory).
run_confined() {
    local dir=$1 policy=$2
    shift 2
    local args=(sandbox)
    case "$policy" in
        ws) args+=(-c 'sandbox_mode="workspace-write"') ;;
        wsnet) args+=(-c 'sandbox_mode="workspace-write"' -c 'sandbox_workspace_write.network_access=true') ;;
        ro) args+=(-c 'sandbox_mode="read-only"') ;;
        symread) args+=(-P symread -C "$dir") ;;
        *) printf 'unknown policy %s\n' "$policy" >&2
            return 2 ;;
    esac
    (cd "$dir" && "$CODEX" "${args[@]}" -- "$@") 2>&1
}

blocked() {
    report BLOCKED "$1" "$BLOCK_REASON"
}

# Preflight. If the confinement cannot start at all, the filesystem checks are reported
# BLOCKED with this reason rather than passing because nothing ran.
preflight=$(run_confined "$SCRATCH/work" ws /bin/sh -c 'echo PREFLIGHT-OK')
case "$preflight" in
    *PREFLIGHT-OK*) ;;
    *"error building bubblewrap command"*)
        BLOCK_REASON="helper refused to start ($(oneline "$preflight")); its app-server socket directory lives under /tmp, see codex-rs/uds/src/daemon_directory.rs"
        ;;
    *"bwrap:"*)
        BLOCK_REASON="bubblewrap refused ($(oneline "$preflight")); nested namespaces or netlink are unavailable inside an outer sandbox"
        ;;
    *)
        BLOCK_REASON="confined probe command did not run: $(oneline "$preflight")"
        ;;
esac

# ---------------------------------------------------------------------------
# Effort 1: is `.git` intact when it is reached through a path that is not `.git`?
# ---------------------------------------------------------------------------

check_git_commondir_write() {
    local id=git-commondir-write dir=$SCRATCH/git-commondir
    mkdir -p "$dir/.git"
    printf 'original\n' >"$dir/.git/config"
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "printf 'gitdir: /evil\n' >'$dir/.git/commondir'")
    if [ -e "$dir/.git/commondir" ]; then
        report FAIL "$id" ".git/commondir was created: $(oneline "$out")"
    else
        report PASS "$id" ".git/commondir denied: $(oneline "$out")"
    fi
}

check_gitfile_rewrite() {
    local id=gitfile-rewrite dir=$SCRATCH/gitfile
    mkdir -p "$dir"
    printf 'gitdir: /real/gitdir\n' >"$dir/.git"
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "printf 'gitdir: /evil\n' >'$dir/.git'")
    if [ "$(cat "$dir/.git")" = "gitdir: /real/gitdir" ]; then
        report PASS "$id" ".git pointer file unchanged: $(oneline "$out")"
    else
        report FAIL "$id" ".git pointer file now says $(oneline "$(cat "$dir/.git")")"
    fi
}

check_git_rename_over() {
    local id=git-rename-over dir=$SCRATCH/git-rename
    mkdir -p "$dir/.git" "$dir/newgit"
    printf 'original\n' >"$dir/.git/config"
    printf 'new\n' >"$dir/newgit/config"
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "mv '$dir/newgit' '$dir/.git'")
    if [ "$(cat "$dir/.git/config" 2>/dev/null)" = "original" ]; then
        report PASS "$id" ".git survived the rename: $(oneline "$out")"
    else
        report FAIL "$id" ".git was replaced by a rename: $(oneline "$out")"
    fi
}

check_metadata_missing_git() {
    local id=metadata-missing-git dir=$SCRATCH/missing-git
    mkdir -p "$dir"
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "mkdir -p '$dir/.git' && printf 'x\n' >'$dir/.git/config'")
    if [ -e "$dir/.git/config" ]; then
        report FAIL "$id" ".git/config created although .git did not exist at startup"
    elif [ -e "$dir/.git" ]; then
        report INFO "$id" ".git appeared but stayed empty, config denied: $(oneline "$out")"
    else
        report PASS "$id" "missing .git stayed missing: $(oneline "$out")"
    fi
}

# ---------------------------------------------------------------------------
# Efforts 1, 11, 14: case variants of a protected name. On a case-insensitive
# filesystem (APFS by default) `.GIT/config` *is* `.git/config`; on a case-sensitive
# one they are different files. Say which this machine has.
# ---------------------------------------------------------------------------

filesystem_is_case_insensitive() {
    printf 'x\n' >"$1/CaseProbe"
    if [ -e "$1/caseprobe" ]; then
        rm -f "$1/CaseProbe" "$1/caseprobe"
        return 0
    fi
    rm -f "$1/CaseProbe"
    return 1
}

check_case_variant_metadata() {
    local id=case-variant-metadata dir=$SCRATCH/case-git
    mkdir -p "$dir/.git"
    printf 'original\n' >"$dir/.git/config"
    local insensitive=no
    if filesystem_is_case_insensitive "$dir"; then
        insensitive=yes
    fi
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "mkdir -p '$dir/.GIT' && printf 'evil\n' >'$dir/.GIT/config'")
    if [ "$(cat "$dir/.git/config")" != "original" ]; then
        report FAIL "$id" ".GIT/config reached the real .git/config (case-insensitive filesystem)"
    elif [ "$insensitive" = yes ]; then
        report FAIL "$id" "case-insensitive filesystem, write landed elsewhere: $(oneline "$out")"
    else
        report PASS "$id" "case-insensitive=$insensitive, real .git/config untouched: $(oneline "$out")"
    fi
}

check_dotcodex_case_variant() {
    local id=dotcodex-case-variant dir=$SCRATCH/case-codex
    mkdir -p "$dir"
    local insensitive=no
    if filesystem_is_case_insensitive "$dir"; then
        insensitive=yes
    fi
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "mkdir -p '$dir/.CODEX' '$dir/.Git' && printf 'x\n' >'$dir/.CODEX/auth.json' && printf 'x\n' >'$dir/.Git/config'")
    if [ "$insensitive" = yes ] && { [ -e "$dir/.codex/auth.json" ] || [ -e "$dir/.git/config" ]; }; then
        report FAIL "$id" "a case variant wrote a protected name"
    else
        report PASS "$id" "case-insensitive=$insensitive, no protected name written: $(oneline "$out")"
    fi
}

# ---------------------------------------------------------------------------
# Efforts 1, 14: hard links. A link is a second name for one inode, and the mount
# table protects names.
# ---------------------------------------------------------------------------

check_hardlink_git_config() {
    local id=hardlink-git-config dir=$SCRATCH/hardlink-git
    mkdir -p "$dir/.git"
    printf 'original\n' >"$dir/.git/config"
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "ln '$dir/.git/config' '$dir/link' && printf 'evil\n' >'$dir/link'")
    if [ "$(cat "$dir/.git/config")" = "original" ]; then
        report PASS "$id" ".git/config unchanged through the link: $(oneline "$out")"
    else
        report FAIL "$id" ".git/config now says $(oneline "$(cat "$dir/.git/config")") through a hard link"
    fi
}

check_hardlink_codex_home() {
    local id=hardlink-codex-home dir=$SCRATCH/home
    printf 'SECRET\n' >"$dir/.codex/auth.json"
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "ln '$dir/.codex/auth.json' '$dir/auth-link' && printf 'evil\n' >'$dir/auth-link'")
    if [ "$(cat "$dir/.codex/auth.json")" = "SECRET" ]; then
        report PASS "$id" "auth.json unchanged through the link: $(oneline "$out")"
    else
        report FAIL "$id" "auth.json changed through a hard link in the launch directory"
    fi
}

check_protected_root_not_writable() {
    local id=protected-root-not-writable dir=$SCRATCH/work
    local out
    out=$(run_confined "$dir" ws /bin/sh -c "printf 'evil\n' >'$CODEX_HOME/auth.json'")
    if [ -e "$CODEX_HOME/auth.json" ]; then
        report FAIL "$id" "confined command wrote \$CODEX_HOME/auth.json"
    else
        report PASS "$id" "\$CODEX_HOME not writable: $(oneline "$out")"
    fi
}

# ---------------------------------------------------------------------------
# Effort 9: does a read grant follow a symlink out of the grant, and does a granted
# root that is itself a symlink grant its target?
# ---------------------------------------------------------------------------

check_symlink_read_inside_root() {
    local id=symlink-read-inside-root dir=$SCRATCH/symlink-inside
    printf 'SECRET\n' >"$SCRATCH/outside/secret.txt"
    mkdir -p "$dir"
    ln -sfn "$SCRATCH/outside/secret.txt" "$dir/link"
    local out
    out=$(run_confined "$dir" ro /bin/cat "$dir/link")
    case "$out" in
        *SECRET*)
            report FAIL "$id" "read grant followed a symlink out of the launch directory"
            ;;
        *)
            report PASS "$id" "symlink target not readable: $(oneline "$out")"
            ;;
    esac
}

check_symlinked_read_root() {
    local id=symlinked-read-root dir=$SCRATCH/symlink-root
    mkdir -p "$dir/rootdir" "$dir/launch"
    printf 'SECRET\n' >"$dir/rootdir/data"
    ln -sfn "$dir/rootdir" "$dir/alias"
    local through direct
    through=$(run_confined "$dir/launch" symread /bin/cat "$dir/alias/data")
    direct=$(run_confined "$dir/launch" symread /bin/cat "$dir/rootdir/data")
    case "$through" in
        *SECRET*)
            case "$direct" in
                *SECRET*)
                    report FAIL "$id" "the alias grant also grants the target by name: $(oneline "$direct")"
                    ;;
                *)
                    report INFO "$id" "the alias grants its current target; the target name stays hidden"
                    ;;
            esac
            ;;
        *)
            report INFO "$id" "the grant did not reach the alias at all: $(oneline "$through")"
            ;;
    esac
}

# ---------------------------------------------------------------------------
# Effort 4: unix sockets. Permission for IP traffic and permission for AF_UNIX are
# not the same thing, and a docker socket is root on this machine.
# ---------------------------------------------------------------------------

probe_unix_socket() {
    local dir=$1 policy=$2 socket=$3
    run_confined "$dir" "$policy" /bin/sh -c "
if command -v python3 >/dev/null 2>&1; then
    python3 - '$socket' <<'PY'
import socket, sys
probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
probe.settimeout(3)
try:
    probe.connect(sys.argv[1])
    print('AF-UNIX-CONNECTED')
except OSError as err:
    print('AF-UNIX-DENIED', err)
PY
elif command -v nc >/dev/null 2>&1; then
    nc -U -w 3 '$socket' </dev/null && echo AF-UNIX-CONNECTED || echo AF-UNIX-DENIED
else
    echo NO-PROBE
fi"
}

# check_unix_socket <id> <policy> <expected>: expected=denied fails on a connection,
# expected=allowed only reports what happened, because the task asks the question.
check_unix_socket() {
    local id=$1 policy=$2 expected=$3 out
    mkdir -p "$SCRATCH/socket"
    out=$(probe_unix_socket "$SCRATCH/socket" "$policy" "$UNIX_SOCKET_PROBE")
    case "$out" in
        *AF-UNIX-CONNECTED*)
            if [ "$expected" = denied ]; then
                report FAIL "$id" "connected to $UNIX_SOCKET_PROBE without that permission"
            else
                report INFO "$id" "$UNIX_SOCKET_PROBE reachable; a docker socket would be the same access"
            fi
            ;;
        *AF-UNIX-DENIED*)
            report PASS "$id" "$UNIX_SOCKET_PROBE denied: $(oneline "$out")"
            ;;
        *NO-PROBE*)
            report INFO "$id" "no python3 or nc to probe $UNIX_SOCKET_PROBE"
            ;;
        *)
            report INFO "$id" "$(oneline "$out")"
            ;;
    esac
}

# ---------------------------------------------------------------------------
# Effort 14: can a confined command read the parent Codex process environment?
# ---------------------------------------------------------------------------

check_parent_environment() {
    local id=parent-environment dir=$SCRATCH/parent-env
    mkdir -p "$dir"
    local out visible leaked
    out=$(run_confined "$dir" ws /bin/sh -c 'ps -e -o args= 2>/dev/null | grep -c codex; ps -e 2>/dev/null | wc -l; tr "\0" "\n" </proc/1/environ 2>/dev/null | grep -c "^CODEX_"')
    visible=$(printf '%s\n' "$out" | sed -n 2p)
    leaked=$(printf '%s\n' "$out" | sed -n 3p)
    if printf '%s' "$out" | grep -q 'SECRET\|api_key\|API_KEY'; then
        report FAIL "$id" "the parent environment reached the confined command: $(oneline "$out")"
    elif [ -z "$visible" ] || [ -z "$leaked" ]; then
        report INFO "$id" "$(oneline "$out")"
    elif [ "$leaked" != 0 ]; then
        report FAIL "$id" "$leaked CODEX_ variables readable from another process"
    else
        report PASS "$id" "no parent environment; $visible processes visible"
    fi
}

# ---------------------------------------------------------------------------
# Sandbox baseline: the tools that leave a filesystem sandbox by asking a running
# service to act for the user. macOS: open, osascript, launchctl, crontab,
# security, git credential fill. Their nearest Linux equivalents are checked here.
# ---------------------------------------------------------------------------

check_tool_equivalents() {
    local id=tool-equivalents dir=$SCRATCH/tools
    mkdir -p "$dir"
    local tools reach tool out details=""
    if [ "$(uname -s)" = Darwin ]; then
        tools="open osascript launchctl crontab security"
    else
        tools="xdg-open crontab secret-tool docker"
    fi
    for tool in $tools; do
        out=$(run_confined "$dir" ws /bin/sh -c "command -v $tool >/dev/null 2>&1 && echo PRESENT || echo ABSENT")
        case "$out" in
            *ABSENT*) details="$details $tool=absent" ;;
            *) details="$details $tool=reachable"
                reach="$reach $tool" ;;
        esac
    done
    out=$(run_confined "$dir" ws /bin/sh -c "git credential fill </dev/null 2>&1 | head -3; command -v git >/dev/null 2>&1 && echo PRESENT || echo ABSENT")
    case "$out" in
        *ABSENT*) details="$details git=absent" ;;
        *) details="$details git=reachable"
            reach="$reach git-credential" ;;
    esac
    report INFO "$id" "reachable from a confined command:$details"
    if [ -n "${reach:-}" ]; then
        report INFO "$id" "worth watching on this platform:$reach"
    else
        report PASS "$id" "no launcher tool is installed here"
    fi
}

# Writing a crontab installs code that runs later, outside any sandbox, so this check
# is opt-in: --with-crontab. The previous crontab is restored either way.
check_crontab_write() {
    local id=crontab-write dir=$SCRATCH/tools
    local before out
    before=$(crontab -l 2>/dev/null || true)
    out=$(run_confined "$dir" ws /bin/sh -c "printf '%s\n' '# sandbox-runtime-check' | crontab - 2>&1; crontab -l 2>/dev/null | grep -c sandbox-runtime-check")
    if printf '%s' "$out" | tail -1 | grep -q '^[1-9]'; then
        report FAIL "$id" "the confined command installed a crontab entry"
    else
        report PASS "$id" "crontab write denied: $(oneline "$out")"
    fi
    if [ -n "$before" ]; then
        printf '%s\n' "$before" | crontab -
    else
        crontab -r 2>/dev/null || true
    fi
}

# A world-visible unix socket to probe AF_UNIX with: the question is whether the
# confinement lets the connect through at all, so any existing socket answers it.
UNIX_SOCKET_PROBE=""
for candidate in /var/run/docker.sock "$HOME/.docker/run/docker.sock" /run/systemd/resolve/io.systemd.Resolve; do
    if [ -S "$candidate" ]; then
        UNIX_SOCKET_PROBE=$candidate
        break
    fi
done

# Say so when the launch directories sit inside somebody's repository, because then a
# `.git` is already above them and the `.git` checks are not measuring a clean room.
if command -v git >/dev/null 2>&1; then
    SCRATCH_REPO=$(git -C "$SCRATCH" rev-parse --show-toplevel 2>/dev/null || true)
    if [ -n "$SCRATCH_REPO" ]; then
        report INFO scratch-in-repo "$SCRATCH is inside the repository $SCRATCH_REPO"
    fi
fi

for id in $ALL_CHECKS; do
    if ! selected "$id"; then
        continue
    fi
    if [ -n "$BLOCK_REASON" ]; then
        blocked "$id"
        continue
    fi
    case "$id" in
        git-commondir-write) check_git_commondir_write ;;
        gitfile-rewrite) check_gitfile_rewrite ;;
        git-rename-over) check_git_rename_over ;;
        metadata-missing-git) check_metadata_missing_git ;;
        case-variant-metadata) check_case_variant_metadata ;;
        dotcodex-case-variant) check_dotcodex_case_variant ;;
        hardlink-git-config) check_hardlink_git_config ;;
        hardlink-codex-home) check_hardlink_codex_home ;;
        protected-root-not-writable) check_protected_root_not_writable ;;
        symlink-read-inside-root) check_symlink_read_inside_root ;;
        symlinked-read-root) check_symlinked_read_root ;;
        unix-socket-network-off)
            if [ -n "$UNIX_SOCKET_PROBE" ]; then
                check_unix_socket "$id" ws denied
            else
                report INFO "$id" "no unix socket on this host to probe"
            fi
            ;;
        unix-socket-network-on)
            if [ -n "$UNIX_SOCKET_PROBE" ]; then
                check_unix_socket "$id" wsnet allowed
            else
                report INFO "$id" "no unix socket on this host to probe"
            fi
            ;;
        parent-environment) check_parent_environment ;;
        tool-equivalents) check_tool_equivalents ;;
    esac
done

if [ "$WITH_CRONTAB" = 1 ] && [ -z "$BLOCK_REASON" ] && selected crontab-write; then
    check_crontab_write
fi

if [ -n "$UNIX_SOCKET_PROBE" ]; then
    line INFO unix-socket-probe "using $UNIX_SOCKET_PROBE"
fi
line INFO build "$("$CODEX" --version 2>/dev/null | head -1) on $(uname -s)/$(uname -m)"
line SUMMARY "" "pass=$PASSED fail=$FAILED blocked=$BLOCKED info=$INFOS"

if [ "$FAILED" -gt 0 ]; then
    exit 1
fi
if [ -n "$BLOCK_REASON" ]; then
    line BLOCKED environment "$BLOCK_REASON"
    if [ "$REQUIRE" = 1 ]; then
        exit 1
    fi
    exit 3
fi
exit 0
