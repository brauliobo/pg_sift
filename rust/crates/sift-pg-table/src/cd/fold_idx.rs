use super::fold_orch::Trail;
use crate::common::init_page_recs;
use crate::host::sift_col_delta_recs_next;
use crate::host::{pg_mcxt_reset, sift_col_delta_collect_record};
use crate::host::{sift_col_delta_collector_set_cut, sift_col_delta_patches_all};
use crate::host::{sift_col_delta_gran_map, sift_rs_col_delta_part_map_take};
use crate::host::{sift_granule_state_digest_col_patch, sift_granule_state_digest_finish};
use crate::host_helpers::host_free;
use crate::types::CSiftColDeltaPartMap;
use crate::types::SIFT_CDCOL_KIND_SHIFT;
use crate::types::{CSiftColDeltaCollector, CSiftColDeltaGranMap, CSiftColDeltaPatchIter};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::agg::SIFT_CELL_STR;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_part::granule_state::GranuleColDigest;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_CDCOL_IS_NULL, SIFT_CDENT_FLAG_LEAF_ADDR};
use sift_pg_base::abi::consts_shared::{SIFT_CD_ATT_TID_REMAP, SIFT_CDCOL_KIND_MASK};
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch as FmPatch;
pub use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::hash::hash_bytes_seeded;
use sift_table_f2::col_delta::watch_exec::{cd_cell_digest, cd_record_cut};
use sift_table_f2::col_delta::{FoldIdxState, FoldWinProbe, finalize_gran_col_digests};
/// C-ABI layout matching `SiftColDeltaPatch` (`src/core/f2/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CPatchVal {
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
}
impl core::fmt::Debug for CPatchVal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CPatchVal(..)")
    }
}
const _: () = assert!(core::mem::size_of::<CSiftColDeltaPatch>() == 16);
#[derive(Debug)]
pub struct SiftRsFoldIdx {
    inner: FoldIdxState,
    wcx: Option<ptr::NonNull<sift_abi::HostMemCtx>>,
    win_map: *mut CSiftColDeltaPartMap,
}
pub unsafe extern "C" fn sift_col_delta_patch_bits(p: *const CSiftColDeltaPatch) -> i64 {
    unsafe {
        let Some(patch) = p.as_ref() else {
            return 0;
        };
        if (patch.flags & SIFT_CDCOL_IS_NULL) != 0 {
            return 0;
        }
        let kind = (patch.flags & SIFT_CDCOL_KIND_MASK) >> SIFT_CDCOL_KIND_SHIFT;
        if u32::from(kind) == SIFT_CELL_STR {
            hash_bytes_seeded(
                opt_slice(core::ptr::with_exposed_provenance::<u8>(patch.val_bits as usize), patch.vlen as usize),
                0,
            ) as i64
        } else {
            patch.val_bits as i64
        }
    }
}
impl SiftRsFoldIdx {
    pub fn new(gens: &[u64], npages: usize) -> Self {
        Self { inner: FoldIdxState::new(gens, npages), wcx: None, win_map: ptr::null_mut() }
    }
    pub fn probe(&mut self, gen_idx: c_int, gid: u32, tids_only: bool) -> FoldWinProbe {
        let probe = self.inner.win_probe(gen_idx, gid, tids_only, self.win_map.is_null());
        if probe == FoldWinProbe::Empty
            && self.inner.has_win
            && self.inner.win_gen == gen_idx
            && (self.inner.win_lo..self.inner.win_hi).contains(&gid)
        {
            self.win_map = ptr::null_mut();
        }
        probe
    }
    pub fn ngranules(&self, gen_idx: c_int) -> u32 {
        self.inner.ngranules(gen_idx as usize)
    }
    pub unsafe fn reset(&mut self) {
        self.inner.win_set(false, 0, 0, 0, false);
        self.win_map = ptr::null_mut();
        if let Some(cx) = self.wcx {
            unsafe { pg_mcxt_reset(cx.as_ptr()) };
        }
    }
}
pub fn sift_rs_fold_idx_add(
    x: Option<&mut SiftRsFoldIdx>,
    gen_idx: c_int,
    page: c_int,
    seq: u32,
    part_gen: u64,
    granule_id: u32,
    ncols: u8,
) {
    if let Some(idx) = x {
        idx.inner.add(gen_idx as usize, page as usize, seq, part_gen, granule_id, ncols);
    }
}
pub fn sift_col_delta_fold_idx_has_part(x: Option<&SiftRsFoldIdx>, gen_idx: c_int) -> bool {
    x.is_some_and(|idx| idx.inner.has_part(gen_idx as usize))
}
pub fn sift_rs_fold_idx_gran_patches(x: Option<&SiftRsFoldIdx>, gen_idx: c_int, granule_id: u32) -> u32 {
    x.map_or(0, |idx| idx.inner.granule_patches(gen_idx as usize, granule_id))
}
#[inline]
fn next_patch_from_iter(it: &mut CSiftColDeltaPatchIter) -> Option<&FmPatch> {
    let n = it.n.max(0) as usize;
    if n == 0 {
        return None;
    }
    unsafe {
        if n == 1 {
            if it.at[0] == it.end[0] {
                return None;
            }
            let p = &*it.at[0];
            it.at[0] = it.at[0].add(1);
            return Some(p);
        }
        let mut best: Option<(i16, u16, *const FmPatch)> = None;
        for i in 0..n {
            if it.at[i] != it.end[i] {
                let cur = &*it.at[i];
                let key = (cur.attnum, cur.row_ordinal);
                if best.is_none_or(|(ba, br, _)| key < (ba, br)) {
                    best = Some((key.0, key.1, it.at[i]));
                }
            }
        }
        let (ba, br, best_ptr) = best?;
        for i in 0..n {
            if it.at[i] != it.end[i] {
                let cur = &*it.at[i];
                if cur.attnum == ba && cur.row_ordinal == br {
                    it.at[i] = it.at[i].add(1);
                }
            }
        }
        Some(&*best_ptr)
    }
}
#[inline]
fn fm_patch_bits(p: &FmPatch) -> i64 {
    unsafe { sift_col_delta_patch_bits(p as *const FmPatch) }
}
#[derive(Debug)]
pub struct FoldWindow {
    pub gen_idx: c_int,
    pub granule_id: u32,
    pub nrecords: u32,
    pub tid_remap_only: bool,
}
impl SiftRsFoldIdx {
    unsafe fn collect(
        &self,
        trail: &mut Trail,
        window: &FoldWindow,
        win_hi: u32,
        rows: core::ops::Range<u32>,
        collector: &mut CSiftColDeltaCollector,
    ) -> Result<(), SiftError> {
        let FoldWindow { gen_idx, granule_id, nrecords, tid_remap_only } = *window;
        let idx = self;
        unsafe {
            let g = gen_idx as usize;
            let limit = (trail.npages.max(0) as usize).min(idx.inner.npages());
            let part_gen = idx.inner.part_gen(g);
            for i in 0..limit {
                if !idx.inner.page_hits(g, i, granule_id, win_hi) {
                    continue;
                }
                let page = super::trail::sift_rs_trail_read_page(&mut trail.rs, i as i32, &trail.reader)?;
                if !page.why.is_null() {
                    super::fold_orch::sift_pg_cd_corrupt_why(
                        &*trail.rel,
                        core::ffi::CStr::from_ptr(page.why),
                        trail.part_id,
                    );
                }
                trail.last_page = page.page;
                let (mut first_seq, nrec, pg) = (page.first_seq, page.nrec, page.page);
                let first_ptr = pg.cast::<u8>();
                let (page_bytes, mut recs) = init_page_recs(pg, false);
                let (mut left, mut rec_ptr) = (nrec, ptr::null());
                let mut h = SiftColDeltaEntryHdr::default();
                while left > 0 && sift_col_delta_recs_next(&mut recs, &mut rec_ptr, &mut h) {
                    let seq = first_seq;
                    first_seq = first_seq.wrapping_add(1);
                    left -= 1;
                    if seq >= nrecords {
                        break;
                    }
                    if idx.inner.bit_test(seq)
                        && h.part_gen == part_gen
                        && h.granule_id >= granule_id
                        && h.granule_id < win_hi
                        && rows.contains(&u32::from(h.row_ordinal))
                        && (!tid_remap_only || (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0)
                    {
                        let end_off = (recs.p as usize).saturating_sub(first_ptr as usize);
                        let cut = cd_record_cut(page_bytes, end_off);
                        sift_col_delta_collector_set_cut(collector, cut);
                        sift_col_delta_collect_record(collector, rec_ptr, &h);
                    }
                }
            }
            Ok(())
        }
    }
}
pub unsafe fn sift_rs_fold_idx_gran_digest(granule_id: u32, gm: Option<&CSiftColDeltaGranMap>) -> u64 {
    let Some(gm) = gm else {
        return 0;
    };
    let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
    unsafe { sift_col_delta_patches_all(&mut it, gm) };
    let mut digest = 0u64;
    while let Some(p) = next_patch_from_iter(&mut it) {
        if p.attnum != SIFT_CD_ATT_TID_REMAP {
            digest =
                digest.wrapping_add(cd_cell_digest(granule_id, p.row_ordinal, p.attnum, p.flags, fm_patch_bits(p)));
        }
    }
    digest
}
#[derive(Debug, Default)]
pub struct FoldDigest {
    pub cut: u64,
    pub lo: u64,
    pub hi: u64,
    pub cols: *mut GranuleColDigest,
    pub count: u32,
}
pub unsafe fn sift_rs_fold_idx_gran_state_from_gm(gm: &CSiftColDeltaGranMap) -> Option<FoldDigest> {
    unsafe {
        let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
        sift_col_delta_patches_all(&mut it, gm);
        let (mut cols, mut ncols, mut cap, mut any) = (ptr::null_mut(), 0u32, 0u32, false);
        while let Some(p) = next_patch_from_iter(&mut it) {
            if p.attnum == SIFT_CD_ATT_TID_REMAP {
                continue;
            }
            any = true;
            sift_granule_state_digest_col_patch(&mut cols, &mut ncols, &mut cap, p as *const FmPatch);
        }
        if !any {
            if !cols.is_null() {
                host_free(cols);
            }
            return None;
        }
        let col_slice = opt_slice_mut(cols, ncols as usize);
        let (h0, h1) = finalize_gran_col_digests(
            col_slice,
            |c| {
                sift_granule_state_digest_finish(true, &mut c.hash_lo, &mut c.hash_hi);
                (c.hash_lo, c.hash_hi)
            },
            |c| c.attnum,
        );
        Some(FoldDigest { cut: gm.delta_cut, lo: h0, hi: h1, cols, count: ncols })
    }
}
pub unsafe fn sift_rs_fold_apply_row_tids(gm: &CSiftColDeltaGranMap, dst: &mut [u64]) {
    let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
    unsafe {
        sift_col_delta_patches_all(&mut it, gm);

        while let Some(p) = next_patch_from_iter(&mut it) {
            if p.attnum == SIFT_CD_ATT_TID_REMAP && usize::from(p.row_ordinal) < dst.len() {
                dst[usize::from(p.row_ordinal)] = p.val_bits;
            }
        }
    }
}
impl SiftRsFoldIdx {
    pub unsafe fn granule(
        &mut self,
        parent: sift_pg_base::pg::McxtRef<'_>,
        trail: &mut Trail,
        window: FoldWindow,
        rows: Option<core::ops::Range<u32>>,
    ) -> Option<&CSiftColDeltaGranMap> {
        unsafe {
            let FoldWindow { gen_idx, granule_id, tid_remap_only, .. } = window;
            let win_hi = if rows.is_some() {
                granule_id.saturating_add(1)
            } else {
                match self.probe(gen_idx, granule_id, tid_remap_only) {
                    FoldWinProbe::Empty => return None,
                    FoldWinProbe::Hit => return sift_col_delta_gran_map(self.win_map, granule_id).as_ref(),
                    FoldWinProbe::Miss { win_hi } => win_hi,
                }
            };
            self.reset();
            let cx = self.wcx.get_or_insert_with(|| {
                sift_pg_base::pg::entry::run(trail.rel, || {
                    let window = sift_pg_base::pg::PgMemCtx::small(parent, c"sift column delta fold window")?;
                    Ok(ptr::NonNull::from(&*window.into_raw()))
                })
            });
            let _guard = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
            let map = crate::common::tbl_pg_val(ptr::null_mut(), || {
                use crate::host::{sift_col_delta_collector_free, sift_rs_col_delta_collector_new};
                let part_gen = self.inner.part_gen(gen_idx as usize);
                let mut c = ptr::null_mut();
                sift_rs_col_delta_collector_new(&mut c)?;
                let collect_res = self.collect(trail, &window, win_hi, rows.clone().unwrap_or(0..u32::MAX), &mut *c);
                let mut win_map = ptr::null_mut();
                let take_res = match collect_res {
                    Ok(()) => sift_rs_col_delta_part_map_take(c, part_gen, win_hi, &mut win_map),
                    Err(e) => Err(e),
                };
                sift_col_delta_collector_free(c);
                take_res?;
                Ok(win_map)
            });
            if rows.is_none() {
                self.inner.win_set(true, gen_idx, granule_id, win_hi, tid_remap_only);
                self.win_map = map;
            }
            if map.is_null() { None } else { sift_col_delta_gran_map(map, granule_id).as_ref() }
        }
    }
}
