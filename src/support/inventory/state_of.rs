use std::path::Path;

use super::{ProjectState, state_by_name};
use crate::boundary::host::protocol::SandboxEntry;
use crate::diagnostics::Result;
use crate::metadata::ProjectMetadata;

/// 1案件の現在の状態を、取得済みの一覧から決める。
///
/// 一覧全体が成立している必要はない。対象と無関係な案件の破損によって、この案件の
/// 状態が読めなくなることを避ける。対応が矛盾する場合は、正常な状態として返さない。
pub fn state_of(
    entries: &[SandboxEntry],
    metadata: &ProjectMetadata,
    workspace_root: &Path,
) -> Result<ProjectState> {
    state_by_name(entries, &metadata.sandbox_name(), workspace_root)
}
