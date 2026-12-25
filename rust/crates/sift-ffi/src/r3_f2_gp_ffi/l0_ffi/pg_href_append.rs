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

#[inline]
unsafe fn sift_l0_href_room(pg: *const c_char) -> u32 {
    let page_rows = u32::from(unsafe { *pg.cast::<u8>().add(24 + 16).cast::<u16>() });
    (SIFT_L0_HEAPREF_CAP as u32).saturating_sub(page_rows)
}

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

use super::pg_href_io::{
    CHrefIo, CMetaNew, bl_unlock_rel_buf, sift_r3_l0h_href_io_init, sift_r3_l0h_io_rec_begin_try,
    sift_r3_l0h_io_rec_done_try, sift_r3_l0h_request_flush_try,
};
pub unsafe fn sift_r3_l0h_spare_fill_try(h_raw: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut ieb = SiftErrBuf::zeroed();
        if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
            return Err(err_from_buf(SiftStatus::ErrCanceled, &ieb));
        }
        let h = unsafe { &mut *h_raw.cast::<CHrefIo>() };
        let gen0 = if h.nbare > 0 {
            new_gen_inner(h.rel, h.nbare as u32)?
        } else {
            0
        };
        while h.nbare > 0 {
            h.nbare -= 1;
            let i = h.nbare as usize;
            let page = CMetaNew {
                blk: h.bare[i],
                _pad: 0,
                gen_num: gen0 + (i as u64),
            };
            if (h.nspare as usize) < SIFT_L0_FRESH_MAX {
                h.spare[h.nspare as usize] = page;
                h.nspare += 1;
            } else {
                unsafe {
                    crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::meta_new_release_inner(
                        h.rel, page.blk,
                    )?;
                }
            }
        }
        while (h.nspare as usize) < SIFT_L0_FRESH_MAX {
            let m = unsafe {
                crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::meta_new_inner(h.rel, ptr::null_mut())?
            };
            h.spare[h.nspare as usize] = CMetaNew {
                blk: m.blk,
                _pad: 0,
                gen_num: m.gen_id,
            };
            h.nspare += 1;
        }
        let mut blks = [0u32; SIFT_L0_FRESH_MAX];
        for i in 0..h.nspare as usize {
            blks[i] = h.spare[i].blk;
        }
        let mut cr = crate::r3_f2_gp_ffi::bl_pg::bl_req(0, 6, h.rel, blks.as_mut_ptr().cast());
        cr.i32s[2] = h.nspare;
        unsafe { bl_op_res(5, &mut cr)? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0h_spare_release_try(
    h_raw: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let h = unsafe { &mut *h_raw.cast::<CHrefIo>() };
        let mut blks = [0u32; SIFT_L0_FRESH_MAX];
        for i in 0..h.nspare as usize {
            blks[i] = h.spare[i].blk;
        }
        let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(0, 8, h.rel, blks.as_mut_ptr().cast());
        r.p[2] = (&raw mut h.nspare).cast();
        unsafe { bl_op_res(5, &mut r)? };
        r.p[1] = h.bare.as_mut_ptr().cast();
        r.p[2] = (&raw mut h.nbare).cast();
        unsafe { bl_op_res(5, &mut r)? };
        for i in 0..h.nfresh as usize {
            blks[i] = h.fresh[i].blk;
        }
        r.p[1] = blks.as_mut_ptr().cast();
        r.p[2] = (&raw mut h.nfresh).cast();
        unsafe { bl_op_res(5, &mut r)? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0h_spare_abort(h_raw: *mut c_void, holdoff: u32) {
    let h = unsafe { &mut *h_raw.cast::<CHrefIo>() };
    let mut cr = SiftF2BlReq::default();
    cr.i32s[0] = 2;
    cr.i32s[1] = 7;
    cr.p[0] = (&raw mut h.x).cast();
    cr.u32s[0] = holdoff;
    cr.i32s[2] = h.rd;
    unsafe { bl_fast(2, &mut cr) };
    h.rd = 0;
    let mut blks = [0u32; SIFT_L0_FRESH_MAX];
    for i in 0..h.nspare as usize {
        blks[i] = h.spare[i].blk;
    }
    let mut r1 = SiftF2BlReq::default();
    r1.i32s[0] = 2;
    r1.i32s[1] = 15;
    r1.p[0] = h.rel;
    r1.p[1] = blks.as_mut_ptr().cast();
    r1.p[2] = (&raw mut h.nspare).cast();
    unsafe { bl_fast(2, &mut r1) };
    r1.p[1] = h.bare.as_mut_ptr().cast();
    r1.p[2] = (&raw mut h.nbare).cast();
    unsafe { bl_fast(2, &mut r1) };
    for i in 0..h.nfresh as usize {
        blks[i] = h.fresh[i].blk;
    }
    r1.p[1] = blks.as_mut_ptr().cast();
    r1.p[2] = (&raw mut h.nfresh).cast();
    unsafe { bl_fast(2, &mut r1) };
}

fn href_eff_limits() -> (u32, u32, u32) {
    let lim = unsafe {
        sift_host_limit_get(
            c"l0_slab_flush_rows".as_ptr(),
            i64::from(SIFT_L0_SLAB_FLUSH_ROWS),
        )
    } as u32;
    if lim < SIFT_L0_SLAB_FLUSH_ROWS {
        (lim, lim, SIFT_L0_HEAPREF_MAX_PAGES)
    } else {
        (lim, SIFT_L0_HEAPREF_HARD_ROWS, SIFT_L0_HEAPREF_HARD_PAGES)
    }
}

unsafe fn href_page_takes(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    pg: *const c_char,
    n: u32,
    in_place: bool,
) -> Result<bool, SiftError> {
    if unsafe { sift_l0_page_is_dir(pg) } {
        return Ok(false);
    }
    host_try(|eb| unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_expect_try(
            rel,
            pg,
            tail,
            SIFT_PT_L0_SLAB,
            0,
            part_id as u32,
            eb,
        )
    })?;
    let (soft_rows, hard_rows, hard_pages) = href_eff_limits();
    let oltp = n < SIFT_L0_MICRO_MIN;
    let row_lim = if oltp { hard_rows } else { soft_rows };
    let page_lim = if oltp {
        hard_pages
    } else {
        SIFT_L0_HEAPREF_MAX_PAGES
    };
    let sl = unsafe { pg.cast::<u8>().add(24) };
    let flags = unsafe { *sl.add(4).cast::<u16>() };
    let chain_pages = u32::from(unsafe { *sl.add(18).cast::<u16>() });
    let chain_rows = unsafe { *sl.add(20).cast::<u32>() };
    if (flags & SIFT_L0_SLAB_HEAPREF) == 0 {
        return Ok(false);
    }
    if (flags & SIFT_L0_SLAB_SEALED) != 0 && (in_place || !(oltp && hard_rows > soft_rows)) {
        return Ok(false);
    }
    if !(chain_rows < row_lim
        && chain_pages < page_lim
        && chain_rows + n <= page_lim * (SIFT_L0_HEAPREF_CAP as u32))
    {
        return Ok(false);
    }
    Ok(!in_place || unsafe { sift_l0_href_room(pg) } >= n)
}

pub unsafe fn sift_r3_l0h_seal_if_full_try(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    watchdog_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (soft_rows, hard_rows, hard_pages) = href_eff_limits();
        let mut br = SiftF2BlReq::default();
        br.i32s[0] = 1;
        br.i32s[1] = 2;
        br.i32s[2] = 1;
        br.i32s[3] = 1;
        br.u32s[0] = tail;
        br.u32s[1] = part_id as u32;
        br.u32s[2] = u32::from(SIFT_PT_L0_SLAB);
        br.p[0] = rel;
        unsafe { bl_op_res(5, &mut br)? };
        let sl = unsafe { br.p[1].cast::<u8>().add(24) };
        let flags = unsafe { *sl.add(4).cast::<u16>() };
        let cp = u32::from(unsafe { *sl.add(18).cast::<u16>() });
        let cr = unsafe { *sl.add(20).cast::<u32>() };
        unsafe { bl_unlock_rel_buf(br.i32s[4]) };
        let full = cr >= hard_rows || cp >= hard_pages;
        let mut watchdog = full
            || cr >= soft_rows / 2
            || cp >= SIFT_L0_HEAPREF_MAX_PAGES / 2
            || (flags & SIFT_L0_SLAB_SEALED) != 0;
        if full {
            br.i32s[2] = 2;
            unsafe { bl_op_res(5, &mut br)? };
            let sl2 = unsafe { br.p[1].cast::<u8>().add(24) };
            let cp2 = u32::from(unsafe { *sl2.add(18).cast::<u16>() });
            let cr2 = unsafe { *sl2.add(20).cast::<u32>() };
            if cr2 >= hard_rows || cp2 >= hard_pages {
                let mut x = [0u8; 80];
                let mut xr = SiftF2BlReq::default();
                xr.i32s[0] = 1;
                xr.i32s[1] = 3;
                xr.i32s[2] = 0;
                xr.p[0] = rel;
                xr.p[1] = x.as_mut_ptr().cast();
                unsafe { bl_op_res(5, &mut xr)? };
                xr.i32s[2] = 1;
                xr.i32s[3] = br.i32s[4];
                xr.i32s[4] = 0;
                unsafe { bl_op_res(5, &mut xr)? };
                unsafe { sift_l0_href_seal(xr.p[2].cast()) };
                xr.i32s[2] = 2;
                unsafe { bl_op_res(5, &mut xr)? };
                watchdog = true;
            } else {
                unsafe { bl_unlock_rel_buf(br.i32s[4]) };
            }
        }
        unsafe { *watchdog_out = watchdog };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_l0h_note_cold_href_flush() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 4;
    unsafe { bl_fast(2, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0h_append_chain_try(
    rel: *mut c_void,
    entry_raw: *const c_void,
    tv_raw: *mut c_void,
    key_lo: *const u8,
    head: u32,
    refs: *const CL0HeapRef,
    n: u32,
    bounds: *const CL0Bounds,
    tail_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let entry = unsafe { &*entry_raw.cast::<sift_f2_manifest::SiftPartitionEntry>() };
        let tv = unsafe { &mut *tv_raw.cast::<CSiftPartTailView>() };
        if head != INVALID_BLOCK_NUMBER && !bounds.is_null() {
            host_try(|eb| unsafe {
                crate::r3_f2_gp_ffi::l0_ffi::pg_l0::sift_r3_l0_part_tail_widen_bounds_try(
                    rel, entry_raw, tv_raw, bounds, eb,
                )
            })?;
        }
        let mut h = CHrefIo::zeroed();
        unsafe { sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, entry.part_id as u32) };
        let mut loc = CRelFileLocator::default();
        unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
        let run = (|| -> Result<u32, SiftError> {
            let tail = if head == INVALID_BLOCK_NUMBER {
                let k = n.min(SIFT_L0_HEAPREF_CAP as u32);
                host_try(|eb| unsafe { sift_r3_l0h_io_rec_begin_try(&h.io, eb) })?;
                let mut first_b: u32 = INVALID_BLOCK_NUMBER;
                host_try(|eb| unsafe { sift_r3_l0_href_first(&h.io, refs, k, &mut first_b, eb) })?;
                host_try(|eb| unsafe { sift_r3_l0h_io_rec_done_try(&h.io, eb) })?;
                if k < n {
                    let mut tb: u32 = INVALID_BLOCK_NUMBER;
                    host_try(|eb| unsafe {
                        sift_r3_l0_href_chain_append(
                            &h.io,
                            first_b,
                            refs.add(k as usize),
                            n - k,
                            &mut tb,
                            eb,
                        )
                    })?;
                    tb
                } else {
                    first_b
                }
            } else {
                let mut tb: u32 = INVALID_BLOCK_NUMBER;
                host_try(|eb| unsafe {
                    sift_r3_l0_href_chain_append(&h.io, head, refs, n, &mut tb, eb)
                })?;
                tb
            };
            if tail != head {
                let mut cs_pages: u32 = 0;
                let mut cs_count: u64 = 0;
                if tail != INVALID_BLOCK_NUMBER {
                    let mut stamp = unsafe { core::mem::zeroed::<CChainStamp>() };
                    host_try(|eb| unsafe {
                        sift_r3_l0_slab_stamp(rel, entry.part_id, tail, (&raw mut stamp).cast(), eb)
                    })?;
                    cs_pages = stamp.pages;
                    cs_count = stamp.count;
                }
                let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
                edit.part_id = entry.part_id;
                edit.key_lo = key_lo;
                edit.set_l0_slab = true;
                edit.new_l0_slab_blk = tail;
                edit.new_l0_pages = cs_pages;
                edit.new_l0_rows = cs_count;
                unsafe {
                    edit_set_l0_bounds(&mut edit, head != INVALID_BLOCK_NUMBER, Some(tv), bounds)
                };
                unsafe { part_tail_commit_heads_inner(rel, entry, tv, &edit)? };
            }
            Ok(tail)
        })();
        match run {
            Ok(t) => {
                unsafe { *tail_out = t };
                Ok(())
            }
            Err(e) => {
                unsafe { sift_fsm_note_orphans((&raw const loc).cast()) };
                Err(e)
            }
        }
    })();
    unsafe { unit_to_status(res, err) }
}

pub(super) unsafe fn edit_set_l0_bounds(
    edit: &mut CSiftManifestEdit,
    widen_existing: bool,
    tv: Option<&CSiftPartTailView>,
    bounds: *const CL0Bounds,
) {
    if bounds.is_null() {
        return;
    }
    edit.set_l0_bounds = true;
    if let Some(tv) = tv {
        let nb = unsafe {
            crate::f2_fsm_manifest_ffi::manifest_aux::sift_l0_bounds_widen(
                widen_existing,
                (&raw const tv.l0_bounds).cast(),
                bounds.cast(),
            )
        };
        unsafe {
            ptr::copy_nonoverlapping(
                (&raw const nb).cast::<u8>(),
                (&raw mut edit.new_l0_bounds).cast::<u8>(),
                size_of::<CL0Bounds>(),
            );
        }
    } else {
        unsafe {
            ptr::copy_nonoverlapping(
                bounds.cast::<u8>(),
                (&raw mut edit.new_l0_bounds).cast::<u8>(),
                size_of::<CL0Bounds>(),
            );
        }
    }
}

pub(super) unsafe fn slab_pdel_can_place(
    rel: *mut c_void,
    e: &sift_f2_manifest::SiftPartitionEntry,
    tv: &CSiftPartTailView,
    dels: *const c_void,
    ndel: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::pend_del_can_place_inner(
            rel,
            ptr::from_ref(e).cast(),
            ptr::from_ref(tv).cast(),
            dels.cast(),
            ndel,
        )
    }
}

pub(super) unsafe fn slab_widen_bounds_if_head(
    rel: *mut c_void,
    e: &sift_f2_manifest::SiftPartitionEntry,
    tv: &CSiftPartTailView,
    bounds: *const CL0Bounds,
) -> Result<(), SiftError> {
    if tv.l0_head != INVALID_BLOCK_NUMBER && !bounds.is_null() {
        host_try(|eb| unsafe {
            crate::r3_f2_gp_ffi::l0_ffi::pg_l0::sift_r3_l0_part_tail_widen_bounds_try(
                rel,
                ptr::from_ref(e).cast(),
                ptr::from_ref(tv).cast(),
                bounds,
                eb,
            )
        })?;
    }
    Ok(())
}

pub(super) unsafe fn init_slab_edit(
    part_id: u64,
    key_lo: *const u8,
    published: &mut bool,
) -> CSiftManifestEdit {
    let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
    edit.part_id = part_id;
    edit.key_lo = key_lo;
    edit.committed = published;
    edit
}

pub(super) unsafe fn slab_alloc_and_begin(
    rel: *mut c_void,
    guard: *mut u8,
    tv: &CSiftPartTailView,
    fail_tag: &core::ffi::CStr,
    x: *mut u8,
) -> Result<(CMetaNew, CMetaNew), SiftError> {
    let mut sp = CMetaNew {
        blk: INVALID_BLOCK_NUMBER,
        _pad: 0,
        gen_num: 0,
    };
    let mut pp = CMetaNew {
        blk: INVALID_BLOCK_NUMBER,
        _pad: 0,
        gen_num: 0,
    };
    unsafe { alloc_head_pages(rel, guard, tv, &mut sp, &mut pp, fail_tag, x)? };
    Ok((sp, pp))
}

pub(super) unsafe fn slab_guard_setup(
    rel: *mut c_void,
) -> Result<(*mut u8, *mut u8, u32), SiftError> {
    let guard = scope_alloc(1400, false)?.cast::<u8>();
    let x = scope_alloc(80, true)?.cast::<u8>();
    unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_guard_cmd(guard, rel, 0, false) };
    let ho = unsafe { stor_globals().u32s[2] };
    Ok((guard, x, ho))
}

pub(super) unsafe fn slab_guard_teardown(
    guard: *mut u8,
    x: *mut u8,
    ho: u32,
    published: bool,
    committed: *mut bool,
    failed: bool,
) {
    if failed {
        let mut cr = crate::r3_f2_gp_ffi::bl_pg::bl_req(2, 7, x.cast(), ptr::null_mut());
        cr.u32s[0] = ho;
        cr.i32s[2] = 0;
        unsafe { bl_fast(2, &mut cr) };
    } else {
        let mut ar = crate::r3_f2_gp_ffi::bl_pg::bl_req(2, 8, x.cast(), ptr::null_mut());
        unsafe { bl_fast(2, &mut ar) };
    }
    if published && !committed.is_null() {
        unsafe { *committed = true };
    }
    unsafe {
        crate::r3_f2_gp_ffi::bl_pg::bl_guard_cmd(guard, ptr::null_mut(), 2, published);
        sift_host_free(x.cast());
        sift_host_free(guard.cast());
    }
}

pub(super) unsafe fn slab_pdel_place(
    rel: *mut c_void,
    e: &sift_f2_manifest::SiftPartitionEntry,
    tv: &CSiftPartTailView,
    dels: *const c_void,
    ndel: c_int,
    pb: c_int,
    x: *mut u8,
) -> Result<*mut c_char, SiftError> {
    unsafe {
        crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::pend_del_place_inner(
            x.cast(),
            rel,
            ptr::from_ref(e).cast(),
            ptr::from_ref(tv).cast(),
            pb,
            dels.cast(),
            ndel,
        )
        .map(|p| p.cast())
    }
}

pub(super) unsafe fn slab_pdel_first(
    rel: *mut c_void,
    x: *mut u8,
    pp: CMetaNew,
    part_id: u64,
    dels: *const c_void,
    ndel: c_int,
) -> Result<u32, SiftError> {
    let page = crate::r3_f2_gp_ffi::del_ops_ffi::CMetaNew {
        blk: pp.blk,
        _pad: 0,
        gen_id: pp.gen_num,
    };
    unsafe {
        crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::pend_del_first_inner(
            x.cast(),
            rel,
            page,
            part_id,
            dels.cast(),
            ndel,
        )
    }
}

pub(super) unsafe fn alloc_head_pages(
    rel: *mut c_void,
    guard: *mut u8,
    tv: &CSiftPartTailView,
    slab_page: &mut CMetaNew,
    pend_page: &mut CMetaNew,
    fail_tag: &core::ffi::CStr,
    x: *mut u8,
) -> Result<(), SiftError> {
    if tv.l0_head == INVALID_BLOCK_NUMBER {
        let m = unsafe {
            crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::meta_new_inner(rel, guard.cast())?
        };
        *slab_page = CMetaNew {
            blk: m.blk,
            _pad: 0,
            gen_num: m.gen_id,
        };
    }
    if tv.pd_head == INVALID_BLOCK_NUMBER {
        let m = unsafe {
            crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::meta_new_inner(rel, guard.cast())?
        };
        *pend_page = CMetaNew {
            blk: m.blk,
            _pad: 0,
            gen_num: m.gen_id,
        };
    }
    if unsafe { bl_dsm_fail(fail_tag) } {
        return Err(SiftError::Limit {
            msg: format!(
                "sift test: the pages of a new slab were taken and its append failed ({})",
                fail_tag.to_string_lossy()
            ),
            detail: String::new(),
            hint: String::new(),
        });
    }
    let mut xr = SiftF2BlReq::default();
    xr.i32s[0] = 1;
    xr.i32s[1] = 3;
    xr.i32s[2] = 0;
    xr.p[0] = rel;
    xr.p[1] = x.cast();
    unsafe { bl_op_res(5, &mut xr) }
}

pub(super) unsafe fn part_change_unlock_l0(rel: *mut c_void, part_id: u64) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 10;
    r.p[0] = rel;
    r.u64s[0] = part_id;
    r.i32s[2] = 0;
    unsafe { bl_fast(2, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0h_append_deleting_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    refs: *const CL0HeapRef,
    n: u32,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut e = sift_f2_manifest::SiftPartitionEntry::default();
        if !lock_range_impl(rel, part_id, key_lo, key_hi, (&raw mut e).cast())? {
            unsafe { *out = SIFT_L0_MOVED };
            return Ok(());
        }
        let mut tv = unsafe { core::mem::zeroed::<CSiftPartTailView>() };
        part_tail_read_inner(rel, &e, &mut tv)?;
        let ho = unsafe { stor_globals().u32s[2] };
        let mut tbr = SiftF2BlReq::default();
        tbr.i32s[0] = 2;
        tbr.i32s[1] = 14;
        tbr.p[0] = (&raw const e).cast_mut().cast();
        unsafe { bl_fast(2, &mut tbr) };
        let would_widen = tbr.i32s[2] != 0
            && tv.l0_head != INVALID_BLOCK_NUMBER
            && !bounds.is_null()
            && !unsafe { sift_l0_bounds_contains((&raw const tv.l0_bounds).cast(), bounds.cast()) };
        let mut pd_buf: c_int = 0;
        let mut l0_buf: c_int = 0;
        if tv.l0_head != INVALID_BLOCK_NUMBER && tv.pd_head != INVALID_BLOCK_NUMBER && !would_widen
        {
            let mut legacy_fwd = false;
            pd_buf = unsafe {
                crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::pend_del_try_lock_inner(
                    rel,
                    (&raw const e).cast(),
                    (&raw const tv).cast(),
                    dels.cast(),
                    ndel,
                    &mut legacy_fwd,
                )?
            };
            if pd_buf != 0 {
                let mut br = SiftF2BlReq::default();
                br.i32s[0] = 1;
                br.i32s[1] = 2;
                br.i32s[2] = 2;
                br.i32s[3] = 0;
                br.u32s[0] = tv.l0_head;
                br.p[0] = rel;
                unsafe { bl_op_res(5, &mut br)? };
                let lb = br.i32s[4];
                if !unsafe { href_page_takes(rel, part_id, tv.l0_head, br.p[1].cast(), n, true)? } {
                    unsafe {
                        bl_unlock_rel_buf(lb);
                        bl_unlock_rel_buf(pd_buf);
                        part_change_unlock_l0(rel, part_id);
                        *out = SIFT_L0_NO_ROOM;
                    }
                    return Ok(());
                }
                l0_buf = lb;
            } else if !legacy_fwd {
                unsafe {
                    part_change_unlock_l0(rel, part_id);
                    *out = SIFT_L0_NO_ROOM;
                }
                return Ok(());
            }
        }
        if pd_buf == 0 {
            let mut room = if tv.l0_head == INVALID_BLOCK_NUMBER {
                n <= SIFT_L0_HEAPREF_CAP as u32
            } else {
                false
            };
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                let mut br = SiftF2BlReq::default();
                br.i32s[0] = 1;
                br.i32s[1] = 2;
                br.i32s[2] = 1;
                br.i32s[3] = 0;
                br.u32s[0] = tv.l0_head;
                br.p[0] = rel;
                unsafe { bl_op_res(5, &mut br)? };
                let r_ok =
                    unsafe { href_page_takes(rel, part_id, tv.l0_head, br.p[1].cast(), n, true) };
                unsafe { bl_unlock_rel_buf(br.i32s[4]) };
                room = r_ok?;
            }
            let can_pd = unsafe { slab_pdel_can_place(rel, &e, &tv, dels, ndel)? };
            if !room || !can_pd {
                unsafe {
                    part_change_unlock_l0(rel, part_id);
                    *out = SIFT_L0_NO_ROOM;
                }
                return Ok(());
            }
            unsafe { slab_widen_bounds_if_head(rel, &e, &tv, bounds)? };
        }
        let (guard, x, _ho2) = unsafe { slab_guard_setup(rel)? };
        let mut published = false;
        let mut head_ready = false;
        let mut edit = unsafe { init_slab_edit(part_id, key_lo, &mut published) };
        let run = (|| -> Result<(), SiftError> {
            let (slab_page, pend_page) =
                unsafe { slab_alloc_and_begin(rel, guard, &tv, c"l0_href_append", x)? };
            let mut pd_pg: *mut c_char = ptr::null_mut();
            if tv.pd_head != INVALID_BLOCK_NUMBER {
                let pb = pd_buf;
                pd_buf = 0;
                pd_pg = unsafe { slab_pdel_place(rel, &e, &tv, dels, ndel, pb, x)? };
            } else {
                let pd_blk = unsafe { slab_pdel_first(rel, x, pend_page, part_id, dels, ndel)? };
                edit.set_pend_del = true;
                edit.new_pend_del_blk = pd_blk;
                edit.new_pend_del_pages = 1;
                edit.new_pend_del_recs = ndel as u64;
            }
            let pg: *mut c_char = if tv.l0_head != INVALID_BLOCK_NUMBER {
                let mut lb = l0_buf;
                l0_buf = 0;
                if lb == 0 {
                    lb = unsafe {
                        crate::r3_f2_gp_ffi::bl_pg::bl_blk_open(rel, tv.l0_head, 2, false, 0, 0)?.0
                    };
                }
                unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 1, lb, false)? }
            } else {
                let (nb, _) = unsafe {
                    crate::r3_f2_gp_ffi::bl_pg::bl_blk_open(rel, slab_page.blk, 0, false, 0, 0)?
                };
                let p = unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 1, nb, true)? };
                unsafe {
                    sift_r3_pf_page_init_part(
                        p,
                        SIFT_PT_L0_SLAB,
                        slab_page.gen_num,
                        part_id as u32,
                    );
                    sift_l0_href_format(p, INVALID_BLOCK_NUMBER, 1, 0);
                }
                edit.set_l0_slab = true;
                edit.new_l0_slab_blk = slab_page.blk;
                edit.new_l0_pages = 1;
                edit.new_l0_rows = u64::from(n);
                unsafe { edit_set_l0_bounds(&mut edit, false, None, bounds) };
                p
            };
            unsafe { sift_l0_href_add(pg, refs, n) };
            if !pd_pg.is_null() {
                let pd = unsafe { pd_pg.cast::<u8>().add(24) };
                let pflags = unsafe { *pd.add(4).cast::<u16>() };
                let pnext = unsafe { *pd.add(12).cast::<u32>() };
                let pmax = unsafe { *pd.add(24).cast::<u64>() };
                let mut wr = crate::r3_f2_gp_ffi::bl_pg::bl_req(1, 9, rel, ptr::null_mut());
                unsafe { bl_op_res(5, &mut wr)? };
                head_ready = (pflags
                    & (SIFT_PEND_DEL_SETTLED | SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_SLAB))
                    == 0
                    && pnext == INVALID_BLOCK_NUMBER
                    && pmax >= 3
                    && (wr.u32s[0] & SIFT_PEND_DEL_WAIT_INDEX) == 0;
            }
            unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_xlog_cmd(rel, x, 2, 0, false)? };
            if edit.set_l0_slab || edit.set_pend_del {
                unsafe { part_tail_commit_heads_inner(rel, &e, &tv, &edit)? };
            }
            Ok(())
        })();
        if let Err(err_v) = run {
            let mut z = [0u8; 80];
            let mut cr =
                crate::r3_f2_gp_ffi::bl_pg::bl_req(2, 7, z.as_mut_ptr().cast(), ptr::null_mut());
            cr.u32s[0] = ho;
            cr.i32s[2] = l0_buf;
            unsafe { bl_fast(2, &mut cr) };
            cr.p[0] = x.cast();
            cr.i32s[2] = pd_buf;
            unsafe {
                bl_fast(2, &mut cr);
                crate::r3_f2_gp_ffi::bl_pg::bl_guard_cmd(guard, ptr::null_mut(), 2, published);
                sift_host_free(x.cast());
                sift_host_free(guard.cast());
            }
            return Err(err_v);
        }
        unsafe {
            crate::r3_f2_gp_ffi::bl_pg::bl_guard_cmd(guard, ptr::null_mut(), 1, false);
            sift_host_free(x.cast());
            sift_host_free(guard.cast());
        }
        if edit.set_l0_slab || edit.set_pend_del {
            let mut rr = SiftF2BlReq::default();
            rr.i32s[0] = 1;
            rr.i32s[1] = 10;
            rr.p[0] = rel;
            rr.u64s[0] = part_id;
            rr.p[1] = key_lo.cast_mut().cast();
            unsafe { bl_op_res(5, &mut rr)? };
        } else {
            let mut rr = SiftF2BlReq::default();
            rr.i32s[0] = 1;
            rr.i32s[1] = 11;
            rr.i32s[3] = i32::from(head_ready);
            rr.p[0] = rel;
            rr.p[1] = (&raw const e).cast_mut().cast();
            rr.p[2] = (&raw const tv).cast_mut().cast();
            unsafe { bl_op_res(5, &mut rr)? };
        }
        unsafe { part_change_unlock_l0(rel, part_id) };
        if edit.set_l0_slab {
            host_try(|eb| unsafe {
                sift_r3_l0h_request_flush_try(rel, part_id, key_lo, false, eb)
            })?;
        }
        unsafe { *out = SIFT_L0_APPENDED };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
