//! `ctl.*`: what the assistant session may do to Runwick itself (`runwick ctl …`). The host
//! accepts these only from the assistant's own running CLI, never from a window or another
//! session. Places are named by references: `p:<project>`, `w:<project>/<workspace>`, `s:<id>`,
//! `n:<id>`.

use crate::method;
use serde::{Deserialize, Serialize};

/// One place, named by a reference. `p:` may be left out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Target {
    pub target: String,
}

/// A place as the commands print it: `reference (label)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Place {
    /// What other commands accept for this place: its name or short id, or its folder or full id
    /// where the short form fits several.
    pub reference: String,
    /// What tells it apart for a person: the folder of a project or workspace, the title of a
    /// session.
    pub label: String,
}

/// Where the person's window looks, or looked last when none is open. A place that is gone,
/// archived or not the assistant's to see is left out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Where {
    pub window_open: bool,
    pub project: Option<Place>,
    pub workspace: Option<Place>,
    pub session: Option<Place>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Shown {
    pub place: Place,
    /// False when no window was there to show it.
    pub window_open: bool,
}

method!(CtlWhere, "ctl.where", () => Where);
method!(CtlShow, "ctl.show", Target => Shown);
