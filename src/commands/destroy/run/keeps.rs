use crate::msg;
use crate::paths::{self, ProjectPaths};
use crate::repository::RepositoryIdentity;

use super::Target;

/// 保持対象。
///
/// hostにあるrepositoryを登録した案件では、登録したそのrepositoryを残す。
pub(super) fn keeps(
    paths: &ProjectPaths,
    repository: &RepositoryIdentity,
    has_metadata: bool,
) -> Vec<Target> {
    let host_repository = repository
        .host_path()
        .map_or_else(|| paths.host_clone(), std::path::Path::to_path_buf);
    vec![
        Target::Path(paths::display(&host_repository)),
        Target::Path(paths::display(&paths.dockerfile())),
        Target::Described(msg!("destroy-target-host-images")),
        Target::Described(if has_metadata && repository.uses_github_token() {
            msg!("destroy-target-secrets")
        } else {
            msg!("destroy-target-all-secrets")
        }),
    ]
}
