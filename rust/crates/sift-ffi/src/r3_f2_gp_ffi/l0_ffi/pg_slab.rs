//! Pure-Rust L0 slab commit/append and href I/O + heap fetch PG leaf wrappers
//! replacing `src/host_pg/f2_l0_pg_href.c` and `src/host_pg/f2_l0_pg_slab.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};
use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::release_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{new_gen_inner, part_tail_commit_heads_inner};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::commit_many_inner;
use crate::f2_part_l0_ffi::delvec_l0_wire::sift_l0_slab_sum_ok;
use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel;
use crate::f2d_storage_ffi::l0_batch_codec_ffi::sift_l0_encode_batches;
use crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_l0_gc_submit;
use crate::f2d_storage_ffi::stor_pg::{SiftF2StorReq, st_op_res, stor_globals, stor_rel_info};
use crate::guard::host_try;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::xid_cache::{CXidCache, sift_xid_cache_init, sift_xid_cache_status};
use crate::r3_f2_gp_ffi::bl_pg::{SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op, bl_op_res};
use crate::r3_f2_gp_ffi::du_pg::{SiftF2DuReq, du_fast, unit_to_status};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_get_used, sift_r3_pf_page_init_part,
    sift_r3_pf_page_seal, sift_r3_pf_page_set_used,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_pdel_idx_has;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::hot::lock_range_impl;
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    SIFT_L0_APPENDED, SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_HEAPREF_HARD_ROWS,
    SIFT_L0_HEAPREF_MAX_PAGES, SIFT_L0_MICRO_MIN, SIFT_L0_MOVED, SIFT_L0_NO_ROOM,
    SIFT_L0_SLAB_FLUSH_ROWS, sift_l0_href_add, sift_l0_href_format, sift_l0_href_seal,
    sift_r3_l0_href_chain_append, sift_r3_l0_href_first, sift_r3_l0h_slab_is_href_try,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::{
    CHrefHeap, CHrefTuple, CHrefVis, sift_href_prefilter, sift_href_sort_dedup,
    sift_href_unique_blocks, sift_r3_href_resolve,
};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    CL0PageIO, sift_l0_page_is_dir, sift_r3_l0_shard_apply,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab::{sift_l0_slab_eff_limits, sift_r3_l0_slab_stamp};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED,
    SIFT_L0_SLAB_SHARD_DIR, SIFT_PT_L0_SLAB, SIZEOF_L0_SLAB_HDR, sift_l0_bounds_contains,
    sift_r3_l0_hot_is_dir_try,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CCell, CRowBuf, sift_r3_rowbuf_add};
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CChainStamp, CItemPointerData, CL0HeapRef, SIFT_L0_HEAPREF_CAP,
};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_alloc};

const SIFT_L0_SLAB_ROOM: usize = 8112;

const SIFT_L0_FRESH_MAX: usize = 12;
const SIFT_PEND_DEL_SETTLED: u16 = 8;
const SIFT_PEND_DEL_WAITING: u16 = 32;
const SIFT_PEND_DEL_WAIT_SLAB: u16 = 128;
const SIFT_PEND_DEL_WAIT_INDEX: u32 = 64;
const RELKIND_INDEX: i32 = b'i' as i32;
const SNAPSHOT_MVCC: i32 = 0;
const SIFT_XSTAT_COMMITTED: c_int = 1;
const SIFT_XSTAT_ABORTED: c_int = 3;
const SIFT_H_ABORTED: c_int = 4;

pub use super::pg_href_append::*;
pub use super::pg_href_io::*;
pub use super::pg_href_ops::*;
/* ---- `l0_ffi/slab/{mod,hooks}.rs` hooks ---- */

pub unsafe fn sift_r3_l0c_slab_dropped_refs_conflict_try(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 0;
    r.p[0] = rel;
    unsafe { bl_op(5, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0c_manifest_publish_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    d: *const CPartDesc,
    key_sig: u32,
    release: *const CExtent,
    nrelease: c_int,
    committed_out: *mut bool,
    is_table_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *committed_out = false;
        *is_table_out = stor_rel_info(rel, ptr::null_mut()).i32s[2] != RELKIND_INDEX;
    }
    let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
    edit.part_id = part_id;
    edit.key_lo = key_lo;
    edit.set_l0_slab = true;
    edit.new_l0_slab_blk = INVALID_BLOCK_NUMBER;
    edit.add_parts = d.cast();
    edit.nadd = i32::from(!d.is_null());
    edit.key_sig = key_sig;
    edit.committed = committed_out;
    edit.release = release.cast();
    edit.nrelease = nrelease;
    let res = commit_many_inner(rel, &edit, 1).map(|_| ());
    unsafe { unit_to_status(res, err) }
}

unsafe fn slab_init_page(pg: *mut c_char, gen_num: u64, pid: u32, next: u32) {
    unsafe {
        sift_r3_pf_page_init_part(pg, SIFT_PT_L0_SLAB, gen_num, pid);
        let sl = sift_r3_pf_page_data(pg).cast::<u8>();
        *sl.cast::<u32>() = SIFT_L0_SLAB_MAGIC;
        *sl.add(12).cast::<u32>() = next;
        *sl.add(24).cast::<u64>() = 0;
        *sl.add(32).cast::<u64>() = 0;
    }
}

unsafe fn slab_place_batch(pg: *mut c_char, rec: *const c_char, pages: c_int, nrows: u32) {
    let b_nrows = unsafe { *rec.cast::<u32>() };
    let b_bytes = unsafe { *rec.cast::<u8>().add(4).cast::<u32>() };
    let b_xmin = unsafe { *rec.cast::<u8>().add(8).cast::<u32>() };
    let mut mp: u32 = 0;
    let mut fr: u32 = 0;
    unsafe { sift_l0_slab_eff_limits(&mut mp, &mut fr) };
    let fxid = unsafe { sift_r3_l0h_xid_fxid_at(sift_r3_l0h_next_fxid(), b_xmin) };
    let seal = (pages as u32) >= mp || nrows + b_nrows >= fr;
    unsafe {
        crate::r3_f2_gp_ffi::bl_pg::l0_write_batch_to_page(
            pg,
            rec,
            b_bytes,
            fxid,
            nrows + b_nrows,
            seal,
        );
    }
}

unsafe fn lock_slab_buf(
    rel: *mut c_void,
    blk: u32,
    pid: u32,
    excl: bool,
) -> Result<(c_int, *mut c_char), SiftError> {
    let (buf, pg) = unsafe {
        crate::r3_f2_gp_ffi::bl_pg::bl_blk_open(
            rel,
            blk,
            if excl { 2 } else { 1 },
            true,
            pid,
            SIFT_PT_L0_SLAB,
        )?
    };
    let magic = unsafe { *pg.cast::<u8>().add(24).cast::<u32>() };
    let used = unsafe { sift_r3_pf_page_get_used(pg) };
    if magic != SIFT_L0_SLAB_MAGIC
        || !unsafe { sift_l0_slab_sum_ok(pg.cast(), false) }
        || used < SIZEOF_L0_SLAB_HDR
    {
        unsafe { bl_unlock_rel_buf(buf) };
        return Err(corrupt_err(format!(
            "Block {blk}: the slab of partition {pid} is damaged."
        )));
    }
    Ok((buf, pg))
}

struct SlabChain {
    tail: u32,
    pages: c_int,
    rows: u32,
    sealed: bool,
    reverse: bool,
    live: bool,
}

unsafe fn vm_rmgr_active() -> bool {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 1;
    unsafe { du_fast(1, &mut r) };
    r.i32s[1] != 0
}

unsafe fn slab_add_page(
    x: *mut u8,
    guard: *mut u8,
    rel: *mut c_void,
    pid: u64,
    c: &mut SlabChain,
    rec: *const c_char,
    committed: *mut bool,
) -> Result<(), SiftError> {
    let m =
        unsafe { crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::meta_new_inner(rel, guard.cast())? };
    let blk = m.blk;
    let pgen = m.gen_id;
    let b_nrows = unsafe { *rec.cast::<u32>() };
    let nr = c.rows + b_nrows;
    let mut mp: u32 = 0;
    let mut fr: u32 = 0;
    unsafe { sift_l0_slab_eff_limits(&mut mp, &mut fr) };
    let seal = ((c.pages + 1) as u32) >= mp || nr >= fr;
    if c.reverse && unsafe { vm_rmgr_active() } {
        let (buf, _) =
            unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_blk_open(rel, blk, 0, false, 0, 0)? };
        let xr = host_try(|eb| unsafe {
            crate::r3_f2_gp_ffi::l0_ffi::xlog::sift_r3_l0_xlog_append(
                rel,
                buf,
                pgen,
                pid as u32,
                c.tail,
                (c.pages + 1) as u16,
                nr,
                SIFT_L0_SLAB_REV,
                true,
                seal,
                rec,
                eb,
            )
        });
        unsafe { bl_unlock_rel_buf(buf) };
        xr?;
        c.tail = blk;
        c.pages += 1;
        return Ok(());
    }
    unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 0, 0, false)? };
    let (new_buf, _) =
        unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_blk_open(rel, blk, 0, false, 0, 0)? };
    let pg = unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 1, new_buf, true)? };
    unsafe {
        slab_init_page(
            pg,
            pgen,
            pid as u32,
            if c.reverse {
                c.tail
            } else {
                INVALID_BLOCK_NUMBER
            },
        );
        if c.reverse {
            let sl = sift_r3_pf_page_data(pg).cast::<u8>();
            *sl.add(4).cast::<u16>() = SIFT_L0_SLAB_REV;
            *sl.add(18).cast::<u16>() = (c.pages + 1) as u16;
        }
        sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR);
        sift_r3_pf_page_seal(pg);
        slab_place_batch(pg, rec, c.pages + 1, c.rows);
    }
    if !c.reverse {
        let (pb, _) = unsafe { lock_slab_buf(rel, c.tail, pid as u32, true)? };
        let prev = unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 1, pb, false)? };
        unsafe {
            let sl = sift_r3_pf_page_data(prev).cast::<u8>();
            *sl.add(12).cast::<u32>() = blk;
            *sl.add(4).cast::<u16>() |= SIFT_L0_SLAB_SEALED;
            sift_r3_pf_page_seal(prev);
        }
    }
    unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 3, 0, false)? };
    if !c.reverse {
        unsafe {
            crate::r3_f2_gp_ffi::bl_pg::bl_guard_cmd(guard, ptr::null_mut(), 1, false);
            crate::r3_f2_gp_ffi::bl_pg::bl_guard_cmd(guard, rel, 0, false);
            if !committed.is_null() {
                *committed = true;
            }
        }
    }
    unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 4, 0, false)? };
    c.tail = blk;
    c.pages += 1;
    Ok(())
}

unsafe fn slab_place_or_add(
    x: *mut u8,
    guard: *mut u8,
    rel: *mut c_void,
    pid: u64,
    c: &mut SlabChain,
    rec: *const c_char,
    anchor: u32,
    committed: *mut bool,
) -> Result<(), SiftError> {
    let b_nrows = unsafe { *rec.cast::<u32>() };
    let b_bytes = unsafe { *rec.cast::<u8>().add(4).cast::<u32>() };
    let mut buf: c_int = 0;
    let mut pg_ptr: *mut c_char = ptr::null_mut();
    if c.tail != INVALID_BLOCK_NUMBER {
        unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 0, 0, false)? };
        let (b, p) = unsafe { lock_slab_buf(rel, c.tail, pid as u32, true)? };
        buf = b;
        pg_ptr = p;
    }
    if buf > 0
        && (unsafe { sift_r3_pf_page_get_used(pg_ptr) } as usize) + (b_bytes as usize)
            <= SIFT_PAGE_PAYLOAD
    {
        let mut mp: u32 = 0;
        let mut fr: u32 = 0;
        unsafe { sift_l0_slab_eff_limits(&mut mp, &mut fr) };
        let nr = c.rows + b_nrows;
        let seal = (c.pages as u32) >= mp || nr >= fr;
        if unsafe { vm_rmgr_active() } {
            unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 5, 0, false)? };
            let xr = host_try(|eb| unsafe {
                crate::r3_f2_gp_ffi::l0_ffi::xlog::sift_r3_l0_xlog_append(
                    rel,
                    buf,
                    0,
                    pid as u32,
                    INVALID_BLOCK_NUMBER,
                    c.pages as u16,
                    nr,
                    0,
                    false,
                    seal,
                    rec,
                    eb,
                )
            });
            unsafe { bl_unlock_rel_buf(buf) };
            xr?;
        } else {
            let pg = unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 1, buf, false)? };
            unsafe {
                slab_place_batch(pg, rec, c.pages, c.rows);
                crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 2, 0, false)?;
            }
        }
        if (!c.reverse || c.tail == anchor) && !committed.is_null() {
            unsafe { *committed = true };
        }
    } else {
        if buf > 0 {
            unsafe { bl_unlock_rel_buf(buf) };
        }
        unsafe {
            crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 5, 0, false)?;
            slab_add_page(x, guard, rel, pid, c, rec, committed)?;
        }
    }
    c.rows += b_nrows;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0c_slab_commit_batches_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    entry_raw: *const c_void,
    tv_raw: *mut c_void,
    recs: *const *const c_char,
    lens: *const u32,
    nrecs: c_int,
    bounds: *const CL0Bounds,
    tail_io: *mut u32,
    pages_io: *mut c_int,
    rows_io: *mut u32,
    sealed_io: *mut bool,
    reverse: bool,
    committed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut c = SlabChain {
            tail: unsafe { *tail_io },
            pages: unsafe { *pages_io },
            rows: unsafe { *rows_io },
            sealed: unsafe { *sealed_io },
            reverse,
            live: false,
        };
        let first = c.tail == INVALID_BLOCK_NUMBER;
        let anchor = c.tail;
        if !first && !bounds.is_null() {
            host_try(|eb| unsafe {
                crate::r3_f2_gp_ffi::l0_ffi::pg_l0::sift_r3_l0_part_tail_widen_bounds_try(
                    rel, entry_raw, tv_raw, bounds, eb,
                )
            })?;
        }
        let (guard, x, ho) = unsafe { slab_guard_setup(rel)? };
        let mut published = false;
        let run = (|| -> Result<(), SiftError> {
            let mut ab: u64 = 0;
            for i in 0..nrecs as usize {
                unsafe {
                    slab_place_or_add(
                        x,
                        guard,
                        rel,
                        part_id,
                        &mut c,
                        *recs.add(i),
                        anchor,
                        committed,
                    )?
                };
                ab += u64::from(unsafe { *lens.add(i) });
            }
            if ab > 0 {
                let mut pr = crate::r3_f2_gp_ffi::bl_pg::bl_req(1, 4, rel, ptr::null_mut());
                pr.u64s[0] = ab;
                unsafe { bl_op_res(5, &mut pr)? };
            }
            if c.reverse && c.tail != anchor {
                let entry = unsafe { &*entry_raw.cast::<sift_f2_manifest::SiftPartitionEntry>() };
                let tv = unsafe { &*tv_raw.cast::<CSiftPartTailView>() };
                let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
                edit.part_id = part_id;
                edit.key_lo = key_lo;
                edit.set_l0_slab = true;
                edit.new_l0_slab_blk = c.tail;
                edit.new_l0_pages = c.pages as u32;
                edit.new_l0_rows = u64::from(c.rows);
                edit.committed = &mut published;
                unsafe {
                    super::pg_href_append::edit_set_l0_bounds(&mut edit, !first, Some(tv), bounds);
                }
                unsafe { part_tail_commit_heads_inner(rel, entry, tv, &edit)? };
            }
            Ok(())
        })();
        unsafe { slab_guard_teardown(guard, x, ho, published, committed, run.is_err()) };
        run?;
        unsafe {
            *tail_io = c.tail;
            *pages_io = c.pages;
            *rows_io = c.rows;
            *sealed_io = c.sealed;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

unsafe fn slab_chain_to_append(
    rel: *mut c_void,
    pid: u64,
    head: u32,
) -> Result<SlabChain, SiftError> {
    if head == INVALID_BLOCK_NUMBER {
        return Ok(SlabChain {
            tail: INVALID_BLOCK_NUMBER,
            pages: 0,
            rows: 0,
            sealed: false,
            reverse: true,
            live: false,
        });
    }
    let mut is_dir = false;
    host_try(|eb| unsafe { sift_r3_l0_hot_is_dir_try(rel, head, &mut is_dir, eb) })?;
    let mut is_href = false;
    if !is_dir {
        host_try(|eb| unsafe { sift_r3_l0h_slab_is_href_try(rel, head, &mut is_href, eb) })?;
    }
    if is_dir || is_href {
        return Ok(SlabChain {
            tail: INVALID_BLOCK_NUMBER,
            pages: 0,
            rows: 0,
            sealed: false,
            reverse: false,
            live: true,
        });
    }
    let mut c = SlabChain {
        tail: INVALID_BLOCK_NUMBER,
        pages: 0,
        rows: 0,
        sealed: false,
        reverse: true,
        live: false,
    };
    let mut blk = head;
    let mut steps: u32 = 0;
    while blk != INVALID_BLOCK_NUMBER {
        steps += 1;
        if steps > 1_000_000 {
            return Err(corrupt_err("the L0 slab chain loops".to_owned()));
        }
        let (buf, pg) = unsafe { lock_slab_buf(rel, blk, pid as u32, false)? };
        let sl = unsafe { pg.cast::<u8>().add(24) };
        let flags = unsafe { *sl.add(4).cast::<u16>() };
        c.tail = blk;
        c.reverse = (flags & SIFT_L0_SLAB_REV) != 0;
        c.sealed = (flags & SIFT_L0_SLAB_SEALED) != 0;
        if c.reverse {
            c.pages = c_int::from(unsafe { *sl.add(18).cast::<u16>() });
            c.rows = unsafe { *sl.add(20).cast::<u32>() };
            unsafe { bl_unlock_rel_buf(buf) };
            break;
        }
        c.pages += 1;
        c.rows += u32::from(unsafe { *sl.add(16).cast::<u16>() });
        blk = unsafe { *sl.add(12).cast::<u32>() };
        unsafe { bl_unlock_rel_buf(buf) };
    }
    Ok(c)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0c_slab_append_del_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const c_void,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
    committed: *mut bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let rb = unsafe { &*rows.cast::<CRowBuf>() };
        let mut nrecs: c_int = 0;
        let mut recs: Vec<*mut crate::f2d_storage_ffi::granule_abi::CStringInfoData> =
            vec![ptr::null_mut(); (rb.n as usize) + 1];
        let ok =
            unsafe { sift_l0_encode_batches(rows.cast(), recs.as_mut_ptr().cast(), &mut nrecs) };
        let mut res_code = SIFT_L0_NO_ROOM;
        let run = (|| -> Result<(), SiftError> {
            if ok && nrecs == 1 && unsafe { (*recs[0]).len } <= SIFT_L0_SLAB_ROOM as c_int {
                let rec0 = unsafe { (*recs[0]).data };
                let mut e = sift_f2_manifest::SiftPartitionEntry::default();
                if !lock_range_impl(rel, part_id, key_lo, key_hi, (&raw mut e).cast())? {
                    res_code = SIFT_L0_MOVED;
                } else {
                    let mut tv = unsafe { core::mem::zeroed::<CSiftPartTailView>() };
                    part_tail_read_inner(rel, &e, &mut tv)?;
                    let c = unsafe { slab_chain_to_append(rel, part_id, tv.l0_head)? };
                    let mut mp: u32 = 0;
                    let mut fr: u32 = 0;
                    unsafe { sift_l0_slab_eff_limits(&mut mp, &mut fr) };
                    let has_room = !c.sealed && ((c.pages + 1) as u32) <= mp;
                    let can_pd = unsafe {
                        super::pg_href_append::slab_pdel_can_place(rel, &e, &tv, dels, ndel)?
                    };
                    if c.live || !has_room || !can_pd {
                        unsafe { part_change_unlock_l0(rel, part_id) };
                    } else {
                        unsafe {
                            super::pg_href_append::slab_widen_bounds_if_head(rel, &e, &tv, bounds)?;
                        }
                        let (guard, x, ho) = unsafe { slab_guard_setup(rel)? };
                        let mut published = false;
                        let mut fused = false;
                        let mut edit = unsafe {
                            super::pg_href_append::init_slab_edit(part_id, key_lo, &mut published)
                        };
                        let inner = (|| -> Result<(), SiftError> {
                            let (sp, pp) = unsafe {
                                super::pg_href_append::slab_alloc_and_begin(
                                    rel,
                                    guard,
                                    &tv,
                                    c"l0_slab_append",
                                    x,
                                )?
                            };
                            if tv.pd_head != INVALID_BLOCK_NUMBER {
                                let _ = unsafe { slab_pdel_place(rel, &e, &tv, dels, ndel, 0, x)? };
                            }
                            let b_nrows = unsafe { *rec0.cast::<u32>() };
                            let b_bytes = unsafe { *rec0.cast::<u8>().add(4).cast::<u32>() };
                            if tv.l0_head == INVALID_BLOCK_NUMBER {
                                let (nb, _) = unsafe {
                                    crate::r3_f2_gp_ffi::bl_pg::bl_blk_open(
                                        rel, sp.blk, 0, false, 0, 0,
                                    )?
                                };
                                let pg = unsafe {
                                    crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 1, nb, true)?
                                };
                                unsafe {
                                    slab_init_page(
                                        pg,
                                        sp.gen_num,
                                        part_id as u32,
                                        INVALID_BLOCK_NUMBER,
                                    );
                                    let sl = sift_r3_pf_page_data(pg).cast::<u8>();
                                    *sl.add(4).cast::<u16>() = SIFT_L0_SLAB_REV;
                                    *sl.add(18).cast::<u16>() = 1;
                                    sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR);
                                    sift_r3_pf_page_seal(pg);
                                    slab_place_batch(pg, rec0, 1, 0);
                                }
                                edit.set_l0_slab = true;
                                edit.new_l0_slab_blk = sp.blk;
                                edit.new_l0_pages = 1;
                                edit.new_l0_rows = u64::from(b_nrows);
                                unsafe {
                                    super::pg_href_append::edit_set_l0_bounds(
                                        &mut edit, false, None, bounds,
                                    );
                                }
                                fused = true;
                            } else {
                                let (buf, pg) =
                                    unsafe { lock_slab_buf(rel, c.tail, part_id as u32, true)? };
                                if (unsafe { sift_r3_pf_page_get_used(pg) } as usize)
                                    + (b_bytes as usize)
                                    <= SIFT_PAGE_PAYLOAD
                                {
                                    let rpg = unsafe {
                                        crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(
                                            rel, x, 1, buf, false,
                                        )?
                                    };
                                    unsafe { slab_place_batch(rpg, rec0, c.pages, c.rows) };
                                    fused = true;
                                } else {
                                    unsafe { bl_unlock_rel_buf(buf) };
                                }
                            }
                            if fused && tv.pd_head == INVALID_BLOCK_NUMBER {
                                let pd_blk =
                                    unsafe { slab_pdel_first(rel, x, pp, part_id, dels, ndel)? };
                                edit.set_pend_del = true;
                                edit.new_pend_del_blk = pd_blk;
                                edit.new_pend_del_pages = 1;
                                edit.new_pend_del_recs = ndel as u64;
                            }
                            if fused {
                                unsafe {
                                    crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 2, 0, false)?
                                };
                                if !edit.set_l0_slab && !committed.is_null() {
                                    unsafe { *committed = true };
                                }
                                if edit.set_l0_slab || edit.set_pend_del {
                                    unsafe { part_tail_commit_heads_inner(rel, &e, &tv, &edit)? };
                                }
                            }
                            Ok(())
                        })();
                        unsafe {
                            slab_guard_teardown(guard, x, ho, published, committed, inner.is_err())
                        };
                        inner?;
                        if fused && ndel > 0 {
                            let mut rr = crate::r3_f2_gp_ffi::bl_pg::bl_req(
                                1,
                                10,
                                rel,
                                key_lo.cast_mut().cast(),
                            );
                            rr.u64s[0] = part_id;
                            unsafe { bl_op_res(5, &mut rr)? };
                        }
                        unsafe { part_change_unlock_l0(rel, part_id) };
                        if fused && edit.set_l0_slab {
                            host_try(|eb| unsafe {
                                sift_r3_l0h_request_flush_try(rel, part_id, key_lo, false, eb)
                            })?;
                        }
                        res_code = if fused {
                            SIFT_L0_APPENDED
                        } else {
                            SIFT_L0_NO_ROOM
                        };
                    }
                }
            }
            Ok(())
        })();
        for i in 0..nrecs.max(0) as usize {
            if !recs[i].is_null() {
                unsafe {
                    if !(*recs[i]).data.is_null() {
                        sift_host_free((*recs[i]).data.cast());
                    }
                    sift_host_free(recs[i].cast());
                }
            }
        }
        run?;
        unsafe { *out = res_code };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
