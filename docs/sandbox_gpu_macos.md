# GPU access for sandboxed commands on macOS: `metal`

A command Codex runs in the sandbox is denied the GPU: the Seatbelt policy allows one IOKit
class, `RootDomainUserClient`, and Metal needs the graphics driver's own user clients. Naming the
`metal` family adds back exactly what Metal asks for — nothing else.

**Off by default**, and the name has to come from you (a config key or a command-line flag), so a
model cannot ask for it. `docs/sandbox_gpu.md` covers the key and the flag and the Linux families;
this page is only the macOS half.

> **The rules below are unverified.** They were written on a Linux aarch64 machine, where
> `sandbox-exec` cannot run and the macOS Rust target is not installed. Nothing here has been
> executed on a Mac. Each rule records where its name came from, so a failure can be read as a
> wrong name rather than a wrong idea. [Checking it](#checking-it-the-probe) is the way to find
> out, and the denial log is the way to fix it.

## What `metal` allows

The policy text lives in `codex-rs/sandboxing/src/seatbelt_gpu.rs` and is appended to the
Seatbelt policy only when the request carries `SandboxGpu::Metal`. Four rules:

| Rule | Plain words | Where the name came from |
| --- | --- | --- |
| `iokit-open` for `AGXDeviceUserClient`, `AGXCommandQueue`, `AGXSharedUserClient`, `AGXMemoryMap` | On Apple Silicon, let Metal open the AGX graphics driver: the device, the queue kernels are submitted to, the driver's shared state, and the GPU memory map a buffer comes from | the GPU-process sandbox profiles Apple and Chromium ship for their own GPU helpers |
| `iokit-open` for the registry classes `IOAccelerator`, `IntelAccelerator`, `RadeonAccelerator` | On an Intel Mac with an Intel or AMD GPU, let Metal open the accelerator service. The per-chip user-client names (`AMDRadeonX4200_AMDAccelCommandQueue` and friends) cannot be listed reliably from another platform, so this names the service instead of the client | `IOAccelerator` is the IOKit parent class of those drivers; the two subclass names are a guess |
| `mach-lookup` for `com.apple.MTLCompilerService` | Let Metal talk to its own shader compiler, which `newLibraryWithSource:` sends Metal source to | the service is the bundle id of `MTLCompilerService.xpc` inside `Metal.framework`; whether this Metal still needs it is a guess |
| `file-write*` on `/private/tmp/com.apple.Metal` and `/private/var/tmp/com.apple.Metal` | Let Metal keep its shader cache in a folder of its own inside the scratch directories the sandbox already treats as the command's temp | the folder name and its place under `$TMPDIR` are a guess |

Nothing else is added. In particular `metal` does **not** allow:

- the window server, the display, or any `com.apple.windowserver` service;
- `IOSurface*`, the shared-memory mechanism screen capture and camera frames travel over;
- the camera, screen capture, microphone, or any other IOKit class;
- the OpenCL (`com.apple.cvmsServ`) or OpenGL (`com.apple.GLYPC`) compilers;
- a wildcard over `com.apple.*`, an unfiltered `iokit-open` or `mach-lookup`, or a `(regex ...)`
  at all — every grant names one class, one service or one folder.

The Metal frameworks and the driver bundles need no rule: the platform defaults already make
`/System/Library/Frameworks`, `/System/Library/PrivateFrameworks` and `/usr/lib` readable and
map-able, and with unrestricted reads the whole disk is readable anyway. Metal's cache folder in
`~/Library/Caches` stays closed: it is neither the command's temp nor this run's cache, and
without it Metal compiles the kernels again on every run. When a command runs in a directory
confinement, Codex points `TMPDIR` inside that directory, which the write policy already grants.

## Turning it on

```toml
# ~/.codex/config.toml
sandbox_gpu = ["metal"]
```

or for one run:

```console
$ codex --sandbox-gpu metal
```

The name is a fixed family, never a path: `metal` means the set of rules above and nothing else.
On this platform `nvidia` and `dri` are the Linux families; on macOS they add no rule and are
reported as unsupported at startup. The key and the flag belong to the shared `sandbox_gpu` work
(`docs/sandbox_gpu.md`).

## Checking it: the probe

`scripts/metal-probe/` holds a small Objective-C program and the script that drives it. On the Mac
you want to check, from the directory the build should appear in:

```console
$ bash /path/to/repo/scripts/metal-probe/check.sh
```

It builds `probe.m` with `clang` into a folder under the current directory, then runs it three
ways and prints the three exit codes:

| Case | Expected today |
| --- | --- |
| plain, no sandbox | pass |
| `codex sandbox -- probe` | fail — this is the evidence that a confined command has no GPU |
| `codex sandbox --sandbox-gpu metal -- probe` | pass — **nobody has seen this one yet** |

The probe creates the default device, compiles a compute kernel from a source string, runs it on
four floats and checks the numbers, naming the step that stopped it. It needs no sudo, installs
nothing, and writes nothing outside its build folder (`KEEP=1` keeps it).

| The probe stops at | What is missing |
| --- | --- |
| step 1, the device | an `iokit-open` class: the GPU driver user client your Mac really uses |
| step 2, compiling | the shader compiler's Mach service, or `xpc-service-engage` for it |
| step 3, the pipeline | a device user client the kernel needs beyond the ones listed |
| step 4, the buffer or the run | the command-queue or memory-map class |

## Reading a denial, and what to send back

Seatbelt writes one line per denial, and that line names exactly what to add. In a second
terminal, before running the check again:

```console
$ log stream --style compact --predicate 'sender == "Sandbox"'
```

or afterwards, for the last two minutes:

```console
$ log show --last 2m --style compact \
    --predicate 'eventMessage CONTAINS "Sandbox" and eventMessage CONTAINS "deny"'
```

A line looks like `Sandbox: probe(1234) deny(1) iokit-open ...` or `... deny(1) mach-lookup
<global-name com.apple...>`. `check.sh` prints the summary, the probe's own step, and these
commands, and tries `log show` itself. Send all three back: each denial becomes a rule, and a
rule that no denial ever mentions is a rule that gets dropped.

To see the names on your own machine, no sudo needed:

```console
$ ioreg -p IOService -c IOAccelerator -d 1 | grep -e '"IOClass"' -e class
```

With those names you can narrow a rule from "every user client of the accelerator" to one pair,
which is the shape Seatbelt prefers:

```sbpl
(allow iokit-open
  (require-all
    (iokit-registry-entry-class "AGXAcceleratorG15G")
    (iokit-user-client-class "AGXDeviceUserClient")))
```

## The trade-off

- **The GPU driver becomes reachable from the sandbox.** The graphics driver is a large kernel
  extension that runs in the kernel on Apple Silicon and in a privileged user task on Intel Macs.
  A memory-safety bug in it, reached from a confined command, is a way out of the sandbox and
  potentially out of the machine. This is the real cost of the switch, and it is not something the
  rule list can narrow: the driver either can be opened or Metal does not work.
- **The GPU is shared.** Your command's kernel runs on the same GPU as the window server. A busy
  loop or a large dispatch costs the whole machine — heat, fan, and a stuttering display — and the
  time it holds the queue is time anything else waits.
- **The hardware is fingerprinted.** A device name, its memory size and its feature set are read
  as part of opening it, which is more about the machine than the file names the sandbox hides.
- **Buffers are per client, as far as the rules are concerned.** Nothing here opens another
  process's memory: `IOSurface` and the window server stay closed, so the way one command could
  reach another's pixels is not available. That is an inference from the rules, not a proof.
- **No shader cache outside the temp folders** costs a recompile of each kernel on each run:
  seconds on a big shader library, and no risk.

## Off by default

No `sandbox_gpu` entry means no GPU rule: the base policy stays as it is, with the single
`RootDomainUserClient` class, and every confined command fails at step 1 of the probe. Add the
name where you want it — a machine's `config.toml`, or one command line — and the grant is the
four rules above, no wider.
