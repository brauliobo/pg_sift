use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    SiftAggBatchC, SiftColWTestC, SiftF1RelC, SiftF1ScanC, SiftF1TypeTestC, SiftSrcBoundC, SiftSrcUnitC, SiftStarPushC,
};
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::leaf::pg;
use crate::leaf::predicate_hooks::*;
use crate::leaf::reader_hooks::{index_meta_copy_try, shape_alternatives, shape_test_try};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) unsafe fn lane_entry_rs(p: &SiftColPredC, out: &mut SiftSrcPruneC) -> Result<bool, SiftError> {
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
                let set = crate::leaf::helpers::cpg_palloc_typed::<i64>(
                    sift_pg_base::pg::context(ptr::null_mut()),
                    n,
                    false,
                )?;
                let sl = crate::guard::opt_slice_mut(set, n);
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
    index: &HostRel,
    lay: *const SiftSrcLayoutC,
    q: *const c_void,
    ways: &mut Vec<SiftSrcPruneC>,
) -> Result<bool, SiftError> {
    unsafe {
        if {
            let l = sift_pg_base::sys::pg_layout();
            sift_pg_base::pg::ast::node_tag(q.cast()) == l.t_boolexpr
                && sift_pg_base::sys::pg_bool_op(q.cast()) == l.or_expr
        } {
            let args = sift_pg_base::sys::pg_bool_args(q.cast()) as *const u8;
            for arm in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(args.cast()) {
                if !shape_ways_rs(index, lay, arm, ways)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let vc = pg::run(|err| pg::raw::col_or_consts(q.cast(), err))?;
        let (v_ptr, opno) = (vc.0 as usize, vc.1 as u32);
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
        let Some(l) = sift_pg_base::pg::pg_try_call(|| crate::store_run::sift_f1_att_leaf(&*lay, col + 1))? else {
            return Ok(false);
        };
        if l.shape == 0 {
            return Ok(false);
        }
        let cols_ptr = index_meta_copy_try(index)?.3;
        let def = cols_ptr.add((*l).id as usize);
        let sc = pg::run(|err| {
            pg::raw::col_shape_op(def.cast(), u64::from(opno), index.as_ptr().cast(), i64::from(col), err)
        })?;
        let shop = sc as i64 as c_int;
        if shop == 0 {
            return Ok(false);
        }
        let cur_cx = sift_cpg_mcxt_current();
        for i in 0..(nvals as usize) {
            let mut t = SiftColWTestC::default();
            sift_pg_base::host_result!(shape_test_try(
                def,
                vartype,
                shop,
                *vals.add(i),
                sift_pg_base::pg::context(cur_cx),
                &mut t
            ))?;
            for alternative in shape_alternatives(&t)? {
                let np = alternative.len();
                let ands = crate::leaf::helpers::cpg_palloc_typed::<SiftSrcPruneC>(
                    sift_pg_base::pg::context(ptr::null_mut()),
                    np,
                    false,
                )?;
                let mut k = 0usize;
                for pred in alternative {
                    let mut pr = SiftSrcPruneC::default();
                    if lane_entry_rs(pred, &mut pr)? {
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
    index: &HostRel,
    lay: *const SiftSrcLayoutC,
    q: *const c_void,
    out: *mut SiftSrcPruneC,
    ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut ways = Vec::new();
            if !shape_ways_rs(index, lay, q, &mut ways)? || ways.is_empty() {
                *ok = false;
                return Ok(());
            }
            let n = ways.len();
            let kids = crate::leaf::helpers::cpg_palloc_typed::<SiftSrcPruneC>(
                sift_pg_base::pg::context(ptr::null_mut()),
                n,
                false,
            )?;
            sift_pg_base::guard::copy_opt(ways.as_ptr(), kids, n);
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
            Ok(())
        })
    }
}
pub(crate) unsafe fn star_attr_pushes_try(
    star: *const c_void,
    att: *mut c_int,
    push: *mut SiftStarPushC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::agg_star_attr_pushes(star.cast(), att.cast(), push.cast()) }?;
    Ok(c as i64 as c_int)
}
pub(crate) unsafe fn expr_type_try(e: *const c_void) -> Result<(u32, i32), SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::expr_type_info(e.cast(), err) })?;
    Ok((c.0 as u32, c.1 as i32))
}
#[inline]
pub(crate) unsafe fn expr_var_attno(e: *const c_void) -> i16 {
    unsafe { sift_pg_base::pg::ast::var_info(e.cast()).map_or(0, |v| v.varattno) as i64 as i16 }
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
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::get_typlenbyval(typid, typlen, typbyval)) }
}
pub(crate) fn get_attname_try(relid: u32, attno: i16) -> Result<*mut c_char, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::abi::pg_sys::get_attname(relid, attno, false)) }
}
pub(crate) fn att_opfamily_try(typid: u32) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::default_btree_opclass(u64::from(typid)) }?;
    Ok(c as u32)
}
pub(crate) unsafe fn f1_owns_rel_try(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    Ok(pg::run(|err| unsafe { pg::raw::get_rel_relkind(u64::from(relid), is_table, err) })? != 0)
}
pub(crate) unsafe fn f1_rel_open_try(relid: u32, is_table: bool, out: *mut SiftF1RelC) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| out.write(crate::store::eng::sift_f1_rel_open(relid, is_table))) }
}
pub(crate) unsafe fn f1_rel_close_try(r: *const SiftF1RelC) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::eng::sift_f1_rel_close(r)) }
}
pub(crate) unsafe fn table_relation_size_try(heap: &HostRel) -> Result<u64, sift_host::SiftError> {
    let c = unsafe { pg::table_relation_size(heap.as_ptr()) }?;
    Ok(c)
}
pub(crate) unsafe fn f1_found_leaf_try(
    rel: Option<&HostRel>,
    lay: *const SiftSrcLayoutC,
    attno: c_int,
) -> Result<*const SiftSrcLeafC, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::conn::pg::walk::sift_f1_found_leaf(rel.map_or(ptr::null_mut(), HostRel::as_ptr), lay, attno)
        })
    }
}
pub(crate) unsafe fn delta_next_try(s: &mut SiftF1SrcC) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::delta_next(ptr::from_mut(s).cast()) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn delta_changes_try(s: &mut SiftF1SrcC, sb: u32) -> Result<*mut u64, sift_host::SiftError> {
    let c = unsafe { pg::delta_changes(ptr::from_mut(s).cast(), u64::from(sb)) }?;
    Ok(c as *mut u64)
}
pub(crate) use pg::delta_close as delta_close_try;
pub(crate) unsafe fn cube_offer_try(
    cube: *const c_void,
    rd: &crate::leaf::reader_vtables::SiftF1ReaderOpsC,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::offer(cube.cast(), core::ptr::from_ref(rd).cast(), src.cast(), unit.cast()) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn src_bridge_unit_try(s: &mut SiftF1SrcC) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::eng_tbl::sift_f1_src_bridge_unit(s)) }
}
pub(crate) unsafe fn src_filter_key_try(
    s: &mut SiftF1SrcC,
    t: *const SiftF1TypeTestC,
    bits: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mask = sift_pg_base::guard::opt_slice_mut(bits, crate::engine::pg::src_docs::nwords(s.unit.nrow));
            crate::engine::pg::src_jsonb::sift_f1_src_filter_key(s, &*t, mask)
        })
    }
}
pub(crate) unsafe fn src_filter_types_try(
    s: &mut SiftF1SrcC,
    l: *const SiftSrcLeafC,
    types: u32,
    bits: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mask = sift_pg_base::guard::opt_slice_mut(bits, crate::engine::pg::src_docs::nwords(s.unit.nrow));
            crate::engine::pg::src_docs::sift_f1_src_filter_types(s, &*l, types, mask)
        })
    }
}
pub(crate) unsafe fn src_text_pass_try(s: &mut SiftF1SrcC) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_jsonb::sift_f1_src_text_pass(s)) }
}
pub(crate) unsafe fn src_read_types_try(s: &mut SiftF1SrcC, i: c_int) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_docs::sift_f1_src_read_types(s, i)) }
}
pub(crate) unsafe fn src_read_presence_try(s: &mut SiftF1SrcC, i: c_int) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_jsonb::sift_f1_src_read_presence(s, i)) }
}
pub(crate) unsafe fn src_put_num_match_try(
    s: &mut SiftF1SrcC,
    i: c_int,
    r: u32,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_docs::sift_f1_src_put_num_match(Some(s), i, r, n))
    }
}
pub(crate) unsafe fn src_put_f8_int_try(s: &mut SiftF1SrcC, i: c_int, n: c_int, f: f64) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_docs::sift_f1_src_put_f8_int(Some(s), i, n, f)) }
}
pub(crate) fn numeric_datum_try(scale: c_int, val: i64, is_nan: bool) -> Result<usize, sift_host::SiftError> {
    let c = unsafe { pg::col_nan_numeric(is_nan, i64::from(scale), val) }?;
    Ok(c as usize)
}
pub(crate) unsafe fn cstring_to_text_datum_try(p: *const c_char, len: u32) -> Result<usize, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::cstring_to_text_with_len(p, len as i32) as usize)
    }
}
#[inline]
pub(crate) fn f8_datum(f: f64) -> usize {
    f.to_bits() as usize
}
#[inline]
pub(crate) unsafe fn agg_in_vec_fill(s: &mut SiftF1SrcC, i: c_int, n: u16) {
    unsafe { pg::agg_in_vec(ptr::from_mut(s).cast(), i64::from(i), u64::from(n)) };
}
pub(crate) unsafe fn src_fill_docs_try(
    s: &mut SiftF1SrcC,
    out: *const SiftAggBatchC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_docs::sift_f1_src_fill_docs(Some(s), out.as_ref()))
    }
}
pub(crate) unsafe fn vexpr_filter_try(
    s: &mut SiftF1SrcC,
    out: *mut SiftAggBatchC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::agg_vexpr_cover(ptr::from_mut(s).cast(), out.cast()) }?;
    Ok(c as i64 as c_int)
}
pub(crate) unsafe fn src_tid_narrow_try(
    s: &mut SiftF1SrcC,
    out: *mut SiftAggBatchC,
) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_jsonb::sift_f1_src_tid_narrow(s, &mut *out)) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn src_fetch_row_try(
    s: &mut SiftF1SrcC,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    Ok(pg::run(|err| unsafe {
        pg::raw::f1_src_fetch_row(
            ptr::from_mut(s).cast(),
            tag,
            i64::from(n),
            values.cast(),
            attnos.cast(),
            isnull.cast(),
            err,
        )
    })? != 0)
}
pub(crate) use pg::source_close as f1_close_pg_try;
pub(crate) unsafe fn src_open_mid_try(
    s: &mut SiftF1SrcC,
    quals: *const sift_pg_agg_exec::abi::agg::CSiftAggVexpr,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::agg_vexpr_dup(ptr::from_mut(s).cast(), quals.cast()) }.map(|_| ())
}
pub(crate) unsafe fn src_open_post_try(
    s: &mut SiftF1SrcC,
    scan: *const SiftF1ScanC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::source_bind(ptr::from_mut(s).cast(), scan.cast()) }
}
pub(crate) unsafe fn open_reader_key_range_try(
    index: &HostRel,
    bounds: *const SiftSrcBoundC,
    nbound: c_int,
    s: &SiftF1SrcC,
    keys_out: *mut SiftKeyRangeC,
) -> Result<bool, SiftError> {
    unsafe {
        let mut k = SrcKeysC { s, bound: bounds, nbound };
        Ok(pg::run(|err| {
            pg::raw::reader_col_key_range_by(index.as_ptr().cast(), (&raw mut k).cast(), keys_out.cast(), err)
        })? != 0)
    }
}
#[inline]
pub(crate) unsafe fn f1_init_source_base(s: &mut SiftF1SrcC) {
    unsafe { pg::base(ptr::from_mut(s).cast()) };
}
#[inline]
pub(crate) unsafe fn f1_open_estate(
    estate: *const sift_abi::PgExecutorState,
    cx_out: &mut *mut HostMemCtx,
    snap_out: &mut *mut sift_abi::HostSnap,
) {
    unsafe {
        let q = (
            sift_pg_base::sys::pg_estate_query_cxt(estate.cast()),
            sift_pg_base::sys::pg_estate_snapshot(estate.cast()).cast(),
        );
        *cx_out = q.0.cast();
        *snap_out = q.1;
    }
}
#[inline]
pub(crate) unsafe fn store_ops_register() {
    unsafe { pg::store_ops_register() };
}
