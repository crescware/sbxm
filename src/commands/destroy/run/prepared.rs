use std::path::PathBuf;

use crate::config::ConfigLocation;
use crate::design::{Fact, Warning};
use crate::diagnostics::{Diagnostic, Error, ErrorId, Result};
use crate::msg;
use crate::paths::{self, ExclusiveLock};
use crate::project::SandboxName;
use crate::registry::RegistryGuard;

use crate::support::inventory::ProjectState;
use crate::support::protection::ProtectionSnapshot;
use crate::support::select::{self};

use super::{DestroyPlan, Unregistration};

/// lockを保持したまま確認を挟むための状態。
#[derive(Debug)]
pub struct Prepared {
    pub plan: DestroyPlan,
    /// 削除を終えたあとに示す再登録command。
    pub(super) re_register: String,
    pub(super) unregistration: Unregistration,
    pub(super) name: SandboxName,
    pub(super) state: ProjectState,
    /// metadataの無い案件をforceで削除するとき、最初に照合したSandboxの個体。
    pub(super) connection: Option<crate::metadata::ConnectionRecord>,
    pub(super) recovery_runtime_id: Option<String>,
    /// 中立workspace directoryを置くhost側のroot。
    ///
    /// 削除直前の観測は、`prepare`が最初に観測したときと同じrootを見る必要がある。
    /// 両者が別のrootを見ると、同じ状態でもfingerprintが食い違いうる。
    pub(super) workspace_root: PathBuf,
    pub(super) missing_path: Option<PathBuf>,
    /// metadataが無い案件は、確認後にregistry lockの下で状態を確かめ直す。
    pub(super) locked: Option<select::Locked>,
    /// 最初に観測した状態指紋。`confirm`が明示確認と引き換えに`take`で消費する。
    ///
    /// `--force`の場合だけ`None`のままであり、`confirm`は確認を求めない。Sandboxが
    /// そもそも無い場合も、その「不在」を観測した`ProtectionSnapshot`を持つ。
    pub(super) snapshot: Option<ProtectionSnapshot>,
    /// 最終protection inspectからsandbox remove完了まで保持するexclusive session lease。
    ///
    /// `--force`は保護ゲートと同様にこのleaseも意図的に迂回するため`None`になる。
    /// 読まれることはなく、`Prepared`が破棄されるときのdropだけが意味を持つ。
    pub(super) _session_lease: Option<ExclusiveLock>,
}

impl Prepared {
    /// metadataが無い案件では、addによる再登録を除外できるようregistry lockを取る。
    /// 確認を待つ間はlockを持たず、取得してから登録とmetadataの不在を確かめ直す。
    pub(super) fn lock_recovery(&self, location: &ConfigLocation) -> Result<Option<RegistryGuard>> {
        if self.locked.is_some() {
            return Ok(None);
        }
        let target = &self.unregistration;
        let guard = RegistryGuard::acquire(location)?;
        if !guard
            .registry()
            .find(target.canonical_id())
            .is_some_and(|entry| target.matches(entry))
            || target.missing_path()? != self.missing_path
            || target.connection(self.recovery_runtime_id.as_deref())? != self.connection
        {
            return Err(Error::single(
                Diagnostic::new(
                    ErrorId::ProtectionStateChanged,
                    msg!(
                        "error-destroy-registration-changed",
                        project = self.plan.project
                    ),
                )
                .remediation(msg!("remediation-protection-state-changed")),
            ));
        }
        Ok(Some(guard))
    }

    pub fn missing_warning(&self) -> Option<Warning> {
        let path = self.missing_path.as_deref()?;
        let message = if path == self.unregistration.paths.root() {
            msg!("destroy-missing-directory-warning")
        } else {
            msg!("destroy-missing-metadata-warning")
        };
        Some(Warning::text(message).fact(Fact::path(&paths::display(path))))
    }

    /// 管理解除後にregistryから外す案件。
    pub fn unregistration(&self) -> Unregistration {
        self.unregistration.clone()
    }
}
