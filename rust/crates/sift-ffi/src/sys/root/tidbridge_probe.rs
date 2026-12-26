//! Thin C-ABI shim for `SiftTidBridge` finalize, pack, and probe operations,
//! delegating core algorithms to `sift_col_am::tidbridge_ops`.

use core::cmp::Ordering;
use core::ffi::c_int;
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_col_am::tidbridge_ops::{
    TidBridgePageView, TidBridgeSbMut, TidBridgeSbView, TidProbeState, extract_block_mask, find_sb,
    granule_may_match, index_superblocks, locate_tid, probe_vec_slices,
};

use crate::guard::{opt_slice, opt_slice_mut};

use super::{SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, SIFT_SB_SHIFT, host_alloc_in, host_free_ptr};
use crate::sys::root::tidbridge::{
    SIDE_FLAGS, SIFT_TBR_HAS_ROWLOC, SIFT_TBR_HAS_SCORES, SIFT_TIDB_MAX_OFFSET, SIFT_TIDP_ARRAY,
    SIFT_TIDP_LOSSY, SiftTidBridge, SiftTidBridgePage, SiftTidBridgeSB, SiftTidProbe,
    SiftTidRowLoc, clear_build, map_free, row_count, sift_tidbridge_add_tid, sift_tidbridge_create,
};

impl TidBridgeSbView for SiftTidBridgeSB {
    #[inline]
    fn sb_id(&self) -> u32 {
        self.sb
    }
    #[inline]
    fn first_page_idx(&self) -> u32 {
        self.first_page_idx
    }
    #[inline]
    fn page_mask(&self) -> &[u64] {
        &self.page_mask
    }
    #[inline]
    fn lossy_mask(&self) -> &[u64] {
        &self.lossy_mask
    }
    #[inline]
    fn sb_blk_bloom(&self) -> u64 {
        self.sb_blk_bloom
    }
}

impl TidBridgeSbMut for SiftTidBridgeSB {
    #[inline]
    fn set_first_page_idx(&mut self, idx: u32) {
        self.first_page_idx = idx;
    }
    #[inline]
    fn add_active_pages(&mut self, n: u32) {
        self.active_pages += n;
    }
    #[inline]
    fn or_blk_bloom(&mut self, bit: u64) {
        self.sb_blk_bloom |= bit;
    }
}

impl TidBridgePageView for SiftTidBridgePage {
    #[inline]
    fn kind(&self) -> u8 {
        self.kind
    }
    #[inline]
    fn n(&self) -> u8 {
        self.n
    }
    #[inline]
    fn payload_off(&self) -> u32 {
        self.payload_off
    }
    #[inline]
    fn side_off(&self) -> u32 {
        self.side_off
    }
}

#[inline]
const fn to_c_probe(st: TidProbeState) -> SiftTidProbe {
    match st {
        TidProbeState::No => SiftTidProbe::No,
        TidProbeState::Exact => SiftTidProbe::Exact,
        TidProbeState::Lossy => SiftTidProbe::Lossy,
    }
}

type BridgeSlices<'a> = (
    &'a [SiftTidBridgeSB],
    &'a [SiftTidBridgePage],
    &'a [u16],
    &'a [[u64; SIFT_OFFMASK_WORDS]],
);

fn bridge_slices(br: &SiftTidBridge) -> BridgeSlices<'_> {
    // SAFETY: finalized `br` owns valid slices matching its length fields.
    unsafe {
        (
            opt_slice(br.sbs, br.nsbs as usize),
            opt_slice(br.pages, br.npages as usize),
            opt_slice(br.array_pool, br.array_len as usize),
            opt_slice(br.bm_pool, br.bm_len as usize),
        )
    }
}

unsafe fn alloc_opt<T>(mcxt: *mut HostMemCtx, count: u32) -> *mut T {
    if count == 0 {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `mcxt` is a valid host memory context.
    unsafe { crate::sys::root::filter::host_alloc_typed::<T>(mcxt, count as usize, false) }
}

unsafe fn pack_pages(br: &mut SiftTidBridge) {
    let npages = br.npages as usize;
    // SAFETY: build-time `pages` and `pblk` hold `npages` elements.
    let (old_pages, old_pblk, old_arr, old_bm) = unsafe {
        (
            opt_slice(br.pages, npages),
            opt_slice(br.pblk, npages),
            opt_slice(br.array_pool, br.array_len as usize),
            opt_slice(br.bm_pool, br.bm_len as usize),
        )
    };
    let mut order = Vec::with_capacity(npages);
    let mut narray = 0u32;
    let mut nbm = 0u32;
    for (i, (p, &blk)) in old_pages.iter().zip(old_pblk.iter()).enumerate() {
        if p.kind == SIFT_TIDP_LOSSY {
            continue;
        }
        order.push(((blk as u64) << 32) | (i as u64));
        if p.kind == SIFT_TIDP_ARRAY {
            narray += p.n as u32;
        } else {
            nbm += 1;
        }
    }
    order.sort_unstable();
    let nexact = order.len() as u32;

    // SAFETY: allocates packed arrays in `br.mcxt`.
    let (pages_ptr, arr_ptr, bm_ptr) = unsafe {
        (
            alloc_opt::<SiftTidBridgePage>(br.mcxt, nexact),
            alloc_opt::<u16>(br.mcxt, narray),
            alloc_opt::<[u64; SIFT_OFFMASK_WORDS]>(br.mcxt, nbm),
        )
    };
    // SAFETY: freshly allocated arrays have exact capacities `(nexact, narray, nbm)`.
    let (dst_pages, dst_arr, dst_bm) = unsafe {
        (
            opt_slice_mut(pages_ptr, nexact as usize),
            opt_slice_mut(arr_ptr, narray as usize),
            opt_slice_mut(bm_ptr, nbm as usize),
        )
    };

    let mut cur_arr = 0usize;
    let mut cur_bm = 0usize;
    let mut side = 0u32;
    for (j, &packed) in order.iter().enumerate() {
        let old_i = (packed & 0xFFFF_FFFF) as usize;
        let mut p = old_pages[old_i];
        if p.kind == SIFT_TIDP_ARRAY {
            let n = p.n as usize;
            let src_off = p.payload_off as usize;
            dst_arr[cur_arr..cur_arr + n].copy_from_slice(&old_arr[src_off..src_off + n]);
            p.payload_off = cur_arr as u32;
            cur_arr += n;
        } else {
            dst_bm[cur_bm] = old_bm[p.payload_off as usize];
            p.payload_off = cur_bm as u32;
            cur_bm += 1;
        }
        p.side_off = side;
        side += if p.kind == SIFT_TIDP_ARRAY {
            p.n as u32
        } else {
            row_count(&dst_bm[p.payload_off as usize])
        };
        dst_pages[j] = p;
    }

    // SAFETY: frees old unpacked build pools.
    unsafe {
        host_free_ptr(br.pages.cast());
        host_free_ptr(br.array_pool.cast());
        host_free_ptr(br.bm_pool.cast());
    }
    br.pages = pages_ptr;
    br.array_pool = arr_ptr;
    br.bm_pool = bm_ptr;
    br.npages = nexact;
    br.page_cap = nexact;
    br.array_len = cur_arr as u32;
    br.array_cap = cur_arr as u32;
    br.bm_len = cur_bm as u32;
    br.bm_cap = cur_bm as u32;
}

unsafe fn place_side(br: &mut SiftTidBridge) {
    let side = br.ntids as usize;
    if (br.flags & SIFT_TBR_HAS_SCORES) != 0 {
        br.scores = if side > 0 {
            // SAFETY: allocates zeroed scores array in `br.mcxt`.
            unsafe { host_alloc_in(br.mcxt, side * size_of::<f32>(), align_of::<f32>(), true) }
                .cast::<f32>()
        } else {
            ptr::null_mut()
        };
    }
    if (br.flags & SIFT_TBR_HAS_ROWLOC) != 0 {
        br.rowlocs = if side > 0 {
            // SAFETY: allocates zeroed rowlocs array in `br.mcxt`.
            unsafe {
                host_alloc_in(
                    br.mcxt,
                    side * size_of::<SiftTidRowLoc>(),
                    align_of::<SiftTidRowLoc>(),
                    true,
                )
            }
            .cast::<SiftTidRowLoc>()
        } else {
            ptr::null_mut()
        };
    }
    // SAFETY: `br` is finalized and owns `pending`, `scores`, `rowlocs`, and finalized pools.
    let (sbs, pages, arr, bm, pending, scores_sl, rowlocs_sl) = unsafe {
        let pend = opt_slice_mut(br.pending, br.npending as usize);
        if pend.len() > 1 {
            pend.sort_unstable_by(|x, y| match x.key.cmp(&y.key) {
                Ordering::Equal => x.seq.cmp(&y.seq),
                ord => ord,
            });
        }
        (
            opt_slice(br.sbs, br.nsbs as usize),
            opt_slice(br.pages, br.npages as usize),
            opt_slice(br.array_pool, br.array_len as usize),
            opt_slice(br.bm_pool, br.bm_len as usize),
            pend,
            opt_slice_mut(br.scores, side),
            opt_slice_mut(br.rowlocs, side),
        )
    };
    for e in pending.iter() {
        let (st, pg_idx, rank) = locate_tid(sbs, pages, arr, bm, SIFT_SB_SHIFT, e.key);
        if st != TidProbeState::Exact {
            continue;
        }
        let slot = (pages[pg_idx].side_off + rank) as usize;
        if (e.has & SIFT_TBR_HAS_SCORES) != 0 && slot < scores_sl.len() {
            scores_sl[slot] = e.score;
        }
        if (e.has & SIFT_TBR_HAS_ROWLOC) != 0 && slot < rowlocs_sl.len() {
            rowlocs_sl[slot] = e.loc;
        }
    }
}

/// Binary-searches `br` for superblock `sb`.
///
/// # Safety
/// `br` must be a valid finalized `SiftTidBridge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_probe_sb(
    br: *const SiftTidBridge,
    sb: u32,
) -> *const SiftTidBridgeSB {
    // SAFETY: caller guarantees `br` is valid.
    let Some(br) = (unsafe { br.as_ref() }) else {
        return ptr::null();
    };
    // SAFETY: `br.sbs` holds `br.nsbs` readable entries sorted by `.sb`.
    let sbs = unsafe { opt_slice(br.sbs, br.nsbs as usize) };
    find_sb(sbs, sb).map_or(ptr::null(), |idx| &raw const sbs[idx])
}

/// Probes `br` for `key`, optionally writing its score to `score`.
///
/// # Safety
/// `br` must be a valid finalized `SiftTidBridge`; `score` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_probe_tid(
    br: *const SiftTidBridge,
    key: u64,
    score: *mut f32,
) -> SiftTidProbe {
    // SAFETY: caller guarantees `br` is valid.
    let Some(br) = (unsafe { br.as_ref() }) else {
        return SiftTidProbe::No;
    };
    let (sbs, pages, arr, bm) = bridge_slices(br);
    let (st, pg_idx, rank) = locate_tid(sbs, pages, arr, bm, SIFT_SB_SHIFT, key);
    if st == TidProbeState::Exact && !score.is_null() && !br.scores.is_null() {
        // SAFETY: `side_off + rank < br.ntids` and `score` is writable.
        unsafe {
            *score = *br.scores.add((pages[pg_idx].side_off + rank) as usize);
        }
    }
    to_c_probe(st)
}

/// Looks up the row locator of an exact TID.
///
/// # Safety
/// `br` must be a valid finalized `SiftTidBridge` and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_rowloc(
    br: *const SiftTidBridge,
    key: u64,
    out: *mut SiftTidRowLoc,
) -> bool {
    // SAFETY: caller guarantees `br` is valid.
    let Some(br) = (unsafe { br.as_ref() }) else {
        return false;
    };
    if br.rowlocs.is_null() || out.is_null() {
        return false;
    }
    let (sbs, pages, arr, bm) = bridge_slices(br);
    let (st, pg_idx, rank) = locate_tid(sbs, pages, arr, bm, SIFT_SB_SHIFT, key);
    if st != TidProbeState::Exact {
        return false;
    }
    // SAFETY: `side_off + rank < br.ntids` and `out` is writable.
    unsafe {
        *out = *br.rowlocs.add((pages[pg_idx].side_off + rank) as usize);
    }
    true
}

/// Extracts scoring block `b` offset masks from `bsb` into `out[0..SIFT_BLK_PAGES]`.
///
/// # Safety
/// `br`, `bsb`, and `out` must be valid non-null pointers; `out_lossy_pages` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_block_mask(
    br: *const SiftTidBridge,
    bsb: *const SiftTidBridgeSB,
    b: c_int,
    out: *mut [u64; SIFT_OFFMASK_WORDS],
    out_lossy_pages: *mut u64,
) -> u64 {
    // SAFETY: caller guarantees `br`, `bsb`, and `out` are valid.
    let (Some(br), Some(s), out_sl) = (unsafe { br.as_ref() }, unsafe { bsb.as_ref() }, unsafe {
        opt_slice_mut(out, SIFT_BLK_PAGES)
    }) else {
        return 0;
    };
    if out_sl.is_empty() {
        return 0;
    }
    let (_, pages, arr, bm) = bridge_slices(br);
    let (active, lossy) = extract_block_mask(s, pages, arr, bm, SIFT_BLK_PAGES, b as usize, out_sl);
    // SAFETY: caller guarantees `out_lossy_pages` is null or writable.
    if let Some(ol) = unsafe { out_lossy_pages.as_mut() } {
        *ol = lossy;
    }
    active
}

/// Finalizes `br` for probing: sorts superblocks/pages, packs payloads, builds blooms,
/// and places pending side payloads.
///
/// # Safety
/// `br` must be a valid unfinalized `SiftTidBridge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_finalize(br: *mut SiftTidBridge) {
    // SAFETY: caller guarantees `br` is valid.
    let Some(br) = (unsafe { br.as_mut() }) else {
        return;
    };
    if br.finalized {
        return;
    }
    // SAFETY: `br` is valid and unfinalized.
    unsafe { pack_pages(br) };
    br.finalized = true;
    // SAFETY: finalized arrays match length fields.
    let (min_tid, max_tid, bloom) = unsafe {
        let sbs = opt_slice_mut(br.sbs, br.nsbs as usize);
        let pages = opt_slice(br.pages, br.npages as usize);
        let arr = opt_slice(br.array_pool, br.array_len as usize);
        let bm = opt_slice(br.bm_pool, br.bm_len as usize);
        index_superblocks(sbs, pages, arr, bm, SIFT_SB_SHIFT, br.min_tid, br.max_tid)
    };
    br.min_tid = min_tid;
    br.max_tid = max_tid;
    br.blk_bloom_union |= bloom;
    if (br.flags & SIDE_FLAGS) != 0 {
        // SAFETY: `br` is finalized.
        unsafe { place_side(br) };
    }
    // SAFETY: frees temporary build allocations.
    unsafe {
        host_free_ptr(br.pending.cast());
        br.pending = ptr::null_mut();
        br.pending_cap = 0;
        host_free_ptr(br.pblk.cast());
        br.pblk = ptr::null_mut();
        map_free(&mut br.sb_map);
        map_free(&mut br.page_map);
    }
    clear_build(br);
}

/// Builds a finalized bridge from `n` host document IDs (`dpp` docs per page).
///
/// # Safety
/// `mcxt` must be null or a valid host `MemoryContext`; when `n > 0`, `docids` must hold `n` `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_from_docids(
    mcxt: *mut HostMemCtx,
    docids: *const u64,
    n: i64,
    dpp: u32,
) -> *mut SiftTidBridge {
    // SAFETY: allocates bridge in `mcxt`.
    let br = unsafe { sift_tidbridge_create(mcxt, usize::MAX, 0) };
    if br.is_null() {
        return ptr::null_mut();
    }
    let dpp64 = dpp as u64;
    if dpp64 >= 1 && (dpp64 as usize) <= SIFT_TIDB_MAX_OFFSET {
        // SAFETY: `docids` holds `n` readable elements when non-null.
        let ids = unsafe { opt_slice(docids, n.max(0) as usize) };
        for &d in ids {
            let key = ((d / dpp64) << 16) | (d % dpp64 + 1);
            // SAFETY: `br` is valid.
            unsafe { sift_tidbridge_add_tid(br, key) };
        }
    }
    // SAFETY: `br` is valid.
    unsafe { sift_tidbridge_finalize(br) };
    br
}

/// Returns whether a granule `[tid_min, tid_max]` with block bloom `blk_bloom` may match `br`.
///
/// # Safety
/// `br` must be a valid finalized `SiftTidBridge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_granule_may_match(
    br: *const SiftTidBridge,
    tid_min: u64,
    tid_max: u64,
    blk_bloom: u64,
) -> bool {
    // SAFETY: caller guarantees `br` is valid.
    let Some(br) = (unsafe { br.as_ref() }) else {
        return false;
    };
    // SAFETY: `br.sbs` holds `br.nsbs` readable entries sorted by `.sb`.
    let sbs = unsafe { opt_slice(br.sbs, br.nsbs as usize) };
    granule_may_match(
        sbs,
        SIFT_SB_SHIFT,
        br.min_tid,
        br.max_tid,
        br.blk_bloom_union,
        tid_min,
        tid_max,
        blk_bloom,
    )
}

/// Filters a batch of `n` TIDs against exact bridge `br`, writing surviving mask to `live_out`
/// and optional scores to `score_out`.
///
/// # Safety
/// `br` must be a valid finalized exact `SiftTidBridge`; `tid` must hold `n` elements;
/// `live` (if non-null) and `live_out` must hold `(n + 63) / 64` words; `score_out` must hold
/// `n` floats when `br.scores` is non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_probe_vec(
    br: *const SiftTidBridge,
    tid: *const u64,
    live: *const u64,
    n: c_int,
    live_out: *mut u64,
    score_out: *mut f32,
) -> c_int {
    if tid.is_null() || live_out.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: caller guarantees `br` and all batch buffers satisfy documented bounds.
    let Some(br) = (unsafe { br.as_ref() }) else {
        return 0;
    };
    let nu = n as usize;
    let nwords = nu.div_ceil(64);
    let (sbs, pages, arr, bm) = bridge_slices(br);
    // SAFETY: caller guarantees `tid`, `live`, `live_out`, `br.scores`, and `score_out` bounds.
    let (tids, live_in, out_bits, scores_in, scores_out) = unsafe {
        (
            opt_slice(tid, nu),
            if live.is_null() {
                None
            } else {
                Some(opt_slice(live, nwords))
            },
            opt_slice_mut(live_out, nwords),
            if br.scores.is_null() {
                None
            } else {
                Some(opt_slice(br.scores, br.ntids as usize))
            },
            if score_out.is_null() || br.scores.is_null() {
                None
            } else {
                Some(opt_slice_mut(score_out, nu))
            },
        )
    };
    probe_vec_slices(
        sbs,
        pages,
        arr,
        bm,
        scores_in,
        SIFT_SB_SHIFT,
        tids,
        live_in,
        out_bits,
        scores_out,
    )
}
