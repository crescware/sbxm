use std::path::{Path, PathBuf};

use crate::boundary::host::HostEnvironment;
use crate::commands::Context;
use crate::design::{Document, Inline, Ui};
use crate::diagnostics::{Error, ErrorId, Result};
use crate::metadata::ConnectionRecord;
use crate::msg;
use crate::paths::{self, PathScope, ProjectPaths};
use crate::project::ProjectId;
use crate::registry::{self, Index, RegistryEntry, RegistryGuard};
use crate::support::Connection;
use crate::support::select::{self, ProjectPrompt};

/// Recover only the connection information that can be verified from the existing runtime.
pub(super) fn relocate(
    project: Option<&ProjectId>,
    declared: &Path,
    context: &Context,
    ui: &mut Ui,
    host: &dyn HostEnvironment,
    prompt: &mut dyn ProjectPrompt,
) -> Result<()> {
    let candidate = select::one(
        context.location,
        project,
        &msg!("select-repair-heading"),
        prompt,
    )?;
    let source = RegistryEntry::new(candidate.paths.root(), candidate.repository)?;
    let destination = resolve(declared)?;
    let registry = registry::load(context.location)?;
    validate(&registry, &source, &destination, context)?;
    let identity = source.repository();
    let target = ProjectPaths::at(&destination, source.canonical_id());
    let observed = Connection::inspect(host, context.workspace_root, identity, None, false, ui)?;
    let record =
        ConnectionRecord::new(identity, source.project_root(), observed.runtime_id.clone());
    if paths::directory_exists(&destination, PathScope::ProjectPath)?
        && !(ConnectionRecord::exists(&target)?
            && ConnectionRecord::read(&target, identity)? == record)
    {
        return Err(invalid_target(&destination));
    }

    let project = identity.display_id();
    ui.stderr(
        &Document::new()
            .note(msg!(
                "repair-relocate-plan",
                project = project,
                sandbox = source.sandbox_name(),
                runtime = record.runtime_id,
                path = paths::display(&destination)
            ))
            .lines(
                Some(msg!("open-worktrees-heading")),
                observed
                    .worktrees
                    .values()
                    .map(Inline::path)
                    .map(Into::into)
                    .collect(),
            ),
    );
    if !context.can_prompt {
        return Err(Error::new(
            ErrorId::ProjectIncomplete,
            msg!("error-relocation-terminal"),
        ));
    }
    let canceled = select::chooses_first(
        prompt,
        &msg!("prompt-relocate-heading"),
        "prompt-relocate-cancel",
        "prompt-relocate-accept",
        ui.locale(),
    );
    ui.note_prompt_output();
    if canceled? {
        return Err(Error::Canceled);
    }

    let mut guard = RegistryGuard::acquire(context.location)?;
    validate(guard.registry(), &source, &destination, context)?;
    let checked = Connection::inspect(
        host,
        context.workspace_root,
        identity,
        Some(&record.runtime_id),
        false,
        ui,
    )?;
    if checked != observed {
        return Err(changed());
    }

    let parent = destination
        .parent()
        .ok_or_else(|| invalid_target(&destination))?;
    record.publish(&target, parent, identity)?;
    validate(guard.registry(), &source, &destination, context)?;
    if ConnectionRecord::read(&target, identity)? != record {
        return Err(changed());
    }
    Connection::runtime(
        host,
        &source.sandbox_name(),
        context.workspace_root,
        Some(&record.runtime_id),
    )?;
    guard.relocate(&source, &destination)?;
    let index = checked
        .worktrees
        .first_key_value()
        .map_or_else(String::new, |(index, _)| format!(" -i {index}"));
    ui.stdout(
        &Document::new()
            .summary(msg!(
                "repair-relocate-done",
                project = project,
                path = paths::display(&destination)
            ))
            .try_command(format!("sbxm open {project}{index}")),
    );
    Ok(())
}

fn resolve(declared: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(declared)
        .map_err(|e| PathScope::ProjectPath.unreadable_error(declared, &e.to_string()))?;
    let name = path.file_name().ok_or_else(|| invalid_target(declared))?;
    let parent = path.parent().ok_or_else(|| invalid_target(declared))?;
    let real = parent
        .canonicalize()
        .map_err(|e| PathScope::ProjectPath.unreadable_error(parent, &e.to_string()))?;
    Ok(real.join(name))
}

fn validate(
    registry: &Index,
    source: &RegistryEntry,
    destination: &Path,
    context: &Context,
) -> Result<()> {
    if registry.find(source.canonical_id()) != Some(source) || resolve(destination)? != destination
    {
        return Err(changed());
    }
    let scope = PathScope::ProjectPath;
    if paths::directory_exists(source.project_root(), scope)? {
        return Err(Error::new(
            ErrorId::ProjectIncomplete,
            msg!(
                "error-relocation-source",
                path = paths::display(source.project_root())
            ),
        ));
    }
    let overlaps = |p: &Path| destination.starts_with(p) || p.starts_with(destination);
    if registry
        .entries()
        .iter()
        .any(|entry| overlaps(&paths::real_path(entry.project_root())))
        || overlaps(&paths::real_path(context.workspace_root))
        || overlaps(&paths::real_path(&context.location.dir()))
    {
        return Err(invalid_target(destination));
    }
    for parent in destination.ancestors().skip(1) {
        let ancestor = ProjectPaths::at(parent, source.canonical_id());
        if paths::directory_exists(&ancestor.sbxm_dir(), scope)?
            && (paths::regular_file_exists(&ancestor.metadata_file(), scope)?
                || ConnectionRecord::exists(&ancestor)?)
        {
            return Err(invalid_target(destination));
        }
    }
    Ok(())
}

fn invalid_target(path: &Path) -> Error {
    Error::new(
        ErrorId::ProjectIncomplete,
        msg!("error-relocation-destination", path = paths::display(path)),
    )
}

fn changed() -> Error {
    Error::new(
        ErrorId::RegistryEntryMismatch,
        msg!("error-relocation-state-changed"),
    )
}

#[cfg(test)]
#[path = "relocate_test.rs"]
mod relocate_test;
