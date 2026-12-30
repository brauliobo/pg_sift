use crate::common::err_failed;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::two::core::abi::{
    CSiftDerivedListBindCtx, CTwoLookupValidation, dlp_source, pg_list_ptrs,
};
use crate::two::core::pg::{
    sift_f2pg_two_list_lappend, sift_f2pg_two_mcxt_alloc, sift_f2pg_two_rel_id,
    sift_f2pg_two_validation_open,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::{HostLookupCache, SiftErrBuf};
use sift_f2_agg::preagg::live_engine::{
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PDIM_NULLFLAG, live_dim_transform,
};
use sift_f2_preagg::{DimKind, trunc_stride};
use sift_pg_base::abi::CSiftStrCell;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::granule::core::{
    sift_rs_granule_chunk_len, sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_strs_range,
};

#[derive(Copy, Clone)]
pub(super) enum ColPlan {
    Int { dim: usize, leaf: c_int, kind: u8 },
    NullFlag { dim: usize, leaf: c_int, store: u8 },
    Str { dim: usize, leaf: c_int },
}

impl ColPlan {
    pub(super) fn dim(self) -> usize {
        match self {
            Self::Int { dim, .. } | Self::NullFlag { dim, .. } | Self::Str { dim, .. } => dim,
        }
    }

    pub(super) fn leaf(self) -> c_int {
        match self {
            Self::Int { leaf, .. } | Self::NullFlag { leaf, .. } | Self::Str { leaf, .. } => leaf,
        }
    }

    pub(super) fn is_str(self) -> bool {
        matches!(self, Self::Str { .. })
    }
}

#[derive(Copy, Clone)]
pub(super) enum ElemPlan {
    Col(ColPlan),
    DerivedStr { dim: usize, out_idx: usize },
}

pub(super) enum DecodedCol {
    Int(Vec<i64>, Vec<bool>),
    NullFlag(Vec<bool>),
    Str(Vec<CSiftStrCell>),
}

pub(super) enum DecodedElem {
    Col(DecodedCol),
    Derived(usize),
}

pub(super) enum TargetVal<'a> {
    Int(Option<i64>),
    Str(Option<&'a [u8]>),
}

fn dim_kind_is_int_transform(dk: u8) -> bool {
    dk == SIFT_PDIM_INT64
        || dk == SIFT_PDIM_MONTH
        || DimKind::from_u8(dk).is_some_and(|k| trunc_stride(k) > 0)
}

pub(super) fn build_col_plan(dim: usize, leaf: c_int, dk: u8, store: u8) -> Option<ColPlan> {
    if dk == SIFT_PDIM_DICT32 {
        Some(ColPlan::Str { dim, leaf })
    } else if dk == SIFT_PDIM_NULLFLAG {
        Some(ColPlan::NullFlag { dim, leaf, store })
    } else if dim_kind_is_int_transform(dk) {
        Some(ColPlan::Int {
            dim,
            leaf,
            kind: dk,
        })
    } else {
        None
    }
}

unsafe fn dict_entry_bytes<'a>(kd: &'a CSiftKeyDict, code: i64) -> Option<&'a [u8]> {
    let idx = usize::try_from(code).ok()?;
    let n = usize::try_from(kd.d.n).ok()?;
    if idx >= n || kd.d.off.is_null() || kd.d.bytes.is_null() {
        return None;
    }
    unsafe {
        let offs = opt_slice(kd.d.off, n + 1);
        let lo = offs[idx] as usize;
        let hi = offs[idx + 1] as usize;
        let total = offs[n] as usize;
        if lo > hi || hi > total {
            return None;
        }
        let bytes = opt_slice(kd.d.bytes.cast::<u8>(), total);
        Some(&bytes[lo..hi])
    }
}

pub(super) unsafe fn str_cell_bytes(sc: CSiftStrCell) -> Option<&'static [u8]> {
    if sc.isnull {
        None
    } else {
        Some(unsafe { opt_slice(sc.p.cast::<u8>(), sc.len as usize) })
    }
}

pub(super) unsafe fn resolve_target<'a>(
    dim: usize,
    is_str: bool,
    grp: &CSiftPreaggGroupHdr,
    dict: &'a [CSiftKeyDict],
) -> Option<TargetVal<'a>> {
    let is_null = ((grp.dim_null_mask >> (dim as u32)) & 1) != 0;
    if is_str {
        if is_null {
            Some(TargetVal::Str(None))
        } else {
            unsafe { dict_entry_bytes(&dict[dim], grp.keys[dim]) }.map(|b| TargetVal::Str(Some(b)))
        }
    } else {
        Some(TargetVal::Int(if is_null {
            None
        } else {
            Some(grp.keys[dim])
        }))
    }
}

pub(super) unsafe fn read_col_nulls(
    gv: *const u8,
    leaf: c_int,
    store: u8,
    n: usize,
    out_null: &mut [bool],
) -> bool {
    unsafe {
        match store {
            SIFT_COLS_INT => {
                let mut vals = vec![0i64; n.max(1)];
                sift_rs_granule_ints(gv.cast(), leaf, vals.as_mut_ptr(), out_null.as_mut_ptr())
                    .is_ok()
            }
            SIFT_COLS_F4 | SIFT_COLS_F8 => {
                let mut vals = vec![0.0f64; n.max(1)];
                sift_rs_granule_f8(gv.cast(), leaf, vals.as_mut_ptr(), out_null.as_mut_ptr())
                    .is_ok()
            }
            SIFT_COLS_STR => {
                let mut cells = vec![
                    CSiftStrCell {
                        p: ptr::null(),
                        len: 0,
                        isnull: true,
                    };
                    n.max(1)
                ];
                if sift_rs_granule_strs_range(
                    gv.cast(),
                    leaf,
                    0,
                    0,
                    true,
                    cells.as_mut_ptr().cast(),
                )
                .is_err()
                {
                    return false;
                }
                for (dst, sc) in out_null.iter_mut().zip(cells.iter()) {
                    *dst = sc.isnull;
                }
                true
            }
            _ => false,
        }
    }
}

pub(super) unsafe fn decode_col(
    gv: *const u8,
    plan: ColPlan,
    n: usize,
    check_len: bool,
) -> Option<DecodedCol> {
    unsafe {
        if check_len {
            let mut elen = 0i32;
            if sift_rs_granule_chunk_len(gv.cast(), plan.leaf(), &mut elen).is_err()
                || elen as usize != n
            {
                return None;
            }
        }
        match plan {
            ColPlan::Int { leaf, kind, .. } => {
                let mut vals = vec![0i64; n];
                let mut isnull = vec![false; n];
                if sift_rs_granule_ints(gv.cast(), leaf, vals.as_mut_ptr(), isnull.as_mut_ptr())
                    .is_err()
                {
                    return None;
                }
                for i in 0..n {
                    if !live_dim_transform(kind, &mut vals[i], &mut isnull[i]) {
                        return None;
                    }
                }
                Some(DecodedCol::Int(vals, isnull))
            }
            ColPlan::NullFlag { leaf, store, .. } => {
                let mut isnull = vec![false; n];
                if !read_col_nulls(gv, leaf, store, n, &mut isnull) {
                    return None;
                }
                Some(DecodedCol::NullFlag(isnull))
            }
            ColPlan::Str { leaf, .. } => {
                let mut cells = vec![
                    CSiftStrCell {
                        p: ptr::null(),
                        len: 0,
                        isnull: true,
                    };
                    n
                ];
                if sift_rs_granule_strs_range(
                    gv.cast(),
                    leaf,
                    0,
                    0,
                    true,
                    cells.as_mut_ptr().cast(),
                )
                .is_err()
                {
                    return None;
                }
                Some(DecodedCol::Str(cells))
            }
        }
    }
}

pub(super) unsafe fn col_matches(col: &DecodedCol, idx: usize, target: &TargetVal<'_>) -> bool {
    match (col, target) {
        (DecodedCol::Int(vals, isnull), TargetVal::Int(want)) => {
            let got = if isnull[idx] { None } else { Some(vals[idx]) };
            got == *want
        }
        (DecodedCol::NullFlag(isnull), TargetVal::Int(want)) => {
            Some(i64::from(!isnull[idx])) == *want
        }
        (DecodedCol::Str(cells), TargetVal::Str(want)) => unsafe {
            str_cell_bytes(cells[idx]) == *want
        },
        _ => false,
    }
}

pub(super) unsafe fn get_or_open_lookup_cache(
    list_bind: *mut CSiftDerivedListBindCtx,
    derived: *const sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart,
    offer: &CSiftF2GranOffer,
    err: &mut SiftErrBuf,
) -> *mut HostLookupCache {
    unsafe {
        if list_bind.is_null() || derived.is_null() {
            return ptr::null_mut();
        }
        let lctx = &mut *list_bind;
        let src_rel = dlp_source(derived);
        let oid = sift_f2pg_two_rel_id(src_rel.cast());
        for &ep in &pg_list_ptrs(lctx.validations) {
            let e = &*ep.cast::<CTwoLookupValidation>();
            if e.index == oid && e.snapshot == offer.snap {
                return e.cache.cast();
            }
        }
        let cx = (&*lctx.validation_mem).root_cx;
        let mut opened = ptr::null_mut();
        let _ = crate::guard::run_ffi(err, || {
            opened = sift_f2pg_two_validation_open(src_rel.cast(), offer, cx, lctx.validation_mem)?;
            Ok(())
        });
        if opened.is_null() || err_failed(err) {
            return ptr::null_mut();
        }
        let v = sift_f2pg_two_mcxt_alloc(cx, size_of::<CTwoLookupValidation>(), 0, true, err)
            .cast::<CTwoLookupValidation>();
        if v.is_null() || err_failed(err) {
            return ptr::null_mut();
        }
        let vr = &mut *v;
        vr.index = oid;
        vr.snapshot = offer.snap;
        vr.cache = opened;
        let _ = crate::guard::run_ffi(err, || {
            lctx.validations = sift_f2pg_two_list_lappend(cx, lctx.validations, v.cast(), false)?;
            Ok(())
        });
        if err_failed(err) {
            ptr::null_mut()
        } else {
            opened.cast()
        }
    }
}
