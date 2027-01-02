use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::common::raw_slice;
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
    fn cmp_from(&self, start: usize, r1: usize, r2: usize) -> Ordering {
        for &(ref col, fl) in &self.cols[start..] {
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

    #[inline]
    fn cmp_rows(&self, r1: usize, r2: usize) -> Ordering {
        self.cmp_from(0, r1, r2)
    }
}
#[inline]
pub fn sift_rowbuf_cmp_val(rb: Option<&CRowBuf>, c: c_int, r1: c_int, r2: c_int) -> c_int {
    let Some(r) = rb else {
        return 0;
    };
    if c < 0 || r1 < 0 || r2 < 0 {
        return 0;
    }

    match cmp_val_ord(r, c as usize, r1 as usize, r2 as usize) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
pub fn sift_rowbuf_sort_perm(r: &CRowBuf, sp: &CSiftPartSpec, perm_out: &mut [c_int]) {
    unsafe {
        assert_eq!(perm_out.len(), r.rows());
        if r.n <= 0 {
            return;
        }
        let nsort = sp.nsort.max(0) as usize;
        let cols = raw_slice(sp.sort_cols, nsort);
        if cols.is_empty() {
            let tids = r.tids();
            build_generic_perm(|a, b| tids[a].cmp(&tids[b]), perm_out);
            return;
        }
        let plan = SortPlan::new(r, cols, &sp.sort_flags);
        if let Some((SortCol::Int(nu0, iv0), fl0)) = plan.cols.first() {
            let no_nulls0 = !nu0.contains(&true);
            if no_nulls0
                && let Some((SortCol::Int(nu1, iv1), fl1)) = plan.cols.get(1)
                && !nu1.contains(&true)
            {
                let (d0, d1) = ((*fl0 & (SIFT_KEY_DESC as u8)) != 0, (*fl1 & (SIFT_KEY_DESC as u8)) != 0);
                let mut keyed: Vec<(i64, i64, c_int)> = (0..perm_out.len())
                    .map(|row| {
                        let k0 = if d0 { !iv0[row] } else { iv0[row] };
                        let k1 = if d1 { !iv1[row] } else { iv1[row] };
                        (k0, k1, row as c_int)
                    })
                    .collect();
                if plan.cols.len() == 2 {
                    let tids = plan.tids;
                    sift_host::sort::sort_unstable_by(&mut keyed, &mut |a, b| {
                        a.0.cmp(&b.0)
                            .then_with(|| a.1.cmp(&b.1))
                            .then_with(|| tids[a.2 as usize].cmp(&tids[b.2 as usize]))
                    });
                } else {
                    sift_host::sort::sort_unstable_by(&mut keyed, &mut |a, b| {
                        a.0.cmp(&b.0)
                            .then_with(|| a.1.cmp(&b.1))
                            .then_with(|| plan.cmp_from(2, a.2 as usize, b.2 as usize))
                    });
                }
                for (dst, &(_, _, row)) in perm_out.iter_mut().zip(&keyed) {
                    *dst = row;
                }
                return;
            }
            let start = usize::from(no_nulls0);
            build_int_keyed_perm(nu0, iv0, *fl0, |a, b| plan.cmp_from(start, a, b), perm_out);
            return;
        }
        build_generic_perm(|a, b| plan.cmp_rows(a, b), perm_out);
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
        sift_rowbuf_sort_perm(r, sp, &mut perm);
        sift_rowbuf_permute(&mut *rb, &perm);
        true
    }
}
