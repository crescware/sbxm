use std::path::Path;

use crate::boundary::host::protocol::{SandboxEntry, SandboxState};
use crate::diagnostics::Result;
use crate::project::SandboxName;
use crate::support::sandbox;

use super::{ProjectState, single};

/// registryから導出した名前でも、workspaceとの対応を確かめてから状態を返す。
pub fn state_by_name(
    entries: &[SandboxEntry],
    name: &SandboxName,
    workspace_root: &Path,
) -> Result<ProjectState> {
    let Some(entry) = single(entries, name.as_str())? else {
        return Ok(ProjectState::NotCreated);
    };
    sandbox::verify_identity(entry, name, workspace_root)?;
    Ok(match entry.state {
        SandboxState::Running => ProjectState::Running,
        SandboxState::Stopped => ProjectState::Stopped,
    })
}
