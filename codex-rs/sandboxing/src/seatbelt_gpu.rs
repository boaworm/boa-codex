//! boa-codex: the macOS (Seatbelt) half of GPU access, `sandbox_gpu = ["metal"]`.
//!
//! One job: turn the GPU families the *user* named (`sandbox_gpu = ["metal"]` in
//! `config.toml`, or `--sandbox-gpu metal`) into the SBPL text that grants them, and nothing
//! else. The list is empty unless the user asked, and nothing the model sends can add a family
//! to it. [`seatbelt_gpu_policy`] returns the empty string for an empty list and for the Linux
//! families (`nvidia`, `dri`), so the caller can push the result unconditionally.
//!
//! **Everything in the policy text below is INFERRED.** This file is written and tested on
//! Linux aarch64; the macOS Rust target is not installed here and `sandbox-exec` cannot run
//! here, so no Mac has ever parsed this text. Each rule carries a `source:` tag saying where
//! its names came from, so a failure can be checked against the denial log:
//!
//! - `source: apple` — the name or the need is stated in Apple's documentation (Metal, IOKit,
//!   the Seatbelt filter names).
//! - `source: profile` — the name appears in a sandbox profile shipped for a GPU-using helper
//!   process (Apple's `com.apple.WebKit.GPU`, Chromium's GPU sandbox), which is the closest
//!   thing to a reference for "what Metal opens".
//! - `source: guess` — a plausible name from an `ioreg` dump or a bug report. Expect to
//!   correct these first.
//!
//! What is *not* inferred is the need: the base policy and the platform defaults each allow
//! exactly one IOKit class, `RootDomainUserClient`
//! (`seatbelt_base_policy.sbpl:84-90`, `seatbelt_read_only_platform_defaults.sbpl:107-109`),
//! and Metal device creation opens the GPU driver's own user client, so a confined command
//! cannot use Metal today. Check the work with `scripts/metal-probe/check.sh`; report denials
//! as described in `docs/sandbox_gpu_macos.md`.
//!
//! This module is not behind `#[cfg(target_os = "macos")]` on purpose: the text is data, and
//! its tests must run on Linux. `seatbelt.rs` is where it gets appended.

use codex_protocol::sandbox_gpu::SandboxGpu;

/// The SBPL for `SandboxGpu::Metal`: create a Metal device, compile a compute kernel from
/// source, run it on a buffer.
///
/// It is a fragment, not a policy: no `(version 1)`, no `(deny default)`, no `-D` parameters,
/// so `seatbelt.rs` can append it to `policy_sections` as-is. Seatbelt keeps no wildcard over
/// `com.apple.*` here and no `(regex ...)`: every grant names one IOKit class or one Mach
/// service, which is what makes the text auditable against a denial log.
///
/// Deliberately absent, and named in `docs/sandbox_gpu_macos.md`: `IOSurface*` (shared
/// surfaces are how screen capture and camera frames move, and a compute probe does not need
/// them), anything under `com.apple.windowserver` / `com.apple.WindowServer`, the display, the
/// camera, and the OpenCL (`com.apple.cvmsServ`) and OpenGL (`com.apple.GLYPC`) compilers.
const METAL_POLICY: &str = r#"; boa-codex: sandbox_gpu = ["metal"]. Appended after the base, read/write and network
; pieces, so it can only add the handful of names listed here. INFERRED: written on Linux,
; never parsed by sandbox-exec. Check each rule against the denial log of
; scripts/metal-probe/probe (see docs/sandbox_gpu_macos.md) before trusting the wording.

; --- IOKit: the GPU driver user clients Metal opens with IOServiceOpen. ---
;
; Apple Silicon (M1..M4, the AGX kext). The IORegistry class of the GPU service changes with
; the generation (`AGXAccelerator`, `AGXAcceleratorG15G`, ...), so these name the *user
; client* classes instead: each exists only inside the AGX kext, and a class Seatbelt has
; never heard of matches nothing rather than widening anything.
; source: profile (the AGX user clients in Apple's com.apple.WebKit.GPU profile and in
; Chromium's GPU sandbox, which copy the same names).
(allow iokit-open
  ; the device itself: MTLCreateSystemDefaultDevice + newLibrary/newBuffer/newTexture
  (iokit-user-client-class "AGXDeviceUserClient")
  ; the command queue that a kernel is submitted to
  (iokit-user-client-class "AGXCommandQueue")
  ; driver state shared by the devices of the machine (power, feature bits)
  (iokit-user-client-class "AGXSharedUserClient")
  ; GPU virtual-memory map: backing store for the buffer a kernel reads and writes
  ; source: guess (a user client of the AGX kext seen in ioreg dumps); drop it if the probe
  ; never asks for it.
  (iokit-user-client-class "AGXMemoryMap")
)

; Intel and AMD Macs (integrated Iris/Iris Plus/Iris Pro, a Radeon eGPU or dGPU). Their user
; client classes are named per chip and per generation (`AMDRadeonX4200_AMDAccelCommandQueue`
; and friends), which nobody can list correctly without a Mac to read them from, so these
; rules name the accelerator *service* class and allow every user client of it. Two
; consequences to check on your own machine, then narrow:
;   - if Seatbelt does not match IOKit superclasses, `IOAccelerator` matches nothing and is
;     inert;
;   - if it does, `IOAccelerator` covers every accelerator on the machine.
; Delete the line you do not need and write the exact pair the denial log names:
;   (require-all (iokit-registry-entry-class "<service>") (iokit-user-client-class "<client>"))
; source: apple (IOAccelerator is the IOKit parent class of the accelerator drivers) plus
; guess (IntelAccelerator and RadeonAccelerator as the two Metal-shipped subclasses).
(allow iokit-open
  (iokit-registry-entry-class "IOAccelerator")
  (iokit-registry-entry-class "IntelAccelerator")
  (iokit-registry-entry-class "RadeonAccelerator")
)

; --- Mach services. ---
;
; The Metal shader compiler: `-[MTLDevice newLibraryWithSource:options:error:]` sends the MSL
; to Metal's own XPC service, whose launchd name is the bundle id of
; `Metal.framework/Versions/A/XPCServices/MTLCompilerService.xpc`. Newer Metal sometimes
; compiles in process, in which case both lines match nothing.
; source: apple for the service name; guess for the need, i.e. whether this Metal still asks
; for it. Both names are one complete service, not a prefix over `com.apple.*`.
(allow mach-lookup
  (global-name "com.apple.MTLCompilerService")
  (xpc-service-name-prefix "com.apple.MTLCompilerService")
)

; Starting that XPC service is checked separately, and the operation name for it
; (`xpc-service-engage`) is not used anywhere else in Codex's policy, so it stays commented
; out: one operation `sandbox-exec` does not know makes it reject the *whole* policy, which
; would break every confined command and not just Metal. If the probe dies inside
; newLibraryWithSource:, uncomment this line and run the probe again:
;   (allow xpc-service-engage (xpc-service-name "com.apple.MTLCompilerService"))
;
; --- The Metal shader cache. ---
;
; Metal keeps its on-disk shader cache in a `com.apple.Metal` folder under the command's temp
; directory. Only the two scratch directories the sandbox already treats as the command's
; temp are opened here, narrowed to that folder; when cwd confinement is active Codex points
; `TMPDIR` inside the launch directory, which the write policy already grants, so no rule is
; needed for it. `~/Library/Caches` stays closed: it is neither temp nor cache-of-the-run, and
; without it Metal simply compiles the kernels again on every run (docs: the trade-off).
; source: guess (the folder name and its location under `$TMPDIR`); the directories themselves
; are the ones seatbelt_scratch.rs hands out.
(allow file-write*
  (subpath "/private/tmp/com.apple.Metal")
  (subpath "/private/var/tmp/com.apple.Metal")
)
"#;

/// The Seatbelt text that grants the requested GPU families, or the empty string when the
/// request asks for nothing this platform can grant.
///
/// `nvidia` and `dri` are Linux device families: they contribute no macOS rule, and a request
/// that names them on a Mac costs an empty policy piece rather than a guess. The text is a
/// fragment for `policy_sections` in `seatbelt.rs`; it holds no `(param ...)`, so no `-D`
/// argument has to travel with it.
// Not yet used off macOS, where `seatbelt.rs` is the only caller: the module still has to
// compile and be testable on Linux, which is where this was written.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn seatbelt_gpu_policy(gpus: &[SandboxGpu]) -> String {
    // One piece per family today, so a request for Metal twice is the same text as once.
    if gpus.contains(&SandboxGpu::Metal) {
        METAL_POLICY.to_string()
    } else {
        String::new()
    }
}

#[cfg(test)]
#[path = "seatbelt_gpu_tests.rs"]
mod tests;
