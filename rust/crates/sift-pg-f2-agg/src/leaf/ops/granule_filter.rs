use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::scan::chunk_filter::sift_f2_cfilt_apply_res;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::leaf::A_REL_OPEN_CLOSE;
use sift_pg_f2_storage::storage::leaf::F2AggLeafArgs;
use sift_pg_f2_storage::storage::leaf::call_a;
use sift_pg_f2_storage::storage::leaf::pg_list_len;
use sift_pg_f2_storage::storage::leaf::pg_list_nth;

use sift_pg_f2_storage::storage::abi::consts::SIFT_CFILT_WORDS;

// ---- Migrated `sift_agg_map_month_day_pair` & `sift_preagg_plan_layout_preds_ok` ----

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_map_month_day_pair(
    root: *mut c_void,
    rel: *mut HostRel,
    heap: *mut HostRel,
    base: *mut c_void,
    spec: *const c_void,
    indexes: *mut c_void,
    rows: f64,
    veto_io: *mut *mut c_void,
    cover_share_out: *mut f64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = 0 };
    if rows <= 0.0 || spec.is_null() {
        return SiftStatus::Ok;
    }
    // `spec->is_table` is in SiftAggSpec; read via spec_is_table or check base_idx.
    let spec_ref = unsafe {
        &*spec.cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec>()
    };
    let base_idx = if spec_ref.is_table {
        ptr::null_mut()
    } else {
        base
    };
    let mut rd = leaf::preaggregate::AggSpecRangeDays::new(
        root,
        rel.cast(),
        heap.cast(),
        base_idx,
        spec.cast_mut(),
    );
    let st = unsafe { rd.call(err) };
    sift_pg_base::try_status!(st);
    let (full_days, window_days) = (rd.cost0, rd.cost1);
    if !rd.flag0
        || window_days <= 0.0
        || full_days <= 0.0
        || full_days >= window_days
        || full_days <= (window_days - full_days)
    {
        return SiftStatus::Ok;
    }
    let group_leaf = unsafe {
        let ext = spec_ref.ext;
        (*ext).elem.group_leaf
    };
    let mut month_oid = 0u32;
    let mut day_oid = 0u32;
    let nix = unsafe { pg_list_len(indexes.cast()) };
    for i in 0..nix {
        if month_oid != 0 && day_oid != 0 {
            break;
        }
        let ix = unsafe { pg_list_nth(indexes.cast(), i) };
        let mut ix_a = F2AggLeafArgs::default();
        // `IndexOptInfo.indexoid` via leaf_a or preagg_proj; open directly by reading IndexOptInfo.
        // `NodeTag` (4 bytes) + `indexoid` (Oid, 4 bytes) -> offset 4.
        let ix_oid = unsafe { *ix.cast::<u32>().add(1) };
        ix_a.w[0] = 1;
        ix_a.w[1] = ix_oid;
        ix_a.s[0] = 1; // AccessShareLock
        let st = unsafe { call_a(A_REL_OPEN_CLOSE, &mut ix_a, err) };
        sift_pg_base::try_status!(st);
        let idx_rel = ix_a.p[0];
        let mut da =
            leaf::preaggregate::AggDerivedPreaggCatalogDef::new(heap.cast(), idx_rel, base);
        let st = unsafe { da.call(err) };
        let def = da.arg0;
        let mut cl = leaf::primitives::IndexClose::new(1, idx_rel);
        unsafe { cl.call(err) };
        sift_pg_base::try_status!(st);
        if !def.is_null() {
            let def_r = unsafe { &*def.cast::<crate::preagg::core::abi::CSiftPreaggIndexSpec>() };
            if def_r.plan.ncubes > 0
                && def_r.lookup_decl.is_null()
                && def_r.group_leaf == group_leaf
            {
                let mut ma = leaf::preaggregate::PreaggPlanIsMonthOnly::new(def);
                unsafe { ma.call(err) };
                if month_oid == 0 && ma.flag0 {
                    month_oid = ix_oid;
                } else if day_oid == 0 && !ma.flag0 {
                    day_oid = ix_oid;
                }
            }
        }
    }
    if month_oid == 0 || day_oid == 0 {
        return SiftStatus::Ok;
    }
    if !veto_io.is_null() && unsafe { !(*veto_io).is_null() } {
        let vl = unsafe { *veto_io };
        for check_oid in [month_oid, day_oid] {
            let mut va = leaf::preaggregate::PreaggVetoReason::new(check_oid, vl);
            unsafe { va.call(err) };
            if !va.arg0.is_null()
                && unsafe { core::ffi::CStr::from_ptr(va.arg0.cast::<c_char>()).to_bytes() }
                    == b"cube_cost_exceeds_raw"
            {
                return SiftStatus::Ok;
            }
        }
        let mut kept: *mut c_void = ptr::null_mut();
        let n = unsafe { pg_list_len(vl.cast()) };
        for i in 0..n {
            let entry = unsafe { pg_list_nth(vl.cast(), i) };
            let mut iv = leaf::primitives::IntVal::new(unsafe { pg_list_nth(entry.cast(), 0) });
            unsafe { iv.call(err) };
            let oid = iv.index0 as u32;
            if oid == month_oid || oid == day_oid {
                continue;
            }
            let mut ap = leaf::primitives::Lappend::new(kept, entry);
            let st = unsafe { ap.call(err) };
            if st != SiftStatus::Ok {
                return st;
            }
            kept = ap.arg0;
        }
        unsafe { *veto_io = kept };
    }
    // SAFETY: caller guarantees `cover_share_out` is writable when non-null.
    unsafe {
        sift_pg_base::guard::write_opt(cover_share_out, full_days / window_days);
        *out = month_oid;
    }
    SiftStatus::Ok
}

// ---- GranuleFilter callbacks migrated from `f2_agg_pg_f2e.c` ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_load_cols(
    ctx: *mut c_void,
    _g: u32,
    cols: *const c_int,
    ncols: c_int,
) -> u64 {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    let mut stack = [0i32; 64];
    let mut heap_v = Vec::new();
    let chunks_ptr = if (ncols as usize) <= stack.len() {
        for i in 0..ncols.max(0) as usize {
            stack[i] = unsafe { *cols.add(i) } + 1;
        }
        stack.as_ptr()
    } else {
        heap_v.resize(ncols as usize, 0);
        for i in 0..ncols as usize {
            heap_v[i] = unsafe { *cols.add(i) } + 1;
        }
        heap_v.as_ptr()
    };
    let ld = unsafe {
        leaf::preaggregate::LazyGranuleLoad::new(
            ga.arg0,
            ga.arg2,
            chunks_ptr.cast_mut().cast(),
            ncols,
        )
        .query()
    };
    let bytes = ld.value0;
    let _nb = unsafe { leaf::preaggregate::Grans::new(ctx, bytes).query() };
    bytes
}

use sift_pg_f2_storage::storage::abi::granule::CChunkRef;

#[inline]
unsafe fn gran_chunk_ref(rec: *const u8, idx: usize) -> CChunkRef {
    // `offsetof(SiftGranuleHeader, chunks) == 16`, `sizeof(SiftChunkRef) == 16`.
    unsafe { *rec.add(16).cast::<CChunkRef>().add(idx) }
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

    let sv = unsafe { leaf::preaggregate::Opaque::new(scan).query() };
    let preds: *const SiftColPred = sv.arg5.cast();
    let mut first = u64::MAX;
    let mut last = 0u64;
    let mut want = Vec::with_capacity(n);
    let pay_sz = SIFT_PAGE_PAYLOAD as u64;
    for k in 0..n {
        let c = unsafe { (*preds.add(k)).col } + 1;
        if unsafe { *decided.add(k) || *loaded.add(c as usize) } {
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
            rel,
            lg,
            want.as_ptr().cast_mut().cast(),
            want.len() as c_int,
        )
        .query()
    };
    unsafe { *bytes = ld.value0 };
    let _nb = unsafe { leaf::preaggregate::Grans::new(ctx, ld.value0).query() };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_runnable(ctx: *mut c_void, _g: u32, slot: c_int) -> bool {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    let s = slot as usize;
    unsafe {
        !*ga.arg6.cast::<bool>().add(s)
            && !*ga.arg5.cast::<bool>().add(s)
            && *ga.arg9.cast::<bool>().add(s)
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ga = leaf::preaggregate::Rel::new(ctx).query();
        let decided: *mut bool = ga.arg6.cast();
        let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut recheck = [0u64; SIFT_CFILT_WORDS + 2];
        let ev = leaf::preaggregate::GranuleFilterCompressedLiveEx::new(
            1,
            slot,
            ctx,
            active.cast(),
            mask.as_mut_ptr().cast(),
            recheck.as_mut_ptr().cast(),
        )
        .query();
        if !sift_f2_cfilt_apply_res(
            ev.oid0,
            mask.as_mut_ptr(),
            recheck.as_ptr(),
            ev.flag0,
            nrows,
            active,
            nactive,
            decided.add(slot as usize),
        ) {
            return false;
        }
        let _st = sift_pg_f2_storage::storage::leaf::qb(105, 1, 3, &[ctx]);
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_gf_chunk_len(ctx: *mut c_void, _g: u32, col: c_int) -> u32 {
    let ga = unsafe { leaf::preaggregate::Rel::new(ctx).query() };
    unsafe { gran_chunk_ref(ga.arg7.cast::<u8>(), (col + 1) as usize).len }
}
