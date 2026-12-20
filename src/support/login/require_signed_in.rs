use crate::boundary::host::protocol::SandboxEntry;
use crate::boundary::host::{HostEnvironment, TimeoutClass};
use crate::design::{Fact, ProgressSink, Remediation};
use crate::diagnostics::{Error, ErrorId, Result};
use crate::msg;
use crate::support::daemon;

/// 認証を必要とするread-only commandで、案件選択前にloginを確認する。
///
/// `sbx login`にstatus subcommandはないため、`ls --json`を短いprobeとして使う。
/// probeで読んだ一覧を返す。案件のlockを取るworkflowは、これを使わずにlock取得後に
/// 現在の状態を取り直す。lockもpromptも挟まずに一覧を読むworkflow（`ls`）は、同じ
/// 一覧を読み直さずにこれを使う。
pub fn require_signed_in(
    host: &dyn HostEnvironment,
    progress: &mut dyn ProgressSink,
) -> Result<Vec<SandboxEntry>> {
    progress.step(msg!("progress-inspect-login"));
    daemon::list_with_timeout(host, TimeoutClass::Probe, progress).map_err(explain_timeout)
}

// 応答を待ち切れなかったときだけlogin確認の時間切れを案内する。未知の終了理由は
// loginに結び付けず、sbxの出力と元の診断をそのまま伝える。
fn explain_timeout(mut error: Error) -> Error {
    if let Error::Diagnostics(diagnostics) = &mut error
        && let [diagnostic] = diagnostics.as_mut_slice()
        && diagnostic.id == ErrorId::ExternalCommandTimeout
    {
        diagnostic.id = ErrorId::SbxLoginUnobservable;
        diagnostic
            .facts
            .insert(0, Fact::reason(diagnostic.description.clone()));
        diagnostic.description = msg!("error-sbx-login-unobservable");
        diagnostic.remediation = Some(
            Remediation::text(msg!("remediation-sbx-login-unobservable")).try_run("sbx diagnose"),
        );
    }
    error
}
