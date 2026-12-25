#![forbid(unsafe_code)]

//! Format 1 Core Storage & Portable Column Encoders (`sift-f1-store`).
//!
//! 100% Format 1 on-disk wire parity (column format minors `3..55`, zero dropped
//! features) with strict zero-`unsafe` safe Rust and compile-time isolation
//! between `dir_substrate` (`bm25 ⊥ f1`) and `tomb` / F1 columnar codecs.
//!
//! ## Module Architecture
//! - [`dir_substrate`]: Format 1 page/extent directory substrate shared with
//!   `sift-bm25` — strictly independent of [`tomb`] and columnar F1 modules:
//!   - [`wire`]: Metapage, directory/chain headers, segment headers, bounds (`SiftBound`), cursors.
//!   - [`freelist`]: Safexid-gated first-fit extent allocator (P3/P4), recycling, `FreeProfile`.
//!   - [`dirchain`]: Copy-on-write 1–3 level chained directory (`SIFT_DIR_CHAINED`), range pruning.
//!   - [`live`]: `live` v1 + `live2` v2 + `BND2` dirty-block bounds (`SIFT_LIVE2_BOUNDS_MAX`).
//!   - [`store`]: `StreamWriter`/`StreamReader` (8-pin LRU), atomic P1–P8 directory publish, verify.
//!   - [`space`]: Offline (P7) / online (P7a) truncation, `ShrinkLayout`, `RelocMap`, extent map.
//! - [`tomb`]: `TOMB` append-only log, `PJD1`/`PJD2` (CRC32C) pair-journal directory, `DVEC`/`DVEC_BODY`.
//! - [`enc`]: Column format minors `3..55`, `SiftCChunk` (`CONST`/`FOR`/`PACK`/`CC`/`STRS`/`ISTR`),
//!   `COLU`/`COLK` units, `DLTA` table write buffers & `WBUFKEY`.
//! - [`dict`]: All 6 dictionary forms (`0..5`), `DICT_HASHED`, `DICT_PERM_PACKED`, `DICT_TSIG_MAGIC`.
//! - [`gorder`]: `COGD` ver 1–6 global-order blocks (plain, grouped, text, compact, textperm, seekable).
//! - [`f1_preagg`]: `COLP` v1–v8 pre-aggregates, 128-bit sums, cubes, rollups, `COLT`/`COLR`/`COLH`.
//! - [`f1_scope`]: `CUPS`/`CUPK` superunits & scope key groups, `CSTP`/`CSTJ`/`CCUT`, `VALRUN`.
//! - [`seg`]: Complete immutable F1 segment reader/writer (`COLD`, `COLZ`, `COLP`, `COLV`, `LST1`, `MRR1`, `NET`).

pub mod bound;
pub mod dirchain;
pub mod freelist;
pub mod live;
mod live2;
pub mod space;
pub mod store;
pub mod wire;
mod wire_cursor;

/// Isolated Format 1 directory substrate (`bm25 ⊥ f1` boundary — zero imports from `tomb` or `col/f1`).
pub mod dir_substrate {
    pub use crate::{dirchain, freelist, live, space, store, wire};
}

pub mod chunk_codec;
pub mod dict;
pub mod enc;
pub mod f1_preagg;
pub mod f1_scope;
pub mod gorder;
mod gorder_seek;
pub mod seg;
pub mod seg_aux;
pub mod tomb;
mod tomb_dv;
mod unit;
pub mod unit_find;
pub mod ver_xstamp;
