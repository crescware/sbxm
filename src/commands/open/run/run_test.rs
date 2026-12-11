use crate::boundary::host::protocol::RootDiskUsage;
use crate::commands::{Context, open::Args};
use crate::design::prompt::{RecordedScreen, ScriptedKeys};
use crate::design::{PromptUi, RenderingPolicy, Ui};
use crate::diagnostics::{ErrorId, ExitCode, Result};
use crate::i18n::Locale;
use crate::project::{ProjectId, SandboxLayout};
use crate::support::disk::DiskObservation;

use crate::testing::outcome::{Checked, Refused, Required};
use crate::testing::recorded_output::RecordedOutput;

use super::*;
use crate::boundary::host::{OutputPolicy as CommandOutputPolicy, TimeoutClass};
use crate::design::SilentProgress;
use crate::metadata::{self, RebuildIntent};
use crate::paths::{self, LOCK_TIMEOUT, PRIVATE_FILE_MODE, PathScope};
use crate::testing::host::{FakeSbx, assert_lifecycle, isolated_agent};
use crate::testing::poll::poll;
use crate::testing::project::{Fixture, Registered, project_id};
use crate::testing::prompt::ScriptedPrompt;
use crate::testing::scripted_clock::ScriptedClock;
use std::fmt::Write as _;
use std::time::Duration;

/// Docker疎通とworktree一覧に応答するhost。
///
/// `open`は、intentが無い案件でも観測のためにSandbox内部（bare repository、git
/// identity、custom secretのplaceholder）を毎回確かめる。ここで作るhostは、
/// registerした案件がその意味でも完成済みであるように答える。
fn ready(host: FakeSbx, project: &Registered) -> Checked<FakeSbx> {
    // `open`はintentが無い場合も観測のために現在のDockerfileを読む。書く内容の
    // digestが`project.metadata.provisioning.dockerfile_sha256`と一致する必要はない
    // （それはこのファイルの範囲では`Ready`到達後の世代一致検査の対象であり、この
    // helperを使うtestが確かめる事実ではない）。既に別のtestがこのpathへ
    // 書いている場合は上書きしない。
    let dockerfile = project.paths.dockerfile();
    if !dockerfile.exists() {
        std::fs::write(&dockerfile, b"FROM example:test\n")
            .required_because("write a readable Dockerfile for the open fixture")?;
    }
    let layout = SandboxLayout::new(project.metadata.canonical_id());
    let mut listing = format!("worktree {}\0bare\0\0", layout.bare_root());
    for index in 0..project.metadata.provisioning.requested_worktrees {
        let _ = write!(
            listing,
            "worktree {}/{}\0branch refs/heads/main\0\0",
            layout.bare_root(),
            layout.worktree_name(index)
        );
    }
    let host = isolated_agent(
        host.answering("version --format {{.Server.Version}}", 0, "27.0.3\n"),
        project.sandbox.as_str(),
    );
    let host = host.answering(
        &format!(
            "exec {} -- git --git-dir {} worktree list --porcelain -z",
            project.sandbox,
            layout.bare_git_dir()
        ),
        0,
        &listing,
    );
    let host = host.answering(
        &format!("exec {} -- df -Pk /", project.sandbox),
        0,
        "Filesystem     1024-blocks      Used Available Capacity Mounted on\noverlay          20466256  14502976   4898320       75% /\n",
    );
    Ok(interior_ready(host, project, &layout))
}

/// bare repository、managed worktree、git identity、custom secretのplaceholderが
/// 揃っていることに答えるhost。`open`が観測できたintent無しの案件を、実際に完成済み
/// として扱ってよいように答える。
fn interior_ready(host: FakeSbx, project: &Registered, layout: &SandboxLayout) -> FakeSbx {
    let git_dir = layout.bare_git_dir();
    let host = host
        .answering(
            &format!(
                "exec {} -- git --git-dir {git_dir} rev-parse --is-bare-repository",
                project.sandbox
            ),
            0,
            "true\n",
        )
        .answering(
            &format!(
                "exec {} -- git --git-dir {git_dir} config --get-all remote.origin.url",
                project.sandbox
            ),
            0,
            &format!(
                "{}\n",
                crate::git::https_remote_url("Example-Org", "Example-Repo")
            ),
        )
        .answering(
            &format!(
                "exec {} -- git --git-dir {git_dir} config --get-all remote.origin.fetch",
                project.sandbox
            ),
            0,
            &format!("{}\n", crate::support::repository::FETCH_REFSPEC),
        );
    let identity = crate::testing::metadata::git_identity();
    let mut host = host
        .answering(
            &format!(
                "exec {} -- git config --global --get user.name",
                project.sandbox
            ),
            0,
            &format!("{}\n", identity.user_name),
        )
        .answering(
            &format!(
                "exec {} -- git config --global --get user.email",
                project.sandbox
            ),
            0,
            &format!("{}\n", identity.user_email),
        );
    // observeは`worktree list`ではなく、path単位の実在確認とworktree登録の照合で
    // managed worktreeを確かめる。宣言された本数だけ、同じ答えを揃える。
    for index in 0..project.metadata.provisioning.requested_worktrees {
        let worktree_path = layout.worktree(index);
        host = host
            .answering(
                &format!(
                    "exec {} -- git -C {worktree_path} rev-parse --path-format=absolute --git-common-dir",
                    project.sandbox
                ),
                0,
                &format!("{git_dir}\n"),
            )
            .answering(
                &format!("exec {} -- git -C {worktree_path} rev-parse HEAD", project.sandbox),
                0,
                "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2\n",
            );
    }
    let host = host.answering(
        &format!(
            "exec {} -- git config --global --get credential.https://github.com.helper",
            project.sandbox
        ),
        0,
        "!f() { echo username=x; echo password=sbx-cs-example; }; f\n",
    );
    let host = host.answering(
        &format!(
            "exec {} -- sh -c if [ ! -e \"$1\" ] && [ ! -L \"$1\" ]; then exit 44; fi; exec cat -- \"$1\" sh /etc/profile.d/sbxm-github-token.sh",
            project.sandbox
        ),
        0,
        "# Written by sbxm. The placeholder is substituted by the Docker Sandboxes proxy.\n\
         export GH_TOKEN=sbx-cs-example\n\
         export GITHUB_TOKEN=sbx-cs-example\n",
    );
    crate::testing::host::registered_secret(host, project.sandbox.as_str())
}

fn prepare_for(fixture: &Fixture, host: &FakeSbx) -> Result<Prepared> {
    prepare_for_index(fixture, host, None)
}

fn prepare_for_index(fixture: &Fixture, host: &FakeSbx, index: Option<u32>) -> Result<Prepared> {
    prepare_on(fixture, host, index, &ScriptedClock::default())
}

/// `prepare_for_index`を、起動を待つあいだを`clock`で数えて行う。
fn prepare_on(
    fixture: &Fixture,
    host: &FakeSbx,
    index: Option<u32>,
    clock: &ScriptedClock,
) -> Result<Prepared> {
    prepare(
        &fixture.location,
        &fixture.config,
        None,
        index,
        host,
        &mut ScriptedPrompt::choosing(0),
        &fixture.workspace_root,
        poll(clock),
        &mut SilentProgress,
    )
}

#[test]
fn a_running_project_is_opened_without_touching_the_daemon() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let prepared = prepare_for(&fixture, &host).required_because("prepare")?;

    assert_eq!(prepared.ssh_host, format!("{}.sbx", project.sandbox));
    assert_eq!(
        prepared.working_directory,
        "/home/agent/work/example-repo/example-repo.tree-0"
    );
    assert_eq!(prepared.missing_worktree_index, None);
    // daemonを止めるには動作中のSandboxを止める必要があり、接続のたびに
    // ほかの作業を巻き込むことになる。sbxmはdaemonを操作しない。
    assert!(
        !host.ran("daemon stop") && !host.ran("daemon start"),
        "the daemon is left alone: {:?}",
        host.calls()
    );
    assert!(
        !host.ran("/bin/true"),
        "a running sandbox is not started again: {:?}",
        host.calls()
    );
    assert_eq!(
        prepared.disk,
        DiskObservation::Observed(RootDiskUsage {
            free_kib: 4_898_320,
            usable_kib: 19_401_296,
            capacity_percent: 75,
        })
    );
    Ok(())
}

#[test]
fn a_running_project_reads_the_sandbox_listing_once_after_the_lock() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    prepare_for(&fixture, &host).required_because("prepare")?;

    // project lockの後に1回読んだ一覧を、runningの確認にも完全観測にも使う。同じlockの
    // 下でSandboxのrecordを変えるのは自分の起動だけであり、ここでは起動していない。
    let listings = host
        .calls()
        .iter()
        .filter(|call| call.join(" ") == "ls --json")
        .count();
    assert_eq!(listings, 1, "{:?}", host.calls());
    Ok(())
}

#[test]
fn a_stopped_project_reads_the_sandbox_listing_once_before_and_once_after_starting() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    // mount元のdirectoryが消えており、起動の前にworkspaceを戻す。
    let stopped = format!("[{}]", fixture.declared_entry(&project, "stopped"));
    let running = format!("[{}]", fixture.declared_entry(&project, "running"));
    let host = ready(FakeSbx::listings(&[&stopped, &running]), &project)?;

    prepare_on(&fixture, &host, None, &clock).required_because("prepare")?;

    // project lockの後に読んだ一覧を、workspaceの復元にも使う。読み直すのは、自分が
    // Sandboxを起動してrunningを待つときだけである。
    let calls = host.calls();
    let listings = calls
        .iter()
        .filter(|call| call.join(" ") == "ls --json")
        .count();
    assert_eq!(listings, 2, "{calls:?}");
    assert!(host.ran("/bin/true"), "{calls:?}");
    Ok(())
}

#[test]
fn disk_usage_is_observed_exactly_once_after_the_sandbox_is_confirmed_running() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    prepare_for(&fixture, &host).required_because("prepare")?;

    let df_calls = host
        .calls()
        .iter()
        .filter(|call| call.contains(&"df".to_string()))
        .count();
    assert_eq!(df_calls, 1, "{:?}", host.calls());
    assert_eq!(host.spec("df -Pk /")?.timeout, TimeoutClass::Probe);
    Ok(())
}

#[test]
fn a_sandbox_missing_df_is_reported_before_ssh_handover() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?.answering(
        &format!("exec {} -- df -Pk /", project.sandbox),
        127,
        "",
    );

    let (code, stderr) = {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = {
            let policy = RenderingPolicy::plain();
            let mut ui = Ui::capture(Locale::En, policy, &mut stdout, &mut stderr);
            let mut prompt = PromptUi::new(
                Locale::En,
                policy.stderr,
                Box::new(ScriptedKeys::confirming()),
                Box::new(RecordedScreen::new()),
            );
            let context = Context {
                location: &fixture.location,
                workspace_root: &fixture.workspace_root,
                clock: &clock,
                locale: Locale::En,
                can_prompt: false,
            };
            crate::commands::open::exec(
                &Args {
                    project: Some(project_id("example-org/example-repo")?),
                    index: None,
                },
                &context,
                &mut ui,
                &host,
                &mut prompt,
            )
        };
        (
            code,
            String::from_utf8(stderr).required_because("open stderr is UTF-8")?,
        )
    };

    assert_eq!(code, ExitCode::Success);
    assert!(stderr.contains("DISK"), "{stderr:?}");
    assert!(stderr.contains("is not available"), "{stderr:?}");

    let ssh = host.spec(&format!("{}.sbx", project.sandbox))?;
    assert_eq!(ssh.program, "ssh");
    assert_eq!(
        ssh.args,
        vec![
            "-t".to_string(),
            format!("{}.sbx", project.sandbox),
            format!(
                "cd '{}' && exec \"${{SHELL:-/bin/sh}}\" -l",
                SandboxLayout::new(project.metadata.canonical_id()).bare_root()
            ),
        ]
    );
    assert_eq!(
        ssh.output(),
        CommandOutputPolicy::HandOver,
        "the terminal is handed over even when disk observation is unavailable"
    );
    Ok(())
}

#[test]
fn a_selected_worktree_becomes_the_ssh_starting_directory() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let prepared = prepare_for_index(&fixture, &host, Some(0))
        .required_because("prepare the selected worktree")?;

    assert_eq!(
        prepared.working_directory,
        "/home/agent/work/example-repo/example-repo.tree-0"
    );
    assert_eq!(prepared.missing_worktree_index, None);
    Ok(())
}

#[test]
fn an_interactive_index_the_locked_metadata_no_longer_declares_falls_back_to_the_repository_root()
-> Checked {
    // promptが範囲を読んだあと、lockを取るまでに案件のmetadataが宣言するworktreeが減った
    // 場合に当たる。`apply`は減らさないが、destroyしてから少ない数で追加し直すことや、
    // metadataを手で書き換えることで起こり得る。決め打ちのpromptは範囲へ収めずに値を
    // 返すため、時機に依らずこの状況を作れる。
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let prepared = prepare(
        &fixture.location,
        &fixture.config,
        None,
        None,
        &host,
        &mut ScriptedPrompt::choosing_worktree(4),
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("an index outside the locked metadata still opens the project")?;

    assert_eq!(
        prepared.working_directory, "/home/agent/work/example-repo",
        "the session starts where `--index` would, not in a worktree guessed for the user"
    );
    assert_eq!(
        prepared.missing_worktree_index,
        Some(4),
        "the confirmed value that was not found is reported before connecting"
    );
    Ok(())
}

#[test]
fn an_interactive_index_inside_the_metadata_is_opened_without_a_warning() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let mut project = fixture.register("example-org/example-repo")?;
    project.metadata.provisioning.requested_worktrees = 5;
    metadata::update(&project.paths, &project.metadata)
        .required_because("record five managed worktrees")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let prepared = prepare(
        &fixture.location,
        &fixture.config,
        None,
        None,
        &host,
        &mut ScriptedPrompt::choosing_worktree(2),
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .required_because("prepare the selected worktree")?;

    assert_eq!(
        prepared.working_directory,
        "/home/agent/work/example-repo/example-repo.tree-2"
    );
    assert_eq!(
        prepared.missing_worktree_index, None,
        "a value the project can satisfy is not reported as missing"
    );
    Ok(())
}

#[test]
fn an_unconfigured_worktree_index_falls_back_to_the_repository_root() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let prepared = prepare_for_index(&fixture, &host, Some(1))
        .required_because("an unknown worktree falls back to the root")?;
    assert_eq!(prepared.working_directory, "/home/agent/work/example-repo");
    assert_eq!(prepared.missing_worktree_index, Some(1));
    Ok(())
}

#[test]
fn a_missing_worktree_is_reported_before_the_terminal_is_handed_over() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = {
        let policy = RenderingPolicy::plain();
        let mut ui = Ui::capture(Locale::En, policy, &mut stdout, &mut stderr);
        let mut prompt = PromptUi::new(
            Locale::En,
            policy.stderr,
            Box::new(ScriptedKeys::confirming()),
            Box::new(RecordedScreen::new()),
        );
        let context = Context {
            location: &fixture.location,
            workspace_root: &fixture.workspace_root,
            clock: &clock,
            locale: Locale::En,
            can_prompt: false,
        };
        crate::commands::open::exec(
            &Args {
                project: Some(project_id("example-org/example-repo")?),
                index: Some(1),
            },
            &context,
            &mut ui,
            &host,
            &mut prompt,
        )
    };

    assert_eq!(code, ExitCode::Success);
    let stderr = String::from_utf8(stderr).required_because("open stderr is UTF-8")?;
    let warned = stderr
        .find("Managed worktree 1 was not found; opening the repository root instead.")
        .required_because("the missing worktree is named")?;
    let connecting = stderr
        .find("Connecting to")
        .required_because("the connection is announced")?;
    assert!(
        warned < connecting,
        "the difference is shown before the connection: {stderr:?}"
    );
    Ok(())
}

#[test]
fn the_host_agent_has_to_be_out_of_reach_before_the_terminal_is_handed_over() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    // daemonがSSH Agentを渡す状態で起動していた場合、中から到達できる。
    let host = ready(FakeSbx::listing(&running), &project)?.answering(
        &format!("exec {} -- ssh-add -L", project.sandbox),
        0,
        "ssh-rsa AAAA...\n",
    );

    let error = prepare_for(&fixture, &host).refused_because("an exposed agent stops the run")?;
    assert_eq!(error.first_id(), Some(ErrorId::SshAgentExposed));
    assert!(
        !host
            .calls()
            .iter()
            .any(|args| args.first().is_some_and(|arg| arg == "-t")),
        "the terminal is not handed over: {:?}",
        host.calls()
    );
    Ok(())
}

#[test]
fn a_stopped_project_is_started_without_a_terminal_and_waited_for() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let stopped = format!("[{}]", fixture.entry(&project, "stopped")?);
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    // 起動の前に、状態を1回読む。workspaceの復元は同じ一覧を使う。起動した直後の一覧は
    // まだstoppedを示し、1度待ってから読み直すとrunningになる。
    let host = ready(FakeSbx::listings(&[&stopped, &stopped, &running]), &project)?;

    prepare_on(&fixture, &host, None, &clock).required_because("prepare")?;

    assert!(host.ran("/bin/true"), "{:?}", host.calls());
    assert_lifecycle(&host, "/bin/true")?;
    assert_eq!(*clock.slept.borrow(), vec![Duration::from_secs(2)]);
    Ok(())
}

#[test]
fn a_stopped_project_whose_workspace_is_gone_is_restored_and_started() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    // runtimeのrecordは残っているが、mount元のdirectoryはhostから消えている。
    let stopped = format!("[{}]", fixture.declared_entry(&project, "stopped"));
    let running = format!("[{}]", fixture.declared_entry(&project, "running"));
    // 案件選択前のlogin確認と、lockの後の状態の読み取りがstoppedを示す。workspaceの
    // 復元は後者の一覧を使い、起動の後に読み直すとrunningになる。
    let host = ready(FakeSbx::listings(&[&stopped, &stopped, &running]), &project)?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = {
        let policy = RenderingPolicy::plain();
        let mut ui = Ui::capture(Locale::En, policy, &mut stdout, &mut stderr);
        let mut prompt = PromptUi::new(
            Locale::En,
            policy.stderr,
            Box::new(ScriptedKeys::confirming()),
            Box::new(RecordedScreen::new()),
        );
        let context = Context {
            location: &fixture.location,
            workspace_root: &fixture.workspace_root,
            clock: &clock,
            locale: Locale::En,
            can_prompt: false,
        };
        crate::commands::open::exec(
            &Args {
                project: Some(project_id("Example-Org/Example-Repo")?),
                index: None,
            },
            &context,
            &mut ui,
            &host,
            &mut prompt,
        )
    };
    assert_eq!(code, ExitCode::Success);
    assert!(
        host.ran("/bin/true"),
        "the sandbox is started after restoring its mount point: {:?}",
        host.calls()
    );
    let stderr = String::from_utf8(stderr).required_because("open stderr is UTF-8")?;
    assert!(
        stderr.contains("was not on the host, and this run created it again"),
        "the restored path is reported: {stderr}"
    );
    Ok(())
}

#[test]
fn a_missing_workspace_that_blocks_running_exec_is_restored_without_restart() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("Example-Org/Example-Repo")?;
    let workspace = fixture.workspace_root.join(project.sandbox.as_str());
    let running = format!("[{}]", fixture.declared_entry(&project, "running"));
    let host = ready(FakeSbx::listing(&running), &project)?.answering_in_turn(
        &format!("exec {} -- printenv SSH_AUTH_SOCK", project.sandbox),
        &[(125, ""), (1, "")],
    );

    let prepared = prepare_for(&fixture, &host).required_because("prepare")?;

    assert!(
        workspace.is_dir(),
        "the missing host mount point is restored"
    );
    assert!(prepared.provisioned.is_none());
    assert_eq!(
        prepared
            .warnings
            .first()
            .required_because("open reports the restored mount point")?
            .description
            .id,
        "warning-workspace-restored"
    );
    assert_eq!(prepared.ssh_host, format!("{}.sbx", project.sandbox));
    assert!(
        !host.ran("/bin/true"),
        "a running sandbox is not started again: {:?}",
        host.calls()
    );
    Ok(())
}

#[test]
fn an_unmanaged_project_is_refused_before_the_host_is_touched() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let host = FakeSbx::listing("[]");

    let error = prepare(
        &fixture.location,
        &fixture.config,
        Some(&project_id("example-org/example-repo")?),
        None,
        &host,
        &mut ScriptedPrompt::choosing(0),
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .refused_because("a project that is not managed has nothing to open")?;
    assert_eq!(error.first_id(), Some(ErrorId::ProjectNotManaged));
    assert!(
        host.calls().is_empty(),
        "the host is not asked anything before the target is decided: {:?}",
        host.calls()
    );
    Ok(())
}

#[test]
fn a_rebuild_in_progress_stops_the_connection() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let mut metadata = project.metadata.clone();
    metadata.rebuild = Some(RebuildIntent {
        target_dockerfile_sha256: "2".repeat(64),
        previous_dockerfile_sha256: metadata.provisioning.dockerfile_sha256.clone(),
    });
    metadata::update(&project.paths, &metadata).required_because("record the intent")?;

    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let error =
        prepare_for(&fixture, &host).refused_because("a half-switched sandbox is not opened")?;
    assert_eq!(error.first_id(), Some(ErrorId::RebuildIntentPending));
    assert!(!host.ran("ls --json"), "nothing is asked of the runtime");
    Ok(())
}

#[test]
fn an_intent_recorded_after_the_selection_is_still_seen() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    // 選択したあとにrebuildが始まった状態を、lock取得後のmetadataから読み直す。
    let mut metadata = project.metadata.clone();
    metadata.rebuild = Some(RebuildIntent {
        target_dockerfile_sha256: "2".repeat(64),
        previous_dockerfile_sha256: metadata.provisioning.dockerfile_sha256.clone(),
    });
    metadata::update(&project.paths, &metadata).required_because("record the intent")?;

    let error = prepare(
        &fixture.location,
        &fixture.config,
        Some(&ProjectId::parse("example-org/example-repo").required()?),
        None,
        &host,
        &mut ScriptedPrompt::choosing(0),
        &fixture.workspace_root,
        poll(&clock),
        &mut SilentProgress,
    )
    .refused_because("the intent on disk decides, not the copy from the selection")?;
    assert_eq!(error.first_id(), Some(ErrorId::RebuildIntentPending));
    Ok(())
}

#[test]
fn a_sandbox_that_never_reaches_running_is_reported_rather_than_assumed() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let stopped = format!("[{}]", fixture.entry(&project, "stopped")?);
    let host = ready(FakeSbx::listing(&stopped), &project)?;

    let error = prepare_on(&fixture, &host, None, &clock)
        .refused_because("a sandbox that stays stopped is not connected")?;
    assert_eq!(error.first_id(), Some(ErrorId::SandboxNotRunning));
    // 60秒の期限まで、2秒おきに読み直してから諦める。
    assert_eq!(*clock.slept.borrow(), vec![Duration::from_secs(2); 30]);
    let remediation = error.diagnostics()[0]
        .remediation
        .as_ref()
        .required_because("the user is told how to look at it")?;
    assert!(
        remediation
            .commands
            .iter()
            .any(|command| command.as_str() == "sbxm status example-org/example-repo"),
        "the remediation names a command that can be run: {remediation:?}"
    );
    Ok(())
}

#[test]
fn a_missing_managed_worktree_stops_before_the_terminal_is_handed_over() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let layout = SandboxLayout::new(project.metadata.canonical_id());
    // directoryはあってもGitのworktreeでなければ、宣言を満たしていない。
    let host = ready(FakeSbx::listing(&running), &project)?.answering(
        &format!(
            "exec {} -- git --git-dir {} worktree list --porcelain -z",
            project.sandbox,
            layout.bare_git_dir()
        ),
        0,
        &format!("worktree {}\0bare\0\0", layout.bare_root()),
    );

    let error = prepare_for(&fixture, &host).refused_because("a declared worktree has to exist")?;
    assert_eq!(error.first_id(), Some(ErrorId::SandboxRepositoryUnusable));
    Ok(())
}

#[test]
fn an_engine_that_does_not_answer_stops_before_anything_is_read() -> Checked {
    let fixture = Fixture::new()?;
    fixture.register("example-org/example-repo")?;
    let host = FakeSbx::listing("[]").answering("version --format {{.Server.Version}}", 1, "");

    let error = prepare_for(&fixture, &host)
        .refused_because("without the engine there is nothing to open")?;
    assert_eq!(error.first_id(), Some(ErrorId::DockerUnreachable));
    assert!(!host.ran("ls --json"));
    Ok(())
}

#[test]
fn the_connection_hands_the_terminal_to_ssh() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;
    let prepared = prepare_for(&fixture, &host).required_because("prepare")?;

    connect(&host, prepared, &mut RecordedOutput::new(), None).required_because("connect")?;
    let ssh = host.spec(&format!("{}.sbx", project.sandbox))?;
    assert_eq!(ssh.program, "ssh");
    assert_eq!(
        ssh.args,
        vec![
            "-t".to_string(),
            format!("{}.sbx", project.sandbox),
            "cd '/home/agent/work/example-repo/example-repo.tree-0' && exec \"${SHELL:-/bin/sh}\" -l".to_string(),
        ]
    );
    assert_eq!(
        ssh.output(),
        CommandOutputPolicy::HandOver,
        "the terminal itself is handed over"
    );
    assert_eq!(
        ssh.timeout,
        TimeoutClass::Interactive,
        "the user decides when an interactive session ends"
    );
    Ok(())
}

#[test]
fn the_session_lease_is_released_before_a_connection_error_is_reported() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?.answering(
        &format!(
            "-t {}.sbx cd '/home/agent/work/example-repo/example-repo.tree-0' && exec \"${{SHELL:-/bin/sh}}\" -l",
            project.sandbox
        ),
        3,
        "",
    );
    let prepared = prepare_for(&fixture, &host).required_because("prepare")?;

    connect(&host, prepared, &mut RecordedOutput::new(), None)
        .refused_because("a failed SSH child is reported")?;
    // 解けるまで待つ。別のthreadのtestがforkした子は、execまでlock fileの複製を持つ。
    paths::acquire_exclusive_lock(
        &project.paths.session_lease_file(),
        LOCK_TIMEOUT,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("the session lease is released before the error report")?;
    Ok(())
}

#[test]
fn the_project_lock_is_released_before_the_terminal_is_handed_over() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    prepare_for(&fixture, &host).required_because("prepare")?;
    // 接続中に、別terminalの`stop`がこの案件を待たされない。
    // 解けるまで待つ。別のthreadのtestがforkした子は、execまでlock fileの複製を持つ。
    paths::acquire_exclusive_lock(
        &project.paths.lock_file(),
        LOCK_TIMEOUT,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("the lock covers the mutation, not the session")?;
    Ok(())
}

#[test]
fn the_session_lease_stays_held_until_the_terminal_session_ends() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = ready(FakeSbx::listing(&running), &project)?;

    let prepared = prepare_for(&fixture, &host).required_because("prepare")?;

    // project lockは外れても、SSH sessionの生存中はshared session leaseを持ち続ける。
    // 通常rebuild/destroyが取るexclusive leaseはここで拒否される。
    paths::acquire_exclusive_lock(
        &project.paths.session_lease_file(),
        Duration::ZERO,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .refused_because("an active sbxm open session blocks a new exclusive session lease")?;

    // sessionが終わる（`Prepared`が破棄される）と、exclusive leaseを取得できる。
    drop(prepared);
    // 解けるまで待つ。別のthreadのtestがforkした子は、execまでlock fileの複製を持つ。
    paths::acquire_exclusive_lock(
        &project.paths.session_lease_file(),
        LOCK_TIMEOUT,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("the session lease releases once the session ends")?;
    Ok(())
}

#[test]
fn an_ssh_that_cannot_be_started_is_reported_after_the_lease_is_released() -> Checked {
    let fixture = Fixture::new()?;
    let project = fixture.register("example-org/example-repo")?;
    let running = format!("[{}]", fixture.entry(&project, "running")?);
    let host = crate::testing::host::Unrunnable::timing_out(
        ready(FakeSbx::listing(&running), &project)?,
        &format!("-t {}.sbx", project.sandbox),
    );
    let prepared = prepare_for(&fixture, &host.inner).required_because("prepare")?;

    let error = connect(&host, prepared, &mut RecordedOutput::new(), None)
        .refused_because("the SSH child never ran")?;

    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandTimeout));
    // 待たずに1度だけ試す。leaseが解けていれば取れる。
    paths::acquire_exclusive_lock(
        &project.paths.session_lease_file(),
        std::time::Duration::ZERO,
        PRIVATE_FILE_MODE,
        PathScope::ProjectPath,
    )
    .required_because("the session lease is released before the error report")?;
    Ok(())
}
