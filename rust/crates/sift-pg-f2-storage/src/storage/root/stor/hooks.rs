use crate::abi::sift_types::CSiftCell;
use crate::f2::manifest::col_delta_diff::{
    CSiftF2AttDesc, CSiftF2DiffResult, sift_f2_att_diff, sift_f2_pred_move, sift_rs_diff_finish_shred,
};
use crate::f2::manifest::fsm::rt_release::release;
use crate::f2::manifest::mf::rt_read::StructReadGuard;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::consts::{INDEX_MAX_KEYS, SIFT_PRED_BOTH};
use crate::f2::storage::abi::structs::CSiftF2Rel;
use crate::f2::storage::build::du::{buf_page_and_blk, reset_mcxt};
use crate::f2::storage::meta::plan::sift_col_meta_plan_put_page;
use crate::f2::storage::root::rel::rel::sift_f2_row;
use crate::f2::storage::root::stor::{StorageAccess, StorageMetadata, StoreLayout, stor_mcxt_alloc_zero};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::{RelFields as _, xact};
use sift_pg_sys::pg;
const SIFT_CACHE_CLS_ZONE: c_int = 2;
/* ---- Core f2d hooks (f2_storage_pg_hooks.c) ---- */
pub unsafe fn sift_f2d_alloc_huge(
    cx: Option<&sift_abi::HostMemCtx>,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut r = StorageAccess {
        value: bytes as u64,
        ..StorageAccess::new(0, i32::from(zero), cx.map_or(core::ptr::null(), core::ptr::from_ref))
    };
    unsafe { r.access_ctx_ptr() }
}
pub unsafe fn sift_f2d_repalloc_huge(p: *mut c_void, bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut r = StorageAccess { value: bytes as u64, ..StorageAccess::new(1, 0, p) };
    unsafe { r.access_ctx_ptr() }
}
pub fn sift_f2d_top_xact_mcxt() -> *mut HostMemCtx {
    xact::top_context().cast()
}
pub unsafe fn sift_f2d_mcxt_create<'a>(
    parent: Option<&'a HostMemCtx>,
    name: &core::ffi::CStr,
) -> Result<sift_pg_base::pg::PgMemCtx<'a>, SiftError> {
    unsafe { super::stor_mcxt_create(parent, name, 0) }
}
/// The compressed length, or `None` when `source` does not get smaller. `target` needs 4 bytes more than `source`.
pub fn pglz_compress(source: &[u8], target: &mut [u8]) -> Option<usize> {
    assert!(target.len() >= source.len() + 4);
    // SAFETY: PostgreSQL writes at most 4 bytes more than it reads.
    let len = unsafe {
        pg::pglz_compress(
            source.as_ptr().cast(),
            source.len() as i32,
            target.as_mut_ptr().cast(),
            pg::PGLZ_strategy_always,
        )
    };
    usize::try_from(len).ok()
}
pub unsafe fn sift_f2d_rel_nblocks(rel: &HostRel) -> u32 {
    unsafe {
        sift_pg_sys::pg::RelationGetNumberOfBlocksInFork(rel.as_ptr().cast(), sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM)
    }
}
pub unsafe fn sift_f2d_snap_info(snap: &sift_abi::HostSnap, snap_type: &mut c_int, xmin: &mut u32) {
    let mut r = StorageMetadata::new(4, 0, snap.as_ptr());
    unsafe { r.inspect() };
    *snap_type = r.mode;
    *xmin = r.oid;
}
pub unsafe fn sift_f2d_register_preferred_cbs(
    xact_cb: extern "C" fn(),
    subxact_cb: extern "C" fn(),
) -> Result<(), SiftError> {
    let mut r = StorageAccess {
        context: crate::host::input_ptr(subxact_cb as *const ()),
        ..StorageAccess::new(5, 0, xact_cb as *const ())
    };
    unsafe { r.access_result() }
}
pub fn write_packed_page(rel: &HostRel, page: &[u8; BLCKSZ]) -> Result<u32, SiftError> {
    let mut r = StorageAccess { context: crate::host::input_ptr(page), ..StorageAccess::new(6, 0, rel.as_ptr()) };
    // SAFETY: the relation is open and the page is whole.
    unsafe { r.access_result() }?;
    Ok(r.oid)
}
pub fn sift_f2d_fsm_release_try(rel: &HostRel, exts: &[CExtent]) -> Result<(), SiftError> {
    release(rel, exts, 0)
}
pub fn sift_f2d_meta_upgrade_minor_try(rel: &HostRel, minor: u16, bits: u64) -> Result<(), SiftError> {
    crate::f2::storage::root::rel::meta::upgrade_minor_inner(rel, minor, bits)
}
pub fn sift_f2d_format_version() -> c_int {
    crate::f2::storage::root::stor::stor_sift_globals().kind
}
pub unsafe fn sift_f2d_pred_i64_set_try<'a>(
    ps: Option<&'a sift_abi::handles::SiftPredSet>,
    pred: &'a crate::storage::abi::base::CColPred,
) -> Result<Option<&'a [i64]>, SiftError> {
    let mut r = StorageAccess {
        context: crate::host::input_ptr(pred),
        ..StorageAccess::new(6, 0, ps.map_or(ptr::null(), ptr::from_ref))
    };
    unsafe {
        r.open_result()?;
        Ok((!r.result.is_null()).then(|| sift_pg_base::guard::opt_slice(r.result.cast(), r.oid as usize)))
    }
}
pub fn sift_f2d_cache_stats_zone(hit: bool) {
    let mut r = StoreLayout {
        kind: 8,
        mode: 11,
        result_code: SIFT_CACHE_CLS_ZONE,
        count: i32::from(hit),
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2d_range_zone_read_try<'a>(
    rel: &HostRel,
    part: crate::storage::abi::PartViewRef<'a>,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, crate::storage::abi::base::CRangeZone>>, SiftError> {
    let mut r =
        StorageAccess { context: crate::host::input_ptr(part.as_ptr()), ..StorageAccess::new(7, 0, rel.as_ptr()) };
    unsafe {
        r.open_result()?;
        Ok(sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(r.result.cast(), r.mode.max(0) as usize)))
    }
}
pub unsafe fn sift_f2d_xid_snapshot_sees(snap: &sift_abi::HostSnap, xid: u32, cid: u32, is_ins: bool) -> bool {
    let mut r = StorageMetadata {
        result_code: i32::from(is_ins),
        oid: xid,
        block: cid,
        ..StorageMetadata::new(5, 2, snap.as_ptr())
    };
    unsafe { r.inspect() };
    r.mode != 0
}
pub unsafe fn sift_f2d_xid_visible_cached(
    cache: &mut sift_abi::handles::SiftXidCache,
    xid: u32,
    cid: u32,
    is_ins: bool,
) -> bool {
    let mut r = StorageMetadata {
        result_code: i32::from(is_ins),
        oid: xid,
        block: cid,
        ..StorageMetadata::new(5, 3, ptr::from_mut(cache))
    };
    unsafe { r.inspect() };
    r.mode != 0
}
pub unsafe fn sift_f2d_prefetch_blocks_try(rel: &HostRel, blks: &[u32], err: &mut SiftErrBuf) -> SiftStatus {
    let mut r = StorageAccess {
        context: crate::host::input_ptr(blks.as_ptr()),
        oid: blks.len() as u32,
        ..StorageAccess::new(8, 0, rel)
    };
    unsafe { r.access(err) }
}
pub unsafe fn sift_f2d_mf_write_image_try(rel: &HostRel, blk: u32, image: &[u8; BLCKSZ]) -> Result<(), SiftError> {
    let mut r = StorageAccess {
        context: crate::host::input_ptr(image.as_ptr()),
        oid: blk,
        ..StorageAccess::new(7, 0, rel.as_ptr())
    };
    unsafe { r.access_result() }
}
pub fn sift_f2d_meta_cache_stamp() -> (u64, u32, u64, u32) {
    (xact::invalidation_count(), xact::current_command_id(), xact::completion_count(), xact::current_subxact())
}
pub(crate) fn sift_f2d_meta_read_tail_inline_uncached_try<'a>(
    rel: &HostRel,
    cx: Option<sift_pg_base::pg::McxtRef<'a>>,
    tail: &mut [core::mem::MaybeUninit<u8>],
    meta_out: &mut sift_f2_manifest::wire::SiftColMetaPageData,
) -> Result<(Option<sift_pg_base::pg::PgSlice<'a, crate::storage::abi::structs::CSiftPartitionEntry>>, usize), SiftError>
{
    let read = StructReadGuard::lock(rel)?;
    let (pg, _) = buf_page_and_blk(read.as_ref().meta);
    let page = unsafe { &*pg.cast::<crate::manifest::page::Page>() };
    let meta = page.index_meta();
    let entries = match cx {
        Some(cx) => crate::storage::root::rel::meta_api::copy_inline_inner(page, cx)?,
        None => None,
    };
    let end = usize::from(meta.common.struct_size);
    let len = end.saturating_sub(meta.base_size());
    let copied = if len > 0 && len <= tail.len() {
        let payload = &page[crate::abi::SIFT_PAGE_DATA_OFFSET..];
        let bytes =
            payload.get(meta.base_size()..end).ok_or_else(|| SiftError::invariant("metadata tail exceeds page"))?;
        tail[..len].write_copy_of_slice(bytes);
        len
    } else {
        0
    };
    sift_col_meta_plan_put_page(rel.locator(), page);
    meta_out.clone_from(meta);
    Ok((entries, copied))
}
/* ---- vac_sparse & col_delta/diff ---- */
pub unsafe fn sift_r3_vac_scan_block_cb_try(
    callback: super::super::HostCallback,
    blk: u32,
    out_tids: &mut [u64],
) -> Result<c_int, SiftError> {
    let mut r = StorageAccess {
        context: callback.argument.cast(),
        ..StorageAccess::new(0, out_tids.len() as i32, callback.function)
    };
    r.oid = blk;
    r.result = out_tids.as_mut_ptr().cast();
    unsafe { r.open_result()? };
    Ok(r.result_code)
}
pub unsafe fn sift_r3_vac_record_tid_try(record: super::super::HostCallback, tid: u64) -> Result<(), SiftError> {
    let mut r =
        StorageAccess { context: record.argument.cast(), value: tid, ..StorageAccess::new(1, 0, record.function) };
    unsafe { r.open_result() }
}
pub unsafe fn sift_r3_diff_varlena_fast_equal(a: usize, b: usize) -> bool {
    let mut r = StorageMetadata { kind: 6, value: a as u64, size: b as u64, ..Default::default() };
    unsafe { r.inspect() };
    r.mode != 0
}
#[repr(C)]
pub(crate) struct CDiffEnv {
    range: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    f: *mut CSiftF2Rel,
    direct: bool,
    info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    slot: *mut sift_abi::HostSlot,
    pred: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
}

struct ShredCells<'a> {
    cells: &'a mut [CSiftCell],
    elements: &'a mut [*mut CSiftCell],
}
unsafe fn diff_shred<'a>(
    env: &CDiffEnv,
    rowcxt: &'a HostMemCtx,
    tuple: &pg::HeapTupleData,
    values: &[usize; INDEX_MAX_KEYS],
    isnull: &[bool; INDEX_MAX_KEYS],
    changed: u64,
) -> Result<ShredCells<'a>, SiftError> {
    unsafe {
        let natts = (*env.index).index().map_or(0, |i| i.columns);
        let mut masked = *isnull;
        let mut key = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
        for (a, null) in masked[..natts].iter_mut().enumerate() {
            *null |= ((changed >> a) & 1) == 0;
        }
        let ncols = (*env.f).ncols as usize;
        let cells = rowcxt.alloc_zeroed_slice::<CSiftCell>(ncols)?;
        let elements = rowcxt.alloc_zeroed_slice::<*mut CSiftCell>(ncols)?;
        sift_f2_row(
            env.index,
            env.f,
            rowcxt.as_ptr(),
            ptr::from_ref(&tuple.t_self).cast(),
            values.as_ptr().cast(),
            masked.as_ptr(),
            cells.as_mut_ptr(),
            elements.as_mut_ptr(),
            key.as_mut_ptr(),
        );
        let f = &*env.f;
        for c in 0..f.ncols as usize {
            if { *f.kinds.add(c) } != SIFT_CELL_STR as i32 {
                continue;
            }
            let g = *f.parent.add(c);
            let strings = if g < 0 {
                core::slice::from_mut(&mut cells[c])
            } else {
                let parent = &cells[g as usize];
                let n = if parent.isnull { 0 } else { parent.i.max(0) as usize };
                sift_pg_base::guard::opt_slice_mut(elements[c], n)
            };
            for cell in strings {
                if !cell.s.is_null() && !cell.isnull && cell.xp.is_null() {
                    let copy = stor_mcxt_alloc_zero(Some(rowcxt), (cell.slen as usize).max(1))?;
                    sift_pg_base::guard::copy_opt(cell.s.cast::<u8>(), copy.cast::<u8>(), cell.slen as usize);
                    cell.s = copy.cast();
                }
            }
        }
        Ok(ShredCells { cells, elements })
    }
}
pub(crate) unsafe fn sift_r3_diff_update_try(
    env: &CDiffEnv,
    oldt: &pg::HeapTupleData,
    newt: &pg::HeapTupleData,
) -> Result<CSiftF2DiffResult, SiftError> {
    unsafe {
        let mut res: CSiftF2DiffResult = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut ov = [0usize; INDEX_MAX_KEYS];
        let mut nv = [0usize; INDEX_MAX_KEYS];
        let mut on = [false; INDEX_MAX_KEYS];
        let mut nn = [false; INDEX_MAX_KEYS];
        let extract =
            |tuple: &pg::HeapTupleData, values: &mut [usize; INDEX_MAX_KEYS], nulls: &mut [bool; INDEX_MAX_KEYS]| {
                let mut req = StorageAccess {
                    context: crate::host::input_ptr(tuple),
                    result: (values.as_mut_ptr()).cast(),
                    source: (nulls.as_mut_ptr()).cast(),
                    ..StorageAccess::new(2, 0, env)
                };
                { req.open_result() }?;
                Ok::<_, SiftError>(req.mode != 0)
            };
        let old_in = extract(oldt, &mut ov, &mut on)?;
        let new_in = extract(newt, &mut nv, &mut nn)?;
        let pred = sift_f2_pred_move(old_in, new_in);
        res.pred = pred;
        if pred == SIFT_PRED_BOTH {
            let index = &*env.index;
            let natts = index.index().map_or(0, |i| i.columns);
            let mut atts = [CSiftF2AttDesc { attlen: 0, attbyval: false }; INDEX_MAX_KEYS];
            let mut att_is_jsonb = [false; INDEX_MAX_KEYS];
            for (a, col) in (0..natts).filter_map(|a| Some((a, index.column(a)?))) {
                atts[a] = CSiftF2AttDesc { attlen: col.len, attbyval: col.by_value };
                att_is_jsonb[a] = col.type_id == JSONBOID;
            }
            let changed = sift_f2_att_diff(&atts[..natts], &ov, &on, &nv, &nn);
            res.nchanged_atts = changed.count_ones() as c_int;
            if changed != 0 {
                let mut rcr = StorageAccess::new(11, 0, env.index);
                rcr.open_result()?;
                let rowcxt = &*rcr.result.cast::<HostMemCtx>();
                let f = &*env.f;
                let nc_n = f.ncols as usize;
                let sc = crate::f2::storage::root::stor::compact_prune::schema_of(index)?;
                let old = diff_shred(env, rowcxt, oldt, &ov, &on, changed)?;
                let new = diff_shred(env, rowcxt, newt, &nv, &nn, changed)?;
                let cols = sift_pg_base::guard::opt_slice(sc.cols_ptr(), nc_n);
                let want = rowcxt.alloc_zeroed_slice::<bool>(nc_n)?;
                for (slot, col) in want.iter_mut().zip(cols) {
                    *slot = ((changed >> (col.attno - 1)) & 1) != 0;
                }
                let fin_res = {
                    use sift_pg_base::guard::opt_slice;
                    sift_rs_diff_finish_shred(
                        sc,
                        opt_slice(f.kinds.cast(), nc_n),
                        opt_slice(f.parent, nc_n),
                        &att_is_jsonb[..natts],
                        &f.key_cols[..f.nkey as usize],
                        changed,
                        want,
                        old.cells,
                        old.elements,
                        new.cells,
                        new.elements,
                        <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(env.cx.cast()),
                        &mut res,
                    )
                };
                reset_mcxt(rowcxt.as_ptr());
                fin_res?;
            }
        }
        if !env.direct {
            let mut rr = StorageAccess::new(3, 0, env.estate);
            rr.open_result()?;
        }
        Ok(res)
    }
}
