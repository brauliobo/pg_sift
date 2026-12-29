use super::types::{
    CSpecColInfo, CSpecPreaggInfo, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, SOURCE_ATTRIBUTE,
};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::host::{CSiftAggBin, CSiftAggCol, CSiftAggSpec};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
struct CAggScopeRoute {
    summary_oid: u32,
    ord: c_int,
    keys: *mut sift_abi::handles::Expr,
    dim: c_int,
    joined: bool,
    once: bool,
    _pad0: [u8; 2],
    member_col: c_int,
    _pad1: u32,
    share: f64,
}
use crate::host::sift_f2_agg_range_prune;
sift_pg_base::pg_backend_local! {
    static JPATH_SHM: Cell<usize> = const { Cell::new(0) };
    static JPATH_SHM_FAILED: Cell<bool> = const { Cell::new(false) };
}
static JPATH_SHM_SZ: AtomicUsize = AtomicUsize::new(0);
unsafe extern "C" fn jpath_shm_init(ptr: *mut c_void, _arg: *mut c_void) {
    let sz = JPATH_SHM_SZ.load(Ordering::Relaxed);
    if !ptr.is_null() && sz > 0 {
        unsafe { sift_pg_base::guard::opt_slice_mut(ptr.cast::<u8>(), sz).fill(0) };
    }
}
pub(super) fn jpath_shm(rel: *mut sift_abi::HostRel, sz: usize) -> Result<*mut c_void, SiftError> {
    unsafe {
        if super::types::sift_store_recovery() || super::types::sift_store_local(rel) {
            return Ok(ptr::null_mut());
        }
        let mut p = JPATH_SHM.with(Cell::get);
        let failed = JPATH_SHM_FAILED.with(Cell::get);
        if p == 0 && !failed {
            JPATH_SHM_SZ.store(sz, Ordering::Relaxed);
            let mut fail_flag = false;
            let fp = &raw mut fail_flag;
            let attached = pg_try(move || {
                crate::host::sift_dsm_attach(
                    c"pg_sift_f2_jpath_1".as_ptr(),
                    sz,
                    jpath_shm_init,
                    fp,
                    c"the Format 2.0 JSONB path summaries".as_ptr(),
                    c"sift.shared_cache_kb".as_ptr(),
                    false,
                )
            })?;
            p = attached as usize;
            JPATH_SHM.with(|c| c.set(p));
            JPATH_SHM_FAILED.with(|c| c.set(fail_flag));
        }
        Ok((p as *mut u8).cast())
    }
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
pub(crate) fn extract_spec_info(spec: *mut CSiftAggSpec, out: *mut CSpecPreaggInfo) {
    unsafe {
        let sp = &*spec.cast::<CSiftAggSpec>();
        let o = &mut *out.cast::<CSpecPreaggInfo>();
        *o = FromZeros::new_zeroed();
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
            let bin = sp.bin[..nbins].iter().find(|b| b.key == i as i32);
            o.keys[i] = fill_spec_col(&*sp.key.add(i), bin, 0);
        }
        let nf = (o.nfcols.max(0) as usize).min(SIFT_PREAGG_MAX_DIMS);
        for i in 0..nf {
            o.fcols[i] = fill_spec_col(&sp.fcol[i], None, 0);
        }
        let na = (sp.naggs.max(0) as usize).min(SIFT_PREAGG_MAX_MEAS);
        for (i, ag) in sift_pg_base::guard::opt_slice(sp.agg, na)
            .iter()
            .enumerate()
        {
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
                let ok1 = if xd.nkeys == 1 && xd.fsrc[0] == u32::from(SOURCE_ATTRIBUTE) {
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
}
pub(super) fn cubeable(spec: *mut CSiftAggSpec) -> Result<(bool, u64, u64), SiftError> {
    unsafe {
        let sp_ptr = spec.cast::<CSiftAggSpec>();
        let has_ext = !(*sp_ptr).ext.is_null();
        if has_ext {
            let cur = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
            return pg_try(move || {
                let mut dims = 0;
                let ext = &*(*sp_ptr).ext;
                let ee = if !ext.elem_where.is_null() {
                    crate::host::sift_agg_elem_eval_open(cur, ext.elem_where.cast())
                } else {
                    ptr::null_mut()
                };
                let ok = ext.unnest
                    && ext.elem.image == 0
                    && crate::host::sift_agg_preagg_fn_ok(ext.elem.r#fn)
                    && crate::host::sift_agg_elem_cells_ok_f2(
                        sp_ptr,
                        ee.cast(),
                        &mut dims,
                        true,
                        true,
                    );
                let filters = if ok {
                    crate::host::sift_agg_elem_filter_only(sp_ptr, ee.cast())
                } else {
                    0
                };
                (ok, dims, filters)
            });
        }
        let ok = pg_try(move || {
            crate::host::sift_agg_spec_cubeable(sp_ptr, false, true, true)
                && crate::host::sift_agg_preagg_fcols_cubeable(sp_ptr.cast())
        })?;
        if !ok {
            return Ok((ok, 0, 0));
        }
        let vqual = (*sp_ptr).vqual;
        if vqual.is_null() {
            return Ok((ok, 0, 0));
        }
        let quals = pg_list_ptrs(vqual.cast())?;
        if quals.is_empty() {
            return Ok((ok, 0, 0));
        }
        let (n, qptr) = (quals.len(), quals.as_ptr());
        let compiled = pg_try(move || {
            for i in 0..n {
                let mut q: crate::host::CSiftPreaggQual = FromZeros::new_zeroed();
                let mut nl: c_int = 0;
                if !crate::host::sift_agg_preagg_compile_qual(
                    (*qptr.add(i)).cast(),
                    &mut q,
                    &mut nl,
                ) {
                    return false;
                }
            }
            true
        })?;
        Ok((compiled, 0, 0))
    }
}
pub(super) fn pg_list_ptrs(list: *mut sift_abi::PgList) -> Result<Vec<*mut c_void>, SiftError> {
    crate::storage::store::pg::pg_list_ptrs::<c_void>(list)
}
pub(crate) fn range_prune(spec: *mut CSiftAggSpec) -> Result<f64, SiftError> {
    let sp_ptr = spec.cast::<CSiftAggSpec>();
    unsafe {
        pg_try(move || {
            sift_f2_agg_range_prune((*sp_ptr).relid, (*sp_ptr).vqual.cast_const().cast())
        })
    }
}
