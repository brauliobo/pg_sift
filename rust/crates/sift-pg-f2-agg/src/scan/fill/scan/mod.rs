use sift_pg_base::pg::frame::global as pg_global;
pub(crate) mod filter;
pub mod morsel;
pub(crate) mod pipe_setup;
pub(crate) mod run;
pub(crate) mod setup;
use super::prepare::{FoldPrepareImplArgs, fold_prepare_impl, refuse_nans_impl};
use super::{
    CAggScan, CAggSliceFill, F2ScanBatch, col_dict_ok, ensure_col_buf, fill_scan_tidvec,
    sift_f2_agg_dict_leaves,
};
use crate::common::{err_failed, err_status, host_alloc_in};
use crate::preagg::core::sift_agg_dict_gen;
use crate::scan::fetch_part::{
    sift_f2_scan_count_granules, sift_f2_scan_set_deferred, sift_f2_scan_set_dict_leaves,
    sift_f2_scan_set_gran_sink, sift_f2_scan_set_part_dict_sink, sift_f2_scan_set_part_sink,
    sift_f2_scan_set_scope_router, sift_f2_scan_set_zone_sink,
};
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, mcxt_cur, pg_exec_simple, sift_pg_scan_exec_op, sift_pg_scan_preagg_par_open,
    sift_pg_scan_rel_meta, sift_pg_scan_setup_op,
};
use crate::scan::fill::scan::filter::fill_elided_slice_cb;
use crate::scan::zones::ext_preds::scan_set_ext_impl;
use crate::scan::zones::{CSiftColPrune, scan_set_zones_impl};
use crate::source::pred::CColView;
use crate::source::qual_dim::sift_r3_rs_agg_scan_set_dyn;
use crate::stats::colstat::{colstat_offer_impl, sift_agg_vis_part, sift_agg_vis_part_visible};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64, SVEC_I64};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::NUMERICOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::plan::{AGG_DCAP_DIST, SC_DICT, copy_vet_slice_mask};
use sift_pg_agg_exec::compat::agg1_exec_ffi::group_filter_derive::sift_agg_group_set_row_prepare;
use sift_pg_agg_exec::compat::agg1_exec_ffi::win_datebin::sift_datebin_batch;
use sift_pg_agg_exec::compat::execution_kernels::group_dist::{
    CSiftDictSrc, group_dist_dict_fits, sift_rs_group_dist_dict_part,
};
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::{
    sift_agg_rows_bound, sift_rs_agg_rows_update,
};
use sift_pg_agg_exec::compat::execution_kernels::vet::{
    SiftRsAggVetMaskArgs, sift_rs_agg_vet_mask,
};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftGranuleDict};
use sift_pg_agg_plan::plan::group::driver::sift_agg_group_add_rows;
use sift_pg_agg_plan::plan::scope::scan_weights::{sift_agg_scope_emit, sift_agg_scope_fold};
use sift_pg_base::guard::opt_slice;
pub(crate) use sift_pg_f2_storage::consts::SIFT_PAR_PART_L0_SLAB;
pub(crate) const SIFT_PAR_PART_ALL_VISIBLE: u16 = 1 << 2;
use crate::scan::fetch_part::CSiftF2PartZone;
use sift_pg_agg_exec::abi::win_topn::CSiftAggPinCol;
use sift_pg_f2_storage::consts::SC_DICT_COLS;
pub use sift_pg_f2_storage::storage::root::scan::par_host::CSiftParPartRef;
const _: () = {
    assert!(size_of::<CSiftParPartRef>() == 456);
    assert!(core::mem::offset_of!(CSiftParPartRef, desc) == 16);
    assert!(core::mem::offset_of!(CSiftParPartRef, part_id) == 328);
    assert!(core::mem::offset_of!(CSiftParPartRef, manifest_ver) == 344);
    assert!(core::mem::offset_of!(CSiftParPartRef, l0_slab_blk) == 384);
    assert!(core::mem::offset_of!(CSiftParPartRef, g_base) == 392);
    assert!(core::mem::offset_of!(CSiftParPartRef, key_lo) == 412);
};
#[inline]
pub(crate) const fn part_whole(s: &CAggScan) -> bool {
    let spec = unsafe { &*s.spec };
    s.scope_member.is_null() && s.router.is_null() && spec.cpu_rows.is_null() && !spec.tid_range
}
pub(crate) unsafe fn derive_columns_impl(s: *mut CAggScan, err: &mut SiftErrBuf) {
    unsafe {
        let g = if !(*s).pipe.is_null() {
            ptr::null_mut()
        } else if (*s).emit.is_none() {
            (*s).group
        } else {
            (*s).into
        };
        sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
            op: 0,
            a0: g,
            b0: (*s).derived.cast(),
            c0: ptr::addr_of_mut!((*s).bs).cast(),
            d0: (*s).argvec.cast(),
            e0: ptr::null_mut(),
            n: (*s).nderived,
            err,
        });
        if !err_failed(err) && (*(*s).spec).affine {
            sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                op: 17,
                a0: (*s).spec.cast_mut().cast(),
                b0: (*(*s).keyvec).cast(),
                c0: ptr::addr_of_mut!((*s).bs).cast(),
                d0: ptr::null_mut(),
                e0: ptr::null_mut(),
                n: 0,
                err,
            });
        }
    }
}
pub unsafe extern "C" fn sift_f2_agg_derive_columns(s: *mut CAggScan) {
    unsafe {
        pg_global::call(|eb| {
            derive_columns_impl(s, eb);
            err_status(eb)
        });
    }
}
pub(crate) unsafe fn bin_keys_impl(
    s: *mut CAggScan,
    bs: *const CSiftBatchSel,
    err: *mut SiftErrBuf,
) {
    unsafe {
        for i in 0..((*s).nbins.max(0) as usize) {
            let b = &mut *(*s).bins.add(i);
            let mut err_row = 0u32;
            if (*bs).n_active > 0 {
                let rc = sift_datebin_batch(b.bin.as_ptr().cast(), bs, b.src, b.out, &mut err_row);
                if rc != 0 {
                    let _ = sift_pg_scan_setup_op(
                        2,
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs {
                            n: rc as c_int,
                            err,
                        },
                    );
                    return_on_error!(err);
                }
            }
            b.vec = *b.src;
            b.vec.data = b.out.cast();
            if (*bs).n_active == 0 {
                b.vec.valid = b.nulls;
                b.vec.all_valid = false;
            }
        }
    }
}
pub unsafe extern "C" fn sift_f2_agg_bin_keys(s: *mut CAggScan, bs: *const CSiftBatchSel) {
    unsafe {
        pg_global::call(|eb| {
            bin_keys_impl(s, bs, eb);
            err_status(eb)
        });
    }
}
pub unsafe extern "C" fn sift_f2_agg_vet_slice(
    s: *mut CAggScan,
    part: *const sift_pg_base::abi::CSiftPartDesc,
    live: *const u64,
    tid: *const u64,
    why: u32,
    off: c_int,
    n: c_int,
) -> u16 {
    let mut kept = 0u16;
    unsafe {
        pg_global::call(|eb| {
            let bs = ptr::addr_of_mut!((*s).bs);
            sift_agg_vis_part(ptr::addr_of_mut!((*s).vis).cast(), part);
            let off_u = off.max(0) as usize;
            let nu = n.max(0) as usize;
            let lsl = opt_slice(live, (off_u + nu).div_ceil(64));
            copy_vet_slice_mask(lsl, off_u, nu, &mut (*bs).mask);
            let spec = &*(*s).spec;
            if spec.tid_range {
                let bounds = [spec.tid_lo, spec.tid_hi];
                let tk = sift_pg_scan_setup_op(
                    9,
                    ptr::addr_of_mut!((*s).vet).cast(),
                    bounds.as_ptr().cast(),
                    tid.cast_mut().cast(),
                    ((off as isize) as *mut u8).cast(),
                    bs.cast(),
                    crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n, err: eb },
                ) as usize as u16;
                sift_pg_base::try_status!(err_status(eb));
                if tk == 0 {
                    kept = 0;
                    return SiftStatus::Ok;
                }
            }
            let _ = sift_rs_agg_vet_mask(SiftRsAggVetMaskArgs {
                v: ptr::addr_of_mut!((*s).vet),
                tid,
                off,
                why,
                n,
                bs,
                active_out: &mut kept,
                err: eb,
            });
            err_status(eb)
        });
    }
    kept
}
pub unsafe extern "C" fn sift_f2_agg_batch_visible(
    s: *const CAggScan,
    b: *const F2ScanBatch,
) -> bool {
    unsafe {
        (*s).vet.heap.is_null()
            || (*s).all_visible
            || (!(*b).part.is_null() && (*b).part == (*s).visible_part)
    }
}
pub(crate) unsafe fn part_visible(s: *mut CAggScan, d: *const c_void) -> bool {
    unsafe {
        sift_agg_vis_part_visible(
            ptr::addr_of_mut!((*s).vis).cast(),
            ptr::addr_of_mut!((*s).vet).cast(),
            d.cast(),
        )
    }
}
unsafe extern "C" fn part_offer_cb(
    arg: *mut c_void,
    d: *const CSiftPartDesc,
    mut countable: bool,
    tids_unneeded: *mut bool,
) -> bool {
    let mut handled = false;
    unsafe {
        pg_global::call(|eb| {
            let s = arg.cast::<CAggScan>();
            *tids_unneeded = false;
            pg_exec_simple(7, ptr::null_mut(), eb);
            sift_pg_base::try_status!(err_status(eb));
            (*s).visible_part = if part_visible(s, d.cast()) {
                d.cast()
            } else {
                ptr::null()
            };
            let spec = &*(*s).spec;
            if spec.tid_range || !spec.cpu_rows.is_null() {
                return SiftStatus::Ok;
            }
            countable &= part_whole(&*s);
            if countable {
                let mut meta = CF2ScanRelMeta::default();
                let _ = sift_pg_scan_rel_meta((*s).host.cast(), false, &mut meta, eb);
                sift_pg_base::try_status!(err_status(eb));
                let ok = !sift_pg_scan_setup_op(
                    13,
                    (*s).preagg,
                    d.cast(),
                    meta.schema.cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs {
                        n: c_int::from(!(*s).visible_part.is_null()),
                        err: eb,
                    },
                )
                .is_null();
                sift_pg_base::try_status!(err_status(eb));
                if ok {
                    handled = true;
                    return SiftStatus::Ok;
                }
            }
            if (*s).visible_part.is_null() {
                return SiftStatus::Ok;
            }
            if countable && (*s).count_only {
                sift_agg_group_add_rows((*s).group.cast(), (*d).nrows);
                (*(*s).stats).rows += (*d).nrows;
                handled = true;
                return SiftStatus::Ok;
            }
            if !(*s).stat.is_null() && colstat_offer_impl((*s).stat.cast(), d.cast(), countable) {
                (*(*s).stats).rows += (*d).nrows;
                handled = true;
                return SiftStatus::Ok;
            }
            *tids_unneeded = (*s).rows.is_null() && !(*s).members;
            SiftStatus::Ok
        });
    }
    handled
}
unsafe extern "C" fn zone_offer_cb(
    arg: *mut c_void,
    d: *const CSiftPartDesc,
    zone: *const CSiftF2PartZone,
) -> bool {
    let mut handled = false;
    unsafe {
        pg_global::call(|eb| {
            let s = arg.cast::<CAggScan>();
            if !(*s).minmax_only || (*s).visible_part != d.cast() || !part_whole(&*s) {
                return SiftStatus::Ok;
            }
            for i in 0..((*s).ncols.max(0) as usize) {
                let col = (*s).cols.add(i);
                let buf = ensure_col_buf(s, col, eb);
                sift_pg_base::try_status!(err_status(eb));
                let v = &mut (*col).vec;
                v.data = buf.cast();
                let z = &*zone.add(i);
                *buf.cast::<i64>() = z.min;
                *buf.cast::<i64>().add(1) = z.max;
                v.r#type = SVEC_I64;
                v.valid = ptr::null_mut();
                v.nan = ptr::null();
                v.all_valid = true;
                v.len = 2;
                v.dense = true;
                v.sel = ptr::null_mut();
            }
            (*s).bs.mask.fill(0);
            (*s).bs.mask[0] = 3;
            (*s).bs.n_raw = 2;
            (*s).bs.n_active = 2;
            (*s).bs.all_active = true;
            (*s).bs.has_sel = false;
            sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                op: 3,
                a0: (*s).group,
                b0: ptr::addr_of_mut!((*s).bs).cast(),
                c0: (*s).keyvec.cast(),
                d0: (*s).argvec.cast(),
                e0: ptr::null_mut(),
                n: 0,
                err: eb,
            });
            sift_pg_base::try_status!(err_status(eb));
            (*(*s).stats).rows += (*d).nrows;
            handled = true;
            SiftStatus::Ok
        });
    }
    handled
}
pub unsafe extern "C" fn sift_f2_agg_fold_slice(
    s: *mut CAggScan,
    views: *const CColView,
    score: *const f32,
    tid: *const u64,
    part_gen: u64,
    off: c_int,
    n: c_int,
) {
    unsafe {
        pg_global::call(|eb| {
            if !fold_prepare_impl(FoldPrepareImplArgs {
                s,
                views,
                score,
                tid,
                part_gen,
                off,
                n,
                err: eb,
            }) || err_failed(eb)
            {
                return err_status(eb);
            }
            refuse_nans_impl(s, eb);
            sift_pg_base::try_status!(err_status(eb));
            derive_columns_impl(s, eb);
            sift_pg_base::try_status!(err_status(eb));
            bin_keys_impl(s, ptr::addr_of!((*s).bs), eb);
            sift_pg_base::try_status!(err_status(eb));
            let nact = u64::from((*s).bs.n_active);
            (*(*s).stats).rows += nact;
            let spec = &*(*s).spec;
            if spec.derived_preagg != 0 && part_gen == 0 {
                (*(*s).stats).coverage.inserts += nact;
            }
            if (*s).emit.is_some() && !(*s).scope_member.is_null() {
                sift_agg_scope_emit(
                    spec.scope_weights.cast(),
                    (*s).scope_member.cast(),
                    ptr::addr_of!((*s).bs),
                    (*s).keyvec.cast(),
                    (*s).argvec.cast(),
                    (*s).emit,
                    (*s).emit_arg,
                );
            } else if let Some(emit_fn) = (*s).emit {
                sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                    op: 5,
                    a0: (emit_fn as *mut u8).cast(),
                    b0: (*s).emit_arg,
                    c0: ptr::addr_of_mut!((*s).bs).cast(),
                    d0: (*s).keyvec.cast(),
                    e0: (*s).argvec.cast(),
                    n: 0,
                    err: eb,
                });
            } else if !(*s).pipe.is_null() {
                if !(*s).rows.is_null() {
                    fill_scan_tidvec(s, tid, off as usize, n.max(0) as usize);
                }
                sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                    op: 4,
                    a0: (*s).pipe,
                    b0: (*s).fact.cast(),
                    c0: ptr::addr_of_mut!((*s).bs).cast(),
                    d0: ptr::null_mut(),
                    e0: ptr::null_mut(),
                    n: 0,
                    err: eb,
                });
            } else {
                let cur_cx = mcxt_cur();
                let mut slice = CAggSliceFill {
                    s,
                    views,
                    score,
                    tid,
                    part_gen,
                    off,
                    n,
                    cx: cur_cx,
                };
                if !(*s).rows.is_null() {
                    let _ = sift_rs_agg_rows_update(
                        (*s).rows.cast(),
                        ptr::addr_of!((*s).bs),
                        (*s).keyvec,
                        tid.add(off as usize),
                        eb,
                    );
                    sift_pg_base::try_status!(err_status(eb));
                }
                let has_elide = (*s).batch_filter_all_true != 0 && !(*s).group.is_null();
                if has_elide {
                    sift_agg_group_set_row_prepare(
                        (*s).group.cast(),
                        (fill_elided_slice_cb as *const u8).cast(),
                        ptr::addr_of_mut!(slice).cast(),
                    );
                }
                if !(*s).scope_member.is_null() {
                    sift_agg_scope_fold(
                        spec.scope_weights.cast(),
                        (*s).scope_member.cast(),
                        (*s).group.cast(),
                        ptr::addr_of!((*s).bs),
                        (*s).keyvec.cast(),
                        (*s).argvec.cast(),
                    );
                } else if !(*s).group.is_null() {
                    sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                        op: 3,
                        a0: (*s).group,
                        b0: ptr::addr_of_mut!((*s).bs).cast(),
                        c0: (*s).keyvec.cast(),
                        d0: (*s).argvec.cast(),
                        e0: ptr::null_mut(),
                        n: 0,
                        err: eb,
                    });
                }
                if has_elide {
                    sift_agg_group_set_row_prepare((*s).group.cast(), ptr::null(), ptr::null_mut());
                }
            }
            err_status(eb)
        });
    }
}
pub unsafe extern "C" fn sift_f2_agg_part_dict_offer(
    arg: *mut c_void,
    d: *const CSiftPartDesc,
    dicts: *const CSiftGranuleDict,
) -> bool {
    let mut handled = false;
    unsafe {
        pg_global::call(|eb| {
            let s = arg.cast::<CAggScan>();
            if !(*s).is_table
                && ((*s).visible_part.is_null()
                    || ((*s).shortcuts & SC_DICT) == 0
                    || (*(*s).visible_part.cast::<CSiftPartDesc>()).part_gen != (*d).part_gen)
            {
                return SiftStatus::Ok;
            }
            let nc = (*s).ncols.max(0) as usize;
            if nc > SC_DICT_COLS {
                return SiftStatus::Ok;
            }
            let mut src = [CSiftDictSrc {
                r#gen: 0,
                n: 0,
                off: ptr::null(),
                bytes: ptr::null(),
            }; SC_DICT_COLS];
            let dgen = sift_agg_dict_gen((*s).host, (*d).part_gen);
            for i in 0..nc {
                let ci = &*(*s).cols.add(i);
                let di = &*dicts.add(i);
                if !(col_dict_ok(ci) && (ci.dict_caps & AGG_DCAP_DIST) != 0) || di.off.is_null() {
                    return SiftStatus::Ok;
                }
                src[i] = CSiftDictSrc {
                    r#gen: dgen,
                    n: di.n,
                    off: di.off,
                    bytes: di.bytes.cast(),
                };
                if !group_dist_dict_fits(&src[i]) {
                    return SiftStatus::Ok;
                }
            }
            for i in 0..nc {
                let _ = sift_rs_group_dist_dict_part(
                    (*s).group.cast(),
                    (*(*s).cols.add(i)).attno,
                    &src[i],
                    eb,
                );
                sift_pg_base::try_status!(err_status(eb));
            }
            (*(*s).stats).rows += (*d).nrows;
            handled = true;
            SiftStatus::Ok
        });
    }
    handled
}
pub unsafe fn sift_f2_agg_rows_bound_leaf(s: *const CAggScan) -> c_int {
    if s.is_null() {
        return -1;
    }
    unsafe {
        if (*s).rows.is_null()
            || !(*s).group.is_null()
            || sift_agg_rows_bound((*s).rows.cast()).is_null()
        {
            return -1;
        }
        let pos = (*(*s).spec).topk_item[0].pos as usize;
        let key = *(*s).keyvec.add(pos);
        for i in 0..((*s).ncols.max(0) as usize) {
            let ci = &*(*s).cols.add(i);
            if ptr::addr_of!(ci.vec).cast_mut() == key
                && ci.leaf >= 0
                && (*(*s).defs.add(ci.leaf as usize)).store == SIFT_COLS_INT
            {
                return i as c_int;
            }
        }
        -1
    }
}
pub(crate) unsafe extern "C" fn par_part_ok_cb(arg: *mut c_void, d: *const CSiftPartDesc) -> bool {
    unsafe {
        let s = arg.cast::<CAggScan>();
        !(*s).visible_part.is_null()
            && (*(*s).visible_part.cast::<CSiftPartDesc>()).part_gen == (*d).part_gen
    }
}
pub(crate) unsafe fn pin_begin_impl(
    s: *mut CAggScan,
    index: *mut HostRel,
    first: *const c_int,
    snap: *mut sift_abi::HostSnap,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let nc = (*s).ncols.max(0) as usize;
        let cols = host_alloc_in(
            ptr::null_mut(),
            nc.max(1) * size_of::<CSiftAggPinCol>(),
            4,
            false,
        )
        .cast::<CSiftAggPinCol>();
        if cols.is_null() {
            return ptr::null_mut();
        }
        for i in 0..nc {
            let ci = &*(*s).cols.add(i);
            let col = cols.add(i);
            (*col).leaf = ci.leaf;
            (*col).plain_int = (ci.cls == SAGG_C_I32 || ci.cls == SAGG_C_I64)
                && ci.scale == 0
                && !ci.json
                && ci.attno > 0
                && ci.typid != NUMERICOID;
        }
        sift_pg_scan_preagg_par_open(
            crate::leaf::ops::scan_execution::SiftPgScanPreaggParOpenArgs {
                which: 3,
                spec: (*s).spec.cast(),
                g: (*s).group,
                rows: (*s).pipe,
                stats: (*s).stats.cast(),
                first,
                heap: ptr::null_mut(),
                index,
                snap,
                a0: (par_part_ok_cb as *mut u8).cast(),
                b0: s.cast(),
                c0: cols.cast(),
                n: (*s).ncols,
                err,
            },
        )
    }
}
pub(crate) unsafe fn attach_preagg_gran_sink(
    s: *mut CAggScan,
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) {
    unsafe {
        if !(*s).preagg.is_null() {
            let gran_fn = sift_pg_scan_setup_op(
                6,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                crate::leaf::ops::scan_execution::SiftPgScanSetupOpArgs { n: 0, err },
            );
            sift_f2_scan_set_gran_sink(scan.cast(), gran_fn, (*s).preagg);
        }
    }
}
pub(crate) struct ConfigureScanImplArgs<'a0> {
    pub(crate) s: *mut CAggScan,
    pub(crate) scan: *mut sift_abi::HostIndexScan,
    pub(crate) index: *mut HostRel,
    pub(crate) zones: *const CSiftColPrune,
    pub(crate) nzones: c_int,
    pub(crate) dict_leaves: *mut bool,
    pub(crate) part_sink: *const c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn configure_scan_impl(
    ConfigureScanImplArgs {
        s,
        scan,
        index,
        zones,
        nzones,
        dict_leaves,
        part_sink,
        err,
    }: ConfigureScanImplArgs<'_>,
) {
    unsafe {
        sift_f2_scan_set_scope_router(scan.cast(), (*s).router.cast());
        if !part_sink.is_null() {
            sift_f2_scan_set_part_sink(scan.cast(), part_sink);
        } else {
            sift_f2_scan_set_part_sink(scan.cast(), (part_offer_cb as *const u8).cast());
            sift_f2_scan_set_part_dict_sink(
                scan.cast(),
                (sift_f2_agg_part_dict_offer as *const u8).cast(),
            );
            sift_f2_scan_set_zone_sink(scan.cast(), (zone_offer_cb as *const u8).cast());
        }
        let dl = if dict_leaves.is_null() {
            sift_f2_agg_dict_leaves(s)
        } else {
            dict_leaves
        };
        sift_f2_scan_set_dict_leaves(scan.cast(), dl);
        sift_f2_scan_set_deferred(scan.cast(), (*s).stat.is_null());
        sift_f2_scan_count_granules(scan.cast(), ptr::addr_of_mut!((*s).grans).cast());
        scan_set_zones_impl(scan, zones, nzones);
        if !(*s).shared_batch {
            scan_set_ext_impl(scan, (*s).spec, index, err);
            if !err_failed(err) {
                let _ = sift_r3_rs_agg_scan_set_dyn(scan, (*s).spec.cast(), index, err);
            }
        }
    }
}
pub unsafe extern "C" fn sift_f2_agg_configure_scan(
    s: *mut CAggScan,
    scan: *mut sift_abi::HostIndexScan,
    index: *mut HostRel,
    zones: *const CSiftColPrune,
    nzones: c_int,
    dict_leaves: *mut bool,
    part_sink: *const c_void,
) {
    unsafe {
        pg_global::call(|eb| {
            configure_scan_impl(ConfigureScanImplArgs {
                s,
                scan,
                index,
                zones,
                nzones,
                dict_leaves,
                part_sink,
                err: eb,
            });
            err_status(eb)
        });
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl23C([*const (); 5]);
unsafe impl Sync for SiftFnTbl23C {}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_23_scan: SiftFnTbl23C = SiftFnTbl23C([
    sift_f2_agg_derive_columns as *const (),
    sift_f2_agg_bin_keys as *const (),
    sift_f2_agg_vet_slice as *const (),
    sift_f2_agg_batch_visible as *const (),
    sift_f2_agg_fold_slice as *const (),
]);
