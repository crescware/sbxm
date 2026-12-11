use std::path::Path;

use crate::boundary::host::{HostEnvironment, TimeoutClass};
use crate::design::{ProgressSink, Warning};
use crate::diagnostics::Result;
use crate::metadata::ConnectionRecord;
use crate::msg;
use crate::project::{SandboxLayout, SandboxName};
use crate::support::inventory::{Poll, ProjectState};
use crate::support::select::{Candidate, Locked};
use crate::support::{Connection, disk, docker, sandbox};

use super::Prepared;

/// Prepare a recovered SSH connection without entering the provisioning workflow.
pub(super) fn open_connection(
    candidate: &Candidate,
    index: Option<u32>,
    host: &dyn HostEnvironment,
    workspace_root: &Path,
    poll: Poll,
    progress: &mut dyn ProgressSink,
) -> Result<Prepared> {
    let paths = &candidate.paths;
    let project_lock = paths.acquire_lock()?;
    let record = ConnectionRecord::read(paths, &candidate.repository)?;
    let lease = Locked::shared_session_lease(paths, &project_lock)?;
    let name = SandboxName::derive(candidate.repository.canonical_id());
    docker::require_reachable(host)?;
    sandbox::require_ssh(host, name.as_str())?;
    let connection = Connection::inspect(
        host,
        workspace_root,
        &candidate.repository,
        Some(&record.runtime_id),
        poll,
        progress,
    )?;
    let layout = SandboxLayout::new(candidate.repository.canonical_id());
    let directory = index.and_then(|i| connection.worktrees.get(&i));
    let missing_worktree_index = index.filter(|_| directory.is_none());
    let working_directory = directory.cloned().unwrap_or_else(|| layout.bare_root());
    sandbox::probe_ssh(host, name.as_str())?;
    let disk = disk::observe(
        host,
        name.as_str(),
        Some(ProjectState::Running),
        TimeoutClass::Probe,
    );
    Connection::runtime(host, &name, workspace_root, Some(&record.runtime_id))?;
    let warnings = if candidate.repository.host_path().is_some() {
        vec![Warning::text(msg!("warning-connection-host-save"))]
    } else {
        Vec::new()
    };
    Ok(Prepared {
        project: candidate.display_id(),
        sandbox: name.to_string(),
        ssh_host: sandbox::ssh_host(name.as_str()),
        worktrees: connection.worktrees.into_values().collect(),
        working_directory,
        missing_worktree_index,
        disk,
        warnings,
        saves_to_host: None,
        provisioned: None,
        _session_lease: lease,
    })
}
