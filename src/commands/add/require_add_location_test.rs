use crate::commands::Context;
use crate::commands::add;
use crate::design::prompt::{RecordedScreen, ScriptedKeys};
use crate::design::{PromptUi, RenderingPolicy, Ui};
use crate::diagnostics::{ErrorId, ExitCode};
use crate::i18n::Locale;
use crate::paths::{ProjectParent, ProjectPaths};
use crate::support::select;
use crate::testing::add_request::request;
use crate::testing::outcome::{Checked, Required};
use crate::testing::provisioning::{Bench, World};
use crate::testing::scripted_clock::ScriptedClock;
use std::path::Path;

/// 登録先とは別の親directoryで`add`を実行し、終了statusとstderrを返す。
///
/// 親directoryは引数で渡す。processのcwdを追加先にすると、照合が退行したときに
/// testを実行した場所へ案件directoryを作ってしまう。
fn add_from(
    bench: &Bench,
    world: &World,
    parent: &Path,
    request: &add::AddRequest,
) -> Checked<(ExitCode, String)> {
    let context = Context {
        location: &bench.location,
        workspace_root: bench.workspace_root.path(),
        locale: Locale::En,
        clock: &ScriptedClock::default(),
        can_prompt: true,
    };
    let policy = RenderingPolicy::plain();
    let (mut output, mut errors) = (Vec::new(), Vec::new());
    let mut ui = Ui::capture(Locale::En, policy, &mut output, &mut errors);
    let mut prompt = PromptUi::new(
        Locale::En,
        policy.stderr,
        Box::new(ScriptedKeys::confirming()),
        Box::new(RecordedScreen::new()),
    );
    let args = add::Args {
        target: add::AddTarget::Clone(request.repository.clone()),
        worktrees: None,
        detach: None,
        git_identity: None,
    };
    let code = super::super::exec_at(
        &args,
        &ProjectParent::at(parent)?,
        &context,
        &mut ui,
        world,
        &mut prompt,
    );
    drop(ui);
    Ok((code, String::from_utf8(errors).required()?))
}

#[test]
fn add_prints_the_recovery_command_for_the_observed_state_before_prompting() -> Checked {
    let bench = Bench::new()?;
    let world = World::new();
    let request = request("Example-Org/Example-Repo", None, None)?;
    let project = bench.register(&world, &request)?;
    let registered = select::find(&bench.location, &project)?;
    let stored = std::fs::read(bench.location.registry_file())?;
    let elsewhere = tempfile::tempdir()?;
    let expected = elsewhere.path().join("example-repo.project");
    let name = crate::project::SandboxName::derive(registered.repository.canonical_id());
    let workspace = bench.workspace_root.path().join(name.as_str());
    let row = serde_json::json!([{"id":"instance","name":name.as_str(),"status":"stopped","workspaces":[workspace]}]).to_string();
    // 一覧を読めない場合は、状態を推測した復旧commandを1つも示さない。
    for (listing, advice) in [
        (None, Some("sbxm status Example-Org/Example-Repo")),
        (
            Some(row.as_str()),
            Some("sbxm repair Example-Org/Example-Repo --relocate-to "),
        ),
        (Some("[]"), Some("sbxm destroy Example-Org/Example-Repo")),
        (Some("invalid"), None),
    ] {
        if let Some(listing) = listing {
            if registered.paths.root().exists() {
                std::fs::remove_dir_all(registered.paths.root())?;
            }
            world.answering("sbx ls --json", 0, listing);
        }
        let (code, message) = add_from(&bench, &world, elsewhere.path(), &request)?;
        assert_eq!(code, ExitCode::Failure);
        assert!(
            message.contains("project-registered-elsewhere")
                && message.contains(&*expected.to_string_lossy())
                && message.contains(&*registered.paths.root().to_string_lossy()),
            "{message}"
        );
        match advice {
            Some(command) => assert!(message.contains(command), "{message}"),
            None => assert!(
                message.contains(ErrorId::ExternalOutputUnparseable.as_str())
                    && !message.contains("sbxm destroy")
                    && !message.contains("sbxm repair")
                    && !message.contains("sbxm status"),
                "{message}"
            ),
        }
        assert_eq!(std::fs::read(bench.location.registry_file())?, stored);
        assert!(!bench.location.config_file().exists());
        assert_eq!(registered.paths.root().exists(), listing.is_none());
        assert_eq!(std::fs::read_dir(elsewhere.path())?.count(), 0);
    }
    Ok(())
}

#[test]
fn a_moved_project_directory_is_sent_to_repair_without_reading_the_sandbox() -> Checked {
    let bench = Bench::new()?;
    let world = World::new();
    let request = request("Example-Org/Example-Repo", None, None)?;
    let project = bench.register(&world, &request)?;
    let registered = select::find(&bench.location, &project)?;
    let elsewhere = tempfile::tempdir()?;
    let moved = elsewhere.path().join("example-repo.project");
    std::fs::rename(registered.paths.root(), &moved)?;
    let mark = world.mark();

    let (code, message) = add_from(&bench, &world, elsewhere.path(), &request)?;

    assert_eq!(code, ExitCode::Failure);
    assert!(
        message.contains("project-registered-elsewhere")
            && message.contains(&format!(
                "sbxm repair Example-Org/Example-Repo --relocate-to {}",
                moved.display()
            ))
            && !message.contains("sbxm destroy"),
        "{message}"
    );
    assert!(
        !world.since(mark).iter().any(|call| call.contains("sbx ls")),
        "the advice does not depend on the sandbox"
    );
    assert_eq!(
        select::find(&bench.location, &project)?.paths.root(),
        registered.paths.root()
    );
    Ok(())
}

#[test]
fn recovery_quotes_the_destination_as_one_shell_argument() -> Checked {
    use super::require_add_location;
    use crate::testing::outcome::Refused;
    let bench = Bench::new()?;
    let world = World::new();
    let request = request("Example-Org/Example-Repo", None, None)?;
    bench.build(&world, &request)?;
    let registry = crate::registry::load(&bench.location)?;
    let entry = &registry.entries()[0];
    std::fs::remove_dir_all(entry.project_root())?;
    let target = ProjectPaths::at(Path::new("/a b/c'd.project"), entry.canonical_id());
    let failure = require_add_location(
        entry,
        &target,
        Some((
            &world,
            bench.workspace_root.path(),
            &mut crate::design::SilentProgress,
        )),
    )
    .refused()?;
    let advice = &failure.diagnostics()[0]
        .remediation
        .as_ref()
        .required()?
        .commands;
    assert_eq!(
        advice[0].as_str(),
        "sbxm repair Example-Org/Example-Repo --relocate-to '/a b/c'\\''d.project'"
    );
    Ok(())
}
