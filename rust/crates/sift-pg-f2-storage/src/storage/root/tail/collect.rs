//! Format 2 tail holder collection, relist, and manifest rehoming
//! (replaces `src/host_pg/f2_tail_pg_collect.c`).

use core::ffi::c_int;
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PAGE_PAYLOAD};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::SIFT_PARTLIST_CAP;
use sift_f2_wire::tail_pass::admit::{self, List as AdmitList, Window as AdmitWindow};
use sift_f2_wire::tail_pass::collect::{
    admit_holder_step, dv_extents_hi, movable_part_meta_hi, rehome_list_action, summarize_extents,
};
use sift_f2_wire::tail_plan::{Extent, Span};
use sift_host::SiftError;

use crate::f2::storage::abi::base::{CExtent, pg_free};
use crate::f2::storage::abi::structs::{
    CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::common::{err_from_buf, pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::l0::delvec::sift_r3_dv_extents;
use crate::f2::storage::part::base::read::sift_r3_part_blocks;
use crate::f2::storage::part::base::sift_r3_part_open;
use crate::f2::storage::root::pg_prims::meta_manifest_version;
use crate::guard::opt_slice;

use super::prims::{
    CTail, CTailItem, CTailList, CTailPart, CTailResume, SIFT_FSM_REHOME_SLACK,
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_TAIL_LIST_PAGES, SIFT_TAIL_MOVE_HOLDERS,
    TAIL_PART, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_tail_fsm_action_try, sift_f2s3_tail_fsm_is_meta_try,
    sift_f2s3_tail_fsm_move_meta_below_try, sift_f2s3_tail_mcxt_current,
    sift_f2s3_tail_mf_commit_flag_try, sift_f2s3_tail_mf_leaf_from_try,
    sift_f2s3_tail_mf_parts_bounded_try, sift_f2s3_tail_mf_relist_try,
    sift_f2s3_tail_mf_scopedir_from_try, sift_f2s3_tail_mf_stream_partlist_try,
    sift_f2s3_tail_part_open_desc_try, sift_f2s3_tail_visit,
};

pub(super) use crate::f2::storage::root::maint::pack::sample_tail_peak as sample_tail;

pub(super) unsafe fn slab_run_start(rel: *mut HostRel, high_water: u32) -> Result<u32, SiftError> {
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

use crate::f2::storage::root::rel::rel::alloc_in;

pub(super) unsafe fn tail_add(
    rel: *mut HostRel,
    t: &mut CTail,
    kind: u32,
    it: CTailItem,
    ext: *const Extent,
    n: usize,
    mut part: CTailPart,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut is_meta = Vec::with_capacity(n);
        let exts = opt_slice(ext, n);
        for e in exts {
            let mut m = false;
            let st = sift_f2s3_tail_fsm_is_meta_try(rel, e.start, &mut m, &mut eb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            is_meta.push(m);
        }
        let span = summarize_extents(kind, t.slab_lo, t.high_water, exts, &is_meta);
        if t.n == t.cap {
            let old_n = usize::try_from(t.n).unwrap_or(0);
            let cap = (old_n * 2).max(64);
            let new_span = alloc_in(t.cx, cap * size_of::<Span>(), false)?.cast::<Span>();
            let new_item = alloc_in(t.cx, cap * size_of::<CTailItem>(), false)?.cast::<CTailItem>();
            let new_part = alloc_in(t.cx, cap * size_of::<CTailPart>(), false)?.cast::<CTailPart>();
            if old_n > 0 {
                ptr::copy_nonoverlapping(t.span, new_span, old_n);
                ptr::copy_nonoverlapping(t.item, new_item, old_n);
                ptr::copy_nonoverlapping(t.part, new_part, old_n);
                pg_free(t.span);
                pg_free(t.item);
                pg_free(t.part);
            }
            t.span = new_span;
            t.item = new_item;
            t.part = new_part;
            t.cap = cap as c_int;
        }
        if part.nstream > 0 {
            let ns = part.nstream as usize;
            let dst = alloc_in(t.cx, ns * size_of::<Extent>(), false)?.cast::<Extent>();
            ptr::copy_nonoverlapping(part.stream, dst, ns);
            part.stream = dst;
        }
        let idx = t.n as usize;

        *t.span.add(idx) = span;
        *t.part.add(idx) = part;
        *t.item.add(idx) = it;

        t.n += 1;
        sample_tail(t);
        Ok(())
    }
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
    // SAFETY: `sift_r3_part_blocks` returns `SiftStatus` without longjmping.
    unsafe { sift_r3_part_blocks(part, &mut n, &mut ext) }?;
    Ok((ext.cast::<Extent>(), usize::try_from(n).unwrap_or(0)))
}

unsafe fn dv_extents_try(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
) -> Result<(*mut Extent, usize), SiftError> {
    let mut ext = ptr::null_mut();
    let mut n: c_int = 0;
    // SAFETY: `sift_r3_dv_extents` returns `SiftStatus` without longjmping.
    unsafe { sift_r3_dv_extents(rel, d.cast(), &mut ext, &mut n) }?;
    Ok((ext.cast::<Extent>(), usize::try_from(n).unwrap_or(0)))
}

pub(super) unsafe fn part_open_try(
    rel: *mut HostRel,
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
    Ok(out)
}

#[inline]
pub(super) fn inline_extents_of(p: &CSiftPart) -> u32 {
    let used = (p.hdr.extents_off as usize) + (p.hdr.inline_meta_len as usize);
    (SIFT_PAGE_PAYLOAD.saturating_sub(used) / size_of::<CExtent>()) as u32
}

unsafe fn add_part(
    rel: *mut HostRel,
    t: &mut CTail,
    e: *const CSiftPartitionEntry,
    d: &CSiftPartDesc,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let old = sift_f2s3_chk_mcxt_switch(t.scan);
        let res = (|| -> Result<(*mut CSiftPart, Vec<Extent>, CTailPart), SiftError> {
            let remote = (d.ext_flags & SIFT_PART_EXT_REMOTE) != 0;
            let packed = (u32::from(d.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0;
            let resuming = !t.resume.is_null();
            let mut p = ptr::null_mut();
            if !remote && !(resuming && packed) {
                let mut eb = SiftErrBuf::zeroed();
                let pid = (*e).part_id as u32;
                let st = sift_f2s3_tail_part_open_desc_try(rel, d, pid, &mut p, &mut eb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            let mut exts = Vec::new();
            if !resuming && !remote {
                let (ep, en) = part_blocks_try(p)?;
                exts.extend_from_slice(opt_slice(ep, en));
            }
            let mut m = movable_part(t, p);
            if !resuming && d.dv_blk != INVALID_BLOCK_NUMBER {
                let (dvp, ndv) = dv_extents_try(rel, d)?;
                let dv_sl = opt_slice(dvp, ndv);
                exts.extend_from_slice(dv_sl);
                m.dv_hi = m.dv_hi.max(dv_extents_hi(t.slab_lo, t.high_water, dv_sl));
                if !p.is_null() && !(*p).is_packed {
                    m.dv_blocks = d.dv_nblocks;
                }
            }
            Ok((p, exts, m))
        })();
        sift_f2s3_chk_mcxt_switch(old);
        let (p, exts, m) = res?;
        if !admit_holder(t, p, 0) {
            return Ok(false);
        }
        let item = CTailItem {
            entry: e,
            packed: (u32::from(d.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0,
            level: u16::from(d.level),
            generation: d.part_gen,
            ..CTailItem::default()
        };
        tail_add(rel, t, TAIL_PART, item, exts.as_ptr(), exts.len(), m)?;
        pg_mcxt_reset(t.scan);
        Ok(true)
    }
}

use super::collect_scopes::add_scopes;

unsafe fn fsm_action_u64(rel: *mut HostRel, action: c_int, a: u64) -> Result<u64, SiftError> {
    let mut out = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_tail_fsm_action_try(rel, action, a, 0, &mut out, ptr::null_mut(), &mut eb)
    };
    crate::f2::storage::common::check_eb(st, &eb)?;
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
    rel: *mut HostRel,
    high_water: u32,
    nscopes: c_int,
    slab_lo: u32,
    key: &mut [u8; SIFT_BOUND_BYTES],
    resume: *mut CTailResume,
) -> Result<CTail, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2s3_tail_visit(2);
        let mut eb = SiftErrBuf::zeroed();
        let cx = sift_f2s3_tail_mcxt_current();
        let mut scan_cx = ptr::null_mut();
        let st = sift_f2s3_chk_mcxt_create_try(c"sift tail holder".as_ptr(), &mut scan_cx, &mut eb);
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
                let r = &mut *resume;
                r.blocks = 0;
                usize::try_from(r.limit).unwrap_or(0)
            } else {
                SIFT_TAIL_MOVE_HOLDERS
            };
            t.lists = alloc_in(cx, limit.max(1) * size_of::<CTailList>(), true)?.cast();
            if !resuming && slab_lo < high_water {
                t.slab_pins = fsm_action_u64(rel, 6, u64::from(slab_lo))? > 0;
            }
            let mut left = SIFT_TAIL_LIST_PAGES;
            let mut holders = limit as c_int;
            let mut all_lists = true;
            let first = key[0] == 0;

            while !resuming || !(*resume).directory_done {
                let mut leaf: CSiftManifestRead = zeroed();
                let mut path_hi = 0u32;
                sift_f2s3_tail_mf_leaf_from_try(rel, key.as_ptr(), &mut leaf, &mut path_hi)?;
                let mut full = false;
                let leaf_res = (|| -> Result<(), SiftError> {
                    let nleaf = usize::try_from(leaf.n).unwrap_or(0);
                    let ents = opt_slice(leaf.entries, nleaf);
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
                        let list = &mut *t.lists.add(t.nlists as usize);
                        let before = left;
                        let start = if resuming { (*resume).offset } else { 0 };
                        let (pages, streamed) = if resuming {
                            let mut reads: c_int = 0;

                            sift_f2s3_tail_mf_stream_partlist_try(
                                rel,
                                e,
                                start,
                                holders,
                                &mut list.parts,
                                &mut list.nparts,
                                &mut list.highest,
                                &mut reads,
                            )?;
                            left -= left.min(reads);
                            (reads, true)
                        } else {
                            let mut avail = left;

                            sift_f2s3_tail_mf_parts_bounded_try(
                                rel,
                                e,
                                &mut list.nparts,
                                &mut avail,
                                &mut list.highest,
                                &mut list.parts,
                            )?;
                            left = avail;
                            (before - left, false)
                        };
                        list.entry = *e;
                        let shape = list_shape(list);
                        if resuming {
                            let r = &mut *resume;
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
                            use crate::f2::storage::compact::exec_core::{
                                vac_maint_api::SIFT_MK_COMPACT_PART,
                                vac_req_plan_api::sift_f2_maint_request,
                            };

                            sift_f2_maint_request(
                                rel,
                                SIFT_MK_COMPACT_PART,
                                e.part_id,
                                e.key_lo.as_ptr(),
                            );
                            if resuming {
                                (*resume).incomplete = true;
                                full = true;
                                break;
                            }
                        }
                        list.path_hi = if i == 0 { path_hi } else { 0 };
                        if resuming {
                            sift_f2s3_tail_visit(3);
                            let r = &mut *resume;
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
                                list.parts = list.parts.add(a.skip as usize);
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
                        let entry_ptr = { &raw const (*t.lists.add(list_idx)).entry };
                        for p in 0..list_nparts {
                            let desc = &*list_parts.add(p as usize);
                            if !add_part(rel, &mut t, entry_ptr, desc)? {
                                if resuming {
                                    (*resume).offset = start + p;
                                }
                                (*t.lists.add(list_idx)).nparts = p;
                                if p == 0 {
                                    t.nlists -= 1;
                                }
                                full = true;
                                break;
                            }
                        }
                        if full || (resuming && (*resume).offset != 0) {
                            full = true;
                            break;
                        }
                        key.copy_from_slice(&e.key_hi);
                    }
                    Ok(())
                })();
                if !leaf.entries.is_null() {
                    pg_free(leaf.entries);
                }
                leaf_res?;
                if full {
                    break;
                }
                if key[0] == 0 {
                    if resuming {
                        (*resume).directory_done = true;
                    }
                    break;
                }
                if (t.nlists as usize) == limit || left <= 0 {
                    break;
                }
            }
            t.complete = first && key[0] == 0 && all_lists;
            let do_scopes = if resuming {
                (*resume).directory_done
            } else {
                first
            };
            if do_scopes && nscopes > 0 {
                add_scopes(rel, &mut t, high_water)?;
            }
            sample_tail(&t);
            Ok(())
        })();

        pg_mcxt_delete(t.scan);
        t.scan = ptr::null_mut();
        res?;
        Ok(t)
    }
}

pub(super) unsafe fn tail_relist(
    rel: *mut HostRel,
    e: &CSiftPartitionEntry,
    version: u64,
) -> Result<bool, SiftError> {
    // SAFETY: testing phase counter.
    unsafe { sift_f2s3_tail_visit(4) };
    let mut committed = false;
    unsafe { sift_f2s3_tail_mf_relist_try(rel, e, version, &mut committed) }?;
    Ok(committed)
}

pub(super) unsafe fn tail_rehome_manifest(
    rel: *mut HostRel,
    lo: u32,
    t: &CTail,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2s3_tail_visit(5);
        let mut eb = SiftErrBuf::zeroed();
        let mut relist_reserved = false;
        let nlists = usize::try_from(t.nlists).unwrap_or(0);
        let lists = opt_slice(t.lists, nlists);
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
                    let used = fsm_action_u64(rel, 7, u64::from(lo))?;
                    let mut moved = false;
                    let pages = (used as u32).saturating_add(SIFT_FSM_REHOME_SLACK);
                    sift_f2s3_tail_fsm_move_meta_below_try(rel, lo, pages, &mut moved)?;
                    relist_reserved = true;
                }
                let ver = meta_manifest_version(rel)?;
                if !tail_relist(rel, e, ver)? {
                    return Ok(false);
                }
            } else {
                sift_f2s3_tail_mf_commit_flag_try(
                    rel,
                    e.part_id,
                    e.key_lo.as_ptr(),
                    act == 3,
                    false,
                )?;
            }
            // action 3 = `sift_fsm_reclaim_exclusive(rel, true)`.
            let st = sift_f2s3_tail_fsm_action_try(
                rel,
                3,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut eb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        if nlists > 0 && !t.resume.is_null() && (*t.resume).directory_done {
            let mut has_sdir = false;
            let st = sift_f2s3_tail_mf_scopedir_from_try(rel, lo, &mut has_sdir, &mut eb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            if has_sdir {
                let e = &lists[0].entry;

                sift_f2s3_tail_mf_commit_flag_try(rel, e.part_id, e.key_lo.as_ptr(), false, true)?;
                let st = sift_f2s3_tail_fsm_action_try(
                    rel,
                    3,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut eb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
        }
        Ok(true)
    }
}
