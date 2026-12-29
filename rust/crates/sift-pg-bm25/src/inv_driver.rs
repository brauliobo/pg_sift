use crate::SiftTermFreq;
use crate::guard::opt_slice;
use core::ffi::c_int;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::inv_driver::{InvDriver, InvHost};
use sift_host::SiftError;

#[repr(C)]
#[derive(Debug)]
pub struct RsInvBuf(pub(crate) InvDriver);

#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSpillMeta {
    pub ndocs: u32,
    pub sum_dl: u64,
    pub sum_fdl: [u64; SIFT_MAX_FIELDS],
    pub maxdf: u64,
    pub maxblob: u64,
    pub dict_bytes: u64,
}

fn build_inputs<'a>(terms: &'a [SiftTermFreq]) -> Vec<InvTermInput<'a>> {
    // SAFETY: each `SiftTermFreq` carries valid `term`/`len` and optional `pos`/`poslen` buffers.
    unsafe {
        let mut out = Vec::with_capacity(terms.len());
        for t in terms {
            let tbytes = opt_slice(t.term.cast::<u8>(), t.len as usize);
            let pos = if t.pos.is_null() {
                None
            } else {
                Some(opt_slice(t.pos, t.poslen as usize))
            };
            out.push(InvTermInput {
                term: tbytes,
                hash: t.hash,
                tf: t.tf,
                pos,
                r#ref: t.r#ref,
            });
        }
        out
    }
}

pub fn sift_rs_ib_new(
    budget: usize,
    positions: bool,
    seg_postings: u64,
    blob_max: u64,
    pool_max: u32,
) -> *mut RsInvBuf {
    Box::into_raw(Box::new(RsInvBuf(InvDriver::new(
        budget,
        positions,
        seg_postings,
        blob_max,
        pool_max,
    ))))
}

pub unsafe fn sift_rs_ib_drop(b: *mut RsInvBuf) {
    if !b.is_null() {
        // SAFETY: `b` was allocated via `Box::into_raw` in `sift_rs_ib_new`.
        drop(unsafe { Box::from_raw(b) });
    }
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

pub unsafe fn sift_rs_ib_full(
    b: *const RsInvBuf,
    pool_max: u32,
    run_docs_limit: u32,
    dict_max: u64,
) -> bool {
    // SAFETY: caller provides valid `b`.
    unsafe { (*b).0.is_full(pool_max, run_docs_limit, dict_max) }
}

pub unsafe fn sift_rs_ib_fits(
    b: *const RsInvBuf,
    nterms: c_int,
    textlen: usize,
    pool_max: u32,
) -> bool {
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

pub unsafe fn sift_rs_ib_admit(
    b: *const RsInvBuf,
    terms: &mut [SiftTermFreq],
    nterms: c_int,
    pool_max: u32,
    small_overhead: usize,
    available: usize,
) -> bool {
    let _nu = nterms.max(0) as usize;
    // SAFETY: caller provides valid `b`.
    let d = unsafe { &(*b).0 };
    let (ok, refs) = {
        let mut inputs = build_inputs(terms);
        let ok = d.admit(&mut inputs, pool_max, small_overhead, available);
        let refs: Vec<u32> = inputs.iter().map(|inp| inp.r#ref).collect();
        (ok, refs)
    };
    for (t, r) in terms.iter_mut().zip(refs) {
        t.r#ref = r;
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_ib_add(
    b: &mut RsInvBuf,
    host: &mut impl InvHost,
    key: u64,
    terms: &mut [SiftTermFreq],
    nterms: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
    resolve_first: bool,
    pool_max: u32,
    run_docs_limit: u32,
    dict_max: u64,
) -> Result<bool, SiftError> {
    let _nu = nterms.max(0) as usize;
    let d = &mut b.0;
    let na = d.nattrs();
    // SAFETY: `attrs` has `na` elements when non-null.
    let attr_s = unsafe { opt_slice(attrs, na) };
    if resolve_first {
        let mut inputs = build_inputs(terms);
        d.resolve_only(&mut inputs);
        return d.add_attrs(
            host,
            key,
            &mut inputs,
            dl,
            attr_s,
            nulls,
            pool_max,
            run_docs_limit,
            dict_max,
        );
    }
    let (full, refs) = {
        let mut inputs = build_inputs(terms);
        let full = d.add_attrs(
            host,
            key,
            &mut inputs,
            dl,
            attr_s,
            nulls,
            pool_max,
            run_docs_limit,
            dict_max,
        )?;
        let refs: Vec<u32> = inputs.iter().map(|inp| inp.r#ref).collect();
        (full, refs)
    };
    for (t, r) in terms.iter_mut().zip(refs) {
        t.r#ref = r;
    }
    Ok(full)
}

pub fn sift_rs_ib_write(b: &mut RsInvBuf, host: &mut impl InvHost) -> Result<(), SiftError> {
    b.0.write_segment(host)
}

pub fn sift_rs_ib_spill(
    b: &mut RsInvBuf,
    host: &mut impl InvHost,
) -> Result<SiftSpillMeta, SiftError> {
    let m = b.0.spill_run(host)?;
    Ok(SiftSpillMeta {
        ndocs: m.ndocs,
        sum_dl: m.sum_dl,
        sum_fdl: m.sum_fdl,
        maxdf: m.maxdf,
        maxblob: m.maxblob,
        dict_bytes: m.dict_bytes,
    })
}
