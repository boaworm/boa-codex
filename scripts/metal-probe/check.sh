#!/usr/bin/env bash
# check.sh — is the Metal policy in codex-rs/sandboxing/src/seatbelt_gpu.rs right?
#
# Written and reviewed on Linux, where no Mac can be run: the rules are INFERRED, and this
# script is how they get checked on real hardware. Run it on a Mac from the directory you want
# the build to appear in:
#
#     cd ~/scratch && bash /path/to/repo/scripts/metal-probe/check.sh
#
# It builds probe.m in a fresh folder under the current directory (never /tmp), then runs it
# three ways and prints a summary:
#
#   1. plain                          expected: PASS
#   2. codex sandbox                  expected: FAIL  (the base policy allows one IOKit class)
#   3. codex sandbox --sandbox-gpu metal
#                                     expected: PASS  — this is the run nobody has done yet
#
# No sudo, nothing installed, nothing written outside the build folder. KEEP=1 keeps the folder.
# The denial-capture commands are printed at the end; please send what they show.

set -u

CODEX="${CODEX:-codex}"
HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
BUILD_DIR=""

say() { printf '%s\n' "$*"; }

cleanup() {
    if [ -n "$BUILD_DIR" ] && [ -d "$BUILD_DIR" ]; then
        if [ "${KEEP:-0}" = "1" ]; then
            say "kept the build folder: $BUILD_DIR (probe is $BUILD_DIR/probe)"
        else
            rm -rf -- "$BUILD_DIR"
        fi
    fi
}
trap cleanup EXIT

if [ "$(uname -s)" != "Darwin" ]; then
    say "This check needs macOS: it runs sandbox-exec and Metal. (You are on $(uname -s).)"
    exit 2
fi

if [ ! -f "$HERE/probe.m" ]; then
    say "No probe.m next to this script (looked in $HERE)."
    exit 2
fi

if ! command -v clang >/dev/null 2>&1; then
    say "No clang on PATH. The Xcode command line tools provide it; this script installs nothing."
    exit 2
fi

# --- build folder, under the current directory: never /tmp, which the sandbox may not allow
BUILD_DIR=$(mktemp -d "./metal-probe-build.XXXXXX" 2>/dev/null) || BUILD_DIR=""
if [ -z "$BUILD_DIR" ]; then
    BUILD_DIR="./metal-probe-build.$$"
    mkdir -p "$BUILD_DIR" 2>/dev/null
fi
if [ ! -d "$BUILD_DIR" ]; then
    say "Could not create a build folder in $(pwd)."
    exit 2
fi
BUILD_DIR=$(cd -- "$BUILD_DIR" && pwd)
PROBE="$BUILD_DIR/probe"

say "building $HERE/probe.m -> $PROBE"
if ! clang -fobjc-arc -framework Metal -framework Foundation -o "$PROBE" "$HERE/probe.m"; then
    say "The probe did not build. It needs the Metal and Foundation SDK headers."
    exit 2
fi

if ! command -v "$CODEX" >/dev/null 2>&1; then
    say "No '$CODEX' on PATH. Point me at a build with CODEX=/path/to/codex and run again."
    exit 2
fi

# `codex sandbox macos -- ...` on some builds, `codex sandbox -- ...` on others: the host
# sandbox of the machine decides, so try the named form first and fall back to the plain one.
SANDBOX=("sandbox")
if "$CODEX" sandbox macos -- /usr/bin/true >/dev/null 2>&1; then
    SANDBOX=("sandbox" "macos")
fi
say "running the sandboxed cases with: $CODEX ${SANDBOX[*]} [--sandbox-gpu metal] -- $PROBE"
say ""

# --- 1. plain, no sandbox -------------------------------------------------------------------
say "--- 1. plain: $PROBE"
"$PROBE"
PLAIN_EXIT=$?
say ""

if [ "$PLAIN_EXIT" -ne 0 ]; then
    say "The probe does not work outside the sandbox either (exit $PLAIN_EXIT), so the sandbox is"
    say "not what is in the way: this Mac has no working default Metal device, or the probe"
    say "does not build the way it should. Nothing to conclude about the GPU policy here."
    exit 2
fi

# --- 2. sandboxed, no GPU access ------------------------------------------------------------
say "--- 2. under the sandbox, no GPU: $CODEX ${SANDBOX[*]} -- $PROBE"
"$CODEX" "${SANDBOX[@]}" -- "$PROBE"
NO_GPU_EXIT=$?
say ""

# --- 3. sandboxed with the GPU grant ---------------------------------------------------------
# The flag comes from the `sandbox_gpu` work (task 09). If this build predates it, say so
# rather than reporting a Metal failure.
GPU_FLAG=1
GPU_EXIT=0
if ! "$CODEX" "${SANDBOX[@]}" --sandbox-gpu metal -- /usr/bin/true >/dev/null 2>&1; then
    say "--- 3. skipped: $CODEX ${SANDBOX[*]} --sandbox-gpu metal is not accepted by this build."
    say "     The --sandbox-gpu flag and the seatbelt.rs wiring come from the sandbox_gpu work;"
    say "     check this build has them (try: $CODEX ${SANDBOX[*]} --help | grep sandbox-gpu)."
    GPU_FLAG=0
else
    say "--- 3. under the sandbox with the GPU grant: $CODEX ${SANDBOX[*]} --sandbox-gpu metal -- $PROBE"
    "$CODEX" "${SANDBOX[@]}" --sandbox-gpu metal -- "$PROBE"
    GPU_EXIT=$?
fi
say ""

# --- summary ---------------------------------------------------------------------------------
say "============================= summary ============================="
printf '  %-34s %s\n' "1. plain"                    "exit $PLAIN_EXIT   (expected 0, PASS)"
printf '  %-34s %s\n' "2. sandbox, no GPU"          "exit $NO_GPU_EXIT   (expected a failure)"
if [ "$GPU_FLAG" = "1" ]; then
    printf '  %-34s %s\n' "3. sandbox, --sandbox-gpu metal" "exit $GPU_EXIT   (expected 0, PASS)"
else
    printf '  %-34s %s\n' "3. sandbox, --sandbox-gpu metal" "not accepted by this build"
fi
say "==================================================================="
say ""

if [ "$NO_GPU_EXIT" -eq 0 ]; then
    say "Surprise: case 2 passed without any GPU grant. Either this build does not apply the"
    say "Seatbelt policy to that command at all, or the base policy is wider than"
    say "codex-rs/sandboxing/src/seatbelt_base_policy.sbpl reads. Worth reporting either way."
fi

if [ "$GPU_FLAG" = "1" ] && [ "$GPU_EXIT" -eq 0 ]; then
    say "PASS: the rules in seatbelt_gpu.rs are enough on this Mac. Please still say which Mac"
    say "it was (Apple Silicon or Intel, macOS version): the policy names classes for both."
    say ""
elif [ "$GPU_FLAG" = "1" ]; then
    say "Still blocked at exit $GPU_EXIT — which step the probe reached is the answer. The"
    say "denial lines name exactly the IOKit class or Mach service that is missing, so capture"
    say "them and send them in; each one becomes a rule, or a rule that gets dropped."
    say ""
fi

say "Capture the denials (no sudo, nothing installed):"
say ""
say "  in another terminal, before running this script again:"
say "    log stream --style compact --predicate 'sender == \"Sandbox\"'"
say ""
say "  or afterwards, for the last two minutes:"
say "    log show --last 2m --style compact \\"
say "      --predicate 'eventMessage CONTAINS \"Sandbox\" and eventMessage CONTAINS \"deny\"'"
say ""
say "They look like: Sandbox: probe(1234) deny(1) iokit-open ... or ... deny(1) mach-lookup ..."
say "Please paste them back with the summary above."
say ""

# Give the last two minutes a try here, so the common case needs no second terminal. Some
# machines restrict the unified log; then the commands above are the way.
if [ "${NODENYLOG:-0}" != "1" ] && command -v log >/dev/null 2>&1 &&
    { [ "$GPU_EXIT" -ne 0 ] || [ "$NO_GPU_EXIT" -eq 0 ]; }; then
    say "Denials for the probe over the last 2m, from the unified log:"
    DENIALS=$(log show --last 2m --style compact \
        --predicate 'eventMessage CONTAINS "deny" and (eventMessage CONTAINS "probe" or eventMessage CONTAINS "iokit" or eventMessage CONTAINS "MTLCompiler")' \
        2>/dev/null | grep -i "deny" | tail -n 40)
    if [ -n "$DENIALS" ]; then
        printf '%s\n' "$DENIALS"
    else
        say "  nothing: this Mac will not read the unified log without sudo, or the denials are"
        say "  older than 2m. Run the log stream line above in another terminal, then this"
        say "  script once more, and send both."
    fi
fi

if [ "$GPU_FLAG" = "1" ] && [ "$GPU_EXIT" -eq 0 ]; then
    exit 0
fi
exit 1
