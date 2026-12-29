//! どの案件でもDocker Engineが要るcommandが、案件選択や変更より先に、Engineの停止を
//! 報告する契約。
use crate::design::prompt::{RecordedScreen, ScriptedKeys};
use crate::design::{PromptUi, RenderingPolicy, Ui};
use crate::diagnostics::ExitCode;
use crate::i18n::Locale;
use crate::testing::global_status::FakeHost;
use crate::testing::outcome::{Checked, Required};
use crate::testing::project::{Fixture, project_id};
use crate::testing::scripted_clock::ScriptedClock;

use super::{Command, Context, open, rebuild};

#[test]
fn a_stopped_engine_is_reported_before_any_prompt_or_mutation() -> Checked {
    let clock = ScriptedClock::default();
    let fixture = Fixture::new()?;
    let project = fixture.register("owner/repo")?;
    let before = std::fs::read(project.paths.metadata_file()).required()?;
    for (locale, checking) in [
        (Locale::En, "Checking Docker connectivity."),
        (Locale::Ja, "Dockerへの疎通を確認します。"),
    ] {
        for explicit in [false, true] {
            let requested = explicit.then(|| project_id("owner/repo")).transpose()?;
            for command in [
                Command::Open(open::Args {
                    project: requested.clone(),
                    index: None,
                }),
                Command::Rebuild(requested.clone()),
            ] {
                let host = FakeHost::macos().failing(
                    "docker version --format {{.Server.Version}}",
                    "Cannot connect to the Docker daemon. Is the docker daemon running?",
                    1,
                );
                let screen = RecordedScreen::new();
                let policy = RenderingPolicy::plain();
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                let code = {
                    let mut ui = Ui::capture(locale, policy, &mut stdout, &mut stderr);
                    let mut prompt = PromptUi::new(
                        locale,
                        policy.stderr,
                        Box::new(ScriptedKeys::canceling()),
                        Box::new(screen.clone()),
                    );
                    let context = Context {
                        location: &fixture.location,
                        workspace_root: &fixture.workspace_root,
                        clock: &clock,
                        locale,
                        can_prompt: !explicit,
                    };
                    match &command {
                        Command::Open(args) => {
                            open::exec(args, &context, &mut ui, &host, &mut prompt)
                        }
                        Command::Rebuild(project) => {
                            rebuild::exec(project.as_ref(), &context, &mut ui, &host, &mut prompt)
                        }
                        _ => unreachable!("this test covers commands that always need the engine"),
                    }
                };
                let stderr = String::from_utf8(stderr).required()?;
                assert_eq!(code, ExitCode::Failure, "{command:?}: {stderr}");
                assert!(stderr.contains(checking), "{command:?}: {stderr}");
                assert!(
                    stderr.contains("docker-unreachable"),
                    "{command:?}: {stderr}"
                );
                assert!(
                    stderr.contains("Is the docker daemon running?"),
                    "{command:?}: {stderr}"
                );
                assert!(stdout.is_empty(), "{command:?}: no result or plan");
                assert!(screen.drawn().is_empty(), "{command:?}: no selection");
                assert_eq!(
                    std::fs::read(project.paths.metadata_file()).required()?,
                    before
                );
            }
        }
    }
    Ok(())
}
