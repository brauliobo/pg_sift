//! Two-level preagg core runtime: ABI mirrors, PG leaf imports, companion/lookup/gran-set
//! execution (`comp`), and spine/jexpr/key emission (`spine`).

pub mod abi;
pub(crate) mod abi_ops;
pub(crate) mod comp;
pub(crate) mod comp_exec;
pub(crate) mod pg;
pub mod spine;
pub(crate) mod spine_emit;
