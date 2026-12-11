use crate::boundary::host::{HostEnvironment, remove_sandbox_preserving_secrets};
use crate::design::ProgressSink;
use crate::diagnostics::Result;
use crate::project::SandboxName;

/// inventoryの削除許可の下で、scoped secretを保持してSandboxだけを削除する。
pub fn remove_preserving_secrets(
    host: &dyn HostEnvironment,
    name: &SandboxName,
    force: bool,
    expected_id: Option<&str>,
    progress: &mut dyn ProgressSink,
) -> Result<()> {
    remove_sandbox_preserving_secrets(host, name.as_str(), force, expected_id, progress)
}
