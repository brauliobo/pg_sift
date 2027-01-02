use crate::abi::spec::CSiftAggSpec;
use crate::host::{sift_agg_pgexpr_item, sift_agg_vec_col};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::f2::preagg::CSiftAggPgItem;
pub use crate::shared::plan::abi_unnest::CSiftAggInCol;
use crate::vexpr::expr_str::CSiftAggDerive;
use core::ffi::c_int;
use core::ptr;
use sift_agg_exec::open_scan::{
    BatchColSet, col_batch_attno, col_class, open_scan_agg_ok, open_scan_col_ok, open_scan_wide_vec_type,
};
use sift_pg_base::abi::consts::{SAGG_SRC_DIM, SIFT_AGG_MAX_COLS, SVD_PG_EXPR};
use sift_pg_base::zero::FromZeros;
#[inline]
fn sift_agg_pgexpr_sourceless(s: &CSiftAggSpec, d: &CSiftAggDerive) -> bool {
    unsafe { crate::host::sift_agg_pgexpr_sourceless(ptr::from_ref(s).cast(), ptr::from_ref(d).cast()) }
}
fn push_batch_col(bc: &mut BatchColSet, s: &CSiftAggSpec, mut c: CSiftAggCol) {
    if c.src == SAGG_SRC_DIM {
        return;
    }
    if c.derive > 0 {
        let d = &s.derive[(c.derive - 1) as usize];
        if sift_agg_pgexpr_sourceless(s, d) {
            return;
        }
        c = d.src;
    }
    let attno = col_batch_attno(c.attno, c.typid, c.jleaf, c.jmember, c.jtype, c.jsonb_cast, c.jint);
    let cls = col_class(c.typid, c.scale);
    bc.insert(attno, c.jmember, cls);
}
fn push_derive_cols(bc: &mut BatchColSet, s: &CSiftAggSpec, d: &CSiftAggDerive) {
    if d.kind != SVD_PG_EXPR {
        push_batch_col(bc, s, d.src);
        for i in 0..(d.ncond.max(0) as usize) {
            push_batch_col(bc, s, d.cond[i]);
        }
        return;
    }
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    unsafe { sift_agg_pgexpr_item(s, d, &mut it) };
    for i in 0..(it.nin.max(0) as usize).min(SIFT_AGG_MAX_COLS) {
        push_batch_col(bc, s, it.col[i]);
    }
}
pub fn sift_agg_spec_batch_fits(spec: &CSiftAggSpec, cap: c_int) -> bool {
    if cap < 0 {
        return false;
    }
    unsafe {
        let mut bc = BatchColSet::new(cap as usize);
        let keys = &*spec.keys;
        for k in keys {
            push_batch_col(&mut bc, spec, *k);
        }
        let nvec = spec.vectors() as c_int;
        for v in 0..nvec {
            let vc = sift_agg_vec_col(spec, v);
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
                        let col = crate::host::sift_agg_xdim_key_col(xd, k as i32);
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
        let qcols = sift_pg_base::pg::frame::global::result_out(0, |out| {
            *out = crate::abi::pg_leaves::c_try(|| {
                let merged = sift_pg_sys::pg::list_concat_copy(spec.indexqual.cast(), spec.vqual.cast());
                let vars = sift_pg_sys::pg::pull_var_clause(merged.cast(), sift_pg_sys::pg::PVC_RECURSE_PLACEHOLDERS);
                let mut atts: *mut sift_pg_sys::pg::Bitmapset = core::ptr::null_mut();
                for v in crate::abi::pg_leaves::list_iter_ptr::<sift_pg_sys::pg::Var>(vars.cast()) {
                    atts = sift_pg_sys::pg::bms_add_member(
                        atts,
                        i32::from((*v).varattno) - sift_pg_base::abi::consts_shared::FIRST_LOW_INVALID_HEAP_ATT,
                    );
                }
                sift_pg_sys::pg::bms_num_members(atts)
            })?;
            Ok(())
        })
        .max(0) as usize;
        bc.fits(qcols)
    }
}
pub fn sift_agg_open_scan_ok(spec: &CSiftAggSpec) -> bool {
    if spec.rows
        || !spec.parts.is_empty()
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
    let keys = &*spec.keys;
    for k in keys {
        if !open_scan_col_ok(k.attno, k.src, k.jleaf, k.derive, k.typid) {
            return false;
        }
    }
    let aggs = &*spec.calls;
    for a in aggs {
        let arg_ok = open_scan_col_ok(a.arg.attno, a.arg.src, a.arg.jleaf, a.arg.derive, a.arg.typid);
        let arg2_ok = open_scan_col_ok(a.arg2.attno, a.arg2.src, a.arg2.jleaf, a.arg2.derive, a.arg2.typid);
        if !open_scan_agg_ok(a.kind, a.fclause, a.nxcols, arg_ok, a.arg2.attno, arg2_ok) {
            return false;
        }
    }
    sift_agg_spec_batch_fits(spec, SIFT_AGG_MAX_COLS as i32)
}
pub fn sift_rs_open_scan_slot_of(cols: &mut [CSiftAggInCol], ncols: &mut c_int, want: &CSiftAggInCol) -> c_int {
    let n = (*ncols).max(0) as usize;
    for (k, col) in cols.iter().enumerate().take(n) {
        if col.attno == want.attno {
            return k as i32;
        }
    }
    if n >= cols.len() {
        return -1;
    }
    let mut wide = *want;
    wide.r#type = open_scan_wide_vec_type(want.typid);
    cols[n] = wide;
    *ncols = (n + 1) as i32;
    n as i32
}
#[inline]
fn col_slot(cols: &mut [CSiftAggInCol], ncols: &mut c_int, c: &CSiftAggCol) -> c_int {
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
    sift_rs_open_scan_slot_of(cols, ncols, &ic)
}
pub fn sift_rs_open_scan_bind_slots(
    cols: &mut [CSiftAggInCol],
    ncols: &mut c_int,
    sp: &CSiftAggSpec,
    mut key_slots: Option<&mut [c_int]>,
    mut arg_slots: Option<&mut [c_int]>,
) -> bool {
    for (i, k) in sp.keys.iter().enumerate() {
        let sl = col_slot(cols, ncols, k);
        if sl < 0 {
            return false;
        }
        if let Some(ks) = key_slots.as_deref_mut() {
            ks[i] = sl;
        }
    }
    for v in 0..sp.vectors() as c_int {
        let vc = unsafe { sift_agg_vec_col(sp, v).as_ref() };
        let sl = if let Some(vc) = vc {
            let s = col_slot(cols, ncols, vc);
            if s < 0 {
                return false;
            }
            s
        } else {
            -1
        };
        if let Some(aslots) = arg_slots.as_deref_mut() {
            aslots[v as usize] = sl;
        }
    }
    true
}
