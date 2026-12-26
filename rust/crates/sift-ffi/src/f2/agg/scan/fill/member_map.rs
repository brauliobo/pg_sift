//! Rust migration of `src/col/f2/agg/member.c` (part 2):
//! map-member layout caching, `fill_map_member`, `fill_member_impl`, and member raise helpers.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_C_F64, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_vec::{VEC_LEN, VEC_WORDS};

use super::member::{
    Cell, CellKind, cut_cell, finish_member_cell, leaf_cell, member_cell, put_cell, row_cell,
    sift_f2_agg_dict_resolve_cached, tests_key,
};
use super::pg_scan_host::{
    sift_f2agg_mcxt_create, sift_host_pg_mcxt_reset, sift_pg_mem_jb_op, sift_pg_sf_batch_op,
    sift_pg_sf_json_op, sift_pg_sf_stat_op,
};
use super::{CAggCol, CAggScan, CSiftF2Batch, SIFT_AGG_MAX_MAP_LAYOUTS, mark_raise_bit};
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2e_f2agg_ffi::agg_source_batch::member_match_rust;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_f2_gp_ffi::granule_vec_ffi::layout::sift_array_layout_runs;
use crate::r3_f2as_ffi::err_failed;

const SIFT_EL_MAP_ELEM_VALUE_DECODES: c_int = 5;

unsafe fn map_layout_for(
    s: *mut CAggScan,
    views: *const CColView,
    group_leaf: c_int,
    gran_n: c_int,
    err: *mut SiftErrBuf,
) -> *const CSiftArrayLayout {
    // SAFETY: `s` and `views` are valid for the active granule.
    unsafe {
        let g = &*views.add(group_leaf as usize);
        if (*s).map_lay_views != views {
            if !(*s).map_lay_cx.is_null() {
                let _ = sift_host_pg_mcxt_reset((*s).map_lay_cx, err);
                if err_failed(err) {
                    return ptr::null();
                }
            }
            (*s).map_lay_views = views;
            (*s).map_lay_n = 0;
        }
        for i in 0..((*s).map_lay_n.max(0) as usize) {
            let slot = &(*s).map_lay[i];
            if slot.group_leaf == group_leaf
                && slot.len_ptr == g.i
                && slot.lay.n_parents >= gran_n as u32
            {
                return ptr::addr_of!(slot.lay);
            }
        }
        if (*s).map_lay_cx.is_null() {
            (*s).map_lay_cx =
                sift_f2agg_mcxt_create((*s).cx, c"sift agg map layouts".as_ptr(), err);
            if err_failed(err) {
                return ptr::null();
            }
        }
        let lay_ptr = if ((*s).map_lay_n as usize) < SIFT_AGG_MAX_MAP_LAYOUTS {
            let idx = (*s).map_lay_n as usize;
            (*s).map_lay_n += 1;
            let slot = &mut (*s).map_lay[idx];
            slot.group_leaf = group_leaf;
            slot.len_ptr = g.i;
            ptr::addr_of_mut!(slot.lay)
        } else {
            host_alloc_in(
                (*s).map_lay_cx.cast::<HostMemCtx>(),
                size_of::<CSiftArrayLayout>(),
                8,
                false,
            )
            .cast::<CSiftArrayLayout>()
        };
        if lay_ptr.is_null() {
            return ptr::null();
        }
        let mut isnull_p = g.isnull.cast::<c_char>();
        let _ = sift_pg_mem_jb_op(
            7,
            ptr::null_mut(),
            ptr::null(),
            g.i.cast::<c_char>(),
            gran_n as u32,
            (*s).map_lay_cx,
            ptr::null_mut(),
            &mut isnull_p,
            ptr::null_mut(),
            lay_ptr.cast::<*mut c_void>(),
            err,
        );
        lay_ptr
    }
}

unsafe fn ensure_deferred_leaf(
    b: *const CSiftF2Batch,
    views: *const CColView,
    mut leaf: c_int,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `b` and `views` are valid when non-null.
    unsafe {
        if (*views.add(leaf as usize)).isnull.is_null()
            && !b.is_null()
            && (*b).load_leaves.is_some()
        {
            let _ = sift_pg_sf_batch_op(
                3,
                b.cast_mut().cast(),
                ptr::addr_of_mut!(leaf).cast(),
                ptr::null(),
                1,
                err,
            );
        }
    }
}

#[inline]
unsafe fn put_cell_or_raise(
    s: *mut CAggScan,
    cr: &mut CAggCol,
    i: usize,
    m: &Cell,
    raises: &mut *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s`, `cr`, `m` are valid.
    unsafe {
        if put_cell(s, cr, i, m, err) {
            return true;
        }
        if err_failed(err) {
            return false;
        }
        mark_raise_bit(s, raises, i);
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn fill_map_member(
    s: *mut CAggScan,
    c: *mut CAggCol,
    views: *const CColView,
    tid: *const u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
    err: *mut SiftErrBuf,
) -> *mut u64 {
    // SAFETY: `s`, `c`, `views`, `mask` satisfy scan invariants.
    unsafe {
        let cr = &mut *c;
        let mem = &*cr.member;
        let b = (*s).cur_batch;
        let gran_n = if !b.is_null() { (*b).n } else { off + n };
        let g = &*views.add(mem.group as usize);
        let lay = map_layout_for(s, views, mem.group, gran_n, err);
        if err_failed(err) || lay.is_null() {
            return ptr::null_mut();
        }
        let mut runs = [[0u32; 2]; 64];
        let nruns = sift_array_layout_runs(lay.cast(), mask, off, n, runs.as_mut_ptr(), 64);
        let mut match_elem = [0u32; VEC_LEN];
        let mut lost_row = [false; VEC_LEN];
        let mut match_u16 = [0u16; VEC_LEN];
        let mut raises: *mut u64 = ptr::null_mut();

        if nruns > 0 {
            ensure_deferred_leaf(b, views, mem.key, err);
            if err_failed(err) {
                return ptr::null_mut();
            }
            let k = &*views.add(mem.key as usize);
            let mut target_code = u32::MAX;
            if !k.dcode.is_null() && !k.dict.is_null() {
                target_code = sift_f2_agg_dict_resolve_cached(
                    ptr::addr_of_mut!(cr.member_dict).cast(),
                    ptr::addr_of_mut!(cr.member_dict_gen),
                    ptr::addr_of_mut!(cr.member_code),
                    k.dict.cast(),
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
                    let _ = sift_pg_sf_batch_op(
                        4,
                        b.cast_mut().cast(),
                        match_u16.as_mut_ptr().cast(),
                        (nmatched as usize) as *const c_void,
                        cr.leaf,
                        err,
                    );
                    if err_failed(err) {
                        return ptr::null_mut();
                    }
                    sift_pg_sf_stat_op(0, SIFT_EL_MAP_ELEM_VALUE_DECODES, nmatched as u64, 0);
                } else {
                    ensure_deferred_leaf(b, views, cr.leaf, err);
                    if err_failed(err) {
                        return ptr::null_mut();
                    }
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
                    cut_cell(s, cr, g, r, row_tid, err)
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
                            row_cell(s, cr, row_tid, err)
                        } else {
                            cell
                        }
                    }
                } else if lost_row[i] {
                    row_cell(s, cr, row_tid, err)
                } else if tests_key(cr) {
                    Cell::int(0)
                } else {
                    Cell::NULL
                };
                if err_failed(err) {
                    return ptr::null_mut();
                }
                m = finish_member_cell(s, cr, m, row_tid, err);
                if err_failed(err) {
                    return ptr::null_mut();
                }
                if !put_cell_or_raise(s, cr, i, &m, &mut raises, err) {
                    return ptr::null_mut();
                }
            }
        }
        raises
    }
}

#[inline]
unsafe fn row_members(c: &CAggCol, views: *const CColView, r: usize) -> u32 {
    // SAFETY: `c.member` and `views` are valid.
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
        // SAFETY: `i < r` within granule view bounds.
        e += unsafe { row_members(c, views, i) };
    }
    e
}

/// Fills a member column slice (`sift_f2_agg_fill_member`).
///
/// # Safety
/// All pointers must satisfy `AggScan` batch invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn fill_member_impl(
    s: *mut CAggScan,
    c: *mut CAggCol,
    views: *const CColView,
    tid: *const u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
    err: *mut SiftErrBuf,
) -> *mut u64 {
    // SAFETY: caller guarantees valid `s`, `c`, `views`, `mask`.
    unsafe {
        let cr = &mut *c;
        cr.valid.fill(0);
        let mem = &*cr.member;
        let mut raises = if mem.group >= 0 && !mem.length {
            fill_map_member(s, c, views, tid, off, n, mask, err)
        } else {
            let mut r_mask: *mut u64 = ptr::null_mut();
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
                    let m = member_cell(s, cr, views, (off as usize) + i, 0, 0, row_tid, err);
                    if err_failed(err) {
                        return ptr::null_mut();
                    }
                    if !put_cell_or_raise(s, cr, i, &m, &mut r_mask, err) {
                        return ptr::null_mut();
                    }
                }
            }
            r_mask
        };
        if err_failed(err) {
            return ptr::null_mut();
        }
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
        if err_failed(err) {
            raises = ptr::null_mut();
        }
        raises
    }
}

unsafe fn member_cell_at_row(
    s: *mut CAggScan,
    c: *const CAggCol,
    views: *const CColView,
    tid: *const u64,
    r: c_int,
    err: *mut SiftErrBuf,
) -> Cell {
    // SAFETY: caller guarantees valid `s`, `c`, `views`.
    unsafe {
        let cr = &*c;
        let ru = r as usize;
        let row_tid = if tid.is_null() { 0 } else { *tid.add(ru) };
        member_cell(
            s,
            cr,
            views,
            ru,
            members_before(cr, views, ru),
            row_members(cr, views, ru),
            row_tid,
            err,
        )
    }
}

/// Raises PostgreSQL's exact cast error for member row `r` (`sift_f2_agg_member_raise`).
///
/// # Safety
/// All pointers must be valid for row `r`.
pub(crate) unsafe fn member_raise_impl(
    s: *mut CAggScan,
    c: *const CAggCol,
    views: *const CColView,
    tid: *const u64,
    r: c_int,
    err: *mut SiftErrBuf,
) {
    // SAFETY: caller guarantees valid `s`, `c`, `views`.
    unsafe {
        let cr = &*c;
        let m = member_cell_at_row(s, c, views, tid, r, err);
        if err_failed(err) {
            return;
        }
        let op = if (*cr.member).length {
            5
        } else if m.kind == CellKind::Float {
            6
        } else {
            4
        };
        let _ = sift_pg_sf_json_op(
            op,
            cr.typid,
            cr.jsonb_cast,
            cr.cls,
            m.pay,
            m.plen,
            m.f,
            (*s).batch_cx,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
    }
}

/// Builds a lazy-raising `Expr*` for member row `r` (`sift_f2_agg_member_raise_expr`).
///
/// # Safety
/// All pointers must be valid for row `r`.
pub(crate) unsafe fn member_raise_expr_impl(
    s: *mut CAggScan,
    c: *const CAggCol,
    views: *const CColView,
    tid: *const u64,
    r: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: caller guarantees valid `s`, `c`, `views`.
    unsafe {
        let cr = &*c;
        let m = member_cell_at_row(s, c, views, tid, r, err);
        if err_failed(err) {
            return ptr::null_mut();
        }
        if (*cr.member).length && m.kind == CellKind::Jsonb {
            let mut expr_out = ptr::null_mut();
            let _ = sift_pg_mem_jb_op(
                4,
                ptr::null_mut(),
                ptr::null(),
                m.pay,
                m.plen,
                (*s).batch_cx,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut expr_out,
                err,
            );
            return expr_out;
        }
        ptr::null_mut()
    }
}
