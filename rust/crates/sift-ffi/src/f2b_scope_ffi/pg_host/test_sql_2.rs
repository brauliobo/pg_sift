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

#[allow(unused_imports)]
use super::test_sql::*;

pub(super) unsafe fn test_scope_totals(fcinfo: *mut c_void) -> usize {
    let mut ba = F2ScopeArgs::default();
    ba.u[0] = 8;
    ba.p[0] = fcinfo;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut ba, eb)) };
    let base = ba.p[1];
    let soid = unsafe { rel_must_exist(arg_u64(fcinfo, 5, 1) as u32) };
    let mut summary: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(base, |eb| {
            super::leaves_b::sift_pg_w6b_index_open_share(soid, &mut summary, eb)
        })
    };
    let mut sa = F2ScopeArgs::default();
    sa.p[0] = fcinfo;
    unsafe { pg_rs_call(base, |eb| pg_t(2, &mut sa, eb)) };
    let rsi = sa.p[1];
    let mut ia = F2ScopeArgs::default();
    ia.u[0] = 10;
    ia.u[1] = u64::from(unsafe { sift_pg_rel_oid(summary) });
    ia.p[0] = c"sift_scope".as_ptr().cast_mut().cast();
    unsafe { pg_rs_call(base, |eb| pg_t(2, &mut ia, eb)) };
    unsafe {
        pg_rs_call(base, |eb| {
            super::leaves_a::sift_pg_horizon_vac_begin(base, eb)
        })
    };
    let stg = CScopeStorageFull {
        base,
        summaries: summary,
        _pad0: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    if !unsafe {
        super::super::scope_storage_api::sift_scope_storage_open(
            (&raw const stg).cast(),
            0,
            (&raw mut meta).cast(),
            0,
        )
    } {
        unsafe { raise_err(ERRCODE_NO_DATA_FOUND, c"missing published scope".as_ptr()) };
    }
    for i in 0..meta.hdr.nkeys {
        let mut buf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
        let root = unsafe { scope_root_at(&meta, i, &mut buf) };
        let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        if !unsafe { sift_scope_key_cube(&meta, root, SIFT_SCOPE_NO_MONTH, &mut cube) }
            || cube.shape.nmeas != 1
            || cube.shape.float_meas.w[0] != 0
            || cube.shape.float_meas.w[1] != 0
        {
            unsafe {
                raise_err(
                    ERRCODE_DATATYPE_MISMATCH,
                    c"expected a stored cube with one integer measure".as_ptr(),
                )
            };
        }
        let v = [
            unsafe { (*root).scope_key } as usize,
            cube.row_count as usize,
            unsafe { (*cube.leaf).sum.lo } as usize,
        ];
        let n = [false; 3];
        let mut pa = F2ScopeArgs::default();
        pa.u[0] = 1;
        pa.p[0] = rsi;
        pa.p[1] = v.as_ptr().cast_mut().cast();
        pa.p[2] = n.as_ptr().cast_mut().cast();
        unsafe {
            pg_rs_call(base, |eb| pg_t(2, &mut pa, eb));
            sift_scube_free(&mut cube);
        }
    }
    unsafe {
        sift_scope_meta_close(&mut meta);
        let _ = pg_q_p(25, 12, base);
        sift_pg_w4_index_close_nolock(summary);
        sift_pg_w4_index_close_nolock(base);
    }
    0
}

pub(super) unsafe fn test_stale_chunk_move(fcinfo: *mut c_void) -> usize {
    let oid = unsafe { rel_must_exist(arg_u64(fcinfo, 5, 0) as u32) };
    let mut index: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            super::leaves_b::sift_pg_w6b_index_open_share(oid, &mut index, eb)
        })
    };
    let mut plan: *const c_void = ptr::null();
    unsafe {
        pg_rs_call(index, |eb| {
            super::leaves_b::sift_pg_plan_cache_get(index, &mut plan, eb)
        })
    };
    let sref = unsafe { super::super::pack_open::sift_f2_scope_ref(plan.cast(), 0) };
    if sref.is_null() {
        unsafe {
            pg_rs_call(index, |eb| {
                super::leaves_a::sift_pg_invariant_fail(
                    c"the stale chunk move test needs a published scope".as_ptr(),
                    eb,
                )
            });
        }
    }
    let mut cur = F2ScopeArgs::default();
    cur.u[0] = 18;
    let cur_cx = unsafe {
        pg_q(1, &mut cur);
        cur.p[0]
    };
    let mut cx: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_mcxt_create(
                cur_cx,
                c"sift test chunk moves".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        })
    };
    let old = unsafe { sift_pg_mcxt_switch(cx) };
    let bytes = unsafe { sift_pg_mcxt_allocated(cx) };
    let mut moved = false;
    for _ in 0..16 {
        moved |= unsafe {
            super::super::scope_storage_api::sift_f2_scope_move_chunk(
                index,
                0,
                u32::MAX,
                0,
                super::super::INVALID_BLOCK_NUMBER,
                0,
                ptr::null(),
                0,
                ptr::null(),
                0,
            )
        };
    }
    let released = unsafe { sift_pg_mcxt_allocated(cx) } == bytes;
    unsafe {
        let _ = sift_pg_mcxt_switch(old);
        let mut da = F2ScopeArgs::default();
        da.u[0] = 5;
        da.p[0] = cx;
        pg_rs_call(index, |eb| pg_a(10, &mut da, eb));
        sift_pg_w6b_index_close_share(index);
    }
    usize::from(!moved && released)
}

pub(super) unsafe fn test_scope_storage(fcinfo: *mut c_void) -> usize {
    let base_oid = unsafe { rel_must_exist(arg_u64(fcinfo, 5, 0) as u32) };
    let mut boa = F2ScopeArgs::default();
    boa.u[0] = 8;
    boa.u[1] = u64::from(base_oid);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| pg_b(0, &mut boa, eb)) };
    let base = boa.p[0];
    let fact = if unsafe { super::leaves_a::sift_pg_rel_is_index(base) } {
        let mut ha = F2ScopeArgs::default();
        ha.u[0] = 4;
        ha.u[1] = u64::from(base_oid);
        unsafe { pg_rs_call(base, |eb| pg_t(2, &mut ha, eb)) };
        let mut fo = F2ScopeArgs::default();
        fo.u[0] = 5;
        fo.u[1] = ha.u[2];
        unsafe { pg_rs_call(base, |eb| pg_t(2, &mut fo, eb)) };
        fo.p[0]
    } else {
        base
    };
    let mut dest: *mut c_void = ptr::null_mut();
    let mut filter: *mut c_void = ptr::null_mut();
    let doid = unsafe { rel_must_exist(arg_u64(fcinfo, 5, 1) as u32) };
    let foid = unsafe { rel_must_exist(arg_u64(fcinfo, 5, 2) as u32) };
    unsafe {
        pg_rs_call(base, |eb| {
            super::leaves_b::sift_pg_w6b_index_open_share(doid, &mut dest, eb)
        });
        pg_rs_call(base, |eb| {
            super::leaves_b::sift_pg_w6b_index_open_share(foid, &mut filter, eb)
        });
    }
    let mut pa = F2ScopeArgs::default();
    pa.p[0] = filter;
    unsafe { pg_rs_call(base, |eb| pg_b(2, &mut pa, eb)) };
    let options = CScopeOptions {
        member: 1,
        time: 2,
        _pad0: 0,
        dims: unsafe { arg_cstr(fcinfo, 3) },
        measures: unsafe { arg_cstr(fcinfo, 4) },
        topk: unsafe { arg_i64(fcinfo, 3, 5) as i32 },
        _pad1: 0,
        ring_cols: unsafe { arg_cstr(fcinfo, 6) },
        predicate: pa.p[1],
        spec: ptr::null_mut(),
    };
    let storage = CScopeStorageFull {
        base,
        summaries: dest,
        _pad0: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let mut pair = SiftScopeMemberKeyC { member: 1, key: 1 };
    let pairs = unsafe { crate::f2a_cube_ffi::pairmap::sift_spm_build(&mut pair, 1, false) };
    let mut out: StringInfoDataC = unsafe { core::mem::zeroed() };
    let mut err_msg: *const c_char = ptr::null();
    unsafe {
        pg_rs_call(base, |eb| {
            sift_pg_stringinfo_init((&raw mut out).cast(), eb)
        });
        pg_rs_call(base, |eb| {
            super::leaves_a::sift_pg_horizon_vac_begin(base, eb)
        });
    }
    let ok = unsafe {
        sift_rs_f2b_test_storage(
            &storage,
            fact,
            &options,
            pairs,
            active_snap(),
            arg_u64(fcinfo, 2, 7) != 0,
            &mut out,
            &mut err_msg,
        )
    };
    unsafe {
        crate::f2a_cube_ffi::api_io::sift_spm_free(pairs);
        let _ = pg_q_p(25, 12, base);
        if fact != base {
            sift_pg_w4_table_close_nolock(fact);
        }
        sift_pg_w4_index_close_nolock(filter);
        sift_pg_w4_index_close_nolock(dest);
        sift_pg_w4_rel_close_nolock(base);
    }
    if !ok {
        let msg = if err_msg.is_null() {
            c"scope storage test failed".as_ptr()
        } else {
            err_msg
        };
        unsafe { raise_err(ERRCODE_INTERNAL_ERROR, msg) };
    }
    unsafe { datum_op(fcinfo, 2, out.data.cast(), ptr::null(), 0, 0) }
}

pub(super) unsafe fn test_scope_keys(fcinfo: *mut c_void) -> usize {
    let rel = unsafe { test_open_scoped_rel(fcinfo) };
    let mut sa = F2ScopeArgs::default();
    sa.p[0] = fcinfo;
    unsafe { pg_rs_call(rel, |eb| pg_t(2, &mut sa, eb)) };
    let rsi = sa.p[1];
    let ord = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
    let sc = unsafe { super::super::scope_open_rt::sift_f2_scope_open(rel, ord, active_snap(), 0) };
    let month = if unsafe { arg_u64(fcinfo, 1, 2) != 0 } {
        SIFT_SCOPE_NO_MONTH
    } else {
        unsafe { arg_i64(fcinfo, 3, 2) as i32 }
    };
    let mut q: SiftScopeQueryNeedsC = unsafe { core::mem::zeroed() };
    q.month = month;
    if sc.is_null() {
        unsafe { err_no_summary(rel, ord) };
    }
    let sc_ref = unsafe { &*sc };
    for i in 0..sc_ref.meta.hdr.nkeys {
        let mut rbuf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
        let root = unsafe { scope_root_at(&sc_ref.meta, i, &mut rbuf) };
        let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let mut dst: crate::f2a_cube_ffi::abi::SiftScopeDeltaStatsC =
            unsafe { core::mem::zeroed() };
        if !unsafe {
            crate::f2a_cube_ffi::api_build::sift_scope_cube_live(
                &sc_ref.meta,
                root,
                &q,
                (&raw const sc_ref.entity).cast(),
                &mut cube,
                &mut dst,
            )
        } {
            continue;
        }
        let nmeas = cube.shape.nmeas as usize;
        let mut sums = [0usize; 128];
        for m in 0..nmeas.min(128) {
            let is_f = ((cube.shape.float_meas.w[m >> 6] >> (m & 63)) & 1) != 0;
            let val = unsafe {
                let lf = &*cube.leaf.add(m);
                if is_f {
                    lf.sum_f
                } else {
                    (lf.sum.lo as i64) as f64
                }
            };
            sums[m] = unsafe { datum_op(fcinfo, 9, ptr::null(), ptr::null(), val.to_bits(), 0) };
        }
        let arr = unsafe {
            datum_op(
                fcinfo,
                4,
                sums.as_ptr().cast(),
                ptr::null(),
                0,
                nmeas as i64,
            )
        };
        let v = [
            unsafe { (*root).scope_key } as usize,
            cube.row_count as usize,
            if cube.has_time {
                cube.time_min as usize
            } else {
                0
            },
            if cube.has_time {
                cube.time_max as usize
            } else {
                0
            },
            arr,
        ];
        let n = [false, false, !cube.has_time, !cube.has_time, false];
        let mut pa = F2ScopeArgs::default();
        pa.u[0] = 1;
        pa.p[0] = rsi;
        pa.p[1] = v.as_ptr().cast_mut().cast();
        pa.p[2] = n.as_ptr().cast_mut().cast();
        unsafe {
            pg_rs_call(rel, |eb| pg_t(2, &mut pa, eb));
            sift_scube_free(&mut cube);
        }
    }
    unsafe {
        super::super::scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel);
    }
    0
}

pub(super) unsafe fn test_scope_latest(fcinfo: *mut c_void) -> usize {
    let rel = unsafe { test_open_scoped_rel(fcinfo) };
    let ord = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
    let sc = unsafe { super::super::scope_open_rt::sift_f2_scope_open(rel, ord, active_snap(), 0) };
    if sc.is_null() {
        unsafe { err_no_summary(rel, ord) };
    }
    let key = unsafe { arg_i64(fcinfo, 4, 2) };
    let n = unsafe { arg_i64(fcinfo, 3, 3) as u32 };
    let sc_ref = unsafe { &*sc };
    let mut rbuf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let root = unsafe { sift_scope_l2_find(&sc_ref.meta, key, &mut rbuf) };
    let alloc_buf = |count: usize| -> *mut c_void {
        let mut out_p: *mut c_void = ptr::null_mut();
        unsafe {
            pg_rs_call(rel, |eb| {
                out_p = crate::c_host::sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    count,
                    0,
                    false,
                    eb,
                );
                if out_p.is_null() {
                    SiftStatus::ErrOom
                } else {
                    SiftStatus::Ok
                }
            });
        }
        out_p
    };
    let out_ptr = alloc_buf((n.max(1) as usize) * core::mem::size_of::<SiftScopeNewestC>())
        .cast::<SiftScopeNewestC>();
    let mut ring = 0u32;
    let got = if root.is_null() || !unsafe { super::super::scope_open_rt::sift_f2_scope_rings(sc) }
    {
        0
    } else {
        unsafe {
            crate::f2a_cube_ffi::route_api::sift_scope_latest(
                &sc_ref.meta,
                root,
                n,
                false,
                (&raw const sc_ref.entity).cast(),
                out_ptr,
                &mut ring,
            )
        }
    };
    let times_ptr =
        alloc_buf((got.max(1) as usize) * core::mem::size_of::<usize>()).cast::<usize>();
    unsafe {
        for i in 0..got as usize {
            *times_ptr.add(i) = (*out_ptr.add(i)).time as usize;
        }
        let arr = datum_op(
            fcinfo,
            5,
            times_ptr.cast(),
            ptr::null(),
            u64::from(INT8OID),
            i64::from(got),
        );
        super::super::scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel);
        arr
    }
}

pub(super) unsafe fn test_scope_info(fcinfo: *mut c_void) -> usize {
    let rel = unsafe { test_open_scoped_rel(fcinfo) };
    let ord = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
    let sc = unsafe { super::super::scope_open_rt::sift_f2_scope_open(rel, ord, active_snap(), 0) };
    if sc.is_null() {
        unsafe { err_no_summary(rel, ord) };
    }
    let mut buf: StringInfoDataC = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(rel, |eb| sift_pg_stringinfo_init((&raw mut buf).cast(), eb));
        sift_rs_f2b_test_info_fmt(sc, &mut buf);
        let t = datum_op(
            fcinfo,
            3,
            buf.data.cast(),
            ptr::null(),
            0,
            i64::from(buf.len),
        );
        super::super::scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel);
        t
    }
}

pub(super) unsafe fn test_scope_map_keys(fcinfo: *mut c_void) -> usize {
    let rel = unsafe { test_open_scoped_rel(fcinfo) };
    let ord = unsafe { arg_i64(fcinfo, 3, 1) as i32 };
    let sc = unsafe { super::super::scope_open_rt::sift_f2_scope_open(rel, ord, active_snap(), 0) };
    if sc.is_null() {
        unsafe {
            sift_pg_w4_index_close_nolock(rel);
            err_no_summary(rel, ord);
        }
    }
    let sc_ref = unsafe { &*sc };
    let mm = unsafe {
        &*(&raw const sc_ref.meta.map_meas).cast::<super::super::cfg_structs::CScopeMapMeasures>()
    };
    let n = mm.n as usize;
    let mut keys = [0usize; 128];
    for i in 0..n.min(128) {
        keys[i] = unsafe {
            datum_op(
                fcinfo,
                1,
                mm.entry[i].key.as_ptr().cast(),
                ptr::null(),
                0,
                0,
            )
        };
    }
    unsafe {
        super::super::scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel);
        datum_op(
            fcinfo,
            5,
            keys.as_ptr().cast(),
            ptr::null(),
            u64::from(TEXTOID),
            n as i64,
        )
    }
}
