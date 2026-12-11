use std::path::PathBuf;

use crate::project::ProjectId;

/// repairの対象と、消失したproject directoryの復旧先。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Args {
    pub project: Option<ProjectId>,
    pub relocate_to: Option<PathBuf>,
}
