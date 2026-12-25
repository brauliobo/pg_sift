//! Complete Rust cutover of `src/col/f2/agg/proj/sort_plan_exec.c`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{sift_pg_ps_body, sift_pg_ps_exec_op};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::SiftErrBuf;

use super::plan::{CSortSpec, build_sort_keys, build_sort_query};
use super::plan_compile::{rel_descr, unpack_sort_spec};
use crate::agg_exec_f2_ffi::f2_proj::{CSiftCell, CSiftProjPred};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::{ACCESS_SHARE_LOCK, CSiftAggProjHost};
use crate::f2e_f2agg_ffi::preagg_core_ffi::host::{
    has_err, pg_mcxt_switch, run_pg_ret, sift_pg_pp_call_c, sift_pg_pp_rel_op,
};
use crate::r3_core_ffi::horizon::{sift_horizon_read_unguard, sift_rs_r3_horizon_read_guard};
use crate::r3_f2as_ffi::proj_ctx_key::sift_r3_rs_proj_preds_of_keys;
use crate::r3_f2as_ffi::proj_sort_exec::{
    CSiftAggSortStats, SiftAggSortScan, sift_agg_proj_sort_cells_current, sift_agg_proj_sort_guard,
    sift_agg_proj_sort_name, sift_agg_proj_sort_next, sift_agg_proj_sort_stats,
    sift_r3_rs_proj_sort_begin, sift_r3_rs_proj_sort_end,
};
use crate::r3_f2as_ffi::proj_sort_ios::{
    CSiftProjVetCache, sift_r3_rs_sort_exec_limit, sift_r3_rs_sort_ios_answers,
    sift_r3_rs_sort_ios_fill, sift_r3_rs_vet_cache_end, sift_r3_rs_vet_cache_put,
    sift_r3_rs_vet_cache_take,
};
use crate::r3_f2as_ffi::sift_host_pg_mcxt_delete;

/// C-ABI mirror of `ProjSortBody` (`src/host_pg/f2_agg_pg_preagg_proj_sort.c`, 232 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CProjSortBody {
    pub spec: *mut CSortSpec,
    pub index: *mut c_void,
    pub derived: *mut c_void,
    pub guard: bool,
    pub _pad0: [u8; 7],
    pub store: *mut c_void,
    pub host: CSiftAggProjHost,
    pub cx: *mut c_void,
    pub scan: *mut SiftAggSortScan,
    pub sort: *mut c_void,
    pub vet_slot: *mut c_void,
    pub vet_cache: CSiftProjVetCache,
    pub fetch: *mut c_void,
    pub sort_slot: *mut c_void,
    pub vmbuf: c_int,
    pub _pad1: u32,
    pub nfetch: i64,
    pub rel_scan: *mut c_void,
    pub began: bool,
    pub _pad2: [u8; 7],
}

const _: () = {
    assert!(size_of::<CProjSortBody>() == 232);
    assert!(offset_of!(CProjSortBody, host) == 40);
    assert!(offset_of!(CProjSortBody, vet_cache) == 168);
    assert!(offset_of!(CProjSortBody, vmbuf) == 200);
    assert!(offset_of!(CProjSortBody, began) == 224);
};

unsafe fn sort_begin_scan(node: *mut c_void, b: *mut CProjSortBody, err: *mut SiftErrBuf) {
    // SAFETY: guarded PG and Rust calls.
    unsafe {
        let br = &mut *b;
        br.began = true;
        let mut econtext: *mut c_void = ptr::null_mut();
        sift_pg_ps_exec_op(5, node, b, ptr::addr_of_mut!(econtext).cast(), 0, err);
        if has_err(err) {
            return;
        }
        let old = pg_mcxt_switch(br.cx);
        let s = &mut *br.spec;
        build_sort_keys(s, s.key_list, econtext, err);
        if has_err(err) {
            pg_mcxt_switch(old);
            return;
        }
        if s.null_arg {
            s.limit = 0;
        } else {
            let mut lim = 0;
            sift_r3_rs_sort_exec_limit(s.limit_expr, s.offset_expr, econtext, &mut lim, err);
            if has_err(err) {
                pg_mcxt_switch(old);
                return;
            }
            s.limit = lim;
        }
        if s.limit == 0 {
            pg_mcxt_switch(old);
            return;
        }
        let mut info = [ptr::null_mut::<c_void>(); 3];
        sift_pg_ps_exec_op(6, node, b, info.as_mut_ptr().cast(), 0, err);
        if has_err(err) {
            pg_mcxt_switch(old);
            return;
        }
        let cur_rel = info[0];
        let snap = info[1];
        let vet_cb = info[2];
        let owner = if !br.index.is_null() {
            br.index
        } else {
            cur_rel
        };
        br.host = CSiftAggProjHost {
            derived: br.derived,
            preagg_inputs: 0,
            filter: ptr::null(),
            live: false,
            _pad0: [0; 7],
            rel: owner,
            store: br.store,
            heap: if !br.index.is_null() {
                cur_rel
            } else {
                ptr::null_mut()
            },
            snap,
            keys: s.key,
            nkeys: s.nkeys,
            _pad1: 0,
            preds: ptr::null(),
            npreds: s.nkeys,
            _pad2: 0,
        };
        if !br.derived.is_null() {
            let mut g = false;
            sift_rs_r3_horizon_read_guard(br.derived, &mut g, err);
            br.guard = g;
            if has_err(err) {
                pg_mcxt_switch(old);
                return;
            }
        }
        let owner_td = rel_descr(owner, err);
        let mut preds: *mut CSiftProjPred = ptr::null_mut();
        let mut pok = false;
        if !has_err(err) {
            sift_r3_rs_proj_preds_of_keys(
                br.store,
                owner_td.cast_mut(),
                s.key,
                s.nkeys,
                72,
                &mut preds,
                br.cx.cast(),
                &mut pok,
                err,
            );
        }
        if !has_err(err) && pok {
            br.host.preds = preds.cast();
            let q = build_sort_query(s, br.store, preds);
            let mut sc: *mut SiftAggSortScan = ptr::null_mut();
            let vet_fn: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, u64, bool) -> bool> =
                Some(sift_rs_projsort_vet_row);
            let _ = vet_cb;
            sift_r3_rs_proj_sort_begin(
                ptr::addr_of!(br.host).cast(),
                &q,
                vet_fn,
                node,
                s.residual,
                br.cx.cast(),
                &mut sc,
                err,
            );
            br.scan = sc;
        }
        if !has_err(err) && br.scan.is_null() {
            sift_pg_ps_exec_op(4, node, b, ptr::null_mut(), 0, err);
        }
        pg_mcxt_switch(old);
    }
}

unsafe fn sort_end_scan(node: *mut c_void, b: *mut CProjSortBody, err: *mut SiftErrBuf) {
    // SAFETY: releases scan, tuplesort, fetch, buffer, vet cache, slots, and context.
    unsafe {
        let br = &mut *b;
        if !br.scan.is_null() {
            sift_r3_rs_proj_sort_end(br.scan, err);
            br.scan = ptr::null_mut();
        }
        sift_r3_rs_vet_cache_end(&mut br.vet_cache, err);
        sift_pg_ps_exec_op(7, node, b, ptr::null_mut(), 0, err);
        if !br.cx.is_null() {
            sift_host_pg_mcxt_delete(br.cx.cast(), err);
            br.cx = ptr::null_mut();
        }
        br.nfetch = 0;
        sift_horizon_read_unguard(br.derived, br.guard);
        br.guard = false;
        br.began = false;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_vet_row(
    arg: *mut c_void,
    guard: *mut c_void,
    tid: u64,
    quals: bool,
) -> bool {
    // SAFETY: runs inside PG FFI frame; `arg` is `ProjSortState *` (`CustomScanState *`).
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |err| {
            let b = sift_pg_ps_body(arg);
            let br = &mut *b;
            let mut info = [ptr::null_mut::<c_void>(); 4];
            sift_pg_ps_exec_op(8, arg, b, info.as_mut_ptr().cast(), 0, err);
            if has_err(err) {
                return false;
            }
            let snap = info[1];
            let cur_rel = info[2];
            if !quals && !br.index.is_null() {
                let mut ans = false;
                sift_r3_rs_sort_ios_answers(
                    guard,
                    snap,
                    cur_rel,
                    tid,
                    &mut br.vmbuf,
                    &mut ans,
                    err,
                );
                if has_err(err) {
                    return false;
                }
                if ans {
                    return true;
                }
            }
            if !sift_pg_ps_exec_op(1, arg, b, br.vet_slot, tid, err) || has_err(err) {
                return false;
            }
            let mut ok = true;
            if quals {
                ok = sift_pg_ps_exec_op(3, arg, b, ptr::null_mut(), 0, err);
                if has_err(err) {
                    return false;
                }
            }
            if ok {
                sift_r3_rs_vet_cache_put(&mut br.vet_cache, br.cx.cast(), tid, br.vet_slot, err);
            }
            ok && !has_err(err)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_next(ss: *mut c_void) -> *mut c_void {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |err| {
            let b = sift_pg_ps_body(ss);
            let br = &mut *b;
            if !br.began {
                sort_begin_scan(ss, b, err);
                if has_err(err) {
                    return ptr::null_mut();
                }
            }
            let mut info = [ptr::null_mut::<c_void>(); 4];
            sift_pg_ps_exec_op(8, ss, b, info.as_mut_ptr().cast(), 1, err);
            if has_err(err) {
                return ptr::null_mut();
            }
            let slot = info[0];
            let snap = info[1];
            let cur_rel = info[2];
            let per_tup_cx = info[3];
            let s = &*br.spec;
            if s.limit == 0 {
                return ptr::null_mut();
            }
            if !br.rel_scan.is_null() {
                return if sift_pg_ps_exec_op(9, ss, b, ptr::null_mut(), 0, err) && !has_err(err) {
                    sift_pg_ps_exec_op(2, ss, b, br.vet_slot, 0, err);
                    if has_err(err) { ptr::null_mut() } else { slot }
                } else {
                    ptr::null_mut()
                };
            }
            if !br.sort.is_null() {
                return if sift_pg_ps_exec_op(10, ss, b, ptr::null_mut(), 0, err) && !has_err(err) {
                    sift_pg_ps_exec_op(2, ss, b, br.sort_slot, 0, err);
                    if has_err(err) { ptr::null_mut() } else { slot }
                } else {
                    ptr::null_mut()
                };
            }
            let mut tid = 0u64;
            let mut row: *const CSiftCell = ptr::null();
            while sift_agg_proj_sort_next(br.scan, &mut tid, &mut row) {
                if s.ios && sift_agg_proj_sort_cells_current(br.scan) {
                    let vis_ok = if br.index.is_null() {
                        true
                    } else {
                        let mut ans = false;
                        sift_r3_rs_sort_ios_answers(
                            sift_agg_proj_sort_guard(br.scan),
                            snap,
                            cur_rel,
                            tid,
                            &mut br.vmbuf,
                            &mut ans,
                            err,
                        );
                        if has_err(err) {
                            return ptr::null_mut();
                        }
                        ans
                    };
                    if vis_ok {
                        let mut filled = false;
                        sift_r3_rs_sort_ios_fill(
                            slot,
                            &s.iosc,
                            br.store,
                            row,
                            per_tup_cx.cast(),
                            &mut filled,
                            err,
                        );
                        if has_err(err) {
                            return ptr::null_mut();
                        }
                        if filled {
                            return slot;
                        }
                    }
                }
                let mut hit = false;
                sift_r3_rs_vet_cache_take(&mut br.vet_cache, tid, slot, &mut hit, err);
                if has_err(err) {
                    return ptr::null_mut();
                }
                if hit {
                    br.nfetch += i64::from(s.ios);
                    return slot;
                }
                if !s.ios {
                    if sift_pg_ps_exec_op(1, ss, b, slot, tid, err) && !has_err(err) {
                        return slot;
                    }
                    if has_err(err) {
                        return ptr::null_mut();
                    }
                } else {
                    br.nfetch += 1;
                    if sift_pg_ps_exec_op(1, ss, b, br.vet_slot, tid, err) && !has_err(err) {
                        sift_pg_ps_exec_op(2, ss, b, br.vet_slot, 0, err);
                        return if has_err(err) { ptr::null_mut() } else { slot };
                    }
                    if has_err(err) {
                        return ptr::null_mut();
                    }
                }
            }
            ptr::null_mut()
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_begin(
    node: *mut c_void,
    _estate: *mut c_void,
    _eflags: c_int,
) {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node);
            let mut priv_l: *mut c_void = ptr::null_mut();
            sift_pg_ps_exec_op(0, node, b, ptr::addr_of_mut!(priv_l).cast(), 0, err);
            if has_err(err) {
                return;
            }
            let br = &mut *b;
            br.spec = unpack_sort_spec(priv_l, err);
            if has_err(err) || br.spec.is_null() {
                return;
            }
            let s = &*br.spec;
            if !s.table {
                br.index = sift_pg_pp_rel_op(
                    1,
                    s.indexoid,
                    ptr::null_mut(),
                    ACCESS_SHARE_LOCK,
                    ptr::null(),
                    ptr::null(),
                    err,
                );
            }
            if !has_err(err) && s.derivedoid != 0 {
                br.derived = sift_pg_pp_rel_op(
                    1,
                    s.derivedoid,
                    ptr::null_mut(),
                    ACCESS_SHARE_LOCK,
                    ptr::null(),
                    ptr::null(),
                    err,
                );
            }
            if has_err(err) {
                return;
            }
            let mut info = [ptr::null_mut::<c_void>(); 4];
            sift_pg_ps_exec_op(8, node, b, info.as_mut_ptr().cast(), 0, err);
            let owner = if !br.index.is_null() {
                br.index
            } else {
                info[2]
            };
            sift_pg_pp_call_c(
                15,
                owner,
                ptr::addr_of_mut!(br.store).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                err,
            );
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_end(node: *mut c_void) {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node);
            sort_end_scan(node, b, err);
            let br = &mut *b;
            if !br.derived.is_null() {
                sift_pg_pp_rel_op(
                    3,
                    0,
                    br.derived,
                    100 + ACCESS_SHARE_LOCK,
                    ptr::null(),
                    ptr::null(),
                    err,
                );
            }
            if !br.index.is_null() {
                sift_pg_pp_rel_op(
                    3,
                    0,
                    br.index,
                    100 + ACCESS_SHARE_LOCK,
                    ptr::null(),
                    ptr::null(),
                    err,
                );
            }
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_rescan(node: *mut c_void) {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node);
            sort_end_scan(node, b, err);
            if !has_err(err) {
                sift_pg_ps_exec_op(11, node, b, ptr::null_mut(), 0, err);
            }
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_explain(
    node: *mut c_void,
    _ancestors: *mut c_void,
    es: *mut c_void,
) {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node);
            let br = &*b;
            let st = if !br.scan.is_null() {
                sift_agg_proj_sort_stats(br.scan)
            } else {
                core::mem::zeroed::<CSiftAggSortStats>()
            };
            let pname = if !br.scan.is_null() {
                sift_agg_proj_sort_name(br.scan)
            } else {
                (*br.spec).proj.as_ptr()
            };
            let mut args = [es, pname.cast_mut().cast()];
            sift_pg_ps_exec_op(
                12,
                node,
                b,
                args.as_mut_ptr().cast(),
                ptr::addr_of!(st) as usize as u64,
                err,
            );
        });
    }
}
