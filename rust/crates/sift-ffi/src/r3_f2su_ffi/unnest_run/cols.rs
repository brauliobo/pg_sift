//! Column setup, teardown, JSON exception columns, member extraction, and path recheck in Rust.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{SVEC_F64, SVEC_I64};
use crate::agg1_exec_ffi::unnest_path_ffi::sift_rs_un_path_recheck_rows;
use crate::f2d_storage_ffi::abi::CColDef;
use crate::r3_apv_ffi::pipe_ffi::exports::{sift_agg_vec_col, sift_rs_pipe_finish};
use crate::r3_f2as_ffi::agg_small::CSiftF2ExtBatch;
use crate::r3_f2as_ffi::sink_ext_core::sift_f2_pull_stats;
use crate::r3_f2as_ffi::sink_ext_slice::CSiftF2ElemStream;
use crate::r3_f2su_ffi::unnest_dict_map::dict_close_inner;
use crate::r3_f2su_ffi::unnest_run::abi::*;
use crate::r3_f2su_ffi::unnest_run::rows::xtest_close_inner;

#[inline]
pub(crate) fn nan_col(c: &CUnCol) -> bool {
    c.typid == UN_OID_NUMERIC && !c.json && !c.member && c.mask == 0 && !c.month
}

#[inline]
fn col_def_is_present(d: &CColDef) -> bool {
    d.kind == UN_COLK_SCALAR
        && d.r#type == UN_COLT_BOOL
        && d.lane == 0
        && unsafe { *d.path } == b'#' as c_char
}

#[inline]
fn col_def_arrlen_lane(d: &CColDef) -> bool {
    d.lane == 1 && d.r#type == UN_COLT_INT4
}

#[inline]
fn vec_takes_nan(spec: &crate::r3_aex_ffi::agg_abi::CSiftAggSpec, v: c_int) -> bool {
    let mut fvec = 2 * spec.naggs;
    for i in 0..(spec.naggs.max(0) as usize) {
        // SAFETY: `i < spec.naggs`.
        fvec += unsafe { (*spec.agg.add(i)).nxcols };
    }
    let f = v - fvec;
    if f >= 0 && f < spec.nfcols {
        return spec.fcol[f as usize].typid == UN_OID_NUMERIC && spec.fcol[f as usize].derive == 0;
    }
    if v >= 2 * spec.naggs {
        return true;
    }
    if v >= 0 && v < spec.naggs {
        // SAFETY: `v < spec.naggs`.
        let a = unsafe { &*spec.agg.add(v as usize) };
        let k = a.kind;
        if k != sift_abi::agg::SAGG_COUNT_STAR && k != sift_abi::agg::SAGG_GROUPING {
            let takes = k == sift_abi::agg::SAGG_COUNT
                || k == sift_abi::agg::SAGG_SUM
                || k == sift_abi::agg::SAGG_AVG
                || k == sift_abi::agg::SAGG_MIN
                || k == sift_abi::agg::SAGG_MAX
                || k == sift_abi::agg::SAGG_SUM_DISTINCT
                || k == sift_abi::agg::SAGG_AVG_DISTINCT
                || (k == sift_abi::agg::SAGG_COUNT_DISTINCT && a.nxcols == 0);
            if takes || a.nxcols > 0 {
                return true;
            }
        }
    }
    // SAFETY: `spec` is valid.
    unsafe { sift_agg_vec_of_gen(spec, v) }
}

/// # Safety
/// `u` and `b` must be valid.
pub(crate) unsafe fn path_recheck(u: &mut CUnRun, b: &CSiftF2ExtBatch) {
    if u.path_bounds.is_null() {
        return;
    }
    // SAFETY: `u.path_bounds` is a valid PG `List *`.
    let n = unsafe { sift_r3_pg_list_len(u.path_bounds) };
    for idx in 0..n {
        // SAFETY: `idx < n`.
        let pb = unsafe { &*sift_r3_pg_list_nth(u.path_bounds, idx).cast::<CSiftAggPathBound>() };
        let si = pb.stream as usize;
        // SAFETY: `b.elem` has `u.nst` entries.
        let es = unsafe { &*b.elem.cast::<CSiftF2ElemStream>().add(si) };
        let st = &u.st[si];
        let mut pc = -1i32;
        for c in 0..(st.nchild.max(0) as usize) {
            if st.child_slot[c] == pb.slot {
                pc = c as i32;
                break;
            }
        }
        if pc >= 0 && es.child_type[pc as usize] == SVEC_F64 {
            // SAFETY: delegates directly to pure Rust `sift_rs_un_path_recheck_rows`.
            unsafe {
                sift_rs_un_path_recheck_rows(
                    u.held.as_mut_ptr(),
                    u32::from(b.n),
                    es.child_data[pc as usize].cast::<f64>(),
                    es.child_valid[pc as usize],
                    es.layout.offsets,
                    pb.value,
                );
            }
        }
    }
}

/// # Safety
/// `u` and `b` must be valid.
pub(crate) unsafe fn presence_column(u: &mut CUnRun, i: usize, b: &CSiftF2ExtBatch) {
    // SAFETY: `u.cols[i]` and `b.masks` are valid.
    let mask_idx = unsafe { (*u.cols.add(i)).mask - 1 } as usize;
    // SAFETY: `b.masks` covers `mask_idx`.
    let bits = unsafe { (*b.masks.add(mask_idx)).bits };
    // SAFETY: `u.jdata[i]` holds `b.n` `i64`s.
    let dst = unsafe { (*u.jdata.add(i)).cast::<i64>() };
    for r in 0..(b.n as usize) {
        // SAFETY: `r < b.n`.
        unsafe {
            *dst.add(r) = ((*bits.add(r >> 6) >> (r & 63)) & 1) as i64;
        }
    }
    // SAFETY: `u.fv[i]` is writable.
    unsafe {
        let fv = &mut *u.fv.add(i);
        *fv = core::mem::zeroed();
        fv.data = dst.cast();
        fv.len = b.n;
        fv.all_valid = true;
        fv.dense = true;
        fv.r#type = SVEC_I64;
    }
}

pub(crate) use super::member::{
    grow_pg_array, json_column, json_raise_col, member_col, member_column, member_heap_col,
};

/// # Safety
/// `u` and `err` must be valid.
pub(crate) unsafe fn grow_cols(u: &mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    if u.ncols < u.cols_cap {
        return SiftStatus::Ok;
    }
    unsafe { grow_pg_array(&mut u.cols, &mut u.cols_cap, 16, err) }
}

unsafe fn leaf_of(r: &CUnLeaves, c: &CSiftAggCol) -> c_int {
    if vatt_is_json(c.attno) {
        return vatt_leaf(c.attno);
    }
    if c.jleaf > 0 {
        return c.jleaf - 1;
    }
    // SAFETY: `r.first` and `r.schema` are valid.
    let first = unsafe { *r.first.add(c.attno as usize) };
    if c.typid == UN_OID_JSONB {
        // SAFETY: `r.schema` is valid.
        let sch = unsafe { &*r.schema };
        let mut i = first;
        while i < sch.ncols {
            // SAFETY: `i < sch.ncols`.
            let d = unsafe { &*sch.cols.add(i as usize) };
            if d.attno as c_int != c.attno {
                break;
            }
            if col_def_is_present(d) {
                return i;
            }
            i += 1;
        }
    }
    first
}

/// # Safety
/// `u`, `r`, `c`, and `err` must be valid.
pub(crate) unsafe fn col_index(
    u: &mut CUnRun,
    r: &CUnLeaves,
    c: &CSiftAggCol,
    month: bool,
    out_idx: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if c.jmember > 0 {
        return unsafe { member_col(u, r, c, out_idx, err) };
    }
    if vatt_is_member(c.attno) {
        // SAFETY: non-throwing `sift_agg_member_col`.
        let m = unsafe { sift_agg_member_col(u.spec, c.attno) };
        return unsafe { member_col(u, r, &m, out_idx, err) };
    }
    // SAFETY: computes leaf index.
    let leaf = unsafe { leaf_of(r, c) };
    let jtype = c.jtype || vatt_is_type(c.attno);
    let jint = c.jint || vatt_is_int_cast(c.attno);
    // SAFETY: `r.schema` is valid.
    let sch = unsafe { &*r.schema };
    if vatt_is_presence(c.attno) || (c.jtype && c.typid == UN_OID_BOOL) {
        for i in 0..(u.ncols as usize) {
            // SAFETY: `i < u.ncols`.
            let uc = unsafe { &*u.cols.add(i) };
            if uc.mask > 0 && uc.leaf == leaf {
                *out_idx = i as c_int;
                return SiftStatus::Ok;
            }
        }
        crate::try_status!(unsafe { grow_cols(u, err) });
        let idx = u.ncols;
        u.ncols += 1;
        u.nmasks += 1;
        // SAFETY: `leaf < sch.ncols`.
        let st = unsafe { (*sch.cols.add(leaf as usize)).store };
        let cls = if st == UN_COLS_STR {
            UN_CLS_TEXT
        } else if st == UN_COLS_F8 {
            UN_CLS_F64
        } else {
            UN_CLS_I64
        };
        // SAFETY: `u.cols[idx]` is writable.
        unsafe {
            let mut uc: CUnCol = core::mem::zeroed();
            uc.leaf = leaf;
            uc.cls = cls;
            uc.typid = UN_OID_BOOL;
            uc.read = true;
            uc.mask = u.nmasks;
            *u.cols.add(idx as usize) = uc;
        }
        *out_idx = idx;
        return SiftStatus::Ok;
    }
    for i in 0..(u.ncols as usize) {
        // SAFETY: `i < u.ncols`.
        let uc = unsafe { &*u.cols.add(i) };
        if uc.leaf == leaf
            && !uc.member
            && uc.mask == 0
            && uc.month == month
            && uc.jint == jint
            && uc.jtype == jtype
        {
            *out_idx = i as c_int;
            return SiftStatus::Ok;
        }
    }
    crate::try_status!(unsafe { grow_cols(u, err) });
    let idx = u.ncols;
    u.ncols += 1;
    // SAFETY: `leaf < sch.ncols`.
    let d = unsafe { &*sch.cols.add(leaf as usize) };
    if jtype {
        // SAFETY: `u.cols[idx]` is writable.
        unsafe {
            let mut uc: CUnCol = core::mem::zeroed();
            uc.leaf = leaf;
            uc.cls = UN_CLS_TEXT;
            uc.jtype = true;
            uc.jbase = if d.r#type == UN_COLT_BOOL {
                UN_COLTAG_BOOLEAN
            } else if d.r#type == UN_COLT_TEXT {
                UN_COLTAG_STRING
            } else {
                UN_COLTAG_NUMBER
            };
            uc.typid = UN_OID_TEXT;
            uc.read = true;
            *u.cols.add(idx as usize) = uc;
        }
        *out_idx = idx;
        return SiftStatus::Ok;
    }
    // SAFETY: `u.cols[idx]` is writable.
    unsafe {
        let mut uc: CUnCol = core::mem::zeroed();
        uc.leaf = leaf;
        uc.cls = unnest_class_of_oid(c.typid);
        uc.month = month;
        uc.json = (c.jleaf > 0 || vatt_is_json(c.attno)) && !col_def_arrlen_lane(d);
        uc.typid = c.typid;
        uc.jint = jint;
        uc.read = true;
        let mut key: *const c_char = ptr::null();
        let mut klen = 0i32;
        if *r.key_leaf.add(leaf as usize) && sift_f2_def_top_key(d, &mut key, &mut klen) {
            uc.json = true;
            uc.key = key;
            uc.keylen = klen;
            uc.heap_att = u_pg_heap_attno(u.host, u.table, c_int::from(d.attno));
        }
        *u.cols.add(idx as usize) = uc;
    }
    *out_idx = idx;
    SiftStatus::Ok
}

struct ColsCbArg<'a> {
    u: *mut CUnRun,
    r: &'a CUnLeaves,
    err: *mut SiftErrBuf,
    st: SiftStatus,
}

unsafe extern "C" fn test_col_cb(arg: *mut c_void, c: *const CSiftAggCol) -> c_int {
    // SAFETY: `arg` points to `ColsCbArg`.
    let ca = unsafe { &mut *arg.cast::<ColsCbArg<'_>>() };
    if ca.st != SiftStatus::Ok {
        return 0;
    }
    let mut idx = 0i32;
    // SAFETY: `ca.u`, `ca.r`, `c` are valid.
    ca.st = unsafe { col_index(&mut *ca.u, ca.r, &*c, false, &mut idx, ca.err) };
    if ca.st == SiftStatus::Ok {
        // SAFETY: `idx < u.ncols`.
        unsafe { (*(*ca.u).cols.add(idx as usize)).nan_refused = true };
    }
    idx
}

unsafe fn add_col(
    u: &mut CUnRun,
    r: &CUnLeaves,
    c: &CSiftAggCol,
    month: bool,
    takes_nan: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut idx = 0i32;
    crate::try_status!(unsafe { col_index(u, r, c, month, &mut idx, err) });
    // SAFETY: `idx < u.ncols`.
    unsafe { (*u.cols.add(idx as usize)).nan_refused |= !takes_nan };
    SiftStatus::Ok
}

/// # Safety
/// `u`, `r`, and `err` must be valid.
pub(crate) unsafe fn setup_cols(u: &mut CUnRun, r: &CUnLeaves, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `u.spec` and `u.x` are valid.
    let spec = unsafe { &*u.spec };
    let x = unsafe { &*u.x };
    for i in 0..(spec.nkeys.max(0) as usize) {
        // SAFETY: `i < spec.nkeys`.
        let k = unsafe { &*spec.key.add(i) };
        if k.src == UN_SRC_ATTR && k.derive == 0 {
            let mo = spec_key_bin(spec, i as c_int).is_some();
            // SAFETY: non-throwing `sift_agg_key_takes_nan`.
            let tn = unsafe { sift_agg_key_takes_nan(u.spec, i as c_int) };
            crate::try_status!(unsafe { add_col(u, r, k, mo, tn, err) });
        }
    }
    let nv = spec_nvec(spec);
    for v in 0..nv {
        // SAFETY: pure Rust `sift_agg_vec_col`.
        let vc = unsafe { sift_agg_vec_col(u.spec, v as c_int) };
        if !vc.is_null() {
            // SAFETY: `vc` is valid.
            let c = unsafe { &*vc };
            if c.src == UN_SRC_ATTR && c.derive == 0 && !col_is_flag(c) {
                let tn = vec_takes_nan(spec, v as c_int);
                crate::try_status!(unsafe { add_col(u, r, c, false, tn, err) });
            }
        }
    }
    for d in 0..(x.ndims.max(0) as usize) {
        let xd = &x.dim[d];
        for k in 0..(xd.nkeys.max(0) as usize) {
            if xdim_key_is_col(xd, k) && xd.fsrc[k] == UN_SRC_ATTR {
                let kc = xdim_key_col(xd, k);
                crate::try_status!(unsafe { add_col(u, r, &kc, false, false, err) });
            }
        }
    }
    for i in 0..(x.nrcol.max(0) as usize) {
        let rc = &x.rcol[i];
        if rc.src == UN_SRC_ATTR && rc.derive == 0 && !col_is_flag(rc) {
            crate::try_status!(unsafe { add_col(u, r, rc, false, false, err) });
        }
    }
    for k in 0..(spec.nderive.max(0) as usize) {
        let d = &spec.derive[k];
        if d.kind != UN_SVD_PG_EXPR {
            for c in 0..=(d.ncond.max(0) as usize) {
                let ac = if c == 0 { &d.src } else { &d.cond[c - 1] };
                if ac.src == UN_SRC_ATTR && !col_is_flag(ac) {
                    crate::try_status!(unsafe { add_col(u, r, ac, false, false, err) });
                }
            }
        } else {
            // SAFETY: zero-init `CSiftAggPgItem` populated by `sift_agg_pgexpr_item`.
            let mut it: Box<CSiftAggPgItem> = Box::new(unsafe { core::mem::zeroed() });
            // SAFETY: non-throwing `sift_agg_pgexpr_item`.
            unsafe { sift_agg_pgexpr_item(u.spec, d, &mut *it) };
            for c in 0..(it.nin.max(0) as usize) {
                let ic = &it.col[c];
                if ic.src == UN_SRC_ATTR && !col_is_flag(ic) {
                    crate::try_status!(unsafe { add_col(u, r, ic, false, true, err) });
                }
            }
        }
    }
    if !x.r#where.is_null() {
        for i in 0..(spec.nfcols.max(0) as usize) {
            let fc = &spec.fcol[i];
            if fc.src == UN_SRC_ATTR && fc.derive == 0 && !col_is_flag(fc) {
                crate::try_status!(unsafe { add_col(u, r, fc, false, true, err) });
            }
        }
    }
    if u.ntests > 0 {
        let mut cb_arg = ColsCbArg {
            u: u as *mut CUnRun,
            r,
            err,
            st: SiftStatus::Ok,
        };
        // SAFETY: opens row tests and binds dims under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            u_pg_row_tests_open(u, test_col_cb, (&raw mut cb_arg).cast(), err)
        });
        if cb_arg.st != SiftStatus::Ok {
            return cb_arg.st;
        }
    }
    if !spec.scope_weights.is_null() {
        // SAFETY: `SiftScopeWeights.col` is at offset 0 of `SiftScopeWeights`.
        let sw_col = unsafe { &*spec.scope_weights.cast::<CSiftAggCol>() };
        let mut sc = -1i32;
        crate::try_status!(unsafe { col_index(u, r, sw_col, false, &mut sc, err) });
        u.scope_col = sc;
    } else {
        u.scope_col = -1;
    }
    for k in 0..(u.ntests.max(0) as usize) {
        let xt = &x.test[k];
        for c in 0..(xt.ncmps.max(0) as usize) {
            let cmp = &xt.cmp[c];
            // SAFETY: POD zero init.
            let mut outer: CSiftAggCol = unsafe { core::mem::zeroed() };
            outer.attno = cmp.outer;
            outer.typid = cmp.outer_type;
            let mut slot = 0i32;
            crate::try_status!(unsafe { col_index(u, r, &outer, false, &mut slot, err) });
            u.outer_slot[k * UN_XCMPS + c] = slot;
        }
        if xt.doc_leaf >= 0 {
            // SAFETY: POD zero init.
            let mut dc: CSiftAggCol = unsafe { core::mem::zeroed() };
            dc.attno = 1;
            dc.typid = UN_OID_BOOL;
            dc.jleaf = xt.doc_leaf + 1;
            let before = u.ncols;
            let mut idx = 0i32;
            crate::try_status!(unsafe { col_index(u, r, &dc, false, &mut idx, err) });
            if u.ncols > before {
                // SAFETY: `idx < u.ncols`.
                unsafe { (*u.cols.add(idx as usize)).read = false };
            }
            u.doc_slot[k] = idx;
        } else {
            u.doc_slot[k] = -1;
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `u` and `since` must be valid (`u.pull` non-null).
pub(crate) unsafe fn count_grans(u: &CUnRun, since: &CUnPullStats) {
    // SAFETY: `u.pull` and `u.stats` are valid.
    let now = unsafe { &*sift_f2_pull_stats(u.pull).cast::<CUnPullStats>() };
    // SAFETY: `u.stats` is valid.
    let st = unsafe { &mut *u.stats };
    st.grans += (now.granules_read - since.granules_read) as u64;
    st.grans_pruned_zone += ((now.granules_key_skipped
        + now.granules_zone_skipped
        + now.granules_elem_skipped)
        - (since.granules_key_skipped + since.granules_zone_skipped + since.granules_elem_skipped))
        as u64;
    st.grans_pruned_bloom += (now.granules_bloom_skipped - since.granules_bloom_skipped) as u64;
    st.grans_pruned_skip += (now.granules_skip_skipped - since.granules_skip_skipped) as u64;
    st.grans_pruned_router += (now.granules_router_skipped - since.granules_router_skipped) as u64;
    st.grans_pruned_dict += ((now.granules_dict_skipped - since.granules_dict_skipped)
        + (now.granules_elem_dict_skipped - since.granules_elem_dict_skipped))
        as u64;
    st.dirty_rows += (now.dirty_rows - since.dirty_rows) as u64;
    st.aio_batches += (now.aio_batches - since.aio_batches) as u64;
    st.aio_blocks += (now.aio_blocks - since.aio_blocks) as u64;
    st.sparse_decodes += (now.child_dict_sparse - since.child_dict_sparse) as u64;
    for i in 0..4 {
        st.cache.hits[i] += now.cache[i] - since.cache[i];
        st.cache.misses[i] += now.cache[4 + i] - since.cache[4 + i];
    }
}

/// Direct live C-ABI export of `sift_f2_unnest_close` (`src/col/f2/agg/unnest/int.h`).
///
/// # Safety
/// `u` must point to an opened `UnRun`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unnest_close(u_ptr: *mut c_void) {
    if u_ptr.is_null() {
        return;
    }
    // SAFETY: `u_ptr` points to a valid `CUnRun`.
    let u = unsafe { &mut *u_ptr.cast::<CUnRun>() };
    // SAFETY: cleans up Rust-owned xtest & dict_map states.
    unsafe {
        xtest_close_inner(u);
        dict_close_inner(u);
    }
    if !u.pipe.is_null() {
        // SAFETY: `u.stats` and `u.pipe` are valid.
        unsafe { (*u.stats).dim_probes += (*u.pipe).dim_probes };
    }
    if !u.star.is_null() {
        // SAFETY: non-throwing `sift_agg_star_scan_end`.
        unsafe { sift_agg_star_scan_end(u.star, u.pipe) };
    } else if !u.pipe.is_null() {
        // SAFETY: direct Rust `sift_rs_pipe_finish`.
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe { sift_rs_pipe_finish(u.pipe, eb.as_mut_ptr()) };
    }
    // SAFETY: non-throwing teardown of vet, vis, exec state, recfns, hb, mat_cx, bcx, rmt.
    unsafe {
        sift_agg_vet_end(u.vet.as_mut_ptr().cast());
        crate::f2e_f2agg_ffi::colstat::sift_agg_vis_free(u.vis.as_mut_ptr().cast());
        if !u.estate.is_null() {
            u_pg_free_exec(u.estate, u.econtext, u.hrow, ptr::null_mut());
        }
        for s in 0..(u.nst.max(0) as usize) {
            if !u.st[s].rec.is_null() {
                u_pg_free_exec(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    u.st[s].rec,
                );
            }
        }
        sift_un_pair_buf_free(u.hb.as_mut_ptr().cast());
        if !u.mat_cx.is_null() {
            sift_agg_budget_release(u.budget, UN_AMEM_DECODE, u.mat_reserved);
            u.mat_reserved = 0;
            MemoryContextDelete(u.mat_cx);
        }
        if !u.bcx.is_null() {
            MemoryContextDelete(u.bcx);
        }
        crate::r3_core_ffi::memtrack::sift_mem_end(u.rmt.as_mut_ptr().cast());
    }
}
