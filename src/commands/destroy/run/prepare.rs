use std::path::Path;

use crate::boundary::host::HostEnvironment;
use crate::diagnostics::{Result, unparseable};
use crate::metadata::ProjectMetadata;
use crate::msg;
use crate::paths::ExclusiveLock;
use crate::project::{SandboxLayout, SandboxName};

use crate::design::ProgressSink;
use crate::support::inventory::{self, Poll, ProjectState};
use crate::support::protection::{self, DestructiveOperation, ProtectionSnapshot, Request};
use crate::support::select;
use crate::support::{daemon, repository};

use crate::commands::destroy::Selection;

use super::{DestroyPlan, Prepared, Unregistration, keeps, removes};

/// 対象を特定し、削除して良い状態であることを確かめる。
///
/// 削除そのものはrecordを消すだけであり、中立workspace directoryを必要としない。
/// runningのSandboxは、データ保護検査の入口でdirectoryの実在を確かめる。mount元が
/// 無いままでは、中を見るcommandの答えを信頼できないためである。
///
/// 停止しているSandboxは、削除計画を作るためにここで起動する。中を観測しなければ、
/// 失うものが無いのか観測できていないだけなのかを区別できず、空の計画を「失うものは
/// 無い」として見せることになる。起動は`open`と違い、repositoryの取得もworktreeの
/// 用意も行わない。これから消す案件のために、利用者へ準備をやり直させない。
/// 確認をcancelしてもSandboxは起動したまま残るが、metadataもregistryも変えない。
pub fn prepare(
    selection: Selection,
    force: bool,
    host: &dyn HostEnvironment,
    workspace_root: &Path,
    poll: Poll,
    progress: &mut dyn ProgressSink,
) -> Result<Prepared> {
    let Selection {
        location,
        requested,
        prompt,
    } = selection;
    // 対象が決まる前にhostの状態へ触れない。
    let candidate = select::one(location, requested, &msg!("select-destroy-heading"), prompt)?;
    let target = Unregistration {
        paths: candidate.paths.clone(),
        repository: candidate.repository.clone(),
    };
    let missing_path = target.missing_path()?;
    let locked = if missing_path.is_some() {
        None
    } else {
        progress.step(msg!(
            "progress-project-lock",
            project = candidate.display_id()
        ));
        Some(candidate.lock()?)
    };
    let metadata = locked.as_ref().map(|locked| &locked.metadata);
    let project = metadata.map_or_else(
        || target.repository.display_id(),
        ProjectMetadata::display_id,
    );
    let name = SandboxName::derive(target.canonical_id());
    progress.step(msg!("progress-inspect-sandbox"));
    let (observed, recovery_runtime_id) =
        observe(host, &name, workspace_root, force && locked.is_none())?;
    let connection = target.connection(recovery_runtime_id.as_deref())?;

    let (worktrees, confirmable_losses, snapshot, session_lease, started) = if force {
        // `--force`は保護ゲートとsession leaseを意図的に迂回する別操作であり、通常経路の観測は行わない。
        // 観測しない以上、観測のための起動も行わない。
        (Vec::new(), Vec::new(), None, None, false)
    } else {
        let (snapshot, session_lease, started) = if observed == ProjectState::NotCreated {
            (
                protection::gate::assess_absent(
                    DestructiveOperation::Destroy,
                    project.clone(),
                    &name,
                ),
                None,
                false,
            )
        } else {
            let locked = locked
                .as_ref()
                .ok_or_else(|| target.recovery_requires_force(missing_path.as_deref()))?;
            let started = observed == ProjectState::Stopped;
            let (snapshot, lease) =
                inspect(host, locked, &name, workspace_root, started, poll, progress)?;
            (snapshot, Some(lease), started)
        };
        // Blockerが1件でもあれば、削除計画を見せず明示確認も求めずにここで拒否する。
        protection::gate::require_no_blockers(snapshot.assessment())?;
        let worktrees = snapshot.assessment().worktrees().to_vec();
        let confirmable_losses = snapshot.assessment().confirmable_losses().to_vec();
        (
            worktrees,
            confirmable_losses,
            Some(snapshot),
            session_lease,
            started,
        )
    };

    // 起動を待ち切った直後の状態はrunningである。観測した時点の停止を計画へ残すと、
    // 計画が示すstateと、これから削除する対象の状態が食い違う。
    let state = if started {
        ProjectState::Running
    } else {
        observed
    };

    let plan = DestroyPlan {
        project,
        sandbox: name.as_str().to_string(),
        state,
        started,
        force,
        worktrees,
        confirmable_losses,
        removes: removes(
            locked.as_ref().map(|locked| &locked.paths),
            connection.as_ref().map(|_| target.paths.connection_file()),
            &target.repository,
            &name,
            state,
        ),
        keeps: keeps(&target.paths, &target.repository, locked.is_some()),
    };

    Ok(Prepared {
        plan,
        re_register: target.re_register(metadata)?,
        unregistration: target,
        name,
        state,
        connection,
        recovery_runtime_id,
        workspace_root: workspace_root.to_path_buf(),
        missing_path,
        locked,
        snapshot,
        _session_lease: session_lease,
    })
}

fn observe(
    host: &dyn HostEnvironment,
    name: &SandboxName,
    workspace_root: &Path,
    require_runtime_id: bool,
) -> Result<(ProjectState, Option<String>)> {
    let entries = daemon::list(host)?;
    let state = inventory::state_by_name(&entries, name, workspace_root)?;
    let runtime_id = if require_runtime_id && state != ProjectState::NotCreated {
        let entry = inventory::single(&entries, name.as_str())?;
        Some(
            entry
                .and_then(|entry| entry.runtime_id.clone())
                .ok_or_else(|| unparseable("sbx ls", "the sandbox has no runtime ID"))?,
        )
    } else {
        None
    };
    Ok((state, runtime_id))
}

fn inspect(
    host: &dyn HostEnvironment,
    locked: &select::Locked,
    name: &SandboxName,
    workspace_root: &Path,
    needs_start: bool,
    poll: Poll,
    progress: &mut dyn ProgressSink,
) -> Result<(ProtectionSnapshot, ExclusiveLock)> {
    // project lockを保持したままleaseを取り、removeが終わるまで保持する。
    let lease = locked.acquire_exclusive_session_lease()?;
    let metadata = &locked.metadata;
    if needs_start {
        inventory::start(host, metadata, workspace_root, progress)?;
        inventory::wait_until_running(host, metadata, workspace_root, poll)?;
    }
    let layout = SandboxLayout::new(metadata.canonical_id());
    let host_repository = repository::host_repository(&locked.paths, metadata);
    let request = Request::new(
        DestructiveOperation::Destroy,
        name,
        workspace_root,
        &layout,
        metadata,
        &host_repository,
    );
    Ok((protection::gate::assess(host, &request, progress)?, lease))
}
