//! Direct C-ABI exports for `src/agg/open_scan.h`, replacing `src/agg/open_scan.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_exec::open_scan::{
    BatchColSet, OPEN_SCAN_MAX_COLS, col_batch_attno, col_class, open_scan_agg_ok,
    open_scan_col_ok, open_scan_wide_vec_type,
};

use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive};
use crate::agg1_exec_ffi::group_filter_derive::sift_agg_vec_col;
use crate::agg1_exec_ffi::par_wordsink::SAGG_SRC_ATTR;
use crate::f2e_f2agg_ffi::map_kmap_ffi::{CSiftAggPgItem, sift_agg_pgexpr_item};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::opt_slice;

const SAGG_SRC_DIM: u32 = 1;
const SVD_PG_EXPR: u32 = 7;
const SIFT_AGG_MAX_COLS: usize = OPEN_SCAN_MAX_COLS;

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub typid: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
}

#[inline]
unsafe fn sift_agg_pgexpr_sourceless(s: *const CSiftAggSpec, d: *const CSiftAggDerive) -> bool {
    // SAFETY: forwards to `s1_exports::sift_agg_pgexpr_sourceless`.
    unsafe { crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_sourceless(s.cast(), d.cast()) }
}

unsafe extern "C" {
    fn sift_pg_qual_var_count(indexqual: *mut c_void, vqual: *mut c_void) -> c_int;
}

#[inline]
unsafe fn spec_nvec(s: &CSiftAggSpec) -> c_int {
    let mut at = 2 * s.naggs;
    // SAFETY: `s.agg` covers `s.naggs` entries.
    let aggs = unsafe { opt_slice(s.agg, s.naggs.max(0) as usize) };
    for a in aggs {
        at += a.nxcols;
    }
    at + s.nfcols
}

unsafe fn push_batch_col(bc: &mut BatchColSet, s: &CSiftAggSpec, mut c: CSiftAggCol) {
    if c.src == SAGG_SRC_DIM {
        return;
    }
    if c.derive > 0 {
        let d = &s.derive[(c.derive - 1) as usize];
        // SAFETY: `s` and `d` are valid.
        if unsafe { sift_agg_pgexpr_sourceless(s, d) } {
            return;
        }
        c = d.src;
    }
    let attno = col_batch_attno(
        c.attno,
        c.typid,
        c.jleaf,
        c.jmember,
        c.jtype,
        c.jsonb_cast,
        c.jint,
    );
    let cls = col_class(c.typid, c.scale);
    bc.insert(attno, c.jmember, cls);
}

unsafe fn push_derive_cols(bc: &mut BatchColSet, s: &CSiftAggSpec, d: &CSiftAggDerive) {
    if d.kind != SVD_PG_EXPR {
        // SAFETY: `s` is valid.
        unsafe {
            push_batch_col(bc, s, d.src);
            for i in 0..(d.ncond.max(0) as usize) {
                push_batch_col(bc, s, d.cond[i]);
            }
        }
        return;
    }
    // SAFETY: `CSiftAggPgItem` is POD and initialized by `sift_agg_pgexpr_item`.
    let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
    // SAFETY: `s`, `d`, and `it` are valid.
    unsafe { sift_agg_pgexpr_item(s, d, &mut it) };
    for i in 0..(it.nin.max(0) as usize).min(SIFT_AGG_MAX_COLS) {
        // SAFETY: `s` is valid.
        unsafe { push_batch_col(bc, s, it.col[i]) };
    }
}

/// Checks whether every column read by `s` fits inside a batch of `cap` columns
/// (`sift_agg_spec_batch_fits`).
///
/// # Safety
/// `s` must point to a valid `SiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_batch_fits(s: *const CSiftAggSpec, cap: c_int) -> bool {
    if s.is_null() || cap < 0 {
        return false;
    }
    // SAFETY: `s` is a valid `SiftAggSpec`.
    unsafe {
        let spec = &*s;
        let mut bc = BatchColSet::new(cap as usize);
        let keys = opt_slice(spec.key, spec.nkeys.max(0) as usize);
        for k in keys {
            push_batch_col(&mut bc, spec, *k);
        }
        let nvec = spec_nvec(spec);
        for v in 0..nvec {
            let vc = sift_agg_vec_col(s.cast(), v).cast::<CSiftAggCol>();
            if !vc.is_null() {
                push_batch_col(&mut bc, spec, *vc);
            }
        }
        if !spec.ext.is_null() {
            let x = &*spec.ext;
            for d in 0..(x.ndims.max(0) as usize) {
                let xd = &x.dim[d];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    if xd.kx[k] == 0 && xd.fsrc[k] == SAGG_SRC_ATTR {
                        let col = crate::ile_ffi::host_spec::sift_agg_xdim_key_col(xd, k as c_int);
                        push_batch_col(&mut bc, spec, col);
                    }
                }
            }
            for i in 0..(x.nrcol.max(0) as usize) {
                if x.rcol[i].src == SAGG_SRC_ATTR {
                    push_batch_col(&mut bc, spec, x.rcol[i]);
                }
            }
        }
        for k in 0..(spec.nderive.max(0) as usize) {
            push_derive_cols(&mut bc, spec, &spec.derive[k]);
        }
        let qcols = sift_pg_qual_var_count(spec.indexqual, spec.vqual).max(0) as usize;
        bc.fits(qcols)
    }
}

/// Checks whether a statement reads plain columns of one relation for `open_scan`
/// (`sift_agg_open_scan_ok`).
///
/// # Safety
/// `s` must point to a valid `SiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_open_scan_ok(s: *const CSiftAggSpec) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: `s` is a valid `SiftAggSpec`.
    unsafe {
        let spec = &*s;
        if spec.rows
            || spec.nparts != 0
            || !spec.ext.is_null()
            || !spec.indexqual.is_null()
            || !spec.jsonqual.is_null()
            || spec.text_indexoid != 0
            || spec.par_strategy != 0
            || spec.nderive != 0
            || spec.nbins != 0
            || spec.nfilters != 0
            || spec.nfcols != 0
            || spec.affine
            || !spec.genref.is_null()
        {
            return false;
        }
        let keys = opt_slice(spec.key, spec.nkeys.max(0) as usize);
        for k in keys {
            if !open_scan_col_ok(k.attno, k.src, k.jleaf, k.derive, k.typid) {
                return false;
            }
        }
        let aggs = opt_slice(spec.agg, spec.naggs.max(0) as usize);
        for a in aggs {
            let arg_ok = open_scan_col_ok(
                a.arg.attno,
                a.arg.src,
                a.arg.jleaf,
                a.arg.derive,
                a.arg.typid,
            );
            let arg2_ok = open_scan_col_ok(
                a.arg2.attno,
                a.arg2.src,
                a.arg2.jleaf,
                a.arg2.derive,
                a.arg2.typid,
            );
            if !open_scan_agg_ok(a.kind, a.fclause, a.nxcols, arg_ok, a.arg2.attno, arg2_ok) {
                return false;
            }
        }
        sift_agg_spec_batch_fits(s, SIFT_AGG_MAX_COLS as c_int)
    }
}

/// Finds or appends a wide input column slot in `cols[..*ncols]`; returns `-1` if full.
///
/// # Safety
/// `cols` must cover `SIFT_AGG_MAX_COLS` elements; `ncols` and `c` must be valid.
pub unsafe extern "C" fn sift_rs_open_scan_slot_of(
    cols: *mut CSiftAggInCol,
    ncols: *mut c_int,
    c: *const CSiftAggInCol,
) -> c_int {
    if cols.is_null() || ncols.is_null() || c.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees `cols` covers `SIFT_AGG_MAX_COLS` entries.
    unsafe {
        let n = (*ncols).max(0) as usize;
        let want = *c;
        for k in 0..n {
            if (*cols.add(k)).attno == want.attno {
                return k as c_int;
            }
        }
        if n >= SIFT_AGG_MAX_COLS {
            return -1;
        }
        let mut wide = want;
        wide.r#type = open_scan_wide_vec_type(want.typid);
        *cols.add(n) = wide;
        *ncols = (n + 1) as c_int;
        n as c_int
    }
}

#[inline]
unsafe fn col_slot(cols: *mut CSiftAggInCol, ncols: *mut c_int, c: &CSiftAggCol) -> c_int {
    let ic = CSiftAggInCol {
        attno: c.attno as i16,
        typid: c.typid,
        r#type: 0,
        scale: c.scale as i16,
        prec: 0,
        path: ptr::null(),
        numeric_match: ptr::null(),
        jsonb_cast: false,
        jint: false,
    };
    // SAFETY: forwarded from `sift_rs_open_scan_bind_slots`.
    unsafe { sift_rs_open_scan_slot_of(cols, ncols, &ic) }
}

/// Maps all key and aggregate vector columns of `spec` into `cols[..*ncols]`,
/// optionally populating `key_slots` and `arg_slots`. Returns `false` on overflow.
///
/// # Safety
/// `cols`, `ncols`, `spec` must be valid; `key_slots`/`arg_slots` may be null.
pub unsafe extern "C" fn sift_rs_open_scan_bind_slots(
    cols: *mut CSiftAggInCol,
    ncols: *mut c_int,
    spec: *const CSiftAggSpec,
    key_slots: *mut c_int,
    arg_slots: *mut c_int,
) -> bool {
    if cols.is_null() || ncols.is_null() || spec.is_null() {
        return false;
    }
    // SAFETY: `spec`, `cols`, and `ncols` are valid.
    unsafe {
        let sp = &*spec;
        for (i, k) in opt_slice(sp.key, sp.nkeys.max(0) as usize)
            .iter()
            .enumerate()
        {
            let sl = col_slot(cols, ncols, k);
            if sl < 0 {
                return false;
            }
            if !key_slots.is_null() {
                *key_slots.add(i) = sl;
            }
        }
        for v in 0..spec_nvec(sp) {
            let vc = sift_agg_vec_col(spec.cast(), v).cast::<CSiftAggCol>();
            let sl = if vc.is_null() {
                -1
            } else {
                let s = col_slot(cols, ncols, &*vc);
                if s < 0 {
                    return false;
                }
                s
            };
            if !arg_slots.is_null() {
                *arg_slots.add(v as usize) = sl;
            }
        }
        true
    }
}
