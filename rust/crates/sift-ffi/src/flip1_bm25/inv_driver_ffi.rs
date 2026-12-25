//! Thin C-ABI shim for `SiftInvBuf` (`src/bm25/bridge/inv.c`) backed by
//! `#![forbid(unsafe_code)]` `sift_bm25::inv_driver`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::inv_driver::{InvDriver, InvHost};
use sift_host::SiftError;

use crate::bm25_engine::SiftTermFreq;
use crate::ffi_guard;
use crate::flip1_bm25::{cb_call_term, cb_call_unit, cb_missing, cb_status_ok};
use crate::guard::opt_slice;

/// Opaque Rust handle owning `InvDriver`.
#[derive(Debug)]
pub struct RsInvBuf(InvDriver);

/// Host callbacks supplied by `src/bm25/bridge/inv.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftInvHostOps {
    pub check_reserve: Option<
        unsafe extern "C" fn(*mut c_void, usize, usize, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub check_interrupts: Option<unsafe extern "C" fn(*mut SiftErrBuf) -> SiftStatus>,
    pub segw_add_docs: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const u64,
            *const u16,
            *const u16,
            *const i64,
            *const u8,
            c_int,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub segw_begin_term: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub segw_put_postings: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const u64,
            *const u8,
            *const u16,
            *const u8,
            *const u32,
            c_int,
            bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub segw_end_term: Option<unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus>,
    pub run_sample: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub run_put:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *mut SiftErrBuf) -> SiftStatus>,
}

/// Output summary from `sift_rs_ib_spill`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSpillMetaC {
    pub ndocs: u32,
    pub sum_dl: u64,
    pub sum_fdl: [u64; SIFT_MAX_FIELDS],
    pub maxdf: u64,
    pub maxblob: u64,
    pub dict_bytes: u64,
}

struct InvHostAdapter {
    ctx: *mut c_void,
    ops: SiftInvHostOps,
}

impl InvHost for InvHostAdapter {
    fn check_reserve(
        &mut self,
        build_limit: usize,
        extra_bytes: usize,
        rs_live: usize,
    ) -> Result<(), SiftError> {
        if let Some(cb) = self.ops.check_reserve {
            let mut eb = SiftErrBuf::default();
            // SAFETY: wraps `inv_reserve` in `R3_TRY`.
            let st = unsafe { cb(self.ctx, build_limit, extra_bytes, rs_live, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
        Ok(())
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        if let Some(cb) = self.ops.check_interrupts {
            let mut eb = SiftErrBuf::default();
            // SAFETY: wraps `CHECK_FOR_INTERRUPTS` in `R3_TRY`.
            let st = unsafe { cb(&mut eb) };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
        Ok(())
    }

    fn segw_add_docs(
        &mut self,
        keys: &[u64],
        dl: &[u16],
        fdl: Option<&[u16]>,
        attrs: Option<&[i64]>,
        nulls: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        let cb = self.ops.segw_add_docs.ok_or_else(|| SiftError::Invariant {
            msg: "missing segw_add_docs".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `sift_segw_add_docs_attrs` in `R3_TRY`.
        let st = unsafe {
            cb(
                self.ctx,
                keys.as_ptr(),
                dl.as_ptr(),
                fdl.map_or(ptr::null(), |s| s.as_ptr()),
                attrs.map_or(ptr::null(), |s| s.as_ptr()),
                nulls.map_or(ptr::null(), |s| s.as_ptr()),
                keys.len() as c_int,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn segw_begin_term(&mut self, term: &[u8], haspos: bool) -> Result<(), SiftError> {
        super::cb_call_term_arg(
            self.ops.segw_begin_term,
            self.ctx,
            term,
            haspos,
            "segw_begin_term",
        )
    }

    fn segw_put_postings(
        &mut self,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        pos: &[u8],
        plen: &[u32],
        haspos: bool,
    ) -> Result<(), SiftError> {
        let cb = self
            .ops
            .segw_put_postings
            .ok_or_else(|| cb_missing("segw_put_postings"))?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `batch_put` loop in `R3_TRY`.
        cb_status_ok(
            unsafe {
                cb(
                    self.ctx,
                    keys.as_ptr(),
                    tf.as_ptr(),
                    dl.as_ptr(),
                    pos.as_ptr(),
                    plen.as_ptr(),
                    keys.len() as c_int,
                    haspos,
                    &mut eb,
                )
            },
            &eb,
        )
    }

    fn segw_end_term(&mut self) -> Result<(), SiftError> {
        cb_call_unit(self.ops.segw_end_term, self.ctx, "segw_end_term")
    }

    fn run_sample(&mut self, term: &[u8]) -> Result<(), SiftError> {
        cb_call_term(self.ops.run_sample, self.ctx, term, "run_sample")
    }

    fn run_put(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let cb = self.ops.run_put.ok_or_else(|| SiftError::Invariant {
            msg: "missing run_put".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        // SAFETY: wraps `io_put` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, data.as_ptr(), data.len() as c_int, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }
}

unsafe fn build_inputs<'a>(terms: &'a [SiftTermFreq]) -> Vec<InvTermInput<'a>> {
    let mut out = Vec::with_capacity(terms.len());
    for t in terms {
        // SAFETY: `t.term[..t.len]` is valid per C-ABI.
        let tbytes = unsafe { opt_slice(t.term.cast::<u8>(), t.len as usize) };
        let pos = if t.pos.is_null() {
            None
        } else {
            // SAFETY: `t.pos[..t.poslen]` is valid when non-null per C-ABI.
            Some(unsafe { opt_slice(t.pos, t.poslen as usize) })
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

/// Allocates a `RsInvBuf`.
pub extern "C" fn sift_rs_ib_new(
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

/// Drops a `RsInvBuf`.
///
/// # Safety
/// `b` must be null or returned by `sift_rs_ib_new`.
pub unsafe extern "C" fn sift_rs_ib_drop(b: *mut RsInvBuf) {
    if !b.is_null() {
        // SAFETY: `b` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(b) });
    }
}

/// Updates f21 flag and `maxdf_full`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_ib_f21(
    b: *mut RsInvBuf,
    f21: bool,
    seg_postings: u64,
    blob_max: u64,
) {
    // SAFETY: `b` is valid.
    unsafe { (*b).0.set_f21(f21, seg_postings, blob_max) };
}

/// Configures field count (`sift_inv_fields`).
///
/// # Safety
/// `b` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ib_fields(
    b: *mut RsInvBuf,
    nfields: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        unsafe { (*b).0.set_fields(nfields) }
    })
}

/// Configures attribute layout (`sift_inv_attrs`).
///
/// # Safety
/// `b` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ib_attrs(
    b: *mut RsInvBuf,
    layout: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        unsafe { (*b).0.set_attrs(layout) }
    })
}

/// Parks / unparks / sets build limit on `RsInvBuf` (`which`: 0=park, 1=unpark, 2=set_build_limit).
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_ib_lifecycle(
    b: *mut RsInvBuf,
    which: c_int,
    bytes: usize,
    fill: usize,
) {
    // SAFETY: `b` is valid.
    let d = unsafe { &mut (*b).0 };
    match which {
        0 => d.park(),
        1 => d.reset(),
        2 => d.set_build_limit(bytes, fill),
        _ => {}
    }
}

/// Queries scalar properties of `RsInvBuf`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_ib_full(
    b: *const RsInvBuf,
    pool_max: u32,
    run_docs_limit: u32,
    dict_max: u64,
) -> bool {
    // SAFETY: `b` is valid.
    unsafe { (*b).0.is_full(pool_max, run_docs_limit, dict_max) }
}

/// Checks `sift_inv_fits`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_ib_fits(
    b: *const RsInvBuf,
    nterms: c_int,
    textlen: usize,
    pool_max: u32,
) -> bool {
    // SAFETY: `b` is valid.
    unsafe { (*b).0.fits(nterms, textlen, pool_max) }
}

/// Queries scalar getters (`which`: 0=small_doc, 1=spill_space, 2=budget, 3=nf, 4=attr_layout, 5=positions, 6=f21, 7=empty).
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_ib_stat(b: *const RsInvBuf, which: c_int) -> usize {
    // SAFETY: `b` is valid.
    let d = unsafe { &(*b).0 };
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

/// Checks `sift_inv_after`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_ib_after(b: *const RsInvBuf, key: u64) -> bool {
    // SAFETY: `b` is valid.
    unsafe { (*b).0.after(key) }
}

/// Checks `sift_inv_write_fits`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_ib_write_fits(b: *const RsInvBuf, available: usize) -> bool {
    // SAFETY: `b` is valid.
    unsafe { (*b).0.write_fits(available) }
}

/// Checks `sift_inv_admit` (resolves terms in place and checks available memory).
///
/// # Safety
/// `b` and `terms[..nterms]` must be valid.
pub unsafe extern "C" fn sift_rs_ib_admit(
    b: *const RsInvBuf,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    pool_max: u32,
    small_overhead: usize,
    available: usize,
) -> bool {
    let nu = nterms.max(0) as usize;
    // SAFETY: `b` and `terms[..nu]` are valid.
    let (d, tslice) = unsafe { (&(*b).0, crate::guard::opt_slice_mut(terms, nu)) };
    let (ok, refs) = {
        // SAFETY: `tslice` term/pos pointers remain valid for the duration of `admit`.
        let mut inputs = unsafe { build_inputs(tslice) };
        let ok = d.admit(&mut inputs, pool_max, small_overhead, available);
        let refs: Vec<u32> = inputs.iter().map(|inp| inp.r#ref).collect();
        (ok, refs)
    };
    for (t, r) in tslice.iter_mut().zip(refs) {
        t.r#ref = r;
    }
    ok
}

/// Adds a document (`sift_inv_add` / `sift_inv_add_attrs`).
///
/// # Safety
/// All pointers and slices must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ib_add(
    b: *mut RsInvBuf,
    ctx: *mut c_void,
    ops: *const SiftInvHostOps,
    key: u64,
    terms: *mut SiftTermFreq,
    nterms: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
    resolve_first: bool,
    pool_max: u32,
    run_docs_limit: u32,
    dict_max: u64,
    full_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = nterms.max(0) as usize;
        // SAFETY: caller provides valid pointers.
        let (d, ops_v, tslice) =
            unsafe { (&mut (*b).0, *ops, crate::guard::opt_slice_mut(terms, nu)) };
        let na = d.nattrs();
        // SAFETY: `attrs[..na]` is valid when `na > 0`.
        let attr_s = unsafe { opt_slice(attrs, na) };
        let (full, refs) = {
            // SAFETY: `tslice` term/pos pointers remain valid for the duration of `add_attrs`.
            let mut inputs = unsafe { build_inputs(tslice) };
            if resolve_first {
                d.resolve_only(&mut inputs);
            }
            let mut host = InvHostAdapter { ctx, ops: ops_v };
            let full = d.add_attrs(
                &mut host,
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
        for (t, r) in tslice.iter_mut().zip(refs) {
            t.r#ref = r;
        }
        // SAFETY: `full_out` is writable.
        unsafe { *full_out = full };
        Ok(())
    })
}

/// Writes `RsInvBuf` directly to a segment (`sift_inv_write_tracked`).
///
/// # Safety
/// `b`, `ops`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ib_write(
    b: *mut RsInvBuf,
    ctx: *mut c_void,
    ops: *const SiftInvHostOps,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` and `ops` are valid.
        let (d, ops_v) = unsafe { (&mut (*b).0, *ops) };
        let mut host = InvHostAdapter { ctx, ops: ops_v };
        d.write_segment(&mut host)
    })
}

/// Spills `RsInvBuf` to a sorted run (`spill_to`).
///
/// # Safety
/// `b`, `ops`, `meta_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ib_spill(
    b: *mut RsInvBuf,
    ctx: *mut c_void,
    ops: *const SiftInvHostOps,
    meta_out: *mut SiftSpillMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` and `ops` are valid.
        let (d, ops_v) = unsafe { (&mut (*b).0, *ops) };
        let mut host = InvHostAdapter { ctx, ops: ops_v };
        let m = d.spill_run(&mut host)?;
        // SAFETY: `meta_out` is writable.
        unsafe {
            *meta_out = SiftSpillMetaC {
                ndocs: m.ndocs,
                sum_dl: m.sum_dl,
                sum_fdl: m.sum_fdl,
                maxdf: m.maxdf,
                maxblob: m.maxblob,
                dict_bytes: m.dict_bytes,
            };
        }
        Ok(())
    })
}
