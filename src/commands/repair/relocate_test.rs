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
        let case = Self::built()?;
        std::fs::remove_dir_all(&case.old)?;
        Ok(case)
    }

    /// 登録先を消さず、利用者が復旧先へ移動した状態。
    fn moved() -> Checked<Self> {
        let case = Self::built()?;
        std::fs::rename(&case.old, &case.target)?;
        Ok(case)
    }

    fn built() -> Checked<Self> {
        let bench = Bench::new()?;
        let world = World::new();
        let request = request("Example-Org/Example-Repo", None, None)?;
        bench.build(&world, &request)?;
        let project = project_of(&request)?;
        let old = ProjectPaths::derive(&bench.parent, &project.canonical())
            .root()
            .to_path_buf();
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

    fn listing(&self, id: &str, state: &str) -> Checked<String> {
        let rows = self.world.sandboxes.borrow();
        let row = rows.first().required()?;
        let reply = serde_json::json!([{ "name": row.name, "id": id, "status": state, "workspaces": [row.workspace] }]);
        Ok(reply.to_string())
    }

    fn runtime(&self, id: &str, state: &str) -> Checked {
        self.world
            .answering("sbx ls --json", 0, &self.listing(id, state)?);
        Ok(())
    }

    fn stopped_until_started(&self, resulting_id: &str) -> Checked {
        self.world.stopped();
        self.runtime("original-id", "stopped")?;
        let running = self.listing(resulting_id, "running")?;
        self.world.change_after("-- /bin/true", move |world| {
            world.answering("sbx ls --json", 0, &running);
        });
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

#[test]
fn repair_starts_the_stopped_sandbox_and_open_enters_the_original_worktree() -> Checked {
    let case = Case::new()?;
    case.stopped_until_started("original-id")?;
    // The neutral mount may have been cleaned up while the sandbox was stopped.
    let workspace = PathBuf::from(&case.world.sandboxes.borrow().first().required()?.workspace);
    std::fs::remove_dir(&workspace)?;
    let mark = case.world.mark();
    let (code, stderr) = case.command(false)?;
    assert_eq!(code, ExitCode::Success, "{stderr}");
    assert!(workspace.is_dir());
    assert!(!case.old.exists());
    let calls = case.world.since(mark);
    let starts: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.ends_with(" -- /bin/true"))
        .collect();
    assert_eq!(starts.len(), 1, "{calls:?}");
    let probe = calls
        .iter()
        .position(|call| call.ends_with(" -- printenv SSH_AUTH_SOCK"))
        .required()?;
    assert!(
        calls[starts[0].0 + 1..probe]
            .iter()
            .any(|call| call == "sbx ls --json")
    );
    assert_eq!(case.command(true)?.0, ExitCode::Success);
    assert!(
        case.world
            .since(mark)
            .iter()
            .any(|call| call.starts_with("ssh -t ") && call.contains("example-repo.tree-0"))
    );
    Ok(())
}

#[test]
fn repair_preserves_registration_when_starting_fails_or_the_instance_changes() -> Checked {
    let case = Case::new()?;
    case.stopped_until_started("replacement-id")?;
    let mark = case.world.mark();
    assert!(
        case.attempt(&case.target, true, 1)
            .refused()?
            .contains_id(ErrorId::SandboxUnusable)
    );
    assert!(
        case.world
            .since(mark)
            .iter()
            .any(|s| s.ends_with(" -- /bin/true"))
    );
    case.runtime("original-id", "stopped")?;
    assert!(
        case.attempt(&case.target, true, 1)
            .refused()?
            .contains_id(ErrorId::SandboxNotRunning)
    );
    case.world.change_before("-- /bin/true", |world| {
        world.failing("-- /bin/true");
    });
    assert!(case.attempt(&case.target, true, 1).is_err());
    assert!(
        !case
            .world
            .since(mark)
            .iter()
            .any(|s| s.contains("worktree list") || s.contains("printenv SSH_AUTH_SOCK"))
    );
    assert_eq!(case.registered()?.paths.root(), case.old);
    assert!(!case.target.exists());
    Ok(())
}

#[test]
fn a_preview_that_cannot_be_confirmed_does_not_start_the_sandbox() -> Checked {
    let case = Case::new()?;
    case.stopped_until_started("original-id")?;
    let mark = case.world.mark();
    assert!(case.attempt(&case.target, false, 1).is_err());
    std::fs::create_dir(&case.target)?;
    assert!(case.attempt(&case.target, true, 1).is_err());
    assert!(
        !case
            .world
            .since(mark)
            .iter()
            .any(|s| s.contains("sbx exec"))
    );
    assert_eq!(case.registered()?.paths.root(), case.old);
    let other = case.bench.parent.as_path().join("other.project");
    assert_eq!(case.attempt(&other, true, 0), Err(Error::Canceled));
    assert!(case.world.sandboxes.borrow().first().required()?.running);
    assert!(!other.exists());
    Ok(())
}

#[test]
fn repair_adopts_the_verified_clone_and_preserves_host_work_and_sandbox_worktree_zero() -> Checked {
    use crate::paths::{self, PRIVATE_DIR_MODE, PathScope};
    for has_management_dir in [false, true] {
        let case = Case::new()?;
        let paths = ProjectPaths::at(&case.target, &case.project.canonical());
        std::fs::create_dir_all(paths.host_clone().join(".git"))?;
        let work = paths.host_clone().join("unfinished.txt");
        std::fs::write(&work, b"local changes")?;
        if has_management_dir {
            paths::ensure_private_dir(&paths.sbxm_dir(), PRIVATE_DIR_MODE, PathScope::ProjectPath)?;
            std::fs::create_dir(paths.sbxm_dir().join(".snapshot"))?;
            std::fs::write(
                paths.sbxm_dir().join(".snapshot/input"),
                b"snapshot contents",
            )?;
            std::fs::write(paths.dockerfile(), b"custom Dockerfile")?;
            paths::atomic_create(
                &paths.sbxm_dir().join("session.lock"),
                "existing lock",
                paths::PRIVATE_FILE_MODE,
            )?;
        }
        assert_eq!(case.attempt(&case.target, true, 0), Err(Error::Canceled));
        assert!(!paths.connection_file().exists());
        assert_eq!(paths.sbxm_dir().exists(), has_management_dir);
        case.stopped_until_started("original-id")?;
        let (code, error) = case.command(false)?;
        assert_eq!(code, ExitCode::Success, "{error}");
        assert_eq!(case.registered()?.paths.root(), case.target.canonicalize()?);
        assert!(!case.old.exists());
        assert_eq!(std::fs::read(work)?, b"local changes");
        if has_management_dir {
            assert_eq!(
                std::fs::read(paths.sbxm_dir().join(".snapshot/input"))?,
                b"snapshot contents"
            );
            assert_eq!(std::fs::read(paths.dockerfile())?, b"custom Dockerfile");
            assert_eq!(
                std::fs::read(paths.sbxm_dir().join("session.lock"))?,
                b"existing lock"
            );
        }
        assert!(!paths.metadata_file().exists());
        let mark = case.world.mark();
        let (code, error) = case.command(true)?;
        assert_eq!(code, ExitCode::Success, "{error}");
        assert!(
            case.world
                .since(mark)
                .iter()
                .any(|s| s.starts_with("ssh -t ") && s.contains("example-repo.tree-0"))
        );
    }
    Ok(())
}

#[test]
fn a_changed_host_clone_cannot_receive_the_connection_record() -> Checked {
    let case = Case::new()?;
    let target = ProjectPaths::at(&case.target, &case.project.canonical());
    std::fs::create_dir_all(target.host_clone().join(".git"))?;
    let git = target.host_clone().join(".git");
    case.world.mutate_before("worktree list", move || {
        assert!(std::fs::remove_dir(&git).is_ok());
    });
    assert!(
        case.attempt(&case.target, true, 1)
            .refused()?
            .contains_id(ErrorId::HostCloneUnusable)
    );
    assert_eq!(case.registered()?.paths.root(), case.old);
    assert!(!target.sbxm_dir().exists());
    Ok(())
}

#[test]
fn a_clone_of_another_repository_is_refused_before_starting_the_sandbox() -> Checked {
    let case = Case::new()?;
    let target = ProjectPaths::at(&case.target, &case.project.canonical());
    std::fs::create_dir_all(target.host_clone().join(".git"))?;
    case.world.answering(
        "git config --get-all remote.origin.url",
        0,
        "git@github.com:other/project.git",
    );
    assert!(
        case.attempt(&case.target, true, 1)
            .refused()?
            .contains_id(ErrorId::HostCloneUnusable)
    );
    assert_eq!(case.registered()?.paths.root(), case.old);
    assert!(!target.sbxm_dir().exists());
    Ok(())
}

#[test]
fn a_published_record_beside_a_host_clone_can_be_retried_without_overwriting_it() -> Checked {
    let case = Case::new()?;
    let paths = ProjectPaths::at(&case.target, &case.project.canonical());
    std::fs::create_dir_all(paths.host_clone().join(".git"))?;
    let verified = case.registered()?;
    let another = ConnectionRecord::new(&verified.repository, &case.target, "original-id".into());
    another.publish_into_clone(&paths)?;
    let bytes = std::fs::read(paths.connection_file())?;
    assert!(case.attempt(&case.target, true, 1).is_err());
    let intended = ConnectionRecord::new(&verified.repository, &case.old, "original-id".into());
    assert!(intended.publish_into_clone(&paths).is_err());
    assert_eq!(std::fs::read(paths.connection_file())?, bytes);
    std::fs::remove_file(paths.connection_file())?;
    intended.publish_into_clone(&paths)?;
    case.attempt(&case.target, true, 1)?;
    assert_eq!(case.registered()?.paths.root(), case.target.canonicalize()?);
    Ok(())
}

#[test]
fn publishing_a_fresh_root_preserves_any_directory_that_already_occupies_it() -> Checked {
    let case = Case::new()?;
    let paths = ProjectPaths::at(&case.target, &case.project.canonical());
    let repository = case.registered()?.repository;
    let record = ConnectionRecord::new(&repository, &case.old, "original-id".into());
    std::fs::create_dir(paths.root())?;
    let local_file = paths.root().join("keep.txt");
    std::fs::write(&local_file, "user file")?;
    assert!(
        record
            .publish(&paths, case.bench.parent.as_path(), &repository)
            .refused()?
            .contains_id(ErrorId::ProjectIncomplete)
    );
    assert_eq!(std::fs::read_to_string(local_file)?, "user file");
    assert!(!paths.sbxm_dir().exists());
    Ok(())
}

#[test]
fn a_missing_registered_root_cannot_be_recreated_through_an_alias_of_its_parent() -> Checked {
    use crate::registry::{self, RegistryGuard};
    let case = Case::new()?;
    let real_parent = case.bench.parent.as_path().canonicalize()?;
    let alternate = tempfile::tempdir()?;
    let alias = alternate.path().join("alias");
    std::os::unix::fs::symlink(&real_parent, &alias)?;
    let missing = Path::new("missing").join("example-repo.project");
    let old = alias.join(&missing);
    let registry = registry::load(&case.bench.location)?;
    let source = registry.find(&case.project.canonical()).required()?;
    RegistryGuard::acquire(&case.bench.location)?.relocate(source, &old)?;

    // Even an ancestor of the missing root must not be published under its physical spelling.
    let parent = real_parent.join("missing");
    assert!(
        case.attempt(&parent, true, 1)
            .refused()?
            .contains_id(ErrorId::ProjectIncomplete)
    );
    assert!(!parent.exists());
    std::fs::create_dir(&parent)?;
    let through_real_parent = real_parent.join(missing);
    assert!(
        case.attempt(&through_real_parent, true, 1)
            .refused()?
            .contains_id(ErrorId::ProjectIncomplete)
    );
    assert!(!through_real_parent.exists());
    assert_eq!(case.registered()?.paths.root(), old);
    Ok(())
}

#[test]
fn a_moved_project_directory_is_registered_where_it_is_with_its_metadata() -> Checked {
    let case = Case::moved()?;
    let paths = ProjectPaths::at(&case.target, &case.project.canonical());
    let metadata = std::fs::read(paths.metadata_file())?;
    let mark = case.world.mark();

    assert_eq!(case.attempt(&case.target, true, 0), Err(Error::Canceled));
    assert_eq!(case.registered()?.paths.root(), case.old);
    assert!(case.attempt(&case.target, false, 1).is_err());
    assert_eq!(case.registered()?.paths.root(), case.old);

    case.attempt(&case.target, true, 1)?;

    let registered = case.registered()?;
    assert_eq!(registered.paths.root(), case.target.canonicalize()?);
    assert!(!case.old.exists());
    assert_eq!(std::fs::read(registered.paths.metadata_file())?, metadata);
    assert!(!ConnectionRecord::exists(&registered.paths)?);
    registered.reload()?;
    // 登録先の切り替えだけであり、Sandboxにもhostのrepositoryにも触れない。
    assert_eq!(case.world.since(mark), Vec::<String>::new());

    let (code, error) = case.command(true)?;
    assert_eq!(code, ExitCode::Success, "{error}");
    Ok(())
}

#[test]
fn a_moved_directory_of_another_project_is_not_a_destination() -> Checked {
    let case = Case::moved()?;
    let paths = ProjectPaths::at(&case.target, &case.project.canonical());
    let other = request("Other-Org/Other-Repo", None, None)?;
    let mut metadata = crate::metadata::load(&paths)?.required()?;
    metadata.repository = other.repository;
    std::fs::remove_file(paths.metadata_file())?;
    crate::metadata::create(&paths, &metadata)?;

    let error = case.attempt(&case.target, true, 1).refused()?;
    assert!(error.contains_id(ErrorId::ProjectIncomplete));
    assert_eq!(case.registered()?.paths.root(), case.old);
    Ok(())
}

#[test]
fn a_recovered_connection_is_listed_by_the_state_of_its_sandbox() -> Checked {
    use crate::support::inventory::{self, Observed, ProjectState};
    use crate::support::{daemon, select::Candidate};

    let case = Case::new()?;
    case.attempt(&case.target, true, 1)?;
    let observed = |case: &Case| -> Checked<Observed> {
        let entries = daemon::list(&case.world)?;
        let snapshot = inventory::take(
            &case.bench.location,
            &entries,
            case.bench.workspace_root.path(),
            &mut crate::design::SilentProgress,
        )?;
        Ok(snapshot.projects.first().required()?.observed.clone())
    };
    assert_eq!(
        observed(&case)?,
        Observed::Registered(ProjectState::Running)
    );
    case.runtime("original-id", "stopped")?;
    assert_eq!(
        observed(&case)?,
        Observed::Registered(ProjectState::Stopped)
    );

    // 登録と一致しない記録は、接続できる登録として示さない。
    let registered: Candidate = case.registered()?;
    std::fs::write(registered.paths.connection_file(), b"runtime_id: other\n")?;
    assert_eq!(observed(&case)?, Observed::Inconsistent);
    Ok(())
}
