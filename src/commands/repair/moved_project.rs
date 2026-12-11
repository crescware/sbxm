use std::os::unix::fs::MetadataExt;

use crate::diagnostics::Result;
use crate::metadata::{self, ProjectMetadata};
use crate::paths::{self, PRIVATE_DIR_MODE, PathScope, ProjectPaths};
use crate::registry::RegistryEntry;

use super::relocation_target::RelocationTarget;

/// 登録先から移動されたproject directory。
///
/// 登録と一致するmetadataを持つdirectoryは、案件そのものである。接続だけの登録へ
/// 落とさず、registryが指すpathだけを切り替える。host cloneはSandboxへmountされて
/// いないため、pathが変わってもSandboxの側に直すものは無い。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct MovedProject {
    /// 確認したdirectoryと、切り替えるdirectoryが同じものであることの根拠。
    directory: (u64, u64),
    metadata: ProjectMetadata,
}

impl MovedProject {
    /// 復旧先にmetadataが無ければ`None`。別の案件のmetadataは復旧先として受け付けない。
    pub(super) fn inspect(paths: &ProjectPaths, source: &RegistryEntry) -> Result<Option<Self>> {
        let scope = PathScope::ProjectPath;
        let root = paths.root();
        if !paths::directory_exists(root, scope)? {
            return Ok(None);
        }
        paths::require_owned_directory(root, scope)?;
        if !paths::directory_exists(&paths.sbxm_dir(), scope)?
            || !paths::regular_file_exists(&paths.metadata_file(), scope)?
        {
            return Ok(None);
        }
        paths::require_private_directory(&paths.sbxm_dir(), PRIVATE_DIR_MODE, scope)?;
        let Some(metadata) = metadata::load(paths)? else {
            return Ok(None);
        };
        if !metadata.repository.same_target(source.repository()) {
            return Err(RelocationTarget::invalid(root));
        }
        let stat = std::fs::symlink_metadata(root)
            .map_err(|error| scope.unreadable_error(root, &error.to_string()))?;
        Ok(Some(Self {
            directory: (stat.dev(), stat.ino()),
            metadata,
        }))
    }
}
