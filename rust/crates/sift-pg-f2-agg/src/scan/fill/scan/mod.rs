use crate::scan::fill::opt_ptr;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::alloc_typed;
pub(crate) mod filter;
pub mod morsel;
pub(crate) mod pipe_setup;
pub(crate) mod run;
pub(crate) mod setup;
use super::prepare::{fold_prepare_impl, refuse_nans_impl};
use super::{
    CAggScan, CAggSliceFill, F2ScanBatch, col_dict_ok, ensure_col_buf, fill_scan_tidvec, sift_f2_agg_dict_leaves,
};
use crate::common::{call_eb, result_to_status};
use crate::preagg::core::sift_agg_dict_gen;
use crate::scan::fill::pg_scan::{mcxt_cur, scan_tid_mask, sift_pg_scan_rel_meta};
use crate::scan::fill::scan::filter::fill_elided_slice_cb;
use crate::scan::layout::scan_state;
use crate::scan::zones::CSiftColPrune;
use crate::scan::zones::ext_preds::scan_set_ext_impl;
use crate::source::pred::CColView;
use crate::source::qual_dim::sift_r3_rs_agg_scan_set_dyn;
use crate::stats::colstat::colstat_offer_impl;
use crate::stats::vis::{part_settled, part_visible};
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
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::{sift_agg_rows_bound, sift_rs_agg_rows_update};
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_rs_agg_vet_mask;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftGranuleDict};
use sift_pg_agg_plan::plan::group::driver::sift_agg_group_add_rows;
use sift_pg_agg_plan::plan::scope::scan_weights::{sift_agg_scope_emit, sift_agg_scope_fold};
use sift_pg_base::abi::CSiftPartDesc;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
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
pub(crate) const fn part_whole(s: &CAggScan<'_>) -> bool {
    let spec = s.spec;
    s.scope_member.is_null() && s.router.is_none() && spec.cpu_rows.is_null() && !spec.tid_range
}
pub(crate) unsafe fn derive_columns_impl(sr: &mut CAggScan<'_>) -> Result<(), SiftError> {
    unsafe {
        let g = if !sr.pipe.is_null() {
            ptr::null_mut()
        } else if sr.emit.is_none() {
            opt_ptr(sr.group)
        } else {
            opt_ptr(sr.into)
        };
        call_eb(|eb| {
            leaf::preaggregate::agg_derive_batch(
                g.cast(),
                sr.derived.slot(0).cast(),
                (&raw mut sr.bs).cast(),
                sr.argvec.slot(0).cast(),
                sr.derived.count(),
                eb,
            );
        })?;
        let spec = &*sr.spec;
        if spec.affine {
            let kv0 = sr.keyvec.first().copied().unwrap_or(ptr::null_mut());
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
pub unsafe extern "C" fn sift_f2_agg_derive_columns(s: *mut CAggScan<'_>) {
    unsafe {
        pg_global::call(|eb| result_to_status(eb, derive_columns_impl(&mut *s)));
    }
}
pub(crate) unsafe fn bin_keys_impl(sr: &mut CAggScan<'_>, bsr: &CSiftBatchSel) -> Result<(), SiftError> {
    unsafe {
        let bs = ptr::from_ref(bsr);
        for b in &mut *sr.bins {
            let mut err_row = 0u32;
            if bsr.n_active > 0 {
                let rc = sift_datebin_batch(b.bin.as_ptr().cast(), bs, b.src, b.out, &mut err_row);
                if rc != 0 {
                    call_eb(|eb| leaf::preaggregate::datebin_raise(rc as c_int, eb))?;
                }
            }
            let mut parts = (*b.src).parts();
            parts.data = b.out.cast();
            parts.r#type = SVEC_I64;
            if bsr.n_active == 0 {
                parts.valid = b.nulls;
                parts.all_valid = false;
            }
            b.vec = sift_pg_agg_exec::CSiftVec::from_parts(parts)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_agg_bin_keys(s: *mut CAggScan<'_>, bs: *const CSiftBatchSel) {
    unsafe {
        pg_global::call(|eb| result_to_status(eb, bin_keys_impl(&mut *s, &*bs)));
    }
}
pub unsafe extern "C" fn sift_f2_agg_vet_slice(
    s: *mut CAggScan<'_>,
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
                sr.vis.turn_to(part.as_ref())?;
                let off_u = off.max(0) as usize;
                let nu = n.max(0) as usize;
                let lsl = opt_slice(live, (off_u + nu).div_ceil(64));
                copy_vet_slice_mask(lsl, off_u, nu, &mut sr.bs.mask);
                let bs = &raw mut sr.bs;
                let spec = &*sr.spec;
                if spec.tid_range {
                    let tk = scan_tid_mask((&raw mut sr.vet).cast(), spec.tid_lo, spec.tid_hi, tid, off, n, bs.cast())?;
                    if tk == 0 {
                        kept = 0;
                        return Ok(());
                    }
                }
                let tids = sift_pg_base::guard::opt_slice(tid, (off + n).max(0) as usize);
                kept = sift_rs_agg_vet_mask(&mut sr.vet, tids, off, why, n, &mut *bs)?;
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
    kept
}
pub unsafe extern "C" fn sift_f2_agg_batch_visible(s: *const CAggScan<'_>, b: *const F2ScanBatch) -> bool {
    unsafe {
        let sr = &*s;
        if sr.vet.heap.is_null() {
            return true;
        }
        if let Some(br) = b.as_ref() {
            if (br.batch_flags & super::abi::SIFT_BATCH_HAS_COL_DELTA) != 0 {
                return part_settled(&sr.vet, br.part.cast::<CSiftPartDesc>().as_ref());
            }
            return sr.all_visible || (!br.part.is_null() && br.part == sr.visible_part);
        }
        sr.all_visible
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
                let s = arg.cast::<CAggScan<'_>>();
                let sr = &mut *s;
                *tids_unneeded = false;
                call_eb(|e| leaf::preaggregate::agg_test_wait(e))?;
                sr.visible_part = if part_visible(&mut sr.vis, &sr.vet, d.cast::<CSiftPartDesc>().as_ref())? {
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
                    let meta = sift_pg_scan_rel_meta(opt_ptr(sr.host).cast(), false)?;
                    let mut ok = !sr.visible_part.is_null();
                    sift_pg_base::pg::error::pg_try(|e| {
                        leaf::preaggregate::agg_preagg_try_part(
                            opt_ptr(sr.preagg).cast(),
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
                    sift_agg_group_add_rows(opt_ptr(sr.group).cast(), dr.nrows);
                    (&mut *sr.stats).rows += dr.nrows;
                    handled = true;
                    return Ok(());
                }
                if let Some(stat) = sr.stat.as_deref_mut()
                    && colstat_offer_impl(stat, &*d.cast(), countable)?
                {
                    (&mut *sr.stats).rows += dr.nrows;
                    handled = true;
                    return Ok(());
                }
                *tids_unneeded = sr.rows.is_none() && !sr.members;
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
    handled
}
unsafe extern "C" fn zone_offer_cb(arg: *mut c_void, d: *const CSiftPartDesc, zone: *const CSiftF2PartZone) -> bool {
    let mut handled = false;
    unsafe {
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let s = arg.cast::<CAggScan<'_>>();
                let sr = &mut *s;
                if !sr.minmax_only || sr.visible_part != d.cast() || !part_whole(sr) {
                    return Ok(());
                }
                let dr = &*d;
                let zones = opt_slice(zone, sr.cols.len());
                let cx = sr.cx_ptr();
                for (col, z) in sr.cols.iter_mut().zip(zones) {
                    let buf = ensure_col_buf(McxtRef::from_raw(cx), col)?;
                    let v = &mut col.vec;
                    ptr::write_unaligned(buf.cast::<i64>(), z.min);
                    ptr::write_unaligned(buf.cast::<i64>().add(1), z.max);
                    *v = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                        data: buf.cast(),
                        r#type: SVEC_I64,
                        valid: ptr::null_mut(),
                        nan: ptr::null(),
                        all_valid: true,
                        len: 2,
                        dense: true,
                        sel: ptr::null_mut(),
                        ..v.parts()
                    })?;
                }
                sr.bs.mask.fill(0);
                sr.bs.mask[0] = 3;
                sr.bs.n_raw = 2;
                sr.bs.n_active = 2;
                sr.bs.all_active = true;
                sr.bs.has_sel = false;
                call_eb(|e| {
                    leaf::preaggregate::agg_group_update(
                        opt_ptr(sr.group).cast(),
                        (&raw mut sr.bs).cast(),
                        sr.keyvec.slot(0).cast(),
                        sr.argvec.slot(0).cast(),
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
}
pub unsafe extern "C" fn sift_f2_agg_fold_slice(
    s: *mut CAggScan<'_>,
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
                let Some(sr) = s.as_mut() else {
                    return Ok(());
                };
                let views = sr.columns(views);
                if !fold_prepare_impl(sr, views, score, tid, part_gen, off, n)? {
                    return Ok(());
                }
                refuse_nans_impl(sr)?;
                derive_columns_impl(sr)?;
                let bs_copy = sr.bs;
                bin_keys_impl(sr, &bs_copy)?;
                let bs_ptr = &raw mut sr.bs;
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
                        spec.scope_weights,
                        sr.scope_member.cast(),
                        bs_ptr,
                        sr.keyvec.slot(0).cast(),
                        sr.argvec.slot(0).cast(),
                        sr.emit,
                        sr.emit_arg,
                    );
                } else if let Some(emit_fn) = sr.emit {
                    call_eb(|e| {
                        leaf::preaggregate::sift_agg_batch_fn(
                            (emit_fn as *mut u8).cast(),
                            sr.emit_arg,
                            bs_ptr.cast(),
                            sr.keyvec.slot(0).cast(),
                            sr.argvec.slot(0).cast(),
                            e,
                        );
                    })?;
                } else if !sr.pipe.is_null() {
                    if sr.rows.is_some() {
                        fill_scan_tidvec(sr, tid, off as usize, n.max(0) as usize)?;
                    }
                    let bs_ptr = &raw mut sr.bs;
                    call_eb(|e| {
                        leaf::preaggregate::agg_pipe_run(sr.pipe, sr.fact.slot(0).cast(), bs_ptr.cast(), e);
                    })?;
                } else {
                    if sr.rows.is_some() {
                        sift_rs_agg_rows_update(
                            &mut *opt_ptr(sr.rows).cast(),
                            &sr.bs,
                            opt_slice(sr.keyvec.slot(0).cast(), spec.keys.len()),
                            opt_slice(tid.add(off as usize), sr.bs.n_raw as usize),
                        )?;
                    }
                    let Some(group) = sr.group else {
                        return Ok(());
                    };
                    let cur_cx = mcxt_cur();
                    let mut slice = CAggSliceFill { s, views, score, tid, part_gen, off, n, cx: cur_cx };
                    let has_elide = sr.batch_filter_all_true != 0;
                    if has_elide {
                        sift_agg_group_set_row_prepare(
                            &mut *ptr::from_ref(group).cast_mut().cast(),
                            (fill_elided_slice_cb as *const u8).cast(),
                            (&raw mut slice).cast(),
                        );
                    }
                    let upd_res = if !sr.scope_member.is_null() {
                        sift_agg_scope_fold(
                            spec.scope_weights,
                            sr.scope_member.cast(),
                            ptr::from_ref(group).cast_mut().cast(),
                            bs_ptr,
                            sr.keyvec.slot(0).cast(),
                            sr.argvec.slot(0).cast(),
                        );
                        Ok(())
                    } else {
                        call_eb(|e| {
                            leaf::preaggregate::agg_group_update(
                                ptr::from_ref(group).cast_mut(),
                                bs_ptr.cast(),
                                sr.keyvec.slot(0).cast(),
                                sr.argvec.slot(0).cast(),
                                e,
                            );
                        })
                    };
                    if has_elide {
                        sift_agg_group_set_row_prepare(&mut *ptr::from_ref(group).cast_mut().cast(), ptr::null(), ptr::null_mut());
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
            let (sr, dr) = (&*arg.cast::<CAggScan<'_>>(), &*d);
            if !sr.is_table
                && ((sr.shortcuts & SC_DICT) == 0
                    || !sr.visible_part.cast::<CSiftPartDesc>().as_ref().is_some_and(|vp| vp.part_gen == dr.part_gen))
            {
                return SiftStatus::Ok;
            }
            let cols = &*sr.cols;
            let nc = cols.len();
            if nc > SC_DICT_COLS {
                return SiftStatus::Ok;
            }
            let mut src = [CSiftDictSrc { r#gen: 0, n: 0, off: ptr::null(), bytes: ptr::null() }; SC_DICT_COLS];
            let dgen = sift_agg_dict_gen(sr.host, dr.part_gen);
            for (i, (ci, di)) in cols.iter().zip(opt_slice(dicts, nc)).enumerate() {
                if !(col_dict_ok(ci) && (ci.dict_caps & AGG_DCAP_DIST) != 0) || di.off.is_null() {
                    return SiftStatus::Ok;
                }
                src[i] = CSiftDictSrc { r#gen: dgen, n: di.n, off: di.off, bytes: di.bytes.cast() };
                if !group_dist_dict_fits(&src[i]) {
                    return SiftStatus::Ok;
                }
            }
            for (ci, s_i) in cols.iter().zip(&src[..nc]) {
                if let Err(e) = sift_rs_group_dist_dict_part(&mut *opt_ptr(sr.group).cast(), ci.attno, s_i) {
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
pub unsafe fn sift_f2_agg_rows_bound_leaf(s: *const CAggScan<'_>) -> c_int {
    if s.is_null() {
        return -1;
    }
    unsafe {
        let sr = &*s;
        if sr.rows.is_none()
            || sr.group.is_some()
            || sift_agg_rows_bound(sift_pg_base::pg::borrow::PgRef::from_raw(opt_ptr(sr.rows).cast())).is_none()
        {
            return -1;
        }
        let pos = (&*sr.spec).topk_item[0].pos as usize;
        let Some(&key) = sr.keyvec.get(pos) else {
            return -1;
        };
        for (i, ci) in sr.cols.iter().enumerate() {
            if ptr::addr_of!(ci.vec).cast_mut() == key
                && ci.leaf >= 0
                && sr.schema.def(ci.leaf).is_some_and(|d| d.store == SIFT_COLS_INT)
            {
                return i as c_int;
            }
        }
        -1
    }
}
pub(crate) unsafe extern "C" fn par_part_ok_cb(arg: *mut c_void, d: *const CSiftPartDesc) -> bool {
    unsafe {
        let (sr, dr) = (&*arg.cast::<CAggScan<'_>>(), &*d);
        sr.visible_part.cast::<CSiftPartDesc>().as_ref().is_some_and(|vp| vp.part_gen == dr.part_gen)
    }
}
pub(crate) unsafe fn pin_begin_impl(
    sr: &mut CAggScan<'_>,
    index: &HostRel,
    first: *const c_int,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let nc = sr.cols.len();
        let cols = alloc_typed::<CSiftAggPinCol>(nc.max(1), false)?;

        for (ci, col) in sr.cols.iter().zip(opt_slice_mut(cols, nc)) {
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
                opt_ptr(sr.group).cast(),
                sr.pipe.cast(),
                sr.stats.cast(),
                first,
                index.as_ptr(),
                snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
                (par_part_ok_cb as *mut u8).cast(),
                ptr::from_mut(sr).cast(),
                cols.cast(),
                sr.cols.count(),
                eb,
            )
        })?;
        Ok(pin)
    }
}
pub(crate) unsafe fn attach_preagg_gran_sink(
    sr: &CAggScan<'_>,
    scan: &sift_abi::HostIndexScan,
) -> Result<(), SiftError> {
    unsafe {
        if sr.preagg.is_some() {
            let mut gran_fn = ptr::null_mut();
            sift_pg_base::pg::error::pg_try(|eb| leaf::preaggregate::agg_preagg_try_granule(&mut gran_fn, 0, eb))?;
            let state = scan_state(&*scan);
            state.gran_sink.set(gran_fn);
            state.gran_arg.set(opt_ptr(sr.preagg).cast());
        }
        Ok(())
    }
}
pub(crate) unsafe fn configure_scan_impl(
    sr: &mut CAggScan<'_>,
    scan: &sift_abi::HostIndexScan,
    index: &HostRel,
    zones: *const CSiftColPrune,
    nzones: c_int,
    dict_leaves: *mut bool,
    part_sink: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let state = scan_state(&*scan);
        state.router.set(opt_ptr(sr.router).cast());
        if !part_sink.is_null() {
            state.part_sink.set(part_sink);
        } else {
            state.part_sink.set((part_offer_cb as *const u8).cast());
            state.part_dict_sink.set((sift_f2_agg_part_dict_offer as *const u8).cast());
            state.zone_sink.set((zone_offer_cb as *const u8).cast());
        }
        state.sink_dict.set(if dict_leaves.is_null() { sift_f2_agg_dict_leaves(sr)? } else { dict_leaves });
        state.sink_deferred.set(sr.stat.is_none());
        state.grans.set(&raw mut sr.grans);
        state.zones.set(zones);
        state.nzones.set(nzones);
        if !sr.shared_batch {
            scan_set_ext_impl(scan, &*sr.spec, index)?;
            sift_r3_rs_agg_scan_set_dyn(scan, &*core::ptr::from_ref(sr.spec).cast(), index)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_agg_configure_scan(
    s: Option<&mut CAggScan<'_>>,
    scan: &sift_abi::HostIndexScan,
    index: &HostRel,
    zones: *const CSiftColPrune,
    nzones: c_int,
    dict_leaves: *mut bool,
    part_sink: *const c_void,
) {
    unsafe {
        let Some(sr) = s else {
            return;
        };
        pg_global::call(|eb| {
            result_to_status(eb, configure_scan_impl(sr, scan, index, zones, nzones, dict_leaves, part_sink))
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
