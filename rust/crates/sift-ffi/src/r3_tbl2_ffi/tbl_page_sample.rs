//! Live C-ABI cutover for `src/table/f2/page.c` and `src/table/f2/sample.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_table_am::page_sample`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_table_am::page_sample::{
    PageRowBuffer, SAMPLE_INVALID_BLOCK, SAMPLE_INVALID_OFFSET, SAMPLE_MAX_BLOCK,
    SampleSpanCollector, SampleSpanMap, part_needs_sparse_refine,
};

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_f2_gp_ffi::rowbuf_ffi::{sift_r3_rb_ctx_delete, sift_r3_rb_ctx_reset};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSampleSpan {
    pub lo: u32,
    pub hi: u32,
    pub prefix: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSamplePartInfo {
    pub part_id: u32,
    pub part_ptr: *const c_void,
    pub nrows: u64,
    pub tid_min: u64,
    pub tid_max: u64,
}

#[derive(Debug)]
pub struct SiftTblF2PageRs {
    pub rows: PageRowBuffer<PageRowEntry>,
    pub rel: *mut c_void,
    pub store: *mut c_void,
    pub vis: *mut c_void,
    pub delta: *mut c_void,
    pub tid_scan: *mut c_void,
    pub owner: *mut c_void,
    pub rowcx: *mut c_void,
    pub patch_cx: *mut c_void,
    pub pdel: *mut c_void,
    pub pdel_part: u64,
    pub sample: Option<Box<SiftTblF2SampleRs>>,
}

#[derive(Copy, Clone, Debug)]
pub struct PageRowEntry {
    pub off: u16,
    pub row: u16,
    pub gb: *mut c_void,
    pub pm: *mut c_void,
    pub gm: *const c_void,
}

#[derive(Debug, Default)]
pub struct SiftTblF2SampleRs {
    pub blk: u32,
    pub max: u16,
    pub pos: u32,
    pub map: SampleSpanMap,
}

use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::sift_f2_tid_scan_view;

use crate::f2d_storage_ffi::stor_pg::sift_f2_gbuf_unhold;
use crate::r3_tbl2_ffi::pg_leaf::page_smp::{
    pg_clear_slot as sift_r3_pg_clear_slot, pg_emit_try as sift_r3_pg_emit_try,
    pg_load_visit_try as sift_r3_pg_load_visit_try, pg_nvblocks_try as sift_r3_pg_nvblocks_try,
    pg_open_state_try as sift_r3_pg_open_state_try,
    smp_bitmap_next_try as sift_r3_smp_bitmap_next_try,
    smp_collect_parts_try as sift_r3_smp_collect_parts_try,
    smp_next_block_try as sift_r3_smp_next_block_try,
    smp_next_tuple_try as sift_r3_smp_next_tuple_try,
    smp_sparse_part_try as sift_r3_smp_sparse_part_try,
};


/* =========================================================================
 * table/f2/page.c
 * ========================================================================= */

fn page_clear_rows(pg: &mut SiftTblF2PageRs) {
    // SAFETY: releases granule holds recorded in `pg.rows` and resets `pg.patch_cx`.
    unsafe {
        for r in pg.rows.drain_all() {
            sift_f2_gbuf_unhold(r.gb);
        }
        sift_r3_rb_ctx_reset(pg.patch_cx);
    }
}

/// Callback invoked from `r3_aux_pg.c` page visitor to append one visible row.
///
/// # Safety
/// `pg_ptr` must be a valid `*mut SiftTblF2PageRs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pg_push_row(
    pg_ptr: *mut c_void,
    off: u16,
    row: u16,
    gb: *mut c_void,
    pm: *mut c_void,
    gm: *const c_void,
) {
    // SAFETY: `pg_ptr` is owned by the active `sift_rs_tbl_f2_scan_page_load` call.
    let pg = unsafe { &mut *pg_ptr.cast::<SiftTblF2PageRs>() };
    pg.rows.push(PageRowEntry {
        off,
        row,
        gb,
        pm,
        gm,
    });
}

/// Entrypoint for `sift_tbl_f2_page_open`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_page_open(
    scan: *mut c_void,
    store: *mut c_void,
    vis: *mut c_void,
    delta: *mut c_void,
    parent: *mut c_void,
    rowcx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut rel: *mut c_void = ptr::null_mut();
        let mut owner: *mut c_void = ptr::null_mut();
        let mut tid_scan: *mut c_void = ptr::null_mut();
        let mut patch_cx: *mut c_void = ptr::null_mut();
        host_try(|eb| {
            // SAFETY: creates PG contexts and opens tid scan inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_pg_open_state_try(
                    scan,
                    store,
                    delta,
                    parent,
                    &mut rel,
                    &mut owner,
                    &mut tid_scan,
                    &mut patch_cx,
                    eb,
                )
            }
        })?;
        let pg = Box::new(SiftTblF2PageRs {
            rows: PageRowBuffer::new(),
            rel,
            store,
            vis,
            delta,
            tid_scan,
            owner,
            rowcx,
            patch_cx,
            pdel: ptr::null_mut(),
            pdel_part: 0,
            sample: None,
        });
        // SAFETY: caller provides writable `out`.
        unsafe { *out = Box::into_raw(pg).cast() };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_page_end`.
///
/// # Safety
/// `pg_ptr` must be null or returned by `sift_rs_tbl_f2_page_open`.
pub(crate) unsafe fn sift_rs_tbl_f2_page_end(pg_ptr: *mut c_void) {
    if pg_ptr.is_null() {
        return;
    }
    // SAFETY: reclaims ownership of `Box<SiftTblF2PageRs>`.
    let mut pg = unsafe { Box::from_raw(pg_ptr.cast::<SiftTblF2PageRs>()) };
    page_clear_rows(&mut pg);
    let owner = pg.owner;
    drop(pg);
    // SAFETY: deletes owner memory context (which also owns `patch_cx` and `tid_scan`).
    unsafe { sift_r3_rb_ctx_delete(owner) };
}

fn page_load_impl(
    pg: &mut SiftTblF2PageRs,
    vblock: u32,
    offsets: *const u16,
    noffsets: c_int,
) -> Result<(), sift_host::SiftError> {
    page_clear_rows(pg);
    let pg_ptr: *mut c_void = (pg as *mut SiftTblF2PageRs).cast();
    host_try(|eb| {
        // SAFETY: runs predicate lock and TID scan visitor inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_pg_load_visit_try(
                pg_ptr,
                pg.rel,
                pg.vis,
                pg.delta,
                pg.tid_scan,
                pg.owner,
                pg.patch_cx,
                &mut pg.pdel,
                &mut pg.pdel_part,
                vblock,
                offsets,
                noffsets,
                eb,
            )
        }
    })?;
    pg.rows.sort_by_offset(|r| r.off);
    Ok(())
}

fn page_emit_impl(
    pg: Option<&mut SiftTblF2PageRs>,
    slot: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: clears PG tuple slot.
    unsafe { sift_r3_pg_clear_slot(slot) };
    let Some(pg) = pg else {
        return Ok(false);
    };
    let Some(&ent) = pg.rows.peek() else {
        return Ok(false);
    };
    host_try(|eb| {
        // SAFETY: resets `rowcx` and stores tuple into `slot` inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_pg_emit_try(
                slot, pg.rel, pg.store, ent.gb, ent.row, ent.pm, ent.gm, pg.rowcx, eb,
            )
        }
    })?;
    pg.rows.advance();
    Ok(true)
}

/// Entrypoint for `sift_tbl_f2_nvblocks`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_nvblocks(
    rel: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `meta.next_vblock` inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_pg_nvblocks_try(rel, out, eb)) }
}

/// Entrypoint for `sift_tbl_f2_nvblocks_clamped`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_nvblocks_clamped(
    rel: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut n = 0u64;
        host_try(|eb| {
            // SAFETY: reads `meta.next_vblock` inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pg_nvblocks_try(rel, &mut n, eb) }
        })?;
        // SAFETY: caller provides writable `out`.
        unsafe { *out = n.min(u64::from(SAMPLE_MAX_BLOCK)) as u32 };
        Ok(())
    })
}

fn get_scan_page<'a>(
    scan: *mut c_void,
    create: bool,
) -> Result<Option<&'a mut SiftTblF2PageRs>, sift_host::SiftError> {
    let mut ptr_pg: *mut c_void = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: calls `sift_rs_tbl_f2_scan_page` directly in Rust.
        unsafe {
            crate::r3_tbl2_ffi::tbl_scan::sift_rs_tbl_f2_scan_page(scan, create, &mut ptr_pg, eb)
        }
    })?;
    if ptr_pg.is_null() {
        Ok(None)
    } else {
        // SAFETY: `ptr_pg` was allocated by `sift_rs_tbl_f2_page_open`.
        Ok(Some(unsafe { &mut *ptr_pg.cast::<SiftTblF2PageRs>() }))
    }
}

fn get_scan_page_or_create<'a>(
    scan: *mut c_void,
) -> Result<&'a mut SiftTblF2PageRs, sift_host::SiftError> {
    get_scan_page(scan, true)?.ok_or_else(|| sift_host::SiftError::InvalidParam {
        msg: "scan page missing after create".to_owned(),
    })
}

/// Entrypoint for `sift_tbl_f2_scan_page_view`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_page_view(
    scan: *mut c_void,
    owner_out: *mut *mut c_void,
    view_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pg = get_scan_page_or_create(scan)?;
        // SAFETY: returns snapshot view of `tid_scan` and writes outputs.
        unsafe {
            *owner_out = pg.owner;
            *view_out = sift_f2_tid_scan_view(pg.tid_scan);
        }
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_page_store`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_page_store(
    scan: *mut c_void,
    store_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pg = get_scan_page_or_create(scan)?;
        // SAFETY: caller provides writable `store_out`.
        unsafe { *store_out = pg.store };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_page_load`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_page_load(
    scan: *mut c_void,
    vblock: u32,
    offsets: *const u16,
    noffsets: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pg = get_scan_page_or_create(scan)?;
        page_load_impl(pg, vblock, offsets, noffsets)
    })
}

/// Entrypoint for `sift_tbl_f2_scan_page_emit`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_page_emit(
    scan: *mut c_void,
    slot: *mut c_void,
    emitted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pg = get_scan_page(scan, false)?;
        let ok = page_emit_impl(pg, slot)?;
        // SAFETY: caller provides writable `emitted_out`.
        unsafe { *emitted_out = ok };
        Ok(())
    })
}

/* =========================================================================
 * table/f2/sample.c
 * ========================================================================= */

unsafe extern "C" fn sample_span_push_cb(ctx: *mut c_void, lo: u32, hi: u32) -> bool {
    // SAFETY: `ctx` is `&mut SampleSpanCollector`.
    let col = unsafe { &mut *ctx.cast::<SampleSpanCollector>() };
    col.push(lo, hi);
    col.at_cap()
}

fn sample_init_rs(
    scan: *mut c_void,
    sm: &mut SiftTblF2SampleRs,
) -> Result<(), sift_host::SiftError> {
    sm.blk = SAMPLE_INVALID_BLOCK;
    let mut rel: *mut c_void = ptr::null_mut();
    let mut store: *mut c_void = ptr::null_mut();
    let mut parts_ptr: *mut CSamplePartInfo = ptr::null_mut();
    let mut nparts: c_int = 0;
    host_try(|eb| {
        // SAFETY: collects part descriptors from scan snapshot inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_smp_collect_parts_try(
                scan,
                &mut rel,
                &mut store,
                &mut parts_ptr,
                &mut nparts,
                eb,
            )
        }
    })?;
    let parts = if !parts_ptr.is_null() {
        // SAFETY: `parts_ptr` holds `nparts` items and is freed immediately after copying.
        unsafe {
            let v = crate::guard::opt_slice(parts_ptr, nparts.max(0) as usize).to_vec();
            sift_host_free(parts_ptr.cast());
            v
        }
    } else {
        Vec::new()
    };

    let mut col = SampleSpanCollector::with_capacity(parts.len().max(1));
    let mut loose = false;
    for d in &parts {
        if d.nrows == 0 {
            continue;
        }
        if d.tid_max == 0 {
            loose = true;
            break;
        }
        let lo = d.tid_min >> 16;
        let hi = (d.tid_max >> 16).min(u64::from(SAMPLE_MAX_BLOCK - 1));
        if lo >= u64::from(SAMPLE_MAX_BLOCK) {
            continue;
        }
        if part_needs_sparse_refine(lo, hi, d.nrows, col.items.len()) {
            host_try(|eb| {
                // SAFETY: refines sparse part via granule tid index inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_smp_sparse_part_try(
                        rel,
                        store,
                        d.part_id,
                        d.part_ptr,
                        lo as u32,
                        hi as u32,
                        (&raw mut col).cast(),
                        sample_span_push_cb,
                        eb,
                    )
                }
            })?;
        } else {
            col.push(lo as u32, hi as u32);
        }
    }
    if loose {
        let mut nb = 0u64;
        host_try(|eb| {
            // SAFETY: reads `next_vblock` inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pg_nvblocks_try(rel, &mut nb, eb) }
        })?;
        let clamped = nb.min(u64::from(SAMPLE_MAX_BLOCK)) as u32;
        col.items.clear();
        if clamped > 0 {
            col.push(0, clamped - 1);
        }
    }
    sm.map = col.finish();
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_scan_sample_next_block`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_sample_next_block(
    scan: *mut c_void,
    scanstate: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pg = get_scan_page_or_create(scan)?;
        let sm = match pg.sample.as_mut() {
            Some(sm) => sm,
            None => {
                let mut sm = Box::new(SiftTblF2SampleRs::default());
                sample_init_rs(scan, &mut sm)?;
                pg.sample.insert(sm)
            }
        };
        if sm.map.nblocks == 0 {
            sm.blk = SAMPLE_INVALID_BLOCK;
            // SAFETY: caller provides writable `ok_out`.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let mut has_cb = false;
        let mut pos = SAMPLE_INVALID_BLOCK;
        host_try(|eb| {
            // SAFETY: invokes `tsm->NextSampleBlock` if present inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_smp_next_block_try(scanstate, sm.map.nblocks, &mut has_cb, &mut pos, eb)
            }
        })?;
        if !has_cb {
            if sm.pos < sm.map.nblocks {
                pos = sm.pos;
                sm.pos += 1;
            } else {
                pos = SAMPLE_INVALID_BLOCK;
            }
        }
        if pos == SAMPLE_INVALID_BLOCK || pos >= sm.map.nblocks {
            sm.blk = SAMPLE_INVALID_BLOCK;
            // SAFETY: caller provides writable `ok_out`.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let blk = sm.map.vblock_at(pos);
        sm.blk = blk;
        page_load_impl(pg, blk, ptr::null(), -1)?;
        let max_off = pg.rows.max_offset(|r| r.off);
        if let Some(sm) = pg.sample.as_mut() {
            sm.max = max_off;
        }
        // SAFETY: caller provides writable `ok_out`.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_sample_next_tuple`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_sample_next_tuple(
    scan: *mut c_void,
    scanstate: *mut c_void,
    slot: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pg = get_scan_page_or_create(scan)?;
        let Some(sm) = pg.sample.as_ref() else {
            return Err(sift_host::SiftError::InvalidParam {
                msg: "sample state not initialized".to_owned(),
            });
        };
        let (blk, max_off) = (sm.blk, sm.max);
        loop {
            let mut off = SAMPLE_INVALID_OFFSET;
            host_try(|eb| {
                // SAFETY: invokes `tsm->NextSampleTuple` inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_smp_next_tuple_try(scanstate, blk, max_off, &mut off, eb) }
            })?;
            if off == SAMPLE_INVALID_OFFSET {
                // SAFETY: caller provides writable `ok_out`.
                unsafe { *ok_out = false };
                return Ok(());
            }
            host_try(|eb| {
                // SAFETY: checks for PG query cancellation inside `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            if pg.rows.seek_offset(off, |r| r.off) {
                let emitted = page_emit_impl(Some(pg), slot)?;
                // SAFETY: caller provides writable `ok_out`.
                unsafe { *ok_out = emitted };
                return Ok(());
            }
        }
    })
}

/// Entrypoint for `sift_tbl_f2_scan_bitmap_next_tuple`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_bitmap_next_tuple(
    scan: *mut c_void,
    slot: *mut c_void,
    recheck: *mut bool,
    lossy_pages: *mut u64,
    exact_pages: *mut u64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| {
            // SAFETY: iterates TBM and delegates page loads/emits inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_smp_bitmap_next_try(
                    scan,
                    slot,
                    recheck,
                    lossy_pages,
                    exact_pages,
                    found_out,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}
