//! Format 2 tail piece/scope/DV movement and preferred-extent rewrites
//! (replaces the movement logic of `src/host_pg/f2_tail_pg.c`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::{SIFT_PARTLIST_CAP, SIFT_SCOPEDIR_CAP};
use sift_f2_part::SIFT_EXTLIST_CAP;
use sift_f2_wire::tail_plan::{Pick, Span};
use sift_host::SiftError;

use crate::f2::manifest::fsm_rehome_coalesce::sift_fsm_meta_move_set;
use crate::f2::storage::abi::base::{CExtent, CPartDesc, pg_free};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{check_eb, err_from_buf};
use crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_stamp;
use crate::f2::storage::l0::delvec::{CChainStamp, sift_r3_dv_extents};
use crate::f2::storage::part::base::format_abi::CPartMove;
use crate::f2::storage::root::pg_prims::{
    PG_EXCLUSIVE_LOCK, PartChangeLockGuard, mf_find_entry, sift_f2_pg_mf_commit_update_try,
};
use crate::guard::opt_slice;
use crate::host::sift_part_lock_release;

use super::prims::{
    CTailItem, CTailPart, CTailRelSnap, HEADER_ONLY, PIECES_MOVED, PIECES_NO_ROOM, PIECES_SKIPPED,
    SIFT_FSM_MAX_EXTENT, SIFT_FSM_NCLASSES, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_SCOPE_LINEAGE_ORD, SIFT_TAIL_LIST_PAGES, SIFT_TAIL_MAX_PIECES, TAIL_SCOPE,
    TAIL_SCOPE_CHUNK, sift_f2s3_tail_compact_lock_try, sift_f2s3_tail_compact_pref_try,
    sift_f2s3_tail_dv_copy_try, sift_f2s3_tail_fsm_alloc_below_try,
    sift_f2s3_tail_fsm_move_meta_below_try, sift_f2s3_tail_fsm_release_try,
    sift_f2s3_tail_mf_parts_bounded_try, sift_f2s3_tail_note_orphans, sift_f2s3_tail_part_move_try,
    sift_f2s3_tail_part_open_desc_try, sift_f2s3_tail_rel_snap_try, sift_tail_invalidate,
    sift_tail_request_derived, tail_blocks_from,
};

use crate::f2::storage::abi::consts::SIFT_PART_COMPACT;

struct MetaMoveGuard(*mut c_void);

impl Drop for MetaMoveGuard {
    fn drop(&mut self) {
        // SAFETY: restores previous `meta_move_rel`.
        unsafe {
            let _ = sift_fsm_meta_move_set(self.0);
        }
    }
}

struct PartCompactLockGuard {
    rel: *mut c_void,
    part_id: u64,
}

impl Drop for PartCompactLockGuard {
    fn drop(&mut self) {
        // SAFETY: releases non-throwing PG partition lock.
        unsafe {
            sift_part_lock_release(
                self.rel,
                self.part_id as u32,
                SIFT_PART_COMPACT,
                PG_EXCLUSIVE_LOCK,
            );
        }
    }
}

struct TailDvMove {
    from: Vec<CExtent>,
    to: Vec<CExtent>,
    stamp: CChainStamp,
}

impl Default for TailDvMove {
    fn default() -> Self {
        Self {
            from: Vec::new(),
            to: Vec::new(),
            // SAFETY: `CChainStamp` is POD.
            stamp: unsafe { zeroed() },
        }
    }
}

unsafe fn find_part(
    rel: *mut c_void,
    it: &CTailItem,
) -> Result<Option<(CSiftPartitionEntry, CSiftPartDesc)>, SiftError> {
    // SAFETY: `it.entry` is valid for `TAIL_PART`.
    let orig = unsafe { &*it.entry };
    let Some(entry) = (unsafe { mf_find_entry(rel, orig.part_id, orig.key_lo.as_ptr())? }) else {
        return Ok(None);
    };
    let mut left = SIFT_TAIL_LIST_PAGES;
    let mut np: c_int = 0;
    let mut parts_ptr = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_tail_mf_parts_bounded_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2s3_tail_mf_parts_bounded_try(
            rel,
            &entry,
            &mut np,
            &mut left,
            ptr::null_mut(),
            &mut parts_ptr,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if parts_ptr.is_null() {
        return Ok(None);
    }
    let npu = usize::try_from(np).unwrap_or(0);
    // SAFETY: `parts_ptr` holds `npu` descriptors.
    let found = unsafe { opt_slice(parts_ptr, npu) }
        .iter()
        .find(|d| d.part_gen == it.generation)
        .copied();
    // SAFETY: frees PG-allocated parts array.
    unsafe { pg_free(parts_ptr.cast()) };
    Ok(found.map(|d| (entry, d)))
}

unsafe fn dv_stamp_try(rel: *mut c_void, blk: u32) -> Result<CChainStamp, SiftError> {
    // SAFETY: `CChainStamp` is POD.
    let mut stamp: CChainStamp = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_dv_stamp` returns `SiftStatus` without longjmping.
    let st = unsafe { sift_r3_dv_stamp(rel, blk, &mut stamp, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(stamp)
}

unsafe fn alloc_pieces(
    rel: *mut c_void,
    want: u64,
    cut: u32,
    whole: Option<&Pick>,
    out: &mut [CExtent],
) -> Result<usize, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut n: c_int = 0;
    let max = out.len() as c_int;
    let first_cut = whole.map_or(cut, |w| w.below_part);
    let exact = whole.is_none();
    // SAFETY: `sift_f2s3_tail_fsm_alloc_below_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2s3_tail_fsm_alloc_below_try(
            rel,
            want,
            first_cut,
            exact,
            out.as_mut_ptr(),
            max,
            &mut n,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if n == 0 {
        if let Some(w) = whole {
            if w.below_cut > w.below_part {
                let st = unsafe {
                    sift_f2s3_tail_fsm_alloc_below_try(
                        rel,
                        want,
                        w.below_cut,
                        false,
                        out.as_mut_ptr(),
                        max,
                        &mut n,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
        }
    }
    Ok(usize::try_from(n).unwrap_or(0))
}

unsafe fn release_extents(rel: *mut c_void, exts: &[CExtent]) -> Result<(), SiftError> {
    if exts.is_empty() {
        return Ok(());
    }
    let mut eb = SiftErrBuf::zeroed();
    check_eb(
        unsafe { sift_f2s3_tail_fsm_release_try(rel, exts.as_ptr(), exts.len() as c_int, &mut eb) },
        &eb,
    )
}

unsafe fn check_meta_room_or_release(
    rel: *mut c_void,
    below: u32,
    pages: u32,
    to: &[CExtent],
) -> Result<bool, SiftError> {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    check_eb(
        unsafe { sift_f2s3_tail_fsm_move_meta_below_try(rel, below, pages, &mut ok, &mut eb) },
        &eb,
    )?;
    if !ok {
        unsafe { release_extents(rel, to)? };
    }
    Ok(ok)
}

unsafe fn alloc_below_extents(
    rel: *mut c_void,
    blocks: u64,
    below: u32,
    ext: &mut [CExtent],
) -> Result<c_int, SiftError> {
    let mut n: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_tail_fsm_alloc_below_try(
            rel,
            blocks,
            below,
            false,
            ext.as_mut_ptr(),
            ext.len() as c_int,
            &mut n,
            &mut eb,
        )
    };
    check_eb(st, &eb)?;
    Ok(n)
}

unsafe fn move_dv(
    rel: *mut c_void,
    planned: &CSiftPartDesc,
    cut: u32,
) -> Result<Option<TailDvMove>, SiftError> {
    let mut from_ptr = ptr::null_mut();
    let mut nfrom: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_dv_extents` returns `SiftStatus` without longjmping.
    let st = unsafe {
        sift_r3_dv_extents(
            rel,
            (planned as *const CSiftPartDesc).cast(),
            &mut from_ptr,
            &mut nfrom,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let nf = usize::try_from(nfrom).unwrap_or(0);
    // SAFETY: `from_ptr` holds `nf` extents.
    let from = unsafe { opt_slice(from_ptr, nf) }.to_vec();
    if !from_ptr.is_null() {
        // SAFETY: frees PG-allocated extents.
        unsafe { pg_free(from_ptr.cast()) };
    }
    let stamp = unsafe { dv_stamp_try(rel, planned.dv_blk)? };
    let mut to = Vec::with_capacity(nf);
    for ex in &from {
        // SAFETY: `CExtent` is POD.
        let mut dst: CExtent = unsafe { zeroed() };
        let mut got: c_int = 0;
        let st = unsafe {
            sift_f2s3_tail_fsm_alloc_below_try(
                rel,
                u64::from(ex.nblocks),
                cut,
                true,
                &mut dst,
                1,
                &mut got,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            let _ = unsafe { release_extents(rel, &to) };
            return Err(err_from_buf(st, &eb));
        }
        if got != 1 {
            unsafe { release_extents(rel, &to)? };
            return Ok(None);
        }
        to.push(dst);
    }
    // SAFETY: `sift_f2s3_tail_dv_copy_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2s3_tail_dv_copy_try(
            rel,
            from.as_ptr(),
            to.as_ptr(),
            nf as c_int,
            planned.dv_gen,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(Some(TailDvMove { from, to, stamp }))
}

unsafe fn publish_move(
    rel: *mut c_void,
    it: &CTailItem,
    planned: &CSiftPartDesc,
    mv: &CPartMove,
    dv: &TailDvMove,
) -> Result<bool, SiftError> {
    // SAFETY: `it.entry` is valid.
    let part_id = unsafe { (*it.entry).part_id };
    let nfreed = usize::try_from(mv.nfreed).unwrap_or(0);
    let mut freed = Vec::with_capacity(nfreed + dv.from.len());
    // SAFETY: `mv.freed` holds `nfreed` extents.
    freed.extend_from_slice(unsafe { opt_slice(mv.freed.cast::<CExtent>(), nfreed) });
    freed.extend_from_slice(&dv.from);

    let matches = {
        let _lock = unsafe { PartChangeLockGuard::acquire(rel, part_id)? };
        if let Some((entry, cur)) = unsafe { find_part(rel, it)? } {
            let stamp_ok = if dv.to.is_empty() {
                true
            } else {
                let s = unsafe { dv_stamp_try(rel, planned.dv_blk)? };
                s.lsn == dv.stamp.lsn && s.pages == dv.stamp.pages && s.count == dv.stamp.count
            };
            let ok = cur.header_blk == planned.header_blk
                && cur.dv_blk == planned.dv_blk
                && cur.dv_gen == planned.dv_gen
                && stamp_ok;
            if ok {
                let mut upd = cur;
                upd.header_blk = mv.header_blk;
                if !dv.to.is_empty() {
                    upd.dv_blk = dv.to[0].start;
                }
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: `sift_f2_pg_mf_commit_update_try` uses `SIFT_HOST_TRY`.
                let st = unsafe {
                    sift_f2_pg_mf_commit_update_try(
                        rel,
                        part_id,
                        entry.key_lo.as_ptr(),
                        (&raw const upd).cast::<CPartDesc>(),
                        (&raw const cur).cast::<CPartDesc>(),
                        1,
                        freed.as_ptr(),
                        freed.len() as c_int,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            ok
        } else {
            false
        }
    };

    if !matches {
        let nmade = usize::try_from(mv.nmade).unwrap_or(0);
        // SAFETY: `mv.made` holds `nmade` extents.
        let made = unsafe { opt_slice(mv.made.cast::<CExtent>(), nmade) };
        unsafe {
            release_extents(rel, made)?;
            release_extents(rel, &dv.to)?;
        }
        return Ok(false);
    }
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_tail_invalidate(rel, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let is_comp = planned.level > 0;
    let st = unsafe { sift_tail_request_derived(rel, is_comp, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(true)
}

unsafe fn move_pieces_locked(
    rel: *mut c_void,
    it: &CTailItem,
    cut: u32,
    whole: Option<&Pick>,
) -> Result<c_int, SiftError> {
    let Some((entry, planned)) = (unsafe { find_part(rel, it)? }) else {
        return Ok(PIECES_SKIPPED);
    };
    if (u32::from(planned.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0
        || (planned.ext_flags & SIFT_PART_EXT_REMOTE) != 0
    {
        return Ok(PIECES_SKIPPED);
    }
    let mut eb = SiftErrBuf::zeroed();
    let mut part_ptr = ptr::null_mut();
    // SAFETY: `sift_f2s3_tail_part_open_desc_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2s3_tail_part_open_desc_try(
            rel,
            &planned,
            entry.part_id as u32,
            &mut part_ptr,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    // SAFETY: `part_ptr` is newly opened.
    let part = unsafe { &*part_ptr };
    // SAFETY: `part.extents` holds `total_extents`.
    let pexts = unsafe { opt_slice(part.extents.cast(), part.hdr.total_extents as usize) };
    let want = tail_blocks_from(pexts, cut);
    if want == 0 && cut != HEADER_ONLY && planned.dv_blk == INVALID_BLOCK_NUMBER {
        return Ok(PIECES_SKIPPED);
    }
    let mut to = Vec::new();
    if want > 0 {
        let max = want.min(SIFT_TAIL_MAX_PIECES) as usize;
        // SAFETY: `CExtent` is POD.
        to.resize(max, unsafe { zeroed() });
        let nto = unsafe { alloc_pieces(rel, want, cut, whole, &mut to)? };
        if nto == 0 {
            return Ok(PIECES_NO_ROOM);
        }
        to.truncate(nto);
    }
    let mut dv = TailDvMove::default();
    if cut != HEADER_ONLY {
        let below = whole.map_or(cut, |w| w.below_part.max(w.below_cut));
        let mut snap = CTailRelSnap::default();
        let st =
            unsafe { sift_f2s3_tail_rel_snap_try(rel, ptr::null(), false, &mut snap, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let extents = 2 * part.hdr.total_extents + (to.len() as u32);
        let inline_ext = ((SIFT_PAGE_PAYLOAD
            .saturating_sub((part.hdr.extents_off as usize) + (part.hdr.inline_meta_len as usize)))
            / size_of::<CExtent>()) as u32;
        let extra = extents.saturating_sub(inline_ext);
        let pages = 3
            + snap.partdir_level
            + entry.nparts.div_ceil(SIFT_PARTLIST_CAP as u32)
            + extra.div_ceil(SIFT_EXTLIST_CAP as u32);
        if !unsafe { check_meta_room_or_release(rel, below, pages, &to)? } {
            return Ok(PIECES_NO_ROOM);
        }
        if planned.dv_blk != INVALID_BLOCK_NUMBER {
            let mut dvp = ptr::null_mut();
            let mut ndv: c_int = 0;
            let st = unsafe {
                sift_r3_dv_extents(
                    rel,
                    (&raw const planned).cast(),
                    &mut dvp,
                    &mut ndv,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            let dv_blocks = tail_blocks_from(
                // SAFETY: `dvp` holds `ndv` extents.
                unsafe { opt_slice(dvp.cast(), usize::try_from(ndv).unwrap_or(0)) },
                below,
            );
            if !dvp.is_null() {
                // SAFETY: frees PG-allocated extents.
                unsafe { pg_free(dvp.cast()) };
            }
            if dv_blocks > 0 {
                let Some(moved_dv) = (unsafe { move_dv(rel, &planned, below)? }) else {
                    unsafe { release_extents(rel, &to)? };
                    return Ok(PIECES_NO_ROOM);
                };
                dv = moved_dv;
            }
        }
    }
    if want == 0 && dv.to.is_empty() && cut != HEADER_ONLY {
        return Ok(PIECES_SKIPPED);
    }
    // SAFETY: `CPartMove` is POD.
    let mut mv: CPartMove = unsafe { zeroed() };
    // SAFETY: `sift_f2s3_tail_part_move_try` uses `SIFT_HOST_TRY` and checks `tail_move` test failpoint.
    let st = unsafe {
        sift_f2s3_tail_part_move_try(
            rel,
            part,
            cut,
            to.as_ptr(),
            to.len() as c_int,
            &mut mv,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let ok = unsafe { publish_move(rel, it, &planned, &mv, &dv)? };
    Ok(if ok { PIECES_MOVED } else { PIECES_SKIPPED })
}

unsafe fn move_scope(
    rel: *mut c_void,
    kind: u32,
    it: &CTailItem,
    part: &CTailPart,
    cut: u32,
    whole: Option<&Pick>,
) -> Result<c_int, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `part.stream` holds `part.nstream` extents.
    let stream = unsafe { opt_slice(part.stream, usize::try_from(part.nstream).unwrap_or(0)) };
    let want = tail_blocks_from(stream, cut);
    let mut to = Vec::new();
    if want > 0 {
        let max = want.min(SIFT_TAIL_MAX_PIECES) as usize;
        // SAFETY: `CExtent` is POD.
        to.resize(max, unsafe { zeroed() });
        let nto = unsafe { alloc_pieces(rel, want, cut, whole, &mut to)? };
        to.truncate(nto);
    }
    if to.is_empty() && cut != HEADER_ONLY {
        return Ok(if want > 0 {
            PIECES_NO_ROOM
        } else {
            PIECES_SKIPPED
        });
    }
    if cut != HEADER_ONLY {
        let mut snap = CTailRelSnap::default();
        let st =
            unsafe { sift_f2s3_tail_rel_snap_try(rel, ptr::null(), false, &mut snap, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let below = whole.map_or(cut, |w| w.below_part.max(w.below_cut));
        let extents = (2 * part.nstream.max(0) as u32) + (to.len() as u32);
        let extra = extents.saturating_sub(it.inline_extents);
        let sdir = (snap.nscopes.max(0) as u32).div_ceil(SIFT_SCOPEDIR_CAP as u32);
        let pages = 2 + snap.partdir_level + sdir + extra.div_ceil(SIFT_EXTLIST_CAP as u32);
        if !unsafe { check_meta_room_or_release(rel, below, pages, &to)? } {
            return Ok(PIECES_NO_ROOM);
        }
    }
    let mut ok = false;
    let st = if kind == TAIL_SCOPE_CHUNK && it.scope_ord == c_int::from(SIFT_SCOPE_LINEAGE_ORD) {
        unsafe {
            sift_tail_transform_move_event(
                rel,
                it.scope_slot,
                it.generation,
                it.scope_header,
                cut,
                to.as_ptr(),
                to.len() as c_int,
                &mut ok,
                &mut eb,
            )
        }
    } else if kind == TAIL_SCOPE_CHUNK {
        let rblocks = it.scope_root_blocks;
        let mut root_to = Vec::new();
        if rblocks > 0 {
            let rmax = rblocks.min(SIFT_TAIL_MAX_PIECES) as usize;
            root_to.resize(rmax, unsafe { zeroed() });
            let nr = unsafe { alloc_pieces(rel, rblocks, cut, whole, &mut root_to)? };
            if nr == 0 {
                unsafe { release_extents(rel, &to)? };
                return Ok(PIECES_NO_ROOM);
            }
            root_to.truncate(nr);
        }
        unsafe {
            sift_tail_f2_scope_move_chunk(
                rel,
                it.scope_ord,
                it.scope_slot,
                it.generation,
                it.scope_header,
                cut,
                to.as_ptr(),
                to.len() as c_int,
                if root_to.is_empty() {
                    ptr::null()
                } else {
                    root_to.as_ptr()
                },
                root_to.len() as c_int,
                &mut ok,
                &mut eb,
            )
        }
    } else {
        unsafe {
            sift_tail_f2_scope_move_tail(
                rel,
                it.scope_ord,
                it.generation,
                it.scope_header,
                cut,
                to.as_ptr(),
                to.len() as c_int,
                &mut ok,
                &mut eb,
            )
        }
    };
    check_eb(st, &eb)?;
    if !ok {
        return Ok(PIECES_SKIPPED);
    }
    let st = unsafe { sift_tail_invalidate(rel, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(PIECES_MOVED)
}

/// Copies pieces at or above `cut` below it without re-encoding.
pub(super) unsafe fn tail_move_pieces(
    rel: *mut c_void,
    kind: u32,
    it: &CTailItem,
    part: &CTailPart,
    cut: u32,
    whole: Option<&Pick>,
) -> Result<c_int, SiftError> {
    // SAFETY: sets `meta_move_rel = rel`, restored on drop.
    let prev = unsafe { sift_fsm_meta_move_set(rel) };
    let _guard = MetaMoveGuard(prev);
    let res = if kind == TAIL_SCOPE || kind == TAIL_SCOPE_CHUNK {
        unsafe { move_scope(rel, kind, it, part, cut, whole) }
    } else {
        // SAFETY: `it.entry` is valid for `TAIL_PART`.
        let part_id = unsafe { (*it.entry).part_id };
        let mut got = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `kind == 1` maps to `SIFT_PART_COMPACT` in `sift_r3_l0_part_lock_acquire_try`.
        let st = unsafe { sift_f2s3_tail_compact_lock_try(rel, part_id, &mut got, &mut eb) };
        if st != SiftStatus::Ok {
            Err(err_from_buf(st, &eb))
        } else if got {
            let _plock = PartCompactLockGuard { rel, part_id };
            unsafe { move_pieces_locked(rel, it, cut, whole) }
        } else {
            Ok(PIECES_SKIPPED)
        }
    };
    if res.is_err() {
        // SAFETY: marks orphan sweep for any blocks taken below cut before error unwind.
        unsafe { sift_f2s3_tail_note_orphans(rel) };
    }
    res
}

/// Rewrites one holder into preferred extents below `pick.below_part` or `pick.below_cut`.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn tail_move_below(
    rel: *mut c_void,
    store: *const c_void,
    span: &Span,
    it: &CTailItem,
    pick: &Pick,
    horizon: u64,
    keep_dead: bool,
) -> Result<(bool, bool), SiftError> {
    let max = (span.blocks / SIFT_FSM_MAX_EXTENT + SIFT_FSM_NCLASSES as u64 + 1) as usize;
    // SAFETY: `CExtent` is POD.
    let mut ext: Vec<CExtent> = vec![unsafe { zeroed() }; max];
    let _n: c_int = 0;
    let mut n = unsafe { alloc_below_extents(rel, span.blocks, pick.below_part, &mut ext)? };
    if n == 0 {
        n = unsafe { alloc_below_extents(rel, span.blocks, pick.below_cut, &mut ext)? };
    }
    let mut eb = SiftErrBuf::zeroed();
    if n == 0 {
        return Ok((false, false));
    }
    let (part_id, key_lo) = if it.entry.is_null() {
        (0u64, ptr::null())
    } else {
        // SAFETY: `it.entry` is valid for `TAIL_PART`.
        let e = unsafe { &*it.entry };
        (e.part_id, e.key_lo.as_ptr())
    };
    let mut rewritten = false;
    // SAFETY: `sift_f2s3_tail_compact_pref_try` uses `SIFT_HOST_TRY` + `sift_tail_write_preferred`.
    let st = unsafe {
        sift_f2s3_tail_compact_pref_try(
            rel,
            store,
            span.kind,
            part_id,
            key_lo,
            it.generation,
            it.scope_ord,
            horizon,
            keep_dead,
            ext.as_ptr(),
            n,
            &mut rewritten,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((true, rewritten))
}

unsafe extern "C" {
    fn sift_tail_transform_move_event(
        rel: *mut c_void,
        slot: u32,
        generation: u64,
        header: u32,
        cut: u32,
        to: *const CExtent,
        nto: c_int,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_tail_f2_scope_move_chunk(
        rel: *mut c_void,
        ord: c_int,
        slot: u32,
        generation: u64,
        header: u32,
        cut: u32,
        to: *const CExtent,
        nto: c_int,
        root_to: *const CExtent,
        nroot_to: c_int,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_tail_f2_scope_move_tail(
        rel: *mut c_void,
        ord: c_int,
        generation: u64,
        header: u32,
        cut: u32,
        to: *const CExtent,
        nto: c_int,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
