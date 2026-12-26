//! Format 2 tail holder collection, relist, and manifest rehoming
//! (replaces `src/host_pg/f2_tail_pg_collect.c`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PAGE_PAYLOAD};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::SIFT_PARTLIST_CAP;
use sift_f2_wire::tail_pass::admit::{self, List as AdmitList, Window as AdmitWindow};
use sift_f2_wire::tail_pass::collect::{
    admit_holder_step, dv_extents_hi, movable_part_meta_hi, rehome_list_action, summarize_extents,
};
use sift_f2_wire::tail_plan::{Extent, Span};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CExtent, pg_free};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::pg_prims::meta_manifest_version;
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::delvec_ffi::sift_r3_dv_extents;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_blocks;
use crate::r3_f2_gp_ffi::f2_part_ffi::sift_r3_part_open;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};

use super::prims::{
    CTail, CTailItem, CTailList, CTailPart, CTailResume, SIFT_FSM_REHOME_SLACK,
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_TAIL_LIST_PAGES, SIFT_TAIL_MOVE_HOLDERS,
    TAIL_PART, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_tail_fsm_action_try, sift_f2s3_tail_fsm_is_meta_try,
    sift_f2s3_tail_fsm_move_meta_below_try, sift_f2s3_tail_mcxt_alloc_in_try,
    sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current, sift_f2s3_tail_mf_commit_flag_try,
    sift_f2s3_tail_mf_leaf_from_try, sift_f2s3_tail_mf_parts_bounded_try,
    sift_f2s3_tail_mf_relist_try, sift_f2s3_tail_mf_scopedir_from_try,
    sift_f2s3_tail_mf_stream_partlist_try, sift_f2s3_tail_misc_try,
    sift_f2s3_tail_part_open_desc_try, sift_f2s3_tail_visit,
};

pub(super) unsafe fn sample_tail(t: &CTail) {
    if !t.resume.is_null() {
        // SAFETY: `t.cx` is a valid PG MemoryContext.
        let bytes = unsafe { sift_f2s3_tail_mcxt_bytes(t.cx, true) };
        // SAFETY: `t.resume` is live.
        let r = unsafe { &mut *t.resume };
        if bytes > r.peak {
            r.peak = bytes;
        }
    }
}

pub(super) unsafe fn slab_run_start(rel: *mut c_void, high_water: u32) -> Result<u32, SiftError> {
    // SAFETY: testing phase counter.
    unsafe { sift_f2s3_tail_visit(1) };
    let mut lo = high_water;
    let mut eb = SiftErrBuf::zeroed();
    while lo > 0 {
        let mut is_meta = false;
        // SAFETY: `sift_f2s3_tail_fsm_is_meta_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_tail_fsm_is_meta_try(rel, lo - 1, &mut is_meta, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if !is_meta {
            break;
        }
        lo -= 1;
    }
    Ok(lo)
}

unsafe fn alloc_in(cx: *mut c_void, bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_tail_mcxt_alloc_in_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_tail_mcxt_alloc_in_try(cx, bytes.max(1), zero, &mut out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(out)
}

pub(super) unsafe fn tail_add(
    rel: *mut c_void,
    t: &mut CTail,
    kind: u32,
    it: CTailItem,
    ext: *const Extent,
    n: usize,
    mut part: CTailPart,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut is_meta = Vec::with_capacity(n);
    // SAFETY: `ext` holds `n` readable extents.
    let exts = unsafe { opt_slice(ext, n) };
    for e in exts {
        let mut m = false;
        // SAFETY: `sift_f2s3_tail_fsm_is_meta_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_tail_fsm_is_meta_try(rel, e.start, &mut m, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        is_meta.push(m);
    }
    let span = summarize_extents(kind, t.slab_lo, t.high_water, exts, &is_meta);
    if t.n == t.cap {
        let old_n = usize::try_from(t.n).unwrap_or(0);
        let cap = (old_n * 2).max(64);
        let new_span = unsafe { alloc_in(t.cx, cap * size_of::<Span>(), false)? }.cast::<Span>();
        let new_item =
            unsafe { alloc_in(t.cx, cap * size_of::<CTailItem>(), false)? }.cast::<CTailItem>();
        let new_part =
            unsafe { alloc_in(t.cx, cap * size_of::<CTailPart>(), false)? }.cast::<CTailPart>();
        if old_n > 0 {
            // SAFETY: copies existing arrays into grown buffers in `t.cx`.
            unsafe {
                ptr::copy_nonoverlapping(t.span, new_span, old_n);
                ptr::copy_nonoverlapping(t.item, new_item, old_n);
                ptr::copy_nonoverlapping(t.part, new_part, old_n);
                pg_free(t.span.cast());
                pg_free(t.item.cast());
                pg_free(t.part.cast());
            }
        }
        t.span = new_span;
        t.item = new_item;
        t.part = new_part;
        t.cap = cap as c_int;
    }
    if part.nstream > 0 {
        let ns = part.nstream as usize;
        let dst = unsafe { alloc_in(t.cx, ns * size_of::<Extent>(), false)? }.cast::<Extent>();
        // SAFETY: copies stream extents into `t.cx`.
        unsafe { ptr::copy_nonoverlapping(part.stream, dst, ns) };
        part.stream = dst;
    }
    let idx = t.n as usize;
    // SAFETY: `idx < cap`.
    unsafe {
        *t.span.add(idx) = span;
        *t.part.add(idx) = part;
        *t.item.add(idx) = it;
    }
    t.n += 1;
    // SAFETY: samples `t.cx` peak memory.
    unsafe { sample_tail(t) };
    Ok(())
}

pub(super) unsafe fn movable_part(t: &CTail, p: *const CSiftPart) -> CTailPart {
    let mut m = CTailPart::default();
    if p.is_null() {
        return m;
    }
    // SAFETY: `p` is a valid opened `SiftPart`.
    let pr = unsafe { &*p };
    if pr.is_packed {
        return m;
    }
    if t.resume.is_null() {
        m.stream = pr.extents.cast::<Extent>();
        m.nstream = pr.hdr.total_extents as c_int;
    }
    let np = usize::try_from(pr.nextlist_pages).unwrap_or(0);
    // SAFETY: `pr.extlist_pages` holds `np` block numbers.
    let pages = unsafe { opt_slice(pr.extlist_pages, np) };
    m.meta_hi = movable_part_meta_hi(t.slab_lo, t.high_water, pr.header_blk, pages);
    m
}

pub(super) unsafe fn admit_holder(t: &mut CTail, part: *const CSiftPart, extra: u64) -> bool {
    if t.resume.is_null() {
        return true;
    }
    // SAFETY: `t.resume` is live.
    let r = unsafe { &mut *t.resume };
    let nextlist = if part.is_null() {
        0u64
    } else {
        // SAFETY: `part` is valid.
        u64::try_from(unsafe { (*part).nextlist_pages }).unwrap_or(0)
    };
    let a = admit_holder_step(t.n, r.limit, r.blocks, nextlist, extra);
    if !a.admitted {
        r.incomplete = a.incomplete;
    }
    r.blocks = a.next_blocks;
    a.admitted
}

pub(super) unsafe fn part_blocks_try(
    part: *const CSiftPart,
) -> Result<(*mut Extent, usize), SiftError> {
    let mut ext = ptr::null_mut();
    let mut n: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_blocks` returns `SiftStatus` without longjmping.
    let st = unsafe { sift_r3_part_blocks(part.cast(), &mut n, &mut ext, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((ext.cast::<Extent>(), usize::try_from(n).unwrap_or(0)))
}

unsafe fn dv_extents_try(
    rel: *mut c_void,
    d: *const CSiftPartDesc,
) -> Result<(*mut Extent, usize), SiftError> {
    let mut ext = ptr::null_mut();
    let mut n: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_dv_extents` returns `SiftStatus` without longjmping.
    let st = unsafe { sift_r3_dv_extents(rel, d.cast(), &mut ext, &mut n, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((ext.cast::<Extent>(), usize::try_from(n).unwrap_or(0)))
}

pub(super) unsafe fn part_open_try(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_open` returns `SiftStatus` without longjmping.
    let st = unsafe { sift_r3_part_open(rel, header_blk, part_gen, part_id, &mut out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(out.cast::<CSiftPart>())
}

#[inline]
pub(super) fn inline_extents_of(p: &CSiftPart) -> u32 {
    let used = (p.hdr.extents_off as usize) + (p.hdr.inline_meta_len as usize);
    (SIFT_PAGE_PAYLOAD.saturating_sub(used) / size_of::<CExtent>()) as u32
}

unsafe fn add_part(
    rel: *mut c_void,
    t: &mut CTail,
    e: *const CSiftPartitionEntry,
    d: &CSiftPartDesc,
) -> Result<bool, SiftError> {
    // SAFETY: switches into `t.scan` for scratch allocations, always restores `old`.
    let old = unsafe { sift_f2s3_chk_mcxt_switch(t.scan) };
    let res = (|| -> Result<(*mut CSiftPart, Vec<Extent>, CTailPart), SiftError> {
        let remote = (d.ext_flags & SIFT_PART_EXT_REMOTE) != 0;
        let packed = (u32::from(d.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0;
        let resuming = !t.resume.is_null();
        let mut p = ptr::null_mut();
        if !remote && !(resuming && packed) {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `e` is valid.
            let pid = unsafe { (*e).part_id as u32 };
            // SAFETY: `sift_f2s3_tail_part_open_desc_try` uses `SIFT_HOST_TRY`.
            let st = unsafe { sift_f2s3_tail_part_open_desc_try(rel, d, pid, &mut p, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        let mut exts = Vec::new();
        if !resuming && !remote {
            let (ep, en) = unsafe { part_blocks_try(p)? };
            // SAFETY: `ep` holds `en` extents.
            exts.extend_from_slice(unsafe { opt_slice(ep, en) });
        }
        // SAFETY: `p` is null or valid.
        let mut m = unsafe { movable_part(t, p) };
        if !resuming && d.dv_blk != INVALID_BLOCK_NUMBER {
            let (dvp, ndv) = unsafe { dv_extents_try(rel, d)? };
            // SAFETY: `dvp` holds `ndv` extents.
            let dv_sl = unsafe { opt_slice(dvp, ndv) };
            exts.extend_from_slice(dv_sl);
            m.dv_hi = m.dv_hi.max(dv_extents_hi(t.slab_lo, t.high_water, dv_sl));
            if !p.is_null() && unsafe { !(*p).is_packed } {
                m.dv_blocks = d.dv_nblocks;
            }
        }
        Ok((p, exts, m))
    })();
    // SAFETY: restores caller context.
    unsafe { sift_f2s3_chk_mcxt_switch(old) };
    let (p, exts, m) = res?;
    // SAFETY: `p` is alive in `t.scan` until reset below.
    if unsafe { !admit_holder(t, p, 0) } {
        return Ok(false);
    }
    let item = CTailItem {
        entry: e,
        packed: (u32::from(d.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0,
        level: u16::from(d.level),
        generation: d.part_gen,
        ..CTailItem::default()
    };
    // SAFETY: `exts` slice is valid for this call.
    unsafe { tail_add(rel, t, TAIL_PART, item, exts.as_ptr(), exts.len(), m)? };
    // SAFETY: resets per-holder scratch context.
    unsafe { pg_mcxt_reset(t.scan) };
    Ok(true)
}

use super::collect_scopes::add_scopes;

unsafe fn fsm_action_u64(rel: *mut c_void, action: c_int, a: u64) -> Result<u64, SiftError> {
    let mut out = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_tail_fsm_action_try(rel, action, a, 0, &mut out, ptr::null_mut(), &mut eb)
    };
    crate::f2d_storage_ffi::check_eb(st, &eb)?;
    Ok(out)
}

fn list_shape(list: &CTailList) -> AdmitList {
    let head = if !list.parts.is_null() && list.nparts > 0 {
        // SAFETY: `list.parts` has at least one element.
        Some(unsafe { &*list.parts })
    } else {
        None
    };
    AdmitList {
        parts: list.entry.nparts,
        listed: list.nparts,
        highest: list.highest,
        tail: partentry_disk_tail_blk(&list.entry),
        head_block: head.map_or(INVALID_BLOCK_NUMBER, |h| h.header_blk),
        head_packed: head.is_some_and(|h| (u32::from(h.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0),
        page_parts: SIFT_PARTLIST_CAP as u32,
    }
}

/// Collects a bounded window of tail holders from the manifest directory and scopes.
pub(super) unsafe fn tail_collect(
    rel: *mut c_void,
    high_water: u32,
    nscopes: c_int,
    slab_lo: u32,
    key: &mut [u8; SIFT_BOUND_BYTES],
    resume: *mut CTailResume,
) -> Result<CTail, SiftError> {
    // SAFETY: testing phase counter.
    unsafe { sift_f2s3_tail_visit(2) };
    let mut eb = SiftErrBuf::zeroed();
    let cx = unsafe { sift_f2s3_tail_mcxt_current() };
    let mut scan_cx = ptr::null_mut();
    // SAFETY: creates scratch context in current context.
    let st = unsafe {
        sift_f2s3_chk_mcxt_create_try(c"sift tail holder".as_ptr(), &mut scan_cx, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut t = CTail {
        resume,
        lists: ptr::null_mut(),
        nlists: 0,
        complete: false,
        cx,
        scan: scan_cx,
        high_water,
        slab_lo,
        slab_pins: false,
        span: ptr::null_mut(),
        item: ptr::null_mut(),
        part: ptr::null_mut(),
        n: 0,
        cap: 0,
    };

    let res = (|| -> Result<(), SiftError> {
        let resuming = !resume.is_null();
        let limit = if resuming {
            // SAFETY: `resume` is live.
            let r = unsafe { &mut *resume };
            r.blocks = 0;
            usize::try_from(r.limit).unwrap_or(0)
        } else {
            SIFT_TAIL_MOVE_HOLDERS
        };
        t.lists = unsafe { alloc_in(cx, limit.max(1) * size_of::<CTailList>(), true)? }.cast();
        if !resuming && slab_lo < high_water {
            t.slab_pins = unsafe { fsm_action_u64(rel, 6, u64::from(slab_lo))? } > 0;
        }
        let mut left = SIFT_TAIL_LIST_PAGES;
        let mut holders = limit as c_int;
        let mut all_lists = true;
        let first = key[0] == 0;

        while !resuming || unsafe { !(*resume).directory_done } {
            // SAFETY: `CSiftManifestRead` is POD.
            let mut leaf: CSiftManifestRead = unsafe { zeroed() };
            let mut path_hi = 0u32;
            // SAFETY: `sift_f2s3_tail_mf_leaf_from_try` uses `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_f2s3_tail_mf_leaf_from_try(rel, key.as_ptr(), &mut leaf, &mut path_hi, &mut eb)
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            let mut full = false;
            let leaf_res = (|| -> Result<(), SiftError> {
                let nleaf = usize::try_from(leaf.n).unwrap_or(0);
                // SAFETY: `leaf.entries` holds `nleaf` entries.
                let ents = unsafe { opt_slice(leaf.entries, nleaf) };
                for (i, e) in ents.iter().enumerate() {
                    if (t.nlists as usize) >= limit || left <= 0 {
                        break;
                    }
                    if e.nparts == 0 {
                        key.copy_from_slice(&e.key_hi);
                        continue;
                    }
                    if t.nlists > 0 && (e.nparts as i64) > i64::from(holders) {
                        full = true;
                        break;
                    }
                    // SAFETY: `t.nlists < limit`.
                    let list = unsafe { &mut *t.lists.add(t.nlists as usize) };
                    let before = left;
                    let start = if resuming {
                        // SAFETY: `resume` is live.
                        unsafe { (*resume).offset }
                    } else {
                        0
                    };
                    let (pages, streamed) = if resuming {
                        let mut reads: c_int = 0;
                        // SAFETY: `sift_f2s3_tail_mf_stream_partlist_try` uses `SIFT_HOST_TRY`.
                        let st = unsafe {
                            sift_f2s3_tail_mf_stream_partlist_try(
                                rel,
                                e,
                                start,
                                holders,
                                &mut list.parts,
                                &mut list.nparts,
                                &mut list.highest,
                                &mut reads,
                                &mut eb,
                            )
                        };
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &eb));
                        }
                        left -= left.min(reads);
                        (reads, true)
                    } else {
                        let mut avail = left;
                        // SAFETY: `sift_f2s3_tail_mf_parts_bounded_try` uses `SIFT_HOST_TRY`.
                        let st = unsafe {
                            sift_f2s3_tail_mf_parts_bounded_try(
                                rel,
                                e,
                                &mut list.nparts,
                                &mut avail,
                                &mut list.highest,
                                &mut list.parts,
                                &mut eb,
                            )
                        };
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &eb));
                        }
                        left = avail;
                        (before - left, false)
                    };
                    list.entry = *e;
                    let shape = list_shape(list);
                    if resuming {
                        // SAFETY: `resume` is live.
                        let r = unsafe { &mut *resume };
                        if usize::try_from(e.nparts).unwrap_or(0) > SIFT_PARTLIST_CAP
                            && r.prepared != e.part_id
                            && shape.needs_checkpoint(pages, slab_lo)
                        {
                            if t.nlists == 0 {
                                r.checkpoint = *e;
                            }
                            full = true;
                            break;
                        }
                    }
                    if list.parts.is_null() {
                        all_lists = false;
                        if t.nlists > 0 {
                            full = true;
                            break;
                        }
                        // op 3 = `sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, part_id, key_lo)`.
                        let st = unsafe {
                            sift_f2s3_tail_misc_try(
                                rel,
                                3,
                                e.part_id,
                                0,
                                e.key_lo.as_ptr().cast(),
                                &mut eb,
                            )
                        };
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &eb));
                        }
                        if resuming {
                            // SAFETY: `resume` is live.
                            unsafe { (*resume).incomplete = true };
                            full = true;
                            break;
                        }
                    }
                    list.path_hi = if i == 0 { path_hi } else { 0 };
                    if resuming {
                        // SAFETY: testing phase counter.
                        unsafe { sift_f2s3_tail_visit(3) };
                        // SAFETY: `resume` is live.
                        let r = unsafe { &mut *resume };
                        let win = AdmitWindow {
                            holders,
                            pages,
                            cut: slab_lo,
                            offset: r.offset,
                            limit: r.limit,
                            streamed,
                        };
                        let a = admit::admit(&shape, &win, &mut left);
                        r.prepared = 0;
                        if a.sliced {
                            // SAFETY: advances `list.parts` by `a.skip`.
                            list.parts = unsafe { list.parts.add(a.skip as usize) };
                            list.nparts = a.take;
                            r.offset = a.offset;
                        }
                        if !a.admitted {
                            r.incomplete = t.nlists == 0;
                            full = true;
                            break;
                        }
                    }
                    let list_idx = t.nlists as usize;
                    t.nlists += 1;
                    holders -= holders.min(list.nparts);
                    let list_nparts = list.nparts;
                    let list_parts = list.parts;
                    // SAFETY: `list_idx < limit`.
                    let entry_ptr = unsafe { &raw const (*t.lists.add(list_idx)).entry };
                    for p in 0..list_nparts {
                        // SAFETY: `p < list_nparts`.
                        let desc = unsafe { &*list_parts.add(p as usize) };
                        if unsafe { !add_part(rel, &mut t, entry_ptr, desc)? } {
                            if resuming {
                                // SAFETY: `resume` is live.
                                unsafe { (*resume).offset = start + p };
                            }
                            // SAFETY: updates truncated list count.
                            unsafe { (*t.lists.add(list_idx)).nparts = p };
                            if p == 0 {
                                t.nlists -= 1;
                            }
                            full = true;
                            break;
                        }
                    }
                    if full || (resuming && unsafe { (*resume).offset != 0 }) {
                        full = true;
                        break;
                    }
                    key.copy_from_slice(&e.key_hi);
                }
                Ok(())
            })();
            if !leaf.entries.is_null() {
                // SAFETY: frees PG-allocated leaf entries.
                unsafe { pg_free(leaf.entries.cast()) };
            }
            leaf_res?;
            if full {
                break;
            }
            if key[0] == 0 {
                if resuming {
                    // SAFETY: `resume` is live.
                    unsafe { (*resume).directory_done = true };
                }
                break;
            }
            if (t.nlists as usize) == limit || left <= 0 {
                break;
            }
        }
        t.complete = first && key[0] == 0 && all_lists;
        let do_scopes = if resuming {
            // SAFETY: `resume` is live.
            unsafe { (*resume).directory_done }
        } else {
            first
        };
        if do_scopes && nscopes > 0 {
            // SAFETY: `rel`, `t` are valid.
            unsafe { add_scopes(rel, &mut t, high_water)? };
        }
        // SAFETY: samples `t.cx`.
        unsafe { sample_tail(&t) };
        Ok(())
    })();

    // SAFETY: always deletes `t.scan`.
    unsafe { pg_mcxt_delete(t.scan) };
    t.scan = ptr::null_mut();
    res?;
    Ok(t)
}

pub(super) unsafe fn tail_relist(
    rel: *mut c_void,
    e: &CSiftPartitionEntry,
    version: u64,
) -> Result<bool, SiftError> {
    // SAFETY: testing phase counter.
    unsafe { sift_f2s3_tail_visit(4) };
    let mut committed = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_tail_mf_relist_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_tail_mf_relist_try(rel, e, version, &mut committed, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(committed)
}

pub(super) unsafe fn tail_rehome_manifest(
    rel: *mut c_void,
    lo: u32,
    t: &CTail,
) -> Result<bool, SiftError> {
    // SAFETY: testing phase counter.
    unsafe { sift_f2s3_tail_visit(5) };
    let mut eb = SiftErrBuf::zeroed();
    let mut relist_reserved = false;
    let nlists = usize::try_from(t.nlists).unwrap_or(0);
    // SAFETY: `t.lists` holds `nlists` entries.
    let lists = unsafe { opt_slice(t.lists, nlists) };
    for list in lists {
        let e = &list.entry;
        let shape = list_shape(list);
        let act = rehome_list_action(
            list.highest,
            partentry_disk_tail_blk(e),
            list.path_hi,
            lo,
            shape.packed_swap(lo),
        ) as u8;
        if act == 0 {
            continue;
        }
        if act == 1 {
            if !relist_reserved {
                let used = unsafe { fsm_action_u64(rel, 7, u64::from(lo))? };
                let mut moved = false;
                let pages = (used as u32).saturating_add(SIFT_FSM_REHOME_SLACK);
                let st = unsafe {
                    sift_f2s3_tail_fsm_move_meta_below_try(rel, lo, pages, &mut moved, &mut eb)
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                relist_reserved = true;
            }
            // SAFETY: reads current manifest version.
            let ver = unsafe { meta_manifest_version(rel)? };
            if unsafe { !tail_relist(rel, e, ver)? } {
                return Ok(false);
            }
        } else {
            // SAFETY: `sift_f2s3_tail_mf_commit_flag_try` uses `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_f2s3_tail_mf_commit_flag_try(
                    rel,
                    e.part_id,
                    e.key_lo.as_ptr(),
                    act == 3,
                    false,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        // action 3 = `sift_fsm_reclaim_exclusive(rel, true)`.
        let st = unsafe {
            sift_f2s3_tail_fsm_action_try(rel, 3, 0, 0, ptr::null_mut(), ptr::null_mut(), &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    if nlists > 0 && !t.resume.is_null() && unsafe { (*t.resume).directory_done } {
        let mut has_sdir = false;
        // SAFETY: `sift_f2s3_tail_mf_scopedir_from_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_tail_mf_scopedir_from_try(rel, lo, &mut has_sdir, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if has_sdir {
            let e = &lists[0].entry;
            let st = unsafe {
                sift_f2s3_tail_mf_commit_flag_try(
                    rel,
                    e.part_id,
                    e.key_lo.as_ptr(),
                    false,
                    true,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            let st = unsafe {
                sift_f2s3_tail_fsm_action_try(
                    rel,
                    3,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
    }
    Ok(true)
}
