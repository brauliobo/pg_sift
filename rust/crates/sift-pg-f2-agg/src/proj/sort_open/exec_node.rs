use super::plan::{CSortSpec, build_sort_keys, build_sort_query};
use super::plan_compile::{rel_descr, unpack_sort_spec};
use crate::common::sift_host_pg_mcxt_delete;
pub(crate) use crate::leaf::ops::sift_pg_ps_body;
use crate::leaf::ops::{ps_cleanup, ps_eval_qual, ps_explain, ps_fallback_scan};
use crate::preagg::core::abi::{ACCESS_SHARE_LOCK, CSiftAggProjHost};
use crate::preagg::core::host::{has_err, run_pg_ret, sift_pg_pp_call_c, sift_pg_pp_rel_op};
use crate::proj::ctx_key::sift_r3_rs_proj_preds_of_keys;
use crate::proj::sort_exec::{
    CSiftAggSortStats, SiftAggSortScan, sift_agg_proj_sort_cells_current, sift_agg_proj_sort_guard,
    sift_agg_proj_sort_name, sift_agg_proj_sort_next, sift_agg_proj_sort_stats,
    sift_r3_rs_proj_sort_begin, sift_r3_rs_proj_sort_end,
};
use crate::proj::sort_ios::{
    CSiftProjVetCache, sift_r3_rs_sort_exec_limit, sift_r3_rs_sort_ios_answers,
    sift_r3_rs_sort_ios_fill, sift_r3_rs_vet_cache_end, sift_r3_rs_vet_cache_put,
    sift_r3_rs_vet_cache_take,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::handles::ScanState;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_f2_storage::storage::leaf;
/// C-ABI mirror of `ProjSortBody` (`src/host_pg/f2_agg_pg_preagg_proj_sort.c`, 232 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CProjSortBody {
    pub spec: *mut CSortSpec,
    pub index: *mut HostRel,
    pub derived: *mut c_void,
    pub guard: bool,
    pub _pad0: [u8; 7],
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub host: CSiftAggProjHost,
    pub cx: *mut sift_abi::HostMemCtx,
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
unsafe fn ps_fetch_tid(
    fetch: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    slot: *mut c_void,
    tid: u64,
    err: &mut SiftErrBuf,
) -> bool {
    let mut a = leaf::custom_scan::AggVetFetchTid::new(fetch.cast(), snap, slot.cast(), tid);
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}

unsafe fn ps_copy_slot(
    dst: *mut sift_abi::HostSlot,
    src: *mut c_void,
    err: &mut SiftErrBuf,
) -> bool {
    if dst == src.cast() {
        return true;
    }
    let mut a = leaf::custom_scan::ExecCopySlot {
        arg0: dst,
        arg1: src.cast(),
        ..Default::default()
    };
    unsafe { a.call(err) == SiftStatus::Ok }
}

unsafe fn sort_begin_scan(
    node: *mut sift_abi::PgNode,
    b: *mut CProjSortBody,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let br = &mut *b;
        br.began = true;
        let ni = leaf::custom_scan::CustomPrivate::new(node.cast()).query();
        let (snap, heap, econtext, qcx) = (ni.arg2, ni.arg3, ni.arg4, ni.arg6);
        let src_rel = if !br.index.is_null() { br.index } else { heap };
        if leaf::custom_scan::AggSourceEnter::new(src_rel, snap, br.index.is_null()).call(&mut *err)
            != SiftStatus::Ok
        {
            return;
        }
        let mut mc = leaf::primitives::MemAllocsetCreate::new(
            qcx.cast(),
            c"sift proj sort scan".as_ptr().cast_mut().cast(),
        );
        if mc.call(&mut *err) != SiftStatus::Ok {
            return;
        }
        br.cx = mc.arg0.cast();
        let _mcxt = PgMcxtGuard::switch(br.cx);
        let s = &mut *br.spec;
        build_sort_keys(s, s.key_list.cast(), econtext.cast(), err);
        return_on_error!(err);
        if s.null_arg {
            s.limit = 0;
        } else {
            let lim = sift_r3_rs_sort_exec_limit(
                s.limit_expr.cast(),
                s.offset_expr.cast(),
                econtext.cast(),
                &mut *err,
            );
            return_on_error!(err);
            s.limit = lim;
        }
        if s.limit == 0 {
            return;
        }
        let mut sl = leaf::custom_scan::TableSlotCreate::new(heap);
        if sl.call(&mut *err) != SiftStatus::Ok {
            return;
        }
        br.vet_slot = sl.arg0.cast();
        let mut ft = leaf::custom_scan::TableIndexFetchBegin::new(heap);
        if ft.call(&mut *err) != SiftStatus::Ok {
            return;
        }
        br.fetch = ft.arg0.cast();
        let owner = if !br.index.is_null() { br.index } else { heap };
        br.host = CSiftAggProjHost {
            derived: br.derived.cast(),
            preagg_inputs: 0,
            filter: ptr::null(),
            live: false,
            _pad0: [0; 7],
            rel: owner,
            store: br.store,
            heap: if !br.index.is_null() {
                heap
            } else {
                ptr::null_mut()
            },
            snap,
            keys: s.key.cast(),
            nkeys: s.nkeys,
            _pad1: 0,
            preds: ptr::null(),
            npreds: s.nkeys,
            _pad2: 0,
        };
        if !br.derived.is_null() {
            let mut g = false;
            (crate::host().sift_rs_r3_horizon_read_guard)(br.derived.cast(), &mut g, err);
            br.guard = g;
            return_on_error!(err);
        }
        let owner_td = rel_descr(owner, &mut *err);
        let (mut preds, mut pok) = (ptr::null_mut(), false);
        if !has_err(err) {
            sift_r3_rs_proj_preds_of_keys(
                br.store,
                owner_td.cast_mut().cast(),
                s.key.cast_const().cast(),
                s.nkeys,
                72,
                &mut preds,
                br.cx,
                &mut pok,
                &mut *err,
            );
        }
        if !has_err(err) && pok {
            br.host.preds = preds.cast();
            let q = build_sort_query(s, br.store, preds);
            let mut sc = ptr::null_mut();
            let vet_fn: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, u64, bool) -> bool> =
                Some(sift_rs_projsort_vet_row);
            sift_r3_rs_proj_sort_begin(
                ptr::addr_of!(br.host).cast(),
                &q,
                vet_fn,
                node.cast(),
                s.residual,
                br.cx,
                &mut sc,
                &mut *err,
            );
            br.scan = sc;
        }
        if !has_err(err) && br.scan.is_null() {
            ps_fallback_scan(node, br, heap, snap, &mut *err);
        }
    }
}
unsafe fn sort_end_scan(b: *mut CProjSortBody, err: &mut SiftErrBuf) {
    unsafe {
        let br = &mut *b;
        if !br.scan.is_null() {
            sift_r3_rs_proj_sort_end(br.scan, err);
            br.scan = ptr::null_mut();
        }
        sift_r3_rs_vet_cache_end(&mut br.vet_cache, err);
        ps_cleanup(b, err);
        if !br.cx.is_null() {
            sift_host_pg_mcxt_delete(br.cx, err);
            br.cx = ptr::null_mut();
        }
        br.nfetch = 0;
        (crate::host().sift_horizon_read_unguard)(br.derived.cast(), br.guard);
        br.guard = false;
        br.began = false;
    }
}
pub(crate) unsafe extern "C" fn sift_rs_projsort_vet_row(
    arg: *mut c_void,
    guard: *mut c_void,
    tid: u64,
    quals: bool,
) -> bool {
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |err| {
            let b = sift_pg_ps_body(arg.cast());
            let br = &mut *b;
            let ni = leaf::custom_scan::CustomPrivate::new(arg.cast()).query();
            let (snap, cur_rel) = (ni.arg2, ni.arg3);
            if !quals && !br.index.is_null() {
                let ans =
                    sift_r3_rs_sort_ios_answers(guard, snap, cur_rel, tid, &mut br.vmbuf, err);
                return_on_error!(err, false);
                if ans {
                    return true;
                }
            }
            if !ps_fetch_tid(br.fetch, snap, br.vet_slot, tid, err) || has_err(err) {
                return false;
            }
            let mut ok = true;
            if quals {
                ok = ps_eval_qual(arg.cast(), br.vet_slot, err);
                return_on_error!(err, false);
            }
            if ok {
                sift_r3_rs_vet_cache_put(&mut br.vet_cache, br.cx, tid, br.vet_slot.cast(), err);
            }
            ok && !has_err(err)
        })
    }
}
pub unsafe extern "C" fn sift_rs_projsort_next(ss: *mut ScanState) -> *mut sift_abi::HostSlot {
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |err| {
            let b = sift_pg_ps_body(ss.cast());
            let br = &mut *b;
            if !br.began {
                sort_begin_scan(ss.cast(), b, err);
                return_on_error!(err, ptr::null_mut());
            }
            let ni = leaf::custom_scan::CustomPrivate::new(ss.cast()).query();
            let (slot, snap, cur_rel, per_tup_cx) = (ni.arg1, ni.arg2, ni.arg3, ni.arg5);
            let _ = leaf::custom_scan::ExecClearTuple {
                arg0: slot,
                ..Default::default()
            }
            .call(err);
            return_on_error!(err, ptr::null_mut());
            let s = &*br.spec;
            if s.limit == 0 {
                return ptr::null_mut();
            }
            if !br.rel_scan.is_null() || !br.sort.is_null() {
                let mut found = false;
                let (st, source) = if !br.rel_scan.is_null() {
                    (
                        leaf::custom_scan::table_scan_getnextslot(
                            br.rel_scan,
                            br.vet_slot.cast(),
                            &mut found,
                            err,
                        ),
                        br.vet_slot,
                    )
                } else {
                    (
                        leaf::custom_scan::tuplesort_gettupleslot(
                            br.sort.cast(),
                            br.sort_slot.cast(),
                            &mut found,
                            err,
                        ),
                        br.sort_slot,
                    )
                };
                if !st.is_ok() || !found || has_err(err) {
                    return ptr::null_mut();
                }
                ps_copy_slot(slot, source, err);
                return if has_err(err) { ptr::null_mut() } else { slot };
            }
            let (mut tid, mut row) = (0u64, ptr::null());
            while sift_agg_proj_sort_next(br.scan, &mut tid, &mut row) {
                if s.ios && sift_agg_proj_sort_cells_current(br.scan) {
                    let vis_ok = if br.index.is_null() {
                        true
                    } else {
                        let ans = sift_r3_rs_sort_ios_answers(
                            sift_agg_proj_sort_guard(br.scan),
                            snap,
                            cur_rel,
                            tid,
                            &mut br.vmbuf,
                            err,
                        );
                        return_on_error!(err, ptr::null_mut());
                        ans
                    };
                    if vis_ok {
                        let filled =
                            sift_r3_rs_sort_ios_fill(slot, &s.iosc, br.store, row, per_tup_cx, err);
                        return_on_error!(err, ptr::null_mut());
                        if filled {
                            return slot;
                        }
                    }
                }
                let hit = sift_r3_rs_vet_cache_take(&mut br.vet_cache, tid, slot.cast(), err);
                return_on_error!(err, ptr::null_mut());
                if hit {
                    br.nfetch += i64::from(s.ios);
                    return slot;
                }
                if !s.ios {
                    if ps_fetch_tid(br.fetch, snap, slot.cast(), tid, err) && !has_err(err) {
                        return slot;
                    }
                    return_on_error!(err, ptr::null_mut());
                } else {
                    br.nfetch += 1;
                    if ps_fetch_tid(br.fetch, snap, br.vet_slot, tid, err) && !has_err(err) {
                        ps_copy_slot(slot, br.vet_slot, err);
                        return if has_err(err) { ptr::null_mut() } else { slot };
                    }
                    return_on_error!(err, ptr::null_mut());
                }
            }
            ptr::null_mut()
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_begin(
    node: *mut sift_abi::PgCustomScanState,
    _estate: *mut sift_abi::PgExecutorState,
    _eflags: c_int,
) {
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node.cast());
            let ni = leaf::custom_scan::CustomPrivate::new(node.cast()).query();
            let br = &mut *b;
            br.spec = unpack_sort_spec(ni.arg0, err);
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
                )
                .cast();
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
            return_on_error!(err);
            let owner = if !br.index.is_null() {
                br.index
            } else {
                ni.arg3
            };
            sift_pg_pp_call_c(
                15,
                owner.cast(),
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
pub unsafe extern "C" fn sift_rs_projsort_end(node: *mut sift_abi::PgCustomScanState) {
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node.cast());
            sort_end_scan(b, err);
            let br = &mut *b;
            if !br.derived.is_null() {
                sift_pg_pp_rel_op(
                    3,
                    0,
                    br.derived.cast(),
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
pub unsafe extern "C" fn sift_rs_projsort_rescan(node: *mut sift_abi::PgCustomScanState) {
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node.cast());
            sort_end_scan(b, err);
            if !has_err(err) {
                let _ = leaf::custom_scan::cscan_rescan(node.cast(), err);
            }
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_projsort_explain(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let b = sift_pg_ps_body(node.cast());
            let br = &*b;
            let st = if !br.scan.is_null() {
                sift_agg_proj_sort_stats(br.scan)
            } else {
                <CSiftAggSortStats as sift_pg_base::zero::FromZeros>::new_zeroed()
            };
            let pname = if !br.scan.is_null() {
                sift_agg_proj_sort_name(br.scan)
            } else {
                (*br.spec).proj.as_ptr()
            };
            ps_explain(br, es, pname, &st, err);
        });
    }
}
