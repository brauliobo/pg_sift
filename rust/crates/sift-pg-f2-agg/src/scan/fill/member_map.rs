use super::member::{
    Cell, CellKind, cut_cell, finish_member_cell, leaf_cell, member_cell, put_cell, row_cell,
    sift_f2_agg_dict_resolve_cached, tests_key,
};
use super::{CAggCol, CAggScan, F2ScanBatch, SIFT_AGG_MAX_MAP_LAYOUTS, mark_raise_bit};
use crate::common::call_eb;
use crate::scan::batch::member_match_rust;
use crate::scan::fill::pg_scan::{
    mem_jb_array_layout_from_lengths, mem_jb_make_array_length_expr, sf_json_array_length_raise,
    sf_json_exception_raise, sf_json_float_int_raise, sift_f2agg_mcxt_create, sift_pg_sf_stat_op,
};
use crate::views::ColumnViews;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::agg::{SAGG_C_F64, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts};

use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::storage::abi::consts::SIFT_POINT_ROWS_MAX;
use sift_pg_f2_storage::storage::granule::vec::layout::sift_array_layout_runs;
use sift_vec::{VEC_LEN, VEC_WORDS};
const SIFT_EL_MAP_ELEM_VALUE_DECODES: c_int = 5;
unsafe fn map_layout_for(
    s: &mut CAggScan<'_>,
    views: ColumnViews<'_>,
    group_leaf: c_int,
    gran_n: c_int,
) -> Result<CSiftArrayLayout, SiftError> {
    unsafe {
        let g = &views[group_leaf as usize].get();
        if s.map_lay_views != views.as_ptr().addr() {
            if let Some(cx) = &mut s.map_lay_cx {
                cx.reset()?;
            }
            s.map_lay_views = views.as_ptr().addr();
            s.map_lay_n = 0;
        }
        for i in 0..(s.map_lay_n.max(0) as usize) {
            let slot = &s.map_lay[i];
            if slot.group_leaf == group_leaf && slot.len_ptr == g.i && slot.lay.n_parents >= gran_n as u32 {
                return Ok(slot.lay);
            }
        }
        if s.map_lay_cx.is_none() {
            let parent = s.cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr());
            let cx = call_eb(|eb| sift_f2agg_mcxt_create(parent, c"sift agg map layouts".as_ptr(), eb))?;
            s.map_lay_cx = PgMemCtx::from_owned(cx);
        }
        let lay_ptr = if (s.map_lay_n as usize) < SIFT_AGG_MAX_MAP_LAYOUTS {
            let idx = s.map_lay_n as usize;
            s.map_lay_n += 1;
            let slot = &mut s.map_lay[idx];
            slot.group_leaf = group_leaf;
            slot.len_ptr = g.i;
            &raw mut slot.lay
        } else {
            alloc_typed_in::<CSiftArrayLayout>(
                s.map_lay_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()),
                1,
                false,
            )?
        };

        mem_jb_array_layout_from_lengths(
            g.i.cast::<c_char>(),
            gran_n as u32,
            s.map_lay_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()),
            g.isnull.cast::<c_char>(),
            lay_ptr.cast(),
        )?;
        Ok(*lay_ptr)
    }
}
#[inline]
unsafe fn load_elems_batch(b: &F2ScanBatch, elems: &mut [u16], leaf: c_int) -> Result<(), SiftError> {
    unsafe {
        match b.load_elems {
            Some(f) => sift_pg_base::pg::pg_try_call(|| f(b.load_ctx, leaf, elems.as_ptr(), elems.len() as c_int)),
            None => Ok(()),
        }
    }
}
unsafe fn ensure_deferred_leaf(b: Option<&F2ScanBatch>, views: ColumnViews<'_>, leaf: c_int) -> Result<(), SiftError> {
    unsafe {
        if views[leaf as usize].get().isnull.is_null()
            && let Some(batch) = b
            && let Some(f) = batch.load_leaves
        {
            sift_pg_base::pg::pg_try_call(|| f(batch.load_ctx, &raw const leaf, 1, ptr::null(), batch.n))?;
        }
        Ok(())
    }
}
unsafe fn ensure_map_key_elems(
    s: &CAggScan<'_>,
    b: Option<&F2ScanBatch>,
    views: ColumnViews<'_>,
    lay: &CSiftArrayLayout,
    key_leaf: c_int,
    runs: &[[u32; 2]],
) -> Result<(), SiftError> {
    unsafe {
        let kv = &views[key_leaf as usize].get();
        if !kv.dcode.is_null() {
            return Ok(());
        }
        let n_elems = lay.n_elems as usize;
        let can_sparse =
            !s.shared_batch && b.is_some_and(|batch| batch.load_elems.is_some()) && n_elems <= usize::from(u16::MAX);
        if can_sparse && let Some(batch) = b {
            let total: usize = runs.iter().map(|r| (r[1] - r[0]) as usize).sum();
            let already_sparse = !kv.isnull.is_null();
            if already_sparse || (total > 0 && total * 4 < n_elems) {
                let mut buf = [0u16; SIFT_POINT_ROWS_MAX];
                let mut nbuf = 0usize;
                for r in runs {
                    for e in r[0]..r[1] {
                        buf[nbuf] = e as u16;
                        nbuf += 1;
                        if nbuf == SIFT_POINT_ROWS_MAX {
                            load_elems_batch(batch, &mut buf[..nbuf], key_leaf)?;
                            nbuf = 0;
                        }
                    }
                }
                if nbuf > 0 {
                    load_elems_batch(batch, &mut buf[..nbuf], key_leaf)?;
                }
                return Ok(());
            }
        }
        ensure_deferred_leaf(b, views, key_leaf)
    }
}
#[inline]
unsafe fn put_cell_or_raise(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    i: usize,
    m: &Cell,
    raises: &mut super::RaiseMask,
) -> Result<(), SiftError> {
    unsafe {
        let batch_cx = McxtRef::from_raw(s.batch_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()));
        if !put_cell(batch_cx, &mut s.cols[col_idx], i, m)? {
            mark_raise_bit(raises, i);
        }
        Ok(())
    }
}
unsafe fn fill_map_member(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    tid: &[u64],
    off: c_int,
    n: c_int,
    mask: &[u64],
) -> Result<super::RaiseMask, SiftError> {
    unsafe {
        let (mem, b) = (&*s.cols[col_idx].member, s.cur_batch.map(|b| b.as_ref()));
        let gran_n = b.map_or(off + n, |batch| batch.n);
        let g = &views[mem.group as usize].get();
        let lay = &map_layout_for(s, views, mem.group, gran_n)?;
        let mut runs = [[0u32; 2]; 64];

        let nruns = sift_array_layout_runs(&*ptr::from_ref(lay).cast(), Some(mask), off, n, &mut runs);
        let mut match_elem = [0u32; VEC_LEN];
        let mut lost_row = [false; VEC_LEN];
        let mut match_u16 = [0u16; VEC_LEN];
        let mut raises = None;
        if nruns > 0 {
            ensure_map_key_elems(s, b, views, lay, mem.key, &runs[..nruns as usize])?;
            let k = &views[mem.key as usize].get();
            let mut target_code = u32::MAX;
            let batch_gen = s.batch_gen;
            let cr = &mut s.cols[col_idx];
            if !k.dcode.is_null() && !k.dict.is_null() {
                target_code = sift_f2_agg_dict_resolve_cached(
                    &mut cr.member_dict,
                    &mut cr.member_dict_gen,
                    &mut cr.member_code,
                    &*k.dict,
                    batch_gen,
                    sift_pg_base::guard::opt_slice(mem.name.cast(), mem.len as usize),
                );
            }
            let mut any_found = false;
            let nmatched = member_match_rust(
                sift_pg_base::guard::opt_slice(g.isnull, gran_n as usize),
                sift_pg_base::guard::opt_slice(lay.offsets, gran_n as usize + 1),
                k,
                lay.n_elems,
                off,
                n,
                mask,
                sift_pg_base::guard::opt_slice(mem.name.cast(), mem.len as usize),
                target_code,
                !tests_key(cr),
                &mut match_elem,
                &mut lost_row,
                &mut match_u16,
                &mut any_found,
            );
            if any_found {
                let leaf = cr.leaf;
                if let Some(batch) = b
                    && batch.load_elems.is_some()
                    && lay.n_elems <= u32::from(u16::MAX)
                    && nmatched > 0
                {
                    load_elems_batch(batch, &mut match_u16[..nmatched as usize], leaf)?;
                    sift_pg_sf_stat_op(0, SIFT_EL_MAP_ELEM_VALUE_DECODES, nmatched as u64, 0);
                } else {
                    ensure_deferred_leaf(b, views, leaf)?;
                }
            }
        }
        let (tk, leaf, typid) = {
            let cr = &s.cols[col_idx];
            (tests_key(cr), cr.leaf, cr.typid)
        };
        let nu = n.max(0) as usize;
        let nw = nu.div_ceil(64).min(VEC_WORDS);
        for w in 0..nw {
            let mut bits = mask[w];
            while bits != 0 {
                let i = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if i >= nu {
                    break;
                }
                let r = (off as usize) + i;
                let row_tid = tid.get(r).copied().unwrap_or(0);
                let mut m = if *g.isnull.add(r) {
                    cut_cell(s, col_idx, g, r, row_tid)?
                } else if nruns == 0 || *lay.lengths.add(r) == 0 {
                    if tk { Cell::int(0) } else { Cell::NULL }
                } else if match_elem[i] != u32::MAX {
                    if tk {
                        Cell::int(1)
                    } else {
                        let cell = leaf_cell(s, &views[leaf as usize].get(), match_elem[i] as usize);
                        if typid == JSONBOID && cell.kind != CellKind::Jsonb {
                            row_cell(s, col_idx, row_tid)?
                        } else {
                            cell
                        }
                    }
                } else if lost_row[i] {
                    row_cell(s, col_idx, row_tid)?
                } else if tk {
                    Cell::int(0)
                } else {
                    Cell::NULL
                };
                m = finish_member_cell(s, col_idx, m, row_tid)?;
                put_cell_or_raise(s, col_idx, i, &m, &mut raises)?;
            }
        }
        Ok(raises)
    }
}
#[inline]
unsafe fn row_members(c: &CAggCol, views: ColumnViews<'_>, r: usize) -> u32 {
    unsafe {
        let grp = (*c.member).group;
        if grp < 0 || *views[grp as usize].get().isnull.add(r) { 0 } else { *views[grp as usize].get().i.add(r) as u32 }
    }
}
#[inline]
unsafe fn members_before(c: &CAggCol, views: ColumnViews<'_>, r: usize) -> u32 {
    let mut e = 0u32;
    for i in 0..r {
        e += unsafe { row_members(c, views, i) };
    }
    e
}
pub(crate) unsafe fn fill_member_impl(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    tid: &[u64],
    off: c_int,
    n: c_int,
    mask: &[u64],
) -> Result<super::RaiseMask, SiftError> {
    unsafe {
        let (is_map, typid, cls) = {
            let cr = &mut s.cols[col_idx];
            cr.valid.fill(0);
            let mem = &*cr.member;
            (mem.group >= 0 && !mem.length, cr.typid, cr.cls)
        };
        let raises = if is_map {
            fill_map_member(s, col_idx, views, tid, off, n, mask)?
        } else {
            let mut r_mask = None;
            let nu = n.max(0) as usize;
            let nw = nu.div_ceil(64).min(VEC_WORDS);
            for w in 0..nw {
                let mut bits = mask[w];
                while bits != 0 {
                    let i = w * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if i >= nu {
                        break;
                    }
                    let row_tid = tid.get((off as usize) + i).copied().unwrap_or(0);
                    let m = member_cell(s, col_idx, views, (off as usize) + i, 0, 0, row_tid)?;
                    put_cell_or_raise(s, col_idx, i, &m, &mut r_mask)?;
                }
            }
            r_mask
        };
        let vtype = if typid == TEXTOID {
            SVEC_STRVIEW
        } else if cls == SAGG_C_F64 {
            SVEC_F64
        } else if typid == JSONBOID {
            SVEC_DATUM
        } else {
            SVEC_I64
        };
        let cr = &mut s.cols[col_idx];
        cr.vec = CSiftVec::from_parts(CSiftVecParts {
            data: cr.vec.data_mut_ptr(),
            valid: cr.valid.as_mut_ptr(),
            sel: ptr::null_mut(),
            len: n as u16,
            all_valid: false,
            dense: true,
            r#type: vtype,
            scale: 0,
            nan: ptr::null(),
            dict: ptr::null(),
            typid: if cr.typid == JSONBOID { JSONBOID } else { 0 },
            typlen: if cr.typid == JSONBOID { -1 } else { 0 },
            typbyval: false,
        })?;
        Ok(raises)
    }
}
unsafe fn member_cell_at_row(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    tid: &[u64],
    r: c_int,
) -> Result<Cell, SiftError> {
    unsafe {
        let ru = r as usize;
        let row_tid = tid.get(ru).copied().unwrap_or(0);
        let (first, n) = {
            let c = &s.cols[col_idx];
            (members_before(c, views, ru), row_members(c, views, ru))
        };
        member_cell(s, col_idx, views, ru, first, n, row_tid)
    }
}
pub(crate) unsafe fn member_raise_impl(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    tid: &[u64],
    r: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let m = member_cell_at_row(s, col_idx, views, tid, r)?;
        let cr = &s.cols[col_idx];
        if (*cr.member).length {
            sf_json_array_length_raise(
                m.pay,
                m.plen,
                s.batch_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()),
            )
        } else if m.kind == CellKind::Float {
            sf_json_float_int_raise(cr.typid, m.f)
        } else {
            sf_json_exception_raise(
                cr.typid,
                cr.jsonb_cast,
                m.pay,
                m.plen,
                s.batch_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()),
            )
        }
    }
}
pub(crate) unsafe fn member_raise_expr_impl(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    tid: &[u64],
    r: c_int,
) -> Result<Option<ptr::NonNull<sift_abi::PgNode>>, SiftError> {
    unsafe {
        let m = member_cell_at_row(s, col_idx, views, tid, r)?;
        let cr = &s.cols[col_idx];
        if (*cr.member).length && m.kind == CellKind::Jsonb {
            let expr = mem_jb_make_array_length_expr(
                m.pay,
                m.plen,
                s.batch_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()),
            )?;
            return Ok(ptr::NonNull::new(expr.cast()));
        }
        Ok(None)
    }
}
