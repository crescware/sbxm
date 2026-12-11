use std::path::Path;

use crate::boundary::host::{HostEnvironment, TimeoutClass};
use crate::design::text::shell_word;
use crate::design::{ProgressSink, Remediation};
use crate::diagnostics::{Diagnostic, Error, ErrorId, Result};
use crate::msg;
use crate::paths::{self, PathScope, ProjectPaths};
use crate::registry::RegistryEntry;
use crate::support::{daemon, inventory};

/// Check before prompts and again under the registry lock. Never probe Docker while holding the lock.
pub(super) fn require_add_location(
    entry: &RegistryEntry,
    requested: &ProjectPaths,
    runtime: Option<(&dyn HostEnvironment, &Path, &mut dyn ProgressSink)>,
) -> Result<()> {
    if entry.project_root() == requested.root() {
        return Ok(());
    }
    let project = entry.repository().display_id();
    let diagnostic = Diagnostic::new(
        ErrorId::ProjectRegisteredElsewhere,
        msg!(
            "error-add-registered-elsewhere",
            project = project,
            requested = paths::display(requested.root()),
            registered = paths::display(entry.project_root())
        ),
    );
    let guidance = match (
        paths::directory_exists(entry.project_root(), PathScope::ProjectPath),
        runtime,
    ) {
        (Ok(true), _) => Remediation::text(msg!("remediation-add-location-existing"))
            .try_run(format!("sbxm status {project}")),
        (Ok(false), Some((host, workspace, progress))) => {
            progress.step(msg!("progress-inspect-sandbox"));
            let state = daemon::list_with_timeout(host, TimeoutClass::SandboxLifecycle, progress)
                .and_then(|entries| {
                    inventory::state_by_name(&entries, &entry.sandbox_name(), workspace)
                });
            match state {
                Ok(inventory::ProjectState::NotCreated) => {
                    Remediation::text(msg!("remediation-add-location-absent"))
                        .try_run(format!("sbxm destroy {project}"))
                }
                Ok(_) => {
                    Remediation::text(msg!("remediation-add-location-repair")).try_run(format!(
                        "sbxm repair {project} --relocate-to {}",
                        shell_word(&paths::display(requested.root()))
                    ))
                }
                Err(error) => return Err(combine(diagnostic, error)),
            }
        }
        (Err(error), _) => return Err(combine(diagnostic, error)),
        (Ok(false), None) => Remediation::text(msg!("remediation-add-location-recheck"))
            .try_run(format!("sbxm add {}", entry.repository().add_arguments())),
    };
    Err(Error::single(diagnostic.remediation(guidance)))
}

fn combine(conflict: Diagnostic, cause: Error) -> Error {
    match cause {
        Error::Diagnostics(mut diagnostics) => {
            diagnostics.insert(0, conflict);
            Error::Diagnostics(diagnostics)
        }
        Error::Canceled => Error::Canceled,
    }
}

#[cfg(test)]
#[path = "require_add_location_test.rs"]
mod require_add_location_test;
