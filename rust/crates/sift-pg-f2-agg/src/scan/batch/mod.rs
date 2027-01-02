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
use core::ffi::c_int;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE};
use sift_abi::format::SIFT_ZONE_NONE;
use sift_f2_agg::scan::map_match::{MapRows, MapSlice, NO_ELEM, dict_code as map_dict_code};
use sift_f2_agg::scan::source_batch::{
    BoundTest, IntZone, SortCell, bound_tests, cmp_sort_cells, fill_valid, mark_numeric_nans, set_bit, zone_excludes,
};
use sift_f2_agg::scan::{SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNSURE};
use sift_host::SiftError;
use sift_pg_agg_abi::svec_typed::SvecMut;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView};
use sift_pg_agg_plan::plan::group::root::CSiftAggBound;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValUnion, SiftColValue, SiftZone};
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
use sift_pg_base::guard::opt_slice as view;
pub(crate) fn source_fill_col_rust(
    v: &CColView,
    r0: c_int,
    n: c_int,
    k0: c_int,
    dst: SvecMut<'_>,
    numeric: bool,
    valid: &mut [u64],
    nan: &mut [u64],
    has_nan: &mut bool,
) -> Result<bool, SiftError> {
    let (r0, n, k0) = (r0 as usize, n as usize, k0 as usize);
    unsafe {
        let isnull = view(v.isnull.add(r0), n);
        fill_valid(valid, k0, isnull);
        if numeric && !v.tag.is_null() {
            let tags = view(v.tag.add(r0), n);
            match mark_numeric_nans(nan, k0, isnull, tags, SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNSURE) {
                Ok(any) => *has_nan |= any,
                Err(_) => return Ok(false),
            }
        }
        match dst {
            SvecMut::StrView(xs) => {
                let (ss, slens) = (view(v.s.add(r0), n), view(v.slen.add(r0), n));
                for (out, ((&null, &s), &slen)) in xs[k0..].iter_mut().zip(isnull.iter().zip(ss).zip(slens)) {
                    out.write(if null { CSiftStrView::empty() } else { make_str_view(s.cast::<u8>(), slen) });
                }
            }
            SvecMut::F64(xs) => {
                for (out, (&null, &f)) in xs[k0..].iter_mut().zip(isnull.iter().zip(view(v.f.add(r0), n))) {
                    out.write(if null { 0 } else { f.to_bits() });
                }
            }
            mut dst if n > 0 => {
                let mut it = isnull.iter().zip(view(v.i.add(r0), n));
                dst.fill_scalars(k0..k0 + n, || it.next().map_or(0, |(&null, &iv)| if null { 0 } else { iv as u64 }))?;
            }
            _ => {}
        }
    }
    Ok(true)
}
crate::scan::pg_safe_fns! {
    pub(crate) source_fill_mask_rust(v: &CColView, r0: c_int, n: c_int, k0: c_int, key: bool, bits: &mut [u64], valid: &mut [u64],) => {
    let (r0, n, k0) = (r0 as usize, n as usize, k0 as usize);
    {
        for j in 0..n {
            set_bit(valid, k0 + j, key || !*v.isnull.add(r0 + j));
            let bit = if key { *v.keyp.add(r0 + j) } else { *v.i.add(r0 + j) != 0 };
            set_bit(bits, k0 + j, bit);
        }
    }
    };
}
pub(crate) fn source_ruled_out_rust<'a>(
    bounds: &[CSiftAggBound],
    zones: impl Iterator<Item = Option<&'a SiftZone>>,
    nrows: u32,
) -> bool {
    bounds.iter().zip(zones).any(|(b, z)| {
        let Some(z) = z else { return false };
        let zone = IntZone {
            min: z.min_bits as i64,
            max: z.max_bits as i64,
            nnull: z.nnull,
            unbounded: z.flags & SIFT_ZONE_NONE != 0,
        };
        zone_excludes(zone, b.has_lo.then_some(b.lo), b.has_hi.then_some(b.hi), nrows)
    })
}
crate::scan::pg_safe_fns! {
    sort_cell<'a>(v: &'a CColView, r: usize) -> SortCell<'a> => {
    {
        if *v.isnull.add(r) {
            return SortCell::Null;
        }
        match v.kind {
            SIFT_CELL_INT => SortCell::Int(*v.i.add(r)),
            SIFT_CELL_F8 => SortCell::Float(*v.f.add(r)),
            _ => SortCell::Bytes(view((*v.s.add(r)).cast::<u8>(), *v.slen.add(r) as usize)),
        }
    }
    };
}
pub(crate) fn source_cmp_rows_rust(a: &[CColView], ra: c_int, b: &[CColView], rb: c_int, key_cols: &[u16]) -> c_int {
    key_cols
        .iter()
        .map(|&k| cmp_sort_cells(sort_cell(&a[k as usize], ra as usize), sort_cell(&b[k as usize], rb as usize)))
        .find(|o| o.is_ne())
        .map_or(0, |o| o as c_int)
}
pub(crate) fn bound_preds_rust(
    bounds: &[CSiftAggBound],
    cols: &[c_int],
    vals: &mut [SiftColValue],
    mut emit: impl FnMut(usize, SiftColPred),
) -> usize {
    let mut n = 0usize;
    for (b, &col) in bounds.iter().zip(cols) {
        let lo = b.has_lo.then_some(b.lo);
        let hi = b.has_hi.then_some(b.hi);
        for test in bound_tests(b.isnull, lo, hi) {
            let (op, value) = match test {
                BoundTest::IsNull => (SIFT_COL_CMP_ISNULL, None),
                BoundTest::AtLeast(v) => (SIFT_COL_CMP_GE, Some(v)),
                BoundTest::AtMost(v) => (SIFT_COL_CMP_LE, Some(v)),
            };
            let val = value.map(|i| {
                let val = &mut vals[n];
                val.v = SiftColValUnion { i };
                core::ptr::from_ref(val)
            });
            emit(
                n,
                SiftColPred {
                    col,
                    op,
                    nvals: c_int::from(val.is_some()),
                    vals: val.unwrap_or(core::ptr::null()),
                    collid: 0,
                    exc_pass: false,
                },
            );
            n += 1;
        }
    }
    n
}
crate::scan::pg_safe_fns! {
    pub(crate) dict_code_rust(d: &CSiftGranuleDict, name: &[u8]) -> u32 => {
    {
        let off = view(d.off, d.n as usize + 1);
        let bytes = view(d.bytes.cast::<u8>(), off[d.n as usize] as usize);
        map_dict_code(off, bytes, name).unwrap_or(NO_ELEM)
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) member_match_rust(parent_null: &[bool], offsets: &[u32], keys: &CColView, nelems: u32, off: c_int, n: c_int, mask: &[u64], name: &[u8], code: u32, collect: bool, elem: &mut [u32], lost: &mut [bool], elems: &mut [u16], any: &mut bool,) -> c_int => {
    let n = n as usize;
    {
        let rows = MapRows { parent_null, offsets, key_null: view(keys.isnull, nelems as usize) };
        let mut out = MapSlice { elem: &mut elem[..n], lost: &mut lost[..n], elems: &mut elems[..n] };
        let by_code = !keys.dcode.is_null() && !keys.dict.is_null();
        let found = rows.match_keys(off as usize, mask, collect, &mut out, |e| {
            if by_code {
                *keys.dcode.add(e) == code
            } else {
                view((*keys.s.add(e)).cast::<u8>(), *keys.slen.add(e) as usize) == name
            }
        });
        *any = found.any;
        found.n_elems as c_int
    }
    };
}
