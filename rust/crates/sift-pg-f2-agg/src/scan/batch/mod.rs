pub(crate) mod bridge;
mod bridge_run;
pub(crate) mod source;
mod source_run;
pub(crate) mod topn;
mod topn_abi;
mod topn_scan;
use crate::map::abi::make_str_view;
use crate::source::pred::CColView;
pub use bridge::*;
use core::ffi::{c_int, c_void};
use core::slice;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE};
use sift_abi::format::SIFT_ZONE_NONE;
use sift_f2_agg::scan::map_match::{MapRows, MapSlice, NO_ELEM, dict_code};
use sift_f2_agg::scan::source_batch::{
    BoundTest, IntZone, SortCell, bound_tests, cmp_sort_cells, cover_valid, fill_valid,
    fill_values, mark_numeric_nans, set_bit, zone_excludes,
};
use sift_f2_agg::scan::{SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNSURE};
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView};
use sift_pg_agg_plan::plan::group::root::CSiftAggBound;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColPred, SiftColValUnion, SiftColValue, SiftZone,
};
pub use source::*;
pub use topn::*;
const _: () = {
    assert!(size_of::<CColView>() == 96);
    assert!(size_of::<SiftZone>() == 24);
    assert!(size_of::<SiftColPred>() == 32);
    assert!(size_of::<SiftColValue>() == 48);
    assert!(size_of::<CSiftAggBound>() == 32);
    assert!(size_of::<CSiftGranuleDict>() == 40);
};
unsafe fn view<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if n == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(p, n) }
    }
}
unsafe fn view_mut<'a, T>(p: *mut T, n: usize) -> &'a mut [T] {
    if n == 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(p, n) }
    }
}
pub(crate) struct SourceFillColRustArgs {
    pub(crate) v: *const CColView,
    pub(crate) r0: c_int,
    pub(crate) n: c_int,
    pub(crate) k0: c_int,
    pub(crate) ty: u32,
    pub(crate) numeric: bool,
    pub(crate) data: *mut c_void,
    pub(crate) valid: *mut u64,
    pub(crate) nan: *mut u64,
    pub(crate) has_nan: *mut bool,
}
pub(crate) unsafe fn source_fill_col_rust(
    SourceFillColRustArgs {
        v,
        r0,
        n,
        k0,
        ty,
        numeric,
        data,
        valid,
        nan,
        has_nan,
    }: SourceFillColRustArgs,
) -> bool {
    let (r0, n, k0) = (r0 as usize, n as usize, k0 as usize);
    let words = (k0 + n).div_ceil(64);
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
pub(crate) unsafe fn source_ruled_out_rust(
    bounds: *const CSiftAggBound,
    nbounds: c_int,
    zones: *const *const SiftZone,
    g: u32,
    nrows: u32,
) -> bool {
    let n = nbounds as usize;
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
pub(crate) unsafe fn source_cover_rust(
    data: *const i64,
    valid: *const u64,
    n: c_int,
    lo: &mut i64,
    hi: &mut i64,
) {
    let n = n as usize;
    unsafe {
        let mut range = (*lo <= *hi).then_some((*lo, *hi));
        cover_valid(view(data, n), view(valid, n.div_ceil(64)), &mut range);
        if let Some((a, b)) = range {
            (*lo, *hi) = (a, b);
        }
    }
}
fn sort_cell<'a>(v: &CColView, r: usize) -> SortCell<'a> {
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
pub(crate) unsafe fn source_cmp_rows_rust(
    a: *const CColView,
    ra: c_int,
    b: *const CColView,
    rb: c_int,
    key_cols: *const u16,
    nkey: c_int,
) -> c_int {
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
            .map_or(0, |o| o as i32)
    }
}
pub(crate) unsafe fn bound_preds_rust(
    bounds: *const CSiftAggBound,
    cols: *const c_int,
    nbounds: c_int,
    preds: *mut SiftColPred,
    vals: *mut SiftColValue,
) -> c_int {
    let mut n = 0usize;
    unsafe {
        let bounds = view(bounds, nbounds as usize);
        for (b, &col) in bounds.iter().zip(view(cols, nbounds as usize)) {
            let lo = b.has_lo.then_some(b.lo);
            let hi = b.has_hi.then_some(b.hi);
            for test in bound_tests(b.isnull, lo, hi) {
                let (op, value) = match test {
                    BoundTest::IsNull => (SIFT_COL_CMP_ISNULL, None),
                    BoundTest::AtLeast(v) => (SIFT_COL_CMP_GE, Some(v)),
                    BoundTest::AtMost(v) => (SIFT_COL_CMP_LE, Some(v)),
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
    n as i32
}
pub(crate) unsafe fn dict_code_rust(d: &CSiftGranuleDict, name: *const u8, len: u32) -> u32 {
    unsafe {
        let off = view(d.off, d.n as usize + 1);
        let bytes = view(d.bytes.cast::<u8>(), off[d.n as usize] as usize);
        dict_code(off, bytes, view(name, len as usize)).unwrap_or(NO_ELEM)
    }
}
pub(crate) struct MemberMatchRustArgs<'a0> {
    pub(crate) parent_null: *const bool,
    pub(crate) offsets: *const u32,
    pub(crate) nparents: c_int,
    pub(crate) keys: *const CColView,
    pub(crate) nelems: u32,
    pub(crate) off: c_int,
    pub(crate) n: c_int,
    pub(crate) mask: *const u64,
    pub(crate) name: *const u8,
    pub(crate) len: u32,
    pub(crate) code: u32,
    pub(crate) collect: bool,
    pub(crate) elem: *mut u32,
    pub(crate) lost: *mut bool,
    pub(crate) elems: *mut u16,
    pub(crate) any: &'a0 mut bool,
}
pub(crate) unsafe fn member_match_rust(
    MemberMatchRustArgs {
        parent_null,
        offsets,
        nparents,
        keys,
        nelems,
        off,
        n,
        mask,
        name,
        len,
        code,
        collect,
        elem,
        lost,
        elems,
        any,
    }: MemberMatchRustArgs<'_>,
) -> c_int {
    let (nparents, n) = (nparents as usize, n as usize);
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
        found.n_elems as i32
    }
}
