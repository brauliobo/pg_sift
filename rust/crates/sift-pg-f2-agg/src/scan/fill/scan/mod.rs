use sift_pg_base::pg::frame::global as pg_global;
pub(crate) mod filter;
pub mod morsel;
pub(crate) mod pipe_setup;
pub(crate) mod run;
pub(crate) mod setup;
use super::prepare::{fold_prepare_impl, refuse_nans_impl};
use super::{
    CAggScan, CAggSliceFill, F2ScanBatch, col_dict_ok, ensure_col_buf, fill_scan_tidvec,
    sift_f2_agg_dict_leaves,
};
use crate::common::{call_eb, host_alloc_in, result_to_status};
use crate::preagg::core::sift_agg_dict_gen;
use crate::scan::fetch_part::{
    sift_f2_scan_count_granules, sift_f2_scan_set_deferred, sift_f2_scan_set_dict_leaves,
    sift_f2_scan_set_gran_sink, sift_f2_scan_set_part_dict_sink, sift_f2_scan_set_part_sink,
    sift_f2_scan_set_scope_router, sift_f2_scan_set_zone_sink,
};
use crate::scan::fill::pg_scan::{mcxt_cur, scan_tid_mask, sift_pg_scan_rel_meta};
use crate::scan::fill::scan::filter::fill_elided_slice_cb;
use crate::scan::zones::ext_preds::scan_set_ext_impl;
use crate::scan::zones::{CSiftColPrune, scan_set_zones_impl};
use crate::source::pred::CColView;
use crate::source::qual_dim::sift_r3_rs_agg_scan_set_dyn;
use crate::stats::colstat::{
    colstat_offer_impl, sift_agg_vis_part, sift_agg_vis_part_settled, sift_agg_vis_part_visible,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64, SVEC_I64};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::NUMERICOID;
use sift_abi::{HostRel, SiftStatus};
use sift_f2_agg::scan::plan::{AGG_DCAP_DIST, SC_DICT, copy_vet_slice_mask};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg1_exec_ffi::group_filter_derive::sift_agg_group_set_row_prepare;
use sift_pg_agg_exec::compat::agg1_exec_ffi::win_datebin::sift_datebin_batch;
use sift_pg_agg_exec::compat::execution_kernels::group_dist::{
    CSiftDictSrc, group_dist_dict_fits, sift_rs_group_dist_dict_part,
};
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::{
    sift_agg_rows_bound, sift_rs_agg_rows_update,
};
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_rs_agg_vet_mask;
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftGranuleDict};
use sift_pg_agg_plan::plan::group::driver::sift_agg_group_add_rows;
use sift_pg_agg_plan::plan::scope::scan_weights::{sift_agg_scope_emit, sift_agg_scope_fold};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) use sift_pg_f2_storage::consts::SIFT_PAR_PART_L0_SLAB;
use sift_pg_f2_storage::storage::leaf;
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
pub(crate) unsafe fn derive_columns_impl(s: *mut CAggScan) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        let g = if !sr.pipe.is_null() {
            ptr::null_mut()
        } else if sr.emit.is_none() {
            sr.group
        } else {
            sr.into
        };
        call_eb(|eb| {
            leaf::preaggregate::agg_derive_batch(
                g,
                sr.derived.cast(),
                (&raw mut sr.bs).cast(),
                sr.argvec.cast(),
                sr.nderived,
                eb,
            );
        })?;
        let spec = &*sr.spec;
        if spec.affine {
            let kv0 = opt_slice(sr.keyvec, 1).first().copied().unwrap_or(ptr::null_mut());
            call_eb(|eb| {
                leaf::preaggregate::vx_affine_check(
                    crate::common::host_arg(sr.spec),
                    kv0.cast(),
                    (&raw mut sr.bs).cast(),
                    eb,
                );
            })?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_agg_derive_columns(s: *mut CAggScan) {
    unsafe {
        pg_global::call(|eb| result_to_status(eb, derive_columns_impl(s)));
    }
}
pub(crate) unsafe fn bin_keys_impl(
    s: *mut CAggScan,
    bs: *const CSiftBatchSel,
) -> Result<(), SiftError> {
    unsafe {
        let (sr, bsr) = (&*s, &*bs);
        for b in opt_slice_mut(sr.bins, sr.nbins.max(0) as usize) {
            let mut err_row = 0u32;
            if bsr.n_active > 0 {
                let rc = sift_datebin_batch(b.bin.as_ptr().cast(), bs, b.src, b.out, &mut err_row);
                if rc != 0 {
                    call_eb(|eb| leaf::preaggregate::datebin_raise(rc as c_int, eb))?;
                }
            }
            b.vec = *b.src;
            b.vec.data = b.out.cast();
            b.vec.r#type = SVEC_I64;
            if bsr.n_active == 0 {
                b.vec.valid = b.nulls;
                b.vec.all_valid = false;
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_agg_bin_keys(s: *mut CAggScan, bs: *const CSiftBatchSel) {
    unsafe {
        pg_global::call(|eb| result_to_status(eb, bin_keys_impl(s, bs)));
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
            let res = (|| -> Result<(), SiftError> {
                let sr = &mut *s;
                sift_agg_vis_part((&raw mut sr.vis).cast(), part);
                let off_u = off.max(0) as usize;
                let nu = n.max(0) as usize;
                let lsl = opt_slice(live, (off_u + nu).div_ceil(64));
                copy_vet_slice_mask(lsl, off_u, nu, &mut sr.bs.mask);
                let bs = &raw mut sr.bs;
                let spec = &*sr.spec;
                if spec.tid_range {
                    let tk = scan_tid_mask(
                        (&raw mut sr.vet).cast(),
                        spec.tid_lo,
                        spec.tid_hi,
                        tid,
                        off,
                        n,
                        bs.cast(),
                    )?;
                    if tk == 0 {
                        kept = 0;
                        return Ok(());
                    }
                }
                sift_pg_base::pg::error::pg_try(|e| {
                    sift_rs_agg_vet_mask(
                        sift_pg_agg_exec::compat::execution_kernels::vet::SiftRsAggVetMaskArgs {
                            v: &raw mut sr.vet,
                            tid,
                            off,
                            why,
                            n,
                            bs,
                            active_out: &mut kept,
                            err: e,
                        },
                    )
                })
            })();
            result_to_status(eb, res)
        });
    }
    kept
}
pub unsafe extern "C" fn sift_f2_agg_batch_visible(
    s: *const CAggScan,
    b: *const F2ScanBatch,
) -> bool {
    unsafe {
        let sr = &*s;
        if sr.vet.heap.is_null() {
            return true;
        }
        if let Some(br) = b.as_ref() {
            if (br.batch_flags & super::abi::SIFT_BATCH_HAS_COL_DELTA) != 0 {
                return !br.part.is_null()
                    && sift_agg_vis_part_settled(ptr::addr_of!(sr.vet).cast(), br.part.cast());
            }
            return sr.all_visible || (!br.part.is_null() && br.part == sr.visible_part);
        }
        sr.all_visible
    }
}
pub(crate) unsafe fn part_visible(s: *mut CAggScan, d: *const c_void) -> bool {
    unsafe {
        let sr = &mut *s;
        sift_agg_vis_part_visible(
            (&raw mut sr.vis).cast(),
            (&raw mut sr.vet).cast(),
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
            let res = (|| -> Result<(), SiftError> {
                let s = arg.cast::<CAggScan>();
                let sr = &mut *s;
                *tids_unneeded = false;
                call_eb(|e| leaf::preaggregate::agg_test_wait(e))?;
                sr.visible_part = if part_visible(s, d.cast()) {
                    d.cast()
                } else {
                    ptr::null()
                };
                let spec = &*sr.spec;
                if spec.tid_range || !spec.cpu_rows.is_null() {
                    return Ok(());
                }
                countable &= part_whole(sr);
                if countable {
                    let meta = sift_pg_scan_rel_meta(sr.host.cast(), false)?;
                    let mut ok = !sr.visible_part.is_null();
                    sift_pg_base::pg::error::pg_try(|e| {
                        leaf::preaggregate::agg_preagg_try_part(
                            sr.preagg,
                            crate::common::host_arg(d),
                            crate::common::host_arg(meta.schema),
                            &mut ok,
                            e,
                        )
                    })?;
                    if ok {
                        handled = true;
                        return Ok(());
                    }
                }
                if sr.visible_part.is_null() {
                    return Ok(());
                }
                let dr = &*d;
                if countable && sr.count_only {
                    sift_agg_group_add_rows(sr.group.cast(), dr.nrows);
                    (&mut *sr.stats).rows += dr.nrows;
                    handled = true;
                    return Ok(());
                }
                if !sr.stat.is_null() && colstat_offer_impl(sr.stat.cast(), d.cast(), countable) {
                    (&mut *sr.stats).rows += dr.nrows;
                    handled = true;
                    return Ok(());
                }
                *tids_unneeded = sr.rows.is_null() && !sr.members;
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
    handled
}
unsafe extern "C" fn zone_offer_cb(
    arg: *mut c_void,
    d: *const CSiftPartDesc,
    zone: *const CSiftF2PartZone,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        let mut handled = false;
        unsafe {
            pg_global::call(|eb| {
                let res = (|| -> Result<(), SiftError> {
                    let s = arg.cast::<CAggScan>();
                    let sr = &mut *s;
                    if !sr.minmax_only || sr.visible_part != d.cast() || !part_whole(sr) {
                        return Ok(());
                    }
                    let dr = &*d;
                    let zones = opt_slice(zone, sr.ncols.max(0) as usize);
                    for (i, z) in zones.iter().enumerate() {
                        let col = sr.cols.add(i);
                        let buf = call_eb(|e| ensure_col_buf(s, col, &mut *e))?;
                        let v = &mut (&mut *col).vec;
                        v.data = buf.cast();
                        ptr::write_unaligned(buf.cast::<i64>(), z.min);
                        ptr::write_unaligned(buf.cast::<i64>().add(1), z.max);
                        v.r#type = SVEC_I64;
                        v.valid = ptr::null_mut();
                        v.nan = ptr::null();
                        v.all_valid = true;
                        v.len = 2;
                        v.dense = true;
                        v.sel = ptr::null_mut();
                    }
                    sr.bs.mask.fill(0);
                    sr.bs.mask[0] = 3;
                    sr.bs.n_raw = 2;
                    sr.bs.n_active = 2;
                    sr.bs.all_active = true;
                    sr.bs.has_sel = false;
                    call_eb(|e| {
                        leaf::preaggregate::agg_group_update(
                            sr.group,
                            (&raw mut sr.bs).cast(),
                            sr.keyvec.cast(),
                            sr.argvec.cast(),
                            e,
                        );
                    })?;
                    (&mut *sr.stats).rows += dr.nrows;
                    handled = true;
                    Ok(())
                })();
                result_to_status(eb, res)
            });
        }
        handled
    })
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
            let res = (|| -> Result<(), SiftError> {
                if !fold_prepare_impl(s, views, score, tid, part_gen, off, n)? {
                    return Ok(());
                }
                refuse_nans_impl(s)?;
                derive_columns_impl(s)?;
                let sr = &mut *s;
                let bs_ptr = &raw mut sr.bs;
                bin_keys_impl(s, bs_ptr)?;
                let nact = u64::from(sr.bs.n_active);
                let spec = &*sr.spec;
                {
                    let st = &mut *sr.stats;
                    st.rows += nact;
                    if spec.derived_preagg != 0 && part_gen == 0 {
                        st.coverage.inserts += nact;
                    }
                }
                if sr.emit.is_some() && !sr.scope_member.is_null() {
                    sift_agg_scope_emit(
                        spec.scope_weights.cast(),
                        sr.scope_member.cast(),
                        bs_ptr,
                        sr.keyvec.cast(),
                        sr.argvec.cast(),
                        sr.emit,
                        sr.emit_arg,
                    );
                } else if let Some(emit_fn) = sr.emit {
                    call_eb(|e| {
                        leaf::preaggregate::sift_agg_batch_fn(
                            (emit_fn as *mut u8).cast(),
                            sr.emit_arg,
                            bs_ptr.cast(),
                            sr.keyvec.cast(),
                            sr.argvec.cast(),
                            e,
                        );
                    })?;
                } else if !sr.pipe.is_null() {
                    if !sr.rows.is_null() {
                        fill_scan_tidvec(s, tid, off as usize, n.max(0) as usize);
                    }
                    call_eb(|e| {
                        leaf::preaggregate::agg_pipe_run(sr.pipe, sr.fact.cast(), bs_ptr.cast(), e);
                    })?;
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
                    if !sr.rows.is_null() {
                        sift_rs_agg_rows_update(
                            sr.rows.cast(),
                            bs_ptr,
                            sr.keyvec,
                            tid.add(off as usize),
                        )?;
                    }
                    let has_elide = sr.batch_filter_all_true != 0 && !sr.group.is_null();
                    if has_elide {
                        sift_agg_group_set_row_prepare(
                            sr.group.cast(),
                            (fill_elided_slice_cb as *const u8).cast(),
                            (&raw mut slice).cast(),
                        );
                    }
                    let upd_res = if !sr.scope_member.is_null() {
                        sift_agg_scope_fold(
                            spec.scope_weights.cast(),
                            sr.scope_member.cast(),
                            sr.group.cast(),
                            bs_ptr,
                            sr.keyvec.cast(),
                            sr.argvec.cast(),
                        );
                        Ok(())
                    } else if !sr.group.is_null() {
                        call_eb(|e| {
                            leaf::preaggregate::agg_group_update(
                                sr.group,
                                bs_ptr.cast(),
                                sr.keyvec.cast(),
                                sr.argvec.cast(),
                                e,
                            );
                        })
                    } else {
                        Ok(())
                    };
                    if has_elide {
                        sift_agg_group_set_row_prepare(
                            sr.group.cast(),
                            ptr::null(),
                            ptr::null_mut(),
                        );
                    }
                    upd_res?;
                }
                Ok(())
            })();
            result_to_status(eb, res)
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
            let (sr, dr) = (&*arg.cast::<CAggScan>(), &*d);
            if !sr.is_table
                && ((sr.shortcuts & SC_DICT) == 0
                    || !sr
                        .visible_part
                        .cast::<CSiftPartDesc>()
                        .as_ref()
                        .is_some_and(|vp| vp.part_gen == dr.part_gen))
            {
                return SiftStatus::Ok;
            }
            let cols = sr.columns();
            let nc = cols.len();
            if nc > SC_DICT_COLS {
                return SiftStatus::Ok;
            }
            let mut src = [CSiftDictSrc {
                r#gen: 0,
                n: 0,
                off: ptr::null(),
                bytes: ptr::null(),
            }; SC_DICT_COLS];
            let dgen = sift_agg_dict_gen(sr.host, dr.part_gen);
            for (i, (ci, di)) in cols.iter().zip(opt_slice(dicts, nc)).enumerate() {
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
            for (ci, s_i) in cols.iter().zip(&src[..nc]) {
                if let Err(e) = sift_rs_group_dist_dict_part(sr.group.cast(), ci.attno, s_i) {
                    return crate::guard::write_error(eb, &e);
                }
            }
            (&mut *sr.stats).rows += dr.nrows;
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
        let sr = &*s;
        if sr.rows.is_null()
            || !sr.group.is_null()
            || sift_agg_rows_bound(sr.rows.cast()).is_null()
        {
            return -1;
        }
        let pos = (&*sr.spec).topk_item[0].pos as usize;
        let Some(&key) = opt_slice(sr.keyvec, pos + 1).last() else {
            return -1;
        };
        for (i, ci) in sr.columns().iter().enumerate() {
            if ptr::addr_of!(ci.vec).cast_mut() == key
                && ci.leaf >= 0
                && opt_slice(sr.defs, (ci.leaf as usize) + 1)
                    .last()
                    .is_some_and(|d| d.store == SIFT_COLS_INT)
            {
                return i as c_int;
            }
        }
        -1
    }
}
pub(crate) unsafe extern "C" fn par_part_ok_cb(arg: *mut c_void, d: *const CSiftPartDesc) -> bool {
    unsafe {
        let (sr, dr) = (&*arg.cast::<CAggScan>(), &*d);
        sr.visible_part
            .cast::<CSiftPartDesc>()
            .as_ref()
            .is_some_and(|vp| vp.part_gen == dr.part_gen)
    }
}
pub(crate) unsafe fn pin_begin_impl(
    s: *mut CAggScan,
    index: *mut HostRel,
    first: *const c_int,
    snap: *mut sift_abi::HostSnap,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let sr = &*s;
        let nc = sr.ncols.max(0) as usize;
        let cols = host_alloc_in(
            ptr::null_mut(),
            nc.max(1) * size_of::<CSiftAggPinCol>(),
            4,
            false,
        )
        .cast::<CSiftAggPinCol>();
        if cols.is_null() {
            return Ok(ptr::null_mut());
        }
        for (ci, col) in sr.columns().iter().zip(opt_slice_mut(cols, nc)) {
            col.leaf = ci.leaf;
            col.plain_int = (ci.cls == SAGG_C_I32 || ci.cls == SAGG_C_I64)
                && ci.scale == 0
                && !ci.json
                && ci.attno > 0
                && ci.typid != NUMERICOID;
        }
        let mut pin: *mut c_void = crate::common::host_arg(sr.spec);
        sift_pg_base::pg::error::pg_try(|eb| {
            leaf::preaggregate::agg_pin_begin(
                &mut pin,
                sr.group.cast(),
                sr.pipe.cast(),
                sr.stats.cast(),
                first,
                index,
                snap,
                (par_part_ok_cb as *mut u8).cast(),
                s.cast(),
                cols.cast(),
                sr.ncols,
                eb,
            )
        })?;
        Ok(pin)
    }
}
pub(crate) unsafe fn attach_preagg_gran_sink(
    s: *mut CAggScan,
    scan: *mut sift_abi::HostIndexScan,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &*s;
        if !sr.preagg.is_null() {
            let mut gran_fn = ptr::null_mut();
            sift_pg_base::pg::error::pg_try(|eb| {
                leaf::preaggregate::agg_preagg_try_granule(&mut gran_fn, 0, eb)
            })?;
            sift_f2_scan_set_gran_sink(scan.cast(), gran_fn, sr.preagg);
        }
        Ok(())
    }
}
pub(crate) unsafe fn configure_scan_impl(
    s: *mut CAggScan,
    scan: *mut sift_abi::HostIndexScan,
    index: *mut HostRel,
    zones: *const CSiftColPrune,
    nzones: c_int,
    dict_leaves: *mut bool,
    part_sink: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        sift_f2_scan_set_scope_router(scan.cast(), sr.router.cast());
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
        sift_f2_scan_set_deferred(scan.cast(), sr.stat.is_null());
        sift_f2_scan_count_granules(scan.cast(), (&raw mut sr.grans).cast());
        scan_set_zones_impl(scan, zones, nzones);
        if !sr.shared_batch {
            scan_set_ext_impl(scan, sr.spec, index)?;
            call_eb(|eb| sift_r3_rs_agg_scan_set_dyn(scan, sr.spec.cast(), index, &mut *eb))?;
        }
        Ok(())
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
            result_to_status(
                eb,
                configure_scan_impl(s, scan, index, zones, nzones, dict_leaves, part_sink),
            )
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
