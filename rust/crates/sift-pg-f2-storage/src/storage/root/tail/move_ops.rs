use super::prims::{
    CTailItem, CTailPart, HEADER_ONLY, PIECES_MOVED, PIECES_NO_ROOM, PIECES_SKIPPED, SIFT_FSM_MAX_EXTENT,
    SIFT_FSM_NCLASSES, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_SCOPE_LINEAGE_ORD, SIFT_TAIL_LIST_PAGES,
    SIFT_TAIL_MAX_PIECES, TAIL_SCOPE, TAIL_SCOPE_CHUNK, sift_f2s3_tail_compact_pref_try, sift_f2s3_tail_dv_copy_try,
    sift_f2s3_tail_mf_parts_bounded_try, sift_f2s3_tail_part_move_try, sift_f2s3_tail_part_open_desc_try,
    sift_f2s3_tail_rel_snap_try, sift_tail_invalidate, sift_tail_request_derived, tail_blocks_from,
};
use crate::f2::manifest::fsm::rehome_coalesce::{move_meta_below, sift_fsm_meta_move_set};
use crate::f2::manifest::fsm::rt::alloc_below;
use crate::f2::manifest::fsm::rt_release::release;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::fsm::tree::release_quiet;
use crate::f2::storage::abi::base::{CExtent, CPartDesc, pg_free};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::check_eb;
use crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_stamp;
use crate::f2::storage::l0::delvec::{CChainStamp, sift_r3_dv_extents};
use crate::f2::storage::part::base::format_abi::CPartMove;
use crate::f2::storage::root::pg_prims::{mf_find_entry, sift_f2_pg_mf_commit_update_try};
use crate::guard::opt_slice;
use core::ffi::c_int;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::{SIFT_PARTLIST_CAP, SIFT_SCOPEDIR_CAP};
use sift_f2_part::SIFT_EXTLIST_CAP;
use sift_f2_wire::tail_plan::{Pick, Span};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_base::zero::FromZeros;
struct MetaMoveGuard(*mut HostRel);
impl MetaMoveGuard {
    fn set(rel: &HostRel) -> Self {
        Self(sift_fsm_meta_move_set(rel.as_ptr()))
    }
}
impl Drop for MetaMoveGuard {
    fn drop(&mut self) {
        sift_fsm_meta_move_set(self.0);
    }
}
struct TailDvMove {
    from: Vec<CExtent>,
    to: Vec<CExtent>,
    stamp: CChainStamp,
}
impl Default for TailDvMove {
    fn default() -> Self {
        Self { from: Vec::new(), to: Vec::new(), stamp: FromZeros::new_zeroed() }
    }
}
unsafe fn find_part(rel: &HostRel, it: &CTailItem) -> Result<Option<(CSiftPartitionEntry, CSiftPartDesc)>, SiftError> {
    unsafe {
        let orig = &*it.entry;
        let Some(entry) = mf_find_entry(rel, orig.part_id, orig.key_lo.as_ptr())? else {
            return Ok(None);
        };
        let mut left = SIFT_TAIL_LIST_PAGES;
        let mut np: c_int = 0;
        let mut parts_ptr = ptr::null_mut();
        sift_f2s3_tail_mf_parts_bounded_try(rel, &entry, &mut np, &mut left, ptr::null_mut(), &mut parts_ptr)?;
        if parts_ptr.is_null() {
            return Ok(None);
        }
        let npu = usize::try_from(np).unwrap_or(0);
        let found = opt_slice(parts_ptr, npu).iter().find(|d| d.part_gen == it.generation).copied();
        pg_free(parts_ptr);
        Ok(found.map(|d| (entry, d)))
    }
}
fn dv_stamp_try(rel: &HostRel, blk: u32) -> Result<CChainStamp, SiftError> {
    let mut stamp = CChainStamp::default();
    unsafe { sift_r3_dv_stamp(rel, blk, &mut stamp) }?;
    Ok(stamp)
}
fn alloc_pieces(
    rel: &HostRel,
    want: u64,
    cut: u32,
    whole: Option<&Pick>,
    out: &mut [CExtent],
) -> Result<usize, SiftError> {
    let Some(whole) = whole else {
        return alloc_below(rel, want, cut, true, out);
    };
    let n = alloc_below(rel, want, whole.below_part, false, out)?;
    if n == 0 && whole.below_cut > whole.below_part {
        return alloc_below(rel, want, whole.below_cut, false, out);
    }
    Ok(n)
}
fn check_meta_room_or_release(rel: &HostRel, below: u32, pages: u32, to: &[CExtent]) -> Result<bool, SiftError> {
    let ok = move_meta_below(rel, below, pages)?;
    if !ok {
        release_extents(rel, to)?;
    }
    Ok(ok)
}
fn release_extents(rel: &HostRel, extents: &[CExtent]) -> Result<(), SiftError> {
    if extents.is_empty() { Ok(()) } else { release(rel, extents, 0) }
}
fn move_dv(rel: &HostRel, planned: &CSiftPartDesc, cut: u32) -> Result<Option<TailDvMove>, SiftError> {
    unsafe {
        let mut from_ptr = ptr::null_mut();
        let mut nfrom: c_int = 0;
        sift_r3_dv_extents(rel, core::ptr::from_ref(planned).cast(), &mut from_ptr, &mut nfrom)?;
        let nf = usize::try_from(nfrom).unwrap_or(0);
        let from = opt_slice(from_ptr, nf).to_vec();
        if !from_ptr.is_null() {
            pg_free(from_ptr);
        }
        let stamp = dv_stamp_try(rel, planned.dv_blk)?;
        let mut to = Vec::with_capacity(nf);
        for ex in &from {
            let mut dst: CExtent = FromZeros::new_zeroed();
            let got = match alloc_below(rel, u64::from(ex.nblocks), cut, true, slice::from_mut(&mut dst)) {
                Ok(got) => got,
                Err(e) => {
                    release_quiet(rel, &to, 0);
                    return Err(e);
                }
            };
            if got != 1 {
                release_extents(rel, &to)?;
                return Ok(None);
            }
            to.push(dst);
        }
        sift_pg_base::host_result!(sift_f2s3_tail_dv_copy_try(
            rel,
            from.as_ptr(),
            to.as_ptr(),
            nf as i32,
            planned.dv_gen
        ))?;
        Ok(Some(TailDvMove { from, to, stamp }))
    }
}
unsafe fn publish_move(
    rel: &HostRel,
    it: &CTailItem,
    planned: &CSiftPartDesc,
    mv: &CPartMove,
    dv: &TailDvMove,
) -> Result<bool, SiftError> {
    unsafe {
        let part_id = (*it.entry).part_id;
        let nfreed = usize::try_from(mv.nfreed).unwrap_or(0);
        let mut freed = Vec::with_capacity(nfreed + dv.from.len());
        freed.extend_from_slice(opt_slice(mv.freed, nfreed));
        freed.extend_from_slice(&dv.from);
        let matches = {
            let _lock = PartLock::Change.of(rel, part_id).hold(LockMode::EXCLUSIVE)?;
            if let Some((entry, cur)) = find_part(rel, it)? {
                let stamp_ok = if dv.to.is_empty() {
                    true
                } else {
                    let s = dv_stamp_try(rel, planned.dv_blk)?;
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
                    sift_pg_base::host_result!(sift_f2_pg_mf_commit_update_try(
                        rel.as_ptr(),
                        part_id,
                        entry.key_lo.as_ptr(),
                        (&raw const upd).cast::<CPartDesc>(),
                        (&raw const cur).cast::<CPartDesc>(),
                        1,
                        freed.as_ptr(),
                        freed.len() as i32
                    ))?;
                }
                ok
            } else {
                false
            }
        };
        if !matches {
            let nmade = usize::try_from(mv.nmade).unwrap_or(0);
            let made = opt_slice(mv.made, nmade);
            release_extents(rel, made)?;
            release_extents(rel, &dv.to)?;
            return Ok(false);
        }
        sift_pg_base::host_result!(sift_tail_invalidate(rel.as_ptr()))?;
        let is_comp = planned.level > 0;
        sift_pg_base::host_result!(sift_tail_request_derived(rel.as_ptr(), is_comp))?;
        Ok(true)
    }
}
unsafe fn move_pieces_locked(
    rel: &HostRel,
    it: &CTailItem,
    cut: u32,
    whole: Option<&Pick>,
) -> Result<c_int, SiftError> {
    unsafe {
        let Some((entry, planned)) = find_part(rel, it)? else {
            return Ok(PIECES_SKIPPED);
        };
        if (u32::from(planned.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0
            || (planned.ext_flags & SIFT_PART_EXT_REMOTE) != 0
        {
            return Ok(PIECES_SKIPPED);
        }
        let part_ptr = sift_f2s3_tail_part_open_desc_try(rel.as_ptr(), &planned, entry.part_id as u32)?;
        let part = &*part_ptr;
        let pexts = opt_slice(part.extents_ptr().cast(), part.hdr().total_extents as usize);
        let want = tail_blocks_from(pexts, cut);
        if want == 0 && cut != HEADER_ONLY && planned.dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(PIECES_SKIPPED);
        }
        let mut to = Vec::new();
        if want > 0 {
            let max = want.min(SIFT_TAIL_MAX_PIECES) as usize;
            to.resize(max, FromZeros::new_zeroed());
            let nto = alloc_pieces(rel, want, cut, whole, &mut to)?;
            if nto == 0 {
                return Ok(PIECES_NO_ROOM);
            }
            to.truncate(nto);
        }
        let mut dv = TailDvMove::default();
        if cut != HEADER_ONLY {
            let below = whole.map_or(cut, |w| w.below_part.max(w.below_cut));
            let snap = sift_f2s3_tail_rel_snap_try(rel, ptr::null(), false)?;
            let extents = 2 * part.hdr().total_extents + (to.len() as u32);
            let inline_ext = ((SIFT_PAGE_PAYLOAD
                .saturating_sub((part.hdr().extents_off as usize) + (part.hdr().inline_meta_len as usize)))
                / size_of::<CExtent>()) as u32;
            let extra = extents.saturating_sub(inline_ext);
            let pages = 3
                + snap.partdir_level
                + entry.nparts.div_ceil(SIFT_PARTLIST_CAP as u32)
                + extra.div_ceil(SIFT_EXTLIST_CAP as u32);
            if !check_meta_room_or_release(rel, below, pages, &to)? {
                return Ok(PIECES_NO_ROOM);
            }
            if planned.dv_blk != INVALID_BLOCK_NUMBER {
                let mut dvp = ptr::null_mut();
                let mut ndv: c_int = 0;
                sift_r3_dv_extents(rel, (&raw const planned).cast(), &mut dvp, &mut ndv)?;
                let dv_blocks = tail_blocks_from(opt_slice(dvp.cast(), usize::try_from(ndv).unwrap_or(0)), below);
                if !dvp.is_null() {
                    pg_free(dvp);
                }
                if dv_blocks > 0 {
                    let Some(moved_dv) = move_dv(rel, &planned, below)? else {
                        release_extents(rel, &to)?;
                        return Ok(PIECES_NO_ROOM);
                    };
                    dv = moved_dv;
                }
            }
        }
        if want == 0 && dv.to.is_empty() && cut != HEADER_ONLY {
            return Ok(PIECES_SKIPPED);
        }
        let mv = sift_f2s3_tail_part_move_try(rel, part, cut, to.as_ptr(), to.len() as i32)?;
        let ok = publish_move(rel, it, &planned, &mv, &dv)?;
        Ok(if ok { PIECES_MOVED } else { PIECES_SKIPPED })
    }
}
unsafe fn move_scope(
    rel: &HostRel,
    kind: u32,
    it: &CTailItem,
    part: &CTailPart,
    cut: u32,
    whole: Option<&Pick>,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let stream = opt_slice(part.stream, usize::try_from(part.nstream).unwrap_or(0));
        let want = tail_blocks_from(stream, cut);
        let mut to = Vec::new();
        if want > 0 {
            let max = want.min(SIFT_TAIL_MAX_PIECES) as usize;
            to.resize(max, FromZeros::new_zeroed());
            let nto = alloc_pieces(rel, want, cut, whole, &mut to)?;
            to.truncate(nto);
        }
        if to.is_empty() && cut != HEADER_ONLY {
            return Ok(if want > 0 { PIECES_NO_ROOM } else { PIECES_SKIPPED });
        }
        if cut != HEADER_ONLY {
            let snap = sift_f2s3_tail_rel_snap_try(rel, ptr::null(), false)?;
            let below = whole.map_or(cut, |w| w.below_part.max(w.below_cut));
            let extents = (2 * part.nstream.max(0) as u32) + (to.len() as u32);
            let extra = extents.saturating_sub(it.inline_extents);
            let sdir = (snap.nscopes.max(0) as u32).div_ceil(SIFT_SCOPEDIR_CAP as u32);
            let pages = 2 + snap.partdir_level + sdir + extra.div_ceil(SIFT_EXTLIST_CAP as u32);
            if !check_meta_room_or_release(rel, below, pages, &to)? {
                return Ok(PIECES_NO_ROOM);
            }
        }
        let mut ok = false;
        let st = if kind == TAIL_SCOPE_CHUNK && it.scope_ord == c_int::from(SIFT_SCOPE_LINEAGE_ORD) {
            sift_tail_transform_move_event(
                rel.as_ptr(),
                it.scope_slot,
                it.generation,
                it.scope_header,
                cut,
                to.as_ptr(),
                to.len() as i32,
                &mut ok,
                &mut eb,
            )
        } else if kind == TAIL_SCOPE_CHUNK {
            let (rblocks, mut root_to) = (it.scope_root_blocks, Vec::new());
            if rblocks > 0 {
                let rmax = rblocks.min(SIFT_TAIL_MAX_PIECES) as usize;
                root_to.resize(rmax, FromZeros::new_zeroed());
                let nr = alloc_pieces(rel, rblocks, cut, whole, &mut root_to)?;
                if nr == 0 {
                    release_extents(rel, &to)?;
                    return Ok(PIECES_NO_ROOM);
                }
                root_to.truncate(nr);
            }
            sift_tail_f2_scope_move_chunk(
                rel.as_ptr(),
                it.scope_ord,
                it.scope_slot,
                it.generation,
                it.scope_header,
                cut,
                to.as_ptr(),
                to.len() as i32,
                if root_to.is_empty() { ptr::null() } else { root_to.as_ptr() },
                root_to.len() as i32,
                &mut ok,
                &mut eb,
            )
        } else {
            sift_tail_f2_scope_move_tail(
                rel.as_ptr(),
                it.scope_ord,
                it.generation,
                it.scope_header,
                cut,
                to.as_ptr(),
                to.len() as i32,
                &mut ok,
                &mut eb,
            )
        };
        check_eb(st, &eb)?;
        if !ok {
            return Ok(PIECES_SKIPPED);
        }
        sift_pg_base::host_result!(sift_tail_invalidate(rel.as_ptr()))?;
        Ok(PIECES_MOVED)
    }
}
pub(super) unsafe fn tail_move_pieces(
    rel: &HostRel,
    kind: u32,
    it: &CTailItem,
    part: &CTailPart,
    cut: u32,
    whole: Option<&Pick>,
) -> Result<c_int, SiftError> {
    unsafe {
        let _guard = MetaMoveGuard::set(rel);
        let res = if kind == TAIL_SCOPE || kind == TAIL_SCOPE_CHUNK {
            move_scope(rel, kind, it, part, cut, whole)
        } else {
            let lock = PartLock::Compact.of(rel, (*it.entry).part_id);
            if let Some(_lock) = lock.try_hold(LockMode::EXCLUSIVE)? {
                move_pieces_locked(rel, it, cut, whole)
            } else {
                Ok(PIECES_SKIPPED)
            }
        };
        if res.is_err() {
            note_orphans(rel);
        }
        res
    }
}
pub(super) unsafe fn tail_move_below(
    rel: &HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    span: &Span,
    it: &CTailItem,
    pick: &Pick,
    horizon: u64,
    keep_dead: bool,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        let max = (span.blocks / SIFT_FSM_MAX_EXTENT + SIFT_FSM_NCLASSES as u64 + 1) as usize;
        let mut ext: Vec<CExtent> = vec![FromZeros::new_zeroed(); max];
        let mut n = alloc_below(rel, span.blocks, pick.below_part, false, &mut ext)?;
        if n == 0 {
            n = alloc_below(rel, span.blocks, pick.below_cut, false, &mut ext)?;
        }
        if n == 0 {
            return Ok((false, false));
        }
        let (part_id, key_lo) = if it.entry.is_null() {
            (0u64, ptr::null())
        } else {
            let e = &*it.entry;
            (e.part_id, e.key_lo.as_ptr())
        };
        let mut rewritten = false;
        sift_pg_base::host_result!(sift_f2s3_tail_compact_pref_try(
            rel.as_ptr(),
            store,
            span.kind,
            part_id,
            key_lo,
            it.generation,
            it.scope_ord,
            horizon,
            keep_dead,
            ext.as_ptr(),
            n as c_int,
            &mut rewritten
        ))?;
        Ok((true, rewritten))
    }
}
sift_pg_base::pg_status! {
    fn sift_tail_transform_move_event(rel: *mut HostRel, slot: u32, generation: u64, header: u32, cut: u32, to: *const CExtent, nto: c_int, ok: *mut bool);
    fn sift_tail_f2_scope_move_chunk(rel: *mut HostRel, ord: c_int, slot: u32, generation: u64, header: u32, cut: u32, to: *const CExtent, nto: c_int, root_to: *const CExtent, nroot_to: c_int, ok: *mut bool);
    fn sift_tail_f2_scope_move_tail(rel: *mut HostRel, ord: c_int, generation: u64, header: u32, cut: u32, to: *const CExtent, nto: c_int, ok: *mut bool);
}
