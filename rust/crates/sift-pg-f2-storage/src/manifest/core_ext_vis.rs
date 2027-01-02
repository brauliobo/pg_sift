use super::{INVALID_BLOCK_NUMBER, corrupt_err};
use crate::f2::manifest::CSiftExtent;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{Ordering, fence};
use sift_abi::HostRel;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::io::{SIFT_EXTLIST_CAP, format_extlist_page};

use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftVis;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVisF2Guard {
    index: *mut HostRel,
    pub scan_ver: u64,
    pub checked_ver: u64,
    pub part_id: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub part_gen: u64,
    pub dv_gen: u64,
    pub dv_blk: u32,
    pub dv_len: u32,
    pub moved: bool,
    pub remapped: bool,
}
impl CSiftVisF2Guard {
    pub fn empty() -> Self {
        Self {
            index: core::ptr::null_mut(),
            scan_ver: 0,
            checked_ver: 0,
            part_id: 0,
            key_lo: [0u8; SIFT_BOUND_BYTES],
            part_gen: 0,
            dv_gen: 0,
            dv_blk: 0,
            dv_len: 0,
            moved: false,
            remapped: false,
        }
    }
    pub(crate) fn index(&self) -> Option<&HostRel> {
        // SAFETY: `index` is null (from `empty()`) or a live `HostRel` from `sift_vis_f2_begin`.
        unsafe { self.index.as_ref() }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct DirtyBlocks {
    blks: *const u32,
    n: c_int,
    i: c_int,
}
use super::fsm::release_guard::{UncommittedGuard, allocate_meta};
use crate::manifest::fm::{
    sift_r3_vis_dv_stream_len_try, sift_r3_vis_f2_desc_try, sift_r3_vis_f2_manifest_now_try, sift_r3_vis_f2_part_try,
    sift_r3_vis_part_unchanged_try,
};
pub fn sift_rs_extlist_write_guarded(
    rel: &HostRel,
    part_gen: u64,
    part_id: u32,
    ext: &[CSiftExtent],
    mut guard: Option<&mut UncommittedGuard>,
    out_head: &mut u32,
) -> Result<(), SiftError> {
    let blocks = ext
        .chunks(SIFT_EXTLIST_CAP)
        .map(|_| allocate_meta(rel, guard.as_deref_mut()))
        .collect::<Result<Vec<_>, _>>()?;
    super::rt::bulk::pages_write_inner(rel, &blocks, |i, image| {
        let chunk = &ext[i * SIFT_EXTLIST_CAP..];
        let pairs: Vec<_> = chunk.iter().take(SIFT_EXTLIST_CAP).map(|e| (e.start, e.nblocks)).collect();
        format_extlist_page(
            image,
            part_gen,
            part_id,
            &pairs,
            blocks.get(i + 1).copied().unwrap_or(INVALID_BLOCK_NUMBER),
        )
    })?;
    *out_head = blocks.first().copied().unwrap_or(INVALID_BLOCK_NUMBER);
    Ok(())
}

/* ---- vis.c ---- */
pub extern "C" fn sift_vis_f2_begin(g: &mut CSiftVisF2Guard, index: Option<&HostRel>, manifest_ver: u64) {
    *g = CSiftVisF2Guard {
        index: index.map_or(core::ptr::null_mut(), HostRel::as_ptr),
        scan_ver: manifest_ver,
        checked_ver: 0,
        part_id: 0,
        key_lo: [0u8; SIFT_BOUND_BYTES],
        part_gen: 0,
        dv_gen: 0,
        dv_blk: 0,
        dv_len: 0,
        moved: false,
        remapped: false,
    };
}

use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
pub fn sift_rs_vis_f2_part(
    guard: &mut CSiftVisF2Guard,
    e: &SiftPartitionEntry,
    d: &SiftPartDesc,
) -> Result<(), SiftError> {
    let index = guard.index().ok_or_else(|| SiftError::invariant("uninitialized visibility guard"))?;
    let index_ptr = core::ptr::from_ref(index);
    sift_r3_vis_f2_part_try(unsafe { &*index_ptr }, e, d, guard)?;
    guard.checked_ver = guard.scan_ver;
    guard.remapped = false;
    Ok(())
}
pub unsafe fn sift_rs_vis_f2_manifest_now(index: &HostRel, out_ver: &mut u64) -> Result<(), SiftError> {
    *out_ver = sift_r3_vis_f2_manifest_now_try(index)?;
    Ok(())
}
pub fn sift_rs_vis_f2_desc(guard: &mut CSiftVisF2Guard, d: Option<&SiftPartDesc>) -> Result<(), SiftError> {
    let Some(d) = d else {
        guard.part_gen = 0;
        guard.moved = true;
        return Ok(());
    };
    let index = guard.index().ok_or_else(|| SiftError::invariant("uninitialized visibility guard"))?;
    let index_ptr = core::ptr::from_ref(index);
    sift_r3_vis_f2_desc_try(unsafe { &*index_ptr }, guard.scan_ver, d, guard)?;
    Ok(())
}
fn vis_f2_current_inner(g: &mut CSiftVisF2Guard) -> Result<bool, SiftError> {
    if g.moved {
        return Ok(false);
    }
    let index_raw = g.index().map_or(core::ptr::null(), core::ptr::from_ref);
    let index = unsafe { index_raw.as_ref() }.ok_or_else(|| SiftError::invariant("uninitialized visibility guard"))?;
    if g.dv_len != 0 {
        let mut cur_len = 0u32;
        sift_r3_vis_dv_stream_len_try(index, g.dv_blk, &mut cur_len)?;
        g.moved = cur_len != g.dv_len;
    }
    fence(Ordering::Acquire);
    let now = sift_r3_vis_f2_manifest_now_try(index)?;
    if !g.moved && now != g.checked_ver {
        let same = sift_r3_vis_part_unchanged_try(index, g.part_id, &g.key_lo, g.part_gen, g.dv_gen)?;
        g.moved = !same;
        g.checked_ver = now;
    }
    Ok(!g.moved)
}
pub fn sift_rs_vis_f2_current(g: &mut CSiftVisF2Guard, out_cur: &mut bool) -> Result<(), SiftError> {
    let cur = vis_f2_current_inner(g)?;
    *out_cur = cur;
    Ok(())
}
unsafe extern "C" fn dirty_next(arg: *mut c_void) -> u32 {
    unsafe {
        let d = &mut *arg.cast::<DirtyBlocks>();
        if d.i < d.n {
            let blk = *d.blks.add(d.i as usize);
            d.i += 1;
            blk
        } else {
            INVALID_BLOCK_NUMBER
        }
    }
}
fn filter_run(v: &mut CSiftVis, tids: &[u64], cand: &[(u32, u16)], sel: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
        let blk = cand[0].0;
        for &(_, row) in cand {
            let off = (tids[usize::from(row)] & 0xFFFF) as usize;
            if off == 0 || off > SIFT_OFFMASK_WORDS * 64 {
                return Err(corrupt_err(format!("A row of block {blk} names the heap offset {off}.")));
            }
            offmask[(off - 1) / 64] |= 1u64 << ((off - 1) % 64);
        }
        (crate::host::bindings().csys.vis_filter_page)(v, blk, &mut offmask)?;
        for &(_, row) in cand {
            let off = (tids[usize::from(row)] & 0xFFFF) as usize;
            if ((offmask[(off - 1) / 64] >> ((off - 1) % 64)) & 1) == 0 {
                let r = usize::from(row);
                sel[r >> 6] &= !(1u64 << (r & 63));
            }
        }
        Ok(())
    }
}

pub fn sift_rs_vis_f2_granule_filter(
    v: &mut CSiftVis,
    guard: &mut CSiftVisF2Guard,
    tid_min: u64,
    tid_max: u64,
    tids: &[u64],
    sel: &mut [u64],
    out_left: &mut u16,
) -> Result<(), SiftError> {
    unsafe {
        let vis_ptr = core::ptr::from_mut(v);
        let range_av =
            (crate::host::bindings().csys.vis_range_visible)(vis_ptr, (tid_min >> 16) as u32, (tid_max >> 16) as u32)?;
        let fast_ok = if range_av { vis_f2_current_inner(guard)? } else { false };
        let nwords = sel.len();
        if !fast_ok {
            let mut cand: Vec<(u32, u16)> = Vec::new();
            for w in 0..nwords {
                let mut m = sel[w];
                while m != 0 {
                    let tz = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let r = w * 64 + tz;
                    let blk = (tids[r] >> 16) as u32;
                    cand.push((blk, r as u16));
                }
            }
            cand.sort_unstable();
            let blks: Vec<u32> = cand.iter().map(|c| c.0).collect();
            let mut bits = vec![0u64; cand.len().div_ceil(64) + 1];
            (crate::host::bindings().csys.vis_visible_blocks)(vis_ptr, &blks, &mut bits)?;
            if !vis_f2_current_inner(guard)? {
                for w in &mut bits[..cand.len().div_ceil(64)] {
                    *w = 0;
                }
            }
            let mut dirty: Vec<u32> = Vec::new();
            for (i, &(blk, _)) in cand.iter().enumerate() {
                if ((bits[i / 64] >> (i % 64)) & 1) == 0 && (i == 0 || blk != cand[i - 1].0) {
                    dirty.push(blk);
                }
            }
            let own_stream = (*vis_ptr).stream.is_null() && dirty.len() > 1;
            let mut db = DirtyBlocks { blks: dirty.as_ptr(), n: dirty.len() as c_int, i: 0 };
            if own_stream {
                (crate::host::bindings().csys.vis_stream)(vis_ptr, dirty_next, (&raw mut db).cast(), false)?;
            }
            let mut run_res = Ok(());
            let mut i = 0usize;
            for grp in cand.chunk_by(|a, b| a.0 == b.0) {
                if ((bits[i / 64] >> (i % 64)) & 1) == 0
                    && let Err(e) = filter_run(v, tids, grp, sel)
                {
                    run_res = Err(e);
                    break;
                }
                i += grp.len();
            }
            if own_stream {
                (crate::host::bindings().csys.sift_vis_stream_end)(vis_ptr);
            }
            run_res?;
        }
        *out_left = sel.iter().map(|word| word.count_ones() as u16).sum();
        Ok(())
    }
}
