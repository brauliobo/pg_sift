pub use crate::cd::bridge::CPlaced;
use crate::common::SyncCacheKind;
use crate::host::sift_f2_pace_pages;
use sift_pg_base::host_result;
use sift_pg_col::gran::chunk_api::{sift_part_granule_dir, sift_part_read_tids};
mod api;
#[cfg(feature = "testing")]
use crate::cd::api::sift_col_delta_sorted_gens;
use crate::cd::api::{
    SiftCddirCovPageAppendArgs, sift_cddir_cov_page_append, sift_cddir_cov_page_init,
};
use crate::cd::bridge::sift_rs_replace_segment_release_valid;
use crate::cd::compact::{CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource};
#[cfg(feature = "testing")]
use crate::cd::compact::{
    CSiftColDeltaEntryHdr, sift_col_delta_pass_begin, sift_col_delta_pass_class,
    sift_col_delta_pass_end,
};
use crate::cd::delta_events::sift_tbl_cd_foreign_writers_into;
use crate::cd::dir_cov::{sift_cddir_cov_page_room, sift_cddir_page_is_v2};
use crate::cd::dir_cov_pg::{CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader};
use crate::cd::fold_engine::CPartDensityIn;
use crate::cd::foreign::{
    CSiftColDeltaEntryHdr as ForeignEntryHdr, sift_rs_foreign_evict_one, sift_rs_foreign_oldest,
};
use crate::cd::orch::{
    sift_col_delta_chain_out_begin, sift_col_delta_chain_out_disk, sift_col_delta_chain_out_feed,
    sift_col_delta_chain_out_free, sift_col_delta_chain_out_seal, sift_col_delta_disk_abort,
    sift_col_delta_disk_finish,
};
use crate::cd::point::CSiftColDeltaTarget;
use crate::cd::trail::{
    SiftRsTrailInfoArgs, sift_rs_trail_copy_dir_blks, sift_rs_trail_dir_blk_at,
    sift_rs_trail_extents, sift_rs_trail_info,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::col_delta_fold_group::sift_col_delta_fold_apply_group;
use crate::common::{INVALID_BLOCK_NUMBER, SNAPSHOT_MVCC};
use crate::common::{
    SEC_TID_HASH, SIFT_CD_ATT_TID_REMAP, SIFT_CDCOL_KIND_MASK, SIFT_PAGE_HDR_SIZE,
    SIFT_PART_CHANGE, SIFT_PART_COMPACT, SIFT_PT_COL_DELTA_DIR,
};
use crate::f2::api_ddl::sift_tbl_blob_release_ref;
#[cfg(feature = "testing")]
use crate::host::read_parts_vec;
use crate::host::{pg_mcxt_delete, pg_mcxt_reset};
use crate::host::{
    sift_cache_commit, sift_col_delta_patches_of, sift_f2d_read_next_fxid,
    sift_f2s3_chk_mcxt_create_try, sift_manifest_commit, sift_manifest_read_col_delta,
    sift_part_lock_release, sift_part_open, sift_part_read_section, sift_part_section,
    sift_rowbuf_set_tid, sift_tid_hash_probe, sift_xid_horizon_init, store_open_impl,
};
use crate::host::{sift_cache_register, sift_cache_tick, sift_cache_used_in_xact};
use crate::host::{sift_cdi_walk_group, sift_col_delta_collect_record};
#[cfg(feature = "testing")]
use crate::host::{sift_col_delta_recs_init, sift_col_delta_recs_next};
use crate::host::{sift_f2_fold_due, sift_manifest_read_parts, sift_part_lock_acquire};
use crate::host::{sift_f2_pg_check_interrupts_try, sift_r3_l0_pace_pay_try};
use crate::host::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::leaf::cd_disk::{
    CSiftColDeltaPatch, DiskChainRs, cd_anchor_has_chain, cd_anchor_none, cd_corrupt_raise,
    sift_col_delta_fold_apply, sift_col_delta_horizon_status,
};
use crate::leaf::cd_exec::{
    CSiftColDeltaOps, CSiftColDeltaWriters, cd_rec_is_of_row, cd_writers_add,
};
pub use crate::leaf::cd_fold::api::*;
use crate::leaf::{
    CSiftF2PgIo, cd_op, sift_f2_pg_point, sift_f2_pg_rel_info, sift_f2_pg_snap_info,
};
#[cfg(feature = "testing")]
use crate::types::CSiftColDeltaRecs;
use crate::types::{CCacheKind, CGranuleDesc, CRowBuf};
use crate::types::{CSiftColDeltaCollector, CSiftColDeltaPatchIter};
use crate::types::{CSiftF2GranuleBuf, CXidHorizonCache, sift_f2_pg_vac_delay_point_try};
use crate::types::{CSiftPartTailView, CSiftPartitionEntry};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
#[cfg(feature = "testing")]
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_pg_base::abi::consts::{EXCLUSIVE_LOCK, SHARE_LOCK, SIFT_CDCOL_IS_NULL};
use sift_pg_base::abi::consts_shared::SEC_TID_INDEX;
use sift_pg_base::abi::consts_shared::SIFT_CDCOL_GROUP_REPLACE;
use sift_pg_base::abi::consts_shared::SIFT_F2_HOST_INDEX;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::pg::externs::sift_pg_raise_status;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_core::sys::root::extent::{SiftExtVec, sift_ext_append, sift_ext_vec_drain};
use sift_shm::RelFileLocator;
#[derive(Debug)]
pub struct CPlacement {
    pub v: *mut CPlaced,
    pub n: c_int,
}
use sift_abi::ffi::CSiftTidIndexEntry;
unsafe fn patch_iter_next(it: &mut CSiftColDeltaPatchIter) -> *const CSiftColDeltaPatch {
    let n = it.n.max(0) as usize;
    if n == 0 {
        return ptr::null();
    }
    if n == 1 {
        if it.at[0] == it.end[0] {
            return ptr::null();
        }
        let p = it.at[0];
        it.at[0] = unsafe { p.add(1) };
        return p;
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
                if (cur.attnum, cur.row_ordinal) < (bp.attnum, bp.row_ordinal) {
                    Some(i)
                } else {
                    Some(bi)
                }
            }
        };
    }
    let Some(bi) = best else {
        return ptr::null();
    };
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
    winner
}
sift_pg_base::pg_backend_local! {
    static FOREIGN_REGISTERED: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn foreign_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_foreign_oldest(sift_cache_used_in_xact)
}
unsafe extern "C" fn foreign_evict_cb(_ctx: *mut c_void) -> bool {
    sift_rs_foreign_evict_one(sift_cache_used_in_xact)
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
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: id,
            ..Default::default()
        },
    );
}
pub unsafe fn cd_trail_read_blk_try(
    r: &CSiftColDeltaPageReader,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let rd = r;
    unsafe { crate::leaf::cd_cb_read_try(rd.read as *mut c_void, rd.ctx, blk, dst, why_out, err) }
}
pub unsafe fn cd_entry_part_id(e: *const c_void) -> u64 {
    unsafe { (*e.cast::<CSiftPartitionEntry>()).part_id }
}
#[derive(Debug)]
pub struct CdFoEnvOpenArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub rel: *mut HostRel,
    pub parts: *const c_void,
    pub np: c_int,
    pub hz_u64: u64,
    pub out_store: &'a0 mut *mut c_void,
    pub out_ncols: &'a1 mut c_int,
    pub out_cx: &'a2 mut *mut sift_abi::HostMemCtx,
    pub out_hc: &'a3 mut *mut c_void,
    pub out_hz: *mut CSiftColDeltaHorizon,
    pub out_parts: &'a4 mut *mut c_void,
    pub out_pe: &'a5 mut *mut c_void,
}
pub unsafe fn cd_fo_env_open(
    CdFoEnvOpenArgs {
        rel,
        parts,
        np,
        hz_u64,
        out_store,
        out_ncols,
        out_cx,
        out_hc,
        out_hz,
        out_parts,
        out_pe,
    }: CdFoEnvOpenArgs<'_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            let st = store_open_impl(rel)?;
            let mut eb = SiftErrBuf::default();
            let hc = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                size_of::<CXidHorizonCache>(),
                8,
                true,
                &mut eb,
            );
            sift_xid_horizon_init(hc.cast(), CFullTransactionId { value: hz_u64 });
            let n_copy = np.max(1) as usize;
            let pc = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                n_copy * size_of::<CSiftPartDesc>(),
                8,
                false,
                &mut eb,
            );
            if np > 0 {
                ptr::copy_nonoverlapping(
                    parts.cast::<u8>(),
                    pc.cast::<u8>(),
                    (np as usize) * size_of::<CSiftPartDesc>(),
                );
            }
            let pe = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                size_of::<CSiftPartitionEntry>(),
                8,
                true,
                &mut eb,
            );
            *out_store = st.cast();
            *out_ncols = (*st).ncols;
            *out_cx = sift_r3_mcxt_current();
            *out_hc = hc;
            *out_hz = CSiftColDeltaHorizon {
                ctx: hc,
                status: core::ptr::read(
                    ptr::from_ref(&(sift_col_delta_horizon_status as *const c_void)).cast(),
                ),
            };
            *out_parts = pc;
            *out_pe = pe;
            Ok(())
        });
    }
}
fn cd_fo_leaf(store_p: *const crate::types::CSiftF2Store, a: i16) -> c_int {
    if a == SIFT_CD_ATT_TID_REMAP {
        return -1;
    }
    let s = unsafe { &*store_p };
    let host_kind = unsafe { *s.host.cast::<c_int>() };
    if host_kind == SIFT_F2_HOST_INDEX {
        c_int::from(a) - 1
    } else {
        unsafe { *s.att_first.add(a as usize) }
    }
}
struct FoGrpCtx {
    folded_leaf: *mut bool,
    ncols: c_int,
}
unsafe extern "C" fn cd_fo_grp_cb(
    l: u16,
    _k: c_int,
    _ie: bool,
    _ei: u32,
    _ec: u32,
    _c: *const c_void,
    a: *mut c_void,
) {
    let g = unsafe { &*a.cast::<FoGrpCtx>() };
    if c_int::from(l) < g.ncols {
        unsafe { *g.folded_leaf.add(usize::from(l)) = true };
    }
}
pub unsafe fn cd_fo_open_hook_try(
    store: *const crate::types::CSiftF2Store,
    fl: *mut bool,
    ncols: c_int,
    is_pace: bool,
    pt: *const c_void,
    attnum: i16,
    leaf_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    if is_pace {
        unsafe { host_result!(sift_f2_pg_vac_delay_point_try()) }?;
        sift_f2_pace_pages(1);
        unsafe { sift_r3_l0_pace_pay_try() }?;
    } else if !pt.is_null() {
        let mut g = FoGrpCtx {
            folded_leaf: fl,
            ncols,
        };
        unsafe {
            sift_cdi_walk_group(
                pt.cast(),
                core::ptr::read(ptr::from_ref(&(cd_fo_grp_cb as *const c_void)).cast()),
                ptr::from_mut(&mut g).cast(),
            )
        };
    } else {
        unsafe { *leaf_out = cd_fo_leaf(store, attnum) };
    }
    Ok(())
}
#[derive(Debug)]
pub struct CdFoApplyGranArgs<'a0> {
    pub rel: *mut HostRel,
    pub store_p: *const crate::types::CSiftF2Store,
    pub cx: *mut sift_abi::HostMemCtx,
    pub parts_p: *const c_void,
    pub nparts: c_int,
    pub part_id: u64,
    pub pg: u64,
    pub r0: u32,
    pub it: &'a0 mut CSiftColDeltaPatchIter,
    pub rows_p: *mut c_void,
    pub rel_ext: *mut *mut CSiftExtent,
    pub nrel: *mut c_int,
    pub remap_gen: *mut u64,
    pub remap: *mut *const c_void,
}
pub unsafe fn cd_fo_apply_gran(
    CdFoApplyGranArgs {
        rel,
        store_p,
        cx,
        parts_p,
        nparts,
        part_id,
        pg,
        r0,
        it,
        rows_p,
        rel_ext,
        nrel,
        remap_gen,
        remap,
    }: CdFoApplyGranArgs<'_>,
) {
    let rows = unsafe { &mut *rows_p.cast::<CRowBuf>() };
    let parts = parts_p.cast::<CSiftPartDesc>();
    loop {
        let at = unsafe { patch_iter_next(&mut *it) };
        if at.is_null() {
            break;
        }
        let mut pt = unsafe { *at };
        let lf = cd_fo_leaf(store_p, pt.attnum);
        if u32::from(pt.row_ordinal) < r0 || u32::from(pt.row_ordinal) - r0 >= rows.n as u32 {
            continue;
        }
        pt.row_ordinal -= r0 as u16;
        if pt.attnum == SIFT_CD_ATT_TID_REMAP {
            unsafe { sift_rowbuf_set_tid(rows_p.cast(), c_int::from(pt.row_ordinal), pt.val_bits) };
        } else if (pt.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
            unsafe { sift_col_delta_fold_apply_group(rows_p.cast(), ptr::from_ref(&pt)) };
        } else if lf >= 0 {
            if c_int::from((pt.flags & SIFT_CDCOL_KIND_MASK) >> 1)
                != unsafe { *rows.kinds.add(lf as usize) }
            {
                if unsafe { *remap_gen } != pg {
                    let o = unsafe { sift_r3_mcxt_switch(cx) };
                    let mut k = 0usize;
                    while k < nparts as usize && unsafe { (*parts.add(k)).part_gen } != pg {
                        k += 1;
                    }
                    let part = unsafe {
                        sift_part_open(rel, (*parts.add(k)).header_blk, pg, part_id as u32)
                    };
                    let mut rio = CSiftF2PgIo {
                        a: 9,
                        p0: rel.cast(),
                        p1: part.cast(),
                        p3: cx.cast(),
                        cp0: store_p.cast(),
                        ..Default::default()
                    };
                    let _ = cd_op(3, &mut rio);
                    unsafe {
                        *remap = rio.p2;
                        *remap_gen = pg;
                        sift_r3_mcxt_switch(o);
                    }
                }
                let sc = unsafe { *(*(*remap).byte_add(24).cast::<*const i16>()).add(lf as usize) }
                    as u8;
                sift_col_delta_patch_widen(&mut pt, sc);
            }
            let (mut old, mut oldlen) = (ptr::null(), 0u32);
            if unsafe { sift_col_delta_fold_apply(&mut *rows, lf, &pt, &mut old, &mut oldlen) } {
                let mut wide = SiftExtVec {
                    ext: ptr::null_mut(),
                    n: 0,
                    cap: 0,
                };
                unsafe {
                    sift_tbl_blob_release_ref(rel, old, oldlen, (&raw mut wide).cast());
                    sift_ext_vec_drain(&mut wide, rel_ext.cast(), nrel);
                    if !wide.ext.is_null() {
                        sift_host_free(wide.ext);
                    }
                }
            }
        }
    }
}
struct PlaceMatch {
    out: *mut CPlacement,
    cap: c_int,
    tid: u64,
    gen_id: u64,
    twice: bool,
}
unsafe extern "C" fn place_match_cb(arg: *mut c_void, granule: u32, row: u16) {
    let m = unsafe { &mut *arg.cast::<PlaceMatch>() };
    let pl = unsafe { &mut *m.out };
    if pl.n == m.cap {
        m.twice = true;
    } else {
        unsafe {
            *pl.v.add(pl.n as usize) = CPlaced {
                tid: m.tid,
                part_gen: m.gen_id,
                granule_id: granule,
                row,
                pad: 0,
            };
        }
        pl.n += 1;
    }
}
pub unsafe fn sift_col_delta_fold_place_hashed(
    rel: *mut HostRel,
    d: &CSiftPartDesc,
    part: *const sift_pg_col::host::types::CSiftPart,
    dir: *const CGranuleDesc,
    want: *const u64,
    nwant: c_int,
    pl: &mut CPlacement,
) -> bool {
    let mut probe = [0u64; 8];
    let mut m = PlaceMatch {
        out: pl,
        cap: nwant,
        tid: 0,
        gen_id: d.part_gen,
        twice: false,
    };
    let mut eb = SiftErrBuf::default();
    for i in 0..nwant.max(0) as usize {
        if m.twice {
            break;
        }
        let w = unsafe { *want.add(i) };
        if w < d.tid_min || w > d.tid_max {
            continue;
        }
        let _ = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
        m.tid = w;
        unsafe {
            sift_tid_hash_probe(
                rel,
                part,
                dir,
                d.nrows,
                m.tid,
                probe.as_mut_ptr().cast(),
                place_match_cb,
                ptr::from_mut(&mut m).cast(),
            );
        }
    }
    m.twice
}
#[derive(Debug)]
pub struct CdFoPlaceLeafArgs<'a0, 'a1, 'a2> {
    pub rel: *mut HostRel,
    pub pid: u64,
    pub out_p: *const c_void,
    pub nout: c_int,
    pub want: *const u64,
    pub nwant: c_int,
    pub out_pl: &'a0 mut *mut c_void,
    pub out_npl: &'a1 mut c_int,
    pub out_twice: &'a2 mut bool,
}
pub unsafe fn cd_fo_place_leaf(
    CdFoPlaceLeafArgs {
        rel,
        pid,
        out_p,
        nout,
        want,
        nwant,
        out_pl,
        out_npl,
        out_twice,
    }: CdFoPlaceLeafArgs<'_, '_, '_>,
) {
    let mut eb = SiftErrBuf::default();
    let v = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nwant.max(1) as usize) * size_of::<CPlaced>(),
            8,
            false,
            &mut eb,
        )
    }
    .cast::<CPlaced>();
    let mut pl = CPlacement { v, n: 0 };
    let outer = unsafe { sift_r3_mcxt_current() };
    let (mut pcx, mut gcx) = (ptr::null_mut(), ptr::null_mut());
    let _ = unsafe {
        sift_f2s3_chk_mcxt_create_try(c"sift column delta fold part".as_ptr(), &mut pcx, &mut eb)
    };
    let _ = unsafe {
        sift_f2s3_chk_mcxt_create_try(
            c"sift column delta fold granule".as_ptr(),
            &mut gcx,
            &mut eb,
        )
    };
    let out = out_p.cast::<CSiftPartDesc>();
    let wslice = if nwant > 0 {
        unsafe { core::slice::from_raw_parts(want, nwant as usize) }
    } else {
        &[]
    };
    let mut twice = false;
    for k in 0..nout.max(0) as usize {
        if nwant <= 0 || twice {
            break;
        }
        let d = unsafe { &*out.add(k) };
        unsafe { sift_r3_mcxt_switch(pcx) };
        let pt = unsafe { sift_part_open(rel, d.header_blk, d.part_gen, pid as u32) }
            .cast::<crate::types::CSiftPart>();
        let dir = unsafe { sift_part_granule_dir(rel.cast(), pt) }.cast::<CGranuleDesc>();
        let ngrans = unsafe { (*pt).hdr.ngranules };
        if !unsafe { sift_part_section(pt, SEC_TID_HASH) }.is_null()
            && nwant <= (ngrans as i32 * 4).max(16)
        {
            twice = unsafe {
                sift_col_delta_fold_place_hashed(rel, &*d, pt, dir, want, nwant, &mut pl)
            };
        } else {
            let mut len = 0u64;
            let tix = unsafe { sift_part_read_section(rel, pt, SEC_TID_INDEX, &mut len) }
                .cast::<CSiftTidIndexEntry>();
            for g in 0..ngrans {
                if twice {
                    break;
                }
                let te = unsafe { &*tix.add(g as usize) };
                let at = wslice.partition_point(|&x| x < te.tid_min);
                let _ = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
                if at >= wslice.len() || wslice[at] > te.tid_max {
                    continue;
                }
                unsafe { sift_r3_mcxt_switch(gcx) };
                let tids = unsafe { sift_part_read_tids(rel.cast(), pt.cast(), dir.cast(), g) };
                let nrows = unsafe { (*dir.add(g as usize)).nrows };
                for r in 0..nrows {
                    if twice {
                        break;
                    }
                    let t = unsafe { *tids.add(usize::from(r)) };
                    let pos = wslice.partition_point(|&x| x < t);
                    if pos < wslice.len() && wslice[pos] == t {
                        if pl.n == nwant {
                            twice = true;
                        } else {
                            unsafe {
                                *pl.v.add(pl.n as usize) = CPlaced {
                                    tid: t,
                                    part_gen: d.part_gen,
                                    granule_id: g,
                                    row: r,
                                    pad: 0,
                                };
                            }
                            pl.n += 1;
                        }
                    }
                }
                unsafe {
                    pg_mcxt_reset(gcx);
                    sift_r3_mcxt_switch(pcx);
                }
            }
        }
        unsafe {
            sift_r3_mcxt_switch(outer);
            pg_mcxt_reset(pcx);
        }
    }
    unsafe {
        pg_mcxt_delete(gcx);
        pg_mcxt_delete(pcx);
        *out_pl = pl.v.cast();
        *out_npl = pl.n;
        *out_twice = twice;
    }
}
pub unsafe fn cd_fo_finish_disk(d_p: *mut c_void, _pub_ok: bool, ho: u32) {
    let d = unsafe { &mut *d_p.cast::<DiskChainRs>() };
    let _ = cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 2,
            p1: d.new_pages.as_mut_ptr().cast(),
            b: ho,
            ..Default::default()
        },
    );
}
pub fn cd_fo_prepare_check(has_out: bool, npages: u16) {
    if has_out && npages > 0 {
        let mut fio = CSiftF2PgIo {
            a: 2,
            cp0: c"compact_fold_prepared".as_ptr().cast(),
            ..Default::default()
        };
        let _ = cd_op(2, &mut fio);
        if fio.b0 {
            let mut eb = SiftErrBuf::default();
            let st = unsafe {
                crate::leaf::sift_f2_pg_cd_op_try(
                    2,
                    &mut CSiftF2PgIo {
                        a: 6,
                        b: 5,
                        cp0: c"compact_fold_prepared".as_ptr().cast(),
                        ..Default::default()
                    },
                    &mut eb,
                )
            };
            unsafe { sift_pg_raise_status(ptr::null_mut(), st, &eb) };
        }
    }
}
#[derive(Debug)]
pub struct CdFoCommitEditArgs {
    pub edit_p: *mut c_void,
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
    CdFoCommitEditArgs {
        edit_p,
        na,
        rel,
        nrel,
        fr,
        nf,
        db,
        ndir,
        stripped,
        f_str,
    }: CdFoCommitEditArgs,
) {
    let edit = unsafe { &mut *edit_p.cast::<crate::types::CSiftManifestEdit>() };
    edit.set_col_delta = true;
    edit.new_col_delta = unsafe { core::ptr::read(na.cast()) };
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 5,
            b: 1,
            ..Default::default()
        },
    );
    unsafe { sift_ext_append(rel.cast(), nrel, fr.cast(), nf) };
    edit.struct_release = db;
    edit.nstruct_release = ndir;
    unsafe {
        if f_str > (*stripped).value {
            (*stripped).value = f_str;
        }
    }
}
pub unsafe fn cd_fo_hz_reinit(hc_p: *mut c_void) {
    let hc = unsafe { &mut *hc_p.cast::<CXidHorizonCache>() };
    let hz = hc.horizon;
    unsafe { sift_xid_horizon_init(hc, hz) };
}
pub fn cd_read_next_fxid() -> CFullTransactionId {
    CFullTransactionId {
        value: unsafe { sift_f2d_read_next_fxid() },
    }
}
pub fn cd_holdoff() -> u32 {
    let mut env = crate::leaf::CSiftF2PgIo::default();
    let _ = cd_op(1, &mut env);
    env.c
}
