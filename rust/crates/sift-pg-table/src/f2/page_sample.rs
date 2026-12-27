//! Live C-ABI cutover for `src/table/f2/page.c` and `src/table/f2/sample.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_table_am::page_sample`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_table_am::page_sample::{
    PageRowBuffer, SAMPLE_INVALID_BLOCK, SAMPLE_INVALID_OFFSET, SAMPLE_MAX_BLOCK,
    SampleSpanCollector, SampleSpanMap, part_needs_sparse_refine,
};

use crate::host::{sift_r3_rb_ctx_delete, sift_r3_rb_ctx_reset};
use sift_pg_base::c::sift_host_free;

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
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut crate::types::CSiftF2Store,
    pub vis: *mut c_void,
    pub delta: *mut c_void,
    pub tid_scan: *mut c_void,
    pub owner: *mut c_void,
    pub rowcx: *mut sift_abi::HostMemCtx,
    pub patch_cx: *mut sift_abi::HostMemCtx,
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

use crate::host::sift_f2_tid_scan_view;

use crate::host::sift_f2_gbuf_unhold;
use crate::leaf::page_smp::pg_clear_slot;
use crate::leaf::page_smp::pg_emit_try;
use crate::leaf::page_smp::pg_load_visit_try;
use crate::leaf::page_smp::pg_open_state_try;
use crate::leaf::page_smp::smp_collect_parts_try;
use crate::leaf::page_smp::smp_next_block_try;
use crate::leaf::page_smp::smp_next_tuple_try;
use crate::leaf::page_smp::smp_sparse_part_try;
use crate::leaf::page_smp::virtual_blocks;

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

/// Callback invoked from `aux_pg.c` page visitor to append one visible row.
///
/// # Safety
/// `pg_ptr` must be a valid `*mut SiftTblF2PageRs`.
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
pub unsafe fn sift_rs_tbl_f2_page_open(
    scan: *mut sift_abi::HostScan,
    store: *mut crate::types::CSiftF2Store,
    vis: *mut c_void,
    delta: *mut c_void,
    parent: *mut sift_abi::HostMemCtx,
    rowcx: *mut sift_abi::HostMemCtx,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut rel = ptr::null_mut();
    let mut owner = ptr::null_mut();
    let mut tid_scan = ptr::null_mut();
    let mut patch_cx = ptr::null_mut();
    unsafe {
        pg_open_state_try(
            scan,
            store,
            delta,
            parent.cast(),
            &mut rel,
            &mut owner,
            &mut tid_scan,
            &mut patch_cx,
        )
    }?;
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
    *out = Box::into_raw(pg).cast();
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_page_end`.
///
/// # Safety
/// `pg_ptr` must be null or returned by `sift_rs_tbl_f2_page_open`.
pub unsafe fn sift_rs_tbl_f2_page_end(pg_ptr: *mut c_void) {
    if pg_ptr.is_null() {
        return;
    }
    // SAFETY: reclaims ownership of `Box<SiftTblF2PageRs>`.
    let mut pg = unsafe { Box::from_raw(pg_ptr.cast::<SiftTblF2PageRs>()) };
    page_clear_rows(&mut pg);
    let owner = pg.owner;
    drop(pg);
    // SAFETY: deletes owner memory context (which also owns `patch_cx` and `tid_scan`).
    unsafe { sift_r3_rb_ctx_delete(owner.cast()) };
}

fn page_load_impl(
    pg: &mut SiftTblF2PageRs,
    vblock: u32,
    offsets: *const u16,
    noffsets: c_int,
) -> Result<(), sift_host::SiftError> {
    page_clear_rows(pg);
    let pg_ptr: *mut c_void = core::ptr::from_mut(pg).cast();
    {
        // SAFETY: runs predicate lock and TID scan visitor inside `SIFT_HOST_TRY`.
        unsafe {
            pg_load_visit_try(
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
            )
        }
    }?;
    pg.rows.sort_by_offset(|r| r.off);
    Ok(())
}

fn page_emit_impl(
    pg: Option<&mut SiftTblF2PageRs>,
    slot: *mut sift_abi::HostSlot,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: clears PG tuple slot.
    unsafe { pg_clear_slot(slot) };
    let Some(pg) = pg else {
        return Ok(false);
    };
    let Some(&ent) = pg.rows.peek() else {
        return Ok(false);
    };
    unsafe {
        pg_emit_try(
            slot, pg.rel, pg.store, ent.gb, ent.row, ent.pm, ent.gm, pg.rowcx,
        )
    }?;
    pg.rows.advance();
    Ok(true)
}

fn get_scan_page<'a>(
    scan: *mut sift_abi::HostScan,
    create: bool,
) -> Result<Option<&'a mut SiftTblF2PageRs>, sift_host::SiftError> {
    let page = unsafe { crate::leaf::scan::sc_page_try(scan, create) }?;
    Ok(unsafe { page.cast::<SiftTblF2PageRs>().as_mut() })
}

fn get_scan_page_or_create<'a>(
    scan: *mut sift_abi::HostScan,
) -> Result<&'a mut SiftTblF2PageRs, sift_host::SiftError> {
    get_scan_page(scan, true)?.ok_or_else(|| sift_host::SiftError::InvalidParam {
        msg: "scan page missing after create".to_owned(),
    })
}

/// Entrypoint for `sift_tbl_f2_scan_page_view`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_scan_page_view(
    scan: *mut sift_abi::HostScan,
    owner_out: &mut *mut c_void,
    view_out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    let pg = get_scan_page_or_create(scan)?;
    // SAFETY: returns snapshot view of `tid_scan` and writes outputs.
    unsafe {
        *owner_out = pg.owner;
        *view_out = sift_f2_tid_scan_view(pg.tid_scan);
    }
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_scan_page_store`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_scan_page_store(
    scan: *mut sift_abi::HostScan,
    store_out: &mut *mut crate::types::CSiftF2Store,
) -> Result<(), sift_host::SiftError> {
    let pg = get_scan_page_or_create(scan)?;
    *store_out = pg.store;
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_scan_page_load`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_scan_page_load(
    scan: *mut sift_abi::HostScan,
    vblock: u32,
    offsets: *const u16,
    noffsets: c_int,
) -> Result<(), sift_host::SiftError> {
    let pg = get_scan_page_or_create(scan)?;
    page_load_impl(pg, vblock, offsets, noffsets)
}

/// Entrypoint for `sift_tbl_f2_scan_page_emit`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_scan_page_emit(
    scan: *mut sift_abi::HostScan,
    slot: *mut sift_abi::HostSlot,
    emitted_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let pg = get_scan_page(scan, false)?;
    let ok = page_emit_impl(pg, slot)?;
    *emitted_out = ok;
    Ok(())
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
    scan: *mut sift_abi::HostScan,
    sm: &mut SiftTblF2SampleRs,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        sm.blk = SAMPLE_INVALID_BLOCK;
        let mut rel = ptr::null_mut();
        let mut store = ptr::null_mut();
        let mut parts_ptr = ptr::null_mut();
        let mut nparts: c_int = 0;
        smp_collect_parts_try(scan, &mut rel, &mut store, &mut parts_ptr, &mut nparts)?;
        let parts = if !parts_ptr.is_null() {
            let v = crate::guard::opt_slice(parts_ptr, nparts.max(0) as usize).to_vec();
            sift_host_free(parts_ptr);
            v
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
                smp_sparse_part_try(
                    rel,
                    store,
                    d.part_id,
                    d.part_ptr,
                    lo as u32,
                    hi as u32,
                    (&raw mut col).cast(),
                    sample_span_push_cb,
                )?;
            } else {
                col.push(lo as u32, hi as u32);
            }
        }
        if loose {
            let nb = virtual_blocks(rel)?;
            let clamped = nb.min(u64::from(SAMPLE_MAX_BLOCK)) as u32;
            col.items.clear();
            if clamped > 0 {
                col.push(0, clamped - 1);
            }
        }
        sm.map = col.finish();
        Ok(())
    }
}

/// Entrypoint for `sift_tbl_f2_scan_sample_next_block`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_scan_sample_next_block(
    scan: *mut sift_abi::HostScan,
    scanstate: *mut c_void,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
            *ok_out = false;
            return Ok(());
        }
        let mut has_cb = false;
        let mut pos = SAMPLE_INVALID_BLOCK;
        smp_next_block_try(scanstate, sm.map.nblocks, &mut has_cb, &mut pos)?;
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
            *ok_out = false;
            return Ok(());
        }
        let blk = sm.map.vblock_at(pos);
        sm.blk = blk;
        page_load_impl(pg, blk, ptr::null(), -1)?;
        let max_off = pg.rows.max_offset(|r| r.off);
        if let Some(sm) = pg.sample.as_mut() {
            sm.max = max_off;
        }
        *ok_out = true;
        Ok(())
    }
}

/// Entrypoint for `sift_tbl_f2_scan_sample_next_tuple`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_scan_sample_next_tuple(
    scan: *mut sift_abi::HostScan,
    scanstate: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let pg = get_scan_page_or_create(scan)?;
    let Some(sm) = pg.sample.as_ref() else {
        return Err(sift_host::SiftError::InvalidParam {
            msg: "sample state not initialized".to_owned(),
        });
    };
    let (blk, max_off) = (sm.blk, sm.max);
    loop {
        let mut off = SAMPLE_INVALID_OFFSET;
        unsafe { smp_next_tuple_try(scanstate, blk, max_off, &mut off) }?;
        if off == SAMPLE_INVALID_OFFSET {
            // SAFETY: caller provides writable `ok_out`.
            unsafe { *ok_out = false };
            return Ok(());
        }
        sift_pg_base::pg::check_interrupts()?;
        if pg.rows.seek_offset(off, |r| r.off) {
            let emitted = page_emit_impl(Some(pg), slot)?;
            // SAFETY: caller provides writable `ok_out`.
            unsafe { *ok_out = emitted };
            return Ok(());
        }
    }
}
