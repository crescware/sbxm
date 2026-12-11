use crate::commands::Context;
use crate::commands::add;
use crate::design::prompt::{RecordedScreen, ScriptedKeys};
use crate::design::{PromptUi, RenderingPolicy, Ui};
use crate::diagnostics::ExitCode;
use crate::i18n::Locale;
use crate::paths::ProjectPaths;
use crate::support::select;
use crate::testing::add_request::request;
use crate::testing::outcome::{Checked, Required};
use crate::testing::provisioning::{Bench, World};
use crate::testing::scripted_clock::ScriptedClock;
use std::path::Path;

#[test]
fn add_prints_the_recovery_command_for_the_observed_state_before_prompting() -> Checked {
    let bench = Bench::new()?;
    let world = World::new();
    let request = request("Example-Org/Example-Repo", None, None)?;
    let project = bench.register(&world, &request)?;
    let registered = select::find(&bench.location, &project)?;
    let stored = std::fs::read(bench.location.registry_file())?;
    let expected = std::env::current_dir()?.join("example-repo.project");
    let name = crate::project::SandboxName::derive(registered.repository.canonical_id());
    let workspace = bench.workspace_root.path().join(name.as_str());
    let row = serde_json::json!([{"id":"instance","name":name.as_str(),"status":"stopped","workspaces":[workspace]}]).to_string();
    for (listing, expected_command) in [
        (None, "sbxm status Example-Org/Example-Repo"),
        (
            Some(row.as_str()),
            "sbxm repair Example-Org/Example-Repo --relocate-to ",
        ),
        (Some("[]"), "sbxm destroy Example-Org/Example-Repo"),
        (Some("invalid"), "sbx"),
    ] {
        if let Some(listing) = listing {
            if registered.paths.root().exists() {
                std::fs::remove_dir_all(registered.paths.root())?;
            }
            world.answering("sbx ls --json", 0, listing);
        }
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
        assert_eq!(
            add::exec(&args, &context, &mut ui, &world, &mut prompt),
            ExitCode::Failure
        );
        drop(ui);
        let message = String::from_utf8(errors).required()?;
        assert!(
            message.contains("project-registered-elsewhere")
                && message.contains(&*expected.to_string_lossy())
                && message.contains(&*registered.paths.root().to_string_lossy()),
            "{message}"
        );
        assert!(message.contains(expected_command), "{message}");
        if listing == Some("invalid") {
            assert!(!message.contains("sbxm destroy"));
        }
        assert_eq!(std::fs::read(bench.location.registry_file())?, stored);
        assert!(!bench.location.config_file().exists());
        assert_eq!(registered.paths.root().exists(), listing.is_none());
    }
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
