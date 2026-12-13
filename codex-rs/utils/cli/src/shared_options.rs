//! Shared command-line flags used by both interactive and non-interactive Codex entry points.

use crate::CliConfigOverrides;
use crate::SandboxModeCliArg;
use clap::Args;
use codex_protocol::config_types::ProfileV2Name;
use codex_protocol::sandbox_gpu::SandboxGpu;
use std::path::PathBuf;

#[derive(Args, Clone, Debug, Default)]
pub struct SharedCliOptions {
    /// Optional image(s) to attach to the initial prompt.
    #[arg(
        long = "image",
        short = 'i',
        value_name = "FILE",
        value_delimiter = ',',
        num_args = 1..
    )]
    pub images: Vec<PathBuf>,

    /// Model the agent should use.
    #[arg(long, short = 'm')]
    pub model: Option<String>,

    /// Use open-source provider.
    #[arg(long = "oss", default_value_t = false)]
    pub oss: bool,

    /// Local endpoint id to use (a [model_providers] id).
    /// If not specified, uses `oss_provider` from config.toml or shows the picker.
    #[arg(long = "local-provider")]
    pub oss_provider: Option<String>,

    /// Layer $CODEX_HOME/<name>.config.toml on top of the base user config.
    #[arg(long = "profile", short = 'p')]
    pub config_profile_v2: Option<ProfileV2Name>,

    /// Select the sandbox policy to use when executing model-generated shell
    /// commands.
    #[arg(long = "sandbox", short = 's')]
    pub sandbox_mode: Option<SandboxModeCliArg>,

    /// Give sandboxed commands access to a GPU, for this run only. Repeatable or
    /// comma separated, and it adds to `sandbox_gpu` in config.toml.
    /// `nvidia` passes /dev/nvidiactl, /dev/nvidia-uvm[-tools], /dev/nvidia-modeset,
    /// /dev/nvidia< N > and /dev/nvidia-caps (CUDA, NVENC, nvidia-smi); `dri`
    /// passes /dev/dri (card*, renderD*: Intel including Iris Xe and AMD - VA-API,
    /// Quick Sync, Vulkan). Off by default, so a sandboxed command sees no GPU.
    /// Trade-off: a confined command gets the GPU driver's attack surface and, on a
    /// shared machine, the GPU beside other users. See docs/sandbox_gpu.md.
    #[arg(
        long = "sandbox-gpu",
        value_name = "NAME",
        value_delimiter = ',',
        value_parser = parse_sandbox_gpu,
    )]
    pub sandbox_gpu: Vec<SandboxGpu>,

    /// Route approval requests through automatic review using the workspace-write sandbox.
    #[arg(
        long = "approve-for-me",
        alias = "not-so-yolo",
        default_value_t = false,
        conflicts_with_all = ["sandbox_mode", "dangerously_bypass_approvals_and_sandbox"]
    )]
    pub auto_review: bool,

    /// Skip all confirmation prompts and execute commands without sandboxing.
    /// EXTREMELY DANGEROUS. Intended solely for running in environments that are externally sandboxed.
    #[arg(
        long = "dangerously-bypass-approvals-and-sandbox",
        alias = "yolo",
        default_value_t = false
    )]
    pub dangerously_bypass_approvals_and_sandbox: bool,

    /// Run enabled hooks without requiring persisted hook trust for this invocation.
    /// DANGEROUS. Intended only for automation that already vets hook sources.
    #[arg(long = "dangerously-bypass-hook-trust", default_value_t = false)]
    pub bypass_hook_trust: bool,

    /// Tell the agent to use the specified directory as its working root.
    #[clap(long = "cd", short = 'C', value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Run the session in a new managed Git worktree.
    #[arg(long = "worktree", default_value_t = false)]
    pub worktree: bool,

    /// Additional directories that should be writable alongside the primary workspace.
    #[arg(long = "add-dir", value_name = "DIR", value_hint = clap::ValueHint::DirPath)]
    pub add_dir: Vec<PathBuf>,
}

impl SharedCliOptions {
    pub fn take_auto_review_config_overrides(&mut self, overrides: &mut CliConfigOverrides) {
        if self.auto_review {
            overrides
                .raw_overrides
                .push(r#"approvals_reviewer="auto_review""#.to_string());
            overrides
                .raw_overrides
                .push(r#"approval_policy="on-request""#.to_string());
            overrides
                .raw_overrides
                .push(r#"sandbox_mode="workspace-write""#.to_string());
            self.auto_review = false;
        }
    }

    /// Turn `--sandbox-gpu` into a session config override, the way every entry
    /// point applies the shared flags, so a session started through the app-server
    /// carries it too. The config loader *adds* these names to `sandbox_gpu` in
    /// `config.toml` for this run instead of replacing it.
    pub fn take_sandbox_gpu_config_overrides(&mut self, overrides: &mut CliConfigOverrides) {
        if self.sandbox_gpu.is_empty() {
            return;
        }
        overrides
            .raw_overrides
            .push(sandbox_gpu_config_override(&self.sandbox_gpu));
        self.sandbox_gpu.clear();
    }

    /// Convert the shared flags that are really configuration into session
    /// overrides. Call sites use this so a new shared flag is wired in once.
    pub fn take_shared_config_overrides(&mut self, overrides: &mut CliConfigOverrides) {
        self.take_auto_review_config_overrides(overrides);
        self.take_sandbox_gpu_config_overrides(overrides);
    }

    pub fn inherit_exec_root_options(&mut self, root: &Self) {
        let self_selected_sandbox_mode = self.sandbox_mode.is_some()
            || self.auto_review
            || self.dangerously_bypass_approvals_and_sandbox;
        let Self {
            images,
            model,
            oss,
            oss_provider,
            config_profile_v2,
            sandbox_mode,
            sandbox_gpu,
            auto_review,
            dangerously_bypass_approvals_and_sandbox,
            bypass_hook_trust,
            cwd,
            worktree,
            add_dir,
        } = self;
        let Self {
            images: root_images,
            model: root_model,
            oss: root_oss,
            oss_provider: root_oss_provider,
            config_profile_v2: root_config_profile_v2,
            sandbox_mode: root_sandbox_mode,
            sandbox_gpu: root_sandbox_gpu,
            auto_review: root_auto_review,
            dangerously_bypass_approvals_and_sandbox: root_dangerously_bypass_approvals_and_sandbox,
            bypass_hook_trust: root_bypass_hook_trust,
            cwd: root_cwd,
            worktree: root_worktree,
            add_dir: root_add_dir,
        } = root;

        if model.is_none() {
            model.clone_from(root_model);
        }
        if *root_oss {
            *oss = true;
        }
        if oss_provider.is_none() {
            oss_provider.clone_from(root_oss_provider);
        }
        if config_profile_v2.is_none() {
            config_profile_v2.clone_from(root_config_profile_v2);
        }
        if !self_selected_sandbox_mode {
            *sandbox_mode = *root_sandbox_mode;
            *auto_review = *root_auto_review;
            *dangerously_bypass_approvals_and_sandbox =
                *root_dangerously_bypass_approvals_and_sandbox;
        }
        if !*bypass_hook_trust {
            *bypass_hook_trust = *root_bypass_hook_trust;
        }
        if cwd.is_none() {
            cwd.clone_from(root_cwd);
        }
        *worktree |= *root_worktree;
        if !root_images.is_empty() {
            let mut merged_images = root_images.clone();
            merged_images.append(images);
            *images = merged_images;
        }
        if !root_sandbox_gpu.is_empty() {
            let mut merged_gpu = root_sandbox_gpu.clone();
            merged_gpu.append(sandbox_gpu);
            merged_gpu.sort();
            merged_gpu.dedup();
            *sandbox_gpu = merged_gpu;
        }
        if !root_add_dir.is_empty() {
            let mut merged_add_dir = root_add_dir.clone();
            merged_add_dir.append(add_dir);
            *add_dir = merged_add_dir;
        }
    }

    pub fn apply_subcommand_overrides(&mut self, subcommand: Self) {
        let subcommand_selected_sandbox_mode = subcommand.sandbox_mode.is_some()
            || subcommand.auto_review
            || subcommand.dangerously_bypass_approvals_and_sandbox;
        let Self {
            images,
            model,
            oss,
            oss_provider,
            config_profile_v2,
            sandbox_mode,
            sandbox_gpu,
            auto_review,
            dangerously_bypass_approvals_and_sandbox,
            bypass_hook_trust,
            cwd,
            worktree,
            add_dir,
        } = subcommand;

        if let Some(model) = model {
            self.model = Some(model);
        }
        if oss {
            self.oss = true;
        }
        if let Some(oss_provider) = oss_provider {
            self.oss_provider = Some(oss_provider);
        }
        if let Some(config_profile_v2) = config_profile_v2 {
            self.config_profile_v2 = Some(config_profile_v2);
        }
        if subcommand_selected_sandbox_mode {
            self.sandbox_mode = sandbox_mode;
            self.auto_review = auto_review;
            self.dangerously_bypass_approvals_and_sandbox =
                dangerously_bypass_approvals_and_sandbox;
        }
        if bypass_hook_trust {
            self.bypass_hook_trust = true;
        }
        if let Some(cwd) = cwd {
            self.cwd = Some(cwd);
        }
        self.worktree |= worktree;
        if !images.is_empty() {
            self.images = images;
        }
        if !sandbox_gpu.is_empty() {
            self.sandbox_gpu.extend(sandbox_gpu);
            self.sandbox_gpu.sort();
            self.sandbox_gpu.dedup();
        }
        if !add_dir.is_empty() {
            self.add_dir.extend(add_dir);
        }
    }
}

/// Parse one `--sandbox-gpu` name, naming the valid ones when it is not a GPU.
pub fn parse_sandbox_gpu(value: &str) -> Result<SandboxGpu, String> {
    SandboxGpu::from_name(value).ok_or_else(|| {
        format!(
            "unknown GPU family `{value}`; expected one of: {}",
            SandboxGpu::ALL
                .into_iter()
                .map(|gpu| gpu.name())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// The session config override that carries these GPU families, for example
/// `sandbox_gpu=["nvidia"]`. The config loader adds the names to the ones in
/// `config.toml` for this run; see `docs/sandbox_gpu.md`.
pub fn sandbox_gpu_config_override(families: &[SandboxGpu]) -> String {
    let names = families
        .iter()
        .map(|gpu| format!("\"{}\"", gpu.name()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("sandbox_gpu=[{names}]")
}

/// One line shown under the short help of the top-level command and `codex exec`.
pub const SANDBOX_GPU_HELP: &str = concat!(
    "GPU access is off by default: `--sandbox-gpu nvidia|dri`, or ",
    "`sandbox_gpu = [\"nvidia\"]` in config.toml. See docs/sandbox_gpu.md.",
);

/// The GPU example block shown under the long help, so the option can be found
/// from `codex --help` without reading the docs first.
pub const SANDBOX_GPU_LONG_HELP: &str = concat!(
    "GPU ACCESS (off by default: a sandboxed command sees no GPU)\n",
    "  codex --sandbox-gpu nvidia          CUDA, NVENC, nvidia-smi (/dev/nvidia*)\n",
    "  codex exec --sandbox-gpu dri \"...\"  VA-API, Quick Sync, Vulkan (/dev/dri)\n",
    "  sandbox_gpu = [\"nvidia\"]            the same, in config.toml\n",
    "  codex sandbox --sandbox-gpu nvidia -- nvidia-smi     check it\n",
    "\n",
    "A name adds that family's device nodes, and only those, for this run. A\n",
    "project's .codex/config.toml cannot turn it on, and neither can anything the\n",
    "model sends. A confined command then carries the GPU driver's attack surface\n",
    "and, on a shared machine, uses the GPU beside other users.\n",
    "See docs/sandbox_gpu.md.\n",
);

#[cfg(test)]
#[path = "shared_options_tests.rs"]
mod tests;
