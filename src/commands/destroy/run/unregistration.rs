use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::design::{Fact, Remediation};
use crate::diagnostics::{Diagnostic, Error, ErrorId, Result};
use crate::msg;
use crate::paths::{self, PathScope, ProjectPaths};
use crate::project::CanonicalProjectId;
use crate::registry::RegistryEntry;
use crate::repository::RepositoryIdentity;

/// この実行が管理を解いた案件。registry entryを外す条件の観測に使う。
///
/// project lockを手放したあとで判定するため、canonical project IDだけでなく、
/// destroyがcommitした状態を確かめるのに要る情報をまとめて持つ。
#[derive(Debug, Clone)]
pub struct Unregistration {
    pub(super) paths: ProjectPaths,
    pub(super) repository: RepositoryIdentity,
}

impl Unregistration {
    pub(crate) fn canonical_id(&self) -> &CanonicalProjectId {
        self.repository.canonical_id()
    }

    pub(super) fn matches(&self, entry: &RegistryEntry) -> bool {
        entry.project_root() == self.paths.root()
            && entry.repository().same_target(&self.repository)
    }

    /// metadataの不在を確認する。読み取れない場所や既存の不正fileは不在に含めない。
    pub(super) fn missing_path(&self) -> Result<Option<PathBuf>> {
        let scope = PathScope::ProjectPath;
        let root = self.paths.root();
        if !paths::directory_exists(root, scope)? {
            return Ok(Some(root.to_path_buf()));
        }
        paths::require_owned_directory(root, scope)?;
        let path = self.paths.metadata_file();
        if !paths::directory_exists(&self.paths.sbxm_dir(), scope)? {
            return Ok(Some(path));
        }
        match std::fs::symlink_metadata(&path) {
            Ok(_) => Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Some(path)),
            Err(error) => Err(scope.unreadable_error(&path, &error.to_string())),
        }
    }

    pub(super) fn recovery_requires_force(&self, missing_path: Option<&Path>) -> Error {
        let project = self.repository.display_id();
        Error::single(
            Diagnostic::new(
                ErrorId::ProjectIncomplete,
                msg!("error-destroy-missing-metadata", project = project),
            )
            .fact(Fact::path(&paths::display(
                missing_path.unwrap_or(self.paths.root()),
            )))
            .remediation(
                Remediation::text(msg!("remediation-destroy-missing-metadata"))
                    .try_run(format!("sbxm destroy --force {project}")),
            ),
        )
    }
}
