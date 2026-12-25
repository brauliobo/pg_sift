//! Rust implementations of `extract_spec_info`, `op 20 sub 2`, `op 21 sub 10`,
//! and `jpath_shm` (op 10), removing ~185 C LOC from `src/host_pg/f2_store_tier_pg_a.c`.

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::pg_try;
use crate::r3_aex_ffi::agg_abi::{CSiftAggBin, CSiftAggSpec};

use super::types::{
    CSpecColInfo, CSpecPreaggInfo, CStorePgOp, SAGG_SRC_ATTR, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_MEAS, store_op_c,
};

#[repr(C)]
struct CAggScopeRoute {
    summary_oid: u32,
    ord: c_int,
    keys: *mut c_void,
    dim: c_int,
    joined: bool,
    once: bool,
    _pad0: [u8; 2],
    member_col: c_int,
    _pad1: u32,
    share: f64,
}

unsafe extern "C" {
    fn sift_f2_agg_range_prune(relid: u32, vqual: *mut c_void) -> f64;
}

thread_local! {
    static JPATH_SHM: Cell<usize> = const { Cell::new(0) };
    static JPATH_SHM_FAILED: Cell<bool> = const { Cell::new(false) };
}

static JPATH_SHM_SZ: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn jpath_shm_init(ptr: *mut c_void, _arg: *mut c_void) {
    let sz = JPATH_SHM_SZ.load(Ordering::Relaxed);
    if !ptr.is_null() && sz > 0 {
        // SAFETY: `ptr` points to newly created DSM segment of `sz` bytes.
        unsafe { ptr::write_bytes(ptr.cast::<u8>(), 0, sz) };
    }
}

pub(crate) fn dispatch_jpath_shm(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let mut info = CStorePgOp {
        p0: a.p0,
        ..Default::default()
    };
    store_op_c(2, &mut info)?;
    if !info.b0 && !info.b1 {
        let mut p = JPATH_SHM.with(Cell::get);
        let failed = JPATH_SHM_FAILED.with(Cell::get);
        if p == 0 && !failed {
            let sz = a.u0 as usize;
            JPATH_SHM_SZ.store(sz, Ordering::Relaxed);
            let mut fail_flag = false;
            let fp = &raw mut fail_flag;
            let attached = unsafe {
                pg_try(move || {
                    crate::r3_csys_ffi::dsmreg_entry::sift_dsm_attach(
                        c"pg_sift_f2_jpath_1".as_ptr(),
                        sz,
                        jpath_shm_init,
                        fp,
                        c"the Format 2.0 JSONB path summaries".as_ptr(),
                        c"sift.shared_cache_kb".as_ptr(),
                        false,
                    )
                })?
            };
            p = attached as usize;
            JPATH_SHM.with(|c| c.set(p));
            JPATH_SHM_FAILED.with(|c| c.set(fail_flag));
        }
        a.p1 = p as *mut c_void;
    }
    Ok(())
}

fn fill_spec_col(c: &CSiftAggCol, bin: Option<&CSiftAggBin>, kind: u8) -> CSpecColInfo {
    CSpecColInfo {
        attno: c.attno as i16,
        jleaf: c.jleaf as i16,
        src: c.src as u8,
        slot: c.slot as u8,
        kind,
        pad: 0,
        typid: c.typid,
        has_bin: bin.is_some(),
        date_source: bin.is_some_and(|b| b.date_source),
        pad2: [0; 6],
        stride_us: bin.map_or(0, |b| b.stride_us),
        origin: bin.map_or(0, |b| b.origin),
    }
}

pub(crate) fn extract_spec_info_rs(a: &mut CStorePgOp) -> Result<(), SiftError> {
    // SAFETY: `a.p0` is `const SiftAggSpec *`, `a.p1` is writable `CSpecPreaggInfo *`.
    unsafe {
        let sp = &*a.p0.cast::<CSiftAggSpec>();
        let o = &mut *a.p1.cast::<CSpecPreaggInfo>();
        *o = zeroed();
        o.relid = sp.relid;
        o.is_table = sp.is_table;
        o.has_ext = !sp.ext.is_null();
        o.has_route = !sp.route.is_null();
        if !sp.route.is_null() {
            let rt = &*sp.route.cast::<CAggScopeRoute>();
            o.route_has_keys = !rt.keys.is_null();
            o.route_summary_oid = rt.summary_oid;
            o.route_share = rt.share;
        }
        o.derived_list_preagg = sp.derived_list_preagg;
        o.derived_preagg = sp.derived_preagg;
        o.prune_share_ppm = sp.prune_share_ppm;
        o.nparts = sp.nparts;
        o.has_vqual = !sp.vqual.is_null();
        o.tid_range = sp.tid_range;
        o.has_scope_weights = !sp.scope_weights.is_null();
        o.rows = sp.rows;
        o.lock_k = sp.lock_k as i32;
        o.affine = sp.affine;
        o.key_runs = sp.key_runs as i32;
        o.key_share = sp.key_share;
        o.count_only_base = sp.ext.is_null()
            && sp.vqual.is_null()
            && sp.indexqual.is_null()
            && sp.jsonqual.is_null()
            && sp.marker.is_null();
        o.nkeys = sp.nkeys;
        o.nfcols = if sp.nfilters > 0 { sp.nfcols } else { 0 };
        o.naggs = sp.naggs;
        let nbins = (sp.nbins.max(0) as usize).min(sp.bin.len());
        let nk = (sp.nkeys.max(0) as usize).min(SIFT_PREAGG_MAX_DIMS);
        for i in 0..nk {
            let bin = sp.bin[..nbins].iter().find(|b| b.key == i as c_int);
            o.keys[i] = fill_spec_col(&*sp.key.add(i), bin, 0);
        }
        let nf = (o.nfcols.max(0) as usize).min(SIFT_PREAGG_MAX_DIMS);
        for i in 0..nf {
            o.fcols[i] = fill_spec_col(&sp.fcol[i], None, 0);
        }
        let na = (sp.naggs.max(0) as usize).min(SIFT_PREAGG_MAX_MEAS);
        for i in 0..na {
            let ag = &*sp.agg.add(i);
            o.aggs[i] = fill_spec_col(&ag.arg, None, ag.kind as u8);
        }
        if !sp.ext.is_null() {
            let ext = &*sp.ext;
            o.unnest = ext.unnest;
            o.has_resid = !ext.resid.is_null();
            o.elem_fn = ext.elem.r#fn as u8;
            o.ndims = ext.ndims;
            let nd = (ext.ndims.max(0) as usize).min(16);
            for d in 0..nd {
                let xd = &ext.dim[d];
                o.dim_mode[d] = xd.mode as u8;
                let ok0 = if ext.on[d].is_null() { 1 } else { 0 };
                let ok1 = if xd.nkeys == 1 && xd.fsrc[0] == u32::from(SAGG_SRC_ATTR) {
                    2
                } else {
                    0
                };
                o.dim_ok[d] = ok0 | ok1;
                o.dim_fatt[d] = if xd.nkeys >= 1 { xd.fatt[0] as i16 } else { 0 };
            }
            o.elem_ncols = ext.elem.ncols;
            let ec = (ext.elem.ncols.max(0) as usize).min(16);
            for c in 0..ec {
                o.elem_col_leaf[c] = ext.elem.col_leaf[c];
                o.elem_col_type[c] = ext.elem.col_type[c];
            }
        }
    }
    Ok(())
}

pub(crate) fn dispatch_op20_sub2(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let sp_ptr = a.p0.cast::<CSiftAggSpec>();
    // SAFETY: `sp_ptr` is a valid `CSiftAggSpec`.
    let has_ext = unsafe { !(*sp_ptr).ext.is_null() };
    if has_ext {
        let cur = unsafe { crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
        let ap: *mut CStorePgOp = a;
        return unsafe {
            pg_try(move || {
                let a = &mut *ap;
                let ext = &*(*sp_ptr).ext;
                let ee = if !ext.elem_where.is_null() {
                    crate::unnest_pg::test_eval::sift_agg_elem_eval_open(cur, ext.elem_where)
                } else {
                    ptr::null_mut()
                };
                a.b0 = ext.unnest
                    && ext.elem.image == 0
                    && crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_fn_ok(
                        ext.elem.r#fn,
                    )
                    && crate::unnest_pg::cells_vqual::sift_agg_elem_cells_ok_f2(
                        sp_ptr.cast(),
                        ee,
                        &mut a.u0,
                        true,
                        true,
                    );
                if a.b0 {
                    a.u1 =
                        crate::unnest_pg::cells_vqual::sift_agg_elem_filter_only(sp_ptr.cast(), ee);
                }
            })
        };
    }
    let ok = unsafe {
        pg_try(move || {
            crate::r3_apv_ffi::core_a::misc::sift_agg_spec_cubeable(
                sp_ptr.cast(),
                false,
                true,
                true,
            ) && crate::f2e_f2agg_ffi::preagg_filter::sift_agg_preagg_fcols_cubeable(sp_ptr.cast())
        })?
    };
    a.b0 = ok;
    if !ok {
        return Ok(());
    }
    let vqual = unsafe { (*sp_ptr).vqual };
    if vqual.is_null() {
        return Ok(());
    }
    let quals = pg_list_ptrs(vqual)?;
    if quals.is_empty() {
        return Ok(());
    }
    let n = quals.len();
    let qptr = quals.as_ptr();
    a.b0 = unsafe {
        pg_try(move || {
            for i in 0..n {
                let mut q: crate::f2e_f2agg_ffi::preagg_time::CSiftPreaggQual = zeroed();
                let mut nl: c_int = 0;
                if !crate::f2e_f2agg_ffi::preagg_core_ffi::pred::sift_agg_preagg_compile_qual(
                    *qptr.add(i),
                    &mut q,
                    &mut nl,
                ) {
                    return false;
                }
            }
            true
        })?
    };
    Ok(())
}

pub(super) fn pg_list_ptrs(list: *mut c_void) -> Result<Vec<*mut c_void>, SiftError> {
    let mut len_op = CStorePgOp {
        n0: 30,
        p0: list,
        ..Default::default()
    };
    store_op_c(31, &mut len_op)?;
    let n = len_op.n1.max(0) as usize;
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut items = vec![ptr::null_mut::<c_void>(); n];
    let mut get_op = CStorePgOp {
        n0: 30,
        p0: list,
        p1: items.as_mut_ptr().cast(),
        ..Default::default()
    };
    store_op_c(31, &mut get_op)?;
    Ok(items)
}

pub(crate) fn dispatch_op21_sub10(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let sp_ptr = a.p0.cast::<CSiftAggSpec>();
    a.d0 = unsafe { pg_try(move || sift_f2_agg_range_prune((*sp_ptr).relid, (*sp_ptr).vqual))? };
    Ok(())
}
