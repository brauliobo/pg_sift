use crate::SiftTermFreq;
use core::ffi::c_int;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::inv_driver::{InvDriver, InvHost, SpillRunMeta};
use sift_host::SiftError;

#[repr(C)]
#[derive(Debug)]
pub struct RsInvBuf(pub(crate) InvDriver);

/// The terms of a document as a buffer takes them.
pub(crate) fn buffer_terms<'t>(terms: &[SiftTermFreq<'t>]) -> Vec<InvTermInput<'t>> {
    let input = |t: &SiftTermFreq<'t>| InvTermInput {
        term: t.term(),
        hash: t.hash,
        tf: t.tf,
        pos: t.positions(),
        r#ref: t.r#ref,
    };
    terms.iter().map(input).collect()
}

/// Runs `add` with the terms, and keeps in them where the buffer found each one.
fn with_inputs<R>(terms: &mut [SiftTermFreq<'_>], add: impl FnOnce(&mut [InvTermInput<'_>]) -> R) -> R {
    let mut inputs = buffer_terms(terms);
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

pub fn sift_rs_ib_f21(b: &mut RsInvBuf, f21: bool, seg_postings: u64, blob_max: u64) {
    b.0.set_f21(f21, seg_postings, blob_max);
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

pub fn sift_rs_ib_spill(b: &mut RsInvBuf, host: &mut impl InvHost) -> Result<SpillRunMeta, SiftError> {
    b.0.spill_run(host)
}
