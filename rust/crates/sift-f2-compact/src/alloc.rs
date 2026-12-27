//! RAII `FsmEngine`-backed [`PageAlloc`] adapter (`FsmPartAlloc`) guaranteeing
//! zero leaked or double-freed extents on compaction/transform-log abort, plus
//! shared part-I/O, compaction-publish, and byte-cursor helpers.

pub(crate) mod le {}
