use crate::boundary::host::HostEnvironment;
use crate::commands::Context;
use crate::design::prompt::{Key, RecordedScreen, ScriptedKeys};
use crate::design::{PromptUi, RenderingPolicy, Ui};
use crate::diagnostics::ExitCode;
use crate::i18n::Locale;

use crate::testing::host::{FakeSbx, no_secrets};
use crate::testing::outcome::{Checked, Required};
use crate::testing::project::{Fixture, Registered, project_id};
use crate::testing::protection::{clean_host, commit_only_in_the_sandbox};
use crate::testing::scripted_clock::ScriptedClock;

use super::super::Args;

/// `exec`が書いたstdoutとstderr、そして終了status。
struct Ran {
    code: ExitCode,
    stdout: String,
    stderr: String,
}

fn run(fixture: &Fixture, host: &dyn HostEnvironment, keys: &[Key]) -> Checked<Ran> {
    run_with(fixture, host, keys, false)
}

fn run_with(
    fixture: &Fixture,
    host: &dyn HostEnvironment,
    keys: &[Key],
    force: bool,
) -> Checked<Ran> {
    let clock = ScriptedClock::default();
    let policy = RenderingPolicy::plain();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = {
        let mut ui = Ui::capture(Locale::En, policy, &mut stdout, &mut stderr);
        let mut prompt = PromptUi::new(
            Locale::En,
            policy.stderr,
            Box::new(ScriptedKeys::pressing(keys)),
            Box::new(RecordedScreen::new()),
        );
        let context = Context {
            location: &fixture.location,
            workspace_root: &fixture.workspace_root,
            clock: &clock,
            locale: Locale::En,
            can_prompt: true,
        };
        let args = Args {
            project: Some(project_id("example-org/example-repo")?),
            force,
        };
        super::exec(&args, &context, &mut ui, host, &mut prompt)
    };
    Ok(Ran {
        code,
        stdout: String::from_utf8(stdout).required_because("destroy stdout is UTF-8")?,
        stderr: String::from_utf8(stderr).required_because("destroy stderr is UTF-8")?,
    })
}

#[test]
fn selected_project_progress_is_flushed_before_state_and_protection_checks() -> Checked {
    for (needle, skip, en, ja) in [
        (
            "ls --json",
            1,
            "Waiting for Docker Sandboxes to respond.",
            "Docker Sandboxesの応答を待っています",
        ),
        (
            "worktree list --porcelain",
            0,
            "Reading the worktree list",
            "worktree一覧を読み取ります",
        ),
        (
            "status --porcelain=v2 -z --untracked-files=all",
            0,
            "changes and untracked files",
            "変更と未追跡fileを確認します",
        ),
        (
            "status --porcelain=v2 -z --ignored=traditional",
            0,
            "ignored files and directories",
            "無視対象file・directoryを確認します",
        ),
        (
            "rev-parse --git-dir",
            0,
            "unfinished Git operations",
            "進行中のGit操作を確認します",
        ),
        (
            "rev-parse HEAD",
            0,
            "HEAD and upstream",
            "HEADとupstreamを確認します",
        ),
        (
            "rev-list --walk-reflogs",
            0,
            "reflog-only commits",
            "reflogだけに残るcommitを確認します",
        ),
        (
            "fetch --prune",
            0,
            "Waiting for origin to respond.",
            "originの応答を待っています",
        ),
    ] {
        for (locale, waiting) in [(Locale::En, en), (Locale::Ja, ja)] {
            assert_selected_progress(needle, skip, locale, waiting)?;
        }
    }
    Ok(())
}

fn assert_selected_progress(
    needle: &'static str,
    skip: usize,
    locale: Locale,
    waiting: &'static str,
) -> Checked {
    use std::io::BufWriter;

    use crate::testing::command::ScriptedWriter;
    use crate::testing::host::ChangingBefore;

    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let clock = ScriptedClock::default();
    let policy = RenderingPolicy::plain();
    let stdout = ScriptedWriter::accepting_all();
    let stderr = ScriptedWriter::accepting_all();
    let written_stdout = stdout.written();
    let written_stderr = stderr.written();
    let visible_stderr = written_stderr.clone();
    let host = ChangingBefore::skipping(clean_host(&fixture, &project)?, needle, skip, move || {
        let progress = String::from_utf8_lossy(&visible_stderr.borrow()).into_owned();
        assert!(progress.contains(waiting), "{progress}");
        assert!(
            progress.contains("example-org/example-repo"),
            "the lock wait names its project: {progress}"
        );
        if needle.starts_with("status ") || needle == "rev-parse HEAD" {
            assert!(progress.contains("worktree 1/1"), "{progress}");
            assert!(progress.contains("example-repo.tree-0"), "{progress}");
        }
        assert!(
            written_stdout.borrow().is_empty(),
            "the deletion plan comes later"
        );
    });
    let mut ui = Ui::new(
        locale,
        policy,
        BufWriter::new(stdout),
        BufWriter::new(stderr),
    );
    let mut prompt = PromptUi::new(
        locale,
        policy.stderr,
        Box::new(ScriptedKeys::pressing(&[Key::Enter, Key::Escape])),
        Box::new(RecordedScreen::new()),
    );
    let context = Context {
        location: &fixture.location,
        workspace_root: &fixture.workspace_root,
        clock: &clock,
        locale,
        can_prompt: true,
    };
    let args = Args {
        project: None,
        force: false,
    };

    assert_eq!(
        super::exec(&args, &context, &mut ui, &host, &mut prompt),
        ExitCode::Canceled
    );
    assert!(host.inner.ran(needle), "{needle}");
    assert!(!host.inner.removed_any(), "cancel must not remove anything");
    let progress = String::from_utf8_lossy(&written_stderr.borrow()).into_owned();
    assert!(!progress.contains('\u{1b}'), "{progress}");
    Ok(())
}

#[test]
fn a_commit_saved_to_the_host_on_request_lets_the_plan_be_drawn() -> Checked {
    // 保護の検査が止めたあと、hostへ保存する選択をすれば、同じ案件をもう一度準備して
    // 計画と確認へ進む。確認はcancelし、削除には進ませない。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(
        commit_only_in_the_sandbox(clean_host(&fixture, &project)?, &project),
        project.sandbox.as_str(),
    );

    let ran = run(&fixture, &host, &[Key::Enter, Key::Escape])?;

    assert_eq!(ran.code, ExitCode::Canceled, "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stderr.contains("origin-commit-unreachable"),
        "the refusal is shown before the offer: {}",
        ran.stderr
    );
    assert!(
        host.ran(crate::support::host_sync::PLACE_SAVE_REFS),
        "the commits are saved to the host: {:?}",
        host.calls()
    );
    assert!(
        ran.stdout.contains("These are deleted:"),
        "the plan is drawn once the commits are saved: {}",
        ran.stdout
    );
    assert!(!host.removed_any(), "{:?}", host.calls());
    Ok(())
}

#[test]
fn choosing_not_to_save_stops_before_the_plan() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(
        commit_only_in_the_sandbox(clean_host(&fixture, &project)?, &project),
        project.sandbox.as_str(),
    );

    let ran = run(&fixture, &host, &[Key::ArrowDown, Key::Enter])?;

    assert_eq!(ran.code, ExitCode::Failure, "{}{}", ran.stdout, ran.stderr);
    assert!(
        !host.ran(crate::support::host_sync::PLACE_SAVE_REFS),
        "{:?}",
        host.calls()
    );
    assert!(ran.stdout.is_empty(), "{}", ran.stdout);
    Ok(())
}

/// 削除が最後まで進む一覧。login確認、準備、削除直前の観測では対象があり、削除後には
/// 消えている。
fn removable(fixture: &Fixture, project: &Registered, host: FakeSbx) -> Checked<FakeSbx> {
    let present = format!("[{}]", fixture.entry(project, "running")?);
    *host.listing.borrow_mut() = vec!["[]".to_string(), present.clone(), present.clone(), present];
    Ok(host)
}

/// 打った文字列をEnterで確定する打鍵。
fn typed(text: &str) -> Vec<Key> {
    let mut keys: Vec<Key> = text.chars().map(Key::Char).collect();
    keys.push(Key::Enter);
    keys
}

#[test]
fn a_confirmed_destroy_removes_the_sandbox_and_reports_the_project_as_unmanaged() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = removable(
        &fixture,
        &project,
        no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str()),
    )?;

    let ran = run(&fixture, &host, &typed("example-org/example-repo"))?;

    assert_eq!(ran.code, ExitCode::Success, "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stderr
            .contains("Rechecking the sandbox state and deletion safety after confirmation."),
        "{}",
        ran.stderr
    );
    assert_eq!(
        ran.stderr.matches("changes and untracked files").count(),
        2,
        "{}",
        ran.stderr
    );
    assert_eq!(
        ran.stderr.matches("Waiting for origin to respond.").count(),
        2,
        "{}",
        ran.stderr
    );
    let final_check = ran
        .stderr
        .rfind("Waiting for origin to respond.")
        .required()?;
    let stopping = ran
        .stderr
        .find("Stopping the sandbox before removal.")
        .required()?;
    let removing = ran
        .stderr
        .find("Removing the existing sandbox.")
        .required()?;
    assert!(
        final_check < stopping && stopping < removing,
        "{}",
        ran.stderr
    );
    assert!(host.ran(&format!("stop {}", project.sandbox.as_str())));
    assert!(host.removed(project.sandbox.as_str()), "{:?}", host.calls());
    assert!(
        ran.stdout.contains("is no longer managed"),
        "{}",
        ran.stdout
    );
    assert!(!project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_forced_destroy_warns_and_removes_without_asking() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = removable(
        &fixture,
        &project,
        no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str()),
    )?;

    // 強制削除は保護の検査を行わないため、削除直前の観測が1回少ない。
    host.listing.borrow_mut().pop();
    let ran = run_with(&fixture, &host, &[], true)?;

    assert_eq!(ran.code, ExitCode::Success, "{}{}", ran.stdout, ran.stderr);
    assert!(!ran.stderr.contains("Checking worktree"), "{}", ran.stderr);
    assert!(!host.ran("fetch --prune"), "{:?}", host.calls());
    assert!(
        ran.stderr.contains("Force mode skips"),
        "the bypass is announced: {}",
        ran.stderr
    );
    assert!(
        host.removed(project.sandbox.as_str()) && host.ran("force=true"),
        "{:?}",
        host.calls()
    );
    Ok(())
}

#[test]
fn a_project_that_is_not_managed_is_reported_before_anything_is_inspected() -> Checked {
    let fixture = Fixture::new()?;
    let host = FakeSbx::listing("[]");

    let ran = run(&fixture, &host, &[])?;

    assert_eq!(ran.code, ExitCode::Failure, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.is_empty(), "{}", ran.stdout);
    assert!(!host.ran("exec "), "{:?}", host.calls());
    Ok(())
}

#[test]
fn a_refusal_that_remains_after_saving_is_reported_without_asking_again() -> Checked {
    // 打鍵は1問分しか用意しない。2度目を訊けば、打鍵が尽きた失敗として現れる。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(
        commit_only_in_the_sandbox(clean_host(&fixture, &project)?, &project),
        project.sandbox.as_str(),
    )
    .answering_in_turn(
        &format!(
            "for-each-ref --format=%(refname) %(objectname) refs/sbx/{}/",
            project.sandbox.as_str()
        ),
        &[(0, "")],
    );

    let ran = run(&fixture, &host, &[Key::Enter])?;

    assert_eq!(ran.code, ExitCode::Failure, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(
        ran.stderr.matches("origin-commit-unreachable").count(),
        2,
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("prompt-unreadable"), "{}", ran.stderr);
    assert!(!host.removed_any(), "{:?}", host.calls());
    Ok(())
}

#[test]
fn a_stopped_sandbox_started_for_the_plan_is_announced() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let stopped = format!("[{}]", fixture.entry(&project, "stopped")?);
    // 一覧は末尾から取り出される。消す前の保存と計画の準備がそれぞれ停止を観測し、
    // 起動して動いていることを確かめたあと、削除の直前にもう一度確かめ、消えたことを
    // 確かめる。
    *host.listing.borrow_mut() = vec![
        "[]".to_string(),
        running.clone(),
        running,
        stopped.clone(),
        stopped,
    ];

    let ran = run(&fixture, &host, &typed("example-org/example-repo"))?;

    assert_eq!(ran.code, ExitCode::Success, "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stderr
            .contains("has been started so its contents could be inspected"),
        "{}",
        ran.stderr
    );
    Ok(())
}

#[test]
fn a_lock_file_that_cannot_be_removed_is_a_warning_after_the_project_is_unmanaged() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let lock = project.paths.lock_file();
    // 削除の最中に、lock fileの場所が中身のあるdirectoryに替わる。
    let host = crate::testing::host::ChangingBefore::new(
        removable(
            &fixture,
            &project,
            no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str()),
        )?,
        &crate::testing::host::removal_command(project.sandbox.as_str(), false),
        move || {
            let _ = std::fs::remove_file(&lock);
            let _ = std::fs::create_dir_all(lock.join("occupied"));
        },
    );

    let ran = run(&fixture, &host, &typed("example-org/example-repo"))?;

    assert_eq!(ran.code, ExitCode::Success, "{}{}", ran.stdout, ran.stderr);
    assert!(!project.paths.metadata_file().exists());
    assert!(
        ran.stderr.contains("its lock file could not be removed"),
        "{}",
        ran.stderr
    );
    Ok(())
}

#[test]
fn a_forced_destroy_of_a_stopped_sandbox_shows_it_as_stopped() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    let stopped = format!("[{}]", fixture.entry(&project, "stopped")?);
    *host.listing.borrow_mut() = vec!["[]".to_string(), stopped.clone(), stopped];

    let ran = run_with(&fixture, &host, &[], true)?;

    assert_eq!(ran.code, ExitCode::Success, "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stdout.contains("Sandbox state  stopped"),
        "{}",
        ran.stdout
    );
    assert!(
        !host.ran(&format!("exec {} -- /bin/true", project.sandbox)),
        "force does not start it"
    );
    Ok(())
}

#[test]
fn a_project_registered_elsewhere_during_the_removal_fails_without_reporting_it_unmanaged()
-> Checked {
    use crate::registry::{RegistryEntry, RegistryGuard};

    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let elsewhere = fixture.dir.path().join("elsewhere.project");
    std::fs::create_dir_all(&elsewhere).required_because("create the other root")?;
    let location = fixture.location.clone();
    let canonical = project.metadata.canonical_id().clone();
    let entry = RegistryEntry::new(&elsewhere, project.metadata.repository.clone())
        .required_because("a valid entry")?;
    let lock = project.paths.lock_file();
    // destroyはregistry lockを持たずにSandboxを削除する。そのあいだに別の実行がentryを
    // 外し、別のrootへ登録し直した。lock fileも消せない状態にして、警告の行方を確かめる。
    let host = crate::testing::host::ChangingBefore::new(
        removable(
            &fixture,
            &project,
            no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str()),
        )?,
        &crate::testing::host::removal_command(project.sandbox.as_str(), false),
        move || {
            if let Ok(mut guard) = RegistryGuard::acquire(&location) {
                let _ = guard.remove(&canonical);
                let _ = guard.insert(entry.clone());
            }
            let _ = std::fs::remove_file(&lock);
            let _ = std::fs::create_dir_all(lock.join("occupied"));
        },
    );

    let ran = run(&fixture, &host, &typed("example-org/example-repo"))?;

    assert_eq!(ran.code, ExitCode::Failure, "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stderr.contains("project-registered-again")
            && ran.stderr.contains(&*elsewhere.to_string_lossy())
            && ran.stderr.contains("are already gone"),
        "{}",
        ran.stderr
    );
    assert!(
        !ran.stdout.contains("is no longer managed"),
        "{}",
        ran.stdout
    );
    assert!(
        ran.stderr.contains("its lock file could not be removed"),
        "the warning of the finished removal is still shown: {}",
        ran.stderr
    );
    assert!(host.inner.removed(project.sandbox.as_str()));
    assert!(!project.paths.metadata_file().exists());
    assert_eq!(
        crate::registry::load(&fixture.location)
            .required_because("the registry stays valid")?
            .find(project.metadata.canonical_id())
            .required_because("the new registration stays")?
            .project_root(),
        elsewhere
    );
    Ok(())
}

#[test]
fn a_project_added_after_destroy_opens_after_its_old_directory_is_removed() -> Checked {
    use crate::commands::open;
    use crate::paths::ProjectParent;
    use crate::support::select;
    use crate::testing::add_request::request;
    use crate::testing::provisioning::{Bench, World};

    let mut bench = Bench::new()?;
    let world = World::new();
    let request = request("Example-Org/Example-Repo", Some(1), None)?;
    let project = bench.register(&world, &request)?;
    let old = select::find(&bench.location, &project)?.paths;
    let clock = ScriptedClock::default();
    let context = Context {
        location: &bench.location,
        workspace_root: bench.workspace_root.path(),
        clock: &clock,
        locale: Locale::En,
        can_prompt: true,
    };
    let policy = RenderingPolicy::plain();
    let mut prompt = PromptUi::new(
        Locale::En,
        policy.stderr,
        Box::new(ScriptedKeys::typing("Example-Org/Example-Repo")),
        Box::new(RecordedScreen::new()),
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut ui = Ui::capture(Locale::En, policy, &mut stdout, &mut stderr);
    let args = Args {
        project: Some(project.clone()),
        force: false,
    };
    assert_eq!(
        super::exec(&args, &context, &mut ui, &world, &mut prompt),
        ExitCode::Success
    );
    assert!(
        crate::registry::load(&bench.location)?
            .find(&project.canonical())
            .is_none()
    );
    assert!(!old.metadata_file().exists());

    let new_parent = tempfile::tempdir()?;
    bench.parent = ProjectParent::at(new_parent.path())?;
    bench.register(&world, &request)?;
    assert_eq!(
        select::find(&bench.location, &project)?.paths.root(),
        new_parent.path().join("example-repo.project")
    );
    let open = open::Args {
        project: Some(project),
        index: Some(0),
    };
    assert_eq!(
        open::exec(&open, &context, &mut ui, &world, &mut prompt),
        ExitCode::Success
    );
    std::fs::remove_dir_all(old.root())?;
    assert_eq!(
        open::exec(&open, &context, &mut ui, &world, &mut prompt),
        ExitCode::Success
    );
    Ok(())
}
