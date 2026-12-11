use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::boundary::host::HostEnvironment;
use crate::commands::add::HostClone;
use crate::design::ProgressSink;
use crate::diagnostics::{Error, ErrorId, Result};
use crate::metadata::ConnectionRecord;
use crate::msg;
use crate::paths::{self, PRIVATE_DIR_MODE, PathScope, ProjectPaths};
use crate::registry::RegistryEntry;

/// A confirmed existing directory and clone must still be the same directories at commit.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RelocationTarget {
    Missing,
    Clone {
        id: [(u64, u64); 2],
    },
    Published {
        runtime: String,
        clone: Option<[(u64, u64); 2]>,
    },
}

impl RelocationTarget {
    pub(super) fn invalid(path: &Path) -> Error {
        Error::new(
            ErrorId::ProjectIncomplete,
            msg!("error-relocation-destination", path = paths::display(path)),
        )
    }

    pub(super) fn inspect(
        paths: &ProjectPaths,
        source: &RegistryEntry,
        host: &dyn HostEnvironment,
        progress: &mut dyn ProgressSink,
    ) -> Result<Self> {
        let scope = PathScope::ProjectPath;
        if !paths::directory_exists(paths.root(), scope)? {
            return Ok(Self::Missing);
        }
        paths::require_owned_directory(paths.root(), scope)?;
        if paths::directory_exists(&paths.sbxm_dir(), scope)? {
            paths::require_private_directory(&paths.sbxm_dir(), PRIVATE_DIR_MODE, scope)?;
        }
        if paths::regular_file_exists(&paths.metadata_file(), scope)? {
            return Err(Self::invalid(paths.root()));
        }
        let clone = paths.host_clone();
        let id = if paths::directory_exists(&clone, scope)? {
            paths::require_owned_directory(&clone, scope)?;
            HostClone::verify(host, paths, source.repository(), progress)?;
            Some([directory_id(paths.root())?, directory_id(&clone)?])
        } else {
            None
        };
        if ConnectionRecord::exists(paths)? {
            let record = ConnectionRecord::read(paths, source.repository())?;
            if record.previous_root != source.project_root() {
                return Err(Self::invalid(paths.root()));
            }
            return Ok(Self::Published {
                runtime: record.runtime_id,
                clone: id,
            });
        }
        id.map(|id| Self::Clone { id })
            .ok_or_else(|| Self::invalid(paths.root()))
    }

    pub(super) fn runtime_id(&self) -> Option<&str> {
        match self {
            Self::Published { runtime, .. } => Some(runtime),
            _ => None,
        }
    }

    pub(super) fn clone_id(&self) -> Option<[(u64, u64); 2]> {
        match self {
            Self::Clone { id } => Some(*id),
            Self::Published { clone, .. } => *clone,
            Self::Missing => None,
        }
    }
}

fn directory_id(path: &Path) -> Result<(u64, u64)> {
    let stat = std::fs::symlink_metadata(path)
        .map_err(|e| PathScope::ProjectPath.unreadable_error(path, &e.to_string()))?;
    Ok((stat.dev(), stat.ino()))
}
