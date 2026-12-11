use crate::commands::destroy::Selection;
use crate::diagnostics::{Error, Result};
use crate::metadata::CreationMode;
use crate::paths::{self, PathScope, ProjectPaths};
use crate::project::SandboxLayout;
use crate::registry::RegistryGuard;
use crate::support::inventory::ProjectState;
use crate::support::protection::{BARE_GIT_DIR_PROBE, ConfirmableLoss};
use crate::support::select::{self};

use crate::testing::outcome::{Checked, Refused, Required};

use super::unregister::unregister;
use super::*;
use crate::boundary::host::{EnvPolicy, OutputPolicy, TimeoutClass};
use crate::design::SilentProgress;
use crate::diagnostics::{ErrorId, ExitCode};
use crate::metadata::{self, InitialProvisioningIntent};
use crate::paths::{LOCK_TIMEOUT, PRIVATE_FILE_MODE};
use crate::testing::host::{FakeSbx, custom_secret_listing, no_custom_secrets, no_secrets};
use crate::testing::poll::poll;
use crate::testing::project::{Fixture, Registered, project_id};
use crate::testing::prompt::{ScriptedConfirm, ScriptedPrompt};
use crate::testing::protection::clean_host;
use crate::testing::scripted_clock::ScriptedClock;
use crate::testing::value::COMMIT;
use std::os::unix::fs::PermissionsExt;

fn path_of(target: &Target) -> Option<&str> {
    match target {
        Target::Path(path) => Some(path.as_str()),
        Target::Described(_) => None,
    }
}

/// 説明で示す対象が計画に並んでいるか。
fn describes(plan: &DestroyPlan, id: &str) -> bool {
    plan.removes
        .iter()
        .chain(plan.keeps.iter())
        .any(|target| matches!(target, Target::Described(message) if message.id == id))
}

/// hostへ渡った指定の順番。工程の前後関係を検証する。
fn position(host: &FakeSbx, needle: &str) -> Checked<usize> {
    host.calls()
        .iter()
        .position(|args| args.join(" ").contains(needle))
        .required_because(&format!("no command matched {needle}"))
}

/// 削除が最後まで進む状況を作る。prepareの観測とremove直前の再評価までは対象が
/// 存在すると観測し、削除後の一覧では消えている。
fn expect_successful_removal(host: &FakeSbx) {
    let present = host.listing.borrow()[0].clone();
    *host.listing.borrow_mut() = vec!["[]".to_string(), present.clone(), present];
}

/// `exec`を模した、確認込みの実行。通常modeは常に正しいSandbox名で確認する。
fn destroy(host: &FakeSbx, prepared: &mut Prepared) -> Result<DestroyOutcome> {
    destroy_on(host, prepared, &ScriptedClock::default())
}

/// `destroy`を、消えるまでの待ちを`clock`で数えて行う。
fn destroy_on(
    host: &FakeSbx,
    prepared: &mut Prepared,
    clock: &ScriptedClock,
) -> Result<DestroyOutcome> {
    let sandbox = prepared.plan.sandbox.clone();
    let confirmation = confirm(prepared, true, &mut ScriptedConfirm::typing(&sandbox))?;
    match confirmation {
        Some(confirmation) => execute_confirmed(
            host,
            prepared,
            confirmation,
            poll(clock),
            &mut SilentProgress,
        ),
        None => execute_bypassed(host, prepared, poll(clock), &mut SilentProgress),
    }
}

#[test]
fn a_clean_running_project_is_planned_then_removed() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    std::fs::write(project.paths.dockerfile(), "FROM scratch\n").required()?;
    std::fs::create_dir_all(project.paths.cache_dir()).required()?;
    // 削除後の一覧では対象が消えている。
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("Example-Org/Example-Repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    assert_eq!(prepared.plan.project, "Example-Org/Example-Repo");
    assert_eq!(prepared.plan.worktrees.len(), 1);
    assert!(
        prepared
            .plan
            .removes
            .iter()
            .any(|target| path_of(target).is_some_and(|path| path.contains("project.yaml")))
    );
    assert!(
        prepared
            .plan
            .keeps
            .iter()
            .any(|target| path_of(target).is_some_and(|path| path.contains("Dockerfile")))
    );
    let outcome = destroy(&host, &mut prepared).required_because("destroy")?;
    assert_eq!(
        outcome.re_register,
        "sbxm add git@github.com:Example-Org/Example-Repo.git --worktrees 1"
    );
    assert!(outcome.warnings.is_empty());
    assert!(host.removed(project.sandbox.as_str()));
    assert!(
        !host.ran("--force"),
        "the normal path never forces the removal: {:?}",
        host.calls()
    );
    assert!(
        !project.paths.metadata_file().exists(),
        "the project is unmanaged now"
    );
    assert!(!project.paths.cache_dir().exists());
    assert!(!project.paths.lock_file().exists());
    assert!(
        project.paths.dockerfile().exists(),
        "the Dockerfile the user edits is kept"
    );
    Ok(())
}

#[test]
fn the_removal_is_not_relayed_and_the_listing_is_read_by_sbxm() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;
    destroy(&host, &mut prepared).required_because("destroy")?;

    // sbxmは既に自前の確認を済ませている。daemonへの削除要求とその応答は、
    // 利用者へ中継せずにsbxmが読む。
    let removal = host.spec("--request DELETE")?;
    assert_eq!(
        removal.output(),
        OutputPolicy::Capture,
        "the deletion request is read by sbxm, not relayed to the user"
    );
    assert_eq!(removal.env, EnvPolicy::InheritWithoutSshAgent);
    assert_eq!(removal.timeout, TimeoutClass::SandboxLifecycle);

    // 判定に使う出力はsbxmが読む。
    let listing = host.spec("ls --json")?;
    assert_eq!(listing.output(), OutputPolicy::Capture);
    let inspection = host.spec("worktree list --porcelain -z")?;
    assert_eq!(inspection.output(), OutputPolicy::Capture);
    assert_eq!(inspection.env, EnvPolicy::InheritWithoutSshAgent);
    Ok(())
}

#[test]
fn a_runtime_refusal_of_the_removal_stops_before_the_listing_is_polled_again() -> Checked {
    // runtimeがactive sessionを理由に拒否した場合、exit statusが失われてはならず、
    // 一覧を再取得して不在を待つ工程（poll）へ進んではならない。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str()).answering(
        &crate::testing::host::removal_command(project.sandbox.as_str(), false),
        1,
        "sandbox is in use",
    );

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;
    let ls_calls_after_prepare = host
        .calls()
        .iter()
        .filter(|args| args.first().map(String::as_str) == Some("ls"))
        .count();

    let error = destroy(&host, &mut prepared)
        .refused_because("a runtime refusal is a removal failure, not something to retry")?;
    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandFailed));

    let ls_calls_after_execute = host
        .calls()
        .iter()
        .filter(|args| args.first().map(String::as_str) == Some("ls"))
        .count();
    // +1は、removeの直前に取り直す再評価用の1回だけである。それより増えていれば、
    // 拒否されたremovalのあとに不在を待つpollへ進んでしまっている。
    assert_eq!(
        ls_calls_after_execute,
        ls_calls_after_prepare + 1,
        "the listing is not polled again after a refused removal: {:?}",
        host.calls()
    );
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_stopped_project_is_started_so_the_plan_can_show_what_would_be_lost() -> Checked {
    // 停止を理由に拒否して`open`を求めると、これから消す案件のために、repositoryの取得と
    // worktreeの用意をやり直させることになる。destroyは観測に要る起動だけを自分で行う。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let name = project.sandbox.as_str();
    let stopped = format!("[{}]", fixture.entry(&project, "stopped")?);
    let host = no_secrets(clean_host(&fixture, &project)?, name);
    let running = host.listing.borrow()[0].clone();
    // 観測は停止から始まり、起動を待ち切った一覧はrunning、削除後の一覧では消えている。
    *host.listing.borrow_mut() = vec!["[]".to_string(), running.clone(), running, stopped];

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("a stopped sandbox is started rather than handed back")?;

    assert!(
        host.ran(&format!("exec {name} -- /bin/true")),
        "the stopped sandbox is started: {:?}",
        host.calls()
    );
    // 起動したからこそ、失うものを数えた計画を見せられる。
    assert!(prepared.plan.started);
    assert_eq!(prepared.plan.state, ProjectState::Running);
    assert_eq!(prepared.plan.worktrees.len(), 1);

    destroy(&host, &mut prepared).required_because("destroy")?;
    assert!(host.removed(name));
    assert!(!project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn force_removes_a_stopped_project_without_starting_it() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let name = project.sandbox.as_str();
    let stopped = format!("[{}]", fixture.entry(&project, "stopped")?);

    let host = no_secrets(
        FakeSbx::listings(&[&stopped, "[]"]),
        project.sandbox.as_str(),
    );
    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        true,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("force skips the checks")?;
    assert!(prepared.plan.force);
    assert!(prepared.plan.worktrees.is_empty());
    // 観測しないforceは、観測のための起動も行わない。
    assert!(!prepared.plan.started);
    assert!(
        !host.ran(&format!("exec {name} -- /bin/true")),
        "force leaves the stopped sandbox as it was found: {:?}",
        host.calls()
    );

    destroy(&host, &mut prepared).required_because("destroy")?;
    // `--force`は、sbxm自身のデータ保護検査だけでなく、runtimeのactive-session検査も
    // 省く。通常経路とは別の`remove_forced`を通る。
    assert!(host.removed(project.sandbox.as_str()) && host.ran("force=true"));
    assert!(!project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_stopped_pending_project_is_started_and_planned_without_open() -> Checked {
    // 初回構築が途中で終わった案件こそ、消したい対象である。完成させてからでなければ
    // 消せない、という順序を求めない。共有repositoryを持たないSandboxは、この案件の
    // 作業を1つも持たないため、失うものは書き込み層だけである。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let mut pending = project.metadata.clone();
    pending.initial_provisioning = Some(InitialProvisioningIntent {
        target_dockerfile_sha256: pending.provisioning.dockerfile_sha256.clone(),
        files: Vec::new(),
    });
    metadata::update(&project.paths, &pending).required_because("store the interrupted intent")?;
    let name = project.sandbox.as_str();
    let bare_git_dir = SandboxLayout::new(project.metadata.canonical_id()).bare_git_dir();
    let stopped = format!("[{}]", fixture.entry(&project, "stopped")?);
    let running = format!("[{}]", fixture.declared_entry(&project, "running"));
    let host = FakeSbx::listings(&[&stopped, &running]).answering(
        &format!("exec {name} -- sh -c {BARE_GIT_DIR_PROBE} sh {bare_git_dir}"),
        1,
        "probed",
    );

    let prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("an interrupted first build is removable as it is")?;

    assert!(
        host.ran(&format!("exec {name} -- /bin/true")),
        "the stopped sandbox is started: {:?}",
        host.calls()
    );
    assert!(prepared.plan.started);
    assert!(prepared.plan.worktrees.is_empty());
    assert_eq!(
        prepared.plan.confirmable_losses,
        vec![ConfirmableLoss::SandboxWritableLayer]
    );
    Ok(())
}

#[test]
fn unsaved_work_stops_the_normal_mode_before_anything_is_deleted() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let layout = SandboxLayout::new(project.metadata.canonical_id());
    let name = project.sandbox.as_str();
    let managed = format!("{}/example-repo.tree-0", layout.bare_root());
    let host = clean_host(&fixture, &project)?.answering(
        &format!("exec {name} -- git -C {managed} status --porcelain=v2 -z --untracked-files=all"),
        0,
        "1 .M N... 100644 100644 100644 abc abc file.txt\0",
    );

    let error = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .refused_because("work that only exists here is not deleted")?;
    assert_eq!(error.first_id(), Some(ErrorId::WorktreeTrackedChanges));
    assert!(!host.removed_any(), "nothing is removed");
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn an_open_session_stops_the_normal_destroy_before_anything_is_inspected() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = clean_host(&fixture, &project)?;
    let session = paths::acquire_shared_lock(
        &project.paths.session_lease_file(),
        LOCK_TIMEOUT,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("simulate an active sbxm open session")?;

    let error = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .refused_because("a normal destroy must not run while a session is open")?;
    assert_eq!(error.first_id(), Some(ErrorId::OpenSessionActive));
    assert!(
        !host.ran("git"),
        "the protection gate is never reached while a session is open: {:?}",
        host.calls()
    );
    assert!(!host.removed_any(), "nothing is removed");
    assert!(project.paths.metadata_file().exists());

    drop(session);
    Ok(())
}

#[test]
fn force_bypasses_the_session_lease_even_while_a_session_is_open() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    host.listing.borrow_mut().insert(0, "[]".to_string());
    let session = paths::acquire_shared_lock(
        &project.paths.session_lease_file(),
        LOCK_TIMEOUT,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("simulate an active sbxm open session")?;

    prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        true,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("--force bypasses the session lease just like the protection gate")?;

    drop(session);
    Ok(())
}

#[test]
fn an_unmanaged_project_is_refused_before_the_host_is_touched() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let host = FakeSbx::listing("[]");

    let error = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .refused_because("a project that is not managed has nothing to destroy")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectNotManaged));
    assert!(
        host.calls().is_empty(),
        "the host is not asked anything before the target is decided: {:?}",
        host.calls()
    );
    Ok(())
}

#[test]
fn a_project_without_a_sandbox_only_loses_its_management_data() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(FakeSbx::listing("[]"), project.sandbox.as_str());

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;
    assert_eq!(prepared.plan.state, ProjectState::NotCreated);

    destroy(&host, &mut prepared).required_because("destroy")?;
    assert!(!host.removed_any(), "there is no sandbox to remove");
    assert!(!project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn the_token_registration_goes_away_with_the_sandbox() -> Checked {
    // scopeはSandboxの有無と無関係に残る。登録を残したまま管理を解くと、次に同じ案件を
    // addして案内どおりにset-customを実行しても、同じenvの登録が既にあるとして拒否される。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let sandbox = project.sandbox.as_str();
    let host = clean_host(&fixture, &project)?.answering_in_turn(
        "secret ls --json",
        &[
            (0, &custom_secret_listing(sandbox, "sbx-cs-example")),
            (0, &no_custom_secrets(sandbox)),
        ],
    );
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;
    // 消す前に、tokenの登録も消えることを見せる。
    assert!(describes(&prepared.plan, "destroy-target-secret"));

    destroy(&host, &mut prepared).required_because("destroy")?;
    assert!(
        host.ran(&format!(
            "secret rm --sandbox {sandbox} --placeholder sbx-cs-example --force"
        )),
        "the registration is named by its placeholder: {:?}",
        host.calls()
    );
    // 消し損ねたSandboxがplaceholderを持ったまま残る順序にしない。
    assert!(
        position(&host, "--request DELETE")? < position(&host, "secret rm")?,
        "the sandbox goes first, then the token it was given"
    );
    assert!(!project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn destroy_keeps_other_secrets_in_the_same_scope() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let sandbox = project.sandbox.as_str();
    let other = serde_json::json!({"scope":sandbox,"targets":["api.example.com"],"env":"OTHER_TOKEN","placeholder":"sbx-cs-other"});
    let mut before: serde_json::Value =
        serde_json::from_str(&custom_secret_listing(sandbox, "sbx-cs-github")).required()?;
    before["custom_secrets"]
        .as_array_mut()
        .required()?
        .push(other.clone());
    let after = serde_json::json!({"custom_secrets":[other]}).to_string();
    let host = clean_host(&fixture, &project)?
        .answering_in_turn("secret ls --json", &[(0, &before.to_string()), (0, &after)]);
    expect_successful_removal(&host);
    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required()?;
    destroy(&host, &mut prepared).required()?;
    assert!(host.ran("delete_scoped_secrets=false"));
    assert!(host.ran("--placeholder sbx-cs-github --force"));
    assert!(!host.ran("--placeholder sbx-cs-other"));
    assert!(!project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_registration_that_survives_its_removal_keeps_the_project_managed() -> Checked {
    // commandの戻り値だけを不在の根拠にしない。残ったままなら、同じcommandでやり直せる
    // 状態を保ったまま停止する。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let sandbox = project.sandbox.as_str();
    let host = clean_host(&fixture, &project)?.answering(
        "secret ls --json",
        0,
        &custom_secret_listing(sandbox, "sbx-cs-example"),
    );
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    let error =
        destroy(&host, &mut prepared).refused_because("the registration is still listed")?;
    assert_eq!(error.first_id(), Some(ErrorId::SecretStillRegistered));
    let remediation = error.diagnostics()[0]
        .remediation
        .as_ref()
        .required_because("the user is told how to remove it")?;
    assert!(
        remediation.commands.iter().any(|command| command.as_str()
            == format!("sbx secret rm --sandbox {sandbox} --placeholder sbx-cs-example --force")),
        "the command that removes it is its own line: {remediation:?}"
    );
    assert!(
        project.paths.metadata_file().exists(),
        "the project stays managed so destroy can be run again"
    );
    Ok(())
}

#[test]
fn a_registration_of_another_scope_is_left_to_the_sandboxes_that_use_it() -> Checked {
    // global scopeのsecretはほかのSandboxも使う。1案件の後片付けで消す対象ではない。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = clean_host(&fixture, &project)?.answering(
        "secret ls --json",
        0,
        &custom_secret_listing("(global)", "sbx-cs-elsewhere"),
    );
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    destroy(&host, &mut prepared).required_because("destroy")?;
    assert!(
        !host.ran("secret rm"),
        "a registration this project did not own is untouched: {:?}",
        host.calls()
    );
    // ほかのSandbox向けのsecretは保持対象として示す。
    assert!(describes(&prepared.plan, "destroy-target-secrets"));
    Ok(())
}

#[test]
fn the_re_registration_command_repeats_the_target_configuration() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let mut metadata = project.metadata.clone();
    metadata.provisioning.mode = CreationMode::Detached;
    metadata.provisioning.start_ref = Some("develop".into());
    metadata.provisioning.requested_worktrees = 3;
    metadata::update(&project.paths, &metadata).required()?;

    assert_eq!(
        re_register(&project.paths, &metadata)
            .required_because("the target configuration is complete")?,
        "sbxm add git@github.com:example-org/example-repo.git --worktrees 3 --detach develop"
    );

    // 起点branchのないdetachedは再現できない。誤ったcommandを見せない。
    metadata.provisioning.start_ref = None;
    let error = re_register(&project.paths, &metadata)
        .refused_because("a configuration that cannot be repeated is not printed")?;
    assert_eq!(error.first_id(), Some(ErrorId::MetadataInvalidValue));
    Ok(())
}

#[test]
fn a_cache_that_is_a_symlink_is_not_followed_and_the_project_stays_managed() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let elsewhere = fixture
        .workspace_root
        .parent()
        .required()?
        .join("elsewhere");
    std::fs::create_dir_all(&elsewhere).required()?;
    std::fs::write(elsewhere.join("keep.txt"), "not ours\n").required()?;
    std::os::unix::fs::symlink(&elsewhere, project.paths.cache_dir()).required()?;

    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);
    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    let error = destroy(&host, &mut prepared).refused_because("a symlinked cache is refused")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectPathSymlink));
    assert!(
        elsewhere.join("keep.txt").exists(),
        "what the link pointed at is untouched"
    );
    assert!(
        project.paths.metadata_file().exists(),
        "the project stays managed so the state can be settled"
    );
    Ok(())
}

/// 削除して良い状態の案件を1件用意する。
fn prepared_project(fixture: &Fixture, force: bool) -> Checked<(FakeSbx, Prepared)> {
    let clock = ScriptedClock::default();
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(fixture, &project)?, project.sandbox.as_str());
    host.listing.borrow_mut().insert(0, "[]".to_string());
    let prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        force,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;
    Ok((host, prepared))
}

#[test]
fn only_a_name_of_the_target_confirms_an_interactive_deletion() -> Checked {
    let fixture = Fixture::new()?;
    let (_host, mut prepared) = prepared_project(&fixture, false)?;
    let project = prepared.plan.project.clone();
    let sandbox = prepared.plan.sandbox.clone();

    // 訊くのは案件の登録IDである。sandbox名の末尾のhashは、sbxmが内部で使う値であり、
    // 利用者が覚えて打ち返すものではない。
    let mut typed = ScriptedConfirm::typing(&project);
    let confirmation =
        confirm(&mut prepared, true, &mut typed).required_because("the project ID matched")?;
    assert!(confirmation.is_some());
    assert_eq!(typed.asked(), 1);

    // 画面に出ているsandbox名も、同じ対象を名指す答えとして受け取る。大文字小文字は
    // 登録IDの比較と同じく区別しない。confirmationは1回のsnapshotだけを消費するため、
    // それぞれ新しいpreparedで試す。
    for answer in [sandbox.as_str(), &project.to_ascii_uppercase()] {
        let fixture = Fixture::new()?;
        let (_host, mut prepared) = prepared_project(&fixture, false)?;
        let confirmation = confirm(&mut prepared, true, &mut ScriptedConfirm::typing(answer))
            .required_because("the answer names the same target")?;
        assert!(confirmation.is_some());
    }

    // yesでは削除しない。対象を名指さない入力はすべて不一致とする。
    for answer in ["yes", "", &sandbox[..sandbox.len() - 1], "owner/other"] {
        let fixture = Fixture::new()?;
        let (_host, mut prepared) = prepared_project(&fixture, false)?;
        let mut typed = ScriptedConfirm::typing(answer);
        let error = confirm(&mut prepared, true, &mut typed)
            .refused_because("only a name of the target confirms a deletion")?;
        assert_eq!(error.first_id(), Some(ErrorId::ProtectionNotConfirmed));
    }
    Ok(())
}

#[test]
fn a_mistyped_answer_is_asked_again_on_the_same_plan() -> Checked {
    // 1回で打ち切ると、打ち間違いのたびに観測からやり直すことになる。停止していた
    // Sandboxを起動した実行では、その起動も含めてやり直しになる。
    let fixture = Fixture::new()?;
    let (host, mut prepared) = prepared_project(&fixture, false)?;
    let project = prepared.plan.project.clone();
    let listings = host.listing.borrow().len();

    let mut typed = ScriptedConfirm::typing_in_turn(&["yes", &project]);
    let confirmation = confirm(&mut prepared, true, &mut typed)
        .required_because("the answer typed after the miss is the one that counts")?;
    assert!(confirmation.is_some());
    assert_eq!(typed.asked(), 2);
    assert_eq!(
        host.listing.borrow().len(),
        listings,
        "the plan is not observed again between the attempts: {:?}",
        host.calls()
    );

    // 打ち直しは無限ではない。使い切れば、確認を作らずに拒否する。
    let fixture = Fixture::new()?;
    let (_host, mut prepared) = prepared_project(&fixture, false)?;
    let mut wrong = ScriptedConfirm::typing("yes");
    let error = confirm(&mut prepared, true, &mut wrong).refused_because("the attempts run out")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProtectionNotConfirmed));
    assert_eq!(wrong.asked(), 3);
    Ok(())
}

#[test]
fn canceling_the_confirmation_changes_nothing_and_exits_130() -> Checked {
    let fixture = Fixture::new()?;
    let (host, mut prepared) = prepared_project(&fixture, false)?;

    let mut canceled = ScriptedConfirm::canceling();
    let error =
        confirm(&mut prepared, true, &mut canceled).refused_because("Esc and Ctrl-C leave")?;
    assert_eq!(error.exit_code(), ExitCode::Canceled);
    assert!(!host.removed_any(), "nothing is removed");
    Ok(())
}

#[test]
fn force_mode_needs_no_confirmation() -> Checked {
    let fixture = Fixture::new()?;
    let (_host, mut forced) = prepared_project(&fixture, true)?;
    let mut with_terminal = ScriptedConfirm::canceling();
    let confirmation = confirm(&mut forced, true, &mut with_terminal)
        .required_because("force mode skips the confirmation")?;
    assert!(confirmation.is_none());
    assert_eq!(with_terminal.asked(), 0);
    Ok(())
}

#[test]
fn a_non_interactive_run_without_force_is_refused_rather_than_skipped() -> Checked {
    // 非対話環境は、確認できないことを理由に拒否する。forceと同列に黙って進めない。
    let fixture = Fixture::new()?;
    let (_host, mut normal) = prepared_project(&fixture, false)?;
    let mut without_terminal = ScriptedConfirm::canceling();
    let error = confirm(&mut normal, false, &mut without_terminal)
        .refused_because("a non-interactive run cannot confirm a deletion")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProtectionNotConfirmed));
    assert_eq!(
        without_terminal.asked(),
        0,
        "no prompt is attempted without a terminal"
    );
    Ok(())
}

#[test]
fn the_project_lock_is_held_across_the_confirmation() -> Checked {
    let fixture = Fixture::new()?;
    let (_host, prepared) = prepared_project(&fixture, false)?;
    let lock_file = ProjectPaths::derive(
        &fixture.parent,
        &project_id("example-org/example-repo")?.canonical(),
    )
    .lock_file();

    // 確認を待つあいだも、別の実行はこの案件へ入れない。
    let waiting = std::time::Duration::ZERO;
    paths::acquire_exclusive_lock(
        &lock_file,
        waiting,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .refused_because("another run cannot reach the project while the confirmation is pending")?;

    // lockはPreparedとともに解放される。
    drop(prepared);
    // 解けるまで待つ。別のthreadのtestがforkした子は、execまでlock fileの複製を持つ。
    paths::acquire_exclusive_lock(
        &lock_file,
        LOCK_TIMEOUT,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("the lock is released with Prepared")?;
    Ok(())
}

#[test]
fn the_session_lease_is_held_across_the_confirmation() -> Checked {
    let fixture = Fixture::new()?;
    let (_host, prepared) = prepared_project(&fixture, false)?;
    let lease_file = ProjectPaths::derive(
        &fixture.parent,
        &project_id("example-org/example-repo")?.canonical(),
    )
    .session_lease_file();

    // 確認を待つあいだも、通常rebuild/destroyのexclusive session leaseはここへ入れない。
    let waiting = std::time::Duration::ZERO;
    paths::acquire_exclusive_lock(
        &lease_file,
        waiting,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .refused_because(
        "another normal destroy/rebuild cannot proceed while the confirmation is pending",
    )?;

    // leaseはPreparedとともに解放される。
    drop(prepared);
    // 解けるまで待つ。別のthreadのtestがforkした子は、execまでlock fileの複製を持つ。
    paths::acquire_exclusive_lock(
        &lease_file,
        LOCK_TIMEOUT,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("the session lease is released with Prepared")?;
    Ok(())
}

/// `.sbxm`から書き込みを取り上げ、cleanupを失敗させる。
fn seal(paths: &ProjectPaths) -> Checked<std::path::PathBuf> {
    let directory = paths
        .metadata_file()
        .parent()
        .required_because("the metadata lives in a directory")?
        .to_path_buf();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))
        .required_because("take away the write permission")?;
    Ok(directory)
}

fn unseal(directory: &std::path::Path) -> Checked {
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
        .required_because("give it back so the temporary directory can be removed")?;
    Ok(())
}

#[test]
fn a_cleanup_that_fails_before_the_commit_point_keeps_the_project_managed() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    let sealed = seal(&project.paths)?;
    let error = destroy(&host, &mut prepared).refused_because("the metadata cannot be removed")?;
    assert_eq!(error.first_id(), Some(ErrorId::CleanupFailed));
    assert!(
        project.paths.metadata_file().exists(),
        "the project is still managed, so destroy can be run again"
    );
    unseal(&sealed)?;
    Ok(())
}

/// 診断が示したpath。
fn reported_path(error: &Error) -> Option<String> {
    error.diagnostics()[0]
        .facts
        .iter()
        .find_map(|fact| match fact {
            crate::design::Fact::OneLine { label, value }
                if label.id == "diagnostic-path-label" =>
            {
                Some(value.as_str().to_string())
            }
            _ => None,
        })
}

#[test]
fn a_cache_that_cannot_be_removed_names_the_cache_and_keeps_the_project_managed() -> Checked {
    // 後片付けの失敗はcommit pointの手前で起こる。どのpathが残ったかを示さなければ、
    // 利用者はやり直す前に何を直せばよいか分からない。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    std::fs::create_dir_all(project.paths.cache_dir()).required()?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    let sealed = seal(&project.paths)?;
    let error =
        destroy(&host, &mut prepared).refused_because("the cache directory cannot be removed")?;
    assert_eq!(error.first_id(), Some(ErrorId::CleanupFailed));
    assert_eq!(
        reported_path(&error),
        Some(paths::display(&project.paths.cache_dir())),
        "the diagnostic names the path that is still there"
    );
    assert!(
        project.paths.metadata_file().exists(),
        "the project stays managed so destroy can be run again"
    );
    unseal(&sealed)?;
    Ok(())
}

#[test]
fn a_metadata_file_that_is_a_symlink_is_not_followed_and_the_project_stays_managed() -> Checked {
    // 管理解除のcommit pointであっても、symlinkの先は消さない。link自体を消して
    // 管理を解いたことにもしない。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    // metadataを読んだあとで、その位置がほかのfileへのlinkへ差し替えられた。
    let elsewhere = fixture.dir.path().join("elsewhere.yaml");
    std::fs::write(&elsewhere, b"not ours\n").required()?;
    std::fs::remove_file(project.paths.metadata_file()).required()?;
    std::os::unix::fs::symlink(&elsewhere, project.paths.metadata_file()).required()?;

    let error =
        destroy(&host, &mut prepared).refused_because("a symlinked metadata path is refused")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectPathSymlink));
    assert!(
        elsewhere.exists(),
        "what the link pointed at is left where it was"
    );
    assert!(
        project.paths.lock_file().exists(),
        "the run stops before it clears the lock file"
    );
    Ok(())
}

#[test]
fn a_sandbox_that_appears_after_the_plan_was_made_is_not_left_behind_silently() -> Checked {
    // 計画時に不在だったからといって、削除commandを省いた実行を成功にはできない。
    // confirmationは不在という観測へ結び付いており、remove直前の再評価でSandboxが
    // 現れていれば、fingerprintの不一致として拒否する。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    // 一覧は末尾から取り出される。prepareの観測では不在だが、remove直前の再評価では
    // 現れている状況を作る。それ以外の観測(worktree一覧やgit状態)は`clean_host`が
    // 既に揃えたものをそのまま使う。
    *host.listing.borrow_mut() = vec![running, "[]".to_string()];

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;
    assert_eq!(prepared.plan.state, ProjectState::NotCreated);

    let error = destroy(&host, &mut prepared).refused_because("the sandbox is listed after all")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProtectionStateChanged));
    assert!(
        !host.removed_any(),
        "the plan said there was nothing to remove: {:?}",
        host.calls()
    );
    assert!(
        project.paths.metadata_file().exists(),
        "the project stays managed so destroy can be run again"
    );
    Ok(())
}

#[test]
fn a_lock_file_left_behind_is_a_warning_because_the_project_is_already_unmanaged() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    // metadataは消えており、lock fileだけが残せない状態を作る。
    std::fs::remove_file(project.paths.metadata_file()).required()?;
    let sealed = seal(&project.paths)?;

    let outcome =
        destroy(&host, &mut prepared).required_because("the project is unmanaged already")?;
    assert_eq!(outcome.warnings.len(), 1, "the leftover is reported once");
    assert!(
        project.paths.lock_file().exists(),
        "the lock file is the thing that was left"
    );
    unseal(&sealed)?;
    Ok(())
}

#[test]
fn a_sandbox_that_survives_its_removal_keeps_the_management_data() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    // 削除後の一覧にも対象が残り続ける。
    let host = clean_host(&fixture, &project)?;

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    let error =
        destroy_on(&host, &mut prepared, &clock).refused_because("the sandbox is still there")?;
    assert_eq!(error.first_id(), Some(ErrorId::SandboxStillPresent));
    // 60秒の期限まで、2秒おきに読み直してから諦める。
    assert_eq!(
        *clock.slept.borrow(),
        vec![std::time::Duration::from_secs(2); 30]
    );
    assert!(
        !host.ran("secret rm"),
        "a sandbox that still exists keeps the token it was given"
    );
    assert!(
        project.paths.metadata_file().exists(),
        "the project stays managed so destroy can be run again"
    );
    Ok(())
}

/// 管理解除をcommitした案件として、registryから外す要求を組み立てる。
fn unregistration_of(project: &Registered) -> Unregistration {
    Unregistration {
        paths: project.paths.clone(),
        repository: project.metadata.repository.clone(),
    }
}

#[test]
fn unregistering_removes_the_entry_of_that_project_and_no_other() -> Checked {
    let fixture = Fixture::new()?;
    let target = fixture.register("example-org/example-repo")?;
    let other = fixture.register("other-org/other-repo")?;
    // metadataの削除が管理解除のcommit pointである。
    std::fs::remove_file(target.paths.metadata_file()).required_because("remove the metadata")?;

    assert!(
        unregister(&fixture.location, &unregistration_of(&target))
            .required_because("unregister")?
            .is_none()
    );

    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert_eq!(
        registry
            .entries()
            .iter()
            .map(|entry| entry.canonical_id().as_str())
            .collect::<Vec<_>>(),
        vec!["other-org/other-repo"]
    );
    assert!(
        other.paths.metadata_file().exists(),
        "another project is untouched"
    );
    // 利用者の成果物は残す。registryから外れたあとは未登録のhost artifactとして扱う。
    assert!(target.paths.root().is_dir());
    Ok(())
}

#[test]
fn an_entry_that_is_already_gone_is_not_an_error_to_remove_again() -> Checked {
    // registry entryの削除まで終えた直後に中断した実行は、同じcommandでやり直される。
    // 外すものが無い状態は、失敗ではなく何もしないことである。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let unregistration = unregistration_of(&project);
    std::fs::remove_file(project.paths.metadata_file()).required_because("remove the metadata")?;
    let mut guard =
        RegistryGuard::acquire(&fixture.location).required_because("acquire the registry lock")?;
    guard
        .remove(project.metadata.canonical_id())
        .required_because("remove the entry")?;
    drop(guard);

    assert!(
        unregister(&fixture.location, &unregistration)
            .required_because("an entry that is not there needs no removal")?
            .is_none(),
        "nothing is reported for an entry that was already removed"
    );
    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert!(registry.entries().is_empty());
    Ok(())
}

#[test]
fn a_project_root_that_is_gone_entirely_loses_its_entry() -> Checked {
    // rootごと消えていれば、その場所へ登録し直された案件はない。observeできない状態
    // ではなく、管理が解かれたことを確かめられた状態である。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let unregistration = unregistration_of(&project);
    std::fs::remove_dir_all(project.paths.root()).required_because("remove the project root")?;

    assert!(
        unregister(&fixture.location, &unregistration)
            .required_because("unregister")?
            .is_none(),
        "a root that is gone is not reported as a re-registration"
    );
    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert!(
        registry.find(project.metadata.canonical_id()).is_none(),
        "the entry of a project that no longer exists is removed"
    );
    Ok(())
}

#[test]
fn forced_recovery_refuses_a_missing_or_replaced_runtime_id() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    std::fs::remove_dir_all(project.paths.root()).required()?;
    let without_id = listed(&fixture, &project, "running")?;
    let original = without_id.replacen('{', r#"{"id":"a1","#, 1);
    let replacement = without_id.replacen('{', r#"{"id":"b2","#, 1);

    let host = FakeSbx::listing(&without_id);
    let error = planned(&fixture, &host, true).refused()?;
    assert_eq!(error.first_id(), Some(ErrorId::ExternalOutputUnparseable));
    assert!(!host.removed_any());

    for changed in ["[]", without_id.as_str(), replacement.as_str()] {
        let host = FakeSbx::listings(&[&original, changed]);
        let prepared = planned(&fixture, &host, true).required()?;
        let error = execute(
            &fixture.location,
            &host,
            prepared,
            None,
            poll(&ScriptedClock::default()),
            &mut SilentProgress,
        )
        .refused_because("the original Sandbox is no longer present")?;
        assert_eq!(error.first_id(), Some(ErrorId::ProtectionStateChanged));
        assert!(!host.removed_any());
        assert!(select::find(&fixture.location, &project_id("example-org/example-repo")?).is_ok());
    }
    Ok(())
}

#[test]
fn recovery_stops_if_the_project_directory_returns_while_waiting_for_confirmation() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let moved = fixture.dir.path().join("moved.project");
    std::fs::rename(project.paths.root(), &moved).required()?;
    let host = FakeSbx::listings(&["[]"]);
    let prepared = planned(&fixture, &host, false).required()?;

    std::fs::rename(moved, project.paths.root()).required()?;
    let error = prepared
        .lock_recovery(&fixture.location)
        .refused_because("the missing project returned before deletion")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProtectionStateChanged));
    assert!(project.paths.metadata_file().is_file());
    assert!(!host.removed_any());
    Ok(())
}

#[test]
fn recovery_stops_if_a_sandbox_appears_while_waiting_for_confirmation() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    std::fs::remove_dir_all(project.paths.root()).required()?;
    let appeared = listed(&fixture, &project, "running")?;
    let host = FakeSbx::listings(&["[]", &appeared]);
    let mut prepared = planned(&fixture, &host, false).required()?;
    let confirmation = confirm(
        &mut prepared,
        true,
        &mut ScriptedConfirm::typing("example-org/example-repo"),
    )
    .required()?;

    let error = execute(
        &fixture.location,
        &host,
        prepared,
        confirmation,
        poll(&clock),
        &mut SilentProgress,
    )
    .refused_because("registration cleanup was approved while the sandbox was absent")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectIncomplete));
    assert!(!host.removed_any());
    assert!(select::find(&fixture.location, &project_id("example-org/example-repo")?).is_ok());
    Ok(())
}

#[test]
fn recovery_keeps_secrets_and_checks_for_a_sandbox_until_unregistering() -> Checked {
    let id = project_id("example-org/example-repo")?;
    for reappears in [false, true] {
        let fixture = Fixture::new()?;
        let project = fixture.register("example-org/example-repo")?;
        std::fs::remove_file(project.paths.metadata_file()).required()?;
        let appeared = listed(&fixture, &project, "running")?;
        let final_listing = if reappears { &appeared } else { "[]" };
        let host = FakeSbx::listings(&["[]", "[]", final_listing]).answering(
            "secret ls --json",
            0,
            &custom_secret_listing(project.sandbox.as_str(), "sbx-cs-example"),
        );
        let mut prepared = planned(&fixture, &host, false).required()?;
        assert!(prepared.plan.keeps.iter().any(|target| matches!(
            target,
            Target::Described(message) if message.id == "destroy-target-all-secrets"
        )));
        assert!(!prepared.plan.removes.iter().any(|target| matches!(
            target,
            Target::Described(message) if message.id == "destroy-target-secret"
        )));
        let confirmation = confirm(
            &mut prepared,
            true,
            &mut ScriptedConfirm::typing("example-org/example-repo"),
        )
        .required()?;
        let outcome = execute(
            &fixture.location,
            &host,
            prepared,
            confirmation,
            poll(&ScriptedClock::default()),
            &mut SilentProgress,
        );

        if reappears {
            let error =
                outcome.refused_because("the sandbox appeared just before unregistering")?;
            assert_eq!(error.first_id(), Some(ErrorId::SandboxStillPresent));
        } else {
            outcome.required()?;
        }
        assert_eq!(select::find(&fixture.location, &id).is_ok(), reappears);
        assert!(!host.removed_any());
        assert!(!host.ran("secret"));
    }
    Ok(())
}

#[test]
fn a_root_whose_place_cannot_even_be_looked_at_keeps_the_entry() -> Checked {
    // rootの不在とrootを見られないことは違う。読めなかった実行は、entryを消して
    // 案件を発見不能にするより、読めなかったことを述べて止まる。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let unregistration = unregistration_of(&project);
    let parent = project
        .paths
        .root()
        .parent()
        .required_because("the project root has a parent")?
        .to_path_buf();
    std::fs::remove_dir_all(project.paths.root()).required_because("remove the project root")?;
    std::fs::remove_dir(&parent).required_because("remove the parent directory")?;
    // 親がdirectoryでなくなり、rootの位置はもう辿れない。
    std::fs::write(&parent, b"not a directory\n").required_because("put a file in its place")?;

    let error = unregister(&fixture.location, &unregistration)
        .refused_because("the place the root would be cannot be read")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectPathUnreadable));
    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert!(
        registry.find(project.metadata.canonical_id()).is_some(),
        "the entry stays until the state can be observed"
    );
    Ok(())
}

#[test]
fn a_project_registered_again_during_the_removal_keeps_its_entry() -> Checked {
    // destroyはmetadataを消してproject lockを手放したあとでregistry lockを取る。その
    // 隙間に同じ案件のaddが登録をやり直していれば、entryは新しい登録意図を指している。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(&fixture, &project)?, project.sandbox.as_str());
    expect_successful_removal(&host);
    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("example-org/example-repo")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    let unregistration = prepared.unregistration();
    destroy(&host, &mut prepared).required_because("destroy")?;
    drop(prepared);

    // project lockが空いているあいだに、別の実行のaddがmetadataを作り直した。
    metadata::create(&project.paths, &project.metadata)
        .required_because("register the project again")?;

    let warning = unregister(&fixture.location, &unregistration)
        .required_because("unregister")?
        .required_because("the re-registration is reported")?;
    assert_eq!(warning.description.id, "warning-project-registered-again");
    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert!(
        registry.find(project.metadata.canonical_id()).is_some(),
        "the project that was registered again stays discoverable"
    );
    Ok(())
}

#[test]
fn an_entry_that_names_another_root_is_left_to_the_run_that_recorded_it() -> Checked {
    // 同じcanonical project IDでも、別のrootを指すentryはこの実行が記録したものではない。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let unregistration = unregistration_of(&project);
    std::fs::remove_file(project.paths.metadata_file()).required_because("remove the metadata")?;

    // 別の実行が、entryを外して別のrootへ登録し直した。
    let mut guard =
        RegistryGuard::acquire(&fixture.location).required_because("acquire the registry lock")?;
    guard
        .remove(project.metadata.canonical_id())
        .required_because("remove the entry")?;
    drop(guard);
    let elsewhere = fixture.dir.path().join("elsewhere.project");
    std::fs::create_dir_all(&elsewhere).required_because("create the other root")?;
    fixture.record(&elsewhere, project.metadata.repository.clone())?;

    let warning = unregister(&fixture.location, &unregistration)
        .required_because("unregister")?
        .required_because("an entry another run recorded is reported")?;
    assert_eq!(warning.description.id, "warning-project-registered-again");
    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert_eq!(
        registry
            .find(project.metadata.canonical_id())
            .required_because("the entry stays")?
            .project_root(),
        elsewhere,
        "the registration of the other run is untouched"
    );
    Ok(())
}

#[test]
fn a_root_that_cannot_be_verified_keeps_the_entry_instead_of_guessing() -> Checked {
    // 再登録の有無を観測できなければ、管理解除が維持されているとみなさない。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let unregistration = unregistration_of(&project);
    std::fs::remove_dir_all(project.paths.root()).required_because("remove the project root")?;
    std::fs::write(project.paths.root(), b"not a project root\n")
        .required_because("put a file in its place")?;

    let error = unregister(&fixture.location, &unregistration)
        .refused_because("a root that is not a directory cannot be verified")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectPathUnexpectedType));
    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert!(
        registry.find(project.metadata.canonical_id()).is_some(),
        "the entry stays until the state can be observed"
    );
    Ok(())
}

#[test]
fn an_entry_left_behind_by_a_crash_after_the_commit_point_is_tolerated() -> Checked {
    // metadata削除後、registry entry削除前に中断すると、不整合entryが残り得る。
    // 通常modeで推測して消さず、read-onlyの観測へ残す。
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    std::fs::remove_file(project.paths.metadata_file()).required_because("remove the metadata")?;

    let registry =
        crate::registry::load(&fixture.location).required_because("the registry stays valid")?;
    assert_eq!(registry.entries().len(), 1);

    let error = select::find(&fixture.location, &project_id("example-org/example-repo")?)
        .and_then(select::Candidate::lock)
        .refused_because("the project cannot be worked on")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectIncomplete));
    Ok(())
}

#[test]
fn a_local_project_is_removed_without_a_token_and_keeps_its_host_repository() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register_local("/srv/code/app/.git", "app")?;
    let scopes = format!("refs/heads/ refs/tags/ refs/sbx/{}/", project.sandbox);
    // hostのmainがworktreeのcommitへ届く。
    let host = clean_host(&fixture, &project)?.answering(
        &format!("for-each-ref --format=%(refname) --contains={COMMIT} {scopes}"),
        0,
        "refs/heads/main\n",
    );
    expect_successful_removal(&host);

    let mut prepared = prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&project_id("local/app")?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        false,
        &host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare")?;

    assert!(
        !describes(&prepared.plan, "destroy-target-secret"),
        "no token is registered for a host repository"
    );
    assert_eq!(
        prepared.plan.keeps.first().and_then(path_of),
        Some("/srv/code/app/.git"),
        "the host repository is kept where it was added"
    );
    let outcome = destroy(&host, &mut prepared).required_because("destroy")?;
    assert_eq!(
        outcome.re_register,
        "sbxm add --local /srv/code/app/.git --worktrees 1"
    );
    assert!(host.removed(project.sandbox.as_str()));
    assert!(
        !host
            .calls()
            .iter()
            .any(|args| args.first().is_some_and(|arg| arg == "secret")),
        "{:?}",
        host.calls()
    );
    assert!(!project.paths.metadata_file().exists());
    Ok(())
}

fn planned(
    fixture: &Fixture,
    host: &dyn crate::boundary::host::HostEnvironment,
    force: bool,
) -> Result<Prepared> {
    let clock = ScriptedClock::default();
    prepare(
        Selection {
            location: &fixture.location,
            requested: Some(&crate::project::ProjectId::parse(
                "example-org/example-repo",
            )?),
            prompt: &mut ScriptedPrompt::choosing(0),
        },
        force,
        host,
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
}

/// 検査を通る稼働中のSandboxを持つ案件と、そのhost。
fn running_project(fixture: &Fixture) -> Checked<(Registered, FakeSbx)> {
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(clean_host(fixture, &project)?, project.sandbox.as_str());
    Ok((project, host))
}

fn listed(fixture: &Fixture, project: &Registered, state: &str) -> Checked<String> {
    Ok(format!("[{}]", fixture.entry(project, state)?))
}

fn set_mode(path: &std::path::Path, mode: u32) -> Checked {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).required()
}

#[test]
fn destroy_does_not_take_a_lock_it_cannot_trust() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    std::fs::write(project.paths.lock_file(), b"").required()?;
    set_mode(&project.paths.lock_file(), 0o644)?;

    let error = planned(&fixture, &host, false).refused_because("an unsafe lock")?;

    assert_eq!(
        error.first_id(),
        Some(ErrorId::ProjectFilePermissionTooOpen)
    );
    assert!(host.calls().is_empty());
    Ok(())
}

#[test]
fn an_unreadable_listing_stops_the_plan() -> Checked {
    let fixture = Fixture::new()?;
    let (_, host) = running_project(&fixture)?;
    *host.listing.borrow_mut() = vec!["not json".to_string()];

    let error = planned(&fixture, &host, false).refused_because("an unreadable listing")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalOutputUnparseable));
    Ok(())
}

#[test]
fn a_sandbox_listed_twice_is_not_planned_for_removal() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let entry = fixture.entry(&project, "running")?;
    *host.listing.borrow_mut() = vec![format!("[{entry},{entry}]")];

    let error = planned(&fixture, &host, false).refused_because("two sandboxes")?;

    assert_eq!(error.first_id(), Some(ErrorId::SandboxNameCollision));
    Ok(())
}

#[test]
fn a_stopped_sandbox_that_does_not_start_is_not_planned() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    *host.listing.borrow_mut() = vec![listed(&fixture, &project, "stopped")?];
    let host = host.answering(&format!("exec {} -- /bin/true", project.sandbox), 1, "");

    let error = planned(&fixture, &host, false).refused_because("the start fails")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandFailed));
    Ok(())
}

#[test]
fn a_stopped_sandbox_that_never_runs_is_not_planned() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    *host.listing.borrow_mut() = vec![listed(&fixture, &project, "stopped")?];

    let error = planned(&fixture, &host, false).refused_because("it never runs")?;

    assert_eq!(error.first_id(), Some(ErrorId::SandboxNotRunning));
    Ok(())
}

/// Sandbox内のbare repositoryの有無を確かめる起動。
fn bare_probe(project: &Registered) -> String {
    let layout = SandboxLayout::new(project.metadata.canonical_id());
    format!(
        "exec {} -- sh -c {BARE_GIT_DIR_PROBE} sh {}",
        project.sandbox,
        layout.bare_git_dir()
    )
}

#[test]
fn a_sandbox_whose_repository_cannot_be_observed_is_not_planned() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let host = host.answering(&bare_probe(&project), 0, "");

    let error = planned(&fixture, &host, false).refused_because("an unobservable repository")?;

    assert_eq!(
        error.first_id(),
        Some(ErrorId::WorktreeInventoryUnobservable)
    );
    Ok(())
}

#[test]
fn a_detached_project_without_its_start_branch_is_not_planned() -> Checked {
    let fixture = Fixture::new()?;
    let (mut project, host) = running_project(&fixture)?;
    project.metadata.provisioning.mode = CreationMode::Detached;
    project.metadata.provisioning.start_ref = None;
    metadata::update(&project.paths, &project.metadata).required()?;

    let error = planned(&fixture, &host, false).refused_because("no start branch")?;

    assert_eq!(error.first_id(), Some(ErrorId::MetadataInvalidValue));
    Ok(())
}

#[test]
fn an_unreadable_listing_after_the_confirmation_removes_nothing() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let mut prepared = planned(&fixture, &host, false).required()?;
    *host.listing.borrow_mut() = vec!["not json".to_string()];

    let error = destroy(&host, &mut prepared).refused_because("an unreadable listing")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalOutputUnparseable));
    assert!(!host.removal_requested(project.sandbox.as_str()));
    Ok(())
}

#[test]
fn a_repository_that_cannot_be_observed_again_removes_nothing() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let host = host.answering_in_turn(&bare_probe(&project), &[(0, "probed"), (0, "")]);
    let mut prepared = planned(&fixture, &host, false).required()?;

    let error = destroy(&host, &mut prepared).refused_because("an unobservable repository")?;

    assert_eq!(
        error.first_id(),
        Some(ErrorId::WorktreeInventoryUnobservable)
    );
    assert!(!host.removal_requested(project.sandbox.as_str()));
    Ok(())
}

#[test]
fn force_without_a_sandbox_stops_when_the_absence_cannot_be_read() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let host = no_secrets(
        FakeSbx::listings(&["[]", "not json"]),
        project.sandbox.as_str(),
    );
    let mut prepared = planned(&fixture, &host, true).required()?;

    let error = destroy(&host, &mut prepared).refused_because("an unreadable listing")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalOutputUnparseable));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn force_without_a_sandbox_stops_when_one_has_appeared() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let appeared = listed(&fixture, &project, "running")?;
    let host = no_secrets(
        FakeSbx::listings(&["[]", &appeared]),
        project.sandbox.as_str(),
    );
    let mut prepared = planned(&fixture, &host, true).required()?;

    let error = destroy(&host, &mut prepared).refused_because("a sandbox appeared")?;

    assert_eq!(error.first_id(), Some(ErrorId::SandboxStillPresent));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

fn unregistration(project: &Registered) -> Unregistration {
    Unregistration {
        paths: project.paths.clone(),
        repository: project.metadata.repository.clone(),
    }
}

#[test]
fn an_unsafe_registry_lock_keeps_the_entry() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let lock = fixture.location.registry_lock();
    std::fs::write(&lock, b"").required()?;
    set_mode(&lock, 0o644)?;

    let error = unregister(&fixture.location, &unregistration(&project))
        .refused_because("an unsafe registry lock")?;

    assert_eq!(error.first_id(), Some(ErrorId::ConfigPermissionTooOpen));
    Ok(())
}

#[test]
fn an_unreadable_metadata_keeps_the_entry() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    std::fs::write(project.paths.metadata_file(), b"not: [valid").required()?;

    let error = unregister(&fixture.location, &unregistration(&project))
        .refused_because("the metadata cannot be read")?;

    assert_eq!(error.first_id(), Some(ErrorId::MetadataInvalidSyntax));
    Ok(())
}

#[test]
fn a_destroy_stops_at_any_step_that_does_not_answer() -> Checked {
    let destroyed = |host: &dyn crate::boundary::host::HostEnvironment,
                     fixture: &Fixture|
     -> Result<DestroyOutcome> {
        let clock = ScriptedClock::default();
        let mut prepared = prepare(
            Selection {
                location: &fixture.location,
                requested: Some(&crate::project::ProjectId::parse(
                    "example-org/example-repo",
                )?),
                prompt: &mut ScriptedPrompt::choosing(0),
            },
            false,
            host,
            &fixture.workspace_root,
            poll(&clock),
            &mut SilentProgress,
        )?;
        let sandbox = prepared.plan.sandbox.clone();
        match confirm(&mut prepared, true, &mut ScriptedConfirm::typing(&sandbox))? {
            Some(confirmation) => execute_confirmed(
                host,
                &prepared,
                confirmation,
                poll(&clock),
                &mut SilentProgress,
            ),
            None => execute_bypassed(host, &prepared, poll(&clock), &mut SilentProgress),
        }
    };
    let arrange = || -> Checked<(Fixture, FakeSbx)> {
        let fixture = Fixture::new()?;
        let (_, host) = running_project(&fixture)?;
        expect_successful_removal(&host);
        Ok((fixture, host))
    };
    let (fixture, host) = arrange()?;
    let recorded = crate::testing::host::FailingAt::recording(host);
    destroyed(&recorded, &fixture).required_because("every step answers")?;
    for (at, step) in recorded.calls().iter().enumerate() {
        // hostに保存済みの先端は、保護を緩める側の事実である。読めなければ足さず、保護は
        // 拒否する側へ倒れる。消えて困るものが無いこの案件では、読めなくても止まらない。
        if step.contains("%(objectname) refs/sbx/") {
            continue;
        }
        let (fixture, host) = arrange()?;
        let failing = crate::testing::host::FailingAt::timing_out(host, at);
        assert!(destroyed(&failing, &fixture).is_err(), "{step}");
    }
    Ok(())
}

/// tokenの登録を1件持つ案件を、`host`の答えで消す。
fn destroyed_with_registration(
    change: impl Fn(FakeSbx, &str) -> FakeSbx,
) -> Checked<(
    Fixture,
    crate::testing::project::Registered,
    Result<DestroyOutcome>,
)> {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let sandbox = project.sandbox.as_str().to_string();
    let host = change(clean_host(&fixture, &project)?, &sandbox);
    expect_successful_removal(&host);
    let mut prepared = planned(&fixture, &host, false).required()?;
    let outcome = destroy(&host, &mut prepared);
    Ok((fixture, project, outcome))
}

#[test]
fn a_token_registration_that_cannot_be_removed_keeps_the_project_managed() -> Checked {
    let (_fixture, project, outcome) = destroyed_with_registration(|host, sandbox| {
        host.answering_in_turn(
            "secret ls --json",
            &[(0, &custom_secret_listing(sandbox, "sbx-cs-example"))],
        )
        .answering(
            &format!("secret rm --sandbox {sandbox} --placeholder sbx-cs-example --force"),
            1,
            "",
        )
    })?;

    let error = outcome.refused_because("the registration stays")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandFailed));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn registrations_that_cannot_be_listed_after_the_removal_keep_the_project_managed() -> Checked {
    let (_fixture, project, outcome) = destroyed_with_registration(|host, sandbox| {
        host.answering_in_turn(
            "secret ls --json",
            &[
                (0, &custom_secret_listing(sandbox, "sbx-cs-example")),
                (1, ""),
            ],
        )
    })?;

    let error = outcome.refused_because("what is left is unknown")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandFailed));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

/// 案件を1件登録し、`listings`の一覧を呼ばれる順に返すhostで消す。
fn destroyed_seeing(
    force: bool,
    listings: impl Fn(&Fixture, &Registered) -> Checked<Vec<String>>,
) -> Checked<(Fixture, Registered, FakeSbx, Result<DestroyOutcome>)> {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let mut listed = listings(&fixture, &project)?;
    listed.reverse();
    *host.listing.borrow_mut() = listed;
    let mut prepared = planned(&fixture, &host, force).required()?;
    let outcome = destroy(&host, &mut prepared);
    Ok((fixture, project, host, outcome))
}

fn twice(fixture: &Fixture, project: &Registered) -> Checked<String> {
    let entry = fixture.entry(project, "running")?;
    Ok(format!("[{entry},{entry}]"))
}

#[test]
fn force_without_a_sandbox_stops_when_the_absence_is_ambiguous() -> Checked {
    let (_fixture, project, host, outcome) = destroyed_seeing(true, |fixture, project| {
        Ok(vec!["[]".to_string(), twice(fixture, project)?])
    })?;

    let error = outcome.refused_because("two sandboxes share the name")?;

    assert_eq!(error.first_id(), Some(ErrorId::SandboxNameCollision));
    assert!(!host.removed_any());
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_confirmed_destroy_stops_when_the_sandbox_is_listed_twice() -> Checked {
    let (_fixture, project, host, outcome) = destroyed_seeing(false, |fixture, project| {
        Ok(vec![
            listed(fixture, project, "running")?,
            twice(fixture, project)?,
        ])
    })?;

    let error = outcome.refused_because("two sandboxes share the name")?;

    assert_eq!(error.first_id(), Some(ErrorId::SandboxNameCollision));
    assert!(!host.removed_any());
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_removal_whose_result_cannot_be_listed_keeps_the_project_managed() -> Checked {
    let (_fixture, project, _, outcome) = destroyed_seeing(false, |fixture, project| {
        Ok(vec![
            listed(fixture, project, "running")?,
            listed(fixture, project, "running")?,
            "not json".to_string(),
        ])
    })?;

    let error = outcome.refused_because("the removal is not confirmed")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalOutputUnparseable));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_forced_removal_that_does_not_answer_keeps_the_project_managed() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let prepared = planned(&fixture, &host, true).required()?;
    let host = crate::testing::host::Unrunnable::timing_out(host, "--request DELETE");
    let clock = ScriptedClock::default();

    let error = execute_bypassed(&host, &prepared, poll(&clock), &mut SilentProgress)
        .refused_because("the removal does not answer")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandTimeout));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

/// 止まっているSandboxを持つ案件を、起動したあとの一覧が`after_start`になるhostで計画する。
fn planned_from_stopped(
    arrange: impl Fn(&Fixture, &Registered) -> Checked<Vec<String>>,
) -> Checked<(Fixture, FakeSbx, Result<Prepared>)> {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let mut listed = arrange(&fixture, &project)?;
    listed.reverse();
    *host.listing.borrow_mut() = listed;
    let prepared = planned(&fixture, &host, false);
    Ok((fixture, host, prepared))
}

#[test]
fn a_started_sandbox_that_is_listed_twice_is_not_planned() -> Checked {
    let (_fixture, _, prepared) = planned_from_stopped(|fixture, project| {
        Ok(vec![
            listed(fixture, project, "stopped")?,
            twice(fixture, project)?,
        ])
    })?;

    let error = prepared.refused_because("two sandboxes share the name")?;

    assert_eq!(error.first_id(), Some(ErrorId::SandboxNameCollision));
    Ok(())
}

#[test]
fn a_stopped_sandbox_whose_workspace_root_others_can_enter_is_not_started() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    *host.listing.borrow_mut() = vec![listed(&fixture, &project, "stopped")?];
    let workspace = fixture.workspace_root.join(project.sandbox.as_str());
    std::fs::create_dir_all(&workspace).required()?;
    set_mode(&workspace, 0o700)?;
    set_mode(&fixture.workspace_root, 0o755)?;

    let error = planned(&fixture, &host, false).refused_because("the root is not private")?;

    assert_eq!(
        error.first_id(),
        Some(ErrorId::ProjectFilePermissionTooOpen)
    );
    assert!(!host.ran("/bin/true"), "{:?}", host.calls());
    Ok(())
}

#[test]
fn a_token_registration_removal_that_does_not_answer_keeps_the_project_managed() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let sandbox = project.sandbox.as_str().to_string();
    let host = clean_host(&fixture, &project)?.answering(
        "secret ls --json",
        0,
        &custom_secret_listing(&sandbox, "sbx-cs-example"),
    );
    expect_successful_removal(&host);
    let mut prepared = planned(&fixture, &host, false).required()?;
    let host = crate::testing::host::Unrunnable::timing_out(host, "secret rm");

    let confirmation = confirm(&mut prepared, true, &mut ScriptedConfirm::typing(&sandbox))?
        .required_because("the normal mode asks")?;
    let clock = ScriptedClock::default();
    let error = execute_confirmed(
        &host,
        &prepared,
        confirmation,
        poll(&clock),
        &mut SilentProgress,
    )
    .refused_because("the removal of the registration does not answer")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandTimeout));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_removal_followed_by_two_sandboxes_of_the_name_keeps_the_project_managed() -> Checked {
    let (_fixture, project, _, outcome) = destroyed_seeing(false, |fixture, project| {
        Ok(vec![
            listed(fixture, project, "running")?,
            listed(fixture, project, "running")?,
            twice(fixture, project)?,
        ])
    })?;

    let error = outcome.refused_because("the removal is not confirmed")?;

    assert_eq!(error.first_id(), Some(ErrorId::SandboxNameCollision));
    assert!(project.paths.metadata_file().exists());
    Ok(())
}

#[test]
fn a_stopped_sandbox_whose_workspace_became_a_symlink_is_not_started() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    *host.listing.borrow_mut() = vec![listed(&fixture, &project, "stopped")?];
    let elsewhere = fixture.workspace_root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).required()?;
    let workspace = fixture.workspace_root.join(project.sandbox.as_str());
    std::fs::remove_dir_all(&workspace).required()?;
    std::os::unix::fs::symlink(&elsewhere, &workspace).required()?;

    let error = planned(&fixture, &host, false).refused_because("the workspace is a symlink")?;

    assert_eq!(error.first_id(), Some(ErrorId::ProjectPathSymlink));
    assert!(!host.ran("/bin/true"), "{:?}", host.calls());
    Ok(())
}

#[test]
fn an_untracked_record_without_a_path_is_not_read_as_clean() -> Checked {
    let fixture = Fixture::new()?;
    let (project, host) = running_project(&fixture)?;
    let layout = SandboxLayout::new(project.metadata.canonical_id());
    let host = host.answering(
        &format!(
            "exec {} -- git -C {} status --porcelain=v2 -z --untracked-files=all",
            project.sandbox,
            layout.worktree(0)
        ),
        0,
        "? \0",
    );

    let error = planned(&fixture, &host, false).refused_because("the status is not usable")?;

    assert_eq!(error.first_id(), Some(ErrorId::WorktreeStatusUnobservable));
    Ok(())
}

#[test]
fn an_inspection_interrupted_by_the_user_removes_nothing() -> Checked {
    let fixture = Fixture::new()?;
    let (_, host) = running_project(&fixture)?;
    let host = crate::testing::host::Unrunnable::canceled(host, "worktree list");

    let error = planned(&fixture, &host, false).refused_because("the inspection did not finish")?;

    // 検査は観測の失敗をすべて拒否の理由へ収める。診断を持たない中断も、観測できなかった
    // ものとして拒む。
    assert_eq!(
        error.first_id(),
        Some(ErrorId::WorktreeInventoryUnobservable)
    );
    assert!(!host.inner.removed_any());
    Ok(())
}
