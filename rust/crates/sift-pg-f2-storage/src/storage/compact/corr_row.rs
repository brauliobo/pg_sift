//! Live C-ABI cutover for `src/col/f2/compact/corr_row.c`.

use core::ffi::{c_char, c_void};
use core::{ptr, slice};
use sift_pg_base::pg::frame::pg_result;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};

use crate::c_host::sift_host_realloc;
use crate::f2::storage::abi::base::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, pg_alloc};
use crate::f2::storage::abi::structs::CSiftRowBuf;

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

use crate::f2::storage::build::pruning_hooks::sift_f2d_current_memctx;

use crate::f2::storage::build::delta_hooks::sift_f2d_corr_row_enabled_try;

use crate::f2::storage::root::stor_pg::sift_f2d_fold_folds_granule;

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

fn reserve_corr(buf: &mut CCorrRowBuf, extra_payload: u32) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if buf.overflow {
            return false;
        }
        if u64::from(buf.payload_len) + u64::from(extra_payload)
            > u64::from(SIFT_TRANSFORM_CORR_CAP)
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
                sift_host_realloc(buf.corrs.cast::<c_void>(), ptr::null_mut(), bytes, &mut eb)
                    .cast::<CTransformCorrection>()
            } else {
                pg_alloc(buf.cx, bytes, false).cast::<CTransformCorrection>()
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
                sift_host_realloc(
                    buf.payload.cast::<c_void>(),
                    ptr::null_mut(),
                    ncap as usize,
                    &mut eb,
                )
                .cast::<u8>()
            } else {
                pg_alloc(buf.cx, ncap as usize, false)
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let total = 8u32 + (vals.len() as u32) * 16 + (strs.len() as u32);
        let stride = corr_payload_stride(total);
        if !reserve_corr(buf, stride) {
            return;
        }
        let off = buf.payload_len;

        let dst = buf.payload.add(off as usize);
        ptr::write_unaligned(dst.cast::<CCorrRowHdr>(), hdr);
        if !vals.is_empty() {
            ptr::copy_nonoverlapping(vals.as_ptr().cast::<u8>(), dst.add(8), vals.len() * 16);
        }
        if !strs.is_empty() {
            sift_pg_base::guard::write_slice(dst.add(8 + vals.len() * 16), strs.as_ref());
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !buf.enabled || buf.overflow {
            return;
        }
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
        } = RowBufPtrs::from_raw(rb);

        let mut hdr_flags = 0u16;
        let mut vals: Vec<CCorrVal> = Vec::with_capacity(ncols);
        let mut strs: Vec<u8> = Vec::new();
        for c in 0..ncols {
            let est_c = if !estart.is_null() {
                *estart.add(c)
            } else {
                ptr::null()
            };
            if !est_c.is_null() {
                hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
                let (cnt, nlc) = (*est_c.add(r + 1) - *est_c.add(r), *nl.add(c));
                let is_n = !nlc.is_null() && *nlc.add(r);
                vals.push(CCorrVal {
                    leaf: c as u16,
                    kind: (*kinds.add(c)) as u8,
                    isnull: SIFT_CORR_VAL_GROUP | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
                    str_len: 0,
                    val: i64::from(cnt),
                });
                continue;
            }
            let (nlc, ck) = (*nl.add(c), *kinds.add(c));
            if nlc.is_null() || !corr_kind_ok(ck) {
                continue;
            }
            let par = if !parent.is_null() {
                *parent.add(c)
            } else {
                -1
            };
            let (e0, e1, base_f) = if par >= 0 {
                hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
                let ep = *estart.add(par as usize);
                (
                    (*ep.add(r)) as usize,
                    (*ep.add(r + 1)) as usize,
                    SIFT_CORR_VAL_CHILD,
                )
            } else {
                (r, r + 1, 0u8)
            };
            for idx in e0..e1 {
                let is_n = *nlc.add(idx);
                let mut v = make_corr_val(c, ck, base_f, is_n);
                if !is_n {
                    if ck == (SIFT_CELL_F8 as i32) {
                        v.val = (*(*fv.add(c)).add(idx)).to_bits() as i64;
                    } else if ck == (SIFT_CELL_STR as i32) {
                        let len = *(*slv.add(c)).add(idx);
                        v.str_len = len;
                        v.val = strs.len() as i64;
                        if len > 0 {
                            let sp = (*(*sv.add(c)).add(idx)).cast::<u8>();
                            strs.extend_from_slice(slice::from_raw_parts(sp, len as usize));
                        }
                    } else {
                        v.val = *(*iv.add(c)).add(idx);
                    }
                }
                vals.push(v);
            }
        }
        finish_corr_row(buf, hdr_flags, &vals, &strs, src_gen, granule, kind, flags);
    }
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
pub unsafe fn sift_corr_row_init(p_0: *mut CCorrRowBuf, p_1: *mut c_void, p_2: *mut HostMemCtx) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_result(p_1.cast(), || sift_rs_corr_row_init(p_0, p_1.cast(), p_2)) };
}

pub unsafe fn sift_rs_corr_row_init(
    buf: *mut CCorrRowBuf,
    rel: *mut HostRel,
    cx: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(buf, 0, 1);
        let use_cx = if !cx.is_null() {
            cx
        } else {
            sift_f2d_current_memctx()
        };
        let enabled = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_f2d_corr_row_enabled_try(rel, output, eb)
        })?;

        (*buf).cx = use_cx;
        (*buf).enabled = enabled;

        Ok(())
    }
}

/// # Safety
/// `buf`, `one`, and `dead` are nullable/valid pointers.
pub unsafe fn sift_corr_row_capture_dead(
    buf: *mut CCorrRowBuf,
    one: *const c_void,
    src_gen: u64,
    granule: u32,
    r0: u32,
    dead: *const *const u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if buf.is_null() || one.is_null() || dead.is_null() {
            return;
        }
        let br = &mut *buf;
        if !br.enabled || br.overflow {
            return;
        }
        let n = (*one.cast::<CSiftRowBuf>()).n.max(0) as usize;
        for r in 0..n {
            if bits_dead(dead, granule, (r0 as usize + r) as u16) {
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
pub unsafe fn sift_corr_row_snapshot_before_fold(
    buf: *const CCorrRowBuf,
    one: *const c_void,
    src_gen: u64,
    granule: u32,
    fold: *mut c_void,
) -> *mut CorrSnap {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if buf.is_null() || one.is_null() {
            return ptr::null_mut();
        }
        let br = &*buf;
        let n = (*one.cast::<CSiftRowBuf>()).n.max(0) as usize;
        if !br.enabled || br.overflow || n == 0 {
            return ptr::null_mut();
        }
        if !fold.is_null() && !sift_f2d_fold_folds_granule(fold, src_gen, granule) {
            return ptr::null_mut();
        }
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
        } = RowBufPtrs::from_raw(one);
        let nel_p = (*one.cast::<CSiftRowBuf>()).nelem.cast_const();

        let kinds = slice::from_raw_parts(kinds_p, ncols).to_vec();
        let parent = if !par_p.is_null() {
            Some(slice::from_raw_parts(par_p, ncols).to_vec())
        } else {
            None
        };
        let mut estart = vec![None; ncols];
        if !est_p.is_null() {
            for (c, slot) in estart.iter_mut().enumerate() {
                let ep = *est_p.add(c);
                if !ep.is_null() {
                    *slot = Some(slice::from_raw_parts(ep, n + 1).to_vec());
                }
            }
        }
        let mut i_cols = vec![Vec::new(); ncols];
        let mut f_cols = vec![Vec::new(); ncols];
        let mut s_cols = vec![Vec::new(); ncols];
        let mut isnull = vec![None; ncols];
        for c in 0..ncols {
            if estart[c].is_some() {
                let nlc = *nl.add(c);
                if !nlc.is_null() {
                    isnull[c] = Some(slice::from_raw_parts(nlc, n).to_vec());
                }
                continue;
            }
            if !corr_kind_ok(kinds[c]) {
                continue;
            }
            let par = parent.as_ref().map_or(-1, |p| p[c]);
            let cnt = if par >= 0 {
                (*nel_p.add(par as usize)) as usize
            } else {
                n
            };
            if cnt == 0 {
                continue;
            }
            let nlc = *nl.add(c);
            let nl_vec = slice::from_raw_parts(nlc, cnt).to_vec();
            if kinds[c] == (SIFT_CELL_F8 as i32) {
                let fslice = slice::from_raw_parts(*fv.add(c), cnt);
                f_cols[c] = fslice.iter().map(|x| x.to_bits()).collect();
            } else if kinds[c] == (SIFT_CELL_STR as i32) {
                let (sslice, lslice) = (
                    slice::from_raw_parts(*sv.add(c), cnt),
                    slice::from_raw_parts(*slv.add(c), cnt),
                );
                let mut v = Vec::with_capacity(cnt);
                for r in 0..cnt {
                    if !nl_vec[r] && lslice[r] > 0 {
                        v.push(
                            slice::from_raw_parts(sslice[r].cast::<u8>(), lslice[r] as usize)
                                .to_vec(),
                        );
                    } else {
                        v.push(Vec::new());
                    }
                }
                s_cols[c] = v;
            } else {
                i_cols[c] = slice::from_raw_parts(*iv.add(c), cnt).to_vec();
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
}

unsafe fn val_changed(
    snap: &CorrSnap,
    after: *const c_void,
    c: usize,
    ia: usize,
    ib: usize,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some(nlc) = snap.isnull[c].as_ref() else {
            return false;
        };
        let ar = &*after.cast::<CSiftRowBuf>();
        let anl = *ar.isnull.add(c);
        let a_null = *anl.add(ib);
        if nlc[ia] != a_null {
            return true;
        }
        if nlc[ia] {
            return false;
        }
        let ck = snap.kinds[c];
        if ck == (SIFT_CELL_F8 as i32) {
            let af = *ar.f.add(c);
            return snap.f_cols[c][ia] != (*af.add(ib)).to_bits();
        }
        if ck == (SIFT_CELL_STR as i32) {
            let (asv, aslv) = (*ar.s.add(c), *ar.slen.add(c));
            let alen = (*aslv.add(ib)) as usize;
            if snap.s_cols[c][ia].len() != alen {
                return true;
            }
            if alen == 0 {
                return false;
            }
            let abytes = slice::from_raw_parts((*asv.add(ib)).cast::<u8>(), alen);
            return snap.s_cols[c][ia].as_slice() != abytes;
        }
        let ai = *ar.i.add(c);
        snap.i_cols[c][ia] != *ai.add(ib)
    }
}

unsafe fn row_changed(snap: &CorrSnap, after: *const c_void, r: usize) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ar = &*after.cast::<CSiftRowBuf>();
        let aest = ar.estart.cast::<*const u32>();
        let anl = ar.isnull.cast::<*const bool>();
        for c in 0..snap.ncols {
            if let Some(ref est) = snap.estart[c] {
                let cn_a = est[r + 1] - est[r];
                let cn_b = if !aest.is_null() {
                    let ep = *aest.add(c);
                    if !ep.is_null() {
                        *ep.add(r + 1) - *ep.add(r)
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
                    let anlc = *anl.add(c);
                    if !anlc.is_null() && snl[r] != *anlc.add(r) {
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
                let b0 = (*(*aest.add(g)).add(r)) as usize;
                for k in 0..(a1 - a0) {
                    if val_changed(snap, after, c, a0 + k, b0 + k) {
                        return true;
                    }
                }
                continue;
            }
            if val_changed(snap, after, c, r, r) {
                return true;
            }
        }
        false
    }
}

/// # Safety
/// `snap` was returned by `sift_corr_row_snapshot_before_fold` (or null).
pub unsafe fn sift_corr_row_diff_after_fold(
    buf: *mut CCorrRowBuf,
    snap: *mut CorrSnap,
    after: *const c_void,
    src_gen: u64,
    granule: u32,
    r0: u32,
    dead: *const *const u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if snap.is_null() {
            return;
        }
        let snap_box = Box::from_raw(snap);
        if !buf.is_null() && !after.is_null() {
            let br = &mut *buf;
            let an = (*after.cast::<CSiftRowBuf>()).n as usize;
            if br.enabled && !br.overflow && an == snap_box.n {
                for r in 0..snap_box.n {
                    if !dead.is_null() && bits_dead(dead, granule, (r0 as usize + r) as u16) {
                        continue;
                    }
                    if !row_changed(&snap_box, after, r) {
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
pub unsafe fn sift_corr_row_attach_draft(d: *mut u8, buf: *const CCorrRowBuf) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() || buf.is_null() {
            return;
        }
        let br = &*buf;
        if !br.enabled {
            return;
        }
        if br.overflow {
            {
                *d.add(60) = 1;
                let fl = ptr::read_unaligned(d.add(16).cast::<u16>());
                ptr::write_unaligned(d.add(16).cast::<u16>(), fl & !SIFT_XFORM_F_COMPLETE_CORR);
            }
            return;
        }
        if br.ncorrs == 0 {
            return;
        }
        let (old_nc, old_pb) = (
            ptr::read_unaligned(d.add(48).cast::<u32>()),
            ptr::read_unaligned(d.add(136).cast::<u32>()),
        );
        let new_nc = old_nc + br.ncorrs;
        let new_pb = old_pb + br.payload_len;
        let (old_corrs, old_pay) = (
            ptr::read_unaligned(d.add(120).cast::<*mut CTransformCorrection>()),
            ptr::read_unaligned(d.add(128).cast::<*mut u8>()),
        );

        let mut eb = SiftErrBuf::zeroed();
        let corrs_bytes = (new_nc as usize) * core::mem::size_of::<CTransformCorrection>();
        let new_corrs = if !old_corrs.is_null() {
            sift_host_realloc(
                old_corrs.cast::<c_void>(),
                ptr::null_mut(),
                corrs_bytes,
                &mut eb,
            )
            .cast::<CTransformCorrection>()
        } else {
            pg_alloc(ptr::null_mut(), corrs_bytes, false).cast::<CTransformCorrection>()
        };
        let new_pay = if !old_pay.is_null() {
            sift_host_realloc(
                old_pay.cast::<c_void>(),
                ptr::null_mut(),
                new_pb.max(1) as usize,
                &mut eb,
            )
            .cast::<u8>()
        } else {
            pg_alloc(ptr::null_mut(), new_pb.max(1) as usize, false)
        };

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
