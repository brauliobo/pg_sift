use crate::abi::src::{ScanKeyDataC, SiftAggSpecC};
use crate::abi::ws::{
    BT_EQUAL_STRATEGY, COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SCV_CODE, SCV_I32, SCV_I64,
    SIFT_F1_MAX_TYPE_TESTS, SIFT_SRC_JT_ALL, SIFT_SRC_JT_NONE, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS, SK_ISNULL, SK_SEARCHARRAY, SSP_RANGE_LIST, SiftF1ScanC, SiftF1TypeTestC,
    SiftStarPushC, ZoneFoldRunTryArgs, ZoneScanArmsTryArgs, collation_is_det_try,
    deconstruct_text_array_try, f1_idx_reader_ptr, jsonb_key_leaf_try, list_nth, rd_layout_try,
    shape_qual_try, star_attr_pushes_try, text_datum_cstring_try, text_datum_slice_try,
    zone_bind_quals, zone_compile_quals_try, zone_fold_run_try, zone_scan_arms_try,
    zone_scankey_quals_try, zone_table_quals,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{host_out, invariant_err};
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::SiftSrcLayoutC;
use crate::store_run::sift_f1_att_leaf;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::TEXTOID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub unsafe extern "C" fn sift_f1_spec_scan(
    scan: *const SiftF1ScanC,
    spec: *const sift_abi::handles::SiftAggSpec,
) -> SiftF1ScanC {
    unsafe {
        let mut out: SiftF1ScanC = if scan.is_null() {
            core::mem::zeroed()
        } else {
            *scan
        };
        let sp = &*(spec as *const SiftAggSpecC);
        out.tid_range = sp.tid_range;
        out.tid_lo = sp.tid_lo;
        out.tid_hi = sp.tid_hi;
        out
    }
}
pub(crate) extern "C" fn sift_rs_f1_zone_quals_keys(
    _q: *const c_void,
    _keys: *mut *mut sift_abi::handles::ScanKeyData,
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
    unsafe { zone_bind_quals(q, econtext) };
}
pub(crate) unsafe fn sift_rs_f1_zone_compile_quals(
    heap: *mut HostRel,
    indexqual: *mut sift_abi::PgList,
    _jsonqual: *mut sift_abi::PgList,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            zone_compile_quals_try(heap, indexqual.cast(), cx, out, eb)
        })
    }
}
unsafe fn str_key(
    lay: *const SiftSrcLayoutC,
    k: &ScanKeyDataC,
    out: &mut SiftSrcPruneC,
) -> Result<bool, SiftError> {
    unsafe {
        let (sk_flags, sk_attno, sk_strategy, sk_subtype, sk_collation, sk_arg) = (
            k.sk_flags,
            k.sk_attno,
            k.sk_strategy,
            k.sk_subtype,
            k.sk_collation,
            k.sk_argument,
        );
        let l = sift_f1_att_leaf(lay, c_int::from(sk_attno));
        if l.is_null() {
            return Ok(false);
        }
        let lr = &*l;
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
            deconstruct_text_array_try(sk_arg, &mut vals, &mut nulls, &mut n)?;
        }
        let strs = pg_alloc(
            ptr::null_mut(),
            (n.max(1) as usize) * size_of::<SiftColValueC>(),
            8,
            true,
        )? as *mut SiftColValueC;
        *out = core::mem::zeroed();
        out.leaf = lr.id;
        out.strs = strs;
        for i in 0..(n.max(0) as usize) {
            if !nulls.is_null() && *nulls.add(i) {
                continue;
            }
            let mut sptr = ptr::null();
            let slen: u32 = host_out(0, |output, err| {
                text_datum_slice_try(*vals.add(i), &mut sptr, output, err)
            })?;
            let idx = out.nvals as usize;
            let slot = &mut *strs.add(idx);
            slot.v = sptr as usize;
            slot.len = slen;
            out.nvals += 1;
        }
        Ok(out.nvals > 0)
    }
}
pub(crate) unsafe fn f1_key_scan_impl(
    index: *mut HostRel,
    keys: *const ScanKeyDataC,
    nkeys: c_int,
    spec: *const SiftAggSpecC,
) -> Result<SiftF1ScanC, SiftError> {
    unsafe {
        let nprune: c_int = if spec.is_null() {
            0
        } else {
            (*(spec as *const SiftAggSpecC)).vqual_prune_n
        };
        let cap = (nkeys.max(0) as usize)
            + (nprune.max(0) as usize)
            + SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS
            + 1;
        let prunes = pg_alloc(ptr::null_mut(), cap * size_of::<SiftSrcPruneC>(), 8, true)?
            as *mut SiftSrcPruneC;
        let mut scan: SiftF1ScanC = core::mem::zeroed();
        scan.prunes = prunes;
        let lay = rd_layout_try(f1_idx_reader_ptr(), index)?;
        let indexoid = crate::col::pg_prim::sift_cpg_rel_oid(index);
        let key_arr = keys as *const ScanKeyDataC;
        for k in sift_pg_base::guard::opt_slice(key_arr, nkeys.max(0) as usize) {
            let (sk_attno, sk_strategy, sk_arg) = (k.sk_attno, k.sk_strategy, k.sk_argument);
            if sk_strategy != COL_STRAT_JSONB_TYPE && sk_strategy != COL_STRAT_JSONB_EXISTS {
                if str_key(lay, k, &mut *scan.prunes.add(scan.nprunes as usize))? {
                    scan.nprunes += 1;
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
                scan.types[scan.ntypes as usize] = SiftF1TypeTestC {
                    leaf,
                    types: SIFT_SRC_JT_ALL & !SIFT_SRC_JT_NONE,
                    key: true,
                    rootless: false,
                };
            }
            scan.ntypes += 1;
        }
        if nprune > 0 {
            let vqual = { (*(spec as *const SiftAggSpecC)).vqual as *const u8 };
            for i in 0..nprune {
                let q = list_nth(vqual.cast(), i);
                let ok = host_out(false, |output, err| {
                    shape_qual_try(
                        index,
                        lay,
                        q,
                        scan.prunes.add(scan.nprunes as usize),
                        output,
                        err,
                    )
                })?;
                if ok {
                    scan.nprunes += 1;
                }
            }
        }
        Ok(scan)
    }
}
pub unsafe fn sift_rs_f1_key_scan(
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
    spec: *const sift_abi::handles::SiftAggSpec,
    out: *mut SiftF1ScanC,
) -> Result<(), SiftError> {
    let s = unsafe { f1_key_scan_impl(index, keys.cast(), nkeys, spec.cast())? };
    unsafe { *out = s };
    Ok(())
}
pub(crate) unsafe fn f1_star_prunes_impl(
    index: *mut HostRel,
    star: *const c_void,
    scan: &mut SiftF1ScanC,
) -> Result<(), SiftError> {
    unsafe {
        if index.is_null() || star.is_null() {
            return Ok(());
        }
        const MAX_ZONE_PUSHES: usize = SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
        let mut att: [c_int; MAX_ZONE_PUSHES] = [0; MAX_ZONE_PUSHES];
        let mut push: [SiftStarPushC; MAX_ZONE_PUSHES] = core::mem::zeroed();
        let np = star_attr_pushes_try(star, att.as_mut_ptr(), push.as_mut_ptr())?;
        if np == 0 {
            return Ok(());
        }
        let lay = rd_layout_try(f1_idx_reader_ptr(), index)?;
        for i in 0..(np as usize) {
            let l = if att[i] > 0 {
                sift_f1_att_leaf(lay, att[i])
            } else {
                ptr::null()
            };
            if l.is_null() {
                continue;
            }
            let lr = &*l;
            if lr.wide
                || (lr.vtype != SCV_I32 && lr.vtype != SCV_I64)
                || push[i].kind != SSP_RANGE_LIST as i32
            {
                continue;
            }
            let nr = push[i].nranges.max(0) as usize;
            let kids = pg_alloc(
                ptr::null_mut(),
                nr.max(1) * size_of::<SiftSrcPruneC>(),
                8,
                true,
            )? as *mut SiftSrcPruneC;
            for j in 0..nr {
                let r = &*push[i].ranges.add(j);
                (*kids.add(j)).leaf = lr.id;
                (*kids.add(j)).lo = r.lo;
                (*kids.add(j)).hi = r.hi;
            }
            *scan.prunes.add(scan.nprunes as usize) = SiftSrcPruneC {
                leaf: 0,
                lo: 0,
                hi: 0,
                nvals: 0,
                vals: ptr::null(),
                any: true,
                nkids: push[i].nranges,
                kids,
                nulltest: 0,
                strs: ptr::null_mut(),
            };
            scan.nprunes += 1;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f1_star_prunes(
    index: *mut HostRel,
    star: *const c_void,
    scan: *mut SiftF1ScanC,
) -> Result<(), SiftError> {
    unsafe { f1_star_prunes_impl(index, star, &mut *scan) }
}
pub(crate) struct SiftRsF1ZoneScanTableArgs {
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) g: *mut c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) quals: *const sift_abi::PgList,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) nskip: c_int,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) star: *mut c_void,
    pub(crate) next_chunk: *const c_void,
    pub(crate) chunk_arg: *mut c_void,
}
pub(crate) unsafe fn sift_rs_f1_zone_scan_table(
    SiftRsF1ZoneScanTableArgs {
        spec,
        g,
        rel,
        quals,
        snap,
        nskip,
        stats,
        star,
        next_chunk,
        chunk_arg,
    }: SiftRsF1ZoneScanTableArgs,
) -> Result<(), SiftError> {
    unsafe {
        if nskip != 0 {
            let relid = crate::col::pg_prim::sift_cpg_rel_oid(rel);
            return Err(invariant_err(format!(
                "Format 1 has no device parts to leave out of the scan of table {relid}"
            )));
        }
        let mut clauses = ptr::null_mut();
        let mut estate = ptr::null_mut();
        zone_table_quals(quals.cast(), &mut clauses, &mut estate);
        sift_pg_base::guard::call_host(|__err| {
            zone_fold_run_try(ZoneFoldRunTryArgs {
                spec,
                g,
                host: rel.cast(),
                is_table: true,
                quals_list: clauses,
                estate,
                stats,
                star,
                snap,
                keys: ptr::null(),
                next_chunk,
                chunk_arg,
                err: __err,
            })
        })?;
        Ok(())
    }
}
pub(crate) struct SiftRsF1ZoneScanRunArgs {
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) g: *mut c_void,
    pub(crate) index: *mut HostRel,
    pub(crate) keys: *const c_void,
    pub(crate) nkeys: c_int,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) nskip: c_int,
    pub(crate) router: *const c_void,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) star: *mut c_void,
    pub(crate) next_chunk: *const c_void,
    pub(crate) chunk_arg: *mut c_void,
}
pub(crate) unsafe fn sift_rs_f1_zone_scan_run(
    SiftRsF1ZoneScanRunArgs {
        spec,
        g,
        index,
        keys,
        nkeys,
        snap,
        nskip,
        router,
        stats,
        star,
        next_chunk,
        chunk_arg,
    }: SiftRsF1ZoneScanRunArgs,
) -> Result<(), SiftError> {
    unsafe {
        if nskip != 0 || !router.is_null() {
            let relid = crate::col::pg_prim::sift_cpg_rel_oid(index);
            return Err(invariant_err(format!(
                "Format 1 has no device parts or scope summaries to scan index {relid} by"
            )));
        }
        let mut scan = f1_key_scan_impl(index, keys.cast(), nkeys, spec.cast())?;
        f1_star_prunes_impl(index, star, &mut scan)?;
        let quals = zone_scankey_quals_try(index, keys, nkeys)?;
        sift_pg_base::guard::call_host(|__err| {
            zone_fold_run_try(ZoneFoldRunTryArgs {
                spec,
                g,
                host: index.cast(),
                is_table: false,
                quals_list: quals,
                estate: ptr::null_mut(),
                stats,
                star,
                snap,
                keys: &scan,
                next_chunk,
                chunk_arg,
                err: __err,
            })
        })?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_zone_scan_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
) -> Result<(), SiftError> {
    unsafe {
        let scan: SiftF1ScanC = if !index.is_null() {
            f1_key_scan_impl(index, keys.cast(), nkeys, ptr::null())?
        } else {
            core::mem::zeroed()
        };
        zone_scan_arms_try(ZoneScanArmsTryArgs {
            cohort,
            arms,
            heap,
            index,
            keys,
            nkeys,
            snap,
            scan: &scan,
        })
    }
}
