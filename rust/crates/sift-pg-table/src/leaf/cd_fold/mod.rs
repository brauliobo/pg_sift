pub use crate::cd::bridge::CPlaced;
use crate::common::SyncCacheKind;
use crate::host::sift_f2_pace_pages;
use sift_pg_base::host_result;
use sift_pg_col::gran::chunk_api::{sift_part_granule_dir, sift_part_read_tids};
mod api;
#[cfg(feature = "testing")]
use crate::cd::api::sift_col_delta_sorted_gens;
use crate::cd::bridge::sift_rs_replace_segment_release_valid;
use crate::cd::compact::{CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource};
#[cfg(feature = "testing")]
use crate::cd::compact::{CSiftColDeltaEntryHdr, sift_col_delta_pass_begin, sift_col_delta_pass_class};
use crate::cd::delta_events::sift_tbl_cd_foreign_writers_into;

use crate::cd::dir_cov_pg::CSiftColDeltaDirEntry;

use crate::cd::foreign::CSiftColDeltaEntryHdr as ForeignEntryHdr;
use crate::cd::foreign::{sift_rs_foreign_evict_one, sift_rs_foreign_oldest};
use crate::cd::orch::CarryChain;
use crate::cd::point::CSiftColDeltaTarget;
use crate::cd::trail::sift_rs_trail_extents;
use crate::cd::xlog::CSiftColDeltaAnchor;
#[cfg(feature = "testing")]
use crate::common::SIFT_PAGE_HDR_SIZE;
use crate::common::pg_alloc_in;
use crate::common::{INVALID_BLOCK_NUMBER, SEC_TID_HASH, SIFT_CD_ATT_TID_REMAP, SIFT_CDCOL_KIND_MASK, SNAPSHOT_MVCC};
use crate::f2::api_ddl::sift_tbl_blob_release_ref;
use crate::host::{
    pg_mcxt_reset, sift_cache_commit, sift_cache_register, sift_cache_tick, sift_cache_used_in_xact,
    sift_cdi_walk_group, sift_col_delta_patches_of, sift_f2_fold_due, sift_f2d_read_next_fxid,
    sift_f2s3_chk_mcxt_create_try, sift_manifest_commit, sift_manifest_read_col_delta, sift_part_open,
    sift_part_read_section, sift_part_section, sift_r3_l0_pace_pay_try, sift_r3_mcxt_current, sift_tid_hash_probe,
    sift_xid_horizon_init, store_open_impl,
};
#[cfg(feature = "testing")]
use crate::host::{read_parts_vec, sift_col_delta_recs_init, sift_col_delta_recs_next};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::cd_disk::{
    CSiftColDeltaPatch, DiskChainRs, cd_anchor_has_chain, cd_anchor_none, cd_corrupt_raise, fold_value,
    sift_col_delta_horizon_status,
};
use crate::leaf::cd_exec::{CSiftColDeltaOps, CSiftColDeltaWriters, cd_rec_is_of_row, cd_writers_add};
pub use crate::leaf::cd_fold::api::*;
use crate::leaf::sift_f2_pg_point;
use crate::rows::{FoldRows, kind_code};
#[cfg(feature = "testing")]
use crate::types::CSiftColDeltaRecs;
use crate::types::{
    CCacheKind, CGranuleDesc, CSiftColDeltaPatchIter, CSiftF2GranuleBuf, CSiftPartitionEntry, CXidHorizonCache,
    sift_f2_pg_vac_delay_point_try,
};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::ffi::CSiftExtent;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::{HostRel, SiftErrBuf};
#[cfg(feature = "testing")]
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_CDCOL_IS_NULL;
use sift_pg_base::abi::consts_shared::{SEC_TID_INDEX, SIFT_CDCOL_GROUP_REPLACE, SIFT_F2_HOST_INDEX};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::c::sift_host_free;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::externs::sift_pg_raise_status;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_core::sys::root::extent::{ReleaseExtents, SiftExtVec};
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::group_payload::fold_group;
unsafe fn patch_iter_next(it: &mut CSiftColDeltaPatchIter) -> Option<CSiftColDeltaPatch> {
    let n = it.n.max(0) as usize;
    if n == 0 {
        return None;
    }
    if n == 1 {
        if it.at[0] == it.end[0] {
            return None;
        }
        let p = it.at[0];
        it.at[0] = unsafe { p.add(1) };
        return Some(unsafe { *p });
    }
    let mut best: Option<usize> = None;
    for i in 0..n {
        if it.at[i] == it.end[i] {
            continue;
        }
        let cur = unsafe { &*it.at[i] };
        best = match best {
            None => Some(i),
            Some(bi) => {
                let bp = unsafe { &*it.at[bi] };
                if (cur.attnum, cur.row_ordinal) < (bp.attnum, bp.row_ordinal) { Some(i) } else { Some(bi) }
            }
        };
    }
    let bi = best?;
    let winner = it.at[bi];
    let wk = unsafe { ((*winner).attnum, (*winner).row_ordinal) };
    it.at[bi] = unsafe { it.at[bi].add(1) };
    for i in 0..n {
        while it.at[i] != it.end[i] {
            let p = unsafe { &*it.at[i] };
            if (p.attnum, p.row_ordinal) != wk {
                break;
            }
            it.at[i] = unsafe { it.at[i].add(1) };
        }
    }
    Some(unsafe { *winner })
}
sift_pg_base::pg_backend_local! {
    static FOREIGN_REGISTERED: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn foreign_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_foreign_oldest(|tick| sift_cache_used_in_xact(tick))
}
unsafe extern "C" fn foreign_evict_cb(_ctx: *mut c_void) -> bool {
    sift_rs_foreign_evict_one(|tick| sift_cache_used_in_xact(tick))
}
static FOREIGN_CACHE_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"table_f2_col_delta_foreign_log".as_ptr(),
    oldest: Some(foreign_oldest_cb),
    evict_one: Some(foreign_evict_cb),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});
/* ---- Fold/GC leaf hooks (`cd_fold_orch.rs`) ---- */
pub fn cd_phase_visit(id: u32) {
    crate::leaf::cd_visit_id(id);
}
#[derive(Debug)]
pub struct FoldEnv {
    pub store: *mut crate::types::CSiftF2Store,
    pub ncols: c_int,
    pub cx: *mut sift_abi::HostMemCtx,
    pub hz: CSiftColDeltaHorizon,
    pub parts: *mut CSiftPartDesc,
    pub pre_entry: *mut CSiftPartitionEntry,
}
pub fn cd_fo_env_open(rel: &HostRel, parts: &[CSiftPartDesc], hz: CFullTransactionId) -> Result<FoldEnv, SiftError> {
    let store = store_open_impl(rel.as_ptr())?;
    let cx = unsafe { sift_r3_mcxt_current() };
    let hz = cd_horizon(hz)?;
    let copy = pg_alloc_in(cx, size_of_val(parts).max(size_of::<CSiftPartDesc>()), false)?.cast();
    unsafe { sift_pg_base::guard::write_slice(copy, parts) };
    let pre_entry = pg_alloc_in(cx, size_of::<CSiftPartitionEntry>(), true)?.cast();
    Ok(FoldEnv { store, ncols: unsafe { (*store).ncols }, cx, hz, parts: copy, pre_entry })
}
unsafe fn cd_fo_leaf(s: &crate::types::CSiftF2Store, a: i16) -> c_int {
    if a == SIFT_CD_ATT_TID_REMAP {
        return -1;
    }
    let host_kind = unsafe { *s.host.cast::<c_int>() };
    if host_kind == SIFT_F2_HOST_INDEX { c_int::from(a) - 1 } else { unsafe { *s.att_first.add(a as usize) } }
}
unsafe extern "C" fn cd_fo_grp_cb(
    l: u16,
    _k: u32,
    _ie: bool,
    _ei: u32,
    _ec: u32,
    _c: *const sift_pg_base::abi::sift_types::CSiftCell,
    arg: *mut c_void,
) {
    let folded = unsafe { &mut *arg.cast::<&mut [bool]>() };
    if let Some(leaf) = folded.get_mut(usize::from(l)) {
        *leaf = true;
    }
}
pub fn cd_fo_pace() -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_vac_delay_point_try()) }?;
    sift_f2_pace_pages(1);
    unsafe { sift_r3_l0_pace_pay_try() }
}
pub unsafe fn cd_fo_mark_leaves(
    store: &crate::types::CSiftF2Store,
    mut folded: &mut [bool],
    patch: &CSiftColDeltaPatch,
) {
    if patch.flags & SIFT_CDCOL_GROUP_REPLACE != 0 {
        unsafe { sift_cdi_walk_group(patch, cd_fo_grp_cb, ptr::from_mut(&mut folded).cast()) };
    } else if let Some(leaf) = folded.get_mut(unsafe { cd_fo_leaf(store, patch.attnum) } as usize) {
        *leaf = true;
    }
}
#[derive(Debug)]
pub struct CdFoApplyGranReq<'a> {
    pub rel: *mut HostRel,
    pub store: &'a crate::types::CSiftF2Store,
    pub cx: *mut sift_abi::HostMemCtx,
    pub parts: &'a [CSiftPartDesc],
    pub part_id: u64,
    pub pg: u64,
    pub r0: u32,
    pub it: &'a mut CSiftColDeltaPatchIter,
    pub rows: &'a mut dyn FoldRows,
    pub rel_ext: *mut *mut CSiftExtent,
    pub nrel: *mut c_int,
    pub scales: &'a mut Option<(u64, Vec<i16>)>,
}
pub unsafe fn cd_fo_apply_gran(
    CdFoApplyGranReq { rel, store, cx, parts, part_id, pg, r0, it, rows, rel_ext, nrel, scales }: CdFoApplyGranReq<'_>,
) -> Result<(), SiftError> {
    while let Some(mut pt) = unsafe { patch_iter_next(it) } {
        let lf = unsafe { cd_fo_leaf(store, pt.attnum) };
        if u32::from(pt.row_ordinal) < r0 || u32::from(pt.row_ordinal) - r0 >= rows.count() as u32 {
            continue;
        }
        pt.row_ordinal -= r0 as u16;
        if pt.attnum == SIFT_CD_ATT_TID_REMAP {
            rows.set_tid(pt.row_ordinal.into(), pt.val_bits);
        } else if (pt.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
            let payload = unsafe { opt_slice(pt.val_bits as *const u8, pt.vlen.into()) };
            fold_group(rows.grouped()?, pt.row_ordinal.into(), payload, |_| true)?;
        } else if lf >= 0 {
            if c_int::from((pt.flags & SIFT_CDCOL_KIND_MASK) >> 1) != kind_code(rows.kind(lf as usize)) {
                let values = match scales {
                    Some((generation, values)) if *generation == pg => values,
                    _ => {
                        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
                        let header_blk = parts.iter().find(|p| p.part_gen == pg).map_or(0, |p| p.header_blk);
                        let part = unsafe { sift_part_open(rel, header_blk, pg, part_id as u32) };
                        let build = unsafe { (*store.host).build_col_remap }
                            .ok_or_else(|| SiftError::invariant("column remapping unavailable during numeric fold"))?;
                        let remap = unsafe { build(store, rel, part, cx).as_ref() }
                            .ok_or_else(|| SiftError::invariant("missing column remap during numeric fold"))?;
                        let values = unsafe { opt_slice(remap.num64_scale, remap.ncols as usize) };
                        &mut scales.insert((pg, values.to_vec())).1
                    }
                };
                let sc = values
                    .get(lf as usize)
                    .and_then(|&s| u8::try_from(s).ok())
                    .ok_or_else(|| SiftError::invariant("missing numeric scale for widened column"))?;
                sift_col_delta_patch_widen(&mut pt, sc)?;
            }
            if let Some(old) = unsafe { fold_value(rows, lf as usize, &pt) }? {
                let mut wide = SiftExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
                unsafe {
                    sift_tbl_blob_release_ref(rel, old.as_ptr().cast(), old.len() as u32, (&raw mut wide).cast());
                    let appended =
                        ReleaseExtents::from_raw(rel_ext.cast(), nrel).map(|mut dst| dst.drain(wide.release_list()));
                    if !wide.ext.is_null() {
                        sift_host_free(wide.ext);
                    }
                    appended.transpose()?;
                }
            }
        }
    }
    Ok(())
}
struct PlaceMatch<'a> {
    out: &'a mut [CPlaced],
    n: usize,
    tid: u64,
    gen_id: u64,
    twice: bool,
}
unsafe extern "C" fn place_match_cb(arg: *mut c_void, granule: u32, row: u16) {
    let m = unsafe { &mut *arg.cast::<PlaceMatch<'_>>() };
    if let Some(slot) = m.out.get_mut(m.n) {
        *slot = CPlaced { tid: m.tid, part_gen: m.gen_id, granule_id: granule, row };
        m.n += 1;
    } else {
        m.twice = true;
    }
}
pub unsafe fn sift_col_delta_fold_place_hashed(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part: &sift_pg_col::host::types::CSiftPart,
    dir: &[CGranuleDesc],
    want: &[u64],
    pl: &mut [CPlaced],
    npl: &mut usize,
) -> Result<bool, SiftError> {
    let mut probe = [0u64; 8];
    let mut m = PlaceMatch { out: pl, n: *npl, tid: 0, gen_id: d.part_gen, twice: false };
    for &w in want {
        if m.twice {
            break;
        }
        if w < d.tid_min || w > d.tid_max {
            continue;
        }
        sift_pg_base::pg::check_interrupts()?;
        m.tid = w;
        unsafe {
            sift_tid_hash_probe(
                rel,
                part,
                dir.as_ptr(),
                d.nrows,
                m.tid,
                probe.as_mut_ptr().cast(),
                place_match_cb,
                ptr::from_mut(&mut m).cast(),
            );
        }
    }
    *npl = m.n;
    Ok(m.twice)
}
pub unsafe fn cd_fo_place_leaf(
    rel: &HostRel,
    pid: u64,
    out_parts: &[CSiftPartDesc],
    want: &[u64],
    pl_buf: &mut [CPlaced],
) -> Result<(usize, bool), SiftError> {
    let cap = want.len().min(pl_buf.len());
    let pl = &mut pl_buf[..cap];
    if want.is_empty() {
        return Ok((0, false));
    }
    let (mut pcx, mut gcx) = (ptr::null_mut(), ptr::null_mut());
    unsafe { host_result!(sift_f2s3_chk_mcxt_create_try(c"sift column delta fold part".as_ptr(), &mut pcx)) }?;
    let _pcx_own = unsafe { sift_pg_base::pg::PgMemCtx::from_owned(pcx) };
    unsafe { host_result!(sift_f2s3_chk_mcxt_create_try(c"sift column delta fold granule".as_ptr(), &mut gcx)) }?;
    let _gcx_own = unsafe { sift_pg_base::pg::PgMemCtx::from_owned(gcx) };
    let (mut npl, mut twice) = (0usize, false);
    for d in out_parts {
        if twice {
            break;
        }
        let _pcx_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(pcx) };
        let (pt, dir, ngrans, has_hash) = unsafe {
            let pt =
                sift_part_open(rel.as_ptr(), d.header_blk, d.part_gen, pid as u32).cast::<crate::types::CSiftPart>();
            let dir = sift_part_granule_dir(rel.as_ptr(), pt).cast::<CGranuleDesc>();
            let ngrans = (*pt).hdr().ngranules;
            let has_hash = !sift_part_section(pt, SEC_TID_HASH).is_null();
            (pt, dir, ngrans, has_hash)
        };
        if has_hash && want.len() <= (ngrans as usize * 4).max(16) {
            let (pt, dir) = unsafe { (&*pt, opt_slice(dir, ngrans as usize)) };
            twice = unsafe { sift_col_delta_fold_place_hashed(rel, d, pt, dir, want, pl, &mut npl) }?;
        } else {
            let mut len = 0u64;
            let (tix_slice, dir_slice) = unsafe {
                let tix =
                    sift_part_read_section(rel.as_ptr(), pt, SEC_TID_INDEX, &mut len).cast::<CSiftTidIndexEntry>();
                (opt_slice(tix, ngrans as usize), opt_slice(dir, ngrans as usize))
            };
            for (g_idx, (te, gd)) in tix_slice.iter().zip(dir_slice.iter()).enumerate() {
                if twice {
                    break;
                }
                let at = want.partition_point(|&x| x < te.tid_min);
                sift_pg_base::pg::check_interrupts()?;
                if at >= want.len() || want[at] > te.tid_max {
                    continue;
                }
                {
                    let _gcx_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(gcx) };
                    let tids = unsafe {
                        let ptr = sift_part_read_tids(rel.as_ptr(), pt.cast(), dir.cast(), g_idx as u32);
                        opt_slice(ptr, usize::from(gd.nrows))
                    };
                    for (r, &t) in tids.iter().enumerate() {
                        if twice {
                            break;
                        }
                        let pos = want.partition_point(|&x| x < t);
                        if pos < want.len() && want[pos] == t {
                            if let Some(slot) = pl.get_mut(npl) {
                                *slot =
                                    CPlaced { tid: t, part_gen: d.part_gen, granule_id: g_idx as u32, row: r as u16 };
                                npl += 1;
                            } else {
                                twice = true;
                            }
                        }
                    }
                }
                unsafe { pg_mcxt_reset(gcx) };
            }
        }
        drop(_pcx_mcxt);
        unsafe { pg_mcxt_reset(pcx) };
    }
    Ok((npl, twice))
}
pub unsafe fn cd_fo_finish_disk(d: &mut DiskChainRs, ho: u32) {
    unsafe { crate::host::sift_xlog_catch_release(&mut d.new_pages.x, ho, 0) };
}
pub fn cd_fo_prepare_check(has_out: bool, npages: u16) {
    if has_out && npages > 0 && crate::leaf::cd_test_flag(c"compact_fold_prepared") {
        let mut eb = SiftErrBuf::default();
        let st = unsafe {
            crate::leaf::sift_f2_pg_cd_op_try(
                2,
                &mut CSiftF2PgIo { a: 6, b: 5, cp0: c"compact_fold_prepared".as_ptr().cast(), ..Default::default() },
                &mut eb,
            )
        };
        unsafe { sift_pg_raise_status(ptr::null_mut(), st, &eb) };
    }
}
#[derive(Debug)]
pub struct CdFoCommitEditReq {
    pub edit_p: *mut crate::types::CSiftManifestEdit,
    pub na: *const CSiftColDeltaAnchor,
    pub rel: *mut *mut CSiftExtent,
    pub nrel: *mut c_int,
    pub fr: *const CSiftExtent,
    pub nf: c_int,
    pub db: *mut u32,
    pub ndir: c_int,
    pub stripped: *mut CFullTransactionId,
    pub f_str: u64,
}
pub unsafe fn cd_fo_commit_edit(
    CdFoCommitEditReq { edit_p, na, rel, nrel, fr, nf, db, ndir, stripped, f_str }: CdFoCommitEditReq,
) -> Result<(), SiftError> {
    let edit = unsafe { &mut *edit_p };
    edit.set_col_delta = true;
    edit.new_col_delta = unsafe { core::ptr::read(na.cast()) };
    crate::leaf::cd_note_phase(1);
    unsafe {
        if let Some(mut dst) = ReleaseExtents::from_raw(rel.cast(), nrel) {
            dst.append_parts(fr.cast(), nf)?
        }
    };
    edit.struct_release = db;
    edit.nstruct_release = ndir;
    unsafe {
        if f_str > (*stripped).value {
            (*stripped).value = f_str;
        }
    }
    Ok(())
}
pub fn cd_fo_hz_reinit(hc: &mut CXidHorizonCache) {
    let hz = hc.horizon;
    unsafe { sift_xid_horizon_init(hc, hz) };
}
pub fn cd_read_next_fxid() -> CFullTransactionId {
    CFullTransactionId { value: sift_f2d_read_next_fxid() }
}
pub fn cd_holdoff() -> u32 {
    crate::leaf::cd_env_io().map_or(0, |env| env.c)
}
