//! Live C-ABI cutover for `src/col/skip/probe.c`, backed by `sift_granule::skip`
//! and `sift_simd::sbbf`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::{
    SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_ICONTAINS,
    SIFT_COLOP_IEQ, SIFT_COLOP_IIN, SIFT_COLOP_IN, SIFT_COLOP_IPREFIX, SIFT_COLOP_ISNULL,
    SIFT_COLOP_JSON_TYPE, SIFT_COLOP_KEY_EXISTS, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE,
    SIFT_COLOP_NOTCONTAINS, SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX,
    SIFT_COLOP_SHAPE, SIFT_COLOP_SUFFIX, SIFT_COLS_INT, SIFT_COLS_STR,
};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_granule::skip::{
    SKIP_BLOOM_MAX_PROBES, SKIP_GRAN_EMPTY, SKIP_GRAN_NONE, SKIP_GRAN_PRESENT, SKIP_MAGIC,
    SKIP_NKINDS, SKIP_SPAN, SKIP_VERSION, SkipColDesc, SkipIndexHeader, SkipKind, skip_hash_bytes,
    skip_hash_i64, skip_hash_trigram, skip_trigram,
};
use sift_sketches::{SBBF_BLOCK_BYTES, SbbfView};

use crate::c_host::{sift_host_check_interrupts, sift_host_realloc};
use crate::f2d_storage_ffi::abi::{
    CColPred, CDictPredCache, CSecDirEntry, PG_MAX_ALLOC_SIZE, SEC_SKIP_INDEX, pg_alloc, pg_free,
    sift_f2d_col_def_is_net_or_usable, sift_f2d_col_def_store, sift_f2d_collation_undecided,
    sift_f2d_current_mcxt, sift_f2d_part_read_sec_bytes_try, sift_f2d_part_section,
    sift_f2d_pred_i64_set_try, sift_f2d_undecided,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err};
use crate::ffi_guard;

const SKIP_SPAN_SLOTS: usize = 4;
const SKIP_SPAN_BYTES: usize = 4 * 8192;
const MAX_TRIGRAMS: usize = 32;
const SKIP_CHECK_CHUNK: usize = 4096;

use crate::f2::storage::abi::consts::SIFT_SKIP_ALL_MATCH;
use crate::f2::storage::abi::consts::SIFT_SKIP_MAY_MATCH;
use crate::f2::storage::abi::consts::SIFT_SKIP_PRUNE;

#[inline]
const fn maxalign64(n: u64) -> u64 {
    (n + 7) & !7
}

#[repr(C)]
#[derive(Debug)]
struct EntryMeta {
    off: *mut u32,
    flags: *mut u8,
}

#[repr(C)]
#[derive(Debug)]
struct SkipSpan {
    from: u64,
    to: u64,
    bytes: *mut u8,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSkipReader {
    cx: *mut HostMemCtx,
    sec: CSecDirEntry,
    h: SkipIndexHeader,
    desc: *mut SkipColDesc,
    meta: *mut EntryMeta,
    buf: *mut u8,
    buf_cap: u64,
    span: [SkipSpan; SKIP_SPAN_SLOTS],
}

#[repr(C)]
#[derive(Debug)]
pub struct CSkipQuery {
    p: *const CColPred,
    is_int: bool,
    ent: [c_int; SKIP_NKINDS + 1],
    hashes: *mut u64,
    nhashes: u32,
    ivals: *const i64,
    nivals: u32,
    tri: [u64; MAX_TRIGRAMS],
    ntri: u32,
    dict: *const CDictPredCache,
}

fn find_entry(r: &CSkipReader, col: i32, kind: SkipKind) -> c_int {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let descs = unsafe { slice::from_raw_parts(r.desc, r.h.nentries as usize) };
    for (i, d) in descs.iter().enumerate() {
        if i32::from(d.col) == col && d.kind == (kind as u8) {
            return i as c_int;
        }
    }
    -1
}

fn windows(s: &[u8], ascii_only: bool, out: &mut [u64; MAX_TRIGRAMS]) -> u32 {
    if s.len() < 3 {
        return 0;
    }
    let mut n = 0usize;
    for i in 0..=(s.len() - 3) {
        if n >= MAX_TRIGRAMS {
            break;
        }
        if ascii_only && ((s[i] | s[i + 1] | s[i + 2]) & 0x80) != 0 {
            continue;
        }
        let h = skip_hash_trigram(skip_trigram([s[i], s[i + 1], s[i + 2]]));
        if !out[..n].contains(&h) {
            out[n] = h;
            n += 1;
        }
    }
    n as u32
}

#[inline]
const fn colop_is_ext(op: i32) -> bool {
    op >= (SIFT_COLOP_IPREFIX as i32)
}

#[inline]
const fn colop_scans(op: i32) -> bool {
    matches!(
        op as u32,
        SIFT_COLOP_CONTAINS | SIFT_COLOP_NOTCONTAINS | SIFT_COLOP_ICONTAINS | SIFT_COLOP_SUFFIX
    ) || colop_is_ext(op)
}

#[inline]
fn verdict_of(any: bool, all: bool, no_nulls: bool) -> c_int {
    if !any {
        SIFT_SKIP_PRUNE
    } else if all && no_nulls {
        SIFT_SKIP_ALL_MATCH
    } else {
        SIFT_SKIP_MAY_MATCH
    }
}

unsafe fn int_holds(p: &CColPred, v: i64) -> bool {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let vals = unsafe { slice::from_raw_parts(p.vals, p.nvals.max(0) as usize) };
    match p.op as u32 {
        SIFT_COLOP_EQ => v == (vals[0].v_bits as i64),
        SIFT_COLOP_NE => v != (vals[0].v_bits as i64),
        SIFT_COLOP_LT => v < (vals[0].v_bits as i64),
        SIFT_COLOP_LE => v <= (vals[0].v_bits as i64),
        SIFT_COLOP_GT => v > (vals[0].v_bits as i64),
        SIFT_COLOP_GE => v >= (vals[0].v_bits as i64),
        _ => {
            let found = vals.iter().any(|x| (x.v_bits as i64) == v);
            found == (p.op == (SIFT_COLOP_IN as i32))
        }
    }
}

unsafe fn bitset_hold(q: &CSkipQuery, base: i64) -> u64 {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let p = unsafe { &*q.p };
    let c = if p.nvals > 0 && !p.vals.is_null() {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { (*p.vals).v_bits as i64 }
    } else {
        0
    };
    match p.op as u32 {
        SIFT_COLOP_EQ | SIFT_COLOP_NE => {
            let diff = (c as u64).wrapping_sub(base as u64);
            let hit = if diff < SKIP_SPAN { 1u64 << diff } else { 0 };
            if p.op == (SIFT_COLOP_EQ as i32) {
                hit
            } else {
                !hit
            }
        }
        SIFT_COLOP_LT | SIFT_COLOP_GE | SIFT_COLOP_LE | SIFT_COLOP_GT => {
            let incl = u64::from(p.op == (SIFT_COLOP_LE as i32) || p.op == (SIFT_COLOP_GT as i32));
            let d = (c as u64).wrapping_sub(base as u64);
            let hit = if c < base {
                0
            } else if d >= SKIP_SPAN {
                !0u64
            } else {
                let n = d + incl;
                if n >= SKIP_SPAN {
                    !0u64
                } else {
                    (1u64 << n) - 1
                }
            };
            if p.op == (SIFT_COLOP_LT as i32) || p.op == (SIFT_COLOP_LE as i32) {
                hit
            } else {
                !hit
            }
        }
        _ => {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let ivals = unsafe { slice::from_raw_parts(q.ivals, q.nivals as usize) };
            let mut lo = ivals.partition_point(|&v| v < base);
            let mut hit = 0u64;
            while lo < ivals.len() {
                let diff = (ivals[lo] as u64).wrapping_sub(base as u64);
                if diff >= SKIP_SPAN {
                    break;
                }
                hit |= 1u64 << diff;
                lo += 1;
            }
            if p.op == (SIFT_COLOP_IN as i32) {
                hit
            } else {
                !hit
            }
        }
    }
}

fn hash_in(sorted: &[u8], nd: usize, h: u64) -> bool {
    sift_granule::skip::hash_in_sorted_bytes(sorted, nd, h)
}

unsafe fn judge(q: &CSkipQuery, d: &SkipColDesc, pay: &[u8], no_nulls: bool) -> c_int {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let p = unsafe { &*q.p };
    match d.kind {
        2 => {
            // SIFT_SKIP_INT_BITSET64
            if pay.len() != 16 {
                return SIFT_SKIP_MAY_MATCH;
            }
            let base = i64::from_le_bytes([
                pay[0], pay[1], pay[2], pay[3], pay[4], pay[5], pay[6], pay[7],
            ]);
            let bits = u64::from_le_bytes([
                pay[8], pay[9], pay[10], pay[11], pay[12], pay[13], pay[14], pay[15],
            ]);
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let hold = unsafe { bitset_hold(q, base) };
            verdict_of((bits & hold) != 0, (bits & !hold) == 0, no_nulls)
        }
        3 => {
            // SIFT_SKIP_EXACT_SET
            if pay.len() < 8 {
                return SIFT_SKIP_MAY_MATCH;
            }
            let nd = u32::from_le_bytes([pay[0], pay[1], pay[2], pay[3]]) as usize;
            if pay.len() != 8 + nd * 8 {
                return SIFT_SKIP_MAY_MATCH;
            }
            if q.is_int {
                let set_op = p.op == (SIFT_COLOP_IN as i32) || p.op == (SIFT_COLOP_NOTIN as i32);
                let ivals = if q.ivals.is_null() {
                    &[]
                } else {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { slice::from_raw_parts(q.ivals, q.nivals as usize) }
                };
                let mut any = false;
                let mut all = true;
                for i in 0..nd {
                    let o = 8 + i * 8;
                    let v = i64::from_le_bytes([
                        pay[o],
                        pay[o + 1],
                        pay[o + 2],
                        pay[o + 3],
                        pay[o + 4],
                        pay[o + 5],
                        pay[o + 6],
                        pay[o + 7],
                    ]);
                    let yes = if set_op {
                        ivals.binary_search(&v).is_ok() == (p.op == (SIFT_COLOP_IN as i32))
                    } else {
                        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                        unsafe { int_holds(p, v) }
                    };
                    any |= yes;
                    all &= yes;
                }
                return verdict_of(any, all, no_nulls);
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let qh = unsafe { slice::from_raw_parts(q.hashes, q.nhashes as usize) };
            if qh.len() > nd {
                for i in 0..nd {
                    let o = 8 + i * 8;
                    let gh = u64::from_le_bytes([
                        pay[o],
                        pay[o + 1],
                        pay[o + 2],
                        pay[o + 3],
                        pay[o + 4],
                        pay[o + 5],
                        pay[o + 6],
                        pay[o + 7],
                    ]);
                    if qh.binary_search(&gh).is_ok() {
                        return SIFT_SKIP_MAY_MATCH;
                    }
                }
                return SIFT_SKIP_PRUNE;
            }
            for &h in qh {
                if hash_in(&pay[8..], nd, h) {
                    return SIFT_SKIP_MAY_MATCH;
                }
            }
            SIFT_SKIP_PRUNE
        }
        1 => {
            // SIFT_SKIP_DICT_BITSET
            if pay.len() != usize::from(d.param) * 8 || q.dict.is_null() {
                return SIFT_SKIP_MAY_MATCH;
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let dc = unsafe { &*q.dict };
            let mut any = 0u64;
            let mut rest = 0u64;
            for i in 0..usize::from(d.param) {
                let o = i * 8;
                let w = u64::from_le_bytes([
                    pay[o],
                    pay[o + 1],
                    pay[o + 2],
                    pay[o + 3],
                    pay[o + 4],
                    pay[o + 5],
                    pay[o + 6],
                    pay[o + 7],
                ]);
                if (i as u32) < dc.nwords64 {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let yes = unsafe { *dc.bits.add(i) };
                    let maybe = if dc.maybe_bits.is_null() {
                        0
                    } else {
                        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                        unsafe { *dc.maybe_bits.add(i) }
                    };
                    any |= w & (yes | maybe);
                    rest |= w & !yes;
                } else {
                    rest |= w;
                }
            }
            if any == 0 {
                SIFT_SKIP_PRUNE
            } else if rest == 0 && no_nulls {
                SIFT_SKIP_ALL_MATCH
            } else {
                SIFT_SKIP_MAY_MATCH
            }
        }
        4 | 5 => {
            if pay.is_empty() || !pay.len().is_multiple_of(SBBF_BLOCK_BYTES) {
                return SIFT_SKIP_MAY_MATCH;
            }
            let Ok(view) = SbbfView::from_bytes(pay) else {
                return SIFT_SKIP_MAY_MATCH;
            };
            if d.kind == 4 {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let qh = unsafe { slice::from_raw_parts(q.hashes, q.nhashes as usize) };
                if view.probe_any(qh) {
                    SIFT_SKIP_MAY_MATCH
                } else {
                    SIFT_SKIP_PRUNE
                }
            } else if view.probe_all(&q.tri[..q.ntri as usize]) {
                SIFT_SKIP_MAY_MATCH
            } else {
                SIFT_SKIP_PRUNE
            }
        }
        _ => SIFT_SKIP_MAY_MATCH,
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_skip_open`.
pub unsafe extern "C" fn sift_rs_skip_open(
    rel: *mut c_void,
    part: *const c_void,
    out_reader: *mut *mut CSkipReader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_reader = ptr::null_mut() };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let sec = unsafe { sift_f2d_part_section(part, SEC_SKIP_INDEX) };
        if sec.is_null() {
            return Ok(());
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let sr = unsafe { *sec };
        let hdr_sz = core::mem::size_of::<SkipIndexHeader>() as u64;
        if sr.len < hdr_sz {
            return Err(corrupt_err(
                "The skipping indexes of the part are shorter than their header.",
            ));
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let r = unsafe { pg_alloc(ptr::null_mut(), core::mem::size_of::<CSkipReader>(), true) }
            .cast::<CSkipReader>();
        if r.is_null() {
            return Err(oom_err());
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let rr = unsafe { &mut *r };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        rr.cx = unsafe { sift_f2d_current_mcxt() };
        rr.sec = sr;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let st = unsafe {
            sift_f2d_part_read_sec_bytes_try(
                rel,
                part,
                sec,
                0,
                hdr_sz,
                (&raw mut rr.h).cast::<c_void>(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `part` points to a valid `SiftPart`.
        let phdr = unsafe { (*part.cast::<CSiftPart>()).hdr };
        let ng = phdr.ngranules;
        let desc_sz = core::mem::size_of::<SkipColDesc>() as u64;
        let hdr_end = hdr_sz + u64::from(rr.h.nentries) * desc_sz;
        if rr.h.magic != SKIP_MAGIC
            || rr.h.version != SKIP_VERSION
            || rr.h.ngranules != ng
            || sr.len < hdr_end
        {
            return Err(corrupt_err(
                "The skipping indexes of the part do not describe its granules.",
            ));
        }
        if rr.h.nentries == 0 {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { pg_free(r.cast::<c_void>()) };
            return Ok(());
        }
        let ne = rr.h.nentries as usize;
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        rr.desc = unsafe { pg_alloc(ptr::null_mut(), ne * (desc_sz as usize), false) }
            .cast::<SkipColDesc>();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        rr.meta = unsafe {
            pg_alloc(
                ptr::null_mut(),
                ne * core::mem::size_of::<EntryMeta>(),
                true,
            )
        }
        .cast::<EntryMeta>();
        if rr.desc.is_null() || rr.meta.is_null() {
            return Err(oom_err());
        }
        let mut deb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let dst = unsafe {
            sift_f2d_part_read_sec_bytes_try(
                rel,
                part,
                sec,
                hdr_sz,
                u64::from(rr.h.nentries) * desc_sz,
                rr.desc.cast::<c_void>(),
                &mut deb,
            )
        };
        if dst != SiftStatus::Ok {
            return Err(err_from_buf(dst, &deb));
        }
        let meta_sz = maxalign64((u64::from(ng) + 1) * 4 + u64::from(ng));
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let descs = unsafe { slice::from_raw_parts(rr.desc, ne) };
        for d in descs {
            if d.col >= phdr.ncols
                || d.kind < 1
                || usize::from(d.kind) > SKIP_NKINDS
                || u64::from(d.meta_off) < hdr_end
                || u64::from(d.meta_off) + meta_sz > u64::from(d.data_off)
                || u64::from(d.data_off) > sr.len
            {
                return Err(corrupt_err(
                    "An entry of the skipping indexes of the part lies outside it.",
                ));
            }
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_reader = r };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_skip_check`.
pub unsafe extern "C" fn sift_rs_skip_check(
    rel: *mut c_void,
    part: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut r: *mut CSkipReader = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let st = unsafe { sift_rs_skip_open(rel, part, &mut r, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if r.is_null() {
            return Ok(());
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let rr = unsafe { &*r };
        let ng = rr.h.ngranules;
        let off_bytes = (u64::from(ng) + 1) * 4;
        let mut off_buf = vec![0u32; SKIP_CHECK_CHUNK + 1];
        let mut fl_buf = vec![0u8; SKIP_CHECK_CHUNK];
        let res = (|| -> Result<(), sift_host::SiftError> {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let descs = unsafe { slice::from_raw_parts(rr.desc, rr.h.nentries as usize) };
            for d in descs {
                let flags_off = u64::from(d.meta_off) + off_bytes;
                let mut last_off = 0u32;
                if ng == 0 {
                    let mut seb = SiftErrBuf::zeroed();
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let sst = unsafe {
                        sift_f2d_part_read_sec_bytes_try(
                            rel,
                            part,
                            &rr.sec,
                            u64::from(d.meta_off),
                            4,
                            (&raw mut last_off).cast::<c_void>(),
                            &mut seb,
                        )
                    };
                    if sst != SiftStatus::Ok {
                        return Err(err_from_buf(sst, &seb));
                    }
                    if last_off != 0 {
                        return Err(corrupt_err(format!(
                            "An entry of the skipping indexes of the part has nonzero initial offset {last_off}."
                        )));
                    }
                }
                let mut at = 0u64;
                while at < u64::from(ng) {
                    let n = (SKIP_CHECK_CHUNK as u64).min(u64::from(ng) - at) as usize;
                    let mut ieb = SiftErrBuf::zeroed();
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let ist = unsafe { sift_host_check_interrupts(&mut ieb) };
                    if ist != SiftStatus::Ok {
                        return Err(err_from_buf(ist, &ieb));
                    }
                    let mut oeb = SiftErrBuf::zeroed();
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let ost = unsafe {
                        sift_f2d_part_read_sec_bytes_try(
                            rel,
                            part,
                            &rr.sec,
                            u64::from(d.meta_off) + at * 4,
                            ((n + 1) * 4) as u64,
                            off_buf.as_mut_ptr().cast::<c_void>(),
                            &mut oeb,
                        )
                    };
                    if ost != SiftStatus::Ok {
                        return Err(err_from_buf(ost, &oeb));
                    }
                    let mut feb = SiftErrBuf::zeroed();
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let fst = unsafe {
                        sift_f2d_part_read_sec_bytes_try(
                            rel,
                            part,
                            &rr.sec,
                            flags_off + at,
                            n as u64,
                            fl_buf.as_mut_ptr().cast::<c_void>(),
                            &mut feb,
                        )
                    };
                    if fst != SiftStatus::Ok {
                        return Err(err_from_buf(fst, &feb));
                    }
                    if at == 0 && off_buf[0] != 0 {
                        return Err(corrupt_err(format!(
                            "An entry of the skipping indexes of the part has nonzero initial offset {}.",
                            off_buf[0]
                        )));
                    }
                    for i in 0..n {
                        let fl = fl_buf[i];
                        let from = off_buf[i];
                        let to = off_buf[i + 1];
                        let gi = at + (i as u64);
                        if fl != SKIP_GRAN_PRESENT && fl != SKIP_GRAN_EMPTY && fl != SKIP_GRAN_NONE
                        {
                            return Err(corrupt_err(format!(
                                "An entry of the skipping indexes of the part has invalid flag {fl} at granule {gi}."
                            )));
                        }
                        if to < from {
                            return Err(corrupt_err(format!(
                                "An entry of the skipping indexes of the part has descending offsets at granule {gi}."
                            )));
                        }
                        if fl == SKIP_GRAN_PRESENT && to == from {
                            return Err(corrupt_err(format!(
                                "An entry of the skipping indexes of the part has an empty payload for present granule {gi}."
                            )));
                        }
                        if fl != SKIP_GRAN_PRESENT && to != from {
                            return Err(corrupt_err(format!(
                                "An entry of the skipping indexes of the part has payload bytes for absent granule {gi}."
                            )));
                        }
                    }
                    last_off = off_buf[n];
                    at += n as u64;
                }
                if u64::from(d.data_off) + u64::from(last_off) > rr.sec.len {
                    return Err(corrupt_err(
                        "An entry of the skipping indexes of the part extends past its section.",
                    ));
                }
            }
            Ok(())
        })();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            pg_free(rr.desc.cast::<c_void>());
            pg_free(rr.meta.cast::<c_void>());
            pg_free(r.cast::<c_void>());
        }
        res
    })
}

mod ext;
pub use ext::*;
