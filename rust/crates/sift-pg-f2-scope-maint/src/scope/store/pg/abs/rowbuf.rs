use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeLeafAggC, SiftScopeShapeC};
use crate::scope::store::cfg::structs::{CChunkRef, CF2Store, CGranuleView, CRowBuf};

use crate::scope::store::members_scan_rt::CColVal;
use crate::scope::store::pg::abs::*;
use crate::scope::store::pg::part_manifest::{
    sift_pg_w4_granule_open_part, sift_pg_w4_granule_tags, sift_pg_w4_preagg_gran_read, sift_pg_w5a_rowbuf_new,
};
use crate::scope::store::pg::phase_stats::{sift_pg_f2_delta_attnum, sift_pg_rowbuf_is_group, sift_pg_store_is_table};
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use crate::shared::CSiftColDeltaGranMap;
use crate::shared::{CColPred, CColView};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(crate) fn sift_pg_replace_patch_rb(
    p: &CScopeParts,
    s: &CScopeSlot,
    gm: Option<&CSiftColDeltaGranMap>,
    want: &[bool],
    rows: Option<&[u16]>,
    rec: &[u8],
    gd: &CSiftGranuleDesc,
) -> Result<*mut CRowBuf, sift_host::SiftError> {
    unsafe {
        let mut v: CGranuleView = FromZeros::new_zeroed();
        sift_pg_w4_granule_open_part(
            p.relation().as_ptr(),
            s.part.get(),
            rec.as_ptr().cast(),
            (*gd).data_len,
            gd,
            &mut v,
        )?;
        let mut rb_ptr = ptr::null_mut();
        sift_pg_w5a_rowbuf_new(p.store_ptr().cast(), &mut rb_ptr)?;
        let rb = &mut *rb_ptr.cast::<RowBufWritable>();
        let store = p.f2_store();
        let ncols = if sift_pg_store_is_table(p.store_ptr()) { store.natts } else { rb.ncols };
        let views = crate::scope::store::pg::pg_alloc_raw::<CColView>(ncols.max(1) as usize, true)?;
        let tid = crate::scope::store::pg::pg_alloc_raw::<u64>(SIFT_GRANULE_ROWS, false)?;
        rb.n = i32::from((*gd).nrows);
        rb.tid = tid;
        sift_pg_base::guard::call_host(|err| {
            crate::scope::store::pg::storage::sift_f2s_pg_granule_tids((&raw const v).cast(), tid.cast(), err)
        })?;
        let cols = (*store.schema).cols;
        let point_rows = rows.filter(|r| (r.len() as u32) < MAX_POINT_ROWS);
        let rb_n = rb.n;
        let rb_ncols = rb.ncols;
        let want_s = &want[..rb_ncols as usize];
        crate::scope::store::pg::pg_try_copy(|| {
            for c in 0..rb_ncols {
                if want_s[c as usize] {
                    let idx = (sift_pg_f2_delta_attnum(p.store_ptr(), c) - 1) as usize;
                    let cv = crate::host::decode_column(&*cols.add(c as usize).cast(), &v, c, rb_n, false, point_rows);
                    sift_pg_base::guard::copy_opt(
                        (&raw const cv).cast::<u8>(),
                        views.add(idx).cast::<u8>(),
                        size_of::<CColView>(),
                    );
                }
            }
            use sift_pg_base::pg::{McxtOps as _, McxtRef, xact};
            let cx = McxtRef::from_raw(xact::current_context());
            let parent = crate::host::sift_cdi_schema_parent(&*store.schema.cast(), cx);
            crate::host::sift_cdi_patch_granule(
                gm,
                Some(parent),
                sift_pg_base::guard::opt_slice_mut(views, ncols as usize),
                (!tid.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(tid, rb_n as usize)),
                rb_n,
                cx,
            );
        })?;
        let i_s = sift_pg_base::guard::opt_slice_mut(rb.i, rb_ncols as usize);
        let f_s = sift_pg_base::guard::opt_slice_mut(rb.f, rb_ncols as usize);
        let s_s = sift_pg_base::guard::opt_slice_mut(rb.s, rb_ncols as usize);
        let slen_s = sift_pg_base::guard::opt_slice_mut(rb.slen, rb_ncols as usize);
        let isnull_s = sift_pg_base::guard::opt_slice_mut(rb.isnull, rb_ncols as usize);
        let tag_s = sift_pg_base::guard::opt_slice_mut(rb.tag, rb_ncols as usize);
        let xpay_s = sift_pg_base::guard::opt_slice_mut(rb.xpay, rb_ncols as usize);
        let xplen_s = sift_pg_base::guard::opt_slice_mut(rb.xplen, rb_ncols as usize);
        let estart_s = sift_pg_base::guard::opt_slice_mut(rb.estart, rb_ncols as usize);
        let nelem_s = sift_pg_base::guard::opt_slice_mut(rb.nelem, rb_ncols as usize);
        for c in 0..rb_ncols as usize {
            if !want_s[c] {
                continue;
            }
            let idx = (sift_pg_f2_delta_attnum(p.store_ptr(), c as i32) - 1) as usize;
            let vw = &*views.add(idx);
            i_s[c] = vw.i.cast_mut();
            f_s[c] = vw.f.cast_mut();
            s_s[c] = vw.s.cast_mut();
            slen_s[c] = vw.slen.cast_mut();
            isnull_s[c] = vw.isnull.cast_mut();
            tag_s[c] = vw.tag.cast_mut();
            xpay_s[c] = vw.xpay.cast_mut();
            xplen_s[c] = vw.xplen.cast_mut();
            if sift_pg_rowbuf_is_group(rb_ptr.cast(), c as i32) {
                let es = crate::f2::scope::store::common::host_palloc(((rb.n + 1) as usize) * size_of::<u32>(), true)?
                    .cast::<u32>();
                estart_s[c] = es;
                nelem_s[c] = crate::scope::store::cfg::hooks::group_starts(
                    opt_slice(vw.i, (rb.n as u32) as usize),
                    opt_slice(vw.isnull, (rb.n as u32) as usize),
                    sift_pg_base::guard::opt_slice_mut(es, rb.n as usize + 1),
                );
            }
        }
        Ok(rb_ptr)
    }
}
/* ---- TID Hash / RowBuf Copy / Preagg Granule / Granule Open & Tags / Keyset & Skip ---- */
pub(crate) fn sift_pg_tid_hash_find_batch(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    nrows: u64,
    miss: &[u64],
    ht_out: &mut *mut u64,
    hg_out: &mut *mut u32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ht_out = ptr::null_mut();
        *hg_out = ptr::null_mut();
        *n_out = 0;
        if xs_on() {
            (*sift_scope_xs.as_ptr()).pd_hash += miss.len() as u64;
        }
        let mut ht = Vec::<u64>::with_capacity(miss.len() + 16);
        let mut hg = Vec::<u32>::with_capacity(miss.len() + 16);
        let mut hdr = Default::default();
        for &tid in miss {
            for hit in
                crate::host::sift_tid_hash_find(&*rel.as_ptr(), &*ptr::from_ref(part).cast(), nrows, tid, &mut hdr)?
            {
                ht.push(tid);
                hg.push(hit.granule_id);
            }
        }
        crate::scope::store::pg::pg_alloc_pair_copy(&ht, &hg, ht_out, hg_out, n_out)
    }
}
impl crate::scope::store::map_cells::CellBatch<'_> {
    pub(crate) fn copy_row(&mut self, rb: &CRowBuf, row: u32, index: usize) -> Result<(), sift_host::SiftError> {
        let start = index * self.leaves.len();
        let dst = &mut self.cells[start..start + self.leaves.len()];
        unsafe {
            let _guard = sift_pg_base::pg::PgMcxtGuard::switch(self.out.as_ptr());
            for (&leaf, cell) in self.leaves.iter().zip(dst) {
                crate::call_host_ptr(|err| {
                    crate::scope::store::pg::storage::sift_f2s_pg_rowbuf_cell(
                        i64::from(leaf),
                        i64::from(row),
                        core::ptr::from_ref(rb).cast(),
                        core::ptr::from_mut(cell).cast(),
                        err,
                    )
                })?;
            }
        }
        Ok(())
    }
}
pub(crate) fn sift_pg_preagg_gran_step<P>(
    rel: &HostRel,
    pp: &P,
    cube: i32,
    g: u32,
    counts: &mut [u64],
    inexact: &mut bool,
    has_cells: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut gran: crate::shared::CPreaggGran = FromZeros::new_zeroed();
        let pp_void: *const c_void = ptr::from_ref(pp).cast();
        sift_pg_w4_preagg_gran_read(Some(rel), &*pp_void, cube, g, &mut gran)?;
        *has_cells = gran.ncells != 0;
        for i in 0..gran.ncells {
            let (key0, _, rc, mask) = read_group(cube, pp_void, gran.cells, u64::from(i))?;
            if rc > 0 && mask == 0 && key0 >= 0 && (key0 as usize) < counts.len() {
                counts[key0 as usize] += rc;
            } else if rc > 0 {
                *inexact = true;
            }
        }
        if !gran.cells.is_null() {
            sift_host_free(gran.cells);
        }
        Ok(())
    }
}
pub(crate) fn sift_pg_w5a_pag_single_day_check<P>(
    rel: &HostRel,
    pp: &P,
    cube: i32,
    g: u32,
    m_idx: &[i32],
    shape: &SiftScopeShapeC,
    row_count_out: &mut u64,
    leaves: &mut [SiftScopeLeafAggC],
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let mut pg: crate::shared::CPreaggGran = FromZeros::new_zeroed();
        let pp_void: *const c_void = ptr::from_ref(pp).cast();
        sift_pg_w4_preagg_gran_read(Some(rel), pp, cube, g, &mut pg)?;
        if pg.ncells == 1 {
            let (_, grp, rc, _) = read_group(cube, pp_void, pg.cells, 0)?;
            let mut ok = true;
            for &idx in m_idx {
                let mut ma_u1: u64 = 0;
                if let Err(e) = sift_pg_base::guard::call_host(|err| {
                    crate::scope::store::pg::storage::sift_f2s_pg_pag_measure(
                        i64::from(cube),
                        i64::from(idx),
                        pp_void.cast(),
                        grp.cast(),
                        &raw mut ma_u1,
                        err,
                    )
                }) {
                    if !pg.cells.is_null() {
                        sift_host_free(pg.cells);
                    }
                    return Err(e);
                }
                if (ma_u1 & 0x0F) != 0 {
                    ok = false;
                    break;
                }
            }
            if ok {
                let res = crate::scope::store::pg::pg_try_copy(|| {
                    *row_count_out = rc;
                    let ppart = &*(pp_void.cast::<crate::scope::store::sibling_preagg_rt::CPreaggPart>());
                    crate::scope::store::sibling_preagg_rt::sift_f2s_preagg_measures_to_leaves(
                        &ppart.cube[cube as usize],
                        grp.cast(),
                        m_idx.as_ptr(),
                        shape,
                        0,
                        leaves.as_mut_ptr(),
                    );
                    *ok_out = true;
                });
                if !pg.cells.is_null() {
                    sift_host_free(pg.cells);
                }
                return res;
            }
        }
        if !pg.cells.is_null() {
            sift_host_free(pg.cells);
        }
        Ok(())
    }
}
pub(crate) fn sift_pg_granule_read_open(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: &[bool],
    gd_out: &mut CSiftGranuleDesc,
    gv_out: &mut CGranuleView,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut a_p4 = core::ptr::null_mut();
        sift_pg_base::guard::call_host(|err| {
            crate::scope::store::pg::storage::sift_f2s_pg_part_read_granule_cols(
                rel.as_ptr(),
                part,
                want.as_ptr().cast(),
                gd_out,
                u64::from(g),
                &raw mut a_p4,
                err,
            )
        })?;
        let rec = a_p4.cast::<c_char>();
        let data_len = gd_out.data_len;
        sift_pg_w4_granule_open_part(rel.as_ptr(), part, rec, data_len, gd_out, gv_out)
    }
}
pub(crate) fn sift_pg_granule_open_cols(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    leaves: &[i32],
) -> Result<(CGranuleView, usize), sift_host::SiftError> {
    let ncols = part.hdr().ncols as usize;
    let mut want = vec![false; ncols.max(1)];
    for &leaf in leaves {
        if let Some(flag) = want.get_mut(leaf as usize) {
            *flag = true;
        }
    }
    let mut gd = CSiftGranuleDesc::default();
    let mut view = CGranuleView::new_zeroed();
    sift_pg_granule_read_open(rel, part, g, &want, &mut gd, &mut view)?;
    Ok((view, gd.nrows as usize))
}
pub(crate) unsafe fn sift_pg_granule_tags_exact(
    v: *const CGranuleView,
    ph: i32,
    n: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut ok = true;
        let flags = {
            let chunks = (*v).hdr.add(1).cast::<CChunkRef>();
            (*chunks.add((ph + 1) as usize)).flags
        };
        if (flags & (sift_pg_base::abi::consts_shared::SIFT_CHUNK_HAS_OVERFLOW | 4)) == 0 {
            return Ok(ok);
        }
        let mut tags = vec![0u8; (n as usize).max(1)];
        { sift_pg_w4_granule_tags(v, ph, tags.as_mut_ptr()) }?;
        for &t in &tags[..n as usize] {
            if !sift_f2_scope_store::list_meas::path_tag_exact(t) {
                ok = false;
                break;
            }
        }
        Ok(ok)
    }
}
pub(crate) fn sift_pg_f2_key_set_bounds(
    rel: &HostRel,
    f: &[u64; 39],
    col: i32,
    hlo: bool,
    lo: i64,
    hhi: bool,
    hi: i64,
    ks: &mut sift_pg_table::types::CF2KeySet,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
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
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::host::sift_f2_key_set(
                rel.as_ptr(),
                f.as_ptr().cast(),
                pr_ptr,
                np as i32,
                ptr::from_mut(ks).cast(),
            )
        })
    }
}
#[inline]
fn key_set_in_pred(col: i32, vals: &[CColVal]) -> CColPred {
    let mut pr: CColPred = sift_pg_base::zero::FromZeros::new_zeroed();
    pr.col = col;
    pr.op = COL_CMP_IN;
    pr.nvals = vals.len() as i32;
    pr.vals = vals.as_ptr().cast();
    pr
}
#[inline]
pub(crate) fn sift_pg_f2_key_set_in(
    rel: &HostRel,
    f: &[u64; 39],
    col: i32,
    vals: &[CColVal],
    ks: &mut sift_pg_table::types::CF2KeySet,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let pr = key_set_in_pred(col, vals);

        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::host::sift_f2_key_set(rel.as_ptr(), f.as_ptr().cast(), &pr, 1, ptr::from_mut(ks).cast())
        })
    }
}
pub(crate) fn sift_pg_mc_key_plan(
    rel: &HostRel,
    store: &CF2Store,
    col: i32,
    vals: &[CColVal],
    f_out: &mut [u64; 39],
    keys_out: &mut sift_pg_table::types::CF2KeySet,
    plan_out: &mut [u64],
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::phase_stats::sift_pg_w5a_store_f2_rel(store, f_out);
        sift_pg_f2_key_set_in(rel, f_out, col, vals, keys_out, ok_out)?;
        if !*ok_out {
            return Ok(());
        }
        let pr = key_set_in_pred(col, vals);
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_f2_key_plan(
                f_out.as_mut_ptr().cast(),
                (*store.schema).cols.cast(),
                &pr,
                1,
                ptr::from_mut(keys_out).cast(),
                plan_out.as_mut_ptr().cast(),
            );
        })
    }
}
unsafe fn read_group(
    cube: i32,
    pp: *const c_void,
    cells: *mut c_void,
    index: u64,
) -> Result<(i64, *mut c_void, u64, u64), sift_host::SiftError> {
    unsafe {
        let (mut key, mut group, mut count, mut mask) = (0, core::ptr::null_mut(), 0, 0);
        if let Err(e) = sift_pg_base::guard::call_host(|err| {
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
        }) {
            if !cells.is_null() {
                {
                    sift_host_free(cells)
                };
            }
            return Err(e);
        }
        Ok((key, group.cast(), count, mask))
    }
}
