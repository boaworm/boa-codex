//! boa-codex: GPU access for sandboxed commands, off by default.
//!
//! The user names GPU families in `config.toml` (`sandbox_gpu = ["nvidia"]`) or on the command
//! line (`--sandbox-gpu nvidia`). Each name stands for a fixed set of devices chosen by Codex, never
//! a path, and nothing the model sends can turn one on. A name the running platform does not
//! support is reported at startup and otherwise ignored.
//!
//! - Linux (bubblewrap): `nvidia` and `dri` pass their device nodes into the sandbox's `/dev`.
//! - macOS (Seatbelt): `metal` allows the IOKit and Mach services Metal needs.

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use ts_rs::TS;

/// One family of GPU devices a sandboxed command may use.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, TS,
)]
#[serde(rename_all = "lowercase")]
pub enum SandboxGpu {
    /// Linux: the NVIDIA device nodes (`/dev/nvidia0..N`, `nvidiactl`, `nvidia-uvm`,
    /// `nvidia-uvm-tools`, `nvidia-modeset`, `nvidia-caps/`). CUDA, NVENC/NVDEC, `nvidia-smi`.
    Nvidia,
    /// Linux: the DRM nodes (`/dev/dri/card*`, `/dev/dri/renderD*`). Intel (including Iris Xe) and
    /// AMD GPUs: VA-API, Quick Sync, Vulkan, OpenCL.
    Dri,
    /// macOS: Metal, through the GPU driver's IOKit user clients and the Metal compiler service.
    Metal,
}

impl SandboxGpu {
    pub const ALL: [SandboxGpu; 3] = [SandboxGpu::Nvidia, SandboxGpu::Dri, SandboxGpu::Metal];

    /// The name used in `config.toml` and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            SandboxGpu::Nvidia => "nvidia",
            SandboxGpu::Dri => "dri",
            SandboxGpu::Metal => "metal",
        }
    }

    /// Parse a name as written in `config.toml` or on the command line.
    pub fn from_name(name: &str) -> Option<SandboxGpu> {
        SandboxGpu::ALL
            .into_iter()
            .find(|gpu| gpu.name() == name.trim().to_ascii_lowercase())
    }

    /// Whether the platform this binary was built for can honour this name.
    pub fn supported_here(self) -> bool {
        match self {
            SandboxGpu::Nvidia | SandboxGpu::Dri => cfg!(target_os = "linux"),
            SandboxGpu::Metal => cfg!(target_os = "macos"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn names_round_trip() {
        for gpu in SandboxGpu::ALL {
            assert_eq!(SandboxGpu::from_name(gpu.name()), Some(gpu));
            let json = serde_json::to_string(&gpu).expect("serialize");
            assert_eq!(json, format!("\"{}\"", gpu.name()));
        }
        assert_eq!(SandboxGpu::from_name(" NVIDIA "), Some(SandboxGpu::Nvidia));
        assert_eq!(SandboxGpu::from_name("/dev/nvidia0"), None);
        assert_eq!(SandboxGpu::from_name("cuda"), None);
    }

    #[test]
    fn each_name_belongs_to_one_platform() {
        assert_eq!(
            SandboxGpu::Nvidia.supported_here(),
            cfg!(target_os = "linux")
        );
        assert_eq!(SandboxGpu::Dri.supported_here(), cfg!(target_os = "linux"));
        assert_eq!(
            SandboxGpu::Metal.supported_here(),
            cfg!(target_os = "macos")
        );
    }
}
