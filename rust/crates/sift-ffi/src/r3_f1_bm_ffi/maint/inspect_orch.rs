//! Rust inspection, stats, repair, and overflow-reap loops for Format 1 maintenance
//! (`maint/{funcs,vacuum,overlay}.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_cstr_to_text, sift_cpg_srf_put, sift_host_pg_mcxt_reset,
};
use crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict;
use crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_reap_overflow;
use crate::r3_f1_bm_ffi::seg::pagg::sift_rs_cseg_preagg_bytes;
use crate::r3_f1_bm_ffi::seg::prune::sift_rs_cseg_preagg_units;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_cseg_close, sift_rs_cseg_live_rows, sift_rs_cseg_open, sift_rs_cseg_unit,
};
use crate::r3_f1_bm_ffi::seg::vers_live::{sift_rs_cseg_live_audit, sift_rs_cseg_live_repair};
use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, SiftLiveAuditC};
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_summary;

const SIFT_SEG_WBUF_OPEN: u8 = 2;
const SIFT_SEG_WBUF_SEALED: u8 = 3;
const SIFT_SEG_TOMB: u8 = 4;
const SIFT_SEG_DIRTY: u16 = 0x0001;
const SIFT_SEG_SCOPE: u16 = 0x0008;
const SIFT_SEG_KEYED: u16 = 0x0800;
const SIFT_COL_FORMAT_KEYED: u8 = 17;
const SIFT_COL_FORMAT_M1: u8 = 52;

fn cstr_datum(s: &str) -> Result<usize, SiftError> {
    let mut d = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast::<c_char>(), s.len() as c_int, &mut d, eb)
    })?;
    Ok(d)
}

fn cptr_datum(s: *const c_char) -> Result<usize, SiftError> {
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    let mut d = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(
            bytes.as_ptr().cast::<c_char>(),
            bytes.len() as c_int,
            &mut d,
            eb,
        )
    })?;
    Ok(d)
}

fn put_row<const N: usize>(
    rsi: *mut c_void,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), eb) })
}

/// C-ABI mirror of `SiftIndexStats` (`src/core/explain.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftIndexStatsC {
    pub segments: i64,
    pub buffered_rows: i64,
    pub rows: i64,
    pub dead_rows: i64,
}

/// Rust implementation of `sift_col_stats` segment loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_stats_scan(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    st: *mut SiftIndexStatsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let out = unsafe { &mut *st };
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0 {
                let mut seg: *mut SiftColSegmentC = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg, eb) })?;
                let mut live = 0u64;
                let r = host_try(|eb| unsafe { sift_rs_cseg_live_rows(seg, &mut live, eb) });
                let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
                r?;
                cl?;
                out.segments += 1;
                out.rows += e.ndocs as i64;
                out.dead_rows += (e.ndocs.saturating_sub(live)) as i64;
            } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut nr, mut np) = (0u64, 0u64);
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_summary(index, e as *const _ as *const _, &mut nr, &mut np, eb)
                })?;
                out.buffered_rows += nr as i64;
            }
        }
        Ok(())
    })
}

/// Rust implementation of `maint_reap_overflow` segment loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_reap_overflow_scan(
    index: *mut c_void,
    scx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    ord: *const c_int,
    n: c_int,
    dead_fn: *const c_void,
    dead_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        for k in 0..(n.max(0) as usize) {
            let idx = unsafe { *ord.add(k) } as usize;
            let e = unsafe { &*segs.add(idx) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(index, e, scx, &mut seg, eb) })?;
            let mut dummy = 0i64;
            let r = host_try(|eb| unsafe {
                sift_rs_cseg_reap_overflow(seg, dead_fn, dead_arg, &mut dummy, eb)
            });
            let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
            r?;
            cl?;
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(scx, eb) })?;
        }
        Ok(())
    })
}

/// Rust implementation of `sift_col_repair` segment loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_repair_scan(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    dry: bool,
    gate_cb: unsafe extern "C" fn(gate: c_int),
    rsi: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            unsafe { gate_cb(15) };
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg, eb) })?;
            let mut a: SiftLiveAuditC = unsafe { MaybeUninit::zeroed().assume_init() };
            let r = if dry {
                host_try(|eb| unsafe { sift_rs_cseg_live_audit(seg, &mut a, eb) })
            } else {
                host_try(|eb| unsafe { sift_rs_cseg_live_repair(seg, &mut a, eb) })
            };
            let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
            r?;
            cl?;
            unsafe { gate_cb(16) };
            if a.pages_damaged == 0 && a.units_lost == 0 && a.ndead_header == a.cleared {
                continue;
            }
            put_row(
                rsi,
                [
                    e.seg_gen as usize,
                    a.pages_damaged as usize,
                    a.units_lost as usize,
                    a.ndead_header as usize,
                    a.cleared as usize,
                ],
                [false; 5],
            )?;
        }
        Ok(())
    })
}

/// Rust implementation of `sift_col_f1_index_info` segment aggregation loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_index_info_scan(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    plain_segs: *mut SiftSegEntry,
    nplain_out: *mut c_int,
    rows_out: *mut i64,
    bytes_out: *mut i64,
    units_out: *mut i64,
    pb_out: *mut i64,
    pu_out: *mut i64,
    nwbuf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (mut rows, mut bytes, mut units, mut pb, mut pu) = (0i64, 0i64, 0i64, 0i64, 0i64);
        let mut nwbuf: c_int = 0;
        let mut nplain: c_int = 0;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_IMMUTABLE {
                let mut seg: *mut SiftColSegmentC = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg, eb) })?;
                let (mut s_pb, mut s_pu) = (0u64, 0u32);
                let step = (|| -> Result<(), SiftError> {
                    host_try(|eb| unsafe { sift_rs_cseg_preagg_bytes(seg, &mut s_pb, eb) })?;
                    host_try(|eb| unsafe { sift_rs_cseg_preagg_units(seg, &mut s_pu, eb) })
                })();
                let nsb = unsafe { (*seg).nsb };
                let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
                step?;
                cl?;
                if (e.flags & SIFT_SEG_SCOPE) == 0 {
                    rows += e.ndocs as i64;
                }
                bytes += e.bytes as i64;
                pb += s_pb as i64;
                pu += i64::from(s_pu);
                let keyed = (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED;
                if keyed {
                    units += i64::from(nsb);
                } else {
                    unsafe { *plain_segs.add(nplain as usize) = *e };
                    nplain += 1;
                }
            } else if e.kind != SIFT_SEG_TOMB {
                nwbuf += 1;
            }
        }
        unsafe {
            *nplain_out = nplain;
            *rows_out = rows;
            *bytes_out = bytes;
            *units_out = units;
            *pb_out = pb;
            *pu_out = pu;
            *nwbuf_out = nwbuf;
        }
        Ok(())
    })
}

/// Rust implementation of `sift_col_f1_leaves` segment+unit+dict tally loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_leaves_scan(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    sc: *const SiftColSchema,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    unit_tally_cb: unsafe extern "C" fn(
        rec: *const u8,
        len: u32,
        sc: *const SiftColSchema,
        ch: *mut i64,
        by: *mut i64,
        ok_out: *mut bool,
    ),
    ch: *mut i64,
    by: *mut i64,
    dn: *mut i64,
    db: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ncols = unsafe { (*sc).ncols.max(0) as usize };
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            unsafe {
                crate::r3_f1_bm_ffi::seg::with_open_seg(index, e, mcxt, |seg| {
                    let nsb = (*seg).nsb;
                    for u in 0..nsb {
                        let mut len = 0u32;
                        let mut rec: *const u8 = ptr::null();
                        host_try(|eb| sift_rs_cseg_unit(seg, u, &mut len, &mut rec, eb))?;
                        let mut ok = false;
                        unit_tally_cb(rec, len, sc, ch, by, &mut ok);
                        if !ok {
                            return Err(SiftError::CorruptIndex {
                                msg: format!("Unit {u} of segment {} does not parse.", e.seg_gen),
                                detail: String::new(),
                            });
                        }
                    }
                    for c in 0..ncols {
                        let mut d: *mut SiftCDictC = ptr::null_mut();
                        host_try(|eb| sift_rs_cseg_dict(seg, c as c_int, &mut d, eb))?;
                        if !d.is_null() {
                            let dr = &*d;
                            *dn.add(c) += i64::from(dr.n);
                            *db.add(c) += (dr.nbytes as i64) + i64::from(dr.n + 1) * 4;
                        }
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    })
}

/// Rust helper for `r3_buf_share_due` (sums buffered rows across open/sealed wbufs).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_buf_rows(
    index: *mut c_void,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    buf_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut buf = 0u64;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut nr, mut np) = (0u64, 0u64);
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_summary(index, e as *const _ as *const _, &mut nr, &mut np, eb)
                })?;
                buf += nr;
            }
        }
        unsafe { *buf_out = buf };
        Ok(())
    })
}

/// Rust implementation of `sift_col_f1_segments` SRF loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_segments_sql(
    rsi: *mut c_void,
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    tomb_entries: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            let mut v = [0usize; 12];
            let mut nl = [false; 12];
            v[0] = e.seg_gen as usize;
            let kind_s = match e.kind {
                SIFT_SEG_IMMUTABLE => "immutable",
                SIFT_SEG_TOMB => "tombstones",
                SIFT_SEG_WBUF_OPEN => "buffer",
                _ => "sealed buffer",
            };
            v[1] = cstr_datum(kind_s)?;
            if e.kind == SIFT_SEG_IMMUTABLE {
                let mut seg: *mut SiftColSegmentC = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg, eb) })?;
                let (mut live, mut pb) = (0u64, 0u64);
                let step = (|| -> Result<(), SiftError> {
                    host_try(|eb| unsafe { sift_rs_cseg_live_rows(seg, &mut live, eb) })?;
                    host_try(|eb| unsafe { sift_rs_cseg_preagg_bytes(seg, &mut pb, eb) })
                })();
                let nsb = unsafe { (*seg).nsb };
                let nextents = unsafe { (*(*seg).hdr).nextents };
                let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
                step?;
                cl?;
                v[2] = e.ndocs as usize;
                v[3] = e.bytes as usize;
                v[4] = e.sb_lo as usize;
                v[5] = e.sb_hi as usize;
                v[6] = nsb as usize;
                v[7] = usize::from((e.flags & SIFT_SEG_DIRTY) != 0);
                v[8] = e.ndocs.saturating_sub(live) as usize;
                v[9] = nextents as usize;
                v[10] = usize::from(e.format);
                v[11] = pb as usize;
            } else if e.kind == SIFT_SEG_TOMB {
                v[2] = tomb_entries as usize;
                for k in [3, 4, 5, 6, 7, 8, 9, 11] {
                    nl[k] = true;
                }
                v[10] = usize::from(e.format);
                nl[10] = e.format < SIFT_COL_FORMAT_M1;
            } else {
                let (mut nr, mut np) = (0u64, 0u64);
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_summary(index, e as *const _ as *const _, &mut nr, &mut np, eb)
                })?;
                v[2] = nr as usize;
                v[3] = (np * (BLCKSZ as u64)) as usize;
                for k in [4, 5, 6, 7, 8, 9, 11] {
                    nl[k] = true;
                }
                v[10] = usize::from(e.format);
                nl[10] = e.format < SIFT_COL_FORMAT_M1;
            }
            put_row(rsi, v, nl)?;
        }
        Ok(())
    })
}

/// Emits `sift_col_f1_leaves` rows into `rsi`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_leaves_emit(
    rsi: *mut c_void,
    sc: *const SiftColSchema,
    paths: *const *const c_char,
    types: *const *const c_char,
    ch: *const i64,
    by: *const i64,
    db: *const i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ncols = unsafe { (*sc).ncols.max(0) as usize };
        for c in 0..ncols {
            let def = unsafe { &*(*sc).cols.add(c) };
            let mut v = [0usize; 11];
            v[0] = c;
            v[1] = cptr_datum(unsafe { *paths.add(c) })?;
            v[2] = cstr_datum(if def.kind == SIFT_COLK_GROUP {
                "group"
            } else {
                "scalar"
            })?;
            v[3] = cptr_datum(unsafe { *types.add(c) })?;
            for e in 0..5 {
                v[4 + e] = unsafe { *ch.add(c * 5 + e) } as usize;
            }
            v[9] = unsafe { *by.add(c) } as usize;
            v[10] = unsafe { *db.add(c) } as usize;
            put_row(rsi, v, [false; 11])?;
        }
        Ok(())
    })
}

/// C-ABI extent row passed between `sift_store_extent_map` and Rust sorting/emission.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct R3ExtRowC {
    pub what: *const c_char,
    pub seg_gen: u64,
    pub start: u32,
    pub _pad0: u32,
    pub nblocks: u64,
    pub pending: bool,
    pub _pad1: [u8; 7],
}

/// Sorts extent rows by `start` block and emits them into `rsi` (`sift_col_f1_extents`).
///
/// # Safety
/// `rows` must have `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_extents_emit(
    rsi: *mut c_void,
    rows: *mut R3ExtRowC,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        if nu > 0 {
            let slice = unsafe { core::slice::from_raw_parts_mut(rows, nu) };
            slice.sort_by_key(|r| r.start);
            for r in slice.iter() {
                let what_s = unsafe { CStr::from_ptr(r.what) }.to_bytes();
                let is_free = what_s == b"free extent";
                let wd = cptr_datum(r.what)?;
                put_row(
                    rsi,
                    [
                        wd,
                        r.seg_gen as usize,
                        r.start as usize,
                        r.nblocks as usize,
                        usize::from(r.pending),
                    ],
                    [false, r.seg_gen == 0, false, false, !is_free],
                )?;
            }
        }
        Ok(())
    })
}
