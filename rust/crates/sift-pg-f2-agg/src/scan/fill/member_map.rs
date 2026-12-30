use super::member::{
    Cell, CellKind, cut_cell, finish_member_cell, leaf_cell, member_cell, put_cell, row_cell,
    sift_f2_agg_dict_resolve_cached, tests_key,
};
use super::{CAggCol, CAggScan, F2ScanBatch, SIFT_AGG_MAX_MAP_LAYOUTS, mark_raise_bit};
use crate::common::{call_eb, host_alloc_in};
use crate::scan::batch::member_match_rust;
use crate::scan::fill::pg_scan::{
    mem_jb_array_layout_from_lengths, mem_jb_make_array_length_expr, sf_json_array_length_raise,
    sf_json_exception_raise, sf_json_float_int_raise, sift_f2agg_mcxt_create,
    sift_host_pg_mcxt_reset, sift_pg_sf_stat_op,
};
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_F64, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_f2_storage::storage::abi::consts::SIFT_POINT_ROWS_MAX;
use sift_pg_f2_storage::storage::granule::vec::layout::sift_array_layout_runs;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::{VEC_LEN, VEC_WORDS};
const SIFT_EL_MAP_ELEM_VALUE_DECODES: c_int = 5;
unsafe fn map_layout_for(
    s: &mut CAggScan,
    views: *const CColView,
    group_leaf: c_int,
    gran_n: c_int,
) -> Result<*const CSiftArrayLayout, SiftError> {
    unsafe {
        let g = &*views.add(group_leaf as usize);
        if s.map_lay_views != views {
            if !s.map_lay_cx.is_null() {
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.map_lay_cx, eb))?;
            }
            s.map_lay_views = views;
            s.map_lay_n = 0;
        }
        for i in 0..(s.map_lay_n.max(0) as usize) {
            let slot = &s.map_lay[i];
            if slot.group_leaf == group_leaf
                && slot.len_ptr == g.i
                && slot.lay.n_parents >= gran_n as u32
            {
                return Ok(&raw const slot.lay);
            }
        }
        if s.map_lay_cx.is_null() {
            s.map_lay_cx =
                call_eb(|eb| sift_f2agg_mcxt_create(s.cx, c"sift agg map layouts".as_ptr(), eb))?;
        }
        let lay_ptr = if (s.map_lay_n as usize) < SIFT_AGG_MAX_MAP_LAYOUTS {
            let idx = s.map_lay_n as usize;
            s.map_lay_n += 1;
            let slot = &mut s.map_lay[idx];
            slot.group_leaf = group_leaf;
            slot.len_ptr = g.i;
            &raw mut slot.lay
        } else {
            host_alloc_in(s.map_lay_cx, size_of::<CSiftArrayLayout>(), 8, false)
                .cast::<CSiftArrayLayout>()
        };
        if lay_ptr.is_null() {
            return Ok(ptr::null());
        }
        call_eb(|eb| {
            mem_jb_array_layout_from_lengths(
                g.i.cast::<c_char>(),
                gran_n as u32,
                s.map_lay_cx,
                g.isnull.cast::<c_char>(),
                lay_ptr.cast(),
                eb,
            );
        })?;
        Ok(lay_ptr)
    }
}
#[inline]
unsafe fn load_elems_batch(
    b: *const F2ScanBatch,
    elems: &mut [u16],
    leaf: c_int,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::error::pg_try(|eb| {
            leaf::preaggregate::load_elems(
                b.cast_mut().cast(),
                elems.as_mut_ptr().cast(),
                elems.len() as *mut c_void,
                leaf,
                eb,
            )
        })
    }
}
unsafe fn ensure_deferred_leaf(
    b: *const F2ScanBatch,
    views: *const CColView,
    mut leaf: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if (*views.add(leaf as usize)).isnull.is_null()
            && !b.is_null()
            && (*b).load_leaves.is_some()
        {
            sift_pg_base::pg::error::pg_try(|eb| {
                leaf::preaggregate::load_leaves(
                    b.cast_mut().cast(),
                    (&raw mut leaf).cast(),
                    ptr::null_mut(),
                    1,
                    eb,
                )
            })?;
        }
        Ok(())
    }
}
unsafe fn ensure_map_key_elems(
    s: &CAggScan,
    b: *const F2ScanBatch,
    views: *const CColView,
    lay: *const CSiftArrayLayout,
    key_leaf: c_int,
    runs: &[[u32; 2]],
) -> Result<(), SiftError> {
    unsafe {
        let kv = &*views.add(key_leaf as usize);
        if !kv.dcode.is_null() {
            return Ok(());
        }
        let n_elems = (*lay).n_elems as usize;
        let can_sparse = !s.shared_batch
            && !b.is_null()
            && (*b).load_elems.is_some()
            && n_elems <= usize::from(u16::MAX);
        if can_sparse {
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
                            load_elems_batch(b, &mut buf[..nbuf], key_leaf)?;
                            nbuf = 0;
                        }
                    }
                }
                if nbuf > 0 {
                    load_elems_batch(b, &mut buf[..nbuf], key_leaf)?;
                }
                return Ok(());
            }
        }
        ensure_deferred_leaf(b, views, key_leaf)
    }
}
#[inline]
unsafe fn put_cell_or_raise(
    s: *mut CAggScan,
    cr: &mut CAggCol,
    i: usize,
    m: &Cell,
    raises: &mut *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if !put_cell(s, cr, i, m)? {
            mark_raise_bit(s, raises, i);
        }
        Ok(())
    }
}
unsafe fn fill_map_member(
    s: *mut CAggScan,
    c: *mut CAggCol,
    views: *const CColView,
    tid: *const u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
) -> Result<*mut u64, SiftError> {
    unsafe {
        let cr = &mut *c;
        let (mem, b) = (&*cr.member, (*s).cur_batch);
        let gran_n = if !b.is_null() { (*b).n } else { off + n };
        let g = &*views.add(mem.group as usize);
        let lay = map_layout_for(&mut *s, views, mem.group, gran_n)?;
        if lay.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut runs = [[0u32; 2]; 64];
        let nruns = sift_array_layout_runs(lay.cast(), mask, off, n, runs.as_mut_ptr(), 64);
        let mut match_elem = [0u32; VEC_LEN];
        let mut lost_row = [false; VEC_LEN];
        let mut match_u16 = [0u16; VEC_LEN];
        let mut raises: *mut u64 = ptr::null_mut();
        if nruns > 0 {
            ensure_map_key_elems(&*s, b, views, lay, mem.key, &runs[..nruns as usize])?;
            let k = &*views.add(mem.key as usize);
            let mut target_code = u32::MAX;
            if !k.dcode.is_null() && !k.dict.is_null() {
                target_code = sift_f2_agg_dict_resolve_cached(
                    (&raw mut cr.member_dict).cast(),
                    &raw mut cr.member_dict_gen,
                    &raw mut cr.member_code,
                    k.dict,
                    (*s).batch_gen,
                    mem.name,
                    mem.len,
                );
            }
            let mut any_found = false;
            let nmatched = member_match_rust(
                g.isnull,
                (*lay).offsets,
                gran_n,
                k,
                (*lay).n_elems,
                off,
                n,
                mask,
                mem.name.cast::<u8>(),
                mem.len,
                target_code,
                !tests_key(cr),
                match_elem.as_mut_ptr(),
                lost_row.as_mut_ptr(),
                match_u16.as_mut_ptr(),
                &mut any_found,
            );
            if any_found {
                if !b.is_null()
                    && (*b).load_elems.is_some()
                    && (*lay).n_elems <= u32::from(u16::MAX)
                    && nmatched > 0
                {
                    load_elems_batch(b, &mut match_u16[..nmatched as usize], cr.leaf)?;
                    sift_pg_sf_stat_op(0, SIFT_EL_MAP_ELEM_VALUE_DECODES, nmatched as u64, 0);
                } else {
                    ensure_deferred_leaf(b, views, cr.leaf)?;
                }
            }
        }
        let nu = n.max(0) as usize;
        let nw = nu.div_ceil(64).min(VEC_WORDS);
        for w in 0..nw {
            let mut bits = *mask.add(w);
            while bits != 0 {
                let i = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if i >= nu {
                    break;
                }
                let r = (off as usize) + i;
                let row_tid = if tid.is_null() { 0 } else { *tid.add(r) };
                let mut m = if *g.isnull.add(r) {
                    cut_cell(s, cr, g, r, row_tid)?
                } else if nruns == 0 || *(*lay).lengths.add(r) == 0 {
                    if tests_key(cr) {
                        Cell::int(0)
                    } else {
                        Cell::NULL
                    }
                } else if match_elem[i] != u32::MAX {
                    if tests_key(cr) {
                        Cell::int(1)
                    } else {
                        let cell =
                            leaf_cell(&*s, &*views.add(cr.leaf as usize), match_elem[i] as usize);
                        if cr.typid == JSONBOID && cell.kind != CellKind::Jsonb {
                            row_cell(s, cr, row_tid)?
                        } else {
                            cell
                        }
                    }
                } else if lost_row[i] {
                    row_cell(s, cr, row_tid)?
                } else if tests_key(cr) {
                    Cell::int(0)
                } else {
                    Cell::NULL
                };
                m = finish_member_cell(s, cr, m, row_tid)?;
                put_cell_or_raise(s, cr, i, &m, &mut raises)?;
            }
        }
        Ok(raises)
    }
}
#[inline]
unsafe fn row_members(c: &CAggCol, views: *const CColView, r: usize) -> u32 {
    unsafe {
        let grp = (*c.member).group;
        if grp < 0 || *(*views.add(grp as usize)).isnull.add(r) {
            0
        } else {
            *(*views.add(grp as usize)).i.add(r) as u32
        }
    }
}
#[inline]
unsafe fn members_before(c: &CAggCol, views: *const CColView, r: usize) -> u32 {
    let mut e = 0u32;
    for i in 0..r {
        e += unsafe { row_members(c, views, i) };
    }
    e
}
pub(crate) unsafe fn fill_member_impl(
    s: *mut CAggScan,
    c: *mut CAggCol,
    views: *const CColView,
    tid: *const u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
) -> Result<*mut u64, SiftError> {
    unsafe {
        let cr = &mut *c;
        cr.valid.fill(0);
        let mem = &*cr.member;
        let raises = if mem.group >= 0 && !mem.length {
            fill_map_member(s, c, views, tid, off, n, mask)?
        } else {
            let mut r_mask = ptr::null_mut();
            let nu = n.max(0) as usize;
            let nw = nu.div_ceil(64).min(VEC_WORDS);
            for w in 0..nw {
                let mut bits = *mask.add(w);
                while bits != 0 {
                    let i = w * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if i >= nu {
                        break;
                    }
                    let row_tid = if tid.is_null() {
                        0
                    } else {
                        *tid.add((off as usize) + i)
                    };
                    let m = member_cell(s, cr, views, (off as usize) + i, 0, 0, row_tid)?;
                    put_cell_or_raise(s, cr, i, &m, &mut r_mask)?;
                }
            }
            r_mask
        };
        let vtype = if cr.typid == TEXTOID {
            SVEC_STRVIEW
        } else if cr.cls == SAGG_C_F64 {
            SVEC_F64
        } else if cr.typid == JSONBOID {
            SVEC_DATUM
        } else {
            SVEC_I64
        };
        cr.vec = CSiftVec {
            data: cr.vec.data,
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
        };
        Ok(raises)
    }
}
unsafe fn member_cell_at_row(
    s: *mut CAggScan,
    c: &CAggCol,
    views: *const CColView,
    tid: *const u64,
    r: c_int,
) -> Result<Cell, SiftError> {
    unsafe {
        let ru = r as usize;
        let row_tid = if tid.is_null() { 0 } else { *tid.add(ru) };
        member_cell(
            s,
            c,
            views,
            ru,
            members_before(c, views, ru),
            row_members(c, views, ru),
            row_tid,
        )
    }
}
pub(crate) unsafe fn member_raise_impl(
    s: *mut CAggScan,
    c: *const CAggCol,
    views: *const CColView,
    tid: *const u64,
    r: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let cr = &*c;
        let m = member_cell_at_row(s, cr, views, tid, r)?;
        if (*cr.member).length {
            call_eb(|eb| sf_json_array_length_raise(m.pay, m.plen, (*s).batch_cx, eb))
        } else if m.kind == CellKind::Float {
            call_eb(|eb| sf_json_float_int_raise(cr.typid, m.f, eb))
        } else {
            call_eb(|eb| {
                sf_json_exception_raise(cr.typid, cr.jsonb_cast, m.pay, m.plen, (*s).batch_cx, eb);
            })
        }
    }
}
pub(crate) unsafe fn member_raise_expr_impl(
    s: *mut CAggScan,
    c: *const CAggCol,
    views: *const CColView,
    tid: *const u64,
    r: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let cr = &*c;
        let m = member_cell_at_row(s, cr, views, tid, r)?;
        if (*cr.member).length && m.kind == CellKind::Jsonb {
            return call_eb(|eb| mem_jb_make_array_length_expr(m.pay, m.plen, (*s).batch_cx, eb));
        }
        Ok(ptr::null_mut())
    }
}
