use crate::boundary::host::HostEnvironment;
use crate::design::{PromptUi, Ui};
use crate::diagnostics::ExitCode;
use crate::msg;
use crate::paths::ProjectParent;

use crate::commands::add::AddRequest;
use crate::commands::add::{Args, print};
use crate::commands::{Context, report};

use super::{choose_git_identity, choose_language};

pub fn exec(
    args: &Args,
    context: &Context,
    ui: &mut Ui,
    host: &dyn HostEnvironment,
    prompt: &mut PromptUi,
) -> ExitCode {
    let (config, locale) = match context.settings() {
        Ok(pair) => pair,
        Err(error) => return report(ui, &error),
    };
    ui.set_locale(locale);
    if let Err(error) =
        crate::support::git_cli::require_supported_version(context.location, host, ui)
    {
        return report(ui, &error);
    }

    // cwdはsbxmが選ぶ場所ではない。project rootを足す親directoryとして受け取る。
    let parent = match ProjectParent::current() {
        Ok(parent) => parent,
        Err(error) => return report(ui, &error),
    };
    // 登録する対象は、clone URLと同じく何かを訊く前に確かめる。対象の誤りを、言語や
    // 名義を決めたあとで知らせない。
    if matches!(args.target, super::AddTarget::Local { .. }) {
        ui.progress(msg!("progress-inspect-host-repository"));
    }
    let request = match AddRequest::resolve(args, &parent, host) {
        Ok(request) => request,
        Err(error) => return report(ui, &error),
    };

    let requested = crate::paths::ProjectPaths::derive(&parent, request.repository.canonical_id());
    let location_check = crate::registry::load(context.location).and_then(|registry| {
        if let Some(entry) = registry.find(request.repository.canonical_id()) {
            super::require_add_location(
                entry,
                &requested,
                Some((host, context.workspace_root, ui)),
            )?;
        }
        Ok(())
    });
    if let Err(error) = location_check {
        return report(ui, &error);
    }
    let locale = match choose_language(context, &config, locale, prompt) {
        Ok(chosen) => chosen,
        Err(error) => return report(ui, &error),
    };
    ui.note_prompt_output();
    ui.set_locale(locale);
    prompt.set_locale(locale);

    // 名義は、この実行が何かを作る前に決める。訊くなら選んだ言語で訊く。
    if args.git_identity.is_none() && config.git_identity.is_none() && context.can_prompt {
        ui.progress(msg!("progress-inspect-identity"));
    }
    let git_identity = match choose_git_identity(context, &config, args, host, prompt) {
        Ok(chosen) => chosen,
        Err(error) => return report(ui, &error),
    };
    ui.note_prompt_output();

    match crate::commands::add::run::run(
        context.location,
        &parent,
        &request,
        &git_identity,
        host,
        ui,
    ) {
        Ok(output) => {
            ui.stdout(&print::document(&output));
            ExitCode::Success
        }
        Err(error) => report(ui, &error),
    }
}

#[cfg(test)]
#[path = "exec_test.rs"]
mod exec_test;
