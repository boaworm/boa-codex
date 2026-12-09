//! File-system fixtures shared by the sandboxed file-system integration tests.

#![allow(dead_code)]

use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use codex_exec_server::Environment;
use codex_exec_server::ExecServerRuntimeOptions;
use codex_exec_server::ExecutorFileSystem;
use codex_exec_server::FileSystemSandboxContext;
use codex_http_client::HttpClientFactory;
use codex_http_client::OutboundProxyPolicy;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;

use crate::common::current_test_binary_helper_paths;

/// The file-system backend a test runs against.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FileSystemImplementation {
    Local,
}

impl std::fmt::Display for FileSystemImplementation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => f.write_str("local"),
        }
    }
}

pub(crate) struct FileSystemContext {
    pub(crate) file_system: Arc<dyn ExecutorFileSystem>,
}

pub(crate) async fn create_file_system_context(
    implementation: FileSystemImplementation,
) -> Result<FileSystemContext> {
    match implementation {
        FileSystemImplementation::Local => {
            let (codex_exe, codex_linux_sandbox_exe) = current_test_binary_helper_paths()?;
            let environment = Environment::create(
                /*exec_server_url*/ None,
                ExecServerRuntimeOptions::new(codex_exe, codex_linux_sandbox_exe)?,
                HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault),
            )?;
            Ok(FileSystemContext {
                file_system: environment.get_filesystem(),
            })
        }
    }
}

fn absolute_path(path: PathBuf) -> AbsolutePathBuf {
    AbsolutePathBuf::try_from(path).expect("path should be absolute")
}

fn restricted_sandbox(root: PathBuf, access: FileSystemAccessMode) -> FileSystemSandboxContext {
    let root = absolute_path(root);
    let cwd = PathUri::from_abs_path(&root);
    let permissions = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
            path: FileSystemPath::Path { path: root.into() },
            access,
            missing_path_behavior: None,
        }]),
        NetworkSandboxPolicy::Restricted,
    );
    FileSystemSandboxContext::from_permission_profile(permissions, cwd)
}

pub(crate) fn read_only_sandbox(readable_root: PathBuf) -> FileSystemSandboxContext {
    restricted_sandbox(readable_root, FileSystemAccessMode::Read)
}

pub(crate) fn workspace_write_sandbox(writable_root: PathBuf) -> FileSystemSandboxContext {
    restricted_sandbox(writable_root, FileSystemAccessMode::Write)
}

async fn assert_canonicalize_resolves_alias(
    implementation: FileSystemImplementation,
    create_directory_alias: fn(&Path, &Path) -> Result<()>,
    sandboxed: bool,
) -> Result<()> {
    let context = create_file_system_context(implementation).await?;
    let tmp = tempfile::TempDir::new()?;
    let root = tmp.path().canonicalize()?;
    let target = root.join("target");
    std::fs::create_dir(&target)?;
    let file = target.join("file.txt");
    std::fs::write(&file, "contents")?;
    let alias = root.join("alias");
    create_directory_alias(&target, &alias)?;
    let sandbox = sandboxed.then(|| workspace_write_sandbox(root.clone()));

    let canonical = context
        .file_system
        .canonicalize(
            &PathUri::from_host_native_path(alias.join("file.txt"))?,
            sandbox.as_ref(),
        )
        .await?;

    assert_eq!(canonical, PathUri::from_host_native_path(&file)?);
    Ok(())
}

pub(crate) async fn assert_canonicalize_resolves_directory_alias(
    implementation: FileSystemImplementation,
    create_directory_alias: fn(&Path, &Path) -> Result<()>,
) -> Result<()> {
    assert_canonicalize_resolves_alias(
        implementation,
        create_directory_alias,
        /*sandboxed*/ false,
    )
    .await
}

pub(crate) async fn assert_sandboxed_canonicalize_resolves_directory_alias(
    implementation: FileSystemImplementation,
    create_directory_alias: fn(&Path, &Path) -> Result<()>,
) -> Result<()> {
    assert_canonicalize_resolves_alias(
        implementation,
        create_directory_alias,
        /*sandboxed*/ true,
    )
    .await
}
