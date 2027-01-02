#![cfg(feature = "host-pg")]
use crate::host::types::{
    CAuxBudget, CCTest, CChunk, CChunkOpts, CColIn, CColPred, CGranuleDesc, CGranulePartDict, CGranuleView, CPartBuf,
    CPromoPrefix, CR3ColDef, CTidHashBuild,
};
use crate::leaves::Handle;
use core::ffi::{c_char, c_int};
use sift_abi::handles::{SiftCc, ZstdDDict};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::abi::{CStringInfoData, SiftChunkRef as CChunkRef};

type ConstHandle = *const core::ffi::c_void;
#[cfg(feature = "testing")]
pub type CfiltStatHook = unsafe extern "C" fn(u32, u64);

host_group! { gran_port: GranPortHost {
    raw_c sift_dsm_find(name: *const c_char, size: *mut usize) -> Handle;
    #[cfg(feature = "testing")]
    safe_c sift_cfilt_stat_set_hook(hook: Option<CfiltStatHook>);
    #[cfg(feature = "testing")]
    safe_c sift_cfilt_stat_add(id: u32, delta: u64);
    #[cfg(feature = "testing")]
    safe_c sift_cfilt_stat_framed_begin();
    #[cfg(feature = "testing")]
    safe_c sift_cfilt_stat_framed_end();
    #[cfg(feature = "testing")]
    safe_c sift_cfilt_stat_read_local(out: Option<&mut [u64; 9]>, reset: bool);
    raw_c sift_r3_join_fill(arg: Handle, off: u64, n: u64, out: *mut c_char, err: *mut SiftErrBuf) -> SiftStatus;
    safe_c sift_cc_min(c: Option<&SiftCc>) -> i64;
    safe_c sift_cc_max(c: Option<&SiftCc>) -> i64;
    raw_c sift_cc_open_rows(mcxt: *mut HostMemCtx, blob: *const u8, len: usize, verify: bool, nrows: u32) -> Handle;
    raw sift_ctest_make(def: *const CR3ColDef, p: *const CColPred, out: *mut CCTest);
    raw sift_f2_iin_dict(p: *const CColPred, n: u32, off: *const u32, bytes: *const u8, yes: *mut u64, maybe: *mut u64) -> u32;
    raw sift_f2_rel(rel: *mut HostRel) -> *const u8;
    raw sift_f2_store_open(rel: *mut HostRel) -> *const u8;
    safe sift_daymask_begin(col: u16, is_usec: bool) -> Handle;
    raw sift_f2_key_marks_add_granule(m: Handle, gcols: *const CColIn, cnt: c_int);
    raw sift_f2_key_marks_begin(cols: *const CColIn, sc: *const u16, sf: *const u8, ns: c_int) -> Handle;
    raw sift_f2_key_marks_cap_subgran(m: Handle, cap_bytes: u64);
    raw sift_f2_key_marks_enable_subgran(m: Handle, tcol0: u16);
    raw sift_f2_key_marks_finish(m: Handle, ng: c_int, len_out: *mut u64) -> Handle;
    raw sift_preagg_v2_finish(pa: Handle, len_out: *mut u64) -> Handle;
    raw sift_skip_join(rel: *mut HostRel, src: *const Handle, n: c_int, aux: *mut CAuxBudget, out_buf: *mut CPartBuf) -> bool;
    raw sift_vers_v2_maybe_compact(allow: bool, vers: *mut CPartBuf, fmt21_flags: *mut u32) -> bool;
    raw_c sift_cc_decode(cc: *const SiftCc, out: *mut i64);
    raw_c sift_cc_decode_range(cc: *const SiftCc, from: u32, cnt: u32, out: *mut i64);
    raw_c sift_cc_decode_sel(cc: *const SiftCc, idx: *const u32, m: u32, out: *mut i64);
    raw_c sift_cc_decode_strs_dict(mcxt: *mut HostMemCtx, blob: *const u8, len: usize, n: u32, min_n: u32, min_bytes: usize, off: *mut *mut u32, bytes: *mut *mut c_char, ddict: *const ZstdDDict);
    raw_c sift_cc_decode_strs_into(blob: *const u8, len: usize, n: u32, off: *mut u32, dst: *mut c_char, cap: usize);
    raw_c sift_cc_decode_u32(cc: *const SiftCc, out: *mut u32);
    raw_c sift_cc_strs_bytes(blob: *const u8, len: usize, n: u32) -> u32;
    raw sift_chunk_put_tids(body: *mut CStringInfoData, tids: *const u64, n: c_int, ref_: *mut CChunkRef, opt: *const CChunkOpts);
    raw sift_chunk_tids_head(ck: *const CChunk, nrows: c_int, w: c_int, out: *mut u64);
    raw sift_prefix_get_head(b: *const c_char, end: *const c_char, px: *mut CPromoPrefix) -> usize;
    raw sift_prefix_put_head(s: *mut CStringInfoData, px: *const CPromoPrefix);
    raw sift_granule_part_dict(v: *const CGranuleView, col: c_int, kind: c_int) -> *const CGranulePartDict;
    raw sift_tid_hash_build(rows: ConstHandle, level: u16, gstart: *const c_int, ng: c_int, rpack: bool, len: *mut u64) -> *mut c_char;
    raw sift_tid_hash_build_add(b: *mut CTidHashBuild, tids: *const u64, n: u32);
    raw sift_tid_hash_build_begin(b: *mut CTidHashBuild, nrows: u64, ng: u32, len: *mut u64);
    raw sift_tid_hash_build_end(b: *mut CTidHashBuild, dir: *const CGranuleDesc, ng: u32) -> *mut c_char;
} }
