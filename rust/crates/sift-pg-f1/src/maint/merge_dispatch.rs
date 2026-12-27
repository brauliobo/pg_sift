//! Rust orchestration for Format 1 merge PG hooks (`sift_cpg_mrg_op`,
//! `sift_cpg_mrg_exec_op`, `sift_cpg_mrg_rel_info`, `view_open`, `sift_cpg_mrg_*`)
//! and direct C-ABI maint/merge exports moved out of `f1_pg_maint.c` and
//! `f1_pg_maint_fold.c`.

use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::col::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_rel_oid,
};
use crate::keycols::report::{sift_rs_col_auto_keys_merge, sift_rs_col_auto_keys_report};
use crate::keycols::{sift_rs_col_auto_redecide, sift_rs_col_redecide_busy};

use crate::leaf::segment_callbacks::{
    sift_r3_dir_copy, sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::maint::maintenance_hooks::maint_use_partitions_rs;
use crate::order::streams::sift_rs_colk_recorded;
use crate::seg::seg_core_exports::sift_rs_col_dir_read;

use super::merge_hooks::*;

pub(crate) unsafe extern "C" fn sift_cpg_mrg_op(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &mut *c };
    match op {
        1 => {
            let index = cr.p[0];
            let p = if cr.i[0] > 0 { cr.i[0] } else { 1 };
            let q = unsafe { pg::maintenance_settings(index, p, 1) };
            let bud = q.0;
            let env = unsafe { pg::worker_env() };
            let (mut cut0, mut nscope) = (0i64, 0i64);
            if q.8 {
                let (_, rc) =
                    unsafe { pg::raw::private_relation(index, false, core::ptr::null_mut(), eb) };
                nscope = rc.8;
                if q.9 {
                    cut0 = i64::from(unsafe { *rc.5.cast::<c_int>() });
                }
            }
            cr.u[0] = q.1;
            cr.u[1] = bud;
            cr.u[2] = q.2;
            cr.u[3] = q.3;
            cr.u[4] = u64::from(unsafe { sift_cpg_rel_oid(index.cast()) });
            cr.u[5] = q.7 as u64;
            cr.i[0] = cut0;
            cr.i[1] = nscope;
            cr.i[2] = q.4;
            cr.i[3] = q.5;
            cr.i[4] = q.6;
            cr.b[0] = q.8;
            cr.b[1] = q.9;
            cr.b[2] = env.6;
            SiftStatus::Ok
        }
        2 => {
            let (mut snap, mut segs, mut nsegs) = (ptr::null_mut(), ptr::null_mut(), 0);
            if cr.b[0] {
                let st = unsafe {
                    sift_rs_col_dir_read(cr.p[0].cast(), 0, false, ptr::null(), &mut snap, eb)
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
            } else {
                let (mut ver, mut meta) = (0u64, ptr::null_mut());
                crate::try_status!(unsafe {
                    sift_cpg_dir_read(
                        cr.p[0].cast(),
                        &mut snap,
                        &mut segs,
                        &mut nsegs,
                        &mut ver,
                        &mut meta,
                        eb,
                    )
                });
            }
            cr.p[0] = snap;
            cr.p[1] = segs.cast();
            cr.p[2] = snap;
            cr.i[0] = i64::from(nsegs);
            SiftStatus::Ok
        }
        3 => {
            if cr.b[0] {
                unsafe {
                    (*cr.p[0].cast::<crate::store::store_ops::CSiftDirSnapshot>()).nsegs =
                        cr.i[0] as c_int
                };
            } else {
                unsafe { sift_cpg_dir_free(cr.p[0]) };
            }
            SiftStatus::Ok
        }
        4 => {
            let mut v = ptr::null_mut();
            crate::try_status!(unsafe {
                view_open_rs(cr.p[0].cast(), cr.p[1], cr.p[2].cast(), &mut v, eb)
            });
            cr.p[0] = v.cast();
            cr.u[0] = unsafe { pg::cseg_dir_units(cr.p[1]) };
            SiftStatus::Ok
        }
        5 => {
            let pc = crate::pg_value!(unsafe { pg::raw::scans_paid(cr.p[0], cr.p[1], eb) });
            let uc = unsafe { pg::cseg_dir_units(cr.p[1]) };
            let (mut shared_listed, mut shared) = (0u64, 0u64);
            let mut nsegs = 0;
            let segs = unsafe { sift_r3_dir_segs(cr.p[1], &mut nsegs) };
            crate::try_status!(unsafe {
                crate::store::store::sift_rs_f1_dir_shared_sbs(
                    segs.cast(),
                    nsegs,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut shared_listed,
                    &mut shared,
                    eb,
                )
            });
            cr.u[0] = pc;
            cr.u[1] = uc;
            cr.u[2] = shared;
            cr.u[3] = shared_listed;
            SiftStatus::Ok
        }
        6 => unsafe { sift_r3_mem_assert_within(cr.p[0].cast(), eb) },
        7 => {
            let (st, cxc) = unsafe { pg::raw::maint_segment_cx(eb) };
            if st == SiftStatus::Ok {
                cr.p[0] = cxc;
            }
            st
        }
        8 => {
            let pc = crate::pg_value!(unsafe { pg::raw::dir_parts_read(cr.p[0], cr.p[1], eb) });
            let (st, polc) = unsafe { pg::raw::merge_policy(cr.p[0], eb) };
            if st == SiftStatus::Ok {
                cr.i[0] = pc.0 as i64;
                cr.p[0] = pc.1;
                cr.p[1] = pc.2;
                cr.p[2] = polc as usize as *mut c_void;
            }
            st
        }
        9 | 10 => {
            let (st, pc) = if op == 9 {
                unsafe { pg::raw::merge_pick(cr.p[0], cr.p[1], cr.b[0], cr.p[2], eb) }
            } else {
                unsafe { pg::raw::merge_pick_dead(cr.p[0], cr.p[1], cr.p[2], eb) }
            };
            if st == SiftStatus::Ok {
                cr.i[0] = pc as i64;
            }
            st
        }
        11 => {
            let mut ov = ptr::null_mut();
            let st = unsafe { sift_r3_dir_copy(cr.p[0], &mut ov, eb) };
            if st == SiftStatus::Ok {
                let mut nsegs = 0;
                let segs = unsafe { sift_r3_dir_segs(ov, &mut nsegs) };
                cr.p[0] = ov;
                cr.p[1] = segs.cast();
                cr.p[2] = unsafe {
                    (&raw mut (*ov.cast::<crate::store::store_ops::CSiftDirSnapshot>()).nsegs)
                        .cast()
                };
            }
            st
        }
        12 => unsafe {
            pg::raw::maint_inputs(
                cr.p[0],
                cr.p[1],
                cr.i[0],
                cr.p[2],
                cr.i[1],
                cr.i[2],
                cr.i[3] as u64,
                cr.i[4],
                cr.i[5],
                cr.p[3],
                eb,
            )
            .0
        },
        13 => {
            if cr.b[0] {
                cr.i[0] = unsafe { sift_cpg_now_ts() };
                SiftStatus::Ok
            } else {
                let cur = unsafe { sift_cpg_mcxt_current() };
                let mut step = ptr::null_mut();
                let st = unsafe {
                    sift_cpg_mcxt_create(cur, c"sift col maint step".as_ptr(), true, &mut step, eb)
                };
                if st == SiftStatus::Ok {
                    let old = unsafe { sift_cpg_mcxt_switch(step) };
                    cr.p[0] = step.cast();
                    cr.p[1] = old.cast();
                }
                st
            }
        }
        14 => {
            if cr.b[0] {
                unsafe { sift_rs_col_redecide_busy(cr.p[0].cast(), &mut cr.b[0], eb) }
            } else {
                unsafe { sift_rs_col_auto_redecide(cr.p[0].cast(), eb) }
            }
        }
        15 => {
            if cr.b[0] {
                unsafe { sift_rs_col_auto_keys_report(cr.p[0].cast(), eb) }
            } else {
                unsafe {
                    sift_rs_col_auto_keys_merge(
                        cr.p[0].cast(),
                        cr.p[1].cast(),
                        cr.i[0] as c_int,
                        &mut cr.b[0],
                        eb,
                    )
                }
            }
        }
        17 => {
            let mut rec = false;
            crate::try_status!(unsafe {
                sift_rs_colk_recorded(
                    cr.p[0].cast(),
                    cr.p[1].cast(),
                    cr.i[0] as c_int,
                    &mut rec,
                    eb,
                )
            });
            cr.b[1] = rec;
            if rec {
                let mc = crate::pg_value!(unsafe {
                    pg::raw::colp_merge(cr.p[0], cr.p[1], cr.i[0], cr.i[1], cr.i[2], cr.b[0], eb)
                });
                cr.b[0] = mc != 0;
            } else {
                cr.b[0] = false;
            }
            SiftStatus::Ok
        }
        18 => {
            let cur = unsafe { sift_cpg_mcxt_current() };
            let sc =
                crate::pg_value!(unsafe { pg::raw::scope_stale_begin(cr.p[0], cur.cast(), eb) });
            let st_p = sc as usize as *mut c_void;
            if st_p.is_null() {
                cr.b[0] = false;
                return SiftStatus::Ok;
            }
            let (st, fc) = unsafe { pg::raw::scope_floor_stale(st_p, eb) };

            let mut eb2 = SiftErrBuf::zeroed();
            let _ = unsafe { pg::raw::scope_stale_end(st_p, &mut eb2).0 };
            if st == SiftStatus::Ok {
                cr.b[0] = fc != 0;
            }
            st
        }
        20 => {
            let index = cr.p[0];
            let s = cr.i[0] as usize;
            let rc = crate::pg_value!(unsafe {
                pg::raw::private_relation(index, false, core::ptr::null_mut(), eb)
            });
            cr.i[0] = i64::from(unsafe { *rc.6.cast::<c_int>().add(s) });
            if !cr.b[0] {
                let all = cr.p[1];
                let mut ansegs = 0;
                let asegs = unsafe { sift_r3_dir_segs(all, &mut ansegs) };
                let ac = crate::pg_value!(unsafe { pg::raw::dir_alloc(i64::from(ansegs), eb) });
                let f = ac;
                let mut fnsegs = 0;
                let fsegs = unsafe { sift_r3_dir_segs(f, &mut fnsegs) };
                let mut n = 0usize;
                for &e in unsafe { sift_pg_base::guard::opt_slice(asegs, ansegs.max(0) as usize) } {
                    if (e.flags & SIFT_SEG_SCOPE) != 0 && ((e.flags >> 8) & 3) as usize == s {
                        unsafe { *fsegs.add(n) = e };
                        n += 1;
                    }
                }
                unsafe {
                    (*f.cast::<crate::store::store_ops::CSiftDirSnapshot>()).nsegs = n as c_int
                };
                crate::try_status!(unsafe { maint_use_partitions_rs(f, eb) });
                cr.p[0] = f;
                cr.p[1] = fsegs.cast();
                cr.p[2] = unsafe {
                    (&raw mut (*f.cast::<crate::store::store_ops::CSiftDirSnapshot>()).nsegs).cast()
                };
            }
            SiftStatus::Ok
        }
        22 => {
            if cr.b[0] {
                let mut cp = ptr::null_mut();
                let st = unsafe {
                    sift_cpg_palloc(ptr::null_mut(), cr.u[0] as usize, false, &mut cp, eb)
                };
                if st == SiftStatus::Ok {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            cr.p[0].cast::<u8>(),
                            cp.cast::<u8>(),
                            cr.u[0] as usize,
                        )
                    };
                    cr.p[0] = cp;
                }
                st
            } else {
                let cur = unsafe { sift_cpg_mcxt_current() };
                let mut cx = ptr::null_mut();
                crate::try_status!(unsafe {
                    sift_cpg_mcxt_create(cur, cr.p[0].cast(), true, &mut cx, eb)
                });
                cr.p[0] = cx.cast();
                if cr.i[0] == 1 {
                    let mut mt = ptr::null_mut();
                    crate::try_status!(unsafe {
                        sift_cpg_palloc(
                            ptr::null_mut(),
                            size_of::<crate::abi::bm::SiftMemTrackerC>(),
                            true,
                            &mut mt,
                            eb,
                        )
                    });
                    crate::try_status!(unsafe {
                        sift_r3_mem_init_sub(
                            mt.cast(),
                            c"col_rewrite".as_ptr(),
                            cx,
                            cr.u[0] as usize,
                            eb,
                        )
                    });
                    cr.p[1] = mt;
                }
                SiftStatus::Ok
            }
        }
        _ => SiftStatus::Ok,
    }
}
