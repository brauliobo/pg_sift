//! Server-side index column delta scan hooks & chain loading
//! (first half of former `src/host_pg/f2_coldelta_pg_srv.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::col_delta::srv_validate::find_unique_point_row;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaTarget;
use crate::f2_storage::col_delta::remap::committed_or_current_cb;
use crate::f2_storage::col_delta::{
    CCdOps, CCdPrune, CCdScanInfo, CD_ATT_TID_REMAP, CD_PARTENTRY_HAS_COL_DELTA, CXidCache,
    McxtGuard, cd_att_bit, cd_corrupt, cd_serial_err, run_pg, run_pg_out,
    sift_cd_pg_chain_load_try, sift_cd_pg_col_delta_point_try, sift_cd_pg_col_info,
    sift_cd_pg_delta_changes, sift_cd_pg_mcxt_op, sift_cd_pg_misc_hook,
    sift_cd_pg_point_row_read_try, sift_cd_pg_rel_info, sift_cd_pg_scan_info,
    sift_cd_pg_scan_set_cd, sift_cd_pg_snapshot_map_try, sift_cd_pg_vis_inserted,
    sift_cd_pg_xid_cache_init, sift_col_delta_ops_make, sift_r3_host_alloc_exact_cx,
};
use crate::f2d_storage_ffi::abi::{CColDef, CColPred, CGranuleDesc, CVariantExcSummary};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::trampolines_api::sift_f2_pin_exc;
use crate::f2e_f2agg_ffi::pred::eval::sift_f2_undecided;
use crate::f2e_f2agg_ffi::scan_zones::sift_f2_zones_leaves;
use crate::r3_f2_fm_ffi::col_delta_core::CSiftColDeltaChain;
use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_col_delta_chain_free;
use crate::r3_f2_fm_ffi::col_delta_idx::patch::exports::{
    sift_rs_cdi_exceptions, sift_rs_cdi_patch_granule_att, sift_rs_cdi_schema_parent,
};
use crate::r3_f2_fm_ffi::col_delta_idx::patch::sift_rs_cdi_remap_tids;
use crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_rs_cd_remap_build;
use crate::r3_f2_fm_ffi::col_delta_idx::{CColView, CSiftCdRemapMap, CSiftVariantExcSummary};
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_rs_col_delta_part_map_free;
use crate::r3_f2_fm_ffi::col_delta_overlay::map::{
    sift_rs_col_delta_build_part_map, sift_rs_col_delta_part_map_take,
};
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_collector_free,
    sift_rs_col_delta_collector_new,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_tids::sift_r3_part_read_tids;
use crate::r3_f2_pc_ffi::{pg_alloc_in, pg_mcxt_delete};

use sift_abi::col::{SIFT_COLOP_EQ as ABI_COLOP_EQ, SIFT_COLS_INT};

const COLOP_EQ_I32: c_int = ABI_COLOP_EQ as c_int;

/// C-ABI mirror of `SiftCdiMapSlot` (`src/col/f2/col_delta/idx.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCdiMapSlot {
    pub part_id: u64,
    pub part_gen: u64,
    pub built: bool,
    pub _pad0: [u8; 7],
    pub map: *mut CSiftColDeltaPartMap,
    pub cx: *mut c_void,
}

#[repr(C)]
struct SiftCdiScan {
    xc: CXidCache,
    pruned_leaf: *mut bool,
    own: CSiftCdiMapSlot,
}

unsafe extern "C" fn snapshot_sees_cb(ctx: *mut c_void, xmin: u32, cid: u32) -> bool {
    // SAFETY: calls PG `sift_vis_inserted_cached`.
    unsafe { sift_cd_pg_vis_inserted(ctx, xmin, cid) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn load_chain_checked(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    prune: *const CCdPrune,
    ver: u64,
    with_struct_read: bool,
    part_gen: u64,
    chain: &mut CSiftColDeltaChain,
) -> Result<bool, SiftError> {
    let mut loaded = false;
    let mut recycled = false;
    let mut why: *const c_char = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: loads chain pages under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_chain_load_try(
            rel,
            e,
            tv,
            prune,
            ver,
            with_struct_read,
            part_gen,
            chain,
            &mut loaded,
            &mut recycled,
            &mut why,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !loaded {
        return Ok(false);
    }
    if !why.is_null() {
        // SAFETY: `e` is valid.
        let pid = unsafe { (*e).part_id };
        if recycled {
            return Err(cd_serial_err(rel, true, pid));
        }
        return Err(cd_corrupt(rel, why, pid, true));
    }
    Ok(true)
}

pub(crate) unsafe fn remap_load_ops_impl(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
    ops: *const CCdOps,
) -> Result<*mut CSiftCdRemapMap, SiftError> {
    // SAFETY: `CSiftColDeltaChain` is POD.
    let mut chain: CSiftColDeltaChain = unsafe { zeroed() };
    if !unsafe {
        load_chain_checked(
            rel,
            entry,
            tv,
            ptr::null(),
            snap_manifest_ver,
            false,
            0,
            &mut chain,
        )?
    } {
        return Ok(ptr::null_mut());
    }
    let mut rm = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: builds remap map in Rust and frees chain pages.
    let st = unsafe { sift_rs_cd_remap_build(&chain, ops.cast(), &mut rm, &mut eb) };
    // SAFETY: frees chain arena and block arrays.
    unsafe { sift_col_delta_chain_free(&mut chain) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(rm)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_remap_load_ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_remap_load_ops(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
    ops: *const CCdOps,
) -> *mut CSiftCdRemapMap {
    run_pg_out(rel, ptr::null_mut(), || {
        // SAFETY: caller upholds valid pointers.
        unsafe { remap_load_ops_impl(rel, entry, tv, snap_manifest_ver, ops) }
    })
}

pub(crate) unsafe fn cdi_remap_load_inner(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
) -> Result<*mut CSiftCdRemapMap, SiftError> {
    let mut is_index = false;
    // SAFETY: checks `rel->rd_rel->relkind == RELKIND_INDEX` and loads remap map.
    unsafe {
        sift_cd_pg_rel_info(
            rel,
            ptr::null_mut(),
            &mut is_index,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if !is_index {
            return Ok(ptr::null_mut());
        }
        let mut ops: CCdOps = zeroed();
        sift_col_delta_ops_make(&mut ops, ptr::null_mut(), committed_or_current_cb);
        remap_load_ops_impl(rel, entry, tv, snap_manifest_ver, &ops)
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_remap_load`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_remap_load(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
) -> *mut CSiftCdRemapMap {
    run_pg_out(rel, ptr::null_mut(), || unsafe {
        cdi_remap_load_inner(rel, entry, tv, snap_manifest_ver)
    })
}

/// # Safety
/// Backing entrypoint for C shim `sift_cdi_part_map`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_part_map(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
    part: *const CSiftPart,
    xc: *mut c_void,
    observer: *const c_void,
) -> *mut CSiftColDeltaPartMap {
    run_pg_out(rel, ptr::null_mut(), || {
        // SAFETY: caller upholds valid `e`, `part`, `xc`, and optional `tv`/`observer`.
        unsafe {
            let p = &*part;
            let part_gen = p.hdr.part_gen;
            let prune = CCdPrune {
                part_gen,
                ..Default::default()
            };
            let mut chain: CSiftColDeltaChain = zeroed();
            let loaded = if !tv.is_null() {
                load_chain_checked(
                    rel,
                    e,
                    tv,
                    &prune,
                    snap_manifest_ver,
                    false,
                    part_gen,
                    &mut chain,
                )?
            } else if ((*e).flags & CD_PARTENTRY_HAS_COL_DELTA) == 0 {
                false
            } else {
                load_chain_checked(
                    rel,
                    e,
                    ptr::null(),
                    &prune,
                    snap_manifest_ver,
                    true,
                    part_gen,
                    &mut chain,
                )?
            };
            if !loaded {
                return Ok(ptr::null_mut());
            }
            let mut ops: CCdOps = zeroed();
            sift_col_delta_ops_make(&mut ops, xc, snapshot_sees_cb);
            let mut why: *const c_char = ptr::null();
            let mut map = ptr::null_mut();
            let mut beb = SiftErrBuf::zeroed();
            let st = sift_rs_col_delta_build_part_map(
                &mut chain,
                part_gen,
                p.hdr.ngranules,
                (&ops as *const CCdOps).cast(),
                &mut why,
                observer.cast(),
                &mut map,
                &mut beb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &beb));
            }
            if !why.is_null() {
                return Err(cd_corrupt(rel, why, (*e).part_id, true));
            }
            Ok(map)
        }
    })
}

unsafe fn scan_state_impl(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    snap: *mut c_void,
) -> Result<*mut SiftCdiScan, SiftError> {
    // SAFETY: `CCdScanInfo` is POD.
    let mut info: CCdScanInfo = unsafe { zeroed() };
    unsafe { sift_cd_pg_scan_info(s, &mut info) };
    if !info.cd.is_null() {
        return Ok(info.cd.cast());
    }
    let cd = pg_alloc_in(info.cx, core::mem::size_of::<SiftCdiScan>(), true)?.cast::<SiftCdiScan>();
    // SAFETY: `schema` is valid.
    let nc = unsafe { (*schema).ncols }.max(0) as usize;
    let pruned =
        pg_alloc_in(info.cx, nc.max(1) * core::mem::size_of::<bool>(), true)?.cast::<bool>();
    // SAFETY: initializes `SiftCdiScan` in `s->cx`.
    unsafe {
        (*cd).pruned_leaf = pruned;
        for k in 0..info.npreds.max(0) as usize {
            let col = (*info.preds.add(k)).col as usize;
            if col < nc {
                *pruned.add(col) = true;
            }
        }
        if info.has_bound && info.bound_leaf >= 0 && (info.bound_leaf as usize) < nc {
            *pruned.add(info.bound_leaf as usize) = true;
        }
        sift_f2_zones_leaves(s, pruned);
        sift_cd_pg_xid_cache_init((&raw mut (*cd).xc).cast(), snap);
        (*cd).own.cx = info.cx;
        sift_cd_pg_scan_set_cd(s, cd.cast());
    }
    Ok(cd)
}

unsafe fn slot_drop(slot: *mut CSiftCdiMapSlot) -> Result<(), SiftError> {
    // SAFETY: `slot` is non-null.
    let sl = unsafe { &mut *slot };
    if !sl.map.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: frees part map in Rust.
        let st = unsafe { sift_rs_col_delta_part_map_free(sl.map, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        sl.map = ptr::null_mut();
    }
    sl.built = false;
    Ok(())
}

unsafe fn point_row_impl(
    rel: *mut c_void,
    pin: *const CSiftF2PartPin,
    g: u32,
    leaf: c_int,
    value: i64,
) -> Result<c_int, SiftError> {
    // SAFETY: records phase visit.
    unsafe { sift_cd_pg_misc_hook(0, 1, ptr::null()) };
    // SAFETY: reads `gdir[g].nrows`.
    let n = unsafe { (*(*pin).gdir.add(g as usize)).nrows } as usize;
    let cur = unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
    let mut tmp = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: creates temporary context under `SIFT_HOST_TRY`.
    let st =
        unsafe { sift_r3_host_alloc_exact_cx(cur, c"sift delta key".as_ptr(), &mut tmp, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut vals = vec![0i64; n];
    let mut nulls = vec![false; n];
    let read_res = {
        // SAFETY: switches into `tmp` and restores on drop.
        let _g = unsafe { McxtGuard::switch_to(tmp) };
        let mut reb = SiftErrBuf::zeroed();
        let rst = unsafe {
            sift_cd_pg_point_row_read_try(
                rel,
                pin,
                g,
                leaf,
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
                &mut reb,
            )
        };
        if rst != SiftStatus::Ok {
            Err(err_from_buf(rst, &reb))
        } else {
            Ok(())
        }
    };
    // SAFETY: deletes temporary context.
    unsafe { pg_mcxt_delete(tmp) };
    read_res?;
    Ok(find_unique_point_row(&vals, &nulls, value))
}

#[inline]
fn is_integer_leaf(d: &CColDef) -> bool {
    d.store == SIFT_COLS_INT && d.lane == 0 && d.parent < 0
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_point_pred`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_point_pred(
    rel: *mut c_void,
    s: *const c_void,
) -> *const CColPred {
    // SAFETY: records phase visit.
    unsafe { sift_cd_pg_misc_hook(0, 2, ptr::null()) };
    let mut f_ptr: *const CSiftF2Rel = ptr::null();
    let mut schema: *const CSiftColSchema = ptr::null();
    // SAFETY: reads relation `SiftF2Rel` and `SiftColSchema`.
    unsafe {
        sift_cd_pg_col_info(
            rel,
            ptr::null(),
            0,
            ptr::null_mut(),
            &mut schema,
            &mut f_ptr,
            ptr::null_mut(),
        );
    }
    // SAFETY: `f_ptr` and `schema` are valid.
    let (f, sch) = unsafe { (&*f_ptr, &*schema) };
    let leaf = if f.nkey > 0 {
        f.key_cols[0] as c_int
    } else {
        -1
    };
    // SAFETY: reads scan info.
    let mut info: CCdScanInfo = unsafe { zeroed() };
    unsafe { sift_cd_pg_scan_info(s.cast_mut(), &mut info) };
    if leaf < 0 || info.has_union_keys {
        return ptr::null();
    }
    // SAFETY: `leaf` is in bounds of `sch.cols`.
    let col_def = unsafe { &*sch.cols.add(leaf as usize) };
    if !is_integer_leaf(col_def) {
        return ptr::null();
    }
    for i in 0..info.npreds.max(0) as usize {
        // SAFETY: `info.preds` has `info.npreds` elements.
        let p = unsafe { &*info.preds.add(i) };
        if p.col == leaf && p.op == COLOP_EQ_I32 && p.nvals == 1 && !p.vals.is_null() {
            // SAFETY: `p.vals[0]` exists when `nvals == 1`.
            let v0 = unsafe { &*p.vals };
            let overflow = v0._rest[9] != 0;
            if !v0.is_null()
                && !overflow
                // SAFETY: non-throwing Rust predicate check.
                && !unsafe { sift_f2_undecided((col_def as *const CColDef).cast(), (p as *const CColPred).cast()) }
            {
                return p;
            }
        }
    }
    ptr::null()
}

#[allow(clippy::too_many_arguments)]
unsafe fn point_map_impl(
    s: *mut c_void,
    slot: *mut CSiftCdiMapSlot,
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    pin: *mut CSiftF2PartPin,
    snap: *mut c_void,
    g: u32,
    map_out: *mut *const CSiftColDeltaPartMap,
) -> Result<bool, SiftError> {
    // SAFETY: checks if query has a single-key integer point predicate.
    let p = unsafe { sift_cdi_point_pred(rel, s) };
    if p.is_null() {
        return Ok(false);
    }
    // SAFETY: `p` and `p.vals[0]` are valid when `sift_cdi_point_pred` returns non-null.
    let (col, val_i) = unsafe { ((*p).col, (*(*p).vals).i64_val()) };
    let row = unsafe { point_row_impl(rel, pin, g, col, val_i)? };
    if row < 0 {
        return Ok(false);
    }
    let cd = unsafe { scan_state_impl(s, schema, snap)? };
    let dst = if !slot.is_null() {
        slot
    } else {
        unsafe { &raw mut (*cd).own }
    };
    unsafe { slot_drop(dst)? };
    // SAFETY: switches into `dst.cx` and restores on drop.
    let _g = unsafe { McxtGuard::switch_to((*dst).cx) };
    let mut collector = ptr::null_mut();
    let mut ceb = SiftErrBuf::zeroed();
    // SAFETY: creates collector in current PG context.
    let cst = unsafe { sift_rs_col_delta_collector_new(&mut collector, &mut ceb) };
    if cst != SiftStatus::Ok {
        return Err(err_from_buf(cst, &ceb));
    }
    // SAFETY: `pin` is valid.
    let (part_gen, ngranules) = unsafe { ((*pin).part_gen, (*(*pin).part).hdr.ngranules) };
    let mut target = CSiftColDeltaTarget {
        part_gen,
        granule_id: g,
        row_ordinal: row as u16,
        tid: 0,
    };
    // SAFETY: initializes ops with `cd.xc`.
    let mut ops: CCdOps = unsafe { zeroed() };
    unsafe { sift_col_delta_ops_make(&mut ops, (&raw mut (*cd).xc).cast(), snapshot_sees_cb) };
    let mut peb = SiftErrBuf::zeroed();
    // SAFETY: point-reads delta chain into collector under `SIFT_HOST_TRY`.
    let pst = unsafe {
        sift_cd_pg_col_delta_point_try(
            rel,
            (*e).part_id,
            tv,
            ver,
            &mut target,
            &ops,
            collector,
            &mut peb,
        )
    };
    if pst != SiftStatus::Ok {
        // SAFETY: frees collector on error.
        unsafe { sift_col_delta_collector_free(collector) };
        return Err(err_from_buf(pst, &peb));
    }
    let mut map = ptr::null_mut();
    let mut teb = SiftErrBuf::zeroed();
    // SAFETY: materializes part map from collector.
    let tst = unsafe {
        sift_rs_col_delta_part_map_take(collector, part_gen, ngranules, &mut map, &mut teb)
    };
    // SAFETY: frees collector.
    unsafe { sift_col_delta_collector_free(collector) };
    if tst != SiftStatus::Ok {
        return Err(err_from_buf(tst, &teb));
    }
    // SAFETY: stores map in `dst` and writes optional `map_out`.
    unsafe {
        (*dst).map = map;
        if !map_out.is_null() {
            *map_out = map;
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
unsafe fn scan_begin_part_impl(
    s: *mut c_void,
    slot: *mut CSiftCdiMapSlot,
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    part: *const CSiftPart,
    snap: *mut c_void,
) -> Result<*const CSiftColDeltaPartMap, SiftError> {
    // SAFETY: `tv` / `e` validity upheld by caller.
    let has_cd = if !tv.is_null() {
        unsafe { (*tv).has_col_delta }
    } else {
        unsafe { ((*e).flags & CD_PARTENTRY_HAS_COL_DELTA) != 0 }
    };
    if !has_cd {
        if !slot.is_null() {
            unsafe { slot_drop(slot)? };
        } else {
            // SAFETY: reads `s->cd`.
            let mut info: CCdScanInfo = unsafe { zeroed() };
            unsafe { sift_cd_pg_scan_info(s, &mut info) };
            if !info.cd.is_null() {
                unsafe { slot_drop(&raw mut (*info.cd.cast::<SiftCdiScan>()).own)? };
            }
        }
        return Ok(ptr::null());
    }
    let cd = unsafe { scan_state_impl(s, schema, snap)? };
    let dst = if !slot.is_null() {
        slot
    } else {
        unsafe { &raw mut (*cd).own }
    };
    // SAFETY: `dst`, `e`, `part` are valid.
    let (sl, pid, pgen) = unsafe { (&mut *dst, (*e).part_id, (*part).hdr.part_gen) };
    if sl.built && sl.part_id == pid && sl.part_gen == pgen {
        return Ok(sl.map);
    }
    unsafe { slot_drop(dst)? };
    sl.part_id = pid;
    sl.part_gen = pgen;
    let _g = unsafe { McxtGuard::switch_to(sl.cx) };
    let mut map_out: *const c_void = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: opens snapshot map under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_snapshot_map_try(
            rel,
            e,
            tv,
            ver,
            part,
            (&raw mut (*cd).xc).cast(),
            &mut map_out,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    sl.map = map_out.cast_mut().cast();
    sl.built = true;
    Ok(sl.map)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_scan_begin_part`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_scan_begin_part(
    s: *mut c_void,
    slot: *mut CSiftCdiMapSlot,
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
    part: *const CSiftPart,
    snap: *mut c_void,
) -> *const CSiftColDeltaPartMap {
    run_pg_out(rel, ptr::null(), || {
        // SAFETY: caller upholds valid pointers.
        unsafe { scan_begin_part_impl(s, slot, rel, schema, e, tv, snap_manifest_ver, part, snap) }
    })
}

unsafe fn map_exceptions_impl(
    s: *mut c_void,
    map: *const CSiftColDeltaPartMap,
    schema: *const CSiftColSchema,
    exc: *const CVariantExcSummary,
    nexc: *mut c_int,
) -> Result<*const CVariantExcSummary, SiftError> {
    if map.is_null() {
        return Ok(exc);
    }
    // SAFETY: reads `s->cx` and `s->cd`.
    let mut info: CCdScanInfo = unsafe { zeroed() };
    unsafe { sift_cd_pg_scan_info(s, &mut info) };
    let _g = unsafe { McxtGuard::switch_to(info.cx) };
    let mut out: *const CSiftVariantExcSummary = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: calls Rust exceptions merger directly.
    let st = unsafe {
        sift_rs_cdi_exceptions(
            map.cast(),
            exc.cast(),
            *nexc,
            (*info.cd.cast::<SiftCdiScan>()).pruned_leaf,
            (*schema).ncols,
            nexc,
            &mut out,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(out.cast())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_map_exceptions`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_map_exceptions(
    s: *mut c_void,
    map: *const CSiftColDeltaPartMap,
    schema: *const CSiftColSchema,
    exc: *const CVariantExcSummary,
    nexc: *mut c_int,
) -> *const CVariantExcSummary {
    run_pg_out(ptr::null_mut(), exc, || {
        // SAFETY: caller upholds valid pointers.
        unsafe { map_exceptions_impl(s, map, schema, exc, nexc) }
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_pin_exceptions`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_pin_exceptions(
    s: *mut c_void,
    slot: *mut CSiftCdiMapSlot,
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    pin: *mut CSiftF2PartPin,
    snap: *mut c_void,
    only_g: u32,
    nexc: *mut c_int,
    map_out: *mut *const CSiftColDeltaPartMap,
) -> *const CVariantExcSummary {
    // SAFETY: `sift_f2_pin_exc` runs before any Rust `Drop` local is live.
    let exc = unsafe { sift_f2_pin_exc(rel, pin.cast(), nexc) };
    run_pg_out(rel, exc, || {
        // SAFETY: caller upholds valid pointers.
        unsafe {
            let mut map: *const CSiftColDeltaPartMap = ptr::null();
            if !tv.is_null()
                && (*tv).has_col_delta
                && only_g != u32::MAX
                && *nexc == 0
                && point_map_impl(
                    s, slot, rel, schema, e, tv, ver, pin, snap, only_g, &mut map,
                )?
            {
                if !map_out.is_null() {
                    *map_out = map;
                }
                return map_exceptions_impl(s, map, schema, exc, nexc);
            }
            map = scan_begin_part_impl(s, slot, rel, schema, e, tv, ver, (*pin).part, snap)?;
            if !map_out.is_null() {
                *map_out = map;
            }
            map_exceptions_impl(s, map, schema, exc, nexc)
        }
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_part_patches`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_part_patches(
    s: *const c_void,
    map: *const CSiftColDeltaPartMap,
    schema: *const CSiftColSchema,
    npatch: *mut c_int,
) -> *const CVariantExcSummary {
    run_pg_out(ptr::null_mut(), ptr::null(), || {
        // SAFETY: caller upholds valid pointers.
        unsafe {
            let mut info: CCdScanInfo = zeroed();
            sift_cd_pg_scan_info(s.cast_mut(), &mut info);
            if info.cd.is_null() || map.is_null() {
                *npatch = 0;
                return Ok(ptr::null());
            }
            let _g = McxtGuard::switch_to(info.cx);
            let mut res: *const CSiftVariantExcSummary = ptr::null();
            let mut eeb = SiftErrBuf::zeroed();
            let st = sift_rs_cdi_exceptions(
                map.cast(),
                ptr::null(),
                0,
                (*info.cd.cast::<SiftCdiScan>()).pruned_leaf,
                (*schema).ncols,
                npatch,
                &mut res,
                &mut eeb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eeb));
            }
            Ok(res.cast())
        }
    })
}

#[inline]
unsafe fn gran_remaps(gm: *const CSiftColDeltaGranMap) -> bool {
    !gm.is_null() && (unsafe { (*gm).attnum_bloom } & cd_att_bit(CD_ATT_TID_REMAP)) != 0
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_map_granule`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_map_granule(
    map: *const CSiftColDeltaPartMap,
    g: u32,
) -> *const CSiftColDeltaGranMap {
    if map.is_null() {
        ptr::null()
    } else {
        // SAFETY: invokes `sift_f2_delta_ops.changes`.
        unsafe { sift_cd_pg_delta_changes(map.cast(), g) }
    }
}

/// # Safety
/// Backing entrypoint for C shim `sift_cdi_map_remaps`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_map_remaps(map: *const CSiftColDeltaPartMap, g: u32) -> bool {
    // SAFETY: checks TID remap bit in granule map bloom.
    unsafe { gran_remaps(sift_cdi_map_granule(map, g)) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_map_patch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_map_patch(
    map: *const CSiftColDeltaPartMap,
    schema: *const CSiftColSchema,
    g: u32,
    views: *mut CColView,
    tids: *mut u64,
    n: c_int,
    cx: *mut c_void,
) -> bool {
    run_pg_out(ptr::null_mut(), false, || {
        // SAFETY: caller upholds valid pointers.
        unsafe {
            let gm = sift_cdi_map_granule(map, g);
            if gm.is_null() {
                return Ok(false);
            }
            let mut parent = ptr::null_mut();
            let mut peb = SiftErrBuf::zeroed();
            let pst = sift_rs_cdi_schema_parent(schema.cast(), cx.cast(), &mut parent, &mut peb);
            if pst != SiftStatus::Ok {
                return Err(err_from_buf(pst, &peb));
            }
            let mut geb = SiftErrBuf::zeroed();
            let gst = sift_rs_cdi_patch_granule_att(
                gm.cast(),
                (*schema).ncols,
                parent,
                ptr::null(),
                views,
                tids,
                n,
                cx.cast(),
                ptr::null(),
                ptr::null_mut(),
                &mut geb,
            );
            if gst != SiftStatus::Ok {
                return Err(err_from_buf(gst, &geb));
            }
            Ok(gran_remaps(gm))
        }
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_map_remap_tids`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_map_remap_tids(
    map: *const CSiftColDeltaPartMap,
    g: u32,
    tids: *mut u64,
    n: c_int,
) {
    run_pg(ptr::null_mut(), || {
        // SAFETY: caller upholds valid pointers.
        unsafe {
            let gm = sift_cdi_map_granule(map, g);
            if !gm.is_null() {
                let mut reb = SiftErrBuf::zeroed();
                let st = sift_rs_cdi_remap_tids(gm.cast(), tids, n, &mut reb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &reb));
                }
            }
            Ok(())
        }
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_read_tids`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_read_tids(
    rel: *mut c_void,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
    gm: *const CSiftColDeltaGranMap,
) -> *mut u64 {
    run_pg_out(rel, ptr::null_mut(), || {
        // SAFETY: reads granule TIDs in Rust and remaps if needed.
        unsafe {
            let mut tids = ptr::null_mut();
            let mut teb = SiftErrBuf::zeroed();
            let st = sift_r3_part_read_tids(rel, part.cast(), dir, g, &mut tids, &mut teb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &teb));
            }
            if gran_remaps(gm) {
                let mut reb = SiftErrBuf::zeroed();
                let rst = sift_rs_cdi_remap_tids(
                    gm.cast(),
                    tids,
                    (*dir.add(g as usize)).nrows as c_int,
                    &mut reb,
                );
                if rst != SiftStatus::Ok {
                    return Err(err_from_buf(rst, &reb));
                }
            }
            Ok(tids)
        }
    })
}
