use crate::boundary::host::HostEnvironment;
use crate::diagnostics::Result;
use crate::project::SandboxName;
use crate::support::{daemon, inventory};

/// Sandboxが存在しないことを1回確認する。
pub(super) fn require_absent(host: &dyn HostEnvironment, name: &SandboxName) -> Result<()> {
    if inventory::single(&daemon::list(host)?, name.as_str())?.is_some() {
        return Err(inventory::still_present(name));
    }
    Ok(())
}
