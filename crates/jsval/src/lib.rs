//! JavaScript value semantics on top of [`serde_json::Value`].
//!
//! The gateway is a port of a JavaScript engine that manipulates loosely typed
//! JSON. Small differences in truthiness, number formatting, UTF-16 lengths or
//! key order change what goes over the wire, so every ported module goes
//! through these helpers instead of re-deriving the rules.

pub mod date;
pub mod env;
pub mod json;
pub mod json_error;
pub mod num;
pub mod re;
pub mod text;
pub mod value;

pub use json::{is_json, parse, parse_body, stringify, stringify_pretty, to_bytes};
pub use json_error::parse_error;
pub use num::{fmt_num, num};
pub use re::{Caps, Re};
pub use serde_json::{Map, Value, json};
pub use text::{len16, slice16, trim};
pub use value::{Js, JsMut, NULL, js_string, obj, or, or_else, to_number, type_of};

/// A JSON object with insertion order, like a JS object literal.
pub type Obj = Map<String, Value>;

/// `re!("pattern", "flags")` — a lazily compiled JS regular expression.
#[macro_export]
macro_rules! re {
    ($p:expr) => {
        $crate::re!($p, "")
    };
    ($p:expr, $f:expr) => {{
        static RE: std::sync::LazyLock<$crate::Re> =
            std::sync::LazyLock::new(|| $crate::Re::new($p, $f));
        &*RE
    }};
}
