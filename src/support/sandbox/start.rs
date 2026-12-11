use crate::boundary::host::{HostEnvironment, TimeoutClass};
use crate::design::ProgressSink;
use crate::diagnostics::Result;
use crate::msg;
use crate::project::SandboxName;

/// 検証済みの既存Sandboxを起動する。完了は呼び出し側が一覧で確認する。
pub fn start(
    host: &dyn HostEnvironment,
    name: &SandboxName,
    progress: &mut dyn ProgressSink,
) -> Result<()> {
    progress.step(msg!("progress-starting-sandbox"));
    let command = super::relayed(&["exec", name.as_str(), "--", "/bin/true"])
        .timeout(TimeoutClass::SandboxLifecycle);
    host.run_with_terminal(&command, progress)?
        .require_success()?;
    Ok(())
}
