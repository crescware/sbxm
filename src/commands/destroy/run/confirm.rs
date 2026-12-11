use crate::diagnostics::Result;
use crate::msg;

use crate::support::protection::{self, ConfirmPrompt, ProtectionConfirmation};

use super::Prepared;

/// 削除して良いことを利用者に確かめる。
///
/// 確認を求めないのは`--force`だけである。Sandboxが元から無い場合も、その「不在」という
/// 観測へ確認を結び付ける。確認から削除までのあいだにSandboxが現れた場合を、
/// fingerprintの不一致として拒否できるようにするためである。
///
/// 対話端末で対象の登録IDの入力を得た場合だけ`ProtectionConfirmation`を返す。
/// 非対話環境、cancel、打ち直しの尽きた不一致では確認を作らずに拒否する。
pub fn confirm(
    prepared: &mut Prepared,
    interactive: bool,
    prompt: &mut dyn ConfirmPrompt,
) -> Result<Option<ProtectionConfirmation>> {
    let Some(snapshot) = prepared.snapshot.take() else {
        return Ok(None);
    };
    let heading = if prepared.missing_path.is_some() {
        msg!(
            "destroy-confirm-missing-prompt",
            project = prepared.plan.project
        )
    } else {
        msg!("destroy-confirm-prompt", project = prepared.plan.project)
    };
    let confirmation =
        protection::confirmation::confirm_interactively(snapshot, interactive, prompt, &heading)?;
    Ok(Some(confirmation))
}
