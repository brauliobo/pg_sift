use crate::abi::src::ScanKeyDataC;
use crate::abi::ws::{
    BT_EQUAL_STRATEGY, COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SCV_CODE, SCV_I32, SCV_I64,
    SIFT_F1_MAX_TYPE_TESTS, SIFT_SRC_JT_ALL, SIFT_SRC_JT_NONE, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SK_ISNULL,
    SK_SEARCHARRAY, SSP_RANGE_LIST, SiftF1ScanC, SiftF1TypeTestC, SiftStarPushC, collation_is_det_try,
    jsonb_key_leaf_try, rd_layout_try, shape_qual_try, star_attr_pushes_try,
    text_datum_cstring_try, text_datum_slice_try, zone_bind_quals, zone_compile_quals_try, zone_fold_run_try,
    zone_scan_arms_try, zone_scankey_quals_try, zone_table_quals,
};
use crate::common::{host_out, invariant_err};
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::SiftSrcLayoutC;
use crate::store_run::sift_f1_att_leaf;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftAggStarRun;
use sift_abi::pg::TEXTOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftAggSpec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, mcxt_current};
use sift_pg_base::zero::FromZeros;
const MAX_ZONE_PUSHES: usize = SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
pub unsafe extern "C" fn sift_f1_spec_scan(
    scan: *const SiftF1ScanC,
    spec: *const sift_abi::handles::SiftAggSpec,
) -> SiftF1ScanC {
    unsafe {
        let mut out: SiftF1ScanC = if scan.is_null() { FromZeros::new_zeroed() } else { *scan };
        let sp = &*spec.cast::<CSiftAggSpec>();
        out.tid_range = sp.tid_range;
        out.tid_lo = sp.tid_lo;
        out.tid_hi = sp.tid_hi;
        out
    }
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
pub(crate) unsafe extern "C" fn sift_rs_f1_zone_bind_quals(
    _heap: *mut HostRel,
    q: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
) {
    unsafe { zone_bind_quals(q.cast(), econtext) };
}
pub(crate) unsafe fn sift_rs_f1_zone_compile_quals(
    heap: *mut HostRel,
    indexqual: *mut sift_abi::PgList,
    _jsonqual: *mut sift_abi::PgList,
    cx: McxtRef<'_>,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = zone_compile_quals_try(heap, indexqual.cast(), cx.as_ptr())?.cast();
            Ok(())
        })
    }
}
unsafe fn str_key(
    cx: McxtRef<'_>,
    lay: &SiftSrcLayoutC,
    k: &ScanKeyDataC,
    out: &mut SiftSrcPruneC,
) -> Result<bool, SiftError> {
    unsafe {
        let (sk_flags, sk_attno, sk_strategy, sk_subtype, sk_collation, sk_arg) =
            (k.sk_flags, k.sk_attno, k.sk_strategy, k.sk_subtype, k.sk_collation, k.sk_argument);
        let Some(lr) = sift_f1_att_leaf(lay, c_int::from(sk_attno)).as_ref() else {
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
        let mut nulls = ptr::null_mut();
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
            let (sptr, slen) = text_datum_slice_try(val)?;
            let idx = out.nvals as usize;
            strs[idx].v = sptr as usize;
            strs[idx].len = slen;
            out.nvals += 1;
        }
        Ok(out.nvals > 0)
    }
}
pub(crate) unsafe fn f1_key_scan_impl(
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
        let lay = &*rd_layout_try(&crate::leaf::reader_vtables::sift_f1_idx_reader, index.as_ptr())?;
        let indexoid = crate::col::pg_prim::sift_cpg_rel_oid(index.as_ptr());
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
                let name = text_datum_cstring_try(sk_arg)?;
                let leaf = jsonb_key_leaf_try(indexoid, sk_attno, name)?;
                scan.types[scan.ntypes as usize] =
                    SiftF1TypeTestC { leaf, types: SIFT_SRC_JT_ALL & !SIFT_SRC_JT_NONE, key: true, rootless: false };
            }
            scan.ntypes += 1;
        }
        if let Some(sp) = spec.filter(|_| nprune > 0) {
            for q in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sp.vqual.cast()).take(nprune) {
                if host_out(false, |output, err| {
                    shape_qual_try(index.as_ptr(), lay, q, &mut prunes[used], output, err)
                })? {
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
unsafe fn star_prunes(
    cx: McxtRef<'_>,
    lay: &SiftSrcLayoutC,
    star: &SiftAggStarRun,
    out: &mut [SiftSrcPruneC],
) -> Result<usize, SiftError> {
    unsafe {
        let mut att = [0; MAX_ZONE_PUSHES];
        let mut pushes: [SiftStarPushC; MAX_ZONE_PUSHES] = FromZeros::new_zeroed();
        let np = star_attr_pushes_try(ptr::from_ref(star).cast(), att.as_mut_ptr(), pushes.as_mut_ptr())?;
        let mut used = 0;
        for (&attr, push) in att[..np as usize].iter().zip(&pushes) {
            if attr <= 0 || push.kind != SSP_RANGE_LIST as i32 {
                continue;
            }
            let Some(leaf) = sift_f1_att_leaf(lay, attr).as_ref() else { continue };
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_zone_scan_table(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    rel: *mut HostRel,
    quals: *const sift_abi::PgList,
    snap: *mut sift_abi::HostSnap,
    nskip: c_int,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        if nskip != 0 {
            let relid = crate::col::pg_prim::sift_cpg_rel_oid(rel);
            return Err(invariant_err(format!(
                "Format 1 has no device parts to leave out of the scan of table {relid}"
            )));
        }
        let (clauses, estate) = zone_table_quals(quals.cast());
        zone_fold_run_try(
            spec,
            g,
            rel.cast(),
            true,
            clauses,
            estate,
            stats,
            star,
            snap,
            ptr::null(),
            next_chunk,
            chunk_arg,
        )?;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_zone_scan_run(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    index: *mut HostRel,
    keys: *const sift_pg_base::sys::pg::ScanKeyData,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    nskip: c_int,
    router: *const c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        if nskip != 0 || !router.is_null() {
            let relid = crate::col::pg_prim::sift_cpg_rel_oid(index);
            return Err(invariant_err(format!(
                "Format 1 has no device parts or scope summaries to scan index {relid} by"
            )));
        }
        let scan = f1_key_scan_impl(
            &*index,
            opt_slice(keys.cast(), nkeys.max(0) as usize),
            spec.cast::<CSiftAggSpec>().as_ref(),
            star.cast::<SiftAggStarRun>().as_ref(),
        )?;
        let quals = zone_scankey_quals_try(index, keys, nkeys)?;
        zone_fold_run_try(
            spec,
            g,
            index.cast(),
            false,
            quals,
            ptr::null_mut(),
            stats,
            star,
            snap,
            &scan,
            next_chunk,
            chunk_arg,
        )?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_zone_scan_arms(
    cohort: *mut sift_abi::handles::SiftAggFuseCohort,
    arms: *const sift_abi::handles::SiftAggScanArm,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *const sift_pg_base::sys::pg::ScanKeyData,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
) -> Result<(), SiftError> {
    unsafe {
        let scan: SiftF1ScanC = if !index.is_null() {
            f1_key_scan_impl(&*index, opt_slice(keys.cast(), nkeys.max(0) as usize), None, None)?
        } else {
            FromZeros::new_zeroed()
        };
        zone_scan_arms_try(cohort, arms, heap, index, keys, nkeys, snap, &scan)
    }
}
