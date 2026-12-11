//! `repair`の実行。

use super::Args;
use crate::boundary::host::HostEnvironment;
use crate::design::{PromptUi, Ui};
use crate::diagnostics::ExitCode;

use super::{
    super::{Context, report},
    print,
};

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
    prompt.set_locale(locale);
    if let Err(error) = crate::support::sbx_cli::require_ready(context.location, host, ui) {
        return report(ui, &error);
    }
    if let Err(error) =
        crate::support::git_cli::require_supported_version(context.location, host, ui)
    {
        return report(ui, &error);
    }

    if let Some(destination) = &args.relocate_to {
        return match super::relocate::relocate(
            args.project.as_ref(),
            destination,
            context,
            ui,
            host,
            prompt,
        ) {
            Ok(()) => ExitCode::Success,
            Err(error) => report(ui, &error),
        };
    }

    let prepared = match super::run::prepare(
        context.location,
        args.project.as_ref(),
        host,
        context.workspace_root,
        prompt,
        ui,
    ) {
        Ok(prepared) => prepared,
        Err(error) => return report(ui, &error),
    };
    ui.stdout(&print::plan_document(&prepared.plan));

    match super::run::execute(host, prepared, &config, context.workspace_root, ui) {
        Ok(output) => {
            for warning in &output.warnings {
                ui.warning(warning);
            }
            ui.stdout(&print::document(&output));
            ExitCode::Success
        }
        Err(error) => report(ui, &error),
    }
}

#[cfg(test)]
#[path = "exec_test.rs"]
mod exec_test;
