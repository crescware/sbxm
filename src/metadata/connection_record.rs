use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::design::Fact;
use crate::diagnostics::{Diagnostic, Error, ErrorId, Result};
use crate::msg;
use crate::paths::{self, PRIVATE_DIR_MODE, PRIVATE_FILE_MODE, PathScope, ProjectPaths};
use crate::repository::RepositoryIdentity;

/// A connection to an existing runtime. It carries no provisioning instructions.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionRecord {
    pub project: String,
    pub repository: String,
    pub runtime_id: String,
    pub previous_root: PathBuf,
}

impl ConnectionRecord {
    pub fn new(identity: &RepositoryIdentity, previous_root: &Path, runtime_id: String) -> Self {
        Self {
            project: identity.canonical_id().as_str().to_owned(),
            repository: identity.clone_url().to_owned(),
            previous_root: previous_root.to_owned(),
            runtime_id,
        }
    }

    pub fn exists(paths: &ProjectPaths) -> Result<bool> {
        paths::regular_file_exists(&paths.connection_file(), PathScope::ProjectPath)
    }

    pub fn requires_baseline(paths: &ProjectPaths) -> Error {
        Error::single(
            Diagnostic::new(ErrorId::ProjectIncomplete, msg!("error-connection-only"))
                .fact(Fact::path(&paths::display(paths.root()))),
        )
    }

    pub fn read(paths: &ProjectPaths, identity: &RepositoryIdentity) -> Result<Self> {
        let scope = PathScope::ProjectPath;
        let path = paths.connection_file();
        let failed = |cause: String| scope.unreadable_error(&path, &cause);
        paths::require_owned_directory(paths.root(), scope)?;
        paths::require_private_directory(&paths.sbxm_dir(), PRIVATE_DIR_MODE, scope)?;
        if paths::regular_file_exists(&paths.metadata_file(), scope)? || !Self::exists(paths)? {
            return Err(Self::requires_baseline(paths));
        }
        let flags = rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC;
        let fd = rustix::fs::open(&path, flags, rustix::fs::Mode::empty())
            .map_err(|e| failed(e.to_string()))?;
        let mut file = fs::File::from(fd);
        paths::require_private_file(&file, &path, PRIVATE_FILE_MODE, scope)?;
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|e| failed(e.to_string()))?;
        let record: Self = yaml_serde::from_str(&text).map_err(|e| failed(e.to_string()))?;
        if record.project != identity.canonical_id().as_str()
            || record.repository != identity.clone_url()
            || record.runtime_id.trim().is_empty()
        {
            return Err(Error::new(
                ErrorId::RegistryEntryMismatch,
                msg!("error-relocation-record-mismatch"),
            ));
        }
        Ok(record)
    }

    /// Add only the connection record to a verified host clone's project directory.
    pub fn publish_into_clone(&self, paths: &ProjectPaths) -> Result<()> {
        let scope = PathScope::ProjectPath;
        paths::ensure_private_dir(&paths.sbxm_dir(), PRIVATE_DIR_MODE, scope)?;
        paths::sync_parent_directory(&paths.sbxm_dir())?;
        let path = paths.connection_file();
        let failed = |cause: String| scope.unreadable_error(&path, &cause);
        let mut file =
            tempfile::NamedTempFile::new_in(paths.sbxm_dir()).map_err(|e| failed(e.to_string()))?;
        let text = yaml_serde::to_string(self).map_err(|e| failed(e.to_string()))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.as_file().sync_all())
            .map_err(|e| failed(e.to_string()))?;
        file.persist_noclobber(&path)
            .map_err(|e| failed(e.to_string()))?;
        paths::sync_parent_directory(&path)
    }

    /// Publish the entire directory without replacing even an empty destination directory.
    pub fn publish(
        &self,
        destination: &ProjectPaths,
        parent: &Path,
        identity: &RepositoryIdentity,
    ) -> Result<()> {
        let scope = PathScope::ProjectPath;
        let target = destination.root();
        if paths::directory_exists(target, scope)? {
            // A previous process may have published the record just before registry commit.
            if Self::exists(destination)? && Self::read(destination, identity)? == *self {
                return paths::sync_parent_directory(target);
            }
            return Err(Error::new(
                ErrorId::ProjectIncomplete,
                msg!(
                    "error-relocation-destination",
                    path = paths::display(target)
                ),
            ));
        }
        let failed = |cause: String| scope.unreadable_error(target, &cause);
        let staging = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .prefix(".sbxm-relocate-")
            .tempdir_in(parent)
            .map_err(|e| failed(e.to_string()))?;
        let staged = ProjectPaths::at(staging.path(), identity.canonical_id());
        paths::ensure_private_dir(&staged.sbxm_dir(), PRIVATE_DIR_MODE, scope)?;
        let text = yaml_serde::to_string(self).map_err(|e| failed(e.to_string()))?;
        paths::atomic_create(&staged.connection_file(), &text, PRIVATE_FILE_MODE)?;
        paths::sync_parent_directory(&staged.sbxm_dir())?;
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            staging.path(),
            rustix::fs::CWD,
            target,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(|e| failed(e.to_string()))?;
        let _published = staging.keep();
        paths::sync_parent_directory(target)
    }
}
