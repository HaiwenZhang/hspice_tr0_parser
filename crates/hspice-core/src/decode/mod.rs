//! Format-independent decoding: row layouts, the table state machines, and
//! the column collectors.

pub(crate) mod collect;
pub(crate) mod direct;
pub(crate) mod layout;
pub(crate) mod machine;
pub(crate) mod text;
