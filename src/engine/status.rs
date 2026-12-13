//! How a row ended up: the words `_status` and evidence use, and how far each can be
//! trusted.
use crate::names::names;

names! {
    /// The `_status` of a row, and the status of each lookup behind it.
    pub(crate) enum RowStatus {
        Matched = "matched",
        /// A record shares a declared unique key with another.
        Duplicate = "duplicate",
        /// A lookup found several records that disagree.
        Ambiguous = "ambiguous",
        Unmatched = "unmatched",
        /// A measure of the group skipped a null input.
        Incomplete = "incomplete",
        /// The group has a line that did not resolve.
        Unresolved = "unresolved",
    }
}

/// How far a group can be trusted, from its least certain line.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Standing {
    Matched,
    /// A measure skipped a null input.
    Incomplete,
    Unresolved,
}

impl From<RowStatus> for Standing {
    fn from(status: RowStatus) -> Self {
        match status {
            RowStatus::Matched => Standing::Matched,
            RowStatus::Incomplete => Standing::Incomplete,
            RowStatus::Duplicate
            | RowStatus::Ambiguous
            | RowStatus::Unmatched
            | RowStatus::Unresolved => Standing::Unresolved,
        }
    }
}

/// The status of a group with this standing.
impl From<Standing> for RowStatus {
    fn from(standing: Standing) -> Self {
        match standing {
            Standing::Matched => RowStatus::Matched,
            Standing::Incomplete => RowStatus::Incomplete,
            Standing::Unresolved => RowStatus::Unresolved,
        }
    }
}

impl From<RowStatus> for crate::model::Value {
    fn from(status: RowStatus) -> Self {
        Self::String {
            value: status.as_str().into(),
        }
    }
}
