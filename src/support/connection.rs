use std::collections::BTreeMap;
use std::path::Path;

use crate::boundary::host::HostEnvironment;
use crate::boundary::host::protocol::SandboxState;
use crate::design::{ProgressSink, Remediation};
use crate::diagnostics::{Diagnostic, Error, ErrorId, Result};
use crate::msg;
use crate::project::{SandboxLayout, SandboxName};
use crate::repository::RepositoryIdentity;
use crate::support::{daemon, inventory, repository, sandbox, worktree};

/// Facts read from the existing sandbox, before a registration or SSH handover.
#[derive(Debug, PartialEq, Eq)]
pub struct Connection {
    pub runtime_id: String,
    pub worktrees: BTreeMap<u32, String>,
}

impl Connection {
    pub fn runtime(
        host: &dyn HostEnvironment,
        name: &SandboxName,
        root: &Path,
        expected: Option<&str>,
    ) -> Result<(String, SandboxState)> {
        let entries = daemon::list(host)?;
        let entry =
            inventory::single(&entries, name.as_str())?.ok_or_else(|| Self::unverified(name))?;
        sandbox::verify_identity(entry, name, root)?;
        let id = entry
            .runtime_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .filter(|id| expected.is_none_or(|expected| *id == expected))
            .ok_or_else(|| Self::unverified(name))?;
        Ok((id.to_owned(), entry.state))
    }

    fn unverified(name: &SandboxName) -> Error {
        Error::new(
            ErrorId::SandboxUnusable,
            msg!("error-relocation-runtime", sandbox = name),
        )
    }

    pub fn inspect(
        host: &dyn HostEnvironment,
        root: &Path,
        identity: &RepositoryIdentity,
        expected: Option<&str>,
        start_stopped: bool,
        progress: &mut dyn ProgressSink,
    ) -> Result<Self> {
        let name = SandboxName::derive(identity.canonical_id());
        let (runtime_id, state) = Self::runtime(host, &name, root, expected)?;
        // repair must not implicitly start a sandbox for its preview. Opening an already
        // registered connection can start that specific runtime through the first sbx exec.
        if state == SandboxState::Stopped && !start_stopped {
            return Err(Error::single(
                Diagnostic::new(
                    ErrorId::SandboxNotRunning,
                    msg!("error-relocation-stopped", sandbox = name),
                )
                .remediation(
                    Remediation::text(msg!("remediation-relocation-stopped"))
                        .try_run(format!("sbx exec {name} -- /bin/true")),
                ),
            ));
        }
        let layout = SandboxLayout::new(identity.canonical_id());
        let inside = sandbox::Live::new(host, name.as_str());
        sandbox::require_credentials_isolated(&inside, name.as_str())?;
        let origin = repository::SandboxOrigin::from_repository(identity)?;
        repository::verify_bare_config(&inside, &origin, &layout.bare_git_dir(), progress)?;
        let mut worktrees = BTreeMap::new();
        let prefix = format!("{}.tree-", identity.canonical_id().repository());
        for tree in worktree::list(&inside, &layout)? {
            if let Some(index) = tree
                .relative_to(&layout.bare_root())
                .and_then(|path| path.strip_prefix(&prefix)?.parse::<u32>().ok())
                && tree.path == layout.worktree(index)
                && !tree.prunable
            {
                worktrees.insert(index, tree.path);
            }
        }
        for (position, path) in worktrees.values().enumerate() {
            let mut inspection =
                worktree::Inspection::new(&inside, path, position + 1, worktrees.len(), progress);
            repository::adopt_worktree(&mut inspection, &layout.bare_git_dir())?;
        }
        Self::runtime(host, &name, root, Some(&runtime_id))?;
        Ok(Self {
            runtime_id,
            worktrees,
        })
    }
}
