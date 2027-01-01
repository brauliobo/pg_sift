use crate::abi::ws::SiftColWTestC;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::core::ctest::SiftColPredC;
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::SiftSrcLayoutC;
use crate::leaf::pg;
use crate::leaf::predicate_hooks::*;
use crate::leaf::reader_hooks::{index_meta_copy_try, shape_alternatives, shape_test_try};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::Node;
unsafe fn lane_entry(p: &SiftColPredC, out: &mut SiftSrcPruneC) -> Result<bool, SiftError> {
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
                let sl = McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<i64>(n)?;
                for (i, dst) in sl.iter_mut().enumerate() {
                    *dst = (*p.vals.add(i)).v as i64;
                }
                sl.sort_unstable();
                out.lo = sl[0];
                out.hi = sl[n - 1];
                out.nvals = p.nvals;
                out.vals = sl.as_ptr();
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
unsafe fn shape_ways(
    index: &HostRel,
    lay: &SiftSrcLayoutC,
    q: PgRef<'_, Node>,
    ways: &mut Vec<SiftSrcPruneC>,
) -> Result<bool, SiftError> {
    unsafe {
        if {
            let l = sift_pg_base::sys::pg_layout();
            sift_pg_base::pg::ast::node_tag(q.as_ptr().cast()) == l.t_boolexpr
                && sift_pg_base::sys::pg_bool_op(q.as_ptr().cast()) == l.or_expr
        } {
            let args = sift_pg_base::sys::pg_bool_args(q.as_ptr().cast()).cast();
            for arm in PgListRef::<Node>::from_raw(args).iter().flatten() {
                if !shape_ways(index, lay, arm, ways)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let vc = pg::run(|err| pg::raw::col_or_consts(q.as_ptr().cast(), err))?;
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
        let Some(l) = sift_pg_base::pg::pg_try_call(|| crate::store_run::sift_f1_att_leaf(lay, col + 1))? else {
            return Ok(false);
        };
        if l.shape == 0 {
            return Ok(false);
        }
        let def = &index_meta_copy_try(index)?.2[(*l).id as usize];
        let sc = pg::run(|err| {
            pg::raw::col_shape_op(
                ptr::from_ref(def).cast(),
                u64::from(opno),
                index.as_ptr().cast(),
                i64::from(col),
                err,
            )
        })?;
        let shop = sc as i64 as c_int;
        if shop == 0 {
            return Ok(false);
        }
        let cur_cx = sift_cpg_mcxt_current();
        for i in 0..(nvals as usize) {
            let mut t = SiftColWTestC::default();
            shape_test_try(def, vartype, shop, *vals.add(i), sift_pg_base::pg::context(cur_cx), &mut t)?;
            for alternative in shape_alternatives(&t)? {
                let np = alternative.len();
                let ands = McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<SiftSrcPruneC>(np)?;
                let mut k = 0usize;
                for pred in alternative {
                    let mut pr = SiftSrcPruneC::default();
                    if lane_entry(pred, &mut pr)? {
                        ands[k] = pr;
                        k += 1;
                    }
                }
                if k == 0 {
                    return Ok(false);
                }
                let way = if k == 1 {
                    ands[0]
                } else {
                    SiftSrcPruneC {
                        leaf: 0,
                        lo: 0,
                        hi: 0,
                        any: false,
                        nkids: k as c_int,
                        kids: ands.as_ptr(),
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
/// The prune of a shape test over a qualifier, or `None` when the index cannot answer it by shapes.
pub(super) unsafe fn shape_prune(
    index: &HostRel,
    lay: &SiftSrcLayoutC,
    q: PgRef<'_, Node>,
) -> Result<Option<SiftSrcPruneC>, SiftError> {
    unsafe {
        let mut ways = Vec::new();
        if !shape_ways(index, lay, q, &mut ways)? || ways.is_empty() {
            return Ok(None);
        }
        let n = ways.len();
        let kids = McxtRef::from_raw(ptr::null_mut()).alloc_slice(&ways)?;
        Ok(Some(if n == 1 {
            kids[0]
        } else {
            SiftSrcPruneC {
                leaf: 0,
                lo: 0,
                hi: 0,
                any: true,
                nkids: n as c_int,
                kids: kids.as_ptr(),
                nvals: 0,
                vals: ptr::null(),
                nulltest: 0,
                strs: ptr::null_mut(),
            }
        }))
    }
}
