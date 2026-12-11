//! `repair`のparser非依存command-line解釈。

use super::Args;
use crate::boundary::command_line::{ArgumentSyntax, Arguments, Builder, CommandSyntax};
use crate::boundary::terminal::PromptCapability;
use crate::commands::command_line_values::CommandLineValues;
use crate::diagnostics::Result;

pub(crate) struct CommandLine;

impl CommandLine {
    pub(crate) fn syntax(builder: &Builder) -> Result<CommandSyntax> {
        Ok(builder
            .command("repair", "cli-repair-about")?
            .arg(
                ArgumentSyntax::value("project", builder.text("cli-repair-project-help")?)
                    .value_name(CommandLineValues::PROJECT_VALUE_NAME),
            )
            .arg(
                ArgumentSyntax::value("relocate-to", builder.text("cli-repair-relocate-help")?)
                    .long("relocate-to")
                    .value_name("PATH"),
            ))
    }

    pub(crate) fn interpret(arguments: &Arguments, prompt: PromptCapability) -> Result<Args> {
        Ok(Args {
            project: CommandLineValues::optional_project(arguments, prompt, "sbxm repair")?,
            relocate_to: arguments.value("relocate-to").map(Into::into),
        })
    }
}
