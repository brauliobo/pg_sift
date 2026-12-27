//! Rust PG leaf wrappers from `f1_pg_store_ops.c`
//! (part 2: member/elem, reader ops, par, zone, shape_qual, store_ops execution).

use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::abi::ws::{
    SiftAggBatchC, SiftColWTestC, SiftF1RangeC, SiftF1RelC, SiftF1ScanC, SiftF1TypeTestC,
    SiftSrcBoundC, SiftSrcUnitC, SiftStarPushC,
};
use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_palloc};
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::leaf::reader_hooks::{colw_alts_try, index_meta_copy_try, shape_test_try};

use crate::leaf::predicate_hooks::*;

pub(crate) unsafe fn lane_entry_rs(
    p: &SiftColPredC,
    out: &mut SiftSrcPruneC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let v = if p.nvals > 0 { (*p.vals).v as i64 } else { 0 };
        *out = SiftSrcPruneC {
            leaf: p.col,
            lo: i64::MIN,
            hi: i64::MAX,
            any: false,
            nkids: 0,
            kids: ptr::null(),
            nvals: 0,
            vals: ptr::null(),
            nulltest: 0,
            strs: ptr::null_mut(),
        };
        match p.op as u32 {
            SIFT_COL_CMP_LE => {
                out.hi = v;
                Ok(true)
            }
            SIFT_COL_CMP_GE => {
                out.lo = v;
                Ok(true)
            }
            SIFT_COL_CMP_LT => match v.checked_sub(1) {
                Some(hi) => {
                    out.hi = hi;
                    Ok(true)
                }
                None => Ok(false),
            },
            SIFT_COL_CMP_GT => match v.checked_add(1) {
                Some(lo) => {
                    out.lo = lo;
                    Ok(true)
                }
                None => Ok(false),
            },
            SIFT_COL_CMP_EQ => {
                out.lo = v;
                out.hi = v;
                Ok(true)
            }
            SIFT_COL_CMP_IN => {
                let n = p.nvals.max(0) as usize;
                if n == 0 {
                    return Ok(false);
                }
                let mut raw = ptr::null_mut();
                let st =
                    sift_cpg_palloc(ptr::null_mut(), n * size_of::<i64>(), false, &mut raw, err);
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                let set = raw.cast::<i64>();
                let sl = core::slice::from_raw_parts_mut(set, n);
                for (i, dst) in sl.iter_mut().enumerate() {
                    *dst = (*p.vals.add(i)).v as i64;
                }
                sl.sort_unstable();
                out.lo = sl[0];
                out.hi = sl[n - 1];
                out.nvals = p.nvals;
                out.vals = set;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

pub(crate) unsafe fn shape_ways_rs(
    index: *mut HostRel,
    lay: *const SiftSrcLayoutC,
    q: *const c_void,
    ways: &mut Vec<SiftSrcPruneC>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if pg::is_orclause(q.cast_mut()) != 0 {
            let args = { pg::args(q.cast_mut()) as *const c_void };
            let len = list_length(args.cast());
            for i in 0..len {
                let arm = list_nth(args.cast(), i);
                if !shape_ways_rs(index, lay, arm, ways, err)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let (st, vc) = pg::raw::col_or_consts(q.cast_mut(), err);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let v_ptr = vc.0 as usize;
        let opno = vc.1 as u32;
        let vals = vc.2.cast::<usize>();
        let nvals = vc.3 as c_int;
        let varattno = vc.4 as i16;
        let vartype = vc.5 as u32;
        if v_ptr == 0 || nvals <= 0 {
            return Ok(false);
        }
        let (_, nq) = crate::leaf::helpers::index_attribute(index, 0);
        let indnatts = nq.6 as c_int;
        let mut col = -1;
        for i in 0..indnatts {
            let (_, kq) = crate::leaf::helpers::index_attribute(index, i64::from(i));
            let key_att = kq.1 as i16;
            if key_att == varattno {
                col = i;
                break;
            }
        }
        if col < 0 {
            return Ok(false);
        }
        let (st, lc) = pg::raw::f1_att_leaf(lay.cast_mut().cast(), i64::from(col + 1), err);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let l = lc as *const SiftSrcLeafC;
        if l.is_null() || (*l).shape == 0 {
            return Ok(false);
        }
        let (mut heapoid, mut natts, mut ncols) = (0u32, 0, 0);
        let (mut cols_ptr, mut tupdesc) = (ptr::null(), ptr::null());
        let st = index_meta_copy_try(
            index,
            &mut heapoid,
            &mut natts,
            &mut ncols,
            &mut cols_ptr,
            &mut tupdesc,
            err,
        );
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let def = cols_ptr.add((*l).id as usize);
        let (st, sc) = pg::raw::col_shape_op(
            def.cast_mut().cast(),
            u64::from(opno),
            index.cast(),
            i64::from(col),
            err,
        );
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let shop = sc as i64 as c_int;
        if shop == 0 {
            return Ok(false);
        }
        let cur_cx = sift_cpg_mcxt_current();
        for i in 0..(nvals as usize) {
            let mut t: SiftColWTestC = core::mem::zeroed();
            let st = shape_test_try(def, vartype, shop, *vals.add(i), cur_cx, &mut t, err);
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let mut alt = [ptr::null::<SiftColPredC>(); 2];
            let mut npred = [0; 2];
            let mut nalt = 0;
            let st = colw_alts_try(&t, alt.as_mut_ptr(), npred.as_mut_ptr(), &mut nalt, err);
            if st != SiftStatus::Ok {
                return Err(st);
            }
            for a in 0..(nalt.max(0) as usize) {
                let np = npred[a].max(0) as usize;
                let ands = crate::leaf::helpers::cpg_palloc_typed::<SiftSrcPruneC>(
                    ptr::null_mut(),
                    np,
                    false,
                    err,
                )?;
                let mut k = 0usize;
                for j in 0..np {
                    let mut pr: SiftSrcPruneC = core::mem::zeroed();
                    if lane_entry_rs(&*alt[a].add(j), &mut pr, err)? {
                        *ands.add(k) = pr;
                        k += 1;
                    }
                }
                if k == 0 {
                    return Ok(false);
                }
                let way = if k == 1 {
                    *ands
                } else {
                    SiftSrcPruneC {
                        leaf: 0,
                        lo: 0,
                        hi: 0,
                        any: false,
                        nkids: k as c_int,
                        kids: ands,
                        nvals: 0,
                        vals: ptr::null(),
                        nulltest: 0,
                        strs: ptr::null_mut(),
                    }
                };
                ways.push(way);
            }
        }
        Ok(true)
    }
}

pub(crate) unsafe fn shape_qual_try(
    index: *mut HostRel,
    lay: *const SiftSrcLayoutC,
    q: *const c_void,
    out: *mut SiftSrcPruneC,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ways = Vec::new();
    match unsafe { shape_ways_rs(index, lay, q, &mut ways, err) } {
        Err(st) => st,
        Ok(false) => {
            unsafe { *ok = false };
            SiftStatus::Ok
        }
        Ok(true) if ways.is_empty() => {
            unsafe { *ok = false };
            SiftStatus::Ok
        }
        Ok(true) => {
            let n = ways.len();
            let mut raw = ptr::null_mut();
            crate::try_status!(unsafe {
                sift_cpg_palloc(
                    ptr::null_mut(),
                    n * size_of::<SiftSrcPruneC>(),
                    false,
                    &mut raw,
                    err,
                )
            });
            let kids = raw.cast::<SiftSrcPruneC>();
            unsafe {
                ptr::copy_nonoverlapping(ways.as_ptr(), kids, n);
                *out = if n == 1 {
                    *kids
                } else {
                    SiftSrcPruneC {
                        leaf: 0,
                        lo: 0,
                        hi: 0,
                        any: true,
                        nkids: n as c_int,
                        kids,
                        nvals: 0,
                        vals: ptr::null(),
                        nulltest: 0,
                        strs: ptr::null_mut(),
                    }
                };
                *ok = true;
            }
            SiftStatus::Ok
        }
    }
}

pub(crate) unsafe fn star_attr_pushes_try(
    star: *const c_void,
    att: *mut c_int,
    push: *mut SiftStarPushC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::agg_star_attr_pushes(star.cast_mut(), att.cast(), push.cast()) }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn expr_type_try(
    e: *const c_void,
    base_out: &mut u32,
    typmod_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::expr_type_info(e.cast_mut(), err) };
    if st == SiftStatus::Ok {
        unsafe {
            *base_out = c.0 as u32;
            *typmod_out = c.1 as i32;
        }
    }
    st
}

#[inline]
pub(crate) unsafe fn expr_var_attno(e: *const c_void) -> i16 {
    unsafe { pg::varattno(e.cast_mut()) as i64 as i16 }
}

pub(crate) fn get_base_type_try(typid: u32) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::get_base_type(u64::from(typid)) }?;
    Ok(c as u32)
}

pub(crate) fn get_typtype_try(typid: u32) -> Result<c_char, sift_host::SiftError> {
    let c = unsafe { pg::get_typtype(u64::from(typid)) }?;
    Ok(c as u8 as c_char)
}

pub(crate) unsafe fn get_typlenbyval_try(
    typid: u32,
    typlen: *mut i16,
    typbyval: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::get_typlenbyval(u64::from(typid), typlen.cast(), typbyval.cast()) }
}

pub(crate) fn get_attname_try(relid: u32, attno: i16) -> Result<*mut c_char, sift_host::SiftError> {
    let c = unsafe { pg::get_attname(u64::from(relid), i64::from(attno)) }?;
    Ok(c as *mut c_char)
}

pub(crate) fn att_opfamily_try(typid: u32) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::default_btree_opclass(u64::from(typid)) }?;
    Ok(c as u32)
}

pub(crate) unsafe fn f1_owns_rel_try(
    relid: u32,
    is_table: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::get_rel_relkind(u64::from(relid), is_table, err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c != 0) }
}

pub(crate) unsafe fn f1_rel_open_try(
    relid: u32,
    is_table: bool,
    out: *mut SiftF1RelC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::f1_rel_close(false, out.cast(), u64::from(relid), is_table) }.map(|_| ())
}

pub(crate) unsafe fn f1_rel_close_try(r: *const SiftF1RelC, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::f1_rel_close(true, r.cast_mut().cast(), 0, false, err) }.0
}

pub(crate) unsafe fn table_relation_size_try(
    heap: *mut HostRel,
) -> Result<u64, sift_host::SiftError> {
    let c = unsafe { pg::table_relation_size(heap) }?;
    Ok(c)
}

pub(crate) unsafe fn f1_found_leaf_try(
    rel: *mut HostRel,
    lay: *const SiftSrcLayoutC,
    attno: c_int,
) -> Result<*const SiftSrcLeafC, sift_host::SiftError> {
    let c = unsafe { pg::f1_found_leaf(rel, lay.cast_mut().cast(), i64::from(attno)) }?;
    Ok(c as *const SiftSrcLeafC)
}

pub(crate) unsafe fn delta_open_try(
    s: *mut c_void,
    range: *const SiftF1RangeC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::delta_open(s, range.cast_mut().cast()) }
}

pub(crate) unsafe fn delta_next_try(s: *mut c_void) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::delta_next(s) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn delta_changes_try(
    s: *mut c_void,
    sb: u32,
) -> Result<*mut u64, sift_host::SiftError> {
    let c = unsafe { pg::delta_changes(s, u64::from(sb)) }?;
    Ok(c as *mut u64)
}

pub(crate) unsafe fn delta_close_try(s: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe { pg::delta_close(s) }
}

pub(crate) unsafe fn cube_offer_try(
    cube: *const c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::offer(cube.cast_mut(), rd.cast_mut(), src, unit.cast_mut().cast()) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn src_bridge_unit_try(s: *mut c_void) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::f1_src_bridge_unit(s) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn src_filter_key_try(
    s: *mut c_void,
    t: *const SiftF1TypeTestC,
    bits: *mut u64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::f1_src_filter_key(s, t.cast_mut().cast(), bits.cast(), err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c != 0) }
}

pub(crate) unsafe fn src_filter_types_try(
    s: *mut c_void,
    l: *const SiftSrcLeafC,
    types: u32,
    bits: *mut u64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe {
        pg::raw::f1_src_filter_types(s, l.cast_mut().cast(), u64::from(types), bits.cast(), err)
    };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c != 0) }
}

pub(crate) unsafe fn src_text_pass_try(s: *mut c_void) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::f1_src_text_pass(s) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn src_read_types_try(
    s: *mut c_void,
    i: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::f1_src_read_types(s, i64::from(i)) }
}

pub(crate) unsafe fn src_read_presence_try(
    s: *mut c_void,
    i: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::f1_src_read_presence(s, i64::from(i)) }
}

pub(crate) unsafe fn src_put_num_match_try(
    s: *mut c_void,
    i: c_int,
    r: u32,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::f1_src_put_num_match(s, i64::from(i), u64::from(r), i64::from(n)) }
}

pub(crate) unsafe fn src_put_f8_int_try(
    s: *mut c_void,
    i: c_int,
    n: c_int,
    f: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::f1_src_put_f8_int(s, i64::from(i), i64::from(n), f, err).0 }
}

pub(crate) fn numeric_datum_try(
    scale: c_int,
    val: i64,
    is_nan: bool,
) -> Result<usize, sift_host::SiftError> {
    let c = unsafe { pg::col_nan_numeric(is_nan, i64::from(scale), val) }?;
    Ok(c as usize)
}

pub(crate) unsafe fn cstring_to_text_datum_try(
    p: *const c_char,
    len: u32,
) -> Result<usize, sift_host::SiftError> {
    let c = unsafe { pg::cstring_to_text_with_len(p.cast_mut().cast(), u64::from(len)) }?;
    Ok(c as usize)
}

#[inline]
pub(crate) fn f4_datum(d: f64) -> usize {
    let b: u32 = if !d.is_nan() {
        (d as f32).to_bits()
    } else {
        let w = d.to_bits();
        let mut bits = (((w >> 63) as u32) << 31) | 0x7F80_0000 | (((w >> 29) as u32) & 0x7F_FFFF);
        if (bits & 0x7F_FFFF) == 0 {
            bits |= 0x40_0000;
        }
        bits
    };
    b as usize
}

#[inline]
pub(crate) fn f8_datum(f: f64) -> usize {
    f.to_bits() as usize
}

#[inline]
pub(crate) unsafe fn agg_in_vec_fill(s: *mut c_void, i: c_int, n: u16) {
    unsafe { pg::agg_in_vec(s, i64::from(i), u64::from(n)) };
}

pub(crate) unsafe fn src_fill_docs_try(
    s: *mut c_void,
    out: *const SiftAggBatchC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::f1_src_fill_docs(s, out.cast_mut().cast()) }
}

pub(crate) unsafe fn vexpr_filter_try(
    s: *mut c_void,
    out: *mut SiftAggBatchC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::agg_vexpr_cover(s, out.cast()) }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn src_tid_narrow_try(
    s: *mut c_void,
    out: *mut SiftAggBatchC,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::f1_src_tid_narrow(s, out.cast()) }?;
    Ok(c != 0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn src_fetch_row_try(
    s: *mut c_void,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let call = pg::raw::f1_src_fetch_row(
            s,
            tag,
            i64::from(n),
            values.cast(),
            attnos.cast_mut().cast(),
            isnull.cast(),
            err,
        );
        cpg_out(call, ok, |c| c != 0)
    }
}

pub(crate) unsafe fn f1_close_pg_try(s: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe { pg::source_close(s) }
}

pub(crate) unsafe fn src_open_pre_try(
    s: *mut c_void,
    bridge: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::f1_src_bridge_begin(s, bridge.cast_mut()) }
}

pub(crate) unsafe fn src_open_mid_try(
    s: *mut c_void,
    quals: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::agg_vexpr_dup(s, quals.cast_mut()) }.map(|_| ())
}

pub(crate) unsafe fn src_open_post_try(
    s: *mut c_void,
    scan: *const SiftF1ScanC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::source_bind(s, scan.cast_mut().cast()) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn open_reader_key_range_try(
    index: *mut HostRel,
    bounds: *const SiftSrcBoundC,
    nbound: c_int,
    s: *const c_void,
    keys_out: *mut SiftKeyRangeC,
    has_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut k = SrcKeysC {
        s: s.cast(),
        bound: bounds,
        nbound,
    };
    let call = unsafe {
        pg::raw::reader_col_key_range_by(index.cast(), (&raw mut k).cast(), keys_out.cast(), err)
    };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, has_out, |c| c != 0) }
}

#[inline]
pub(crate) unsafe fn f1_init_source_base(s: *mut c_void) {
    unsafe { pg::base(s) };
}

#[inline]
pub(crate) unsafe fn f1_open_estate(
    estate: *const sift_abi::PgExecutorState,
    cx_out: *mut *mut HostMemCtx,
    snap_out: *mut *mut sift_abi::HostSnap,
) {
    let q = unsafe { pg::es_snapshot(estate.cast_mut()) };
    unsafe {
        *cx_out = q.0.cast();
        *snap_out = q.1;
    }
}

#[inline]
pub(crate) unsafe fn store_ops_register() {
    unsafe { pg::store_ops_register() };
}
