use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::common::{raw_slice, raw_slice_mut};
use crate::f2::storage::l0::rowbuf::{CRowBuf, Texts};
use crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_permute;
use core::cmp::Ordering;
use core::ffi::c_int;
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_f2_l0::rowbuf::cmp_f8;
use sift_f2_l0::rowbuf_algo::{build_generic_perm, build_int_keyed_perm, cmp_nulls, is_already_ordered};
use sift_f2_l0::wire::{SIFT_KEY_DESC, SIFT_KEY_ORDER_MAX};

#[inline]
fn cmp_val_ord(rb: &CRowBuf, c: usize, r1: usize, r2: usize) -> Ordering {
    if rb.is_int(c) {
        let col = rb.ints(c);
        return col[r1].cmp(&col[r2]);
    }
    if rb.is_float(c) {
        let col = rb.floats(c);
        return cmp_f8(col[r1], col[r2]);
    }
    let texts = rb.texts(c);
    texts.get(r1).cmp(texts.get(r2))
}
enum SortCol<'a> {
    Int(&'a [bool], &'a [i64]),
    Float(&'a [bool], &'a [f64]),
    Str(&'a [bool], Texts<'a>),
}

struct SortPlan<'a> {
    cols: Vec<(SortCol<'a>, u8)>,
    tids: &'a [u64],
}

impl<'a> SortPlan<'a> {
    fn new(rb: &'a CRowBuf, sort_cols: &[u16], flags: &[u8; SIFT_KEY_ORDER_MAX]) -> Self {
        let mut cols = Vec::with_capacity(sort_cols.len());
        for (k, &col) in sort_cols.iter().enumerate() {
            let c = usize::from(col);
            let nu = rb.nulls(c);
            let sc = if rb.is_int(c) {
                SortCol::Int(nu, rb.ints(c))
            } else if rb.is_float(c) {
                SortCol::Float(nu, rb.floats(c))
            } else {
                SortCol::Str(nu, rb.texts(c))
            };
            cols.push((sc, flags[k]));
        }
        Self { cols, tids: rb.tids() }
    }

    #[inline]
    fn cmp_rows(&self, r1: usize, r2: usize) -> Ordering {
        for &(ref col, fl) in &self.cols {
            let (n1, n2) = match col {
                SortCol::Int(nu, _) | SortCol::Float(nu, _) | SortCol::Str(nu, _) => (nu[r1], nu[r2]),
            };
            let ord = if n1 | n2 {
                cmp_nulls(n1, n2, fl)
            } else {
                let raw = match col {
                    SortCol::Int(_, v) => v[r1].cmp(&v[r2]),
                    SortCol::Float(_, v) => cmp_f8(v[r1], v[r2]),
                    SortCol::Str(_, texts) => texts.get(r1).cmp(texts.get(r2)),
                };
                if (fl & (SIFT_KEY_DESC as u8)) != 0 { raw.reverse() } else { raw }
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        self.tids[r1].cmp(&self.tids[r2])
    }
}
#[inline]
pub unsafe fn sift_rowbuf_cmp_val(rb: *const CRowBuf, c: c_int, r1: c_int, r2: c_int) -> c_int {
    if rb.is_null() || c < 0 || r1 < 0 || r2 < 0 {
        return 0;
    }
    let r = unsafe { &*rb };
    match cmp_val_ord(r, c as usize, r1 as usize, r2 as usize) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
pub unsafe fn sift_rowbuf_sort_perm(rb: *const CRowBuf, spec: *const CSiftPartSpec, perm: *mut c_int) {
    unsafe {
        if rb.is_null() || spec.is_null() || perm.is_null() {
            return;
        }
        let (r, sp) = (&*rb, &*spec);
        if r.n <= 0 {
            return;
        }
        let n = r.rows();
        let nsort = sp.nsort.max(0) as usize;
        let (cols, perm_out) = (raw_slice(sp.sort_cols, nsort), raw_slice_mut(perm, n));
        if cols.is_empty() {
            let tids = r.tids();
            build_generic_perm(|a, b| tids[a].cmp(&tids[b]), perm_out);
            return;
        }
        let plan = SortPlan::new(r, cols, &sp.sort_flags);
        let cmp_rows = |a: usize, b: usize| plan.cmp_rows(a, b);
        if let Some((SortCol::Int(nu, iv), fl)) = plan.cols.first() {
            build_int_keyed_perm(nu, iv, *fl, cmp_rows, perm_out);
            return;
        }
        build_generic_perm(cmp_rows, perm_out);
    }
}
pub unsafe extern "C" fn sift_rowbuf_sort(rb: *mut CRowBuf, spec: *const CSiftPartSpec) -> bool {
    unsafe {
        if rb.is_null() || spec.is_null() {
            return false;
        }
        let (r, sp) = (&*rb, &*spec);
        if r.n <= 1 {
            return false;
        }
        let n = r.rows();
        let nsort = sp.nsort.max(0) as usize;
        let cols = raw_slice(sp.sort_cols, nsort);
        if cols.is_empty() {
            let tids = r.tids();
            if is_already_ordered(n, |a, b| tids[a].cmp(&tids[b])) {
                return false;
            }
        } else {
            let plan = SortPlan::new(r, cols, &sp.sort_flags);
            if is_already_ordered(n, |a, b| plan.cmp_rows(a, b)) {
                return false;
            }
        }
        let mut perm: Vec<c_int> = vec![0; n];
        sift_rowbuf_sort_perm(rb, spec, perm.as_mut_ptr());
        sift_rowbuf_permute(rb, perm.as_ptr());
        true
    }
}
