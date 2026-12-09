use codex_config::Constrained;
use codex_config::ConstraintResult;
use codex_protocol::cwd_confinement;
use codex_protocol::models::ActivePermissionProfile;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::PermissionProfileSnapshot;
use codex_protocol::models::ProfileWorkspaceRoot;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;

/// boa-codex: narrows a baseline profile to the installed cwd confinement.
///
/// `workspace_roots` is what symbolic `:workspace_roots` entries refer to. `None` is the
/// launch directory (and `--add-dir`), which is what a session gets. A one-off command
/// with its own working directory and profile passes that directory, so that a grant
/// written relative to the workspace root lands where the command runs; a directory
/// outside the confinement gets nothing either way.
fn confine(
    snapshot: PermissionProfileSnapshot,
    workspace_roots: Option<&[AbsolutePathBuf]>,
) -> PermissionProfileSnapshot {
    if cwd_confinement::active().is_none() {
        return snapshot;
    }
    let profile =
        cwd_confinement::confine_profile(snapshot.permission_profile(), workspace_roots);
    match snapshot.active_permission_profile() {
        Some(active) => PermissionProfileSnapshot::active_with_profile_workspace_roots(
            profile,
            active,
            snapshot.profile_workspace_roots().to_vec(),
        ),
        None => PermissionProfileSnapshot::legacy(profile),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PermissionProfileState {
    permission_profile: Constrained<PermissionProfileSnapshot>,
    /// boa-codex: the profile as it was last given, before the cwd confinement narrowed
    /// it. Only for a process that confines each command to a launch directory of its
    /// own (the shared sandbox launcher): the process-wide confinement belongs to the
    /// first command, and a profile already narrowed to that one has lost what the next
    /// command's own root is granted. Nothing that runs a command may use this without
    /// applying a confinement to it first.
    before_confinement: PermissionProfile,
}

/// boa-codex: two states are the same when their effective profiles are. What the
/// profile looked like before it was confined is not part of a session's settings.
impl PartialEq for PermissionProfileState {
    fn eq(&self, other: &Self) -> bool {
        self.permission_profile == other.permission_profile
    }
}

impl PermissionProfileState {
    pub(crate) fn from_constrained_legacy(
        constrained_permission_profile: Constrained<PermissionProfile>,
    ) -> ConstraintResult<Self> {
        let snapshot =
            PermissionProfileSnapshot::legacy(constrained_permission_profile.get().clone());
        Self::from_constrained_snapshot(
            constrained_permission_profile,
            snapshot,
            /*confinement_workspace_roots*/ None,
        )
    }

    pub(crate) fn from_constrained_active_profile(
        constrained_permission_profile: Constrained<PermissionProfile>,
        active_permission_profile: Option<ActivePermissionProfile>,
        profile_workspace_roots: Vec<PathUri>,
        confinement_workspace_roots: Option<&[AbsolutePathBuf]>,
    ) -> ConstraintResult<Self> {
        let permission_profile = constrained_permission_profile.get().clone();
        let snapshot = match active_permission_profile {
            Some(active_permission_profile) => {
                PermissionProfileSnapshot::active_with_profile_workspace_roots(
                    permission_profile,
                    active_permission_profile,
                    profile_workspace_roots
                        .into_iter()
                        .map(ProfileWorkspaceRoot::from)
                        .collect(),
                )
            }
            None => PermissionProfileSnapshot::legacy(permission_profile),
        };
        Self::from_constrained_snapshot(
            constrained_permission_profile,
            snapshot,
            confinement_workspace_roots,
        )
    }

    pub(crate) fn from_constrained_snapshot(
        constrained_permission_profile: Constrained<PermissionProfile>,
        permission_profile: PermissionProfileSnapshot,
        confinement_workspace_roots: Option<&[AbsolutePathBuf]>,
    ) -> ConstraintResult<Self> {
        let before_confinement = permission_profile.permission_profile().clone();
        let permission_profile = Constrained::new(
            confine(permission_profile, confinement_workspace_roots),
            move |candidate| constrained_permission_profile.can_set(candidate.permission_profile()),
        )?;
        Ok(Self {
            permission_profile,
            before_confinement,
        })
    }

    /// boa-codex: see the field. Not confined; do not run anything with it as it is.
    pub(crate) fn permission_profile_before_confinement(&self) -> &PermissionProfile {
        &self.before_confinement
    }

    pub(crate) fn permission_profile(&self) -> &PermissionProfile {
        self.permission_profile.get().permission_profile()
    }

    pub(crate) fn snapshot(&self) -> PermissionProfileSnapshot {
        self.permission_profile.get().clone()
    }

    pub(crate) fn active_permission_profile(&self) -> Option<ActivePermissionProfile> {
        self.permission_profile.get().active_permission_profile()
    }

    pub(crate) fn profile_workspace_roots(&self) -> &[ProfileWorkspaceRoot] {
        self.permission_profile.get().profile_workspace_roots()
    }

    pub(crate) fn can_set_legacy_permission_profile(
        &self,
        permission_profile: &PermissionProfile,
    ) -> ConstraintResult<()> {
        let candidate = PermissionProfileSnapshot::legacy(permission_profile.clone());
        self.permission_profile.can_set(&candidate)
    }

    pub(crate) fn set_legacy_permission_profile(
        &mut self,
        permission_profile: PermissionProfile,
    ) -> ConstraintResult<()> {
        self.set_permission_profile_snapshot(PermissionProfileSnapshot::legacy(permission_profile))
    }

    pub(crate) fn set_permission_profile_snapshot(
        &mut self,
        snapshot: PermissionProfileSnapshot,
    ) -> ConstraintResult<()> {
        let before_confinement = snapshot.permission_profile().clone();
        self.permission_profile
            .set(confine(snapshot, /*workspace_roots*/ None))?;
        self.before_confinement = before_confinement;
        Ok(())
    }

    /// Re-applies the cwd confinement after it has been installed. What the profile was
    /// before stays as it is.
    pub(crate) fn reconfine(&mut self) -> ConstraintResult<()> {
        self.permission_profile
            .set(confine(self.snapshot(), /*workspace_roots*/ None))
    }
}
