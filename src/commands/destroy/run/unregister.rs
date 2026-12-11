use crate::config::ConfigLocation;
use crate::design::Remediation;
use crate::diagnostics::{Diagnostic, Error, ErrorId, Result};
use crate::metadata::{self};
use crate::msg;
use crate::paths::{self, PathScope};
use crate::registry::{RegistryEntry, RegistryGuard};

use super::Unregistration;

/// 管理解除の最後に、対応するregistry entryだけを削除する。
///
/// registry entryを先に消して案件を発見不能にしない。project lockを手放したあとで
/// 短時間だけregistry lockを取るため、2つのlockを同時には保持しない。
///
/// どちらのlockも持たない隙間に、同じ案件の`add`が登録をやり直していることがある。
/// canonical project IDの一致だけを根拠にentryを消さず、この実行がcommitした管理解除が
/// registry lockの下でも維持されていることを確かめる。再登録を観測したentryは、
/// 消さずに管理解除が完了しなかったことを報告する。
pub fn unregister(location: &ConfigLocation, unregistration: &Unregistration) -> Result<()> {
    unregistration.remove(&mut RegistryGuard::acquire(location)?)
}

impl Unregistration {
    pub(super) fn remove(&self, guard: &mut RegistryGuard) -> Result<()> {
        let canonical = self.canonical_id();
        let Some(entry) = guard.registry().find(canonical) else {
            return Ok(());
        };
        if !still_unmanaged(entry, self)? {
            return Err(registered_again(entry));
        }
        guard.remove(canonical)
    }
}

/// この実行が解いた管理が、registry lockの下でも維持されているか。
///
/// 別のrootや別のclone URLへ登録し直されたentryは、この実行が消したentryではない。
/// metadataが戻っていれば案件は再び管理下にあり、entryは新しい登録意図を指している。
/// 観測できなければ、維持されていると推測しない。
fn still_unmanaged(entry: &RegistryEntry, unregistration: &Unregistration) -> Result<bool> {
    if !unregistration.matches(entry) {
        return Ok(false);
    }
    let root = unregistration.paths.root();
    match std::fs::symlink_metadata(root) {
        // rootごと無くなっていれば、再登録は起きていない。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(PathScope::ProjectPath.unreadable_error(root, &error.to_string())),
        Ok(_) => {}
    }
    paths::require_owned_directory(root, PathScope::ProjectPath)?;
    Ok(metadata::load(&unregistration.paths)?.is_none())
}

/// 管理を解いているあいだに登録し直された案件を、entryを残したまま報告する。
///
/// この時点でSandboxと元のmetadataの削除は終わっている。何も起きなかったと読まれない
/// よう、終わった削除と残した登録の両方を示す。
fn registered_again(entry: &RegistryEntry) -> Error {
    let project = entry.repository().display_id();
    Error::single(
        Diagnostic::new(
            ErrorId::ProjectRegisteredAgain,
            msg!(
                "error-project-registered-again",
                project = project,
                path = paths::display(entry.project_root())
            ),
        )
        .remediation(
            Remediation::text(msg!("remediation-project-registered-again"))
                .try_run(format!("sbxm status {project}")),
        ),
    )
}
