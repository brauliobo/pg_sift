//! Live C-ABI cutover for `src/col/f2/cube/` backed by `sift-f2-cube` and
//! `sift-ffi::f2::cube`.
//!
//! All host allocations, BufFile I/O, and PG callbacks go through `SIFT_HOST_TRY`
//! shims (`sift_host_*` and `sift_f2a_*` in `src/col/f2/cube/f2a_cube_pg.c`) so
//! zero `siglongjmp` unwinds ever cross a Rust stack frame.

pub mod abi;
pub mod absorbed;
pub mod api_build;
pub mod api_core;
pub mod api_io;
pub mod assemble;
pub mod assemble_em;
pub mod build;
pub mod build_end;
pub mod build_l1;
pub mod build_member;
pub mod build_preagg;
pub mod build_run;
pub mod build_time;
pub mod cube;
pub mod cubewire;
pub mod dayblock;
pub mod dayblock_emit;
pub mod dayblock_sparse;
pub mod delta;
pub mod dim;
pub mod dirty;
pub mod dirty_sub;
pub mod emit;
pub mod emit_stream;
pub mod ent_month;
pub mod ent_month_day;
pub mod ent_month_part;
pub mod ent_month_read;
pub mod evict;
pub mod evict_l1;
pub mod extrema;
pub mod heap;
pub mod inspect_sql;
pub mod join;
pub mod join_coal;
pub mod kept;
pub mod mask;
pub mod merge;
pub mod merge_par;
pub mod mpost;
pub mod mpost_read;
pub mod native_v3;
pub mod native_v3_read;
pub mod object;
pub mod object_excl;
pub mod opt_stream;
pub mod overlay;
pub mod pair_ckpt;
pub mod pair_ckpt_cow;
pub mod pairmap;
pub mod part_contrib;
pub mod part_contrib_codec;
pub mod pool;
pub mod refresh;
pub mod repair_plan;
pub mod ring_io;
pub mod route;
pub mod route_api;
pub mod route_parts;
pub mod row_delta;
pub mod sdict;
#[cfg(feature = "testing")]
pub mod test_harness;
pub mod topk;
pub mod wire;

pub(crate) mod common;
pub(crate) use common::*;
