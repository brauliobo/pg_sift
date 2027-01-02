use crate::abi::src::ScanKeyDataC;
use crate::abi::ws::{
    BT_EQUAL_STRATEGY, COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SCV_CODE, SCV_I32, SCV_I64,
    SIFT_F1_MAX_TYPE_TESTS, SIFT_SRC_JT_ALL, SIFT_SRC_JT_NONE, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SK_ISNULL,
    SK_SEARCHARRAY, SSP_RANGE_LIST, SiftF1ScanC, SiftF1TypeTestC, SiftStarPushC, collation_is_det_try, rd_layout_try,
};
use crate::common::invariant_err;
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::SiftSrcLayoutC;
use crate::leaf::pg;
use crate::store_run::shape::shape_prune;
use crate::store_run::sift_f1_att_leaf;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::SiftAggStarRun;
use sift_abi::pg::TEXTOID;
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftAggSpec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef, mcxt_current};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::Node;
const MAX_ZONE_PUSHES: usize = SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_spec_scan(scan: Option<&SiftF1ScanC>, spec: &sift_abi::handles::SiftAggSpec) -> SiftF1ScanC {
    let mut out: SiftF1ScanC = scan.copied().unwrap_or_else(FromZeros::new_zeroed);
    let sp = unsafe { &*ptr::from_ref(spec).cast::<CSiftAggSpec>() };
    out.tid_range = sp.tid_range;
    out.tid_lo = sp.tid_lo;
    out.tid_hi = sp.tid_hi;
    out
}
pub(crate) extern "C" fn sift_rs_f1_zone_quals_keys(
    _q: *const c_void,
    _keys: *mut *mut sift_pg_base::sys::pg::ScanKeyData,
    _nkeys: *mut c_int,
) -> bool {
    false
}
pub extern "C" fn sift_rs_f1_dict_has_dict32(_relid: u32, _is_table: bool, _att: c_int) -> bool {
    false
}
pub(crate) extern "C" fn sift_rs_f1_zone_bind_quals(
    _heap: Option<&HostRel>,
    q: Option<PgRef<'_, c_void>>,
    econtext: Option<PgRef<'_, sift_abi::PgExprContext>>,
) {
    let q = q.map_or(ptr::null_mut(), PgRef::as_ptr);
    let econtext = econtext.map_or(ptr::null_mut(), PgRef::as_ptr);
    unsafe { pg::ecxt_estate(q.cast(), econtext) };
}
fn str_key(
    cx: McxtRef<'_>,
    lay: &SiftSrcLayoutC,
    k: &ScanKeyDataC,
    out: &mut SiftSrcPruneC,
) -> Result<bool, SiftError> {
    unsafe {
        let (sk_flags, sk_attno, sk_strategy, sk_subtype, sk_collation, sk_arg) =
            (k.sk_flags, k.sk_attno, k.sk_strategy, k.sk_subtype, k.sk_collation, k.sk_argument);
        let Some(lr) = sift_f1_att_leaf(lay, c_int::from(sk_attno)) else {
            return Ok(false);
        };
        if lr.vtype != SCV_CODE
            || lr.wide
            || lr.lossy
            || lr.astext
            || lr.parent >= 0
            || !lr.path.is_null()
            || sk_strategy != BT_EQUAL_STRATEGY as u16
            || sk_subtype != TEXTOID
            || (sk_flags & SK_ISNULL as i32) != 0
            || sk_collation == 0
        {
            return Ok(false);
        }
        let is_det = collation_is_det_try(sk_collation)?;
        if !is_det {
            return Ok(false);
        }
        let mut one = sk_arg;
        let mut vals: *mut usize = &mut one;
        let mut nulls: *mut bool = ptr::null_mut();
        let mut n: c_int = 1;
        if (sk_flags & SK_SEARCHARRAY as i32) != 0 {
            let data = sift_pg_base::pg::planner::array_values(sk_arg)?;
            (vals, nulls, n) = (data.values, data.nulls, data.count);
        }
        let nn = n.max(0) as usize;
        let strs = cx.alloc_zeroed_slice::<SiftColValueC>(nn.max(1))?;
        *out = SiftSrcPruneC { leaf: lr.id, strs: strs.as_mut_ptr(), ..Default::default() };
        let vals_sl = opt_slice(vals, nn);
        let nulls_sl = opt_slice(nulls, nn);
        for (i, &val) in vals_sl.iter().enumerate() {
            if nulls_sl.get(i).copied().unwrap_or(false) {
                continue;
            }
            let text = pg::datum_get_text_pp(val as u64)?;
            let idx = out.nvals as usize;
            strs[idx].v = text.0 as usize;
            strs[idx].len = text.1 as u32;
            out.nvals += 1;
        }
        Ok(out.nvals > 0)
    }
}
pub(crate) fn f1_key_scan_impl(
    index: &HostRel,
    keys: &[ScanKeyDataC],
    spec: Option<&CSiftAggSpec>,
    star: Option<&SiftAggStarRun>,
) -> Result<SiftF1ScanC, SiftError> {
    unsafe {
        let cx = McxtRef::from_raw(mcxt_current());
        let nprune = spec.map_or(0, |sp| sp.vqual_prune_n.max(0) as usize);
        let prunes = cx.alloc_zeroed_slice::<SiftSrcPruneC>(keys.len() + nprune + MAX_ZONE_PUSHES + 1)?;
        let mut scan = SiftF1ScanC::new_zeroed();
        let lay = &*rd_layout_try(crate::store_run::F1Reader::Index, index)?.as_ptr();
        let indexoid = index.oid();
        let mut used = 0;
        for k in keys {
            let (sk_attno, sk_strategy, sk_arg) = (k.sk_attno, k.sk_strategy, k.sk_argument);
            if sk_strategy != COL_STRAT_JSONB_TYPE && sk_strategy != COL_STRAT_JSONB_EXISTS {
                if str_key(cx, lay, k, &mut prunes[used])? {
                    used += 1;
                }
                continue;
            }
            if (scan.ntypes as usize) >= SIFT_F1_MAX_TYPE_TESTS {
                return Err(invariant_err(format!(
                    "an aggregate scan of index {indexoid} tests the JSON types of more than {SIFT_F1_MAX_TYPE_TESTS} keys"
                )));
            }
            if sk_strategy == COL_STRAT_JSONB_TYPE {
                let arg = sk_arg as i64;
                scan.types[scan.ntypes as usize] = SiftF1TypeTestC {
                    leaf: (arg >> 16) as c_int,
                    types: ((arg & 0xFFFF) as u32) >> 1,
                    key: false,
                    rootless: false,
                };
            } else {
                let name = pg::text_datum_get_cstring(sk_arg as u64)? as *mut core::ffi::c_char;
                let leaf = pg::key_leaf(u64::from(indexoid), i64::from(sk_attno), name.cast())? as i64 as c_int;
                scan.types[scan.ntypes as usize] =
                    SiftF1TypeTestC { leaf, types: SIFT_SRC_JT_ALL & !SIFT_SRC_JT_NONE, key: true, rootless: false };
            }
            scan.ntypes += 1;
        }
        if let Some(sp) = spec.filter(|_| nprune > 0) {
            for q in PgListRef::<Node>::from_raw(sp.vqual.cast()).iter().flatten().take(nprune) {
                if let Some(prune) = shape_prune(index, lay, q)? {
                    prunes[used] = prune;
                    used += 1;
                }
            }
        }
        if let Some(star) = star {
            used += star_prunes(cx, lay, star, &mut prunes[used..])?;
        }
        scan.prunes = prunes.as_mut_ptr();
        scan.nprunes = used as c_int;
        Ok(scan)
    }
}
fn star_prunes(
    cx: McxtRef<'_>,
    lay: &SiftSrcLayoutC,
    star: &SiftAggStarRun,
    out: &mut [SiftSrcPruneC],
) -> Result<usize, SiftError> {
    unsafe {
        let mut att = [0; MAX_ZONE_PUSHES];
        let mut pushes: [SiftStarPushC; MAX_ZONE_PUSHES] = FromZeros::new_zeroed();
        let (atts, out_pushes) = (att.as_mut_ptr().cast(), pushes.as_mut_ptr().cast());
        let np = pg::agg_star_attr_pushes(ptr::from_ref(star).cast(), atts, out_pushes)? as i64 as c_int;
        let mut used = 0;
        for (&attr, push) in att[..np as usize].iter().zip(&pushes) {
            if attr <= 0 || push.kind != SSP_RANGE_LIST as i32 {
                continue;
            }
            let Some(leaf) = sift_f1_att_leaf(lay, attr) else { continue };
            if leaf.wide || !matches!(leaf.vtype, SCV_I32 | SCV_I64) {
                continue;
            }
            let nr = push.nranges.max(0) as usize;
            let kids = cx.alloc_zeroed_slice::<SiftSrcPruneC>(nr.max(1))?;
            for (kid, range) in kids.iter_mut().zip(opt_slice(push.ranges, nr)) {
                kid.leaf = leaf.id;
                kid.lo = range.lo;
                kid.hi = range.hi;
            }
            out[used] = SiftSrcPruneC { any: true, nkids: push.nranges, kids: kids.as_ptr(), ..Default::default() };
            used += 1;
        }
        Ok(used)
    }
}
pub(crate) fn check_zone_scan(rel: &HostRel, is_table: bool, nskip: c_int, routed: bool) -> Result<(), SiftError> {
    if nskip == 0 && !routed {
        return Ok(());
    }
    let relid = rel.oid();
    Err(invariant_err(if is_table {
        format!("Format 1 has no device parts to leave out of the scan of table {relid}")
    } else {
        format!("Format 1 has no device parts or scope summaries to scan index {relid} by")
    }))
}
