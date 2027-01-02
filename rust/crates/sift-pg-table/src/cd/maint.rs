use crate::cd::compact::CSiftColDeltaChain;
use crate::cd::dir_cov_pg::{CSiftColDeltaPageReader, CSiftColDeltaPrune, sift_rs_cddir_read_entries};
use crate::cd::dir_io::sift_rs_cddir_read_dir_chain;
use crate::cd::xlog::CSiftColDeltaAnchor as Anchor;
use crate::common::SIFT_COL_DELTA_RUN_OUT_BYTES;

use crate::host::sift_rs_col_delta_batch_add;
use crate::host::{sift_col_delta_run_feed, sift_col_delta_run_init};
use crate::host::{sift_rs_col_delta_stage_by_part, sift_rs_col_delta_stage_release};
use crate::host_helpers::{host_alloc, host_free};
use crate::types::CSiftColDeltaStage;
use crate::types::{CSiftColDeltaBatch as FmBatch, CSiftColDeltaRun};
use core::ffi::{c_char, c_int, c_void};

use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_table_f2::col_delta::chain;
#[inline]
fn read_hdr(rec: &[u8]) -> SiftColDeltaEntryHdr {
    unsafe { ptr::read_unaligned(rec.as_ptr().cast::<SiftColDeltaEntryHdr>()) }
}
#[inline]
fn stage_items(stage: &CSiftColDeltaStage) -> &[crate::types::CSiftStageColDelta] {
    unsafe { opt_slice(stage.items, stage.n.max(0) as usize) }
}
pub fn sift_rs_cdf_stage_by_part_blocks(
    stage: &CSiftColDeltaStage,
    pressure: bool,
    serializable: bool,
) -> Result<(Vec<c_int>, Vec<u32>), SiftError> {
    let order = sift_rs_col_delta_stage_by_part(stage, pressure)?;
    let mut pages = Vec::new();
    if serializable {
        let items = stage_items(stage);
        pages.extend(order.iter().map(|&idx| {
            let rec = unsafe { opt_slice(items[idx as usize].rec, core::mem::size_of::<SiftColDeltaEntryHdr>()) };
            read_hdr(rec).tid_blk
        }));
        let n = sift_abi::sorted::sort_dedup(&mut pages);
        pages.truncate(n);
    }
    Ok((order, pages))
}
pub fn sift_rs_cdf_run_fast_check(stage: &CSiftColDeltaStage, ord: &[c_int], manifest_gen: u64) -> bool {
    if manifest_gen == 0 {
        return false;
    }
    let items = stage_items(stage);
    for &idx in ord {
        let it = &items[idx as usize];
        if !it.rec.is_null() && it.manifest_gen != manifest_gen {
            return false;
        }
    }
    true
}
pub fn sift_rs_cdf_run_gens_in(stage: &CSiftColDeltaStage, ord: &[c_int], live: &[u64]) -> bool {
    let items = stage_items(stage);
    let rec_gens: Vec<_> = ord
        .iter()
        .filter_map(|&idx| {
            let rec = items[idx as usize].rec;
            (!rec.is_null())
                .then(|| read_hdr(unsafe { opt_slice(rec, core::mem::size_of::<SiftColDeltaEntryHdr>()) }).part_gen)
        })
        .collect();
    chain::partition_gens_cover_all(live, &rec_gens)
}
pub fn sift_rs_cdf_build_batch(
    stage: &CSiftColDeltaStage,
    ord: &[c_int],
    next_fxid: u64,
    batch: &mut FmBatch,
) -> Result<(), SiftError> {
    let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
    let items = stage_items(stage);
    unsafe {
        let mut run: CSiftColDeltaRun = FromZeros::new_zeroed();
        sift_col_delta_run_init(&mut run);
        let records = ord.iter().map(|&idx| items[idx as usize].rec.cast_const()).filter(|p| !p.is_null());
        for rec in records.chain(core::iter::once(ptr::null())) {
            let n = sift_col_delta_run_feed(&mut run, rec, out.as_mut_ptr()) as usize;
            let mut rest = &out[..n];
            while !rest.is_empty() {
                let h = read_hdr(rest);
                sift_rs_col_delta_batch_add(batch, next_fxid, rest.as_ptr())?;
                rest = &rest[usize::from(h.rec_bytes)..];
            }
        }
    }
    Ok(())
}
pub fn sift_rs_cdf_release_run(cd: &mut CSiftColDeltaStage, ord: &[c_int]) -> Result<(), SiftError> {
    for &idx in ord {
        if !stage_items(cd)[idx as usize].rec.is_null() {
            unsafe { sift_rs_col_delta_stage_release(cd, idx)? };
        }
    }
    Ok(())
}
pub fn sift_rs_cdf_split_fallback(cd: &mut CSiftColDeltaStage, ord: &[c_int], rem: u32) -> Result<usize, SiftError> {
    let sp = chain::fallback_split_point(0, ord.len(), rem, |k| !stage_items(cd)[ord[k] as usize].rec.is_null());
    sift_rs_cdf_release_run(cd, &ord[..sp])?;
    Ok(sp)
}
pub fn sift_rs_cddir_chain_read_full(
    anchor: &Anchor,
    reader: &CSiftColDeltaPageReader,
    prune: Option<&CSiftColDeltaPrune>,
    out: &mut CSiftColDeltaChain,
) -> Result<*const c_char, SiftError> {
    unsafe {
        let res = sift_rs_cddir_read_dir_chain(anchor, reader, true)?;
        out.dir_blks = res.dir_blks;
        out.ndir = res.ndir;
        if !res.why.is_null() {
            return Ok(res.why);
        }
        let result = sift_rs_cddir_read_entries(
            opt_slice(res.entries, usize::from(anchor.npages)),
            res.cov_complete.then(|| opt_slice(res.cov, res.ncov as usize)),
            reader,
            prune,
            out,
        );
        if !res.cov.is_null() {
            host_free(res.cov);
        }
        if !res.entries.is_null() {
            host_free(res.entries);
        }
        result
    }
}
fn collect_page_checked(
    col: &mut crate::types::CSiftColDeltaCollector,
    pg: &[u8],
    range: (u32, u32),
    part_gen: u64,
    gran: (u32, u32),
    ops: Option<sift_pg_base::pg::borrow::PgRef<'_, crate::leaf::cd_exec::CSiftColDeltaOps>>,
) -> Result<bool, SiftError> {
    use sift_pg_base::pg::borrow::PgRefOpt as _;
    let ((from, to), (ngranules, granule)) = (range, gran);
    let (mut why, mut ok) = (ptr::null(), false);
    unsafe {
        let p = pg.as_ptr();
        crate::host::sift_rs_col_delta_collect_page(
            col,
            p,
            from,
            to,
            part_gen,
            ngranules,
            granule,
            ops.as_ptr().cast(),
            &mut why,
            &mut ok,
        )
    }?;
    Ok(ok)
}
pub struct McCollectPageCtx<'a0, 'a1, 'a2, 'a3, 'a4, 'keep, 'gens> {
    pub blk: u32,
    pub pg: *const c_char,
    pub from: u32,
    pub spg: u64,
    pub rpg: u64,
    pub rng: u32,
    pub g: u32,
    pub sg: u32,
    pub keep: &'keep mut dyn FnMut(u32) -> bool,
    pub c: *mut crate::types::CSiftColDeltaCollector,
    pub tail: *mut crate::types::CSiftColDeltaCollector,
    pub ops: *const c_void,
    pub tail_ops: *const c_void,
    pub for_gen: &'gens mut dyn FnMut(
        u64,
        u32,
        &mut dyn FnMut(&mut crate::types::CSiftColDeltaCollector) -> Result<(), SiftError>,
    ) -> Result<(), SiftError>,
    pub cut_pg_io: &'a0 mut *mut c_char,
    pub cut_blk_io: &'a1 mut u32,
    pub cut_used_io: &'a2 mut u32,
    pub ok_out: &'a3 mut bool,
    pub err: &'a4 mut SiftErrBuf,
}
impl std::fmt::Debug for McCollectPageCtx<'_, '_, '_, '_, '_, '_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McCollectPageCtx")
            .field("blk", &self.blk)
            .field("from", &self.from)
            .field("spg", &self.spg)
            .finish_non_exhaustive()
    }
}
pub fn sift_rs_mc_collect_page(
    McCollectPageCtx {
        blk,
        pg,
        mut from,
        spg,
        rpg,
        rng,
        g,
        sg,
        keep,
        c,
        tail,
        ops,
        tail_ops,
        for_gen,
        cut_pg_io,
        cut_blk_io,
        cut_used_io,
        ok_out,
        err,
    }: McCollectPageCtx<'_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        use crate::host::{sift_rs_col_delta_collect_page_by_gen, sift_rs_col_delta_page_cut};
        use sift_abi::SIFT_RS_BLCKSZ;
        crate::guard::run_ffi(err, || {
            use sift_pg_base::pg::borrow::PgRef;
            let page_bytes = opt_slice(pg.cast::<u8>(), SIFT_RS_BLCKSZ);
            let used = sift_f2_wire::page::page_used(page_bytes) as u32;
            let (ops_ref, tail_ops_ref) =
                (PgRef::from_raw(ops.cast_mut().cast()), PgRef::from_raw(tail_ops.cast_mut().cast()));
            if (*cut_pg_io).is_null() {
                let mut cut = used;
                sift_rs_col_delta_page_cut(pg.cast::<u8>(), from, spg, &mut |xmin| Ok(keep(xmin)), &mut cut)?;
                if spg == 0 {
                    sift_rs_col_delta_collect_page_by_gen(pg.cast::<u8>(), from, cut, ops, for_gen)?;
                } else if !collect_page_checked(&mut *c, page_bytes, (from, cut), spg, (rng, sg), ops_ref)? {
                    *ok_out = false;
                    return Ok(());
                }
                if cut == used {
                    *ok_out = true;
                    return Ok(());
                }
                let copy = host_alloc(ptr::null_mut(), SIFT_RS_BLCKSZ, 8, false).cast::<c_char>();
                if copy.is_null() {
                    return Err(SiftError::oom("out of memory copying mapcache cut page", String::new()));
                }
                sift_pg_base::guard::copy_opt(pg, copy, SIFT_RS_BLCKSZ);
                (*cut_pg_io, *cut_blk_io, *cut_used_io, from) = (copy, blk, cut, cut);
            }
            *ok_out = collect_page_checked(&mut *tail, page_bytes, (from, used), rpg, (rng, g), tail_ops_ref)?;
            Ok(())
        })
    }
}
