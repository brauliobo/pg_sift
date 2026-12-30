use crate::scan::chunk_filter::{SiftF2CfiltApplyResArgs, sift_f2_cfilt_apply_res};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::abi::consts::SIFT_CFILT_WORDS;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::leaf;
pub unsafe fn sift_rs_map_month_day_pair(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    indexes: *mut sift_abi::PgList,
    rows: f64,
    veto_io: *mut *mut sift_abi::PgList,
    cover_share_out: *mut f64,
    out: *mut u32,
) -> Result<(), SiftError> {
    unsafe { *out = 0 };
    if rows <= 0.0 || spec.is_null() {
        return Ok(());
    }
    let spec_ref = unsafe {
        &*spec.cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec>()
    };
    let base_idx = if spec_ref.is_table {
        ptr::null_mut()
    } else {
        base
    };
    let spec_m = spec.cast_mut();
    let mut rd = leaf::preaggregate::AggSpecRangeDays::new(
        root.cast(),
        rel.cast(),
        heap.cast(),
        base_idx.cast(),
        spec_m.cast(),
    );
    pg_try(|eb| unsafe { rd.call(eb) })?;
    let (full_days, window_days) = (rd.cost0, rd.cost1);
    if !rd.flag0
        || window_days <= 0.0
        || full_days <= 0.0
        || full_days >= window_days
        || full_days <= (window_days - full_days)
    {
        return Ok(());
    }
    let group_leaf = unsafe { (&*spec_ref.ext).elem.group_leaf };
    let mut month_oid = 0u32;
    let mut day_oid = 0u32;
    for ix in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(indexes.cast()) } {
        if month_oid != 0 && day_oid != 0 {
            break;
        }
        let mut ix_a = leaf::primitives::IndexOpen::default();
        let ix_oid = unsafe { core::ptr::read_unaligned(ix.cast::<u32>().add(1)) };
        ix_a.oid1 = ix_oid;
        ix_a.index0 = 1; // AccessShareLock
        pg_try(|eb| unsafe { ix_a.call(eb) })?;
        let idx_rel = ix_a.arg0;
        let mut da = leaf::preaggregate::AggDerivedPreaggCatalogDef::new(
            heap.cast(),
            idx_rel.cast(),
            base.cast(),
        );
        let da_res = pg_try(|eb| unsafe { da.call(eb) });
        let def = da.arg0;
        let mut cl = leaf::primitives::IndexClose::new(1, idx_rel.cast());
        let _ = pg_try(|eb| unsafe { cl.call(eb) });
        da_res?;
        if !def.is_null() {
            let def_r = unsafe { &*def.cast::<crate::preagg::core::abi::CSiftPreaggIndexSpec>() };
            if def_r.plan.ncubes > 0
                && def_r.lookup_decl.is_null()
                && def_r.group_leaf == group_leaf
            {
                let mut ma = leaf::preaggregate::PreaggPlanIsMonthOnly::new(def.cast());
                let _ = pg_try(|eb| unsafe { ma.call(eb) });
                if month_oid == 0 && ma.flag0 {
                    month_oid = ix_oid;
                } else if day_oid == 0 && !ma.flag0 {
                    day_oid = ix_oid;
                }
            }
        }
    }
    if month_oid == 0 || day_oid == 0 {
        return Ok(());
    }
    if !veto_io.is_null() && unsafe { !(*veto_io).is_null() } {
        let vl = unsafe { *veto_io };
        for check_oid in [month_oid, day_oid] {
            let mut va = leaf::preaggregate::PreaggVetoReason::new(check_oid, vl.cast());
            let _ = pg_try(|eb| unsafe { va.call(eb) });
            if !va.arg0.is_null()
                && unsafe { core::ffi::CStr::from_ptr(va.arg0.cast::<c_char>()).to_bytes() }
                    == b"cube_cost_exceeds_raw"
            {
                return Ok(());
            }
        }
        let mut kept: *mut c_void = ptr::null_mut();
        for entry in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(vl.cast()) } {
            let mut iv = leaf::primitives::IntVal::new(
                unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(entry.cast()) }
                    .next()
                    .unwrap_or(ptr::null_mut())
                    .cast(),
            );
            let _ = pg_try(|eb| unsafe { iv.call(eb) });
            let oid = iv.index0 as u32;
            if oid == month_oid || oid == day_oid {
                continue;
            }
            let mut ap = leaf::primitives::Lappend::new(kept.cast(), entry);
            pg_try(|eb| unsafe { ap.call(eb) })?;
            kept = ap.arg0.cast();
        }
        unsafe { *veto_io = kept.cast() };
    }
    if !cover_share_out.is_null() {
        unsafe { *cover_share_out = full_days / window_days };
    }
    unsafe { *out = month_oid };
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_load_cols(
    ctx: *mut c_void,
    _g: u32,
    cols: *const c_int,
    ncols: c_int,
) -> u64 {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    let n = ncols.max(0) as usize;
    let cols_sl = unsafe { opt_slice(cols, n) };
    let mut stack = [0i32; 64];
    let mut heap_v = Vec::new();
    let chunks_ptr = if n <= stack.len() {
        for (slot, &col) in stack.iter_mut().zip(cols_sl.iter()) {
            *slot = col + 1;
        }
        stack.as_mut_ptr()
    } else {
        heap_v.extend(cols_sl.iter().map(|&col| col + 1));
        heap_v.as_mut_ptr()
    };
    let ld = unsafe {
        leaf::preaggregate::LazyGranuleLoad::new(
            ga.arg0.cast(),
            ga.arg2,
            chunks_ptr.cast(),
            ncols,
        )
        .query()
    };
    let bytes = ld.value0;
    let _nb = unsafe { leaf::preaggregate::Grans::new(ctx.cast(), bytes).query() };
    bytes
}
use sift_pg_f2_storage::storage::abi::granule::CChunkRef;
#[inline]
unsafe fn gran_chunk_ref(rec: *const u8, idx: usize) -> CChunkRef {
    unsafe { ptr::read_unaligned(rec.add(16).cast::<CChunkRef>().add(idx)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_load_whole(
    ctx: *mut c_void,
    _g: u32,
    dense: bool,
    bytes: *mut u64,
) -> bool {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    let rel = ga.arg0;
    let scan = ga.arg1;
    let lg = ga.arg2;
    let decided: *const bool = ga.arg6.cast();
    let rec: *const u8 = ga.arg7.cast();
    let loaded: *const bool = ga.arg8.cast();
    let lg_base = ga.value0;
    let prefix_len = ga.value1 as u32;
    let n = ga.index0.max(0) as usize;
    let sv = unsafe { leaf::preaggregate::Opaque::new(scan.cast()).query() };
    let preds: *const SiftColPred = sv.arg5.cast();
    let preds_sl = unsafe { opt_slice(preds, n) };
    let decided_sl = unsafe { opt_slice(decided, n) };
    let mut first = u64::MAX;
    let mut last = 0u64;
    let mut want = Vec::with_capacity(n);
    let pay_sz = SIFT_PAGE_PAYLOAD as u64;
    for (k, pred) in preds_sl.iter().enumerate() {
        let c = pred.col + 1;
        let cu = c as usize;
        if decided_sl.get(k).copied().unwrap_or(false)
            || unsafe { opt_slice(loaded, cu + 1).get(cu).copied().unwrap_or(false) }
        {
            continue;
        }
        want.push(c);
        let cref = unsafe { gran_chunk_ref(rec, c as usize) };
        let end = u64::from(cref.off) + u64::from(cref.len);
        let from = u64::from(cref.off.max(prefix_len));
        if from < end {
            first = first.min((lg_base + from) / pay_sz);
            last = last.max((lg_base + end - 1) / pay_sz);
        }
    }
    if want.is_empty() || (!dense && first != u64::MAX && last - first > 1) {
        return false;
    }
    let ld = unsafe {
        leaf::preaggregate::LazyGranuleLoad::new(
            rel.cast(),
            lg,
            want.as_mut_ptr().cast(),
            want.len() as c_int,
        )
        .query()
    };
    unsafe { *bytes = ld.value0 };
    let _nb = unsafe { leaf::preaggregate::Grans::new(ctx.cast(), ld.value0).query() };
    true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_runnable(ctx: *mut c_void, _g: u32, slot: c_int) -> bool {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    let s = slot as usize;
    unsafe {
        !opt_slice(ga.arg6.cast::<bool>(), s + 1)
            .get(s)
            .copied()
            .unwrap_or(false)
            && !opt_slice(ga.arg5.cast::<bool>(), s + 1)
                .get(s)
                .copied()
                .unwrap_or(false)
            && opt_slice(ga.arg9.cast::<bool>(), s + 1)
                .get(s)
                .copied()
                .unwrap_or(false)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_eval(
    ctx: *mut c_void,
    _g: u32,
    slot: c_int,
    nrows: u32,
    active: *mut u64,
    nactive: *mut u32,
) -> bool {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    let decided: *mut bool = ga.arg6.cast();
    let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
    let mut recheck = [0u64; SIFT_CFILT_WORDS + 2];
    let ev = unsafe {
        leaf::preaggregate::GranuleFilterCompressedLiveEx::new(
            1,
            slot,
            ctx.cast(),
            active.cast(),
            mask.as_mut_ptr().cast(),
            recheck.as_mut_ptr().cast(),
        )
        .query()
    };
    if !unsafe {
        sift_f2_cfilt_apply_res(SiftF2CfiltApplyResArgs {
            res: ev.oid0,
            mask: mask.as_mut_ptr(),
            recheck: recheck.as_ptr(),
            has_recheck: ev.flag0,
            nrows,
            active,
            nactive,
            decided: decided.add(slot as usize),
        })
    } {
        return false;
    }
    unsafe { leaf::preaggregate::CountCompressed::default().query() };
    true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_chunk_len(ctx: *mut c_void, _g: u32, col: c_int) -> u32 {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    unsafe { gran_chunk_ref(ga.arg7.cast::<u8>(), (col + 1) as usize).len }
}
