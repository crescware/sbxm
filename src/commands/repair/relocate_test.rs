use std::path::{Path, PathBuf};

use super::relocate;
use crate::commands::{Context, open, repair};
use crate::design::prompt::{RecordedScreen, ScriptedKeys};
use crate::design::{PromptUi, RenderingPolicy, Ui};
use crate::diagnostics::{Error, ErrorId, ExitCode, Result};
use crate::i18n::Locale;
use crate::metadata::ConnectionRecord;
use crate::paths::ProjectPaths;
use crate::project::ProjectId;
use crate::support::select;
use crate::testing::add_request::{project_of, request};
use crate::testing::outcome::{Checked, Refused, Required};
use crate::testing::prompt::ScriptedPrompt;
use crate::testing::provisioning::{Bench, World};
use crate::testing::scripted_clock::ScriptedClock;

struct Case {
    bench: Bench,
    world: World,
    project: ProjectId,
    old: PathBuf,
    target: PathBuf,
    clock: ScriptedClock,
}

impl Case {
    fn new() -> Checked<Self> {
        let bench = Bench::new()?;
        let world = World::new();
        let request = request("Example-Org/Example-Repo", None, None)?;
        bench.build(&world, &request)?;
        let project = project_of(&request)?;
        let old = ProjectPaths::derive(&bench.parent, &project.canonical())
            .root()
            .to_path_buf();
        std::fs::remove_dir_all(&old)?;
        let target = bench.parent.as_path().join("recovered.project");
        let case = Self {
            bench,
            world,
            project,
            old,
            target,
            clock: ScriptedClock::default(),
        };
        case.runtime("original-id", "running")?;
        Ok(case)
    }

    fn runtime(&self, id: &str, state: &str) -> Checked {
        let rows = self.world.sandboxes.borrow();
        let row = rows.first().required()?;
        let reply = serde_json::json!([{ "name": row.name, "id": id, "status": state, "workspaces": [row.workspace] }]);
        self.world.answering("sbx ls --json", 0, &reply.to_string());
        Ok(())
    }

    fn context(&self, interactive: bool) -> Context<'_> {
        Context {
            location: &self.bench.location,
            workspace_root: self.bench.workspace_root.path(),
            clock: &self.clock,
            locale: Locale::En,
            can_prompt: interactive,
        }
    }

    fn attempt(&self, path: &Path, interactive: bool, answer: usize) -> Result<()> {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ui = Ui::capture(Locale::En, RenderingPolicy::plain(), &mut out, &mut err);
        relocate(
            Some(&self.project),
            path,
            &self.context(interactive),
            &mut ui,
            &self.world,
            &mut ScriptedPrompt::choosing(answer),
        )
    }

    fn command(&self, open: bool) -> Checked<(ExitCode, String)> {
        let policy = RenderingPolicy::plain();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut ui = Ui::capture(Locale::En, policy, &mut stdout, &mut stderr);
        let mut prompt = PromptUi::new(
            Locale::En,
            policy.stderr,
            Box::new(ScriptedKeys::choosing(1)),
            Box::new(RecordedScreen::new()),
        );
        let context = self.context(true);
        let code = if open {
            open::exec(
                &open::Args {
                    project: Some(self.project.clone()),
                    index: Some(0),
                },
                &context,
                &mut ui,
                &self.world,
                &mut prompt,
            )
        } else {
            repair::exec(
                &repair::Args {
                    project: Some(self.project.clone()),
                    relocate_to: Some(self.target.clone()),
                },
                &context,
                &mut ui,
                &self.world,
                &mut prompt,
            )
        };
        drop(ui);
        Ok((code, String::from_utf8(stderr).required()?))
    }

    fn registered(&self) -> Result<select::Candidate> {
        select::find(&self.bench.location, &self.project)
    }
}

#[test]
fn repair_switches_only_the_host_registration_and_open_enters_the_original_worktree() -> Checked {
    let case = Case::new()?;
    let (code, error) = case.command(true)?;
    assert_eq!(code, ExitCode::Failure);
    assert!(error.contains("--relocate-to"), "{error}");
    let mark = case.world.mark();
    let (code, error) = case.command(false)?;
    assert_eq!(code, ExitCode::Success, "{error}");
    let registered = case.registered()?;
    assert_eq!(registered.paths.root(), case.target.canonicalize()?);
    assert!(!case.old.exists());
    assert!(!registered.paths.metadata_file().exists());
    assert!(!registered.paths.dockerfile().exists());
    let (code, error) = case.command(true)?;
    assert_eq!(code, ExitCode::Success, "{error}");
    let calls = case.world.since(mark);
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("ssh -t ") && call.contains("example-repo.tree-0")),
        "{calls:?}"
    );
    for mutation in [
        "worktree add",
        "git clone",
        "docker build",
        "sbx create",
        "sbx rm",
    ] {
        assert!(
            !calls.iter().any(|call| call.contains(mutation)),
            "{mutation}"
        );
    }
    assert!(
        registered
            .reload()
            .refused()?
            .contains_id(ErrorId::ProjectIncomplete)
    );
    case.runtime("replacement-id", "running")?;
    let mark = case.world.mark();
    assert_eq!(case.command(true)?.0, ExitCode::Failure);
    assert!(
        !case
            .world
            .since(mark)
            .iter()
            .any(|s| s.starts_with("ssh -t "))
    );
    Ok(())
}

#[test]
fn relocation_refuses_collisions_and_unconfirmed_or_unverifiable_changes() -> Checked {
    let case = Case::new()?;
    assert_eq!(case.attempt(&case.target, true, 0), Err(Error::Canceled));
    assert!(case.attempt(&case.target, false, 1).is_err());
    assert!(case.attempt(&case.old, true, 1).is_err());
    std::fs::create_dir(&case.target)?;
    assert!(case.attempt(&case.target, true, 1).is_err());
    let managed = case.target.join(".sbxm");
    std::fs::create_dir(&managed)?;
    std::fs::write(managed.join("project.yaml"), b"belongs to another project")?;
    assert!(case.attempt(&case.target.join("nested"), true, 1).is_err());
    assert_eq!(
        std::fs::read(managed.join("project.yaml"))?,
        b"belongs to another project"
    );
    let fresh = case.bench.parent.as_path().join("another.project");
    case.runtime("", "running")?;
    assert!(case.attempt(&fresh, true, 1).is_err());
    case.runtime("original-id", "stopped")?;
    assert!(
        case.attempt(&fresh, true, 1)
            .refused()?
            .contains_id(ErrorId::SandboxNotRunning)
    );
    std::fs::create_dir(&case.old)?;
    assert!(case.attempt(&fresh, true, 1).is_err());
    assert_eq!(case.registered()?.paths.root(), case.old);
    assert!(!fresh.exists());
    Ok(())
}

#[test]
fn interrupted_registry_switch_resumes_only_for_the_identical_connection_record() -> Checked {
    let case = Case::new()?;
    let candidate = case.registered()?;
    let paths = ProjectPaths::at(&case.target, &case.project.canonical());
    let record = ConnectionRecord::new(&candidate.repository, &case.old, "original-id".to_owned());
    record.publish(&paths, case.bench.parent.as_path(), &candidate.repository)?;
    case.runtime("other-id", "running")?;
    assert!(case.attempt(&case.target, true, 1).is_err());
    assert_eq!(case.registered()?.paths.root(), case.old);
    case.runtime("original-id", "running")?;
    case.attempt(&case.target, true, 1)?;
    assert_eq!(case.registered()?.paths.root(), case.target.canonicalize()?);
    assert!(!case.old.exists());
    Ok(())
}

#[test]
fn relocation_rechecks_the_approved_worktrees_before_creating_any_directory() -> Checked {
    let case = Case::new()?;
    case.world.change_after("worktree list", |world| {
        world.worktrees.borrow_mut().clear();
    });
    let error = case.attempt(&case.target, true, 1).refused()?;
    assert!(error.contains_id(ErrorId::RegistryEntryMismatch));
    assert_eq!(case.registered()?.paths.root(), case.old);
    assert!(!case.target.exists());
    Ok(())
}

#[test]
fn destroy_protects_a_replacement_and_can_unregister_an_absent_recovered_sandbox() -> Checked {
    use crate::commands::destroy;
    use std::os::unix::fs::PermissionsExt;
    let case = Case::new()?;
    case.attempt(&case.target, true, 1)?;
    let candidate = case.registered()?;
    let destroy = || {
        let policy = RenderingPolicy::plain();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut ui = Ui::capture(Locale::En, policy, &mut stdout, &mut stderr);
        let mut prompt = PromptUi::new(
            Locale::En,
            policy.stderr,
            Box::new(ScriptedKeys::canceling()),
            Box::new(RecordedScreen::new()),
        );
        destroy::exec(
            &destroy::Args {
                project: Some(case.project.clone()),
                force: true,
            },
            &case.context(false),
            &mut ui,
            &case.world,
            &mut prompt,
        )
    };
    case.runtime("replacement-id", "running")?;
    let mark = case.world.mark();
    assert_eq!(destroy(), ExitCode::Failure);
    assert!(candidate.paths.connection_file().is_file());
    case.world.answering("sbx ls --json", 0, "[]");
    let directory = candidate.paths.sbxm_dir();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))?;
    let failed = destroy();
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    assert_eq!(failed, ExitCode::Failure);
    assert!(case.registered()?.paths.connection_file().is_file());
    assert_eq!(destroy(), ExitCode::Success);
    assert!(case.registered().is_err());
    assert!(!candidate.paths.connection_file().exists());
    assert!(
        !case
            .world
            .since(mark)
            .iter()
            .any(|s| s.contains("sandbox/remove") || s.contains("sbx rm"))
    );
    Ok(())
}

#[test]
fn conflicting_or_invalid_recovery_files_do_not_fall_through_to_provisioning() -> Checked {
    let case = Case::new()?;
    case.attempt(&case.target, true, 1)?;
    let candidate = case.registered()?;
    let path = candidate.paths.connection_file();
    let valid = std::fs::read_to_string(&path)?;
    std::fs::write(candidate.paths.metadata_file(), "version: 1\n")?;
    assert_eq!(case.command(true)?.0, ExitCode::Failure);
    std::fs::remove_file(candidate.paths.metadata_file())?;
    let mark = case.world.mark();
    for invalid in [
        "runtime_id: [".to_owned(),
        valid.replace("original-id", ""),
        valid.replace("example-org/example-repo", "other/repo"),
    ] {
        std::fs::write(&path, invalid)?;
        assert_eq!(case.command(true)?.0, ExitCode::Failure);
    }
    assert!(
        !case
            .world
            .since(mark)
            .iter()
            .any(|call| call.starts_with("ssh -t ") || call.contains("sbx create"))
    );
    Ok(())
}

#[test]
fn relocation_never_replaces_a_directory_created_after_the_preview() -> Checked {
    let case = Case::new()?;
    let destination = case.target.clone();
    // Create the directory during the second worktree inspection, after confirmation.
    case.world.change_after("worktree list", move |world| {
        let destination = destination.clone();
        world.mutate_before("worktree list", move || {
            assert!(std::fs::create_dir(&destination).is_ok());
        });
    });
    assert!(
        case.attempt(&case.target, true, 1)
            .refused()?
            .contains_id(ErrorId::ProjectIncomplete)
    );
    assert_eq!(case.target.read_dir()?.count(), 0);
    assert_eq!(case.registered()?.paths.root(), case.old);
    Ok(())
}

#[test]
fn a_recovered_connection_rechecks_its_runtime_during_interactive_ssh_repair() -> Checked {
    let case = Case::new()?;
    case.attempt(&case.target, true, 1)?;
    let inventory = case.world.answer.borrow().clone();
    case.world.change_before("ssh -G", move |world| {
        world.succeeding_silently("ssh -G");
        let inventory = inventory.clone();
        world.change_before("settings get feature.ssh", move |world| {
            *world.answer.borrow_mut() = inventory.clone();
        });
    });
    let (code, error) = case.command(true)?;
    assert_eq!(code, ExitCode::Success, "{error}");
    assert!(error.contains("sbx setup ssh"), "{error}");
    Ok(())
}

#[test]
fn unregister_keeps_a_connection_record_changed_after_the_absence_check() -> Checked {
    use crate::commands::destroy::{Selection, run};
    use crate::design::SilentProgress;
    use crate::support::inventory::Poll;

    let case = Case::new()?;
    case.attempt(&case.target, true, 1)?;
    let connection = case.registered()?.paths.connection_file();
    let replacement = std::fs::read_to_string(&connection)?.replace("original-id", "replacement");
    case.world.answering("sbx ls --json", 0, "[]");
    let prepared = run::prepare(
        Selection {
            location: &case.bench.location,
            requested: Some(&case.project),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        true,
        &case.world,
        case.bench.workspace_root.path(),
        Poll::standard(&case.clock),
        &mut SilentProgress,
    )?;
    case.world.mutate_before("sbx ls --json", move || {
        assert!(std::fs::write(&connection, &replacement).is_ok());
    });
    let failure = run::execute(
        &case.bench.location,
        &case.world,
        prepared,
        None,
        Poll::standard(&case.clock),
        &mut SilentProgress,
    )
    .refused()?;
    assert!(failure.contains_id(ErrorId::ProtectionStateChanged));
    assert!(case.registered()?.paths.connection_file().is_file());
    Ok(())
}
