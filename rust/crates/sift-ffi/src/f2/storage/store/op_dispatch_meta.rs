//! Store op 20, 21, and 22 dispatchers (preagg, synopsis, and scope metadata),
//! split from `op_dispatch.rs` to stay under the 1,000-line ceiling.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_host::SiftError;

use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPartDesc};
use crate::f2::storage::compact::exec_core::pg_try::pg_try;

use super::op_dispatch::{
    SEC_PREAGG, SIFT_PREAGG_PAGE_READ_WORK, SIFT_PREAGG_STORED_WORK_COST,
    SIFT_SMETA_OPEN_LAZY_TOPK, sift_f2_ops_leaf_holds,
};
use super::types::{CStorePgOp, store_op_c};

#[repr(C)]
struct CHostOpsKeyLeaf {
    _pad: [u8; 120],
    key_leaf: Option<unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int>,
}

pub(super) fn dispatch_op20(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        0 => super::op_spec::extract_spec_info_rs(a),
        2 => super::op_spec::dispatch_op20_sub2(a),
        4 => {
            a.n1 = super::op_dispatch::agg_class(a.u0 as u32);
            Ok(())
        }
        5 => {
            let p0 = a.p0;
            a.b0 = unsafe {
                pg_try(move || crate::r3_apv_ffi::group_ffi::sift_agg_spec_count_only(p0.cast()))?
            };
            Ok(())
        }
        6 => {
            // SAFETY: reads PG GUC global.
            a.b0 = unsafe { super::op_dispatch::sift_agg_exact_float };
            Ok(())
        }
        7 => {
            // SAFETY: reads granule rows limit.
            a.u0 = u64::from(unsafe { super::op_dispatch::sift_pg_map_granule_rows() });
            Ok(())
        }
        _ => store_op_c(20, a),
    }
}

pub(super) fn dispatch_op21(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        10 => super::op_spec::dispatch_op21_sub10(a),
        0..=5 | 7..=9 | 12 | 13 => {
            let ap: *mut CStorePgOp = a;
            unsafe {
                pg_try(move || {
                    let a = &mut *ap;
                    match a.n0 {
                        0..=2 => {
                            let st = &*a.p1.cast::<CSiftF2Store>();
                            let d = &*a.p2.cast::<CSiftPartDesc>();
                            let (pgen, hblk, sh, nc) =
                                (d.part_gen, d.header_blk, st.schema_hash, st.ncols);
                            if a.n0 == 0 {
                                let (mut cubes, mut phys, mut cov) =
                                    (ptr::null(), ptr::null(), ptr::null());
                                a.b0 = crate::f2::storage::root::cache::views::sift_plan_preagg_get(
                                    a.p0.cast(),
                                    pgen,
                                    hblk,
                                    sh,
                                    nc,
                                    &mut a.n1,
                                    &mut cubes,
                                    &mut phys,
                                    &mut a.u0,
                                    &mut cov,
                                );
                                a.p3 = cubes.cast_mut();
                                a.p4 = phys.cast_mut().cast();
                                a.p5 = cov.cast_mut().cast();
                            } else if a.n0 == 1 {
                                crate::f2::storage::root::cache::views::sift_plan_preagg_put(
                                    a.p0.cast(),
                                    pgen,
                                    hblk,
                                    sh,
                                    a.n1,
                                    a.p3,
                                    a.p4.cast(),
                                    nc,
                                    a.u0,
                                    a.p5.cast(),
                                );
                            } else {
                                crate::f2::storage::root::cache::views::sift_plan_preagg_set_cov(
                                    a.p0.cast(),
                                    pgen,
                                    hblk,
                                    sh,
                                    a.n1,
                                    a.d0,
                                );
                            }
                        }
                        3 => {
                            a.p2 = crate::f2::preagg::api::engine_v2::sift_preagg_part_open(
                                a.p0, a.p1,
                            )
                            .cast();
                        }
                        4 => {
                            let sec = crate::f2::storage::part::base::read::sift_part_section(
                                a.p1, SEC_PREAGG,
                            );
                            a.b0 = !sec.is_null();
                            if !sec.is_null() && !a.p2.is_null() {
                                crate::f2::storage::part::base::api::sift_part_read_section_bytes(
                                    a.p0, a.p1, sec, a.u0, a.u1, a.p2,
                                );
                            }
                        }
                        5 => {
                            let mut known = false;
                            a.b0 = if a.p1.is_null() {
                                crate::f2::agg::stats::synopsis::sift_col_plan_synopsis_has_preagg_meta(
                                    a.p0,
                                    &mut known,
                                )
                            } else {
                                crate::f2::agg::stats::synopsis::sift_col_plan_synopsis_has_preagg(
                                    a.p0, a.p1, &mut known,
                                )
                            };
                            a.b1 = known;
                        }
                        7 => {
                            a.d0 = crate::f2::scope::store::am_rt::sift_scope_am_stored_share(
                                a.p0, a.p1,
                            );
                        }
                        8 => {
                            a.d0 =
                                crate::f2::agg::preagg::core::cost_memo::sift_agg_derived_preagg_share(
                                    a.p0, a.p1, a.p2,
                                );
                        }
                        9 => {
                            a.b0 =
                                crate::f2::scope::exec::two_scope::exec_plan::sift_agg_two_scope_eligible(
                                    a.p0.cast(),
                                );
                        }
                        12 => {
                            a.d0 = (a.d0 * SIFT_PREAGG_PAGE_READ_WORK + a.d1)
                                * SIFT_PREAGG_STORED_WORK_COST;
                        }
                        13 => {
                            a.b0 = sift_f2_ops_leaf_holds(a.u0 as u32, a.b0, a.n1, a.n2);
                        }
                        _ => {}
                    }
                })
            }
        }
        14 => {
            let mut lop = CStorePgOp {
                p0: a.p1,
                n0: 1,
                ..Default::default()
            };
            let mut kptr: *const c_char = ptr::null();
            lop.p1 = (&raw mut kptr).cast();
            store_op_c(12, &mut lop)?;
            let st_p = a.p0;
            let att = a.n1;
            let res = unsafe {
                pg_try(move || {
                    let st = &*st_p.cast::<CSiftF2Store>();
                    let ops = &*st.host.cast::<CHostOpsKeyLeaf>();
                    match ops.key_leaf {
                        Some(f) if !kptr.is_null() => {
                            let len = core::ffi::CStr::from_ptr(kptr).to_bytes().len() as c_int;
                            f(st_p, att, kptr, len)
                        }
                        _ => -1,
                    }
                })?
            };
            a.n2 = res;
            Ok(())
        }
        _ => store_op_c(21, a),
    }
}

pub(super) fn dispatch_op22(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        0 | 3 | 19 => store_op_c(22, a),
        9 => {
            let sn = a.p0;
            unsafe { pg_try(move || super::op_dispatch::UnregisterSnapshot(sn)) }
        }
        2 => {
            let n = a.n2.max(0) as usize;
            let codes =
                super::types::pg_alloc(ptr::null_mut(), n.max(1) * size_of::<i64>())?.cast::<i64>();
            let rel = a.p0;
            let ord = a.n1;
            let typid = a.u0 as u32;
            let keys = a.p1.cast::<usize>();
            let km = unsafe {
                pg_try(move || {
                    let km = if crate::agg_core::plan::col_scope_keys::sift_keymap_type(typid) {
                        crate::f2::scope::store::scope_open_rt::sift_f2_scope_keymap(rel, ord)
                    } else {
                        ptr::null_mut()
                    };
                    for i in 0..n {
                        *codes.add(i) =
                            crate::agg_core::plan::agg2_scope_keymap::sift_scope_key_code(
                                typid,
                                km.cast(),
                                *keys.add(i),
                            );
                    }
                    km
                })?
            };
            // SAFETY: `codes` was allocated for `n.max(1)` i64 values.
            let sl = unsafe { crate::guard::opt_slice_mut(codes, n) };
            sl.sort_unstable();
            let mut m = 0usize;
            for i in 0..sl.len() {
                if m == 0 || sl[i] != sl[m - 1] {
                    sl[m] = sl[i];
                    m += 1;
                }
            }
            a.u1 = m as u64;
            a.p2 = km;
            a.p3 = codes.cast();
            Ok(())
        }
        1 | 22 => {
            let oid = super::op_dispatch::rel_oid(if a.n0 == 1 { a.p0 } else { a.p1 })?;
            let ap: *mut CStorePgOp = a;
            unsafe {
                pg_try(move || {
                    let a = &mut *ap;
                    if a.n0 == 1 {
                        let mut ctx: crate::sys::crt::errctx_extlock::CErrCtx = zeroed();
                        crate::sys::crt::errctx_extlock::sift_errctx_push(&mut ctx, oid);
                        let storage = crate::f2::scope::store::scan_storage::CSiftScopeStorage {
                            base: a.p0,
                            summaries: a.p1,
                            summary_gen: 0,
                            rest: [0; 2],
                        };
                        a.b0 = crate::f2::scope::store::scope_open_rt::sift_f2_scope_layout_storage(
                            &storage,
                            a.n1,
                            a.p2.cast(),
                        );
                        crate::sys::crt::errctx_extlock::sift_errctx_pop(&mut ctx);
                    } else {
                        crate::sys::crt::errctx_extlock::sift_errctx_push(a.p0.cast(), oid);
                    }
                })
            }
        }
        _ => dispatch_op22_rest(a),
    }
}

fn dispatch_op22_rest(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let ap: *mut CStorePgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match a.n0 {
                4 => {
                    super::op_dispatch::sift_f2st_phase_visit(0);
                    let (lo, hi) = (a.u0 as u32, a.u1 as u32);
                    crate::f2::scope::store::io_api::sift_f2s_key_members(
                        a.p0,
                        a.p1,
                        ptr::null_mut(),
                        a.n1,
                        a.p2,
                        a.p3,
                        a.p4.cast(),
                        lo,
                        hi,
                        a.b0,
                        a.p5.cast(),
                    );
                }
                5 => {
                    let cx = a.u1 as *mut c_void;
                    a.p5 = crate::f2::scope::store::route_rt::sift_f2_scope_build_router(
                        a.p0,
                        a.n1,
                        a.p1,
                        a.p2.cast(),
                        a.u0 as u32,
                        a.p3,
                        a.p4.cast(),
                        cx,
                    )
                    .cast();
                }
                6 => {
                    super::op_dispatch::sift_horizon_vacuum_read_begin(a.p0);
                    let storage = crate::f2::scope::store::scan_storage::CSiftScopeStorage {
                        base: a.p1,
                        summaries: a.p0,
                        summary_gen: 0,
                        rest: [0; 2],
                    };
                    a.b0 = crate::f2::scope::store::storage_api::sift_scope_storage_open(
                        &storage,
                        a.n1,
                        a.p2,
                        SIFT_SMETA_OPEN_LAZY_TOPK,
                    );
                }
                7 => {
                    if a.b0 {
                        crate::f2::cube::route_api::object::sift_scope_meta_close(a.p1.cast());
                    }
                    crate::sys::crt::horizon::sift_horizon_vacuum_read_end(a.p0);
                }
                8 => {
                    a.p0 = crate::f2::scope::store::cur_rt::sift_f2s_fresh_snapshot();
                }
                10 => {
                    a.b0 = crate::f2::scope::store::cur_rt::sift_f2s_pairs_unchanged(
                        a.p0,
                        a.n1,
                        a.p1.cast(),
                        a.p2,
                    );
                }
                11 => {
                    let syn = &*a
                        .p1
                        .cast::<crate::f2::scope::store::plan_synopsis::CScopePlanSynopsis>();
                    a.b0 = crate::f2::scope::store::cur_rt::sift_f2s_pairs_unchanged_stamps(
                        a.p0,
                        a.n1,
                        syn.hdr.stamps.as_ptr().cast(),
                        syn.hdr.summary_gen,
                        a.p2,
                    );
                }
                12 => {
                    a.p3 = crate::f2::cube::route_api::object::sift_scope_l2_find(
                        a.p0.cast(),
                        a.i0,
                        a.p1.cast(),
                    )
                    .cast_mut()
                    .cast();
                }
                13 => {
                    let mut has = false;
                    let _ = crate::f2::scope::store::io_api::sift_scope_plan_synopsis_read_meta(
                        a.p0,
                        a.p1.cast(),
                        &mut has,
                    );
                    a.b0 = has;
                }
                14 => {
                    a.p2 =
                        crate::f2::scope::store::plan_synopsis::sift_scope_plan_synopsis_find_key(
                            a.p0.cast(),
                            a.i0,
                        )
                        .cast_mut()
                        .cast();
                }
                15 => {
                    a.b0 =
                        crate::f2::scope::store::plan_synopsis::sift_scope_plan_synopsis_may_have_key(
                            a.p0.cast(),
                            a.i0,
                        );
                }
                16 => {
                    a.p0 = super::op_dispatch::sift_col_plan_memo(&mut a.u0);
                }
                17 => {
                    a.b0 =
                        crate::f2::scope::exec::run::core_bridge::sift_f2_scope_meta_topk_in_reach(
                            a.p0.cast(),
                            a.p1.cast(),
                            a.n1,
                            a.i0,
                            a.n2,
                        );
                }
                18 => {
                    let km =
                        crate::f2::scope::store::scope_open_rt::sift_f2_scope_keymap(a.p0, a.n1);
                    let mut changed: *mut i64 = ptr::null_mut();
                    let mut nchanged: u32 = 0;
                    a.b0 = crate::f2::scope::store::cur_rt::sift_f2s_pair_edits(
                        a.p0,
                        a.n1,
                        a.p1.cast(),
                        a.p2,
                        a.p3.cast(),
                        a.n2 as u32,
                        km,
                        &mut changed,
                        &mut nchanged,
                    );
                    if !changed.is_null() {
                        crate::c_host::sift_host_free(changed.cast());
                    }
                    a.u0 = u64::from(nchanged);
                }
                20 => {
                    let storage = crate::f2::scope::store::scan_storage::CSiftScopeStorage {
                        base: a.p0,
                        summaries: a.p1,
                        summary_gen: 0,
                        rest: [0; 2],
                    };
                    a.p4 = if a.b0 {
                        crate::f2::scope::store::route_rt::sift_f2_scope_build_member_router_storage(
                            &storage,
                            a.n1,
                            a.p2,
                            a.p3.cast(),
                            a.n2 as u32,
                            a.u0 as *mut c_void,
                        )
                    } else {
                        let span = super::types::CSiftScopeSpan {
                            all: true,
                            ..Default::default()
                        };
                        crate::f2::scope::store::route_rt::sift_f2_scope_build_router_storage(
                            &storage,
                            a.n1,
                            a.p2,
                            a.p3.cast(),
                            a.n2 as u32,
                            ptr::null_mut(),
                            (&raw const span).cast(),
                            a.u0 as *mut c_void,
                        )
                    }
                    .cast();
                }
                21 => {
                    let storage = crate::f2::scope::store::scan_storage::CSiftScopeStorage {
                        base: a.p0,
                        summaries: a.p1,
                        summary_gen: 0,
                        rest: [0; 2],
                    };
                    a.b0 = crate::f2::scope::store::route_rt::sift_f2_scope_probe_members(
                        &storage,
                        a.n1,
                        a.p2,
                        a.p3.cast(),
                        a.u0 as u32,
                        a.p4.cast(),
                        a.u1 as u32,
                        a.p5.cast(),
                    );
                }
                23 => {
                    crate::sys::crt::errctx_extlock::sift_errctx_pop(a.p0.cast());
                }
                24 => {
                    crate::agg_plan_ffi::scope_plan_driver::sift_agg_scope_upper_paths(
                        (&raw const super::op_dispatch::sift_f2_scope_ops).cast(),
                        a.p0,
                        a.p1,
                        a.p2,
                        a.p3,
                    );
                }
                25 => {
                    crate::agg_plan_ffi::scope_topk_route_ffi::sift_agg_scope_topk_paths(
                        (&raw const super::op_dispatch::sift_f2_scope_ops).cast(),
                        a.p0,
                        a.p1,
                        a.p2,
                    );
                }
                26 => {
                    a.b0 = crate::agg_plan_ffi::scope_topk_route_ffi::sift_agg_scope_route_key(
                        (&raw const super::op_dispatch::sift_f2_scope_ops).cast(),
                        a.p0,
                        a.p1,
                        a.p2,
                        a.p3,
                        a.n1 as i16,
                        a.n2 as i16,
                        a.p4.cast(),
                        a.p5.cast(),
                        a.u0 as *mut u32,
                    );
                }
                27 => {
                    a.b0 = crate::agg_plan_ffi::scope_keys_cube::keys::sift_agg_scope_route_member(
                        (&raw const super::op_dispatch::sift_f2_scope_ops).cast(),
                        a.p0,
                        a.p1,
                        a.p2,
                        a.p3,
                        a.n1 as i16,
                        a.p4.cast(),
                        a.p5.cast(),
                    );
                }
                _ => {}
            }
        })
    }
}
