use std::path::Path;

use crate::boundary::host::protocol::SandboxEntry;
use crate::boundary::host::{HostEnvironment, TimeoutClass};
use crate::config::{ConfigLocation, GlobalConfig};
use crate::design::{Fact, Warning};
use crate::diagnostics::{Diagnostic, Error, ErrorId, Result};
use crate::metadata::ProjectMetadata;
use crate::msg;
use crate::project::{ProjectId, SandboxLayout, SandboxName};

use crate::design::ProgressSink;
use crate::support::inventory::{self, Poll, ProjectState};
use crate::support::select::{self, ProjectPrompt};
use crate::support::{daemon, disk, docker, generation, provisioning, sandbox, worktree};

use super::{OpenSelection, Prepared};

/// `SSHへ引き渡せる状態までSandboxを整える`。
///
/// 1. 対象を引数またはpromptで解決し、必要なら案件とindexを1画面で選ぶ
/// 2. project lockを取得する
/// 3. 外側の状態を観測し、起動や内部検査に必要なworkspaceが消えていれば復元する
/// 4. 必要な準備中はexclusive session leaseを保持する
/// 5. 停止中のSandboxを起動する
/// 6. 初回構築を完了するか、既存Sandboxの内部の不足を補う
/// 7. exclusive leaseをshared session leaseへ引き継ぐ
/// 8. hostのSSH `Agentが届かないことをSandboxの中から確認する`
/// 9. managed worktreeをmetadataとGitから検証する
///
/// 8と9は、6の観測がSandboxの中をまとめて読んだ結果で行う。6が何も補わなければその
/// 観測の結果を、補えば補った後の観測の結果を使う。どちらの場合も、その観測がSSHへ
/// 渡す前の最後の確認である。6がSandboxの中を読まなかった経路（初回構築、中を読めない
/// まま接続へ進む場合）では、ここで同じ確認を1回読む。
///
/// lockはこの関数のあいだだけ保持する。準備mutationはexclusive session lease、接続は
/// shared session leaseで守り、project lockを保持したまま両者を引き継ぐ。
#[allow(clippy::too_many_arguments)]
pub fn prepare(
    location: &ConfigLocation,
    config: &GlobalConfig,
    requested: Option<&ProjectId>,
    index: Option<u32>,
    host: &dyn HostEnvironment,
    prompt: &mut dyn ProjectPrompt,
    workspace_root: &Path,
    poll: Poll,
    progress: &mut dyn ProgressSink,
) -> Result<Prepared> {
    let OpenSelection { candidate, index } =
        OpenSelection::resolve(location, requested, index, prompt)?;
    progress.step(msg!(
        "progress-project-lock",
        project = candidate.display_id()
    ));
    candidate.require_registered_root()?;
    if crate::metadata::ConnectionRecord::exists(&candidate.paths)? {
        return super::open_connection::open_connection(
            &candidate,
            index,
            host,
            workspace_root,
            poll,
            progress,
        );
    }
    let mut locked = candidate.lock()?;
    crate::support::files::PendingUpdate::require_clean(&locked.paths)?;

    generation::require_no_rebuild(&locked.metadata)?;
    progress.step(msg!("progress-inspect-docker"));
    docker::require_reachable(host)?;

    progress.step(msg!("progress-inspect-remote-ssh"));
    sandbox::require_ssh(host, locked.metadata.sandbox_name().as_str())?;

    let (provisioned, warnings, inside) =
        prepare_runtime(&mut locked, config, host, workspace_root, poll, progress)?;

    // 準備と起動が完了した状態をSSH sessionとして保護する。
    let session_lease = locked.acquire_shared_session_lease()?;

    let metadata = &locked.metadata;
    let name = metadata.sandbox_name();
    let layout = SandboxLayout::new(metadata.canonical_id());

    let inside = if let Some(inside) = inside {
        inside
    } else {
        progress.step(msg!("progress-inspect-inside"));
        sandbox::read_inside(host, name.as_str(), &handover_plan(&layout))?
    };

    // 接続する前に、hostのSSH Agentが届かないことを中から確かめる。
    progress.step(msg!("progress-inspect-credentials"));
    sandbox::require_credentials_isolated(&inside, name.as_str())?;

    let worktrees = verify_worktrees(&inside, &layout, metadata, progress)?;
    progress.step(msg!("progress-inspect-ssh-connection"));
    sandbox::probe_ssh(host, name.as_str())?;
    let (working_directory, missing_worktree_index) = working_directory(&layout, &worktrees, index);

    // ここまで来た時点でSandboxは必ずrunningである。この観測のために追加で
    // 起動しない。値または理由はSSHへterminalを渡す前に1回だけ示す。
    progress.step(msg!("progress-status-disk"));
    let disk = disk::observe(
        host,
        name.as_str(),
        Some(ProjectState::Running),
        TimeoutClass::Probe,
    );

    Ok(Prepared {
        project: metadata.display_id(),
        saves_to_host: metadata.repository.host_path().map(|_| select::Candidate {
            paths: locked.paths.clone(),
            repository: metadata.repository.clone(),
        }),
        sandbox: name.as_str().to_string(),
        ssh_host: sandbox::ssh_host(name.as_str()),
        working_directory,
        missing_worktree_index,
        worktrees,
        disk,
        provisioned,
        warnings,
        _session_lease: session_lease,
    })
}

/// 準備の結果と、復元の警告と、Sandboxの中をまとめて読んだ最後の結果。
type Runtime = (
    Option<provisioning::ProvisioningOutput>,
    Vec<Warning>,
    Option<sandbox::Recorded>,
);

fn prepare_runtime(
    locked: &mut crate::support::select::Locked,
    config: &GlobalConfig,
    host: &dyn HostEnvironment,
    workspace_root: &Path,
    poll: Poll,
    progress: &mut dyn ProgressSink,
) -> Result<Runtime> {
    // project lockの後に読んだ一覧を、この関数のあいだ使い回す。同じlockの下で
    // Sandboxのrecordを変えるのは自分の起動と作成だけなので、起動した直後に`start`が
    // 返す一覧へ差し替えるほかは、読み直さない。
    progress.step(msg!("progress-inspect-sandbox"));
    let mut entries = daemon::list(host)?;
    let state = inventory::state_of(&entries, &locked.metadata, workspace_root)?;
    let mut warnings = Vec::new();
    if workspace_needs_restore(host, workspace_root, &locked.metadata.sandbox_name(), state)?
        && let Some(warning) = restore_workspace(&entries, &locked.metadata, workspace_root)?
    {
        warnings.push(warning);
    }
    let needs_initial =
        locked.metadata.initial_provisioning.is_some() || state == ProjectState::NotCreated;
    let provisioned = if needs_initial {
        // 準備のmutationは既存SSH sessionと共存させない。完了後、project lockを保持した
        // ままexclusiveを解放してsharedへ移るため、lifecycle操作が間へ入らない。
        let exclusive = locked.acquire_exclusive_session_lease()?;
        if state == ProjectState::Stopped {
            entries = start(host, &locked.metadata, workspace_root, poll, progress)?;
        }
        // 完成の観測でSandboxの中を読めたこと、つまりrunningであることを確かめてから
        // 返る。ここで改めてrunningを待たない。
        let output =
            provisioning::ensure_initial(locked, config, host, &entries, workspace_root, progress)?;
        drop(exclusive);
        Some(output)
    } else {
        if state == ProjectState::Stopped {
            entries = start(host, &locked.metadata, workspace_root, poll, progress)?;
        }
        None
    };

    // intentは無いがSandboxは在る案件で、成果物の一部が欠けている場合だけ、観測できた
    // 不足工程をこのopenで補う。`status`はこの状態にも`sbxm open`を案内するため、
    // ここで直せない欠落を残さない。
    let (provisioned, inside) = if provisioned.is_none() {
        complete_missing_interior(
            locked,
            host,
            &entries,
            workspace_root,
            &mut warnings,
            progress,
        )?
    } else {
        (provisioned, None)
    };
    Ok((provisioned, warnings, inside))
}

/// 停止中のSandboxを起動し、runningと読めた一覧を返す。
///
/// 起動の前に読んだ一覧は、起動の後にはもう正しくない。runningを待つ読み直しが
/// その一覧を兼ねるため、呼び出し元は別に読み直さない。
fn start(
    host: &dyn HostEnvironment,
    metadata: &ProjectMetadata,
    workspace_root: &Path,
    poll: Poll,
    progress: &mut dyn ProgressSink,
) -> Result<Vec<SandboxEntry>> {
    inventory::start(host, metadata, workspace_root, progress)?;
    inventory::wait_until_running(host, metadata, workspace_root, poll)
}

/// intentが無い案件のIncompleteを、記録済みbaselineから観測できた不足工程だけ補う。
///
/// image/archive/Template/Sandbox作成には触れない。それらが欠けている場合は
/// `InitialRoute::decide`が`Build`へ送り、ここへは来ない。
///
/// 補ったかどうかと一緒に、Sandboxの中をまとめて読んだ最後の結果を返す。接続直前の
/// 確認はその結果で行い、同じことをもう一度読まない。
///
/// 欠けているのが、GitHub tokenの登録だけなら、補わずに接続へ進む。登録が1件も無い
/// 場合に限る。登録が複数あって1件に決まらない場合は、どれを使うかを利用者が決める
/// 必要があり、今までどおり補う工程でその理由を示して止まる。登録はsbxmがtokenの
/// 値を扱わないために残した利用者の手順であり、`open`が代わりに済ませられない。tokenは
/// Sandboxの中でfetchやpushをするときに要り、SSHでつなぐには要らない。fetchとpushが
/// 認証で失敗することと、登録するcommandを、`warnings`へ足して接続の前に示す。
///
/// 登録が無いうえに、このopenが補う準備（宣言file、Git identity、ghのgit protocol、
/// bare repository、managed worktree）のどれかも欠けていれば、今までどおり補う工程へ
/// 進み、その最初で登録が無いことを理由に止まる。managed worktreeを作り直すには起点の
/// branchのfetchが要ることがあり、そのfetchにはtokenが要る。
fn complete_missing_interior(
    locked: &mut crate::support::select::Locked,
    host: &dyn HostEnvironment,
    entries: &[SandboxEntry],
    workspace_root: &Path,
    warnings: &mut Vec<Warning>,
    progress: &mut dyn ProgressSink,
) -> Result<(
    Option<provisioning::ProvisioningOutput>,
    Option<sandbox::Recorded>,
)> {
    let observation = provisioning::observe(
        host,
        entries,
        &locked.paths,
        &locked.metadata,
        workspace_root,
        progress,
    )?;
    observation.require_safe()?;
    if observation.state != provisioning::ProvisioningState::Incomplete {
        return Ok((None, observation.inside().cloned()));
    }
    if observation.lacks_only_the_github_token()
        && let Some(unregistered) = observation.unregistered_secret()
    {
        warnings.push(github_token_warning(
            locked.metadata.sandbox_name().as_str(),
            unregistered,
        ));
        return Ok((None, observation.inside().cloned()));
    }
    let exclusive = locked.acquire_exclusive_session_lease()?;
    let files = locked.metadata.declared_files.clone().unwrap_or_default();
    let inputs = provisioning::ProvisioningInputs::from_recorded_files(&locked.paths, &files)?;
    let output = provisioning::provision_interior(locked, &inputs, host, progress, Vec::new())?;
    drop(exclusive);

    // 補ったのはSandboxの中だけで、recordは変えていない。一覧は同じものを使う。
    progress.step(msg!("progress-inspect-result"));
    let completed = provisioning::observe(
        host,
        entries,
        &locked.paths,
        &locked.metadata,
        workspace_root,
        progress,
    )?;
    completed.require_safe()?;
    // 外部からworkspaceを消されると、補った結果は観測できない。その場合も接続前の
    // 内部検査を行い、Sandboxが応えるかを確かめる。
    if !completed.is_complete() && !completed.interior_is_unobservable() {
        return Err(provisioning::require_open(
            &locked.metadata,
            provisioning::ProvisioningState::Incomplete,
        ));
    }
    Ok((Some(output), completed.inside().cloned()))
}

/// GitHub tokenの登録が無いまま接続することを、接続の前に示す警告。
///
/// どのhostを覆う登録が無いかと、登録するcommandは、登録を確かめた診断がそのまま
/// 持つ。ここでは、接続を続けることと、それで何が起きるかを足す。
fn github_token_warning(sandbox: &str, unregistered: &Error) -> Warning {
    let mut warning = Warning::text(msg!("warning-open-github-token-missing", sandbox = sandbox));
    for diagnostic in unregistered.diagnostics() {
        warning = warning.fact(Fact::reason(diagnostic.description.clone()));
        for fact in &diagnostic.facts {
            warning = warning.fact(fact.clone());
        }
        if let Some(remediation) = &diagnostic.remediation {
            for explanation in &remediation.explanation {
                warning = warning.explain(explanation.clone());
            }
            for command in &remediation.commands {
                warning = warning.run(command.clone());
            }
        }
    }
    warning
}

/// 観測がSandboxの中を読まなかった経路で、接続直前に読むcommand。
///
/// SSH Agentの隔離と、worktreeの一覧である。観測が読む一覧（`inside_plan`）の一部と
/// 同じcommandであり、読み方も同じである。
fn handover_plan(layout: &SandboxLayout) -> Vec<Vec<String>> {
    let mut commands = sandbox::ssh_agent_commands();
    commands.push(worktree::list_command(layout));
    commands
}

fn workspace_needs_restore(
    host: &dyn HostEnvironment,
    workspace_root: &Path,
    name: &SandboxName,
    state: ProjectState,
) -> Result<bool> {
    match state {
        ProjectState::NotCreated => Ok(false),
        ProjectState::Stopped => Ok(true),
        ProjectState::Running => {
            if sandbox::workspace_exists(workspace_root, name)? {
                return Ok(false);
            }
            // 稼働中のmountはhost側のdirectoryが消えても使えることがある。sbx execが
            // 検査を起動できない場合は、内部の準備に進む前にmount元を復元する。
            let probe = sandbox::exec_with_timeout(
                host,
                name.as_str(),
                &["printenv", "SSH_AUTH_SOCK"],
                TimeoutClass::Probe,
            )?;
            Ok(sandbox::inner_exit_code(&probe).is_none())
        }
    }
}

fn restore_workspace(
    entries: &[SandboxEntry],
    metadata: &ProjectMetadata,
    workspace_root: &Path,
) -> Result<Option<Warning>> {
    let ready = sandbox::restore_workspace(entries, &metadata.sandbox_name(), workspace_root)?;
    Ok(ready.workspace_restored.then(|| {
        Warning::text(msg!("warning-workspace-restored", sandbox = ready.name))
            .fact(Fact::path(&crate::paths::display(&ready.workspace)))
            .explain(msg!("guidance-workspace-restored"))
    }))
}

/// indexなし、または見つからないindexはrepository rootへ接続する。
fn working_directory(
    layout: &SandboxLayout,
    worktrees: &[String],
    index: Option<u32>,
) -> (String, Option<u32>) {
    let Some(requested) = index else {
        return (layout.bare_root(), None);
    };
    let Some(index) = usize::try_from(requested).ok() else {
        return (layout.bare_root(), Some(requested));
    };
    match worktrees.get(index) {
        Some(path) => (path.clone(), None),
        None => (layout.bare_root(), Some(requested)),
    }
}

/// metadataが宣言するmanaged worktreeが、Sandbox内のGitに揃っていることを確認する。
fn verify_worktrees(
    inside: &dyn sandbox::Inside,
    layout: &SandboxLayout,
    metadata: &ProjectMetadata,
    progress: &mut dyn ProgressSink,
) -> Result<Vec<String>> {
    progress.step(msg!("progress-inspect-worktrees"));
    let bare_root = layout.bare_root();
    let listed: Vec<String> = worktree::list(inside, layout)?
        .iter()
        .filter_map(|entry| entry.relative_to(&bare_root))
        .collect();

    let names = layout.worktree_names(metadata.provisioning.requested_worktrees);
    let mut present = Vec::with_capacity(names.len());
    for name in names {
        if !listed.contains(&name) {
            let path = format!("{bare_root}/{name}");
            return Err(Error::single(
                Diagnostic::new(
                    ErrorId::SandboxRepositoryUnusable,
                    msg!("error-sandbox-repository-unusable"),
                )
                .fact(Fact::path(&path))
                .fact(Fact::reason(msg!("cause-managed-worktree-absent")))
                .remediation(msg!("remediation-sandbox-repository-unusable", path = path)),
            ));
        }
        present.push(format!("{bare_root}/{name}"));
    }
    Ok(present)
}
