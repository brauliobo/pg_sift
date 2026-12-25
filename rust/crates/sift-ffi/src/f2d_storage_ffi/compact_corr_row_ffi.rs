//! Live C-ABI cutover for `src/col/f2/compact/corr_row.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_realloc;
use crate::f2d_storage_ffi::abi::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, pg_alloc};
use crate::f2d_storage_ffi::abi_structs::CSiftRowBuf;
use crate::ffi_guard;

const SIFT_TRANSFORM_CORR_CAP: u32 = 2_097_152;
const SIFT_XFORM_CORR_PREAGG_SUB: u16 = 4;
const SIFT_XFORM_CORR_PREAGG_ADD: u16 = 5;
const SIFT_XFORM_CORR_F_DV: u16 = 1;
const SIFT_XFORM_CORR_F_CD: u16 = 2;
const SIFT_XFORM_F_COMPLETE_CORR: u16 = 64;
const SIFT_CORR_VAL_NULL: u8 = 1;
const SIFT_CORR_VAL_GROUP: u8 = 2;
const SIFT_CORR_VAL_CHILD: u8 = 4;
const SIFT_CORR_ROW_F_HAS_ELEMS: u16 = 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTransformCorrection {
    pub consumer_identity: u64,
    pub source_gen: u64,
    pub src_granule: u32,
    pub dst_idx: u16,
    pub _pad0: u16,
    pub dst_granule: u32,
    pub kind: u16,
    pub flags: u16,
    pub payload_off: u32,
    pub payload_len: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CCorrRowHdr {
    nvals: u16,
    flags: u16,
    str_bytes: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CCorrVal {
    leaf: u16,
    kind: u8,
    isnull: u8,
    str_len: u32,
    val: i64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CCorrRowBuf {
    pub cx: *mut HostMemCtx,
    pub corrs: *mut CTransformCorrection,
    pub ncorrs: u32,
    pub corr_cap: u32,
    pub payload: *mut u8,
    pub payload_len: u32,
    pub payload_cap: u32,
    pub overflow: bool,
    pub enabled: bool,
    pub _pad: [u8; 6],
}

/// Rust-owned snapshot of a `SiftRowBuf` before column-delta folding.
#[derive(Debug)]
pub struct CorrSnap {
    n: usize,
    ncols: usize,
    kinds: Vec<i32>,
    parent: Option<Vec<i16>>,
    estart: Vec<Option<Vec<u32>>>,
    i_cols: Vec<Vec<i64>>,
    f_cols: Vec<Vec<u64>>,
    s_cols: Vec<Vec<Vec<u8>>>,
    isnull: Vec<Option<Vec<bool>>>,
}

const _: () = assert!(core::mem::size_of::<CTransformCorrection>() == 40);
const _: () = assert!(core::mem::size_of::<CCorrRowHdr>() == 8);
const _: () = assert!(core::mem::size_of::<CCorrVal>() == 16);
const _: () = assert!(core::mem::size_of::<CCorrRowBuf>() == 48);

use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::sift_f2d_current_memctx;

use crate::r3_f2_gp_ffi::f2d_rust_hooks_f::sift_f2d_corr_row_enabled_try;

use crate::f2d_storage_ffi::stor_pg::sift_f2d_fold_folds_granule;

#[inline]
fn corr_kind_ok(k: i32) -> bool {
    k == (SIFT_CELL_INT as i32) || k == (SIFT_CELL_F8 as i32) || k == (SIFT_CELL_STR as i32)
}

#[inline]
const fn corr_payload_stride(total: u32) -> u32 {
    (total + 7) & !7
}

#[inline]
unsafe fn bits_dead(dead: *const *const u64, granule: u32, row: u16) -> bool {
    if dead.is_null() {
        return false;
    }
    // SAFETY: `dead[granule]` is null or bitmask pointer.
    let gbits = unsafe { *dead.add(granule as usize) };
    if gbits.is_null() {
        return false;
    }
    // SAFETY: `row >> 6` is within granule bitmask.
    ((unsafe { *gbits.add(usize::from(row >> 6)) } >> (row & 63)) & 1) != 0
}

unsafe fn reserve_corr(buf: &mut CCorrRowBuf, extra_payload: u32) -> bool {
    if buf.overflow {
        return false;
    }
    if u64::from(buf.payload_len) + u64::from(extra_payload) > u64::from(SIFT_TRANSFORM_CORR_CAP)
        || u64::from(buf.ncorrs + 1) * (core::mem::size_of::<CTransformCorrection>() as u64)
            > u64::from(SIFT_TRANSFORM_CORR_CAP)
    {
        buf.overflow = true;
        return false;
    }
    if buf.ncorrs == buf.corr_cap {
        let ncap = if buf.corr_cap > 0 {
            buf.corr_cap * 2
        } else {
            32
        };
        let bytes = (ncap as usize) * core::mem::size_of::<CTransformCorrection>();
        let mut eb = SiftErrBuf::zeroed();
        let next = if !buf.corrs.is_null() {
            // SAFETY: reallocates `buf.corrs` in its PG context.
            unsafe {
                sift_host_realloc(buf.corrs.cast::<c_void>(), ptr::null_mut(), bytes, &mut eb)
            }
            .cast::<CTransformCorrection>()
        } else {
            // SAFETY: allocates `buf.corrs` in `buf.cx`.
            unsafe { pg_alloc(buf.cx, bytes, false) }.cast::<CTransformCorrection>()
        };
        if next.is_null() {
            buf.overflow = true;
            return false;
        }
        buf.corrs = next;
        buf.corr_cap = ncap;
    }
    if buf.payload_len + extra_payload > buf.payload_cap {
        let mut ncap = if buf.payload_cap > 0 {
            buf.payload_cap * 2
        } else {
            1024
        };
        while ncap < buf.payload_len + extra_payload {
            ncap = ncap.saturating_mul(2);
        }
        ncap = ncap.min(SIFT_TRANSFORM_CORR_CAP);
        let mut eb = SiftErrBuf::zeroed();
        let next = if !buf.payload.is_null() {
            // SAFETY: reallocates `buf.payload` in its PG context.
            unsafe {
                sift_host_realloc(
                    buf.payload.cast::<c_void>(),
                    ptr::null_mut(),
                    ncap as usize,
                    &mut eb,
                )
            }
            .cast::<u8>()
        } else {
            // SAFETY: allocates `buf.payload` in `buf.cx`.
            unsafe { pg_alloc(buf.cx, ncap as usize, false) }
        };
        if next.is_null() {
            buf.overflow = true;
            return false;
        }
        buf.payload = next;
        buf.payload_cap = ncap;
    }
    true
}

fn push_corr_record(
    buf: &mut CCorrRowBuf,
    hdr: CCorrRowHdr,
    vals: &[CCorrVal],
    strs: &[u8],
    src_gen: u64,
    granule: u32,
    kind: u16,
    flags: u16,
) {
    let total = 8u32 + (vals.len() as u32) * 16 + (strs.len() as u32);
    let stride = corr_payload_stride(total);
    // SAFETY: reserves space in `buf.corrs` and `buf.payload`.
    if !unsafe { reserve_corr(buf, stride) } {
        return;
    }
    let off = buf.payload_len;
    // SAFETY: writes header, vals, strings, and trailing zero padding into `buf.payload`.
    unsafe {
        let dst = buf.payload.add(off as usize);
        ptr::write_unaligned(dst.cast::<CCorrRowHdr>(), hdr);
        if !vals.is_empty() {
            ptr::copy_nonoverlapping(vals.as_ptr().cast::<u8>(), dst.add(8), vals.len() * 16);
        }
        if !strs.is_empty() {
            ptr::copy_nonoverlapping(strs.as_ptr(), dst.add(8 + vals.len() * 16), strs.len());
        }
        if stride > total {
            ptr::write_bytes(dst.add(total as usize), 0, (stride - total) as usize);
        }
        buf.payload_len += stride;
        *buf.corrs.add(buf.ncorrs as usize) = CTransformCorrection {
            consumer_identity: 0,
            source_gen: src_gen,
            src_granule: granule,
            dst_idx: 0,
            _pad0: 0,
            dst_granule: 0,
            kind,
            flags,
            payload_off: off,
            payload_len: total,
        };
        buf.ncorrs += 1;
    }
}

struct RowBufPtrs {
    ncols: usize,
    kinds: *const i32,
    iv: *const *const i64,
    fv: *const *const f64,
    sv: *const *const *const c_char,
    slv: *const *const u32,
    nl: *const *const bool,
    parent: *const i16,
    estart: *const *const u32,
}

impl RowBufPtrs {
    unsafe fn from_raw(rb: *const c_void) -> Self {
        // SAFETY: `rb` points to a valid `SiftRowBuf`.
        let r = unsafe { &*rb.cast::<CSiftRowBuf>() };
        Self {
            ncols: r.ncols as usize,
            kinds: r.kinds.cast_const(),
            iv: r.i.cast::<*const i64>(),
            fv: r.f.cast::<*const f64>(),
            sv: r.s.cast::<*const *const c_char>(),
            slv: r.slen.cast::<*const u32>(),
            nl: r.isnull.cast::<*const bool>(),
            parent: r.parent.cast_const(),
            estart: r.estart.cast::<*const u32>(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_corr_row(
    buf: &mut CCorrRowBuf,
    hdr_flags: u16,
    vals: &[CCorrVal],
    strs: &[u8],
    src_gen: u64,
    granule: u32,
    kind: u16,
    flags: u16,
) {
    if vals.len() > usize::from(u16::MAX) {
        buf.overflow = true;
        return;
    }
    let hdr = CCorrRowHdr {
        nvals: vals.len() as u16,
        flags: hdr_flags,
        str_bytes: strs.len() as u32,
    };
    push_corr_record(buf, hdr, vals, strs, src_gen, granule, kind, flags);
}

#[inline]
fn make_corr_val(leaf: usize, ck: i32, base_f: u8, is_n: bool) -> CCorrVal {
    CCorrVal {
        leaf: leaf as u16,
        kind: ck as u8,
        isnull: base_f | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
        str_len: 0,
        val: 0,
    }
}

unsafe fn emit_row_from_rb(
    buf: &mut CCorrRowBuf,
    rb: *const c_void,
    r: usize,
    src_gen: u64,
    granule: u32,
    kind: u16,
    flags: u16,
) {
    if !buf.enabled || buf.overflow {
        return;
    }
    // SAFETY: reads verified `SiftRowBuf` field pointers.
    let RowBufPtrs {
        ncols,
        kinds,
        iv,
        fv,
        sv,
        slv,
        nl,
        parent,
        estart,
    } = unsafe { RowBufPtrs::from_raw(rb) };

    let mut hdr_flags = 0u16;
    let mut vals: Vec<CCorrVal> = Vec::with_capacity(ncols);
    let mut strs: Vec<u8> = Vec::new();
    for c in 0..ncols {
        // SAFETY: checks whether column `c` is an array group column.
        let est_c = if !estart.is_null() {
            // SAFETY: C-ABI pointers and verified offsets.
            unsafe { *estart.add(c) }
        } else {
            ptr::null()
        };
        if !est_c.is_null() {
            hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
            // SAFETY: `est_c` holds `n + 1` offsets.
            let cnt = unsafe { *est_c.add(r + 1) - *est_c.add(r) };
            // SAFETY: `nl[c]` may be null for group columns.
            let nlc = unsafe { *nl.add(c) };
            // SAFETY: C-ABI pointers and verified offsets.
            let is_n = !nlc.is_null() && unsafe { *nlc.add(r) };
            vals.push(CCorrVal {
                leaf: c as u16,
                // SAFETY: C-ABI pointers and verified offsets.
                kind: unsafe { *kinds.add(c) } as u8,
                isnull: SIFT_CORR_VAL_GROUP | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
                str_len: 0,
                val: i64::from(cnt),
            });
            continue;
        }
        // SAFETY: `nl[c]` and `kinds[c]`.
        let nlc = unsafe { *nl.add(c) };
        // SAFETY: `kinds[c]`.
        let ck = unsafe { *kinds.add(c) };
        if nlc.is_null() || !corr_kind_ok(ck) {
            continue;
        }
        // SAFETY: checks parent for child element columns.
        let par = if !parent.is_null() {
            // SAFETY: C-ABI pointers and verified offsets.
            unsafe { *parent.add(c) }
        } else {
            -1
        };
        let (e0, e1, base_f) = if par >= 0 {
            hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
            // SAFETY: `estart[par]` holds `n + 1` offsets.
            let ep = unsafe { *estart.add(par as usize) };
            // SAFETY: `r + 1 <= n`.
            (
                unsafe { *ep.add(r) } as usize,
                unsafe { *ep.add(r + 1) } as usize,
                SIFT_CORR_VAL_CHILD,
            )
        } else {
            (r, r + 1, 0u8)
        };
        for idx in e0..e1 {
            // SAFETY: `idx` within column storage.
            let is_n = unsafe { *nlc.add(idx) };
            let mut v = make_corr_val(c, ck, base_f, is_n);
            if !is_n {
                if ck == (SIFT_CELL_F8 as i32) {
                    // SAFETY: `fv[c][idx]`.
                    v.val = unsafe { (*(*fv.add(c)).add(idx)).to_bits() as i64 };
                } else if ck == (SIFT_CELL_STR as i32) {
                    // SAFETY: `slv[c][idx]` and `sv[c][idx]`.
                    let len = unsafe { *(*slv.add(c)).add(idx) };
                    v.str_len = len;
                    v.val = strs.len() as i64;
                    if len > 0 {
                        // SAFETY: copies string bytes.
                        let sp = unsafe { *(*sv.add(c)).add(idx) }.cast::<u8>();
                        // SAFETY: `sp` holds `len` bytes.
                        strs.extend_from_slice(unsafe { slice::from_raw_parts(sp, len as usize) });
                    }
                } else {
                    // SAFETY: `iv[c][idx]`.
                    v.val = unsafe { *(*iv.add(c)).add(idx) };
                }
            }
            vals.push(v);
        }
    }
    finish_corr_row(buf, hdr_flags, &vals, &strs, src_gen, granule, kind, flags);
}

fn emit_row_from_snap(
    buf: &mut CCorrRowBuf,
    snap: &CorrSnap,
    r: usize,
    src_gen: u64,
    granule: u32,
    kind: u16,
    flags: u16,
) {
    if !buf.enabled || buf.overflow {
        return;
    }
    let mut hdr_flags = 0u16;
    let mut vals: Vec<CCorrVal> = Vec::with_capacity(snap.ncols);
    let mut strs: Vec<u8> = Vec::new();
    for c in 0..snap.ncols {
        if let Some(ref est) = snap.estart[c] {
            hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
            let cnt = est[r + 1] - est[r];
            let is_n = snap.isnull[c].as_ref().is_some_and(|v| v[r]);
            vals.push(CCorrVal {
                leaf: c as u16,
                kind: snap.kinds[c] as u8,
                isnull: SIFT_CORR_VAL_GROUP | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
                str_len: 0,
                val: i64::from(cnt),
            });
            continue;
        }
        let Some(ref nlc) = snap.isnull[c] else {
            continue;
        };
        let ck = snap.kinds[c];
        if !corr_kind_ok(ck) {
            continue;
        }
        let par = snap.parent.as_ref().map_or(-1, |p| p[c]);
        let (e0, e1, base_f) = if par >= 0 {
            hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
            let Some(ep) = snap.estart[par as usize].as_ref() else {
                continue;
            };
            (ep[r] as usize, ep[r + 1] as usize, SIFT_CORR_VAL_CHILD)
        } else {
            (r, r + 1, 0u8)
        };
        for (idx, &is_n) in nlc.iter().enumerate().take(e1).skip(e0) {
            let mut v = make_corr_val(c, ck, base_f, is_n);
            if !is_n {
                if ck == (SIFT_CELL_F8 as i32) {
                    v.val = snap.f_cols[c][idx] as i64;
                } else if ck == (SIFT_CELL_STR as i32) {
                    let sb = &snap.s_cols[c][idx];
                    v.str_len = sb.len() as u32;
                    v.val = strs.len() as i64;
                    strs.extend_from_slice(sb);
                } else {
                    v.val = snap.i_cols[c][idx];
                }
            }
            vals.push(v);
        }
    }
    finish_corr_row(buf, hdr_flags, &vals, &strs, src_gen, granule, kind, flags);
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_corr_row_init`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_corr_row_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_corr_row_init(
    p_0: *mut CCorrRowBuf,
    p_1: *mut c_void,
    p_2: *mut HostMemCtx,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(p_1, |eb| sift_rs_corr_row_init(p_0, p_1, p_2, eb)) };
}

pub unsafe extern "C" fn sift_rs_corr_row_init(
    buf: *mut CCorrRowBuf,
    rel: *mut c_void,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: zeroes `buf`.
        unsafe { ptr::write_bytes(buf, 0, 1) };
        let use_cx = if !cx.is_null() {
            cx
        } else {
            // SAFETY: reads `CurrentMemoryContext`.
            unsafe { sift_f2d_current_memctx() }
        };
        let mut enabled = false;
        crate::guard::host_try(|eb| {
            // SAFETY: checks compat flags and preagg presence under SIFT_HOST_TRY.
            unsafe { sift_f2d_corr_row_enabled_try(rel, &mut enabled, eb) }
        })?;
        // SAFETY: initializes `buf`.
        unsafe {
            (*buf).cx = use_cx;
            (*buf).enabled = enabled;
        }
        Ok(())
    })
}

/// # Safety
/// `buf`, `one`, and `dead` are nullable/valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_corr_row_capture_dead(
    buf: *mut CCorrRowBuf,
    one: *const c_void,
    src_gen: u64,
    granule: u32,
    r0: u32,
    dead: *const *const u64,
) {
    if buf.is_null() || one.is_null() || dead.is_null() {
        return;
    }
    // SAFETY: `buf` is valid.
    let br = unsafe { &mut *buf };
    if !br.enabled || br.overflow {
        return;
    }
    // SAFETY: `one` points to a valid `SiftRowBuf`.
    let n = unsafe { (*one.cast::<CSiftRowBuf>()).n }.max(0) as usize;
    for r in 0..n {
        // SAFETY: checks whether `(granule, r0 + r)` is dead.
        if unsafe { bits_dead(dead, granule, (r0 as usize + r) as u16) } {
            // SAFETY: captures dead row.
            unsafe {
                emit_row_from_rb(
                    br,
                    one,
                    r,
                    src_gen,
                    granule,
                    SIFT_XFORM_CORR_PREAGG_SUB,
                    SIFT_XFORM_CORR_F_DV,
                );
            }
        }
    }
}

/// # Safety
/// `buf`, `one`, and `fold` are nullable/valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_corr_row_snapshot_before_fold(
    buf: *const CCorrRowBuf,
    one: *const c_void,
    src_gen: u64,
    granule: u32,
    fold: *mut c_void,
) -> *mut CorrSnap {
    if buf.is_null() || one.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `buf` is readable.
    let br = unsafe { &*buf };
    // SAFETY: `one` points to a valid `SiftRowBuf`.
    let n = unsafe { (*one.cast::<CSiftRowBuf>()).n }.max(0) as usize;
    if !br.enabled || br.overflow || n == 0 {
        return ptr::null_mut();
    }
    // SAFETY: C-ABI pointers and verified offsets.
    if !fold.is_null() && !unsafe { sift_f2d_fold_folds_granule(fold, src_gen, granule) } {
        return ptr::null_mut();
    }
    // SAFETY: reads `SiftRowBuf` fields.
    let RowBufPtrs {
        ncols,
        kinds: kinds_p,
        iv,
        fv,
        sv,
        slv,
        nl,
        parent: par_p,
        estart: est_p,
    } = unsafe { RowBufPtrs::from_raw(one) };
    // SAFETY: `one` points to a valid `SiftRowBuf`.
    let nel_p = unsafe { (*one.cast::<CSiftRowBuf>()).nelem.cast_const() };

    // SAFETY: `kinds_p` holds `ncols` kinds.
    let kinds = unsafe { slice::from_raw_parts(kinds_p, ncols) }.to_vec();
    let parent = if !par_p.is_null() {
        // SAFETY: `par_p` holds `ncols` i16s.
        Some(unsafe { slice::from_raw_parts(par_p, ncols) }.to_vec())
    } else {
        None
    };
    let mut estart = vec![None; ncols];
    if !est_p.is_null() {
        for (c, slot) in estart.iter_mut().enumerate() {
            // SAFETY: `est_p[c]`.
            let ep = unsafe { *est_p.add(c) };
            if !ep.is_null() {
                // SAFETY: `ep` holds `n + 1` u32s.
                *slot = Some(unsafe { slice::from_raw_parts(ep, n + 1) }.to_vec());
            }
        }
    }
    let mut i_cols = vec![Vec::new(); ncols];
    let mut f_cols = vec![Vec::new(); ncols];
    let mut s_cols = vec![Vec::new(); ncols];
    let mut isnull = vec![None; ncols];
    for c in 0..ncols {
        if estart[c].is_some() {
            // SAFETY: `nl[c]` may be null for group columns.
            let nlc = unsafe { *nl.add(c) };
            if !nlc.is_null() {
                // SAFETY: `nlc` holds `n` bools.
                isnull[c] = Some(unsafe { slice::from_raw_parts(nlc, n) }.to_vec());
            }
            continue;
        }
        if !corr_kind_ok(kinds[c]) {
            continue;
        }
        let par = parent.as_ref().map_or(-1, |p| p[c]);
        let cnt = if par >= 0 {
            // SAFETY: `nel_p[par]` holds child element count.
            (unsafe { *nel_p.add(par as usize) }) as usize
        } else {
            n
        };
        if cnt == 0 {
            continue;
        }
        // SAFETY: `nl[c]` holds `cnt` bools.
        let nlc = unsafe { *nl.add(c) };
        // SAFETY: copies `cnt` bools.
        let nl_vec = unsafe { slice::from_raw_parts(nlc, cnt) }.to_vec();
        if kinds[c] == (SIFT_CELL_F8 as i32) {
            // SAFETY: `fv[c]` holds `cnt` f64s.
            let fslice = unsafe { slice::from_raw_parts(*fv.add(c), cnt) };
            f_cols[c] = fslice.iter().map(|x| x.to_bits()).collect();
        } else if kinds[c] == (SIFT_CELL_STR as i32) {
            // SAFETY: `sv[c]` and `slv[c]` hold `cnt` entries.
            let sslice = unsafe { slice::from_raw_parts(*sv.add(c), cnt) };
            // SAFETY: `slv[c]` holds `cnt` u32s.
            let lslice = unsafe { slice::from_raw_parts(*slv.add(c), cnt) };
            let mut v = Vec::with_capacity(cnt);
            for r in 0..cnt {
                if !nl_vec[r] && lslice[r] > 0 {
                    // SAFETY: `sslice[r]` holds `lslice[r]` bytes.
                    v.push(
                        unsafe {
                            slice::from_raw_parts(sslice[r].cast::<u8>(), lslice[r] as usize)
                        }
                        .to_vec(),
                    );
                } else {
                    v.push(Vec::new());
                }
            }
            s_cols[c] = v;
        } else {
            // SAFETY: `iv[c]` holds `cnt` i64s.
            i_cols[c] = unsafe { slice::from_raw_parts(*iv.add(c), cnt) }.to_vec();
        }
        isnull[c] = Some(nl_vec);
    }
    Box::into_raw(Box::new(CorrSnap {
        n,
        ncols,
        kinds,
        parent,
        estart,
        i_cols,
        f_cols,
        s_cols,
        isnull,
    }))
}

unsafe fn val_changed(
    snap: &CorrSnap,
    after: *const c_void,
    c: usize,
    ia: usize,
    ib: usize,
) -> bool {
    let Some(nlc) = snap.isnull[c].as_ref() else {
        return false;
    };
    // SAFETY: `after` points to a valid `SiftRowBuf`.
    let ar = unsafe { &*after.cast::<CSiftRowBuf>() };
    // SAFETY: `c < ar.ncols`.
    let anl = unsafe { *ar.isnull.add(c) };
    // SAFETY: `ib` in bounds.
    let a_null = unsafe { *anl.add(ib) };
    if nlc[ia] != a_null {
        return true;
    }
    if nlc[ia] {
        return false;
    }
    let ck = snap.kinds[c];
    if ck == (SIFT_CELL_F8 as i32) {
        // SAFETY: `c < ar.ncols`.
        let af = unsafe { *ar.f.add(c) };
        // SAFETY: compares IEEE-754 bit patterns.
        return snap.f_cols[c][ia] != unsafe { (*af.add(ib)).to_bits() };
    }
    if ck == (SIFT_CELL_STR as i32) {
        // SAFETY: `c < ar.ncols`.
        let asv = unsafe { *ar.s.add(c) };
        // SAFETY: `c < ar.ncols`.
        let aslv = unsafe { *ar.slen.add(c) };
        // SAFETY: `ib` in bounds.
        let alen = unsafe { *aslv.add(ib) } as usize;
        if snap.s_cols[c][ia].len() != alen {
            return true;
        }
        if alen == 0 {
            return false;
        }
        // SAFETY: compares string bytes.
        let abytes = unsafe { slice::from_raw_parts((*asv.add(ib)).cast::<u8>(), alen) };
        return snap.s_cols[c][ia].as_slice() != abytes;
    }
    // SAFETY: `c < ar.ncols`.
    let ai = unsafe { *ar.i.add(c) };
    // SAFETY: `ib` in bounds.
    snap.i_cols[c][ia] != unsafe { *ai.add(ib) }
}

unsafe fn row_changed(snap: &CorrSnap, after: *const c_void, r: usize) -> bool {
    // SAFETY: `after` points to a valid `SiftRowBuf`.
    let ar = unsafe { &*after.cast::<CSiftRowBuf>() };
    let aest = ar.estart.cast::<*const u32>();
    let anl = ar.isnull.cast::<*const bool>();
    for c in 0..snap.ncols {
        if let Some(ref est) = snap.estart[c] {
            let cn_a = est[r + 1] - est[r];
            let cn_b = if !aest.is_null() {
                // SAFETY: `aest[c]`.
                let ep = unsafe { *aest.add(c) };
                // SAFETY: C-ABI pointers and verified offsets.
                if !ep.is_null() {
                    // SAFETY: C-ABI pointers and verified offsets.
                    unsafe { *ep.add(r + 1) - *ep.add(r) }
                } else {
                    0
                }
            } else {
                0
            };
            if cn_a != cn_b {
                return true;
            }
            if let Some(ref snl) = snap.isnull[c] {
                // SAFETY: `anl[c]`.
                let anlc = unsafe { *anl.add(c) };
                // SAFETY: C-ABI pointers and verified offsets.
                if !anlc.is_null() && snl[r] != unsafe { *anlc.add(r) } {
                    return true;
                }
            }
            continue;
        }
        if snap.isnull[c].is_none() {
            continue;
        }
        let par = snap.parent.as_ref().map_or(-1, |p| p[c]);
        if par >= 0 {
            let g = par as usize;
            let Some(est) = snap.estart[g].as_ref() else {
                continue;
            };
            let a0 = est[r] as usize;
            let a1 = est[r + 1] as usize;
            // SAFETY: `aest[g][r]`.
            let b0 = unsafe { *(*aest.add(g)).add(r) } as usize;
            for k in 0..(a1 - a0) {
                // SAFETY: compares child element `k`.
                if unsafe { val_changed(snap, after, c, a0 + k, b0 + k) } {
                    return true;
                }
            }
            continue;
        }
        // SAFETY: compares scalar column `c` at row `r`.
        if unsafe { val_changed(snap, after, c, r, r) } {
            return true;
        }
    }
    false
}

/// # Safety
/// `snap` was returned by `sift_corr_row_snapshot_before_fold` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_corr_row_diff_after_fold(
    buf: *mut CCorrRowBuf,
    snap: *mut CorrSnap,
    after: *const c_void,
    src_gen: u64,
    granule: u32,
    r0: u32,
    dead: *const *const u64,
) {
    if snap.is_null() {
        return;
    }
    // SAFETY: reclaims Rust-owned `CorrSnap` at end of scope.
    let snap_box = unsafe { Box::from_raw(snap) };
    if !buf.is_null() && !after.is_null() {
        // SAFETY: `buf` is valid; `SiftRowBuf.n` @16.
        let br = unsafe { &mut *buf };
        // SAFETY: `after` points to a valid `SiftRowBuf`.
        let an = unsafe { (*after.cast::<CSiftRowBuf>()).n } as usize;
        if br.enabled && !br.overflow && an == snap_box.n {
            for r in 0..snap_box.n {
                // SAFETY: skips already-dead rows.
                if !dead.is_null() && unsafe { bits_dead(dead, granule, (r0 as usize + r) as u16) }
                {
                    continue;
                }
                // SAFETY: checks if row changed during fold.
                if !unsafe { row_changed(&snap_box, after, r) } {
                    continue;
                }
                emit_row_from_snap(
                    br,
                    &snap_box,
                    r,
                    src_gen,
                    granule,
                    SIFT_XFORM_CORR_PREAGG_SUB,
                    SIFT_XFORM_CORR_F_CD,
                );
                // SAFETY: emits post-fold row.
                unsafe {
                    emit_row_from_rb(
                        br,
                        after,
                        r,
                        src_gen,
                        granule,
                        SIFT_XFORM_CORR_PREAGG_ADD,
                        SIFT_XFORM_CORR_F_CD,
                    );
                }
            }
        }
    }
}

/// # Safety
/// `d` points to `SiftTransformDraft`; `buf` points to `CCorrRowBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_corr_row_attach_draft(d: *mut u8, buf: *const CCorrRowBuf) {
    if d.is_null() || buf.is_null() {
        return;
    }
    // SAFETY: `buf` is readable.
    let br = unsafe { &*buf };
    if !br.enabled {
        return;
    }
    // SAFETY: `SiftTransformDraft`: `flags` @16 (u16), `ncorrections` @48 (u32), `fold_overflow` @60 (bool), `corrs` @120, `corr_payload` @128, `corr_payload_bytes` @136 (u32).
    if br.overflow {
        // SAFETY: marks draft fold overflow and clears complete-corr flag.
        unsafe {
            *d.add(60) = 1;
            let fl = ptr::read_unaligned(d.add(16).cast::<u16>());
            ptr::write_unaligned(d.add(16).cast::<u16>(), fl & !SIFT_XFORM_F_COMPLETE_CORR);
        }
        return;
    }
    if br.ncorrs == 0 {
        return;
    }
    // SAFETY: reads draft counts and pointers.
    let old_nc = unsafe { ptr::read_unaligned(d.add(48).cast::<u32>()) };
    // SAFETY: `corr_payload_bytes` @136.
    let old_pb = unsafe { ptr::read_unaligned(d.add(136).cast::<u32>()) };
    let new_nc = old_nc + br.ncorrs;
    let new_pb = old_pb + br.payload_len;
    // SAFETY: `corrs` @120, `corr_payload` @128.
    let old_corrs = unsafe { ptr::read_unaligned(d.add(120).cast::<*mut CTransformCorrection>()) };
    // SAFETY: `corr_payload` @128.
    let old_pay = unsafe { ptr::read_unaligned(d.add(128).cast::<*mut u8>()) };

    let mut eb = SiftErrBuf::zeroed();
    let corrs_bytes = (new_nc as usize) * core::mem::size_of::<CTransformCorrection>();
    let new_corrs = if !old_corrs.is_null() {
        // SAFETY: grows `d->corrs`.
        unsafe {
            sift_host_realloc(
                old_corrs.cast::<c_void>(),
                ptr::null_mut(),
                corrs_bytes,
                &mut eb,
            )
        }
        .cast::<CTransformCorrection>()
    } else {
        // SAFETY: allocates `d->corrs` in CurrentMemoryContext.
        unsafe { pg_alloc(ptr::null_mut(), corrs_bytes, false) }.cast::<CTransformCorrection>()
    };
    let new_pay = if !old_pay.is_null() {
        // SAFETY: grows `d->corr_payload`.
        unsafe {
            sift_host_realloc(
                old_pay.cast::<c_void>(),
                ptr::null_mut(),
                new_pb.max(1) as usize,
                &mut eb,
            )
        }
        .cast::<u8>()
    } else {
        // SAFETY: allocates `d->corr_payload` in CurrentMemoryContext.
        unsafe { pg_alloc(ptr::null_mut(), new_pb.max(1) as usize, false) }
    };
    // SAFETY: updates draft arrays, appends payload & shifted correction records.
    unsafe {
        ptr::write_unaligned(d.add(120).cast::<*mut CTransformCorrection>(), new_corrs);
        ptr::write_unaligned(d.add(128).cast::<*mut u8>(), new_pay);
        if br.payload_len > 0 {
            ptr::copy_nonoverlapping(
                br.payload,
                new_pay.add(old_pb as usize),
                br.payload_len as usize,
            );
        }
        for i in 0..(br.ncorrs as usize) {
            let mut c = *br.corrs.add(i);
            c.payload_off += old_pb;
            *new_corrs.add((old_nc as usize) + i) = c;
        }
        ptr::write_unaligned(d.add(48).cast::<u32>(), new_nc);
        ptr::write_unaligned(d.add(136).cast::<u32>(), new_pb);
        if *d.add(60) == 0 {
            let fl = ptr::read_unaligned(d.add(16).cast::<u16>());
            ptr::write_unaligned(d.add(16).cast::<u16>(), fl | SIFT_XFORM_F_COMPLETE_CORR);
        }
    }
}
