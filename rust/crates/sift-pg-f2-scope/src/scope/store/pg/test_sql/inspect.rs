//! Rust implementations of all 28 `SIFT_TESTING` SQL inspection/telemetry
//! functions and `sift_f2_scope_note` (replacing 500+ LOC of `f2_scope_pg_test.c`).

#![cfg(feature = "testing")]

use crate::scope::store::scope_open_rt;
use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostCallInfo, HostRel, SiftStatus};

use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeL2RootC, SiftScopeMemberKeyC, SiftScopeMetaC, SiftScopeNewestC,
    SiftScopeQueryNeedsC, StringInfoDataC,
};
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::cube::route_api::object::{
    sift_scope_key_cube, sift_scope_l2_find, sift_scope_meta_close,
};
use sift_pg_base::pg::frame::pg_rs_call;

use crate::scope::store::abi::CScopeOptions;
use crate::scope::store::abi::CScopeStorageFull;
use crate::scope::store::pg::TestArgs;
use crate::scope::store::pg::pg_t;
use crate::scope::store::pg::phase_stats::sift_pg_mcxt_allocated;
use crate::scope::store::pg::phase_stats::sift_pg_mcxt_create;
use crate::scope::store::pg::phase_stats::sift_pg_mcxt_switch;
use crate::scope::store::pg::phase_stats::sift_pg_rel_oid;
use crate::scope::store::pg::phase_stats::sift_pg_stringinfo_init;
use crate::scope::store::pg::phase_stats::sift_pg_w4_index_close_nolock;
use crate::scope::store::pg::phase_stats::sift_pg_w4_rel_close_nolock;
use crate::scope::store::pg::phase_stats::sift_pg_w4_table_close_nolock;
use crate::scope::store::pg::phase_stats::sift_pg_w6b_index_close_share;
use crate::scope::store::rt::scope_root_at;
use crate::scope::store::test_rt::sift_rs_f2b_test_info_fmt;
use crate::scope::store::test_rt::sift_rs_f2b_test_storage;

use crate::scope::store::pg::test_sql::*;

unsafe fn emit_cube_row<const N: usize>(
    rel: *mut HostRel,
    rsi: *mut c_void,
    values: &[usize; N],
    nulls: &[bool; N],
) {
    let mut row = TestArgs::new(
        (rsi, values.as_ptr().cast_mut(), nulls.as_ptr().cast_mut()),
        &[1],
        &[],
    );
    unsafe { pg_rs_call(rel, |eb| pg_t(2, &mut row, eb)) };
}

pub(crate) unsafe fn test_scope_totals(fcinfo: *mut HostCallInfo) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut ba = TestArgs::new((fcinfo,), &[8], &[]);
        pg_rs_call(ptr::null_mut(), |eb| pg_t(2, &mut ba, eb));
        let base = ba.p[1];
        let soid = rel_must_exist(arg_u64(fcinfo, 5, 1) as u32);
        let mut summary = ptr::null_mut();

        pg_rs_call(base.cast(), |eb| {
            crate::scope::store::pg::part_manifest::sift_pg_w6b_index_open_share(
                soid,
                &mut summary,
                eb,
            )
        });
        let mut sa = TestArgs::new((fcinfo,), &[], &[]);
        pg_rs_call(base.cast(), |eb| pg_t(2, &mut sa, eb));
        let rsi = sa.p[1];
        let mut ia = TestArgs::new(
            (c"sift_scope".as_ptr().cast_mut(),),
            &[10, u64::from(sift_pg_rel_oid(summary))],
            &[],
        );
        pg_rs_call(base.cast(), |eb| pg_t(2, &mut ia, eb));

        pg_rs_call(base.cast(), |eb| {
            crate::scope::store::pg::phase_stats::sift_pg_horizon_vac_begin(base.cast(), eb)
        });
        let stg = CScopeStorageFull {
            base,
            summaries: summary.cast(),
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        };
        let mut meta: SiftScopeMetaC = core::mem::zeroed();
        if !crate::scope::store::storage_api::sift_scope_storage_open(
            (&raw const stg).cast(),
            0,
            (&raw mut meta).cast(),
            0,
        ) {
            raise_err(ERRCODE_NO_DATA_FOUND, c"missing published scope".as_ptr());
        }
        for i in 0..meta.hdr.nkeys {
            let mut buf = SiftScopeL2RootC::default();
            let root = scope_root_at(&meta, i, &mut buf);
            let mut cube = SiftScopeCubeAccC::default();
            if !sift_scope_key_cube(&meta, root, SIFT_SCOPE_NO_MONTH, &mut cube)
                || cube.shape.nmeas != 1
                || cube.shape.float_meas.w[0] != 0
                || cube.shape.float_meas.w[1] != 0
            {
                raise_err(
                    ERRCODE_DATATYPE_MISMATCH,
                    c"expected a stored cube with one integer measure".as_ptr(),
                );
            }
            let v = [
                (*root).scope_key as usize,
                cube.row_count as usize,
                (*cube.leaf).sum.lo as usize,
            ];
            let n = [false; 3];

            emit_cube_row(base.cast(), rsi, &v, &n);
            sift_scube_free(&mut cube);
        }

        sift_scope_meta_close(&mut meta);
        let _ = crate::scope::store::pg::reads::sift_f2s_pg_horizon_vacuum_read_end(base);
        sift_pg_w4_index_close_nolock(summary);
        sift_pg_w4_index_close_nolock(base.cast());

        0
    }
}

pub(crate) unsafe fn test_stale_chunk_move(fcinfo: *mut HostCallInfo) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let oid = rel_must_exist(arg_u64(fcinfo, 5, 0) as u32);
        let mut index = ptr::null_mut();

        pg_rs_call(ptr::null_mut(), |eb| {
            crate::scope::store::pg::part_manifest::sift_pg_w6b_index_open_share(
                oid, &mut index, eb,
            )
        });
        let mut plan = ptr::null();

        pg_rs_call(index, |eb| {
            crate::scope::store::pg::part_manifest::sift_pg_plan_cache_get(index, &mut plan, eb)
        });
        let sref = crate::scope::store::pack_open::sift_f2_scope_ref(plan, 0);
        if sref.is_null() {
            pg_rs_call(index, |eb| {
                crate::scope::store::pg::phase_stats::sift_pg_invariant_fail(
                    c"the stale chunk move test needs a published scope".as_ptr(),
                    eb,
                )
            });
        }
        let cur_cx = crate::scope::store::pg::reads::sift_f2s_pg_current_memory_context();
        let mut cx = ptr::null_mut();

        pg_rs_call(index, |eb| {
            sift_pg_mcxt_create(
                cur_cx,
                c"sift test chunk moves".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        });
        let old = sift_pg_mcxt_switch(cx);
        let bytes = sift_pg_mcxt_allocated(cx);
        let mut moved = false;
        for _ in 0..16 {
            moved |= crate::scope::store::storage_api::sift_f2_scope_move_chunk(
                index,
                0,
                u32::MAX,
                0,
                crate::scope::store::INVALID_BLOCK_NUMBER,
                0,
                ptr::null(),
                0,
                ptr::null(),
                0,
            );
        }
        let released = sift_pg_mcxt_allocated(cx) == bytes;
        {
            let _ = sift_pg_mcxt_switch(old);

            pg_rs_call(index, |eb| {
                crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(cx, eb)
            });
            sift_pg_w6b_index_close_share(index);
        }
        usize::from(!moved && released)
    }
}

pub(crate) unsafe fn test_scope_storage(fcinfo: *mut HostCallInfo) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let base_oid = rel_must_exist(arg_u64(fcinfo, 5, 0) as u32);
        let mut boa_p0 = core::ptr::null_mut();

        pg_rs_call(ptr::null_mut(), |eb| {
            crate::scope::store::pg::storage::sift_f2s_pg_relation_open(
                u64::from(base_oid),
                &raw mut boa_p0,
                eb,
            )
        });
        let base = boa_p0;
        let fact = if crate::scope::store::pg::phase_stats::sift_pg_rel_is_index(base.cast()) {
            let mut ha = TestArgs::new((), &[4, u64::from(base_oid)], &[]);
            pg_rs_call(base.cast(), |eb| pg_t(2, &mut ha, eb));
            let mut fo = TestArgs::new((), &[5, ha.u[2]], &[]);
            pg_rs_call(base.cast(), |eb| pg_t(2, &mut fo, eb));
            fo.p[0]
        } else {
            base
        };
        let mut dest = ptr::null_mut();
        let mut filter = ptr::null_mut();
        let doid = rel_must_exist(arg_u64(fcinfo, 5, 1) as u32);
        let foid = rel_must_exist(arg_u64(fcinfo, 5, 2) as u32);

        pg_rs_call(base.cast(), |eb| {
            crate::scope::store::pg::part_manifest::sift_pg_w6b_index_open_share(
                doid, &mut dest, eb,
            )
        });
        pg_rs_call(base.cast(), |eb| {
            crate::scope::store::pg::part_manifest::sift_pg_w6b_index_open_share(
                foid,
                &mut filter,
                eb,
            )
        });

        let mut pa_p1 = core::ptr::null_mut();

        pg_rs_call(base.cast(), |eb| {
            crate::scope::store::pg::storage::sift_f2s_pg_relation_get_index_predicate(
                filter.cast(),
                &raw mut pa_p1,
                eb,
            )
        });
        let options = CScopeOptions {
            member: 1,
            time: 2,
            _pad0: 0,
            dims: arg_cstr(fcinfo, 3),
            measures: arg_cstr(fcinfo, 4),
            topk: arg_i64(fcinfo, 3, 5) as i32,
            _pad1: 0,
            ring_cols: arg_cstr(fcinfo, 6),
            predicate: pa_p1,
            spec: ptr::null_mut(),
        };
        let storage = CScopeStorageFull {
            base,
            summaries: dest.cast(),
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        };
        let mut pair = SiftScopeMemberKeyC { member: 1, key: 1 };
        let pairs = crate::f2::cube::pairmap::sift_spm_build(&mut pair, 1, false);
        let mut out: StringInfoDataC = core::mem::zeroed();
        let mut err_msg = ptr::null();

        pg_rs_call(base.cast(), |eb| {
            sift_pg_stringinfo_init((&raw mut out).cast(), eb)
        });
        pg_rs_call(base.cast(), |eb| {
            crate::scope::store::pg::phase_stats::sift_pg_horizon_vac_begin(base.cast(), eb)
        });

        let ok = sift_rs_f2b_test_storage(
            &storage,
            fact,
            &options,
            pairs,
            active_snap(),
            arg_u64(fcinfo, 2, 7) != 0,
            &mut out,
            &mut err_msg,
        );

        crate::f2::cube::api_io::sift_spm_free(pairs);
        let _ = crate::scope::store::pg::reads::sift_f2s_pg_horizon_vacuum_read_end(base);
        if fact != base {
            sift_pg_w4_table_close_nolock(fact.cast());
        }
        sift_pg_w4_index_close_nolock(filter);
        sift_pg_w4_index_close_nolock(dest);
        sift_pg_w4_rel_close_nolock(base.cast());

        if !ok {
            let msg = if err_msg.is_null() {
                c"scope storage test failed".as_ptr()
            } else {
                err_msg
            };
            raise_err(TEST_INTERNAL_ERROR, msg);
        }
        datum_op(fcinfo, 2, out.data.cast(), ptr::null(), 0, 0)
    }
}

pub(crate) unsafe fn test_scope_keys(fcinfo: *mut HostCallInfo) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rel = test_open_scoped_rel(fcinfo);
        let mut sa = TestArgs::new((fcinfo,), &[], &[]);
        pg_rs_call(rel.cast(), |eb| pg_t(2, &mut sa, eb));
        let rsi = sa.p[1];
        let ord = arg_i64(fcinfo, 3, 1) as i32;
        let sc = scope_open_rt::sift_f2_scope_open(rel.cast(), ord, active_snap(), 0);
        let month = if arg_u64(fcinfo, 1, 2) != 0 {
            SIFT_SCOPE_NO_MONTH
        } else {
            arg_i64(fcinfo, 3, 2) as i32
        };
        let mut q: SiftScopeQueryNeedsC = core::mem::zeroed();
        q.month = month;
        if sc.is_null() {
            err_no_summary(rel.cast(), ord);
        }
        let sc_ref = &*sc;
        for i in 0..sc_ref.meta.hdr.nkeys {
            let mut rbuf = SiftScopeL2RootC::default();
            let root = scope_root_at(&sc_ref.meta, i, &mut rbuf);
            let mut cube = SiftScopeCubeAccC::default();
            let mut dst: crate::f2::cube::abi::SiftScopeDeltaStatsC = core::mem::zeroed();
            if !crate::f2::cube::api_build::sift_scope_cube_live(
                &sc_ref.meta,
                root,
                &q,
                (&raw const sc_ref.entity).cast(),
                &mut cube,
                &mut dst,
            ) {
                continue;
            }
            let nmeas = cube.shape.nmeas as usize;
            let mut sums = [0usize; 128];
            for m in 0..nmeas.min(128) {
                let is_f = ((cube.shape.float_meas.w[m >> 6] >> (m & 63)) & 1) != 0;
                let val = {
                    let lf = &*cube.leaf.add(m);
                    if is_f {
                        lf.sum_f
                    } else {
                        (lf.sum.lo as i64) as f64
                    }
                };
                sums[m] = datum_op(fcinfo, 9, ptr::null(), ptr::null(), val.to_bits(), 0);
            }
            let arr = datum_op(
                fcinfo,
                4,
                sums.as_ptr().cast(),
                ptr::null(),
                0,
                nmeas as i64,
            );
            let v = [
                (*root).scope_key as usize,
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

            emit_cube_row(rel.cast(), rsi, &v, &n);
            sift_scube_free(&mut cube);
        }

        scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel.cast());

        0
    }
}

pub(crate) unsafe fn test_scope_latest(fcinfo: *mut HostCallInfo) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rel = test_open_scoped_rel(fcinfo);
        let ord = arg_i64(fcinfo, 3, 1) as i32;
        let sc = scope_open_rt::sift_f2_scope_open(rel.cast(), ord, active_snap(), 0);
        if sc.is_null() {
            err_no_summary(rel.cast(), ord);
        }
        let key = arg_i64(fcinfo, 4, 2);
        let n = arg_i64(fcinfo, 3, 3) as u32;
        let sc_ref = &*sc;
        let mut rbuf = SiftScopeL2RootC::default();
        let root = sift_scope_l2_find(&sc_ref.meta, key, &mut rbuf);
        let alloc_buf = |count: usize| -> *mut c_void {
            let mut out_p: *mut c_void = ptr::null_mut();

            pg_rs_call(rel.cast(), |eb| {
                out_p = crate::f2::scope::store::common::host_alloc_cur(count, false, eb);
                if out_p.is_null() {
                    SiftStatus::ErrOom
                } else {
                    SiftStatus::Ok
                }
            });

            out_p
        };
        let out_ptr = alloc_buf((n.max(1) as usize) * core::mem::size_of::<SiftScopeNewestC>())
            .cast::<SiftScopeNewestC>();
        let mut ring = 0u32;
        let got = if root.is_null() || !scope_open_rt::sift_f2_scope_rings(sc) {
            0
        } else {
            crate::f2::cube::route_api::sift_scope_latest(
                &sc_ref.meta,
                root,
                n,
                false,
                (&raw const sc_ref.entity).cast(),
                out_ptr,
                &mut ring,
            )
        };
        let times_ptr =
            alloc_buf((got.max(1) as usize) * core::mem::size_of::<usize>()).cast::<usize>();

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
        scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel.cast());
        arr
    }
}

pub(crate) unsafe fn test_scope_info(fcinfo: *mut HostCallInfo) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rel = test_open_scoped_rel(fcinfo);
        let ord = arg_i64(fcinfo, 3, 1) as i32;
        let sc = scope_open_rt::sift_f2_scope_open(rel.cast(), ord, active_snap(), 0);
        if sc.is_null() {
            err_no_summary(rel.cast(), ord);
        }
        let mut buf: StringInfoDataC = core::mem::zeroed();

        pg_rs_call(rel.cast(), |eb| {
            sift_pg_stringinfo_init((&raw mut buf).cast(), eb)
        });
        sift_rs_f2b_test_info_fmt(sc, &mut buf);
        let t = datum_op(
            fcinfo,
            3,
            buf.data.cast(),
            ptr::null(),
            0,
            i64::from(buf.len),
        );
        scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel.cast());
        t
    }
}

pub(crate) unsafe fn test_scope_map_keys(fcinfo: *mut HostCallInfo) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rel = test_open_scoped_rel(fcinfo);
        let ord = arg_i64(fcinfo, 3, 1) as i32;
        let sc = scope_open_rt::sift_f2_scope_open(rel.cast(), ord, active_snap(), 0);
        if sc.is_null() {
            sift_pg_w4_index_close_nolock(rel.cast());
            err_no_summary(rel.cast(), ord);
        }
        let sc_ref = &*sc;
        let mm = &*(&raw const sc_ref.meta.map_meas)
            .cast::<crate::scope::store::cfg::structs::CScopeMapMeasures>();
        let n = mm.n as usize;
        let mut keys = [0usize; 128];
        for i in 0..n.min(128) {
            keys[i] = datum_op(
                fcinfo,
                1,
                mm.entry[i].key.as_ptr().cast(),
                ptr::null(),
                0,
                0,
            );
        }

        scope_open_rt::sift_f2_scope_close(sc);
        sift_pg_w4_index_close_nolock(rel.cast());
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
