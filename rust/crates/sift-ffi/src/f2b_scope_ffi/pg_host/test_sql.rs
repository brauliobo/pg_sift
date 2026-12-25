//! Rust implementations of all 28 `SIFT_TESTING` SQL inspection/telemetry
//! functions and `sift_f2_scope_note` (replacing 500+ LOC of `f2_scope_pg_test.c`).

#![allow(unused_imports)]
#![cfg(feature = "testing")]

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SiftScopeCubeAccC, SiftScopeL2RootC, SiftScopeMemberKeyC, SiftScopeMetaC, SiftScopeNewestC,
    SiftScopeQueryNeedsC, StringInfoDataC,
};
use crate::f2a_cube_ffi::cube::sift_scube_free;
use crate::f2a_cube_ffi::opt_stream::sift_f2_scope_opt_stats;
use crate::f2a_cube_ffi::route_api::object::{
    sift_scope_key_cube, sift_scope_l2_find, sift_scope_meta_close,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::CStaticCell;
use super::super::chunk_tree_types::{CSiftScopeChunkStats, sift_f2_scope_chunk_stats};
use super::super::scope_structs::CScopeHandle;
use super::super::stats_test_ffi::{
    CScopeBuildStatsIn, sift_rs_f2b_telemetry_build_read, sift_rs_f2b_telemetry_map_puts,
    sift_rs_f2b_telemetry_note, sift_rs_f2b_telemetry_refresh_read,
};
use super::super::test_rt::{
    sift_rs_f2b_test_digest, sift_rs_f2b_test_info_fmt, sift_rs_f2b_test_meta_linear,
    sift_rs_f2b_test_storage, sift_rs_f2b_test_v3_info,
};
use super::super::w6_externs::scope_root_at;
use super::super::w6_structs::{
    CScopeOptions, CScopeStorageFull, sift_f2_scope_refreshes, sift_test_f2_scope_cas_misses,
};
use super::leaves_a::{
    sift_pg_mcxt_allocated, sift_pg_mcxt_create, sift_pg_mcxt_switch, sift_pg_rel_name,
    sift_pg_rel_nblocks, sift_pg_rel_oid, sift_pg_stringinfo_init, sift_pg_w4_index_close_nolock,
    sift_pg_w4_rel_close_nolock, sift_pg_w4_table_close_nolock, sift_pg_w5b_rel_is_scope_am,
    sift_pg_w6b_index_close_share,
};
use super::{F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_q, pg_q_p, pg_t};

pub(super) use sift_abi::pg::{INT8OID, TEXTOID};
pub(super) const SIFT_SCOPE_NO_MONTH: i32 = i32::MIN;
pub(super) const ERRCODE_WRONG_OBJECT_TYPE: i32 = 0x0900_8084;
pub(super) const ERRCODE_NO_DATA_FOUND: i32 = 0x0200_0020;
pub(super) const ERRCODE_DATATYPE_MISMATCH: i32 = 0x0400_8084;
pub(super) const ERRCODE_INTERNAL_ERROR: i32 = 0x0000_0a28;

/// Exact C ABI mirror of `SiftScopeProjEmTestStats` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CScopeProjEmTestStats {
    pub non_member_payload_decodes: i64,
    pub member_first_skips: i64,
    pub em_post_sparse_cube_reads: i64,
    pub em_sparse_drops: i64,
    pub em_slot_cache_hits: i64,
}

#[unsafe(no_mangle)]
pub static sift_f2_scope_last_build: CStaticCell<CScopeBuildStatsIn> =
    CStaticCell::new(CScopeBuildStatsIn {
        granules: 0,
        skipped: 0,
        pure: 0,
        impure: 0,
        cube_reads: 0,
        tail_reads: 0,
        route_granules: 0,
        row_decodes: 0,
        l1_flushes: 0,
        evictions: 0,
        l2_spills: 0,
        l2_spill_bytes: 0,
        peak_live: 0,
        runs: 0,
        between_granules: 0,
        split_granules: 0,
        before_evict: 0,
        exact_posting_hit_granules: 0,
        granules_after_part_expand: 0,
        granules_after_key_expand: 0,
        em_repair_rows: 0,
        internal_full_rebuilds: 0,
        internal_rebuild_reason: ptr::null(),
    });

#[unsafe(no_mangle)]
pub static sift_f2_scope_proj_em_stats: CStaticCell<CScopeProjEmTestStats> =
    CStaticCell::new(CScopeProjEmTestStats {
        non_member_payload_decodes: 0,
        member_first_skips: 0,
        em_post_sparse_cube_reads: 0,
        em_sparse_drops: 0,
        em_slot_cache_hits: 0,
    });

pub(crate) unsafe fn sift_pg_w6a_md5_hex(
    data: *const c_char,
    len: usize,
    hex_out: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = data.cast_mut().cast();
    a.p[1] = hex_out.cast();
    a.u[1] = len as u64;
    unsafe { pg_t(2, &mut a, err) }
}

/// Replaces `sift_f2_scope_note` (`src/host_pg/f2_scope_pg_test.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_scope_note(mode: *const c_char, built: bool) {
    let mut df = 0i32;
    let mut dp = 0i32;
    let mut dc = 0i32;
    unsafe {
        let last = sift_f2_scope_last_build.as_ptr();
        sift_rs_f2b_telemetry_note(mode, built, last, &mut df, &mut dp, &mut dc);
        let r = &mut *sift_f2_scope_refreshes.as_ptr();
        if df > 0 {
            r.full += df;
        }
        if dp < 0 && r.parts > 0 {
            r.parts += dp;
        }
        if dc < 0 && r.combined > 0 {
            r.combined += dc;
        }
        ptr::write_bytes(last, 0, 1);
    }
}

/* ---- Test SQL Arg / Datum Helpers (zero live Drop across pg_rs_call) ---- */

pub(super) unsafe fn arg_u64(fcinfo: *mut c_void, sub: u64, idx: i32) -> u64 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = fcinfo;
    a.i[0] = i64::from(idx);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(0, &mut a, eb)) };
    a.u[1]
}
pub(super) unsafe fn arg_i64(fcinfo: *mut c_void, sub: u64, idx: i32) -> i64 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = fcinfo;
    a.i[0] = i64::from(idx);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(0, &mut a, eb)) };
    a.i[1]
}
pub(super) unsafe fn arg_cstr(fcinfo: *mut c_void, idx: i32) -> *mut c_char {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = fcinfo;
    a.i[0] = i64::from(idx);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(0, &mut a, eb)) };
    a.p[1].cast()
}
pub(super) unsafe fn datum_op(
    fcinfo: *mut c_void,
    sub: u64,
    p1: *const c_void,
    p2: *const c_void,
    u1: u64,
    i0: i64,
) -> usize {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = fcinfo;
    a.p[1] = p1.cast_mut();
    a.p[2] = p2.cast_mut();
    a.u[1] = u1;
    a.i[0] = i0;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(1, &mut a, eb)) };
    a.u[2] as usize
}
pub(super) unsafe fn raise_err(code: i32, msg: *const c_char) -> ! {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 14;
    a.i[0] = i64::from(code);
    a.p[0] = msg.cast_mut().cast();
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut a, eb)) };
    unreachable!()
}
pub(super) unsafe fn return_reset_stats_row<T>(
    fcinfo: *mut c_void,
    st: *mut T,
    vals: &[i64],
) -> usize {
    if unsafe { arg_u64(fcinfo, 2, 0) != 0 } {
        unsafe { ptr::write_bytes(st, 0, 1) };
    }
    unsafe { return_i64_row(fcinfo, vals) }
}

unsafe fn open_rel_and_heap(fcinfo: *mut c_void, lock: u64) -> (*mut c_void, *mut c_void) {
    let mut oa = F2ScopeArgs::default();
    oa.u[0] = 8;
    oa.u[1] = lock;
    oa.p[0] = fcinfo;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut oa, eb)) };
    let rel = oa.p[1];
    let hoid = unsafe { pg_q_p(20, 17, rel) as u32 };
    let mut ha = F2ScopeArgs::default();
    ha.u[0] = 5;
    ha.u[1] = u64::from(hoid);
    unsafe { pg_rs_call(rel, |eb| pg_t(2, &mut ha, eb)) };
    (rel, ha.p[0])
}

pub(super) unsafe fn return_i64_row(fcinfo: *mut c_void, vals: &[i64]) -> usize {
    let mut v = [0usize; 24];
    let n = [false; 24];
    for (dst, &val) in v.iter_mut().zip(vals.iter()) {
        *dst = val as usize;
    }
    unsafe { datum_op(fcinfo, 8, v.as_ptr().cast(), n.as_ptr().cast(), 0, 0) }
}
pub(super) unsafe fn rel_must_exist(oid: u32) -> u32 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.u[1] = u64::from(oid);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut a, eb)) };
    a.u[2] as u32
}
pub(super) unsafe fn active_snap() -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 11;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut a, eb)) };
    a.p[0]
}
pub(super) unsafe fn test_scoped_relid(relid: u32) -> u32 {
    let mut ca = F2ScopeArgs::default();
    ca.u[0] = 7;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_b(1, &mut ca, eb)) };
    let mut ra = F2ScopeArgs::default();
    ra.u[0] = 2;
    ra.u[1] = u64::from(relid);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_b(1, &mut ra, eb)) };
    let am = ra.u[2] as u32;
    if am != ca.u[3] as u32 && am != ca.u[4] as u32 {
        let mut na = F2ScopeArgs::default();
        na.u[0] = 12;
        na.u[1] = u64::from(relid);
        unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut na, eb)) };
        let rname = if na.p[0].is_null() {
            "?"
        } else {
            unsafe { CStr::from_ptr(na.p[0].cast()) }
                .to_str()
                .unwrap_or("?")
        };
        let mut buf = [0u8; 256];
        let s = format!("\"{rname}\" is not a sift_col index or sift_table\0");
        let n = s.len().min(buf.len() - 1);
        buf[..n].copy_from_slice(&s.as_bytes()[..n]);
        drop(s);
        unsafe { raise_err(ERRCODE_WRONG_OBJECT_TYPE, buf.as_ptr().cast()) };
    }
    relid
}
pub(super) unsafe fn test_open_scoped_rel(fcinfo: *mut c_void) -> *mut c_void {
    let oid = unsafe { arg_u64(fcinfo, 5, 0) as u32 };
    let _ = unsafe { test_scoped_relid(rel_must_exist(oid)) };
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = fcinfo;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut a, eb)) };
    a.p[1]
}
pub(super) unsafe fn err_no_summary(rel: *mut c_void, ord: i32) -> ! {
    let rname = unsafe { CStr::from_ptr(sift_pg_rel_name(rel)) }
        .to_str()
        .unwrap_or("?");
    let mut buf = [0u8; 256];
    let s = format!("index \"{rname}\" has no summary for scope {ord}\0");
    let n = s.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&s.as_bytes()[..n]);
    drop(s);
    unsafe { raise_err(ERRCODE_NO_DATA_FOUND, buf.as_ptr().cast()) };
}
pub(super) unsafe fn test_scope_refresh_do(relid: u32, force: bool) -> i32 {
    let mut ha = F2ScopeArgs::default();
    ha.u[0] = 4;
    ha.u[1] = u64::from(relid);
    ha.u[2] = 1;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut ha, eb)) };
    let heapoid = ha.u[2] as u32;
    if heapoid != 0 {
        let mut la = F2ScopeArgs::default();
        la.u[0] = 6;
        la.u[1] = u64::from(heapoid);
        unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut la, eb)) };
    }
    let mut oa = F2ScopeArgs::default();
    oa.u[0] = 7;
    oa.u[1] = u64::from(relid);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut oa, eb)) };
    let rel = oa.p[0];
    let n = if force {
        unsafe { super::super::refresh_main_rt::sift_f2_scope_refresh_stale(rel) }
    } else {
        unsafe { super::super::refresh_main_rt::sift_f2_scope_refresh(rel) }
    };
    unsafe { sift_pg_w4_rel_close_nolock(rel) };
    n
}

/* ---- Master SQL Dispatcher (28 Functions) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_test_sql(fcinfo: *mut c_void, which: i32) -> usize {
    match which {
        0 => unsafe {
            super::super::impact_members::sift_rs_f2b_member_probes_get(arg_u64(fcinfo, 2, 0) != 0)
                as usize
        },
        1 => 1,
        2 => {
            let mut st = [0i64; 3];
            let mut v = [0usize; 3];
            let n = [false; 3];
            unsafe {
                super::super::prebuilt_lineage_ffi::sift_rs_f2b_fast_flip_stats_get(
                    arg_u64(fcinfo, 2, 0) != 0,
                    st.as_mut_ptr(),
                );
                for i in 0..3 {
                    v[i] = st[i] as usize;
                }
                datum_op(fcinfo, 6, v.as_ptr().cast(), n.as_ptr().cast(), 0, 0)
            }
        }
        3 => {
            let r = unsafe { &*sift_f2_scope_refreshes.as_ptr() };
            let cur_base = [r.full, r.parts, r.dirty, r.combined];
            let mut s = [0i64; 18];
            let mut base = [0i32; 4];
            let mut mode_buf = [0 as c_char; 64];
            let mut v = [0usize; 25];
            let nulls = [false; 25];
            unsafe {
                sift_rs_f2b_telemetry_build_read(
                    arg_u64(fcinfo, 2, 0) != 0,
                    cur_base.as_ptr(),
                    s.as_mut_ptr(),
                    base.as_mut_ptr(),
                    mode_buf.as_mut_ptr(),
                    mode_buf.len(),
                );
                for i in 0..13 {
                    v[i] = s[i] as usize;
                }
                v[13] = (r.full - base[0]) as u32 as usize;
                v[14] = (r.parts - base[1]) as u32 as usize;
                v[15] = (r.dirty - base[2]) as u32 as usize;
                v[16] = (r.combined - base[3]) as u32 as usize;
                v[17] = s[13] as usize;
                v[18] = s[14] as usize;
                v[19] = datum_op(fcinfo, 1, mode_buf.as_ptr().cast(), ptr::null(), 0, 0);
                v[20] = r.fused_sources as u32 as usize;
                v[21] = r.merge_peak_bytes as usize;
                v[22] = s[15] as usize;
                v[23] = s[16] as usize;
                v[24] = s[17] as usize;
                datum_op(fcinfo, 8, v.as_ptr().cast(), nulls.as_ptr().cast(), 0, 0)
            }
        }
        4 => {
            let mut s = [0i64; 12];
            let mut reason = [0 as c_char; 128];
            let mut json_buf = ptr::null_mut::<c_char>();
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    json_buf = crate::c_host::sift_host_alloc(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        16384,
                        0,
                        false,
                        eb,
                    )
                    .cast();
                    if json_buf.is_null() {
                        SiftStatus::ErrOom
                    } else {
                        SiftStatus::Ok
                    }
                });
                sift_rs_f2b_telemetry_refresh_read(
                    arg_u64(fcinfo, 2, 0) != 0,
                    s.as_mut_ptr(),
                    reason.as_mut_ptr(),
                    reason.len(),
                    json_buf,
                    16384,
                );
                let mut v = [0usize; 14];
                let nulls = [false; 14];
                v[0] = s[0] as usize;
                v[1] = datum_op(fcinfo, 1, reason.as_ptr().cast(), ptr::null(), 0, 0);
                v[2] = datum_op(fcinfo, 2, json_buf.cast(), ptr::null(), 0, 0);
                for i in 1..12 {
                    v[i + 2] = s[i] as usize;
                }
                crate::c_host::sift_host_free(json_buf.cast());
                datum_op(fcinfo, 8, v.as_ptr().cast(), nulls.as_ptr().cast(), 0, 0)
            }
        }
        5 => {
            let oid = unsafe { rel_must_exist(arg_u64(fcinfo, 5, 0) as u32) };
            let part_id = unsafe { arg_i64(fcinfo, 4, 1) as u64 };
            let mut oa = F2ScopeArgs::default();
            oa.u[0] = 8;
            oa.u[1] = u64::from(oid);
            unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_b(0, &mut oa, eb)) };
            let rel = oa.p[0];
            let dropped =
                unsafe { super::super::bridge_rt::sift_f2s_bridge_drop_part(rel, part_id) };
            let mut cl = F2ScopeArgs::default();
            cl.u[0] = 1;
            cl.u[1] = 1;
            cl.p[0] = rel;
            let _ = unsafe { pg_q(25, &mut cl) };
            dropped as u32 as usize
        }
        6 => {
            let mut oa = F2ScopeArgs::default();
            oa.u[0] = 8;
            oa.u[1] = 1;
            oa.p[0] = fcinfo;
            unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut oa, eb)) };
            let rel = oa.p[1];
            let part_id = unsafe { arg_i64(fcinfo, 4, 1) as u64 };
            let mut ca = F2ScopeArgs::default();
            ca.u[0] = 13;
            ca.p[0] = fcinfo;
            ca.p[1] = rel;
            ca.u[1] = part_id;
            unsafe { pg_rs_call(rel, |eb| pg_t(2, &mut ca, eb)) };
            usize::from(ca.u[2] != 0)
        }
        7 => unsafe { test_v3_info(fcinfo) },
        8 => unsafe {
            let st = sift_f2_scope_opt_stats.as_ptr();
            let s = &*st;
            return_reset_stats_row(
                fcinfo,
                st,
                &[
                    s.dset_stream_reads,
                    s.dset_stream_bytes,
                    s.lazy_group_reads,
                    s.lazy_group_bytes,
                    s.dset_packed_bytes,
                    s.lazy_group_packed_bytes,
                ],
            )
        },
        9 => unsafe { sift_rs_f2b_telemetry_map_puts(arg_u64(fcinfo, 2, 0) != 0) as usize },
        10 => {
            let st = unsafe { &mut *sift_f2_scope_opt_stats.as_ptr() };
            let vals = [st.fanout_folds, st.membership_spills];
            if unsafe { arg_u64(fcinfo, 2, 0) != 0 } {
                st.fanout_folds = 0;
                st.membership_spills = 0;
            }
            unsafe { return_i64_row(fcinfo, &vals) }
        }
        11 => unsafe {
            let st = sift_f2_scope_proj_em_stats.as_ptr();
            let s = &*st;
            return_reset_stats_row(
                fcinfo,
                st,
                &[
                    s.non_member_payload_decodes,
                    s.member_first_skips,
                    s.em_post_sparse_cube_reads,
                    s.em_sparse_drops,
                    s.em_slot_cache_hits,
                ],
            )
        },
        12 => unsafe { test_scope_totals(fcinfo) },
        13 => unsafe { test_stale_chunk_move(fcinfo) },
        14 => unsafe { test_scope_storage(fcinfo) },
        15 => unsafe { test_scope_keys(fcinfo) },
        16 => unsafe { test_scope_latest(fcinfo) },
        17 => unsafe { test_scope_info(fcinfo) },
        18 => unsafe { test_scope_map_keys(fcinfo) },
        19 => {
            let rel = unsafe { test_open_scoped_rel(fcinfo) };
            let ord = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
            let cur = unsafe { super::super::cur_rt::sift_f2_scope_current(rel, ord) };
            unsafe { sift_pg_w4_index_close_nolock(rel) };
            usize::from(cur)
        }
        20 => {
            let oid = unsafe { test_scoped_relid(rel_must_exist(arg_u64(fcinfo, 5, 0) as u32)) };
            let nargs = unsafe { arg_u64(fcinfo, 0, 0) };
            let force = nargs > 1 && unsafe { arg_u64(fcinfo, 2, 1) != 0 };
            unsafe { test_scope_refresh_do(oid, force) as u32 as usize }
        }
        21 => {
            let oid = unsafe { test_scoped_relid(rel_must_exist(arg_u64(fcinfo, 5, 0) as u32)) };
            let misses = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
            let cm = sift_test_f2_scope_cas_misses.as_ptr();
            unsafe { *cm = misses };
            let mut n = 0i32;
            let mut eb = SiftErrBuf::zeroed();
            let st = unsafe {
                host_try_copy(
                    || {
                        n = test_scope_refresh_do(oid, true);
                    },
                    &mut eb,
                )
            };
            let rem = unsafe { *cm };
            unsafe { *cm = 0 };
            if st != SiftStatus::Ok {
                unsafe {
                    pg_rs_call(ptr::null_mut(), |out| {
                        *out = eb;
                        st
                    })
                };
            }
            let values = [n as u32 as usize, (misses - rem) as u32 as usize];
            let nulls = [false; 2];
            unsafe {
                datum_op(
                    fcinfo,
                    7,
                    values.as_ptr().cast(),
                    nulls.as_ptr().cast(),
                    0,
                    0,
                )
            }
        }
        22 => {
            let (rel, heap) = unsafe { open_rel_and_heap(fcinfo, 2) };
            unsafe {
                (*sift_f2_scope_refreshes.as_ptr()).par_workers = 0;
                super::super::build_rt::sift_f2_scope_build(heap, rel, 0);
                sift_pg_w4_table_close_nolock(heap);
                sift_pg_w4_index_close_nolock(rel);
                (*sift_f2_scope_refreshes.as_ptr()).par_workers as u32 as usize
            }
        }
        23 => {
            let rel = unsafe { test_open_scoped_rel(fcinfo) };
            let ord = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
            let sc = unsafe {
                super::super::scope_open_rt::sift_f2_scope_open(rel, ord, active_snap(), 0)
            };
            if sc.is_null() || !unsafe { super::super::scope_open_rt::sift_f2_scope_rings(sc) } {
                unsafe { err_no_summary(rel, ord) };
            }
            let mut hex = [0 as c_char; 33];
            unsafe {
                sift_rs_f2b_test_digest(&(*sc).meta, hex.as_mut_ptr());
                super::super::scope_open_rt::sift_f2_scope_close(sc);
                sift_pg_w4_index_close_nolock(rel);
                datum_op(fcinfo, 1, hex.as_ptr().cast(), ptr::null(), 0, 0)
            }
        }
        24 => unsafe {
            let c_ptr = sift_f2_scope_chunk_stats.as_ptr();
            let c = &*c_ptr;
            return_reset_stats_row(
                fcinfo,
                c_ptr,
                &[
                    c.last_reused_chunks,
                    c.last_total_chunks,
                    c.decompressed_bytes,
                    c.extent_writes,
                    c.extent_reuses,
                    c.reused_bytes_written,
                    c.extent_payload_written,
                    c.reused_hot_hits,
                    c.reused_hot_misses,
                    c.extent_bytes_written,
                    c.reused_decompressed_bytes,
                    c.root_payload_written,
                    c.hot_packed_bytes,
                    c.cold_packed_bytes,
                    c.header_packed_bytes,
                    c.route_packed_bytes,
                    c.entity_month_packed_bytes,
                    c.dict_packed_bytes,
                    c.monthmap_packed_bytes,
                ],
            )
        },
        25 | 26 => {
            let c = unsafe { &mut *sift_f2_scope_chunk_stats.as_ptr() };
            let slot = if which == 25 {
                &mut c.scope_chunks_rewritten
            } else {
                &mut c.packed_read_blocks
            };
            let n = *slot;
            if unsafe { arg_u64(fcinfo, 2, 0) != 0 } {
                *slot = 0;
            }
            n as usize
        }
        27 => {
            let nparts = unsafe { arg_i64(fcinfo, 3, 0) as i32 };
            if nparts <= 0 || nparts > 65536 {
                unsafe { raise_err(ERRCODE_INTERNAL_ERROR, c"nparts out of range".as_ptr()) };
            }
            let mut cur = F2ScopeArgs::default();
            cur.u[0] = 18;
            let cur_cx = unsafe {
                pg_q(1, &mut cur);
                cur.p[0]
            };
            let mut cx: *mut c_void = ptr::null_mut();
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_pg_mcxt_create(
                        cur_cx,
                        c"sift test scope meta linear".as_ptr(),
                        false,
                        &mut cx,
                        eb,
                    )
                });
            }
            let old = unsafe { sift_pg_mcxt_switch(cx) };
            let mut ok = true;
            let steps_ptr = super::super::slot_rt::sift_f2s_meta_probe_steps.as_ptr();
            unsafe {
                *steps_ptr = 0;
                sift_rs_f2b_test_meta_linear(cx, active_snap(), nparts, &mut ok);
            }
            let v = [unsafe { *steps_ptr } as usize, usize::from(ok)];
            let n = [false; 2];
            unsafe {
                let _ = sift_pg_mcxt_switch(old);
                let mut da = F2ScopeArgs::default();
                da.u[0] = 5;
                da.p[0] = cx;
                pg_rs_call(ptr::null_mut(), |eb| pg_a(10, &mut da, eb));
                datum_op(fcinfo, 6, v.as_ptr().cast(), n.as_ptr().cast(), 0, 0)
            }
        }
        _ => 0,
    }
}

pub(super) unsafe fn test_v3_info(fcinfo: *mut c_void) -> usize {
    let oid = unsafe { rel_must_exist(arg_u64(fcinfo, 5, 0) as u32) };
    let ord = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
    let mut oa = F2ScopeArgs::default();
    oa.u[0] = 8;
    oa.u[1] = u64::from(oid);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_b(0, &mut oa, eb)) };
    let rel = oa.p[0];
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let opened = if unsafe { sift_pg_w5b_rel_is_scope_am(rel) } {
        let hoid = unsafe { pg_q_p(20, 17, rel) as u32 };
        let mut ha = F2ScopeArgs::default();
        ha.u[0] = 3;
        ha.u[1] = u64::from(hoid);
        unsafe { pg_rs_call(rel, |eb| pg_b(0, &mut ha, eb)) };
        let heap = ha.p[0];
        let mut ba = F2ScopeArgs::default();
        ba.u[0] = 3;
        ba.p[0] = heap;
        ba.u[1] = u64::from(unsafe { sift_pg_rel_oid(rel) });
        unsafe { pg_rs_call(rel, |eb| pg_b(1, &mut ba, eb)) };
        let base_oid = ba.u[2] as u32;
        let mut op = false;
        if base_oid != 0 {
            let mut boa = F2ScopeArgs::default();
            boa.u[0] = 8;
            boa.u[1] = u64::from(base_oid);
            unsafe { pg_rs_call(rel, |eb| pg_b(0, &mut boa, eb)) };
            let base = boa.p[0];
            let stg = CScopeStorageFull {
                base,
                summaries: rel,
                _pad0: 0,
                build: ptr::null_mut(),
                publication_cost: 0,
            };
            op = unsafe {
                super::super::scope_storage_api::sift_scope_storage_open(
                    (&raw const stg).cast(),
                    ord,
                    (&raw mut meta).cast(),
                    0,
                )
            };
            let mut cl = F2ScopeArgs::default();
            cl.u[0] = 1;
            cl.u[1] = 1;
            cl.p[0] = base;
            let _ = unsafe { pg_q(25, &mut cl) };
        }
        let mut clh = F2ScopeArgs::default();
        clh.u[1] = 1;
        clh.p[0] = heap;
        let _ = unsafe { pg_q(25, &mut clh) };
        op
    } else {
        unsafe { super::super::cur_rt::sift_f2s_object(rel, ord, &mut meta, 0) }
    };
    if !opened {
        let mut cl = F2ScopeArgs::default();
        cl.u[0] = 1;
        cl.u[1] = 1;
        cl.p[0] = rel;
        let _ = unsafe { pg_q(25, &mut cl) };
        unsafe { err_no_summary(rel, ord) };
    }
    let compat_v3 = unsafe {
        sift_pg_rel_nblocks(rel) > 0
            && pg_q_p(20, 26, rel) != 0
            && (super::leaves_a::sift_pg_col_meta_compat_flags(rel)
                & sift_f2_wire::caps::SIFT_F23_SCOPE_NATIVE)
                != 0
    };
    let mut s = [0i64; 10];
    let mut is_v3 = false;
    unsafe { sift_rs_f2b_test_v3_info(&meta, s.as_mut_ptr(), &mut is_v3) };
    let mut v = [0usize; 12];
    let nulls = [false; 12];
    v[0] = (s[0] as i32) as u32 as usize;
    v[1] = usize::from(is_v3);
    for i in 1..10 {
        v[i + 1] = s[i] as usize;
    }
    v[11] = usize::from(compat_v3);
    let res = unsafe { datum_op(fcinfo, 8, v.as_ptr().cast(), nulls.as_ptr().cast(), 0, 0) };
    unsafe {
        sift_scope_meta_close(&mut meta);
        let mut cl = F2ScopeArgs::default();
        cl.u[0] = 1;
        cl.u[1] = 1;
        cl.p[0] = rel;
        let _ = pg_q(25, &mut cl);
    }
    res
}

#[allow(unused_imports)]
pub(crate) use super::test_sql_2::*;
