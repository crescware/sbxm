use crate::boundary::host::HostEnvironment;
use crate::config::ConfigLocation;
use crate::design::ProgressSink;
use crate::diagnostics::Result;
use crate::support::inventory::Poll;
use crate::support::protection::ProtectionConfirmation;

use super::{
    DestroyOutcome, Prepared, execute_bypassed, execute_confirmed, require_absent, unregister,
};

/// 確認済みの削除を実行し、成功後にregistryの登録を解除する。
pub fn execute(
    location: &ConfigLocation,
    host: &dyn HostEnvironment,
    prepared: Prepared,
    confirmation: Option<ProtectionConfirmation>,
    poll: Poll,
    progress: &mut dyn ProgressSink,
) -> Result<DestroyOutcome> {
    let recovery_guard = prepared.lock_recovery(location)?;
    let outcome = match confirmation {
        Some(confirmation) => execute_confirmed(host, &prepared, confirmation, poll, progress)?,
        None => execute_bypassed(host, &prepared, poll, progress)?,
    };

    if recovery_guard.is_some() {
        require_absent(host, &prepared.name)?;
        if prepared.connection.is_some() {
            let target = &prepared.unregistration;
            if target.connection(prepared.recovery_runtime_id.as_deref())? != prepared.connection {
                return Err(crate::diagnostics::Error::new(
                    crate::diagnostics::ErrorId::ProtectionStateChanged,
                    crate::msg!("error-relocation-state-changed"),
                ));
            }
            let path = target.paths.connection_file();
            std::fs::remove_file(&path).map_err(|e| {
                crate::paths::PathScope::ProjectPath.unreadable_error(&path, &e.to_string())
            })?;
        }
    }

    // metadataがある場合、project lockを手放してからregistry lockを取る。
    let unregistration = prepared.unregistration();
    drop(prepared);
    let unregistered = match recovery_guard {
        Some(mut guard) => unregistration.remove(&mut guard),
        None => unregister::unregister(location, &unregistration),
    };
    if let Err(error) = unregistered {
        // Sandboxと管理情報の削除は終わっている。結果の文書を出さない経路でも、
        // 後始末で残したものの警告は失わせない。
        for warning in outcome.warnings {
            progress.warn(warning);
        }
        return Err(error);
    }
    Ok(outcome)
}
