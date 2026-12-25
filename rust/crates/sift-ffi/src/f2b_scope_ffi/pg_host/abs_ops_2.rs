//! Rust orchestration replacing the loops and multi-step sequences from
//! `f2_scope_pg_abs_leaf.c`, `f2_scope_pg_gran.c`, `f2_scope_pg_cfg_leaf.c`
//! (granule/skip/keyset), and `f2_scope_pg_w5a_leaf.c` (preagg/href/rowbuf).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeAbsorbedCellC, SiftScopeLeafAggC, SiftScopeShapeC};
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::tid_ffi::CTidHashHit;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_core_ffi::xid_cache::CXidHorizonCache;
use crate::r3_f2_gp_ffi::del_ops_ffi::delete::CTidHashHdr;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::cfg_structs::{CChunkRef, CF2Store, CGranuleView, CPartDict, CRowBuf};
use super::super::map_cells::CSiftStrCell;
use super::super::members_scan_rt::CColVal;
use super::super::misc_utils::{sift_scope_xs, xs_on};
use super::super::over_core::CSiftF2ScopeCell;
use super::super::scope_structs::{CScopeDv, CScopeDvGran, CScopeParts, CScopeSlot};
use super::super::store_structs::CSiftPart;
use super::super::w5a_structs::CSiftZone;
use super::leaves_a::{
    sift_pg_f2_delta_attnum, sift_pg_manifest_read_parts, sift_pg_mcxt_switch,
    sift_pg_rowbuf_is_group, sift_pg_scope_njournals, sift_pg_scope_spec_at,
    sift_pg_store_is_table,
};
use super::leaves_b::{
    sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_strs, sift_pg_part_dict_load,
    sift_pg_w4_granule_open_part, sift_pg_w4_granule_tags, sift_pg_w4_preagg_gran_read,
    sift_pg_w5a_part_granule_dir, sift_pg_w5a_rowbuf_new,
};
use super::{F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_q, sift_f2s_phase_visit};

#[allow(unused_imports)]
use super::abs_ops::*;

pub(crate) unsafe fn sift_pg_replace_patch_rb(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    gm: *const c_void,
    want: *const bool,
    rows: *const u16,
    n: u32,
    rec: *const c_char,
    gd: *const CSiftGranuleDesc,
    rb_out: *mut *mut CRowBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *rb_out = ptr::null_mut() };
    let mut v: CGranuleView = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_pg_w4_granule_open_part((*p).rel, (*s).part, rec, (*gd).data_len, gd, &mut v, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut rb_ptr: *mut CRowBuf = ptr::null_mut();
    let st2 = unsafe { sift_pg_w5a_rowbuf_new((*p).store.cast(), &mut rb_ptr, err) };
    if st2 != SiftStatus::Ok {
        return st2;
    }
    let rb = unsafe { &mut *rb_ptr.cast::<RowBufWritable>() };
    let store = unsafe { &*(*p).store.cast::<CF2Store>() };
    let ncols = if unsafe { sift_pg_store_is_table((*p).store) } {
        store.natts
    } else {
        rb.ncols
    };
    let views = match unsafe { super::pg_alloc_raw::<CColView>(ncols.max(1) as usize, true, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let tid = match unsafe { super::pg_alloc_raw::<u64>(SIFT_GRANULE_ROWS as usize, false, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    rb.n = i32::from(unsafe { (*gd).nrows });
    rb.tid = tid;
    let mut ta = F2ScopeArgs::default();
    ta.u[0] = 1;
    ta.p[0] = (&raw const v).cast_mut().cast();
    ta.p[1] = tid.cast();
    let st3 = unsafe { pg_b(17, &mut ta, err) };
    if st3 != SiftStatus::Ok {
        return st3;
    }
    let cols = unsafe { (*store.schema).cols };
    let point_rows = if n < SIFT_POINT_ROWS_MAX {
        rows
    } else {
        ptr::null()
    };
    let rb_n = rb.n;
    let rb_ncols = rb.ncols;
    let st4 = unsafe {
        host_try_copy(
            || {
                for c in 0..rb_ncols {
                    if *want.add(c as usize) {
                        let idx = (sift_pg_f2_delta_attnum((*p).store, c) - 1) as usize;
                        let cv = crate::f2d_storage_ffi::view_api::sift_f2_decode_view(
                            cols.add(c as usize).cast(),
                            (&raw const v).cast(),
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
                let mut cur = F2ScopeArgs::default();
                cur.u[0] = 18;
                pg_q(1, &mut cur);
                let mcxt = cur.p[0];
                let parent = crate::r3_f2_fm_ffi::fm_entry_ffi::sift_cdi_schema_parent(
                    store.schema.cast(),
                    mcxt.cast(),
                );
                crate::r3_f2_fm_ffi::fm_entry_ffi::sift_cdi_patch_granule(
                    gm.cast(),
                    ncols,
                    parent,
                    views.cast(),
                    tid,
                    rb_n,
                    mcxt.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
            },
            err,
        )
    };
    if st4 != SiftStatus::Ok {
        return st4;
    }
    for c in 0..rb_ncols as usize {
        if !unsafe { *want.add(c) } {
            continue;
        }
        let idx = unsafe { (sift_pg_f2_delta_attnum((*p).store, c as i32) - 1) as usize };
        let vw = unsafe { &*views.add(idx) };
        unsafe {
            *rb.i.add(c) = vw.i.cast_mut();
            *rb.f.add(c) = vw.f.cast_mut();
            *rb.s.add(c) = vw.s.cast_mut();
            *rb.slen.add(c) = vw.slen.cast_mut();
            *rb.isnull.add(c) = vw.isnull.cast_mut();
            *rb.tag.add(c) = vw.tag.cast_mut();
            *rb.xpay.add(c) = vw.xpay.cast_mut();
            *rb.xplen.add(c) = vw.xplen.cast_mut();
            if sift_pg_rowbuf_is_group(rb_ptr.cast(), c as i32) {
                let es = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ((rb.n + 1) as usize) * size_of::<u32>(),
                    0,
                    true,
                    err,
                )
                .cast::<u32>();
                if es.is_null() {
                    return SiftStatus::ErrOom;
                }
                *rb.estart.add(c) = es;
                *rb.nelem.add(c) = super::super::cfg_hooks_ffi::sift_rs_f2b_build_group_estart(
                    vw.i,
                    vw.isnull,
                    rb.n as u32,
                    es,
                );
            }
        }
    }
    unsafe { *rb_out = rb_ptr };
    SiftStatus::Ok
}

/* ---- TID Hash / RowBuf Copy / Preagg Granule / Granule Open & Tags / Keyset & Skip ---- */

pub(crate) unsafe fn sift_pg_tid_hash_find_batch(
    rel: *mut c_void,
    part: *mut c_void,
    nrows: u64,
    miss: *const u64,
    nmiss: u32,
    ht_out: *mut *mut u64,
    hg_out: *mut *mut u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ht_out = ptr::null_mut();
        *hg_out = ptr::null_mut();
        *n_out = 0;
        if xs_on() {
            (*sift_scope_xs.as_ptr()).pd_hash += u64::from(nmiss);
        }
    }
    let mut ht = Vec::<u64>::with_capacity(nmiss as usize + 16);
    let mut hg = Vec::<u32>::with_capacity(nmiss as usize + 16);
    let mut hdr: CTidHashHdr = unsafe { core::mem::zeroed() };
    for i in 0..nmiss as usize {
        let tid = unsafe { *miss.add(i) };
        let mut hits: *mut CTidHashHit = ptr::null_mut();
        let mut nh = 0i32;
        let st = unsafe {
            host_try_copy(
                || {
                    nh = crate::f2d_storage_ffi::trampolines_api::sift_tid_hash_find(
                        rel,
                        part.cast(),
                        nrows,
                        tid,
                        (&raw mut hdr).cast(),
                        (&raw mut hits).cast(),
                    );
                },
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        for h in 0..nh.max(0) as usize {
            ht.push(tid);
            hg.push(unsafe { (*hits.add(h)).granule_id });
        }
        if !hits.is_null() {
            unsafe { sift_host_free(hits.cast()) };
        }
    }
    unsafe { super::pg_alloc_pair_copy(&ht, &hg, ht_out, hg_out, n_out, err) }
}

pub(crate) unsafe fn sift_pg_rowbuf_copy_cells(
    rb: *const c_void,
    row: i32,
    leaves: *const i32,
    nl: i32,
    dst: *mut CSiftF2ScopeCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for j in 0..nl.max(0) as usize {
        let mut a = F2ScopeArgs::default();
        a.u[0] = 8;
        a.p[0] = rb.cast_mut();
        a.p[1] = unsafe { dst.add(j) }.cast();
        a.i[0] = i64::from(unsafe { *leaves.add(j) });
        a.i[1] = i64::from(row);
        let st = unsafe { pg_b(20, &mut a, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w5a_rowbuf_copy_cells(
    rb: *const CRowBuf,
    row: i32,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { sift_pg_mcxt_switch(out) };
    let st =
        unsafe { sift_pg_rowbuf_copy_cells(rb.cast(), row, leaves, nleaves, cells.cast(), err) };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    st
}

pub(crate) unsafe fn sift_pg_preagg_gran_step(
    rel: *mut c_void,
    pp: *const c_void,
    cube: i32,
    g: u32,
    dict_n: u32,
    counts: *mut u64,
    inexact: *mut bool,
    has_cells: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut gran: crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran = unsafe { core::mem::zeroed() };
    let st = unsafe { sift_pg_w4_preagg_gran_read(rel, pp, cube, g, &mut gran, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *has_cells = gran.ncells != 0 };
    for i in 0..gran.ncells {
        let mut a = F2ScopeArgs::default();
        a.u[0] = 12;
        a.p[0] = pp.cast_mut();
        a.p[1] = gran.cells;
        a.i[0] = i64::from(cube);
        a.u[1] = u64::from(i);
        let st2 = unsafe { pg_b(17, &mut a, err) };
        if st2 != SiftStatus::Ok {
            if !gran.cells.is_null() {
                unsafe { sift_host_free(gran.cells) };
            }
            return st2;
        }
        let rc = a.u[2];
        let mask = a.u[3];
        let key0 = a.i[1];
        if rc > 0 && mask == 0 && key0 >= 0 && (key0 as u32) < dict_n {
            unsafe { *counts.add(key0 as usize) += rc };
        } else if rc > 0 {
            unsafe { *inexact = true };
        }
    }
    if !gran.cells.is_null() {
        unsafe { sift_host_free(gran.cells) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w5a_pag_single_day_check<P>(
    rel: *mut c_void,
    pp: *const P,
    cube: i32,
    g: u32,
    m_idx: *const i32,
    nmeas: i32,
    shape: *const SiftScopeShapeC,
    row_count_out: *mut u64,
    leaves: *mut SiftScopeLeafAggC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let mut pg: crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran = unsafe { core::mem::zeroed() };
    let st = unsafe { sift_pg_w4_preagg_gran_read(rel, pp, cube, g, &mut pg, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if pg.ncells == 1 {
        let mut ga = F2ScopeArgs::default();
        ga.u[0] = 12;
        ga.p[0] = pp.cast_mut().cast();
        ga.p[1] = pg.cells;
        ga.i[0] = i64::from(cube);
        let st2 = unsafe { pg_b(17, &mut ga, err) };
        if st2 != SiftStatus::Ok {
            if !pg.cells.is_null() {
                unsafe { sift_host_free(pg.cells) };
            }
            return st2;
        }
        let grp = ga.p[2];
        let rc = ga.u[2];
        let mut ok = true;
        for m in 0..nmeas.max(0) as usize {
            let mut ma = F2ScopeArgs::default();
            ma.u[0] = 13;
            ma.p[0] = pp.cast_mut().cast();
            ma.p[1] = grp;
            ma.i[0] = i64::from(cube);
            ma.i[1] = i64::from(unsafe { *m_idx.add(m) });
            let st3 = unsafe { pg_b(17, &mut ma, err) };
            if st3 != SiftStatus::Ok {
                if !pg.cells.is_null() {
                    unsafe { sift_host_free(pg.cells) };
                }
                return st3;
            }
            // SIFT_PM_SUM_OVERFLOW | SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF = 0x0F
            if (ma.u[1] & 0x0F) != 0 {
                ok = false;
                break;
            }
        }
        if ok {
            let st4 = unsafe {
                host_try_copy(
                    || {
                        *row_count_out = rc;
                        let ppart = &*(pp.cast::<super::super::sibling_preagg_rt::CPreaggPart>());
                        super::super::sibling_preagg_rt::sift_f2s_preagg_measures_to_leaves(
                            &ppart.cube[cube as usize],
                            grp.cast(),
                            m_idx,
                            shape,
                            0,
                            leaves,
                        );
                        *ok_out = true;
                    },
                    err,
                )
            };
            if !pg.cells.is_null() {
                unsafe { sift_host_free(pg.cells) };
            }
            return st4;
        }
    }
    if !pg.cells.is_null() {
        unsafe { sift_host_free(pg.cells) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_granule_read_open(
    rel: *mut c_void,
    part: *mut c_void,
    g: u32,
    want: *const bool,
    gd_out: *mut CSiftGranuleDesc,
    gv_out: *mut CGranuleView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = rel;
    a.p[1] = part;
    a.p[2] = want.cast_mut().cast();
    a.p[3] = gd_out.cast();
    a.u[1] = u64::from(g);
    let st = unsafe { pg_b(16, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let rec = a.p[4].cast::<c_char>();
    let data_len = unsafe { (*gd_out).data_len };
    unsafe { sift_pg_w4_granule_open_part(rel, part, rec, data_len, gd_out, gv_out, err) }
}

pub(crate) unsafe fn sift_pg_granule_open_cols(
    rel: *mut c_void,
    part: *mut c_void,
    g: u32,
    leaves: *const i32,
    nleaves: i32,
    nrows_out: *mut i32,
    v_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ncols = unsafe { (*(part.cast::<CSiftPart>())).hdr.ncols } as usize;
    let mut want = vec![false; ncols.max(1)];
    for j in 0..nleaves.max(0) as usize {
        let lf = unsafe { *leaves.add(j) } as usize;
        if lf < want.len() {
            want[lf] = true;
        }
    }
    let mut gd: CSiftGranuleDesc = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_pg_granule_read_open(rel, part, g, want.as_ptr(), &mut gd, v_buf.cast(), err)
    };
    if st == SiftStatus::Ok {
        unsafe { *nrows_out = i32::from(gd.nrows) };
    }
    st
}

pub(crate) unsafe fn sift_pg_granule_decode_col(
    v_buf: *const c_void,
    leaf: i32,
    iv: *mut i64,
    fv: *mut f64,
    sv: *mut CSiftStrCell,
    nl: *mut bool,
    tag: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = if !iv.is_null() {
        unsafe { sift_pg_granule_ints(v_buf.cast(), leaf, iv, nl, err) }
    } else if !fv.is_null() {
        unsafe { sift_pg_granule_f8(v_buf.cast(), leaf, fv, nl, err) }
    } else {
        unsafe { sift_pg_granule_strs(v_buf.cast(), leaf, sv, err) }
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_pg_w4_granule_tags(v_buf.cast(), leaf, tag, err) }
}

pub(crate) unsafe fn sift_pg_granule_tags_exact(
    v: *const CGranuleView,
    ph: i32,
    n: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = true };
    let flags = unsafe {
        let chunks = (*v).hdr.add(1).cast::<CChunkRef>();
        (*chunks.add((ph + 1) as usize)).flags
    };
    // SIFT_CHUNK_HAS_OVERFLOW = 16, SIFT_CHUNK_HAS_KINDS = 4
    if (flags & (crate::r3_f2_gp_ffi::granule_abi::SIFT_CHUNK_HAS_OVERFLOW | 4)) == 0 {
        return SiftStatus::Ok;
    }
    let mut tags = vec![0u8; (n as usize).max(1)];
    let st = unsafe { sift_pg_w4_granule_tags(v, ph, tags.as_mut_ptr(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    for &t in &tags[..n as usize] {
        let mut qa = F2ScopeArgs::default();
        qa.u[0] = 22;
        qa.u[1] = u64::from(t);
        if unsafe { pg_q(24, &mut qa) == 0 } {
            unsafe { *ok_out = false };
            break;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w5a_href_rows(
    rel: *mut c_void,
    snap: *mut c_void,
    want_tids: *const u64,
    count: u32,
    rb: *mut CRowBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
    for q in 0..count as usize {
        let tid = unsafe { *want_tids.add(q) };
        let blk = (tid >> 16) as u32;
        refs[q].ctid_hi = (blk >> 16) as u16;
        refs[q].ctid_lo = blk as u16;
        refs[q].ctid_pos = (tid & 0xFFFF) as u16;
    }
    let refs_ptr = refs.as_mut_ptr();
    let st = unsafe {
        host_try_copy(
            || {
                crate::r3_f2_gp_ffi::l0_ffi::l0_api::sift_href_rows(
                    rel,
                    snap,
                    ptr::null_mut(),
                    refs_ptr.cast(),
                    count,
                    rb.cast(),
                    ptr::null_mut(),
                );
            },
            err,
        )
    };
    drop(refs);
    st
}

pub(crate) unsafe fn sift_pg_f2_key_set_bounds(
    rel: *mut c_void,
    f: *const c_void,
    col: i32,
    hlo: bool,
    lo: i64,
    hhi: bool,
    hi: i64,
    ks: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let mut vl = [unsafe { core::mem::zeroed::<CColVal>() }; 2];
    let mut pr = [unsafe { core::mem::zeroed::<CColPred>() }; 2];
    let mut np = 0usize;
    if hlo {
        vl[np].v = lo as u64;
        pr[np].col = col;
        pr[np].op = COLOP_GE;
        pr[np].nvals = 1;
        pr[np].vals = (&raw const vl[np]).cast();
        np += 1;
    }
    if hhi {
        vl[np].v = hi as u64;
        pr[np].col = col;
        pr[np].op = COLOP_LE;
        pr[np].nvals = 1;
        pr[np].vals = (&raw const vl[np]).cast();
        np += 1;
    }
    let pr_ptr = pr.as_ptr();
    unsafe {
        host_try_copy(
            || {
                *ok_out = crate::f2d_storage_ffi::prune_ffi::sift_f2_key_set(
                    rel,
                    f.cast(),
                    pr_ptr,
                    np as i32,
                    ks.cast(),
                );
            },
            err,
        )
    }
}

unsafe fn key_set_in_pred(col: i32, vals: *const CColVal, nvals: u32) -> CColPred {
    let mut pr: CColPred = unsafe { core::mem::zeroed() };
    pr.col = col;
    pr.op = COLOP_IN;
    pr.nvals = nvals as i32;
    pr.vals = vals.cast();
    pr
}

pub(crate) unsafe fn sift_pg_f2_key_set_in(
    rel: *mut c_void,
    f: *const c_void,
    col: i32,
    vals: *const CColVal,
    nvals: u32,
    ks: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let pr = unsafe { key_set_in_pred(col, vals, nvals) };
    unsafe {
        host_try_copy(
            || {
                *ok_out = crate::f2d_storage_ffi::prune_ffi::sift_f2_key_set(
                    rel,
                    f.cast(),
                    &pr,
                    1,
                    ks.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_mc_key_plan(
    rel: *mut c_void,
    store: *const CF2Store,
    col: i32,
    vals: *const CColVal,
    n: u32,
    f_out: *mut c_void,
    keys_out: *mut c_void,
    plan_out: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        super::leaves_a::sift_pg_w5a_store_f2_rel(store, f_out);
    }
    let st = unsafe { sift_pg_f2_key_set_in(rel, f_out, col, vals, n, keys_out, ok_out, err) };
    if st != SiftStatus::Ok || !unsafe { *ok_out } {
        return st;
    }
    let pr = unsafe { key_set_in_pred(col, vals, n) };
    unsafe {
        host_try_copy(
            || {
                crate::f2d_storage_ffi::marks_ffi::sift_f2_key_plan(
                    f_out.cast(),
                    (*(*store).schema).cols.cast(),
                    &pr,
                    1,
                    keys_out.cast(),
                    plan_out.cast(),
                );
            },
            err,
        )
    }
}
