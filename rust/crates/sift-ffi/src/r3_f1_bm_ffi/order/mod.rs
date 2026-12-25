//! Format 1 key-cut ordering, merge, spill sort, and stream probing
//! (`src/col/f1/order/{order,sort,streams}.c` cutover).

pub mod merge;
pub mod sort;
pub mod streams;

use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_F4, SIFT_COLS_F8, SiftColDef, SiftColSchema};
use crate::c_host::sift_host_check_interrupts;
use crate::flip2_f1::batch::{sift_cbatch_create, sift_cbatch_reset};
use crate::flip2_f1::batch_unit::sift_cbatch_reserve;
use crate::flip2_f1::{SIFT_SB_PAGES, SiftColBatchC};
use crate::r3_f1_bm_ffi::abi::SIFT_COLD_SCOPE;
use crate::r3_f1_bm_ffi::seg_write::ColSegWriter as SiftColSegWriterC;

pub use sift_abi::format::SIFT_BOUND_COMPS;
pub const SIFT_COLK_SECOND_ROWS: u64 = 4096;
pub const SIFT_COLK_SCOPE_FLOOR: u64 = 2048;
pub const SIFT_SLICE_SLACK_PCT: u32 = 12;

/// C-ABI mirror of `OrderCtx` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct OrderCtxC {
    pub schema: *const SiftColSchema,
    pub leaf: *const c_int,
    pub nleaf: c_int,
    pub _pad: u32,
}

/// C-ABI mirror of `BoundKey` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BoundKeyC {
    pub k: [i64; SIFT_BOUND_COMPS],
    pub nul: [bool; SIFT_BOUND_COMPS],
    pub has_tid: bool,
    pub _pad0: [u8; 4],
    pub tid: u64,
    pub rows: u32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftColWindow` (104 bytes; `lo` @ 2, `hi` @ 42, `bounded` @ 88).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColWindowC {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: [u8; 40],
    pub hi: [u8; 40],
    pub _pad: [u8; 6],
    pub bounded: *const bool,
    pub _tail: u64,
}

/// Row reference compatible with `SiftColRowRef` prefix (`b`, `r`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RowRefC {
    pub b: *const SiftColBatchC,
    pub r: u32,
    pub chunk: u32,
}

const _: () = assert!(size_of::<OrderCtxC>() == 24);
const _: () = assert!(size_of::<BoundKeyC>() == 48);
const _: () = assert!(offset_of!(BoundKeyC, has_tid) == 27);
const _: () = assert!(offset_of!(BoundKeyC, tid) == 32);
const _: () = assert!(offset_of!(BoundKeyC, rows) == 40);
const _: () = assert!(size_of::<SiftColWindowC>() == 104);
const _: () = assert!(offset_of!(SiftColWindowC, lo) == 2);
const _: () = assert!(offset_of!(SiftColWindowC, hi) == 42);
const _: () = assert!(offset_of!(SiftColWindowC, bounded) == 88);
const _: () = assert!(size_of::<RowRefC>() == 16);

#[cfg(feature = "testing")]
unsafe extern "C" {
    pub(crate) fn sift_colb_peak_note();
}

#[cfg(not(feature = "testing"))]
#[inline]
pub(crate) unsafe fn sift_colb_peak_note() {}

#[allow(improper_ctypes)]
unsafe extern "C" {
    pub(crate) fn sift_r3_ord_add_scoped_rows(
        dst: *mut SiftColBatchC,
        refs: *const RowRefC,
        stride: usize,
        n: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_ord_colw_add(
        w: *mut SiftColSegWriterC,
        b: *const SiftColBatchC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub(crate) fn crun_key(def: &SiftColDef, key: i64) -> i64 {
    if (def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8) && key == -1 {
        0
    } else {
        key
    }
}

#[inline]
pub(crate) unsafe fn ref_null(x: &RowRefC, leaf: c_int) -> bool {
    // SAFETY: `x.b` is valid and non-null per caller contract.
    let v = unsafe { &*(*x.b).col.add(leaf as usize) };
    // SAFETY: `v.nulls.add` is valid and within bounds per caller contract.
    !v.nulls.is_null() && unsafe { (*v.nulls.add((x.r / 64) as usize) >> (x.r % 64)) & 1 } != 0
}

pub(crate) unsafe fn key_cmp_from(
    x: &RowRefC,
    y: &RowRefC,
    c: &OrderCtxC,
    from: usize,
    upto: usize,
) -> Ordering {
    let n = (c.nleaf as usize).min(upto);
    for i in from..n {
        // SAFETY: `c.leaf.add` is valid and within bounds per caller contract.
        let leaf = unsafe { *c.leaf.add(i) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `ref_null`.
        let nx = unsafe { ref_null(x, leaf) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `ref_null`.
        let ny = unsafe { ref_null(y, leaf) };
        if nx || ny {
            if nx != ny {
                return if nx {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            continue;
        }
        // SAFETY: `c.schema` is valid and non-null per caller contract.
        let def = unsafe { &*(*c.schema).cols.add(leaf as usize) };
        // SAFETY: `x.b` is valid and non-null per caller contract.
        let kx = crun_key(def, unsafe {
            *(*(*x.b).col.add(leaf as usize)).key.add(x.r as usize)
        });
        // SAFETY: `y.b` is valid and non-null per caller contract.
        let ky = crun_key(def, unsafe {
            *(*(*y.b).col.add(leaf as usize)).key.add(y.r as usize)
        });
        if kx != ky {
            return kx.cmp(&ky);
        }
    }
    Ordering::Equal
}

#[inline]
pub(crate) unsafe fn ref_cmp(x: &RowRefC, y: &RowRefC, c: &OrderCtxC) -> Ordering {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
    let ord = unsafe { key_cmp_from(x, y, c, 0, c.nleaf as usize) };
    if ord != Ordering::Equal {
        return ord;
    }
    // SAFETY: `x.b` is valid and non-null per caller contract.
    let tx = unsafe { *(*x.b).keys.add(x.r as usize) };
    // SAFETY: `y.b` is valid and non-null per caller contract.
    let ty = unsafe { *(*y.b).keys.add(y.r as usize) };
    tx.cmp(&ty)
}

#[derive(Copy, Clone)]
struct SortEnt {
    k: i64,
    k2: i64,
    tid: u64,
    rref: RowRefC,
    null1: bool,
    null2: bool,
}

pub(crate) unsafe fn sort_refs(refs: &mut [RowRefC], ctx: &OrderCtxC) {
    if refs.len() <= 1 {
        return;
    }
    let nleaf = ctx.nleaf as usize;
    // SAFETY: `ctx.leaf` is valid and within bounds per caller contract.
    let l0 = if nleaf > 0 { unsafe { *ctx.leaf } } else { 0 };
    let l1 = if nleaf > 1 {
        // SAFETY: `ctx.leaf.add` is valid and within bounds per caller contract.
        unsafe { *ctx.leaf.add(1) }
    } else {
        0
    };
    let d0 = if nleaf > 0 {
        // SAFETY: `ctx.schema` is valid and non-null per caller contract.
        Some(unsafe { &*(*ctx.schema).cols.add(l0 as usize) })
    } else {
        None
    };
    let d1 = if nleaf > 1 {
        // SAFETY: `ctx.schema` is valid and non-null per caller contract.
        Some(unsafe { &*(*ctx.schema).cols.add(l1 as usize) })
    } else {
        None
    };
    let mut ents: Vec<SortEnt> = Vec::with_capacity(refs.len());
    for &x in refs.iter() {
        // SAFETY: `x.b` is valid and non-null per caller contract.
        let tid = unsafe { *(*x.b).keys.add(x.r as usize) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `ref_null`.
        let null1 = nleaf > 0 && unsafe { ref_null(&x, l0) };
        let k = if let Some(def) = d0
            && !null1
        {
            // SAFETY: `x.b` is valid and non-null per caller contract.
            crun_key(def, unsafe {
                *(*(*x.b).col.add(l0 as usize)).key.add(x.r as usize)
            })
        } else {
            0
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `ref_null`.
        let null2 = nleaf > 1 && unsafe { ref_null(&x, l1) };
        let k2 = if let Some(def) = d1
            && !null2
        {
            // SAFETY: `x.b` is valid and non-null per caller contract.
            crun_key(def, unsafe {
                *(*(*x.b).col.add(l1 as usize)).key.add(x.r as usize)
            })
        } else {
            0
        };
        ents.push(SortEnt {
            k,
            k2,
            tid,
            rref: x,
            null1,
            null2,
        });
    }
    let cmp_key = |na: bool, ka: i64, nb: bool, kb: i64| -> Ordering {
        na.cmp(&nb)
            .then_with(|| if na { Ordering::Equal } else { ka.cmp(&kb) })
    };
    ents.sort_unstable_by(|x, y| {
        let ord1 = cmp_key(x.null1, x.k, y.null1, y.k);
        if ord1 != Ordering::Equal {
            return ord1;
        }
        if nleaf > 1 {
            let ord2 = cmp_key(x.null2, x.k2, y.null2, y.k2);
            if ord2 != Ordering::Equal {
                return ord2;
            }
            if nleaf > 2 {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
                let ord = unsafe { key_cmp_from(&x.rref, &y.rref, ctx, 2, nleaf) };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
        x.tid.cmp(&y.tid)
    });
    for (dst, e) in refs.iter_mut().zip(ents.iter()) {
        *dst = e.rref;
    }
}

unsafe fn sort_by_tid(refs: &mut [RowRefC], tp: &mut Vec<(u64, u32)>, tmp: &mut Vec<RowRefC>) {
    tp.clear();
    for (i, r) in refs.iter().enumerate() {
        // SAFETY: `r.b` is valid and non-null per caller contract.
        tp.push((unsafe { *(*r.b).keys.add(r.r as usize) }, i as u32));
    }
    tp.sort_unstable_by_key(|&(tid, _)| tid);
    tmp.clear();
    for &(_, pos) in tp.iter() {
        tmp.push(refs[pos as usize]);
    }
    refs.copy_from_slice(tmp);
}

unsafe fn key_run(ctx: &OrderCtxC, refs: &[RowRefC]) -> usize {
    let mut lo = 1usize;
    let mut hi = refs.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
        if unsafe { key_cmp_from(&refs[0], &refs[mid], ctx, 0, 1) } == Ordering::Equal {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

unsafe fn key_start(ctx: &OrderCtxC, refs: &[RowRefC], end: usize) -> usize {
    let mut lo = 0usize;
    let mut hi = end;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
        if unsafe { key_cmp_from(&refs[mid], &refs[end], ctx, 0, 1) } == Ordering::Equal {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

#[inline]
unsafe fn scope_order(c: &OrderCtxC) -> bool {
    c.nleaf > 0
        // SAFETY: `c.schema` is valid and non-null per caller contract.
        && (unsafe { (*(*c.schema).cols.add((*c.leaf) as usize)).flags } & SIFT_COLD_SCOPE) != 0
}

fn scope_seen(seen: &mut [u64], tid: u64) -> bool {
    let x = tid.wrapping_add(1);
    let mask = seen.len() - 1;
    let mut h = ((x.wrapping_mul(0x9E37_79B9_7F4A_7C15u64)) >> 32) as usize & mask;
    while seen[h] != 0 {
        if seen[h] == x {
            return true;
        }
        h = (h + 1) & mask;
    }
    seen[h] = x;
    false
}

unsafe fn scope_cut(ctx: &OrderCtxC, refs: &[RowRefC], end: usize, want: usize) -> usize {
    let avail = refs.len();
    let limit = end.min(SIFT_COLK_SCOPE_FLOOR as usize);
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_run`.
    let mut n = unsafe { key_run(ctx, &refs[..end]) };
    if n >= limit {
        return n;
    }
    let mut hsize = 16usize;
    while hsize < 2 * limit {
        hsize *= 2;
    }
    let mut seen = vec![0u64; hsize];
    for r in &refs[..n] {
        // SAFETY: `r.b` is valid and non-null per caller contract.
        scope_seen(&mut seen, unsafe { *(*r.b).keys.add(r.r as usize) });
    }
    while n < limit {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_run`.
        let run = unsafe { key_run(ctx, &refs[n..avail]) };
        let mut clash = n + run > limit || (n + run == avail && avail >= want);
        for i in 0..run {
            if clash {
                break;
            }
            // SAFETY: `refs` is valid and within bounds per caller contract.
            let tid = unsafe { *(*refs[n + i].b).keys.add(refs[n + i].r as usize) };
            clash = scope_seen(&mut seen, tid);
        }
        if clash {
            break;
        }
        n += run;
    }
    n
}

unsafe fn cut_at(
    ctx: &OrderCtxC,
    refs: &[RowRefC],
    unit_rows: usize,
    slack: usize,
    split: &mut bool,
) -> usize {
    let avail = refs.len();
    let mut end = avail.min(unit_rows);
    let second = ctx.nleaf > 1 && unit_rows >= 2 * (SIFT_COLK_SECOND_ROWS as usize);
    if second {
        let lim = avail.min(2 * (SIFT_COLK_SECOND_ROWS as usize));
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_run`.
        let run = unsafe { key_run(ctx, &refs[..lim]) };
        let more = run == 2 * (SIFT_COLK_SECOND_ROWS as usize);
        if more || *split {
            *split = more;
            return if more {
                SIFT_COLK_SECOND_ROWS as usize
            } else {
                run
            };
        }
    }
    *split = false;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `scope_order`.
    if unsafe { scope_order(ctx) } {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `scope_cut`.
        return unsafe { scope_cut(ctx, refs, end, unit_rows + slack + 1) };
    }
    if end < avail && ctx.nleaf > 0 {
        let mut best = 0usize;
        for d in 0..=slack {
            if best != 0 {
                break;
            }
            if end > d
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
                && unsafe { key_cmp_from(&refs[end - d - 1], &refs[end - d], ctx, 0, 1) }
                    != Ordering::Equal
            {
                best = end - d;
            }
            if best == 0
                && d > 0
                && end + d < avail
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
                && unsafe { key_cmp_from(&refs[end + d - 1], &refs[end + d], ctx, 0, 1) }
                    != Ordering::Equal
            {
                best = end + d;
            }
        }
        if best > 0 {
            end = best;
        }
    }
    if second
        && end < avail
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
        && unsafe { key_cmp_from(&refs[end - 1], &refs[end], ctx, 0, 1) } == Ordering::Equal
    {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_start`.
        let start = unsafe { key_start(ctx, refs, end) };
        let lim = (avail - start).min(2 * (SIFT_COLK_SECOND_ROWS as usize));
        if start > 0
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_run`.
            && unsafe { key_run(ctx, &refs[start..start + lim]) }
                == 2 * (SIFT_COLK_SECOND_ROWS as usize)
        {
            end = start;
        }
    }
    end
}

/// Rust-native segment writer cutter callback (`SiftColCutFn` without C/longjmp bounce).
pub(crate) type ColCutFnRs =
    fn(*mut c_void, *mut SiftColSegWriterC, bool) -> Result<*mut SiftColSegWriterC, SiftError>;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cut_rows<FN, FD>(
    mut w: *mut SiftColSegWriterC,
    mut refs_slice: Option<&mut [RowRefC]>,
    mut next_fn: FN,
    mut done_fn: FD,
    schema: *const SiftColSchema,
    ctx: &OrderCtxC,
    unit_rows: u32,
    cx: *mut HostMemCtx,
    cutfn: Option<ColCutFnRs>,
    cutarg: *mut c_void,
    seq0: u32,
) -> Result<c_int, SiftError>
where
    FN: FnMut() -> Result<Option<RowRefC>, SiftError>,
    FD: FnMut(&[RowRefC]),
{
    let ur = unit_rows as usize;
    let slack = ur / 4;
    let want = ur + slack + 1;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_create`.
    let out = unsafe { sift_cbatch_create(cx, schema) };
    let mut win: Vec<RowRefC> = if refs_slice.is_some() {
        Vec::new()
    } else {
        Vec::with_capacity(2 * want + 2)
    };
    let mut tp: Vec<(u64, u32)> = Vec::with_capacity(want);
    let mut tmp: Vec<RowRefC> = Vec::with_capacity(want);
    let mut pos = 0usize;
    let mut whead = 0usize;
    let mut seq = seq0;
    let mut num = 0u32;
    let mut eof = false;
    let mut split = false;

    loop {
        let (end, u_ptr, open_after) = if let Some(ref mut rs) = refs_slice {
            let avail = want.min(rs.len() - pos);
            if avail == 0 {
                break;
            }
            let u = &mut rs[pos..pos + avail];
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cut_at`.
            let end = unsafe { cut_at(ctx, u, ur, slack, &mut split) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sort_by_tid`.
            unsafe { sort_by_tid(&mut u[..end], &mut tp, &mut tmp) };
            let open_after = ctx.nleaf > 0
                && avail > end
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
                && unsafe { key_cmp_from(&u[end - 1], &u[end], ctx, 0, 1) } == Ordering::Equal;
            (end, u.as_ptr(), open_after)
        } else {
            if whead > want {
                win.drain(..whead);
                whead = 0;
            }
            while !eof && (win.len() - whead) < want {
                if let Some(r) = next_fn()? {
                    win.push(r);
                } else {
                    eof = true;
                }
            }
            let avail = win.len() - whead;
            if avail == 0 {
                break;
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cut_at`.
            let end = unsafe { cut_at(ctx, &win[whead..], ur, slack, &mut split) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sort_by_tid`.
            unsafe { sort_by_tid(&mut win[whead..whead + end], &mut tp, &mut tmp) };
            if cutfn.is_some() && (win.len() - whead) == end && !eof {
                if let Some(r) = next_fn()? {
                    win.push(r);
                } else {
                    eof = true;
                }
            }
            let open_after = ctx.nleaf > 0
                && (win.len() - whead) > end
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_cmp_from`.
                && unsafe { key_cmp_from(&win[whead + end - 1], &win[whead + end], ctx, 0, 1) }
                    == Ordering::Equal;
            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
            (end, unsafe { win.as_ptr().add(whead) }, open_after)
        };

        if ctx.nleaf == 0 {
            // SAFETY: `u_ptr` is valid and properly aligned per caller contract.
            let first_ref = unsafe { &*u_ptr };
            let first_blk =
                // SAFETY: `first_ref.b` is valid and non-null per caller contract.
                (unsafe { *(*first_ref.b).keys.add(first_ref.r as usize) } >> 16) as u32;
            num = (num + u32::from(seq > 0)).max(first_blk / (SIFT_SB_PAGES as u32));
        } else {
            num = seq;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colb_peak_note`, `sift_cbatch_reset`.
        unsafe {
            sift_colb_peak_note();
            sift_cbatch_reset(out, num);
            sift_cbatch_reserve(out, end as u32);
            (*out).keyed = true;
        }
        seq += 1;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_add_scoped_rows`.
            unsafe { sift_r3_ord_add_scoped_rows(out, u_ptr, size_of::<RowRefC>(), end as u32, eb) }
        })?;
        if w.is_null() {
            if let Some(cf) = cutfn {
                w = cf(cutarg, ptr::null_mut(), false)?;
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_colw_add`.
        crate::guard::host_try(|eb| unsafe { sift_r3_ord_colw_add(w, out, eb) })?;
        if let Some(cf) = cutfn {
            w = cf(cutarg, w, open_after)?;
        }
        if refs_slice.is_some() {
            pos += end;
        } else {
            done_fn(&win[whead..whead + end]);
            whead += end;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_host_check_interrupts`.
        crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
    }
    Ok((seq - seq0) as c_int)
}

/// FFI entrypoint for `sift_colk_write`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colk_write(
    w: *mut SiftColSegWriterC,
    in_batches: *const *mut SiftColBatchC,
    nin: c_int,
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    unit_rows: u32,
    cx: *mut HostMemCtx,
    unit_base: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ctx = OrderCtxC {
            schema,
            leaf,
            nleaf,
            _pad: 0,
        };
        let mut total = 0usize;
        for i in 0..(nin as usize) {
            // SAFETY: `in_batches.add` is valid and within bounds per caller contract.
            total += unsafe { (*(*in_batches.add(i))).nrows } as usize;
        }
        if total == 0 {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = 0 };
            return Ok(());
        }
        let mut refs = Vec::with_capacity(total);
        for i in 0..(nin as usize) {
            // SAFETY: `in_batches.add` is valid and within bounds per caller contract.
            let b = unsafe { *in_batches.add(i) };
            // SAFETY: `b` is valid and non-null per caller contract.
            let nr = unsafe { (*b).nrows };
            for r in 0..nr {
                refs.push(RowRefC { b, r, chunk: 0 });
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sort_refs`.
        unsafe { sort_refs(&mut refs, &ctx) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cut_rows`, `null`.
        let units = unsafe {
            cut_rows(
                w,
                Some(&mut refs),
                || Ok(None),
                |_| {},
                schema,
                &ctx,
                unit_rows,
                cx,
                None,
                ptr::null_mut(),
                unit_base,
            )?
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = units };
        Ok(())
    })
}

/// Direct C-ABI export for `sift_colk_row_cmp`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_colk_row_cmp(
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    a: *const SiftColBatchC,
    ra: u32,
    b: *const SiftColBatchC,
    rb: u32,
) -> c_int {
    let ctx = OrderCtxC {
        schema,
        leaf,
        nleaf,
        _pad: 0,
    };
    let x = RowRefC {
        b: a,
        r: ra,
        chunk: 0,
    };
    let y = RowRefC { b, r: rb, chunk: 0 };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `ref_cmp`.
    match unsafe { ref_cmp(&x, &y, &ctx) } {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
