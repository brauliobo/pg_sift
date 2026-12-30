use crate::f2::consts::SIFT_PAG_ENUM_SLOTS;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::host::sift_dset_filter_pick;
use crate::scope::store::cfg::maps::{
    sift_f2s_kept, sift_f2s_measure_cuts, sift_f2s_measure_option,
};
use crate::scope::store::cfg::structs::{
    CBuildSharedCodecs, CF2Store, CScopeCfgFull, sift_pg_def_map_key, sift_pg_part_dict_load,
    sift_pg_slot_leaf_exact, sift_pg_slot_phys_direct,
};
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::list::meas_exec::{
    CSiftScopeListMeasures, ListColMetaFfi, ListP1ColFfi, sift_rs_f2b_list_entry_mask,
    sift_rs_f2b_list_reads, sift_rs_f2b_list_value_leaf, sift_rs_f2b_lists_buckets_match,
    sift_rs_f2b_lists_from_p1, sift_rs_f2b_lists_infer, sift_rs_f2b_lists_possible,
    sift_rs_f2b_lists_validate_bind,
};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::over::core::CSiftMeasMask;
pub(crate) use crate::scope::store::pg::sift_pg_w4_cursor_part;
use crate::scope::store::pg::sift_pg_w4_granule_elems;
pub(crate) use crate::scope::store::pg::{
    sift_pg_w4_granule_tags, sift_pg_w4_path_granule_exact, sift_pg_w4_slot_exc,
};
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::shared::SiftMeasMaskC;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
/// Exact C ABI mirror of `SiftScopeRows` (2392 bytes).
#[repr(C)]
pub(crate) struct CScopeRows {
    pub n: u32,
    pub _pad0: [u8; 36],
    pub dim: [*mut i64; 8],
    pub meas: [*mut c_void; 128],
    pub meas_null: [*mut u8; 128],
    pub _tail: [u8; 240],
}
pub(crate) use crate::f2::scope::store::types::{CScopeCursor, CScopeInput};
pub(crate) use crate::scope::store::abi::CScopeLeafStats;
/// Exact C ABI mirror of `SiftVariantExcSummary` (16 bytes).
pub(crate) use crate::shared::CVariantExcSummary;
const _: () = {
    assert!(size_of::<CScopeRows>() == 2392);
    assert!(offset_of!(CScopeRows, dim) == 40);
    assert!(offset_of!(CScopeRows, meas) == 104);
    assert!(offset_of!(CScopeRows, meas_null) == 1128);
    assert!(size_of::<CVariantExcSummary>() == 16);
    assert!(offset_of!(CVariantExcSummary, col) == 4);
    #[cfg(feature = "testing")]
    assert!(size_of::<CScopeCursor>() == 232);
    #[cfg(not(feature = "testing"))]
    assert!(size_of::<CScopeCursor>() == 216);
    assert!(offset_of!(CScopeCursor, store) == 40);
    assert!(offset_of!(CScopeCursor, stats) == 80);
    #[cfg(feature = "testing")]
    assert!(offset_of!(CScopeCursor, samples) == 176);
    assert!(offset_of!(CScopeInput, nparts) == 3988);
    assert!(offset_of!(CScopeInput, granules) == 3992);
    assert!(size_of::<CScopeLeafStats>() == 64);
    assert!(offset_of!(CScopeLeafStats, min) == 40);
    assert!(offset_of!(CScopeLeafStats, range) == 58);
    assert!(offset_of!(CScopeLeafStats, inexact) == 60);
};
unsafe fn build_col_metas(store: &CF2Store, cfg: *const CScopeCfgFull) -> Vec<ListColMetaFfi> {
    unsafe {
        let ncols = store.ncols.max(0) as usize;
        let mut cols = vec![ListColMetaFfi::default(); ncols.max(1)];
        let schema_cols = (*store.schema).cols;
        for i in 0..ncols {
            let d_ptr = schema_cols.add(i);
            let d = &*d_ptr;
            let cut = if !cfg.is_null() {
                sift_f2s_measure_cuts(cfg.cast(), i as i32)
            } else {
                ptr::null()
            };
            let mut m = ListColMetaFfi {
                parent: i32::from(d.parent),
                flags: u32::from(d.flags),
                kind: d.kind,
                store: d.store,
                col_type: d.r#type,
                is_map_key: sift_pg_def_map_key(d_ptr),
                kept: if !cfg.is_null() {
                    sift_f2s_kept(
                        core::ptr::from_ref(store).cast(),
                        (*cfg).spec.cast(),
                        i as i32,
                    )
                } else {
                    true
                },
                selected: !cfg.is_null()
                    && if (*cfg).explicit_measures {
                        !(sift_f2s_measure_option(cfg.cast(), i as i32)).is_null()
                    } else {
                        !cut.is_null()
                    },
                has_cut: !cut.is_null(),
                pad0: 0,
                bin_cut: [0.0; 2],
            };
            if !cut.is_null() {
                m.bin_cut[0] = *cut;
                m.bin_cut[1] = *cut.add(1);
            }
            cols[i] = m;
        }
        cols
    }
}
#[inline]
pub(crate) fn mm_from_c(m: SiftMeasMaskC) -> CSiftMeasMask {
    CSiftMeasMask { w: m.w }
}
unsafe fn bind_lists(cfg: &mut CScopeCfgFull, lists_ptr: *const CSiftScopeListMeasures) {
    unsafe {
        let lists = &*lists_ptr;
        cfg.list_meas = lists_ptr.cast();
        cfg.list_slot_mask = CSiftMeasMask::default();
        for i in 0..usize::from(lists.n).min(lists.entry.len()) {
            let m = &lists.entry[i];
            let (avg, cnt) = (usize::from(m.avg_slot), usize::from(m.cnt_slot));
            cfg.meas_leaf[avg] = i32::from(m.val_leaf);
            let mut fm = CSiftMeasMask {
                w: cfg.shape.float_meas.w,
            };
            fm.set(u32::from(m.avg_slot));
            cfg.shape.float_meas.w = fm.w;
            cfg.list_slot_mask.set(u32::from(m.avg_slot));
            if m.has_bins != 0 {
                let mut bm = CSiftMeasMask {
                    w: cfg.shape.bin_meas.w,
                };
                bm.set(u32::from(m.avg_slot));
                cfg.shape.bin_meas.w = bm.w;
                cfg.bin_cut[avg] = m.bin_cut;
            }
            cfg.meas_leaf[cnt] = i32::from(m.val_leaf);
            cfg.list_slot_mask.set(u32::from(m.cnt_slot));
            cfg.shape.nmeas += 2;
            for e in 0..usize::from(m.nenums).min(m.enums.len()) {
                let es = usize::from(m.enums[e].slot);
                cfg.meas_leaf[es] = i32::from(m.enums[e].leaf);
                cfg.list_slot_mask.set(u32::from(m.enums[e].slot));
                cfg.shape.nmeas += 1;
            }
        }
        cfg.dset_filter_meas = sift_dset_filter_pick(cfg.map_meas.cast(), lists_ptr.cast());
        if cfg.shape.ndsets > 0 && cfg.dset_filter_meas >= 0 {
            cfg.shape.ndsets = 2;
        }
    }
}
pub unsafe extern "C" fn sift_f2s_list_value_leaf(store_ptr: *const CF2Store, leaf: i32) -> bool {
    unsafe {
        let store = &*store_ptr;
        let cols = build_col_metas(store, ptr::null());
        sift_rs_f2b_list_value_leaf(
            opt_slice(cols.as_ptr(), (store.ncols as u32) as usize),
            leaf,
        )
    }
}
pub unsafe extern "C" fn sift_f2s_lists_possible(
    store_ptr: *const CF2Store,
    cfg_ptr: *const CScopeCfgFull,
) -> bool {
    unsafe {
        let (store, cfg) = (&*store_ptr, &*cfg_ptr);
        let cols = build_col_metas(store, cfg_ptr);
        sift_rs_f2b_lists_possible(
            !store.spec.parent.is_null(),
            cfg.shape.nmeas,
            &cols[..store.ncols as usize],
        )
    }
}
pub(crate) unsafe fn sift_f2s_list_reads(
    store_ptr: *const CF2Store,
    cfg_ptr: *const CScopeCfgFull,
    leaf: i32,
) -> bool {
    unsafe {
        let store = &*store_ptr;
        let cols = build_col_metas(store, cfg_ptr);
        sift_rs_f2b_list_reads(
            !store.spec.parent.is_null(),
            opt_slice(cols.as_ptr(), (store.ncols as u32) as usize),
            leaf,
        )
    }
}
pub(crate) unsafe fn sift_f2s_bind_lists(
    cfg_ptr: *mut CScopeCfgFull,
    store_ptr: *const CF2Store,
    lists: *const CSiftScopeListMeasures,
) -> bool {
    unsafe {
        if lists.is_null() || { (*lists).n } == 0 {
            return true;
        }
        let (store, cfg) = (&*store_ptr, &mut *cfg_ptr);
        let cols = build_col_metas(store, cfg_ptr);
        if !(sift_rs_f2b_lists_validate_bind(
            cols.as_ptr(),
            store.ncols as u32,
            cfg.shape.nmeas,
            lists,
        )) {
            return false;
        }
        bind_lists(cfg, lists);
        true
    }
}
pub(crate) unsafe fn sift_f2s_lists_buckets_match(
    store_ptr: &CF2Store,
    base_ptr: *const CScopeCfgFull,
    meta_ptr: &SiftScopeMetaC,
) -> bool {
    let (store, base, meta) = unsafe { (store_ptr, &*base_ptr, meta_ptr) };
    let cols = unsafe { build_col_metas(store, base_ptr) };
    let map_n = unsafe {
        (*(&raw const meta.map_meas).cast::<crate::scope::store::cfg::structs::CScopeMapMeasures>())
            .n
    };
    unsafe {
        sift_rs_f2b_lists_buckets_match(
            !store.spec.parent.is_null(),
            &cols[..store.ncols as usize],
            base.shape.nmeas,
            map_n,
            (&raw const meta.list_meas).cast(),
        )
    }
}
pub unsafe extern "C" fn sift_f2s_lists_of(
    cfg: *mut CScopeCfgFull,
    store: *const CF2Store,
    meta: *const SiftScopeMetaC,
) -> bool {
    unsafe { sift_f2s_bind_lists(cfg, store, (&raw const (*meta).list_meas).cast()) }
}
pub(crate) unsafe fn sift_f2s_lists_from_p1(
    store_ptr: *const CF2Store,
    codecs_ptr: *const CBuildSharedCodecs,
    cfg_ptr: &mut CScopeCfgFull,
    lists: &mut CSiftScopeListMeasures,
) -> bool {
    unsafe {
        *lists = sift_pg_base::zero::FromZeros::new_zeroed();
        if !sift_f2s_lists_possible(store_ptr, cfg_ptr) {
            return true;
        }
        let store = &*store_ptr;
        if codecs_ptr.is_null() {
            return false;
        }
        let codecs = &*codecs_ptr;
        if codecs.scope_cols.is_null() || codecs.ncols != store.ncols {
            return false;
        }
        let cols = build_col_metas(store, cfg_ptr);
        let ncols = store.ncols.max(0) as usize;
        let mut p1 = Vec::with_capacity(ncols.max(1));
        for kc in opt_slice(codecs.scope_cols, ncols) {
            p1.push(ListP1ColFfi {
                dict_overflow: kc.dict_overflow,
                has_exc: kc.has_exc,
                pad0: [0; 2],
                dict_n: kc.dict_n,
                dict_freq: kc.dict_freq,
                dict_str: kc.dict_str,
                dict_len: kc.dict_len,
            });
        }
        let mut ok = false;
        let cfg = &mut *cfg_ptr;
        pg_global::result(|| {
            sift_rs_f2b_lists_from_p1(
                !store.spec.parent.is_null(),
                cfg.shape.nmeas,
                &cols[..store.ncols as usize],
                &p1[..store.ncols as usize],
                lists,
                &mut ok,
            )
        });
        if ok {
            bind_lists(cfg, lists);
        }
        ok
    }
}
#[inline]
pub(crate) unsafe fn phys_direct(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    leaf: i32,
    err: &mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let mut ph = -1i32;
    let rs = unsafe {
        crate::status_of(
            err,
            sift_pg_slot_phys_direct(p, s.cast(), leaf, true, &mut ph),
        )
    };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(ph)
    }
}
unsafe extern "C" fn list_scan_part_cb(
    ctx: *mut c_void,
    si: u32,
    parent: u16,
    val: u16,
    cand_leaves: *const u16,
    ncands: u32,
    cand_bad: *mut bool,
    cand_exact: *mut bool,
    add_ctx: *mut c_void,
    add_fn: unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_catch_or!(sift_abi::SiftStatus::ErrPanic, {
        unsafe {
            let mut p_ptr = ptr::null_mut();
            crate::try_status!(crate::status_of(
                &mut *err,
                sift_pg_w4_cursor_part(ctx.cast(), si, &mut p_ptr)
            ));
            let p = &*p_ptr;
            let (s, mut part) = (p.s, ptr::null_mut());
            crate::try_status!(crate::status_of(
                &mut *err,
                sift_pg_over_slot_part(p_ptr, s, &mut part)
            ));
            let pphys = sift_pg_base::try_status!(
                value,
                phys_direct(p_ptr, s, i32::from(parent), &mut *err)
            );
            let vphys =
                sift_pg_base::try_status!(value, phys_direct(p_ptr, s, i32::from(val), &mut *err));
            let mut pv_exact = pphys >= 0 && vphys >= 0;
            if pv_exact {
                let (mut pe, mut ve) = (false, false);
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_pg_slot_leaf_exact(p_ptr, s.cast(), pphys, &mut pe)
                ));
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_pg_slot_leaf_exact(p_ptr, s.cast(), vphys, &mut ve)
                ));
                pv_exact = pe && ve;
            }
            let part_ncols = ((*part).hdr.ncols) as usize;
            for ci in 0..ncands {
                if *cand_bad.add(ci as usize) {
                    continue;
                }
                let ephys = sift_pg_base::try_status!(
                    value,
                    phys_direct(
                        p_ptr,
                        s,
                        i32::from(*cand_leaves.add(ci as usize)),
                        &mut *err
                    )
                );
                if pphys < 0 || ephys < 0 {
                    *cand_bad.add(ci as usize) = true;
                    continue;
                }
                let mut e_exact = false;
                let rs = crate::status_of(
                    &mut *err,
                    sift_pg_slot_leaf_exact(p_ptr, s.cast(), ephys, &mut e_exact),
                );
                sift_pg_base::try_status!(rs);
                if !pv_exact || !e_exact {
                    *cand_exact.add(ci as usize) = false;
                }
                let mut dict = ptr::null();
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_pg_part_dict_load(p.rel, part, ephys, &mut dict)
                ));
                if !dict.is_null() {
                    let d = &*dict;
                    if d.n > SIFT_PAG_ENUM_SLOTS {
                        *cand_bad.add(ci as usize) = true;
                        continue;
                    }
                    for c in 0..d.n as usize {
                        let (o0, o1) = (*d.off.add(c), *d.off.add(c + 1));
                        add_fn(add_ctx, ci, d.bytes.add(o0 as usize), o1 - o0);
                    }
                } else {
                    let mut want = vec![false; part_ncols.max(1)];
                    want[pphys as usize] = true;
                    want[ephys as usize] = true;
                    let cx = match crate::f2::scope::store::common::mcxt_create_child(
                        c"sift list enum scan",
                        false,
                    )
                    .map_err(|e| crate::status_of(&mut *err, Err(e)))
                    {
                        Ok(c) => c,
                        Err(st) => return st,
                    };
                    let (ng, pf) = ((*s).ng, (*s).phys_first);
                    for off in 0..ng {
                        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                        let (mut cells, mut n) = (ptr::null_mut::<CSiftStrCell>(), 0u32);
                        let rs = crate::status_of(
                            &mut *err,
                            sift_pg_w4_granule_elems(
                                p.rel,
                                part,
                                pf + off,
                                want.as_ptr(),
                                pphys,
                                ephys,
                                &mut cells,
                                &mut n,
                            ),
                        );
                        if rs == SiftStatus::Ok {
                            for cell in opt_slice(cells, n as usize) {
                                if !cell.isnull {
                                    add_fn(add_ctx, ci, cell.p, cell.len);
                                }
                            }
                        }
                        drop(_mcxt);
                        sift_pg_base::pg::mcxt::pg_mcxt_reset((cx).cast());
                        if rs != SiftStatus::Ok {
                            sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
                            return rs;
                        }
                    }
                    sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
                }
            }
            SiftStatus::Ok
        }
    })
}
pub(crate) unsafe fn sift_f2s_lists_infer(
    scan_ptr: *mut CScopeCursor,
    cfg_ptr: *mut CScopeCfgFull,
    lists: *mut CSiftScopeListMeasures,
) {
    unsafe {
        let scan = &*scan_ptr;
        let (store, cfg) = (&*scan.store.cast::<CF2Store>(), &mut *cfg_ptr);
        let cols = build_col_metas(store, cfg_ptr);
        *lists = sift_pg_base::zero::FromZeros::new_zeroed();
        let nparts = (*scan.input).nparts;
        pg_global::result(|| {
            sift_rs_f2b_lists_infer(
                !store.spec.parent.is_null(),
                cfg.shape.nmeas,
                nparts,
                opt_slice(cols.as_ptr(), (store.ncols as u32) as usize),
                scan_ptr.cast(),
                list_scan_part_cb,
                lists,
            )
        });
        if (*lists).n > 0 || sift_f2s_lists_possible(scan.store.cast(), cfg_ptr) {
            bind_lists(cfg, lists);
        }
    }
}
pub(crate) unsafe fn for_each_matching_list(
    p_ptr: *mut CScopeParts,
    list_mask: CSiftMeasMask,
    mut f: impl FnMut(&crate::scope::store::state::CSiftScopeListMeasure, &mut SiftErrBuf) -> SiftStatus,
) {
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    if sc.list_meas.is_null() {
        return;
    }
    let lists = unsafe { &*sc.list_meas.cast::<CSiftScopeListMeasures>() };
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            for i in 0..usize::from(lists.n).min(lists.entry.len()) {
                let m = &lists.entry[i];
                if !list_mask
                    .and(mm_from_c(sift_rs_f2b_list_entry_mask(&*m)))
                    .any()
                {
                    continue;
                }
                crate::try_status!(f(m, eb));
            }
            SiftStatus::Ok
        });
    }
}
pub(crate) unsafe fn sift_f2s_lists_want(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    list_mask: CSiftMeasMask,
    want: *mut bool,
) {
    unsafe {
        for_each_matching_list(p_ptr, list_mask, |m, eb| {
            let pphys = sift_pg_base::try_status!(
                value,
                phys_direct(p_ptr, s_ptr, i32::from(m.parent_leaf), eb)
            );
            let vphys = sift_pg_base::try_status!(
                value,
                phys_direct(p_ptr, s_ptr, i32::from(m.val_leaf), eb)
            );
            if pphys < 0 || vphys < 0 {
                return SiftStatus::Ok;
            }
            *want.add(pphys as usize) = true;
            *want.add(vphys as usize) = true;
            for e in 0..usize::from(m.nenums).min(m.enums.len()) {
                if list_mask.test(u32::from(m.enums[e].slot)) {
                    let ephys = sift_pg_base::try_status!(
                        value,
                        phys_direct(p_ptr, s_ptr, i32::from(m.enums[e].leaf), eb)
                    );
                    if ephys >= 0 {
                        *want.add(ephys as usize) = true;
                    }
                }
            }
            SiftStatus::Ok
        });
    }
}
