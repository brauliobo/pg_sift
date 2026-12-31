use crate::f2::storage::common::{raw_slice, raw_slice_mut};
use crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_permute;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostMemCtx;
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_f2_l0::rowbuf::cmp_f8;
use sift_f2_l0::rowbuf_algo::{build_generic_perm, build_int_keyed_perm, cmp_nulls, is_already_ordered};
use sift_f2_l0::wire::{SIFT_BOUND_BYTES, SIFT_KEY_DESC, SIFT_KEY_ORDER_MAX};
/// C-ABI mirror of `SiftStrArena` in `src/col/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStrArena {
    pub cx: *mut HostMemCtx,
    pub chunks: *mut c_void,
    pub at: *mut c_char,
    pub left: usize,
    pub nchunks: u64,
    pub bytes: u64,
}
/// C-ABI mirror of `SiftPartSpec` prefix used by `sort.c` (`src/col/f2/preagg/v2.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartSpec {
    pub ncols: c_int,
    pub kinds: *const u32,
    pub nsort: c_int,
    pub sort_cols: *const u16,
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
}
/// C-ABI mirror of `SiftRowBuf` in `src/col/f2/preagg/v2.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowBuf {
    pub ncols: c_int,
    pub kinds: *mut u32,
    pub n: c_int,
    pub max: c_int,
    pub tid: *mut u64,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub subxid: *mut u32,
    pub keys: *mut [u8; SIFT_BOUND_BYTES],
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const c_char,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const c_char,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub ngroups: i16,
    pub groups: *mut i16,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub dropped_refs: bool,
    pub mem_bytes: u64,
    pub row_slot_bytes: u32,
    pub cx: *mut HostMemCtx,
    pub strs: SiftStrArena,
}
#[inline]
fn cmp_val_ord(rb: &SiftRowBuf, c: usize, r1: usize, r2: usize) -> Ordering {
    unsafe {
        let ncols = rb.ncols as usize;
        let n = rb.n as usize;
        let kind = raw_slice(rb.kinds, ncols)[c];
        if kind == SIFT_CELL_INT {
            let col = raw_slice(raw_slice(rb.i, ncols)[c], n);
            return col[r1].cmp(&col[r2]);
        }
        if kind == SIFT_CELL_F8 {
            let col = raw_slice(raw_slice(rb.f, ncols)[c], n);
            return cmp_f8(col[r1], col[r2]);
        }
        let strings = raw_slice(raw_slice(rb.s, ncols)[c], n);
        let lengths = raw_slice(raw_slice(rb.slen, ncols)[c], n);
        let bytes = |row: usize| raw_slice(strings[row].cast::<u8>(), lengths[row] as usize);
        bytes(r1).cmp(bytes(r2))
    }
}
enum SortCol<'a> {
    Int(&'a [bool], &'a [i64]),
    Float(&'a [bool], &'a [f64]),
    Str(&'a [bool], &'a [*const c_char], &'a [u32]),
}

struct SortPlan<'a> {
    cols: Vec<(SortCol<'a>, u8)>,
    tids: &'a [u64],
}

impl<'a> SortPlan<'a> {
    fn new(rb: &'a SiftRowBuf, sort_cols: &[u16], flags: &[u8; SIFT_KEY_ORDER_MAX]) -> Self {
        unsafe {
            let ncols = rb.ncols as usize;
            let n = rb.n as usize;
            let kinds = raw_slice(rb.kinds, ncols);
            let nulls = raw_slice(rb.isnull, ncols);
            let ints = raw_slice(rb.i, ncols);
            let floats = raw_slice(rb.f, ncols);
            let strs = raw_slice(rb.s, ncols);
            let slens = raw_slice(rb.slen, ncols);
            let mut cols = Vec::with_capacity(sort_cols.len());
            for (k, &col) in sort_cols.iter().enumerate() {
                let c = usize::from(col);
                let nu = raw_slice(nulls[c], n);
                let sc = if kinds[c] == SIFT_CELL_INT {
                    SortCol::Int(nu, raw_slice(ints[c], n))
                } else if kinds[c] == SIFT_CELL_F8 {
                    SortCol::Float(nu, raw_slice(floats[c], n))
                } else {
                    SortCol::Str(nu, raw_slice(strs[c], n), raw_slice(slens[c], n))
                };
                cols.push((sc, flags[k]));
            }
            Self { cols, tids: raw_slice(rb.tid, n) }
        }
    }

    #[inline]
    fn cmp_rows(&self, r1: usize, r2: usize) -> Ordering {
        for &(ref col, fl) in &self.cols {
            let (n1, n2) = match col {
                SortCol::Int(nu, _) | SortCol::Float(nu, _) | SortCol::Str(nu, _, _) => (nu[r1], nu[r2]),
            };
            let ord = if n1 | n2 {
                cmp_nulls(n1, n2, fl)
            } else {
                let raw = match col {
                    SortCol::Int(_, v) => v[r1].cmp(&v[r2]),
                    SortCol::Float(_, v) => cmp_f8(v[r1], v[r2]),
                    SortCol::Str(_, s, l) => unsafe {
                        raw_slice(s[r1].cast::<u8>(), l[r1] as usize).cmp(raw_slice(s[r2].cast::<u8>(), l[r2] as usize))
                    },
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
pub unsafe fn sift_rowbuf_cmp_val(rb: *const SiftRowBuf, c: c_int, r1: c_int, r2: c_int) -> c_int {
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
pub unsafe fn sift_rowbuf_sort_perm(rb: *const SiftRowBuf, spec: *const SiftPartSpec, perm: *mut c_int) {
    unsafe {
        if rb.is_null() || spec.is_null() || perm.is_null() {
            return;
        }
        let (r, sp) = (&*rb, &*spec);
        if r.n <= 0 {
            return;
        }
        let n = r.n as usize;
        let nsort = sp.nsort.max(0) as usize;
        let (cols, perm_out) = (raw_slice(sp.sort_cols, nsort), raw_slice_mut(perm, n));
        if cols.is_empty() {
            let tids = raw_slice(r.tid, n);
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
pub unsafe extern "C" fn sift_rowbuf_sort(rb: *mut SiftRowBuf, spec: *const SiftPartSpec) -> bool {
    unsafe {
        if rb.is_null() || spec.is_null() {
            return false;
        }
        let (r, sp) = (&*rb, &*spec);
        if r.n <= 1 {
            return false;
        }
        let n = r.n as usize;
        let nsort = sp.nsort.max(0) as usize;
        let cols = raw_slice(sp.sort_cols, nsort);
        if cols.is_empty() {
            let tids = raw_slice(r.tid, n);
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
