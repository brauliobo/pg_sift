use crate::cd::compact::{CSiftColDeltaHorizon, sift_col_delta_pass_begin, sift_col_delta_pass_class};
use crate::cd::fold_idx::{SiftRsFoldIdx, sift_rs_fold_idx_add};
use crate::cd::fold_orch::Trail;
use crate::cd::trail::sift_rs_trail_read_page;
use crate::common::SIFT_CDC_FOLD;
use crate::common::init_page_recs;
use crate::host::{sift_col_delta_decode_col, sift_col_delta_recs_next};
use sift_table_f2::col_delta::fold_engine::FoldDensityItem;

use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;

use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;

use sift_table_f2::col_delta::fold_engine::{self, FoldSession};
use sift_table_f2::col_delta::watch_exec::cd_record_cut;
unsafe fn walk_folded_trail_recs(
    trail: &mut Trail,
    npages: c_int,
    gens: &[u64],
    live: &[u64],
    hz: &CSiftColDeltaHorizon,

    mut on_page: impl FnMut() -> Result<(), SiftError>,
    mut on_fold: impl FnMut(c_int, u32, &[u8], usize, &[u8], &SiftColDeltaEntryHdr) -> Result<(), SiftError>,
) -> Result<Option<&'static CStr>, SiftError> {
    unsafe {
        let mut pass = sift_col_delta_pass_begin(gens, live, hz, u32::MAX);
        for i in 0..npages {
            on_page()?;
            let pr = sift_rs_trail_read_page(&mut trail.rs, i, &trail.reader)?;
            let (pg, nrec, fs, why) = (pr.page, pr.nrec, pr.first_seq, pr.why);
            if !why.is_null() {
                return Ok(Some(CStr::from_ptr(why)));
            }
            let (page_bytes, mut recs) = init_page_recs(pg, false);
            let (mut rec_ptr, mut h) = (ptr::null(), SiftColDeltaEntryHdr::default());
            let (mut left, mut seq) = (nrec, fs);
            while left > 0 && sift_col_delta_recs_next(&mut recs, &mut rec_ptr, &mut h) {
                left -= 1;
                let (cls, _, _) = sift_col_delta_pass_class(&mut pass, &h, seq);
                if cls == SIFT_CDC_FOLD {
                    let end =
                        (rec_ptr as usize).saturating_sub(page_bytes.as_ptr() as usize) + usize::from(h.rec_bytes);
                    on_fold(
                        i,
                        seq,
                        page_bytes,
                        end,
                        sift_pg_base::guard::opt_slice(rec_ptr, h.rec_bytes as usize),
                        &h,
                    )?;
                }
                seq = seq.wrapping_add(1);
            }
        }
        Ok(None)
    }
}
pub unsafe fn sift_rs_cdfo_fold_gens_collect(
    trail: &mut Trail,
    parts: &[sift_f2_manifest::wire::SiftPartDesc],
    hz: &CSiftColDeltaHorizon,
) -> Result<(Vec<FoldDensityItem>, Option<&'static CStr>), SiftError> {
    unsafe {
        let part_in: Vec<_> = parts
            .iter()
            .map(|p| (p.part_gen, p.nbytes, p.ext_flags & sift_abi::format::SIFT_PART_EXT_REMOTE != 0))
            .collect();
        let (live, mut rank) = fold_engine::init_fold_density(&part_in);
        let npages = trail.npages;

        let why = walk_folded_trail_recs(
            trail,
            npages,
            &live,
            &live,
            hz,
            || Ok(()),
            |_i, _seq, _pg, _base, _rec, h| {
                let is_remap = (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0 && h.ncols == 1;
                fold_engine::record_fold_density(&live, &mut rank, h.part_gen, is_remap, u64::from(h.rec_bytes));
                Ok(())
            },
        )?;
        rank.truncate(parts.len());
        Ok((rank, why))
    }
}
pub unsafe fn sift_rs_fold_open_scan(
    trail: &mut Trail,
    gens: &[u64],
    live: &[u64],
    hz: &CSiftColDeltaHorizon,
    mut idx: Option<&mut SiftRsFoldIdx>,
    leaf_slice: &mut [bool],
    store: &crate::types::CSiftF2Store,
) -> Result<(bool, u64, u32, Option<&'static CStr>), SiftError> {
    unsafe {
        let mut sess = FoldSession::new(gens, leaf_slice.len());
        let npages = trail.npages;
        let why = walk_folded_trail_recs(
            trail,
            npages,
            gens,
            live,
            hz,
            crate::leaf::cd_fold::cd_fo_pace,
            |i, seq, page_bytes, end_off, rec, h| {
                let end = rec.as_ptr_range().end;
                sess.note_fold_cut(cd_record_cut(page_bytes, end_off));
                let gidx = sess.gen_index(h.part_gen) as i32;
                sift_rs_fold_idx_add(idx.as_deref_mut(), gidx, i, seq, h.part_gen, h.granule_id, h.ncols);
                let mut p = rec.as_ptr().add(size_of::<SiftColDeltaEntryHdr>());

                for _ in 0..h.ncols {
                    let mut pt = sift_pg_base::abi::sift_types::CSiftColDeltaPatch::default();
                    p = sift_col_delta_decode_col(p, end, &mut pt);
                    if p.is_null() {
                        break;
                    }
                    crate::leaf::cd_fold::cd_fo_mark_leaves(store, leaf_slice, &pt);
                }
                Ok(())
            },
        )?;
        if why.is_some() {
            return Ok((false, 0, 0, why));
        }
        let last_nrec = trail.rs.pages.last().map_or(0, |m| m.nrecords);
        sess.finalize_open(npages.max(0) as usize, trail.rs.nrecords, trail.rs.head_gen, last_nrec);
        Ok((sess.has_folds, sess.delta_cut, sess.nrecords, why))
    }
}
