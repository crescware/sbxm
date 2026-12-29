//! 公開command。
//!
//! 1 commandが1 directoryを持ち、そのdirectoryが引数、実行、出力を持つ。1 commandからしか
//! 呼ばれないものはそのdirectoryへ置き、commandをまたぐものは`crate::support`が持つ。
//!
//! 本moduleはcommandの一覧そのものとし、command固有の知識を持たない。

pub mod add;
pub mod apply;
mod command;
mod command_line_values;
mod context;
pub mod destroy;
#[cfg(test)]
#[path = "docker_preflight_test.rs"]
mod docker_preflight_test;
pub mod files;

#[cfg(test)]
#[path = "git_preflight_test.rs"]
mod git_preflight_test;
pub mod guide;
#[cfg(test)]
#[path = "inspection_progress_test.rs"]
mod inspection_progress_test;
pub mod ls;
pub mod open;
#[cfg(test)]
#[path = "open_requirements_test.rs"]
mod open_requirements_test;
mod present;
#[cfg(test)]
#[path = "print_test.rs"]
mod print_test;
pub mod rebuild;
#[cfg(test)]
#[path = "recovery_test.rs"]
mod recovery_test;
pub mod repair;
mod report;
mod saving;
pub mod status;
pub mod stop;
pub mod sync;

pub use command::Command;
pub use context::Context;
pub use report::report;

#[cfg(test)]
#[path = "command_line_test.rs"]
mod command_line_test;

#[cfg(test)]
#[path = "sbx_preflight_test.rs"]
mod sbx_preflight_test;
