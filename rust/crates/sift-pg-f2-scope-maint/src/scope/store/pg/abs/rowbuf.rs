use super::host_try_copy;
use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeLeafAggC, SiftScopeShapeC};
use crate::scope::store::cfg::structs::{CChunkRef, CF2Store, CGranuleView, CRowBuf};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::members_scan_rt::CColVal;
use crate::scope::store::over::core::CSiftF2ScopeCell;
use crate::scope::store::pg::abs::*;
use crate::scope::store::pg::part_manifest::{
    sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_strs, sift_pg_w4_granule_open_part,
    sift_pg_w4_granule_tags, sift_pg_w4_preagg_gran_read, sift_pg_w5a_rowbuf_new,
};
use crate::scope::store::pg::phase_stats::{
    sift_pg_f2_delta_attnum, sift_pg_mcxt_switch, sift_pg_rowbuf_is_group, sift_pg_store_is_table,
};
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use crate::shared::{CColPred, CColView, CTidHashHdr};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_pg_replace_patch_rb(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    gm: *const c_void,
    want: *const bool,
    rows: *const u16,
    n: u32,
    rec: *const c_char,
    gd: &CSiftGranuleDesc,
    rb_out: &mut *mut CRowBuf,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *rb_out = ptr::null_mut();
        let mut v: CGranuleView = FromZeros::new_zeroed();
        let st = crate::status_of(
            err,
            sift_pg_w4_granule_open_part((*p).rel, (*s).part, rec, (*gd).data_len, gd, &mut v),
        );
        sift_pg_base::try_status!(st);
        let mut rb_ptr = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_w5a_rowbuf_new((*p).store.cast(), &mut rb_ptr)
        ));
        let rb = &mut *rb_ptr.cast::<RowBufWritable>();
        let store = &*(*p).store.cast::<CF2Store>();
        let ncols = if sift_pg_store_is_table((*p).store) {
            store.natts
        } else {
            rb.ncols
        };
        let views = match crate::scope::store::pg::pg_alloc_raw::<CColView>(
            ncols.max(1) as usize,
            true,
            err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let tid = match crate::scope::store::pg::pg_alloc_raw::<u64>(SIFT_GRANULE_ROWS, false, err)
        {
            Ok(p) => p,
            Err(st) => return st,
        };
        rb.n = i32::from((*gd).nrows);
        rb.tid = tid;
        crate::try_status!(crate::scope::store::pg::storage::sift_f2s_pg_granule_tids(
            (&raw const v).cast_mut().cast(),
            tid.cast(),
            err,
        ));
        let cols = (*store.schema).cols;
        let point_rows = if n < MAX_POINT_ROWS {
            rows
        } else {
            ptr::null()
        };
        let rb_n = rb.n;
        let rb_ncols = rb.ncols;
        crate::try_status!(host_try_copy(err, || {
            for c in 0..rb_ncols {
                if *want.add(c as usize) {
                    let idx = (sift_pg_f2_delta_attnum((*p).store, c) - 1) as usize;
                    let cv = crate::host::sift_f2_decode_view(
                        cols.add(c as usize).cast(),
                        (&raw const v),
                        c,
                        rb_n,
                        false,
                        point_rows,
                        n as i32,
                    );
                    ptr::copy_nonoverlapping(
                        (&raw const cv).cast::<u8>(),
                        views.add(idx).cast::<u8>(),
                        size_of::<CColView>(),
                    );
                }
            }
            let cur_p0 = (sift_pg_base::pg::mcxt::mcxt_current() as *mut u8).cast();
            let mcxt = cur_p0;
            let parent = crate::host::sift_cdi_schema_parent(store.schema.cast(), mcxt);
            crate::host::sift_cdi_patch_granule(
                gm.cast(),
                ncols,
                parent,
                views,
                tid,
                rb_n,
                mcxt,
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }));
        for c in 0..rb_ncols as usize {
            if !*want.add(c) {
                continue;
            }
            let idx = (sift_pg_f2_delta_attnum((*p).store, c as i32) - 1) as usize;
            let vw = &*views.add(idx);
            *rb.i.add(c) = vw.i.cast_mut();
            *rb.f.add(c) = vw.f.cast_mut();
            *rb.s.add(c) = vw.s.cast_mut();
            *rb.slen.add(c) = vw.slen.cast_mut();
            *rb.isnull.add(c) = vw.isnull.cast_mut();
            *rb.tag.add(c) = vw.tag.cast_mut();
            *rb.xpay.add(c) = vw.xpay.cast_mut();
            *rb.xplen.add(c) = vw.xplen.cast_mut();
            if sift_pg_rowbuf_is_group(rb_ptr.cast(), c as i32) {
                let es = crate::f2::scope::store::common::host_alloc_cur(
                    ((rb.n + 1) as usize) * size_of::<u32>(),
                    true,
                    err,
                )
                .cast::<u32>();
                if es.is_null() {
                    return SiftStatus::ErrOom;
                }
                *rb.estart.add(c) = es;
                *rb.nelem.add(c) = crate::scope::store::cfg::hooks::sift_rs_f2b_build_group_estart(
                    opt_slice(vw.i, (rb.n as u32) as usize),
                    opt_slice(vw.isnull, (rb.n as u32) as usize),
                    rb.n as u32,
                    es,
                );
            }
        }
        *rb_out = rb_ptr;
        SiftStatus::Ok
    })
}
/* ---- TID Hash / RowBuf Copy / Preagg Granule / Granule Open & Tags / Keyset & Skip ---- */
pub(crate) unsafe fn sift_pg_tid_hash_find_batch(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    nrows: u64,
    miss: *const u64,
    nmiss: u32,
    ht_out: &mut *mut u64,
    hg_out: &mut *mut u32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ht_out = ptr::null_mut();
        *hg_out = ptr::null_mut();
        *n_out = 0;
        if xs_on() {
            (*sift_scope_xs.as_ptr()).pd_hash += u64::from(nmiss);
        }
        let mut ht = Vec::<u64>::with_capacity(nmiss as usize + 16);
        let mut hg = Vec::<u32>::with_capacity(nmiss as usize + 16);
        let mut hdr = CTidHashHdr::default();
        for &tid in opt_slice(miss, nmiss as usize) {
            let mut hits = ptr::null_mut();
            let mut nh = 0i32;
            crate::try_status!(host_try_copy(err, || {
                nh = crate::host::sift_tid_hash_find(
                    rel,
                    part,
                    nrows,
                    tid,
                    (&raw mut hdr).cast(),
                    &raw mut hits,
                );
            }));
            for h in 0..nh.max(0) as usize {
                ht.push(tid);
                hg.push((*hits.add(h)).granule_id);
            }
            sift_pg_base::guard::free_opt(hits);
        }
        crate::status_of(
            err,
            crate::scope::store::pg::pg_alloc_pair_copy(&ht, &hg, ht_out, hg_out, n_out),
        )
    })
}
pub(crate) unsafe fn sift_pg_rowbuf_copy_cells(
    rb: *const c_void,
    row: i32,
    leaves: *const i32,
    nl: i32,
    dst: *mut CSiftF2ScopeCell,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        for j in 0..nl.max(0) as usize {
            crate::try_status!(unsafe {
                crate::scope::store::pg::storage::sift_f2s_pg_rowbuf_cell(
                    i64::from(*leaves.add(j)),
                    i64::from(row),
                    rb.cast_mut().cast(),
                    dst.add(j).cast(),
                    err,
                )
            });
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_w5a_rowbuf_copy_cells(
    rb: *const CRowBuf,
    row: i32,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut c_void,
    out: *mut sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let old = sift_pg_mcxt_switch(out);
        let st = crate::status_of(
            err,
            sift_pg_rowbuf_copy_cells(rb.cast(), row, leaves, nleaves, cells.cast()),
        );
        let _ = sift_pg_mcxt_switch(old);
        st
    })
}
pub(crate) unsafe fn sift_pg_preagg_gran_step(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: i32,
    g: u32,
    dict_n: u32,
    counts: *mut u64,
    inexact: &mut bool,
    has_cells: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut gran: crate::shared::CPreaggGran = FromZeros::new_zeroed();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_w4_preagg_gran_read(rel, pp, cube, g, &mut gran)
        ));
        *has_cells = gran.ncells != 0;
        for i in 0..gran.ncells {
            let (key0, _, rc, mask) =
                match read_group(cube, pp.cast_mut(), gran.cells, u64::from(i), err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            if rc > 0 && mask == 0 && key0 >= 0 && (key0 as u32) < dict_n {
                *counts.add(key0 as usize) += rc;
            } else if rc > 0 {
                *inexact = true;
            }
        }
        if !gran.cells.is_null() {
            sift_host_free(gran.cells);
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_w5a_pag_single_day_check<P>(
    rel: *mut HostRel,
    pp: *const P,
    cube: i32,
    g: u32,
    m_idx: *const i32,
    nmeas: i32,
    shape: &SiftScopeShapeC,
    row_count_out: &mut u64,
    leaves: *mut SiftScopeLeafAggC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ok_out = false;
        let mut pg: crate::shared::CPreaggGran = FromZeros::new_zeroed();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_w4_preagg_gran_read(rel, pp, cube, g, &mut pg)
        ));
        if pg.ncells == 1 {
            let (_, grp, rc, _) = match read_group(cube, pp.cast_mut().cast(), pg.cells, 0, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut ok = true;
            for m in 0..nmeas.max(0) as usize {
                let mut ma_u1: u64 = 0;
                let st3 = crate::scope::store::pg::storage::sift_f2s_pg_pag_measure(
                    i64::from(cube),
                    i64::from(*m_idx.add(m)),
                    pp.cast_mut().cast(),
                    grp.cast(),
                    &raw mut ma_u1,
                    err,
                );
                if st3 != SiftStatus::Ok {
                    if !pg.cells.is_null() {
                        sift_host_free(pg.cells);
                    }
                    return st3;
                }
                if (ma_u1 & 0x0F) != 0 {
                    ok = false;
                    break;
                }
            }
            if ok {
                let st4 = host_try_copy(err, || {
                    *row_count_out = rc;
                    let ppart =
                        &*(pp.cast::<crate::scope::store::sibling_preagg_rt::CPreaggPart>());
                    crate::scope::store::sibling_preagg_rt::sift_f2s_preagg_measures_to_leaves(
                        &ppart.cube[cube as usize],
                        grp.cast(),
                        m_idx,
                        shape,
                        0,
                        leaves,
                    );
                    *ok_out = true;
                });
                if !pg.cells.is_null() {
                    sift_host_free(pg.cells);
                }
                return st4;
            }
        }
        if !pg.cells.is_null() {
            sift_host_free(pg.cells);
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_granule_read_open(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    gd_out: *mut CSiftGranuleDesc,
    gv_out: *mut CGranuleView,
) -> Result<(), sift_host::SiftError> {
    let mut a_p4 = core::ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_part_read_granule_cols(
            rel,
            part,
            want.cast_mut().cast(),
            gd_out,
            u64::from(g),
            &raw mut a_p4,
            err,
        )
    })?;
    let rec = a_p4.cast::<c_char>();
    let data_len = unsafe { (*gd_out).data_len };
    unsafe { sift_pg_w4_granule_open_part(rel, part, rec, data_len, gd_out, gv_out) }
}
pub(crate) unsafe fn sift_pg_granule_open_cols(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    leaves: *const i32,
    nleaves: i32,
    nrows_out: *mut i32,
    v_buf: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let ncols = unsafe { (*(part)).hdr.ncols } as usize;
        let mut want = vec![false; ncols.max(1)];
        for j in 0..nleaves.max(0) as usize {
            let lf = unsafe { *leaves.add(j) } as usize;
            if lf < want.len() {
                want[lf] = true;
            }
        }
        let mut gd = CSiftGranuleDesc::default();
        let st = unsafe {
            crate::status_of(
                err,
                sift_pg_granule_read_open(rel, part, g, want.as_ptr(), &mut gd, v_buf.cast()),
            )
        };
        if st == SiftStatus::Ok {
            unsafe { *nrows_out = i32::from(gd.nrows) };
        }
        st
    })
}
pub(crate) unsafe fn sift_pg_granule_decode_col(
    v_buf: *const c_void,
    leaf: i32,
    iv: *mut i64,
    fv: *mut f64,
    sv: *mut CSiftStrCell,
    nl: *mut bool,
    tag: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let st = if !iv.is_null() {
            crate::status_of(err, sift_pg_granule_ints(v_buf.cast(), leaf, iv, nl))
        } else if !fv.is_null() {
            crate::status_of(err, sift_pg_granule_f8(v_buf.cast(), leaf, fv, nl))
        } else {
            crate::status_of(err, sift_pg_granule_strs(v_buf.cast(), leaf, sv))
        };
        sift_pg_base::try_status!(st);
        crate::status_of(err, sift_pg_w4_granule_tags(v_buf.cast(), leaf, tag))
    })
}
pub(crate) unsafe fn sift_pg_granule_tags_exact(
    v: *const CGranuleView,
    ph: i32,
    n: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        *ok_out = true;
        let flags = unsafe {
            let chunks = (*v).hdr.add(1).cast::<CChunkRef>();
            (*chunks.add((ph + 1) as usize)).flags
        };
        if (flags & (sift_pg_base::abi::consts_shared::SIFT_CHUNK_HAS_OVERFLOW | 4)) == 0 {
            return SiftStatus::Ok;
        }
        let mut tags = vec![0u8; (n as usize).max(1)];
        crate::try_status!(unsafe {
            crate::status_of(err, sift_pg_w4_granule_tags(v, ph, tags.as_mut_ptr()))
        });
        for &t in &tags[..n as usize] {
            if unsafe {
                crate::scope::store::pg::reads::sift_f2s_pg_f2_path_tag_exact(u64::from(t)) == 0
            } {
                *ok_out = false;
                break;
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_w5a_href_rows(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    want_tids: &[u64],
    count: u32,
    rb: *mut CRowBuf,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut refs = vec![
            L0HeapRef {
                ctid_hi: 0,
                ctid_lo: 0,
                ctid_pos: 0,
                _pad: 0,
                xmin: 0,
            };
            (count as usize).max(1)
        ];
        for (q, &tid) in (want_tids).iter().enumerate() {
            let blk = (tid >> 16) as u32;
            refs[q].ctid_hi = (blk >> 16) as u16;
            refs[q].ctid_lo = blk as u16;
            refs[q].ctid_pos = (tid & 0xFFFF) as u16;
        }
        let refs_ptr = refs.as_mut_ptr();
        let st = host_try_copy(err, || {
            crate::host::sift_href_rows(
                rel,
                snap,
                ptr::null_mut(),
                refs_ptr.cast(),
                count,
                rb.cast(),
                ptr::null_mut(),
            );
        });
        drop(refs);
        st
    })
}
pub(crate) unsafe fn sift_pg_f2_key_set_bounds(
    rel: *mut HostRel,
    f: *const c_void,
    col: i32,
    hlo: bool,
    lo: i64,
    hhi: bool,
    hi: i64,
    ks: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        *ok_out = false;
        let mut vl = [<CColVal as FromZeros>::new_zeroed(); 2];
        let mut pr = [<CColPred as FromZeros>::new_zeroed(); 2];
        let mut np = 0usize;
        if hlo {
            vl[np].v = lo as u64;
            pr[np].col = col;
            pr[np].op = COL_CMP_GE;
            pr[np].nvals = 1;
            pr[np].vals = (&raw const vl[np]).cast();
            np += 1;
        }
        if hhi {
            vl[np].v = hi as u64;
            pr[np].col = col;
            pr[np].op = COL_CMP_LE;
            pr[np].nvals = 1;
            pr[np].vals = (&raw const vl[np]).cast();
            np += 1;
        }
        let pr_ptr = pr.as_ptr();
        unsafe {
            host_try_copy(err, || {
                *ok_out = crate::host::sift_f2_key_set(rel, f.cast(), pr_ptr, np as i32, ks.cast())
            })
        }
    })
}
unsafe fn key_set_in_pred(col: i32, vals: *const CColVal, nvals: u32) -> CColPred {
    let mut pr: CColPred = unsafe { core::mem::zeroed() };
    pr.col = col;
    pr.op = COL_CMP_IN;
    pr.nvals = nvals as i32;
    pr.vals = vals.cast();
    pr
}
pub(crate) unsafe fn sift_pg_f2_key_set_in(
    rel: *mut HostRel,
    f: *const c_void,
    col: i32,
    vals: *const CColVal,
    nvals: u32,
    ks: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        {
            *ok_out = false
        };
        let pr = unsafe { key_set_in_pred(col, vals, nvals) };
        unsafe {
            host_try_copy(err, || {
                *ok_out = crate::host::sift_f2_key_set(rel, f.cast(), &pr, 1, ks.cast())
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_mc_key_plan(
    rel: *mut HostRel,
    store: *const CF2Store,
    col: i32,
    vals: *const CColVal,
    n: u32,
    f_out: *mut c_void,
    keys_out: *mut c_void,
    plan_out: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            *ok_out = false;
            crate::scope::store::pg::phase_stats::sift_pg_w5a_store_f2_rel(store, f_out);
        }
        let st = unsafe {
            crate::status_of(
                err,
                sift_pg_f2_key_set_in(rel, f_out, col, vals, n, keys_out, ok_out),
            )
        };
        if st != SiftStatus::Ok || !(*ok_out) {
            return st;
        }
        let pr = unsafe { key_set_in_pred(col, vals, n) };
        unsafe {
            host_try_copy(err, || {
                crate::host::sift_f2_key_plan(
                    f_out.cast(),
                    (*(*store).schema).cols.cast(),
                    &pr,
                    1,
                    keys_out.cast(),
                    plan_out.cast(),
                );
            })
        }
    })
}
unsafe fn read_group(
    cube: i32,
    pp: *mut c_void,
    cells: *mut c_void,
    index: u64,
    err: &mut SiftErrBuf,
) -> Result<(i64, *mut c_void, u64, u64), SiftStatus> {
    let (mut key, mut group, mut count, mut mask) = (0, core::ptr::null_mut(), 0, 0);
    let status = unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_pag_group(
            i64::from(cube),
            pp.cast(),
            cells.cast(),
            index,
            &mut key,
            &mut group,
            &mut count,
            &mut mask,
            err,
        )
    };
    if status != SiftStatus::Ok {
        if !cells.is_null() {
            unsafe { sift_host_free(cells) };
        }
        return Err(status);
    }
    Ok((key, group.cast(), count, mask))
}
