//! C-ABI of the aggregate source kernels of `src/col/f2/agg/{bridge,member}.c`, backed by
//! `sift_f2_agg::scan::{source_batch, map_match}`. None of them calls PostgreSQL.

pub(crate) mod bridge;
mod bridge_run;
pub(crate) mod source;
mod source_run;
pub(crate) mod topn;
mod topn_abi;
mod topn_scan;

pub use bridge::*;
pub use source::*;
pub use topn::*;

use core::ffi::{c_int, c_void};
use core::slice;

use sift_f2_agg::scan::map_match::{MapRows, MapSlice, NO_ELEM, dict_code};
use sift_f2_agg::scan::source_batch::{
    BoundTest, IntZone, SortCell, bound_tests, cmp_sort_cells, cover_valid, fill_valid,
    fill_values, mark_numeric_nans, set_bit, zone_excludes,
};
use sift_f2_agg::scan::{SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNSURE};

use crate::agg_exec_f2_ffi::CSiftStrView;
use crate::f2::agg::compat::f2e_f2agg_ffi::map_abi::make_str_view;
use crate::f2::agg::compat::f2e_f2agg_ffi::pred::CColView;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue, SiftZone};
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_apv_ffi::agg_root_ffi::CSiftAggBound;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_abi::col::{SIFT_COLOP_GE, SIFT_COLOP_ISNULL, SIFT_COLOP_LE};
use sift_abi::format::SIFT_ZONE_NONE;

const _: () = {
    assert!(size_of::<CColView>() == 96);
    assert!(size_of::<SiftZone>() == 24);
    assert!(size_of::<SiftColPred>() == 32);
    assert!(size_of::<SiftColValue>() == 48);
    assert!(size_of::<CSiftAggBound>() == 32);
    assert!(size_of::<CSiftGranuleDict>() == 40);
};

/// An empty slice for a zero length, so a NULL array of an empty input is accepted.
///
/// # Safety
/// When `n > 0`, `p` must point to `n` initialized elements that nothing writes meanwhile.
unsafe fn view<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if n == 0 {
        &[]
    } else {
        // SAFETY: the caller guarantees `n` readable elements.
        unsafe { slice::from_raw_parts(p, n) }
    }
}

/// # Safety
/// As [`view`], and nothing else reads or writes the elements meanwhile.
unsafe fn view_mut<'a, T>(p: *mut T, n: usize) -> &'a mut [T] {
    if n == 0 {
        &mut []
    } else {
        // SAFETY: the caller guarantees `n` exclusive elements.
        unsafe { slice::from_raw_parts_mut(p, n) }
    }
}

/// Fills rows `k0 .. k0 + n` of a batch column of type `ty` from rows `r0 ..` of its leaf;
/// false when a numeric leaf holds a number outside its typmod.
///
/// # Safety
/// `v` covers `r0 + n` rows of the array `ty` reads; `data`, `valid` and `nan` cover
/// `k0 + n` rows.
pub(crate) unsafe fn source_fill_col_rust(
    v: *const CColView,
    r0: c_int,
    n: c_int,
    k0: c_int,
    ty: u32,
    numeric: bool,
    data: *mut c_void,
    valid: *mut u64,
    nan: *mut u64,
    has_nan: *mut bool,
) -> bool {
    let (r0, n, k0) = (r0 as usize, n as usize, k0 as usize);
    let words = (k0 + n).div_ceil(64);
    // SAFETY: the caller's contract; each array is read at `r0 + j` only for a row with a value.
    unsafe {
        let v = &*v;
        let isnull = view(v.isnull.add(r0), n);
        fill_valid(view_mut(valid, words), k0, isnull);
        if numeric && !v.tag.is_null() {
            let tags = view(v.tag.add(r0), n);
            let nan = view_mut(nan, words);
            match mark_numeric_nans(
                nan,
                k0,
                isnull,
                tags,
                SIFT_COLTAG_NUMBER,
                SIFT_COLTAG_UNSURE,
            ) {
                Ok(any) => *has_nan |= any,
                Err(_) => return false,
            }
        }
        match ty {
            SVEC_I32 => fill_values(view_mut(data.cast::<i32>().add(k0), n), isnull, |j| {
                *v.i.add(r0 + j) as i32
            }),
            SVEC_BOOL => fill_values(view_mut(data.cast::<u8>().add(k0), n), isnull, |j| {
                u8::from(*v.i.add(r0 + j) != 0)
            }),
            SVEC_F64 => fill_values(view_mut(data.cast::<f64>().add(k0), n), isnull, |j| {
                *v.f.add(r0 + j)
            }),
            SVEC_STRVIEW => {
                let out = view_mut(data.cast::<CSiftStrView>().add(k0), n);
                for (j, (out, &null)) in out.iter_mut().zip(isnull).enumerate() {
                    *out = if null {
                        CSiftStrView::empty()
                    } else {
                        make_str_view((*v.s.add(r0 + j)).cast::<u8>(), *v.slen.add(r0 + j))
                    };
                }
            }
            _ => fill_values(view_mut(data.cast::<i64>().add(k0), n), isnull, |j| {
                *v.i.add(r0 + j)
            }),
        }
    }
    true
}

/// Fills rows `k0 ..` of a mask input: of a key leaf whether the row has the key, else
/// whether its boolean is true (NULL for a NULL row).
///
/// # Safety
/// `v` covers `r0 + n` rows; `bits` and `valid` cover `k0 + n` rows.
pub(crate) unsafe fn source_fill_mask_rust(
    v: *const CColView,
    r0: c_int,
    n: c_int,
    k0: c_int,
    key: bool,
    bits: *mut u64,
    valid: *mut u64,
) {
    let (r0, n, k0) = (r0 as usize, n as usize, k0 as usize);
    let words = (k0 + n).div_ceil(64);
    // SAFETY: the caller's contract.
    unsafe {
        let v = &*v;
        let bits = view_mut(bits, words);
        let valid = view_mut(valid, words);
        for j in 0..n {
            set_bit(valid, k0 + j, key || !*v.isnull.add(r0 + j));
            let bit = if key {
                *v.keyp.add(r0 + j)
            } else {
                *v.i.add(r0 + j) != 0
            };
            set_bit(bits, k0 + j, bit);
        }
    }
}

/// Whether the zones of the leaves of the bounds rule out every row of granule `g`.
///
/// # Safety
/// `bounds` and `zones` hold `nbounds` entries; a non-NULL zone array covers granule `g`.
pub(crate) unsafe fn source_ruled_out_rust(
    bounds: *const CSiftAggBound,
    nbounds: c_int,
    zones: *const *const SiftZone,
    g: u32,
    nrows: u32,
) -> bool {
    let n = nbounds as usize;
    // SAFETY: the caller's contract.
    unsafe {
        view(bounds, n).iter().zip(view(zones, n)).any(|(b, &z)| {
            if z.is_null() {
                return false;
            }
            let z = &*z.add(g as usize);
            let zone = IntZone {
                min: z.min_bits as i64,
                max: z.max_bits as i64,
                nnull: z.nnull,
                unbounded: z.flags & SIFT_ZONE_NONE != 0,
            };
            zone_excludes(
                zone,
                b.has_lo.then_some(b.lo),
                b.has_hi.then_some(b.hi),
                nrows,
            )
        })
    }
}

/// Widens `*lo ..= *hi` (empty when `*lo > *hi`) to the valid values of a column.
///
/// # Safety
/// `data` and `valid` cover `n` rows.
pub(crate) unsafe fn source_cover_rust(
    data: *const i64,
    valid: *const u64,
    n: c_int,
    lo: *mut i64,
    hi: *mut i64,
) {
    let n = n as usize;
    // SAFETY: the caller's contract.
    unsafe {
        let mut range = (*lo <= *hi).then_some((*lo, *hi));
        cover_valid(view(data, n), view(valid, n.div_ceil(64)), &mut range);
        if let Some((a, b)) = range {
            (*lo, *hi) = (a, b);
        }
    }
}

/// # Safety
/// `v` is a leaf view covering row `r` with the array of its kind.
unsafe fn sort_cell<'a>(v: &CColView, r: usize) -> SortCell<'a> {
    // SAFETY: the caller's contract.
    unsafe {
        if *v.isnull.add(r) {
            return SortCell::Null;
        }
        match v.kind {
            SIFT_CELL_INT => SortCell::Int(*v.i.add(r)),
            SIFT_CELL_F8 => SortCell::Float(*v.f.add(r)),
            _ => SortCell::Bytes(view((*v.s.add(r)).cast::<u8>(), *v.slen.add(r) as usize)),
        }
    }
}

/// Compares row `ra` of the leaves `a` with row `rb` of the leaves `b` by the key leaves.
///
/// # Safety
/// `a` and `b` are indexed by leaf id and cover the rows; `key_cols` holds `nkey` leaf ids.
pub(crate) unsafe fn source_cmp_rows_rust(
    a: *const CColView,
    ra: c_int,
    b: *const CColView,
    rb: c_int,
    key_cols: *const u16,
    nkey: c_int,
) -> c_int {
    // SAFETY: the caller's contract.
    unsafe {
        view(key_cols, nkey as usize)
            .iter()
            .map(|&k| {
                cmp_sort_cells(
                    sort_cell(&*a.add(k as usize), ra as usize),
                    sort_cell(&*b.add(k as usize), rb as usize),
                )
            })
            .find(|o| o.is_ne())
            .map_or(0, |o| o as c_int)
    }
}

/// Writes the predicates of the bounds on leaves `cols`, their constants into `vals`;
/// returns how many.
///
/// # Safety
/// `bounds` and `cols` hold `nbounds` entries; `preds` has room for three of each bound and
/// `vals`, zeroed, for as many.
pub(crate) unsafe fn bound_preds_rust(
    bounds: *const CSiftAggBound,
    cols: *const c_int,
    nbounds: c_int,
    preds: *mut SiftColPred,
    vals: *mut SiftColValue,
) -> c_int {
    let mut n = 0usize;
    // SAFETY: the caller's contract.
    unsafe {
        let bounds = view(bounds, nbounds as usize);
        for (b, &col) in bounds.iter().zip(view(cols, nbounds as usize)) {
            let lo = b.has_lo.then_some(b.lo);
            let hi = b.has_hi.then_some(b.hi);
            for test in bound_tests(b.isnull, lo, hi) {
                let (op, value) = match test {
                    BoundTest::IsNull => (SIFT_COLOP_ISNULL, None),
                    BoundTest::AtLeast(v) => (SIFT_COLOP_GE, Some(v)),
                    BoundTest::AtMost(v) => (SIFT_COLOP_LE, Some(v)),
                };
                let val = value.map(|i| {
                    let val = vals.add(n);
                    (*val).v = SiftColValUnion { i };
                    val.cast_const()
                });
                preds.add(n).write(SiftColPred {
                    col,
                    op,
                    nvals: c_int::from(val.is_some()),
                    vals: val.unwrap_or(core::ptr::null()),
                    collid: 0,
                    exc_pass: false,
                });
                n += 1;
            }
        }
    }
    n as c_int
}

/// The code of `name` in the dictionary, `UINT32_MAX` when no string of it is `name`.
///
/// # Safety
/// `dict` is a valid dictionary and `name` holds `len` bytes.
pub(crate) unsafe fn dict_code_rust(
    dict: *const CSiftGranuleDict,
    name: *const u8,
    len: u32,
) -> u32 {
    // SAFETY: the caller's contract; `off` holds `n + 1` offsets into `bytes`.
    unsafe {
        let d = &*dict;
        let off = view(d.off, d.n as usize + 1);
        let bytes = view(d.bytes.cast::<u8>(), off[d.n as usize] as usize);
        dict_code(off, bytes, view(name, len as usize)).unwrap_or(NO_ELEM)
    }
}

/// The element of the map of each row of a slice that holds the key `name`, by its
/// dictionary code `code` when the key leaf is read as codes. Returns the number of
/// matched elements written to `elems`.
///
/// # Safety
/// `parent_null` covers `nparents` rows and `offsets` one more; `keys` covers `nelems`
/// elements; `mask` covers `n` rows and `off + n <= nparents`; `elem`, `lost` and `elems`
/// hold `n` initialized entries.
pub(crate) unsafe fn member_match_rust(
    parent_null: *const bool,
    offsets: *const u32,
    nparents: c_int,
    keys: *const CColView,
    nelems: u32,
    off: c_int,
    n: c_int,
    mask: *const u64,
    name: *const u8,
    len: u32,
    code: u32,
    collect: bool,
    elem: *mut u32,
    lost: *mut bool,
    elems: *mut u16,
    any: *mut bool,
) -> c_int {
    let (nparents, n) = (nparents as usize, n as usize);
    // SAFETY: the caller's contract; a key's bytes are read only for a key that is there.
    unsafe {
        let keys = &*keys;
        let rows = MapRows {
            parent_null: view(parent_null, nparents),
            offsets: view(offsets, nparents + 1),
            key_null: view(keys.isnull, nelems as usize),
        };
        let mut out = MapSlice {
            elem: view_mut(elem, n),
            lost: view_mut(lost, n),
            elems: view_mut(elems, n),
        };
        let name = view(name, len as usize);
        let by_code = !keys.dcode.is_null() && !keys.dict.is_null();
        let found = rows.match_keys(
            off as usize,
            view(mask, n.div_ceil(64)),
            collect,
            &mut out,
            |e| {
                if by_code {
                    *keys.dcode.add(e) == code
                } else {
                    view((*keys.s.add(e)).cast::<u8>(), *keys.slen.add(e) as usize) == name
                }
            },
        );
        *any = found.any;
        found.n_elems as c_int
    }
}
