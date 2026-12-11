use crate::boundary::host::HostEnvironment;
use crate::design::{PromptUi, Ui};
use crate::diagnostics::ExitCode;
use crate::paths::ProjectParent;

use crate::commands::add::Args;
use crate::commands::{Context, report};

pub fn exec(
    args: &Args,
    context: &Context,
    ui: &mut Ui,
    host: &dyn HostEnvironment,
    prompt: &mut PromptUi,
) -> ExitCode {
    // cwdはsbxmが選ぶ場所ではない。project rootを足す親directoryとして受け取る。
    match ProjectParent::current() {
        Ok(parent) => super::exec_at(args, &parent, context, ui, host, prompt),
        Err(error) => report(ui, &error),
    }
}

#[cfg(test)]
#[path = "exec_test.rs"]
mod exec_test;
