use crate::SiftTermFreq;
use core::ffi::c_int;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::inv_driver::{InvDriver, InvHost, SpillRunMeta};
use sift_host::SiftError;

#[repr(C)]
#[derive(Debug)]
pub struct RsInvBuf(pub(crate) InvDriver);

/// Runs `add` with the terms, and keeps in them where the buffer found each one.
fn with_inputs<R>(terms: &mut [SiftTermFreq<'_>], add: impl FnOnce(&mut [InvTermInput<'_>]) -> R) -> R {
    let mut inputs: Vec<_> = terms
        .iter()
        .map(|t| InvTermInput { term: t.term(), hash: t.hash, tf: t.tf, pos: t.positions(), r#ref: t.r#ref })
        .collect();
    let result = add(&mut inputs);
    terms.iter_mut().zip(&inputs).for_each(|(term, input)| term.r#ref = input.r#ref);
    result
}

pub fn sift_rs_ib_new(
    budget: usize,
    positions: bool,
    seg_postings: u64,
    blob_max: u64,
    pool_max: u32,
) -> *mut RsInvBuf {
    Box::into_raw(Box::new(RsInvBuf(InvDriver::new(budget, positions, seg_postings, blob_max, pool_max))))
}

pub unsafe fn sift_rs_ib_drop(b: *mut RsInvBuf) {
    // SAFETY: `b` was allocated via `Box::into_raw` in `sift_rs_ib_new`.
    unsafe { sift_pg_base::guard::drop_raw_box(b) };
}

pub fn sift_rs_ib_f21(b: &mut RsInvBuf, f21: bool, seg_postings: u64, blob_max: u64) {
    b.0.set_f21(f21, seg_postings, blob_max);
}

pub unsafe fn sift_rs_ib_fields(b: *mut RsInvBuf, nfields: c_int) -> Result<(), SiftError> {
    // SAFETY: caller provides valid `b`.
    unsafe { (*b).0.set_fields(nfields) }
}

pub unsafe fn sift_rs_ib_attrs(b: *mut RsInvBuf, layout: u16) -> Result<(), SiftError> {
    // SAFETY: caller provides valid `b`.
    unsafe { (*b).0.set_attrs(layout) }
}

pub unsafe fn sift_rs_ib_lifecycle(b: *mut RsInvBuf, which: c_int, bytes: usize, fill: usize) {
    // SAFETY: caller provides valid `b`.
    let d = unsafe { &mut (*b).0 };
    match which {
        0 => d.park(),
        1 => d.reset(),
        2 => d.set_build_limit(bytes, fill),
        _ => {}
    }
}

pub unsafe fn sift_rs_ib_full(b: *const RsInvBuf, pool_max: u32, run_docs_limit: u32, dict_max: u64) -> bool {
    // SAFETY: caller provides valid `b`.
    unsafe { (*b).0.is_full(pool_max, run_docs_limit, dict_max) }
}

pub unsafe fn sift_rs_ib_fits(b: *const RsInvBuf, nterms: c_int, textlen: usize, pool_max: u32) -> bool {
    // SAFETY: caller provides valid `b`.
    unsafe { (*b).0.fits(nterms, textlen, pool_max) }
}

pub fn sift_rs_ib_stat(b: &RsInvBuf, which: c_int) -> usize {
    let d = &b.0;
    match which {
        0 => d.small_doc,
        1 => d.spill_space(),
        2 => d.budget,
        3 => d.nf as usize,
        4 => usize::from(d.attr_layout),
        5 => usize::from(d.positions),
        6 => usize::from(d.f21),
        7 => usize::from(d.ndocs == 0),
        8 => d.allocated_bytes(),
        _ => 0,
    }
}

pub fn sift_rs_ib_after(b: &RsInvBuf, key: u64) -> bool {
    b.0.after(key)
}

pub unsafe fn sift_rs_ib_write_fits(b: *const RsInvBuf, available: usize) -> bool {
    // SAFETY: caller provides valid `b`.
    unsafe { (*b).0.write_fits(available) }
}

pub fn sift_rs_ib_admit(
    b: &RsInvBuf,
    terms: &mut [SiftTermFreq<'_>],
    pool_max: u32,
    small_overhead: usize,
    available: usize,
) -> bool {
    with_inputs(terms, |inputs| b.0.admit(inputs, pool_max, small_overhead, available))
}

/// The columns that an index includes, for one row.
#[derive(Copy, Clone, Debug, Default)]
pub struct RowAttributes<'v> {
    pub values: &'v [i64],
    pub nulls: u8,
}

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_ib_add(
    b: &mut RsInvBuf,
    host: &mut impl InvHost,
    key: u64,
    terms: &mut [SiftTermFreq<'_>],
    dl: u32,
    attributes: RowAttributes<'_>,
    resolve_first: bool,
    pool_max: u32,
    run_docs_limit: u32,
    dict_max: u64,
) -> Result<bool, SiftError> {
    let RowAttributes { values, nulls } = attributes;
    let values = &values[..values.len().min(b.0.nattrs())];
    with_inputs(terms, |inputs| {
        if resolve_first {
            b.0.resolve_only(inputs);
        }
        b.0.add_attrs(host, key, inputs, dl, values, nulls, pool_max, run_docs_limit, dict_max)
    })
}

pub fn sift_rs_ib_write(b: &mut RsInvBuf, host: &mut impl InvHost) -> Result<(), SiftError> {
    b.0.write_segment(host)
}

pub fn sift_rs_ib_spill(b: &mut RsInvBuf, host: &mut impl InvHost) -> Result<SpillRunMeta, SiftError> {
    b.0.spill_run(host)
}
