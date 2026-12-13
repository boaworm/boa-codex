# GPU access for sandboxed commands

A sandboxed command sees no GPU. The Linux sandbox hands every command a fresh minimal
`/dev` (bubblewrap `--dev /dev`: `null`, `zero`, `full`, `random`, `urandom`, `tty`, plus
`/dev/shm`), so `/dev/nvidia*` and `/dev/dri/*` do not exist inside it. You give a command a
GPU by naming a family of devices, and only that family's devices are passed through.

## The names

`sandbox_gpu` is a list of names, and each name stands for a fixed set of devices that Codex
picks. A name is never a path, so nothing can widen a family by naming a device of its own,
and a device that is not on the list stays out.

### `nvidia` (Linux)

Device nodes, whichever of these the host actually has:

- `/dev/nvidiactl`, `/dev/nvidia-uvm`, `/dev/nvidia-uvm-tools`, `/dev/nvidia-modeset`
- `/dev/nvidia0`, `/dev/nvidia1`, and so on, one per GPU
- `/dev/nvidia-caps/`

Files the userspace driver reads before it opens a node. These are bound read-only, and only
under a policy that starts from an empty filesystem (a restricted-read policy; a policy that
already reads `/` has them anyway), and only when this family is named:

- `/sys/bus/pci` and `/sys/devices`, which is where the card and its driver links live
- `/sys/module/nvidia`, `/sys/module/nvidia-uvm`, and any other `/sys/module/nvidia*`, which
  the driver reads to match its own build
- `/proc/driver/nvidia`, but only when the sandbox keeps the host's `/proc`. A sandbox that
  gets a fresh procfs is handed that directory by procfs itself.

Unix sockets may bind, listen and accept. The CUDA driver binds an abstract unix socket
(`@cuda-uvmfd-<netns>-<pid>`) for its unified-memory handle, and when the sandbox refuses
that `bind` every CUDA call fails with error 304 ("OS call failed or operation not supported
on this OS"), even though `nvidia-smi` works. Without network access the sandbox still
creates only unix sockets (no IP), and it runs in its own network namespace, so an abstract
socket can be reached only from inside the sandbox; a socket file can only be created where
the command may already write. Without `nvidia`, binding stays refused.

This is the name for CUDA, NVENC and NVDEC, and for `nvidia-smi`. Checked on a GB10 (GH200
class) machine: `nvidia-smi -L`, a CUDA kernel and an `h264_nvenc` encode work with
`--sandbox-gpu nvidia` and fail without it.

### `dri` (Linux)

- `/dev/dri/` with everything in it: `card*`, `renderD*`, `by-path`
- read-only under a restricted-read policy: `/sys/class/drm`, `/sys/dev/char`,
  `/sys/devices`, `/sys/bus/pci`

This is the name for Intel GPUs, Iris Xe included, and for AMD GPUs: VA-API, Quick Sync,
Vulkan, OpenCL, and the DRM render nodes. A transcode through `vaapi` or DRI3 wants this
name, and so does `vainfo`.

### `metal` (macOS)

Metal is the macOS family: Seatbelt allows the GPU's IOKit user clients and the Metal
compiler service rather than passing a device node. See the section below, and
[sandbox_gpu_macos.md](sandbox_gpu_macos.md).

A name the running platform cannot honour - `metal` on Linux, `nvidia` or `dri` on macOS - is
reported once at startup and ignored, so one `config.toml` can be read on any machine. An
unknown name is a configuration error that names the three valid ones.

## Turning it on

Any of these, all of them yours to type; nothing else sets this:

```toml
# ~/.codex/config.toml
sandbox_gpu = ["nvidia"]
```

```toml
# ~/.codex/work.config.toml, for a profile: codex --profile work
sandbox_gpu = ["nvidia", "dri"]
```

```console
$ codex -c sandbox_gpu='["nvidia"]'              # one session
$ codex --sandbox-gpu nvidia                     # the same, spelled out
$ codex exec --sandbox-gpu dri "transcode this clip"
$ codex --sandbox-gpu nvidia --sandbox-gpu dri   # repeatable, or "nvidia,dri"
```

The flag and `-c` add to the families in `config.toml` for that run; neither replaces them.
There is no flag that removes a family a setting already named.

**It is off by default**, so a command sees no GPU until you say otherwise, and
`[features].use_legacy_landlock` cannot be combined with it: the legacy Landlock mode builds
no device tree, so there is no `/dev` there to pass a device node through, and asking for
both is refused at startup rather than quietly dropping the GPU.

## Checking it

```console
$ codex sandbox --sandbox-gpu nvidia -- nvidia-smi
$ codex sandbox --sandbox-gpu nvidia -- ls /dev/dri      # nothing: not requested
$ codex sandbox --sandbox-gpu dri -- ls /dev/dri
$ codex sandbox --sandbox-gpu dri -- vainfo
```

`codex sandbox` is the debug entry point: on Linux it takes the bubblewrap options
directly (`codex sandbox --help` lists `--sandbox-gpu`), so the name comes after the
flag, not after `sandbox`. Loading any configuration needs a model provider, so a
stub `model_providers` entry in `~/.codex/config.toml` is enough for these runs.

Without the flag the same commands fail - `nvidia-smi` cannot open `/dev/nvidiactl`, and
`ls /dev/dri` reports that the folder does not exist. Inside a session, `codex exec` prints
the families it resolved next to the sandbox mode, for instance
`sandbox: workspace-write, gpu: nvidia`.

## The trade-off

A command that can open a device node can use the driver behind it, and the driver runs in
your kernel with far more rights than the sandbox has. On a shared machine the family is the
machine's, not a slice of it: `nvidia` or `dri` hands the command the same GPU that the next
user's job is on, and the isolation of GPU memory between those two jobs is the driver's,
not the sandbox's. What you gain is the device; what you give up is the promise that a
confined command cannot reach anything outside the folders you named.

`nvidia` also lets unix sockets listen inside the sandbox (see the `nvidia` section): a
command can then serve something on a socket file in a folder it may write, which a program
outside could connect to.

Two more things that follow from the rules above:

- A deny rule still denies. The driver files are bound before the policy's deny masks are
  applied, so a policy that denies `/sys` or one of those paths keeps it unreadable, and the
  driver inside may then fail even though the device node is there.
- The device nodes exist on the host or they are not passed. Nothing in Codex creates one,
  and a family named on a machine without that hardware costs nothing at startup.

## What cannot turn it on

- A project's `.codex/config.toml`: `sandbox_gpu` is not on the key allowlist for project
  config, so a repository cannot hand its own commands the GPU. A startup warning says the
  key was ignored.
- Anything the model sends. A tool call, an approval request, a permission profile or a
  runtime path grant carries no GPU family; the effective list is read from the host's own
  configuration and command line when the command is prepared.
- The command itself, once it is running. It sees the devices that were chosen for it.

## macOS (metal)

See [sandbox_gpu_macos.md](sandbox_gpu_macos.md).
