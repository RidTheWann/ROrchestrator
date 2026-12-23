//! Tool names the request translation changed, for the response side
//! (`_toolNameMap`, its `RESPONSES_NAMESPACES` entry and `_customToolNames`).

use std::collections::{HashMap, HashSet};

#[derive(Default, Clone, Debug)]
pub struct ToolNames {
    /// Upstream name to client name.
    pub names: HashMap<String, String>,
    /// Flattened upstream name to the client's namespaced tool; empty when the
    /// request had no namespaces.
    pub namespaces: HashMap<String, Namespaced>,
    /// Freeform (`custom`) tools sent upstream as functions.
    pub custom: HashSet<String>,
}

#[derive(Clone, Debug)]
pub struct Namespaced {
    pub namespace: String,
    pub name: String,
    /// JS `type`: `function` or `custom`.
    pub kind: String,
}
