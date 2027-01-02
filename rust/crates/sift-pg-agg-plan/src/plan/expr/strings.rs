//! Row by row string operations of vector expressions.
use crate::plan::expr::vector::{sift_rs_vx_concat_valid, sift_rs_vx_vword};
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgErrorData;
use sift_agg_vexpr::ext::{word_rows, words_for_rows};
use sift_col_am::vexpr_eval::has_high_byte;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::sift_row_case;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec, make_strview};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtRef, borrow::PgRef};
use sift_pg_base::pg::{palloc_in_checked, pg_try};
use sift_vec::{STRVIEW_INLINE_MAX, VEC_WORDS};

/// # Safety
/// `v` holds a string view for `row`.
unsafe fn view_at(v: &CSiftVec, row: usize) -> CSiftStrView {
    unsafe { *v.data_mut_ptr().cast::<CSiftStrView>().add(row) }
}
/// # Safety
/// `v` has room for a string view at `row`.
unsafe fn set_view(v: &CSiftVec, row: usize, view: CSiftStrView) {
    unsafe { *v.data_mut_ptr().cast::<CSiftStrView>().add(row) = view };
}
/// A view of the two parts joined and passed through `edit`; bytes that do not fit the view are allocated in `cx`.
fn join(cx: McxtRef<'_>, [a, b]: [&[u8]; 2], edit: impl FnOnce(&mut [u8])) -> Result<CSiftStrView, SiftError> {
    let len = a.len() + b.len();
    if len <= STRVIEW_INLINE_MAX {
        let mut buf = [0u8; STRVIEW_INLINE_MAX];
        buf[..a.len()].copy_from_slice(a);
        buf[a.len()..len].copy_from_slice(b);
        edit(&mut buf[..len]);
        return Ok(make_strview(&buf[..len]));
    }
    let dst = palloc_in_checked(cx.as_ptr(), len)?;
    // SAFETY: the new allocation has `len` bytes, which the two copies write before the slice is made.
    let bytes = unsafe {
        dst.copy_from_nonoverlapping(a.as_ptr(), a.len());
        dst.add(a.len()).copy_from_nonoverlapping(b.as_ptr(), b.len());
        opt_slice_mut(dst, len)
    };
    edit(bytes);
    Ok(make_strview(bytes))
}
/// Writes `a || b` to `d`; `at` holds the row in work when an error stops it.
/// # Safety
/// `a`, `b` and `d` are vectors of `n` string views, and `active` covers `n` rows.
pub(super) unsafe fn concat(
    cx: McxtRef<'_>,
    d: &mut CSiftVec,
    [a, b]: [&CSiftVec; 2],
    strict: bool,
    active: &[u64],
    n: u16,
    at: &mut c_int,
) -> Result<(), SiftError> {
    unsafe { sift_rs_vx_concat_valid(d, a, b, strict, n) };
    for (w, &word) in active.iter().enumerate() {
        let (va, vb) = (sift_rs_vx_vword(a, w as c_int, n), sift_rs_vx_vword(b, w as c_int, n));
        for row in word_rows(w, if strict { word & va & vb } else { word }) {
            *at = row as c_int;
            let bit = 1u64 << (row % 64);
            // SAFETY: `row` is below `n`; the value of a null row is not read.
            let view = |v: &CSiftVec, valid: u64| unsafe {
                if strict || valid & bit != 0 { view_at(v, row) } else { CSiftStrView::empty() }
            };
            let (l, r) = (view(a, va), view(b, vb));
            let out = match (l.len, r.len) {
                (_, 0) => l,
                (0, _) => r,
                // SAFETY: the bytes of an input view live as long as the batch.
                _ => join(cx, unsafe { [l.as_bytes(), r.as_bytes()] }, |_| ())?,
            };
            // SAFETY: `row` is below `n`.
            unsafe { set_view(d, row, out) };
        }
    }
    Ok(())
}
#[derive(Clone, Copy)]
pub(super) struct CaseRule {
    pub upper: bool,
    pub collation: u32,
    /// Bytes above 127 never change.
    pub c_ctype: bool,
    /// ASCII letters map as in ASCII.
    pub ascii: bool,
}
/// Writes `upper(a)` or `lower(a)` to `d`. Returns the data exception of the row in `at`, or null.
/// # Safety
/// `a` and `d` are vectors of `n` string views, which may share their buffer, and `active` covers `n` rows.
pub(super) unsafe fn fold_case<'pg>(
    cx: McxtRef<'pg>,
    d: &mut CSiftVec,
    a: &CSiftVec,
    rule: CaseRule,
    active: &[u64],
    n: u16,
    at: &mut c_int,
) -> Result<Option<PgRef<'pg, PgErrorData>>, SiftError> {
    for (w, valid) in copy_valid(d, &[a], n).into_iter().enumerate().take(active.len()) {
        for row in word_rows(w, active[w] & valid) {
            *at = row as c_int;
            // SAFETY: `row` is below `n`, and the bytes of a view live as long as the batch.
            let view = unsafe { view_at(a, row) };
            let text = unsafe { view.as_bytes() };
            let out = if text.is_empty() {
                CSiftStrView::empty()
            } else if rule.ascii && (rule.c_ctype || !has_high_byte(text)) {
                join(cx, [text, &[]], |b| if rule.upper { b.make_ascii_uppercase() } else { b.make_ascii_lowercase() })?
            } else {
                let (mut data, mut len, mut raised) = (ptr::null(), 0, ptr::null_mut());
                // SAFETY: the callee reads `text` and allocates its result in `cx`.
                pg_try(|eb| unsafe {
                    sift_row_case(
                        cx.as_ptr().cast(),
                        text.as_ptr(),
                        text.len() as u32,
                        rule.collation,
                        rule.upper,
                        &mut data,
                        &mut len,
                        &mut raised,
                        eb,
                    )
                })?;
                if data.is_null() || !raised.is_null() {
                    return Ok(unsafe { PgRef::from_raw(raised) });
                }
                // SAFETY: the call returned `len` bytes in `cx`.
                make_strview(unsafe { opt_slice(data, len as usize) })
            };
            // SAFETY: `row` is below `n`.
            unsafe { set_view(d, row, out) };
        }
    }
    Ok(None)
}
/// Makes the rows of `d` valid where every vector of `all` is, and returns those rows.
pub(super) fn copy_valid(d: &mut CSiftVec, all: &[&CSiftVec], n: u16) -> [u64; VEC_WORDS] {
    let mut valid = [0u64; VEC_WORDS];
    for (w, word) in valid.iter_mut().enumerate().take(words_for_rows(n)) {
        *word = all.iter().fold(u64::MAX, |m, v| m & sift_rs_vx_vword(v, w as c_int, n));
    }
    d.all_valid = all.iter().all(|v| v.all_valid);
    if d.all_valid {
        d.clear_valid();
    } else if !d.valid_mut_ptr().is_null() {
        // SAFETY: the register that owns `d` has a validity word for each 64 rows.
        unsafe { d.valid_mut_ptr().copy_from_nonoverlapping(valid.as_ptr(), words_for_rows(n)) };
    }
    valid
}
