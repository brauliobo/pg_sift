use crate::common::{host_call, host_err, init_page_recs};
use crate::host::sift_col_delta_recs_next;
use crate::host::{sift_col_delta_collector_set_cut, sift_col_delta_patches_all};
use crate::host::{sift_col_delta_gran_map, sift_rs_col_delta_part_map_take};
use crate::host::{sift_granule_state_digest_col_patch, sift_granule_state_digest_finish};
use crate::host_helpers::host_free;
use crate::types::SIFT_CDCOL_KIND_SHIFT;
use crate::types::{CSiftColDeltaCollector, CSiftColDeltaGranMap, CSiftColDeltaPatchIter};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_part::granule_state::GranuleColDigest;
use sift_pg_base::abi::consts::{SIFT_CDCOL_IS_NULL, SIFT_CDENT_FLAG_LEAF_ADDR};
use sift_pg_base::abi::consts_shared::{SIFT_CD_ATT_TID_REMAP, SIFT_CDCOL_KIND_MASK};
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch as FmPatch;
pub use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::c::sift_host_hash_bytes_ext;
use sift_pg_base::guard::opt_slice_mut;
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
    pub wcx: *mut sift_abi::HostMemCtx,
    pub win_map: *mut c_void,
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
            sift_host_hash_bytes_ext(patch.val_bits as usize as *const u8, patch.vlen as usize, 0)
                as i64
        } else {
            patch.val_bits as i64
        }
    }
}
pub unsafe fn sift_rs_fold_idx_new(
    gens: &[u64],
    ngens: c_int,
    npages: c_int,
    wcx: *mut sift_abi::HostMemCtx,
) -> *mut SiftRsFoldIdx {
    let _ng = ngens.max(0) as usize;
    let np = npages.max(0) as usize;
    let gen_slice = gens;
    Box::into_raw(Box::new(SiftRsFoldIdx {
        inner: FoldIdxState::new(gen_slice, np),
        wcx,
        win_map: core::ptr::null_mut(),
    }))
}
pub unsafe extern "C" fn sift_rs_fold_idx_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<SiftRsFoldIdx>()) };
    }
}
pub unsafe fn sift_rs_fold_idx_add(
    x: *mut SiftRsFoldIdx,
    gen_idx: c_int,
    page: c_int,
    seq: u32,
    part_gen: u64,
    granule_id: u32,
    ncols: u8,
) {
    if let Some(idx) = unsafe { x.as_mut() } {
        idx.inner.add(
            gen_idx as usize,
            page as usize,
            seq,
            part_gen,
            granule_id,
            ncols,
        );
    }
}
pub unsafe fn sift_col_delta_fold_idx_has_part(x: *const SiftRsFoldIdx, gen_idx: c_int) -> bool {
    unsafe { x.as_ref() }.is_some_and(|idx| idx.inner.has_part(gen_idx as usize))
}
pub unsafe fn sift_rs_fold_idx_gran_patches(
    x: *const SiftRsFoldIdx,
    gen_idx: c_int,
    granule_id: u32,
) -> u32 {
    unsafe { x.as_ref() }.map_or(0, |idx| {
        idx.inner.granule_patches(gen_idx as usize, granule_id)
    })
}
pub unsafe fn sift_rs_fold_idx_info(
    x: *const SiftRsFoldIdx,
    gen_idx: c_int,
    ngranules_out: *mut u32,
    npages_out: *mut c_int,
    part_gen_out: *mut u64,
    wcx_out: *mut *mut c_void,
) {
    unsafe {
        let Some(idx) = x.as_ref() else {
            return;
        };
        let g = gen_idx as usize;
        if !ngranules_out.is_null() {
            *ngranules_out = idx.inner.ngranules(g);
        }
        if !npages_out.is_null() {
            *npages_out = idx.inner.npages() as i32;
        }
        if !part_gen_out.is_null() {
            *part_gen_out = idx.inner.part_gen(g);
        }
        if !wcx_out.is_null() {
            *wcx_out = idx.wcx.cast();
        }
    }
}
pub unsafe fn sift_rs_fold_idx_win_probe(
    x: *mut SiftRsFoldIdx,
    gen_idx: c_int,
    granule_id: u32,
    tid_remap_only: bool,
    win_hi_out: &mut u32,
    win_map_out: &mut *mut c_void,
) -> c_int {
    unsafe {
        let Some(idx) = x.as_mut() else {
            return 2;
        };
        match idx
            .inner
            .win_probe(gen_idx, granule_id, tid_remap_only, idx.win_map.is_null())
        {
            FoldWinProbe::Empty => {
                if !idx.win_map.is_null()
                    && idx.inner.has_win
                    && idx.inner.win_gen == gen_idx
                    && granule_id >= idx.inner.win_lo
                    && granule_id < idx.inner.win_hi
                {
                    idx.win_map = core::ptr::null_mut();
                }
                2
            }
            FoldWinProbe::Hit => {
                *win_map_out = idx.win_map;
                1
            }
            FoldWinProbe::Miss { win_hi } => {
                *win_hi_out = win_hi;
                0
            }
        }
    }
}
pub unsafe fn sift_rs_fold_idx_win_set(
    x: *mut SiftRsFoldIdx,
    has_win: bool,
    gen_idx: c_int,
    lo: u32,
    hi: u32,
    tid_only: bool,
    win_map: *mut c_void,
) {
    if let Some(idx) = unsafe { x.as_mut() } {
        idx.inner.win_set(has_win, gen_idx, lo, hi, tid_only);
        idx.win_map = win_map;
    }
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
pub type FoldPageReadTryFn = unsafe fn(
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    page_idx: c_int,
    first_seq_out: *mut u32,
    nrec_out: *mut u32,
    pg_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
pub type FoldCollectRecTryFn = unsafe fn(
    collector: *mut CSiftColDeltaCollector,
    rec: *const u8,
    hdr: *const SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[derive(Debug)]
pub struct SiftRsFoldIdxGranCollectArgs<'a0> {
    pub x: *const SiftRsFoldIdx,
    pub gen_idx: c_int,
    pub granule_id: u32,
    pub win_hi: u32,
    pub row_lo: u32,
    pub row_hi: u32,
    pub npages: c_int,
    pub nrecords: u32,
    pub tid_remap_only: bool,
    pub collector: *mut CSiftColDeltaCollector,
    pub page_read_try: FoldPageReadTryFn,
    pub page_fn: *mut c_void,
    pub page_ctx: *mut c_void,
    pub collect_rec_try: FoldCollectRecTryFn,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_fold_idx_gran_collect(
    SiftRsFoldIdxGranCollectArgs {
        x,
        gen_idx,
        granule_id,
        win_hi,
        row_lo,
        row_hi,
        npages,
        nrecords,
        tid_remap_only,
        collector,
        page_read_try,
        page_fn,
        page_ctx,
        collect_rec_try,
        err,
    }: SiftRsFoldIdxGranCollectArgs<'_>,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let Some(idx) = x.as_ref() else {
                    return Ok(());
                };
                let g = gen_idx as usize;
                let limit = (npages.max(0) as usize).min(idx.inner.npages());
                let part_gen = idx.inner.part_gen(g);
                for i in 0..limit {
                    if !idx.inner.page_hits(g, i, granule_id, win_hi) {
                        continue;
                    }
                    let (mut first_seq, mut nrec, mut pg): (u32, u32, *const c_char) =
                        (0, 0, ptr::null());
                    host_call(|eb| {
                        page_read_try(
                            page_fn,
                            page_ctx,
                            i as i32,
                            &mut first_seq,
                            &mut nrec,
                            &mut pg,
                            eb,
                        )
                    })?;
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
                            && u32::from(h.row_ordinal) >= row_lo
                            && u32::from(h.row_ordinal) < row_hi
                            && (!tid_remap_only || (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0)
                        {
                            let end_off = (recs.p as usize).saturating_sub(first_ptr as usize);
                            let cut = cd_record_cut(page_bytes, end_off);
                            host_call(|eb| {
                                sift_col_delta_collector_set_cut(collector, cut);
                                collect_rec_try(collector, rec_ptr, &h, eb)
                            })?;
                        }
                    }
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_fold_idx_gran_digest(
    granule_id: u32,
    gm: *const CSiftColDeltaGranMap,
) -> u64 {
    if gm.is_null() {
        return 0;
    }
    let mut it = CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); 4],
        end: [ptr::null(); 4],
    };
    unsafe { sift_col_delta_patches_all(&mut it, gm) };
    let mut digest = 0u64;
    while let Some(p) = next_patch_from_iter(&mut it) {
        if p.attnum != SIFT_CD_ATT_TID_REMAP {
            digest = digest.wrapping_add(cd_cell_digest(
                granule_id,
                p.row_ordinal,
                p.attnum,
                p.flags,
                fm_patch_bits(p),
            ));
        }
    }
    digest
}
pub unsafe fn sift_rs_fold_idx_gran_state_from_gm(
    gm: *const CSiftColDeltaGranMap,
    delta_cut: *mut u64,
    hash_lo: *mut u64,
    hash_hi: *mut u64,
    cols_out: *mut *mut GranuleColDigest,
    ncols_out: *mut u32,
) -> bool {
    unsafe {
        *delta_cut = 0;
        *hash_lo = 0;
        *hash_hi = 0;
        sift_pg_base::guard::write_opt(cols_out, ptr::null_mut());
        sift_pg_base::guard::write_opt(ncols_out, 0);
        let Some(gm_ref) = gm.as_ref() else {
            return false;
        };
        let mut it = CSiftColDeltaPatchIter {
            n: 0,
            at: [ptr::null(); 4],
            end: [ptr::null(); 4],
        };
        sift_col_delta_patches_all(&mut it, gm);
        let (mut cols, mut ncols, mut cap, mut any) = (ptr::null_mut(), 0u32, 0u32, false);
        while let Some(p) = next_patch_from_iter(&mut it) {
            if p.attnum == SIFT_CD_ATT_TID_REMAP {
                continue;
            }
            any = true;
            sift_granule_state_digest_col_patch(
                &mut cols,
                &mut ncols,
                &mut cap,
                p as *const FmPatch,
            );
        }
        if !any {
            if !cols.is_null() {
                host_free(cols);
            }
            return false;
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
        *delta_cut = gm_ref.delta_cut;
        *hash_lo = h0;
        *hash_hi = h1;
        if !cols_out.is_null() && !ncols_out.is_null() {
            *cols_out = cols;
            *ncols_out = ncols;
        } else if !cols.is_null() {
            host_free(cols);
        }
        true
    }
}
pub unsafe fn sift_rs_fold_apply_row_tids(gm: *const CSiftColDeltaGranMap, tids: *mut u64, n: u32) {
    if gm.is_null() || tids.is_null() || n == 0 {
        return;
    }
    let mut it = CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); 4],
        end: [ptr::null(); 4],
    };
    unsafe {
        sift_col_delta_patches_all(&mut it, gm);
        let dst = opt_slice_mut(tids, n as usize);
        while let Some(p) = next_patch_from_iter(&mut it) {
            if p.attnum == SIFT_CD_ATT_TID_REMAP && usize::from(p.row_ordinal) < dst.len() {
                dst[usize::from(p.row_ordinal)] = p.val_bits;
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftRsFoldIdxGranBuildArgs<'a0> {
    pub x: *mut SiftRsFoldIdx,
    pub gen_idx: c_int,
    pub granule_id: u32,
    pub win_hi: u32,
    pub row_lo: u32,
    pub row_hi: u32,
    pub cache_win: bool,
    pub npages: c_int,
    pub nrecords: u32,
    pub tid_remap_only: bool,
    pub page_read_try: FoldPageReadTryFn,
    pub page_fn: *mut c_void,
    pub page_ctx: *mut c_void,
    pub collect_rec_try: FoldCollectRecTryFn,
    pub gm_out: *mut *const CSiftColDeltaGranMap,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_fold_idx_gran_build(
    SiftRsFoldIdxGranBuildArgs {
        x,
        gen_idx,
        granule_id,
        win_hi,
        row_lo,
        row_hi,
        cache_win,
        npages,
        nrecords,
        tid_remap_only,
        page_read_try,
        page_fn,
        page_ctx,
        collect_rec_try,
        gm_out,
        err,
    }: SiftRsFoldIdxGranBuildArgs<'_>,
) -> SiftStatus {
    unsafe {
        use crate::host::{sift_col_delta_collector_free, sift_rs_col_delta_collector_new};
        {
            let _f = || {
                {
                    *gm_out = ptr::null();
                    let Some(idx) = x.as_mut() else {
                        return Ok(());
                    };
                    let part_gen = idx.inner.part_gen(gen_idx as usize);
                    let mut c = ptr::null_mut();
                    let mut eb = SiftErrBuf::default();
                    host_call(|eb| {
                        sift_pg_base::guard::run_ffi(eb, || sift_rs_col_delta_collector_new(&mut c))
                    })?;
                    let st2 = sift_rs_fold_idx_gran_collect(SiftRsFoldIdxGranCollectArgs {
                        x,
                        gen_idx,
                        granule_id,
                        win_hi,
                        row_lo,
                        row_hi,
                        npages,
                        nrecords,
                        tid_remap_only,
                        collector: c,
                        page_read_try,
                        page_fn,
                        page_ctx,
                        collect_rec_try,
                        err: &mut eb,
                    });
                    if st2 != SiftStatus::Ok {
                        sift_col_delta_collector_free(c);
                        return Err(host_err(st2, &eb));
                    }
                    let mut win_map = ptr::null_mut();
                    let st3 = sift_pg_base::guard::run_ffi(&mut eb, || {
                        sift_rs_col_delta_part_map_take(c, part_gen, win_hi, &mut win_map)
                    });
                    sift_col_delta_collector_free(c);
                    if st3 != SiftStatus::Ok {
                        return Err(host_err(st3, &eb));
                    }
                    if cache_win {
                        idx.inner
                            .win_set(true, gen_idx, granule_id, win_hi, tid_remap_only);
                        idx.win_map = win_map.cast();
                    }
                    if !win_map.is_null() {
                        *gm_out = sift_col_delta_gran_map(win_map, granule_id);
                    }
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
