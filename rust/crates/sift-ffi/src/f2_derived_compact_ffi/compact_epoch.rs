//! C-ABI FFI exports replacing `src/col/f2/compact/epoch.c`, backed by
//! `sift-f2-compact::epoch`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_ZONE_NONE;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_compact::epoch::{
    CompactCut, EpochKind, SIFT_EPOCH_JOIN_MAX, SIFT_EPOCH_NULL, bounds_hold, epoch_of,
    parse_epoch_spec, part_flag,
};
use sift_f2_wire::tags::{
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PART_FLAG_TIME_HOT,
};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_copy_row;

use super::SiftPartDesc;
use super::compact::SiftCompactCut;

const SIFT_PREAGG_SHARE_SIZE: usize = 13_544;
const SIFT_PREAGG_SHARE_SLACK_OFF: usize = 13_528;
const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;

/// C-ABI mirror of `SiftZone` in `src/col/granule/granule.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<SiftZone>() == 24);

/// Minimal view of `SiftPartSpec` exposing `time_cols` at offset 92.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartSpecView {
    pub _pad0: [u8; 92],
    pub time_cols: [i16; 2],
}

const _: () = assert!(core::mem::offset_of!(SiftPartSpecView, time_cols) == 92);

/// Minimal view of `SiftRowBuf` exposing `n`, `xmin`, `cmin`, `i`, `isnull`, `mem_bytes`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowBufView {
    pub _pad0: [u8; 16],
    pub n: c_int,
    pub _pad1: [u8; 12],
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub _pad2: [u8; 16],
    pub i: *const *const i64,
    pub _pad3: [u8; 24],
    pub isnull: *const *const bool,
    pub _pad4: [u8; 96],
    pub mem_bytes: usize,
}

const _: () = assert!(core::mem::offset_of!(SiftRowBufView, n) == 16);
const _: () = assert!(core::mem::offset_of!(SiftRowBufView, xmin) == 32);
const _: () = assert!(core::mem::offset_of!(SiftRowBufView, cmin) == 40);
const _: () = assert!(core::mem::offset_of!(SiftRowBufView, i) == 64);
const _: () = assert!(core::mem::offset_of!(SiftRowBufView, isnull) == 96);
const _: () = assert!(core::mem::offset_of!(SiftRowBufView, mem_bytes) == 200);

/// C-ABI mirror of `SiftEpochSinkSlot` in `src/col/f2/compact/epoch.h` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEpochSinkSlot {
    pub epoch_id: i64,
    pub rb: *mut SiftRowBufView,
    pub preagg: *mut c_void,
    pub join_slots: [c_int; SIFT_EPOCH_JOIN_MAX],
    pub join_count: c_int,
    pub join_bytes: u64,
}

const _: () = assert!(core::mem::size_of::<SiftEpochSinkSlot>() == 104);

/// C-ABI mirror of `SiftEpochSink` in `src/col/f2/compact/epoch.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftEpochSink {
    pub items: *mut SiftEpochSinkSlot,
    pub nbuckets: c_int,
    pub cap: c_int,
    pub slack: u64,
    pub cx: *mut HostMemCtx,
    pub ht: *mut c_int,
    pub ht_cap: c_int,
}

const _: () = assert!(core::mem::size_of::<SiftEpochSink>() == 48);

/// C-ABI mirror of `SiftHybEpochInfo` in `src/col/f2/compact/epoch.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftHybEpochInfo {
    pub epoch_id: i64,
    pub rb: *mut SiftRowBufView,
    pub has_pass: bool,
    pub has_rew: bool,
    pub cross_granule: bool,
}

const _: () = assert!(core::mem::size_of::<SiftHybEpochInfo>() == 24);

/// C-ABI mirror of `SiftHybEpochs` in `src/col/f2/compact/epoch.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftHybEpochs {
    pub items: *mut SiftHybEpochInfo,
    pub nbuckets: c_int,
    pub cap: c_int,
    pub ht: *mut c_int,
    pub ht_cap: c_int,
}

const _: () = assert!(core::mem::size_of::<SiftHybEpochs>() == 32);

pub type SiftEpochNewRbFn =
    unsafe extern "C" fn(ctx: *mut c_void, spec: *const SiftPartSpecView) -> *mut SiftRowBufView;

#[inline]
const fn u32_to_epoch_kind(v: u32) -> EpochKind {
    match v {
        1 => EpochKind::Day,
        2 => EpochKind::Week,
        3 => EpochKind::Month,
        4 => EpochKind::Quarter,
        5 => EpochKind::Year,
        _ => EpochKind::None,
    }
}

#[inline]
const fn epoch_kind_to_u32(k: EpochKind) -> u32 {
    match k {
        EpochKind::None => 0,
        EpochKind::Day => 1,
        EpochKind::Week => 2,
        EpochKind::Month => 3,
        EpochKind::Quarter => 4,
        EpochKind::Year => 5,
    }
}

#[inline]
fn to_rust_cut(c: &SiftCompactCut) -> CompactCut {
    CompactCut {
        slot: c.slot as usize,
        at: c.at,
        tier: c.tier,
        epoch_kind: u32_to_epoch_kind(c.epoch_kind),
        epoch_mult: c.epoch_mult,
        time_unit: c.time_unit,
    }
}

#[inline]
const fn hash_i64(v: i64) -> u32 {
    let mut x = v as u64;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^= x >> 33;
    x as u32
}

/// # Safety
/// `spec` is null or a NUL-terminated C string; `kind` and `mult` are null or valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_parse(
    spec: *const c_char,
    kind: *mut u32,
    mult: *mut u32,
) -> *const c_char {
    // SAFETY: optional outputs checked non-null.
    unsafe {
        if !kind.is_null() {
            *kind = 0;
        }
        if !mult.is_null() {
            *mult = 1;
        }
    }
    if spec.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees `spec` is NUL-terminated.
    let Ok(s) = (unsafe { CStr::from_ptr(spec) }).to_str() else {
        return c"time_slice must be 'off' or '[N] day|week|month|quarter|year'".as_ptr();
    };
    match parse_epoch_spec(s) {
        Ok((k, m)) => {
            // SAFETY: optional outputs checked non-null.
            unsafe {
                if !kind.is_null() {
                    *kind = epoch_kind_to_u32(k);
                }
                if !mult.is_null() {
                    *mult = m;
                }
            }
            ptr::null()
        }
        Err(err) => {
            let msg = err.to_string();
            if msg.contains("between 1 and 10000") {
                c"time_slice multiplier must be between 1 and 10000".as_ptr()
            } else if msg.contains("at least 1") {
                c"time_slice multiplier must be at least 1".as_ptr()
            } else {
                c"time_slice must be 'off' or '[N] day|week|month|quarter|year'".as_ptr()
            }
        }
    }
}

/// # Safety
/// `cut` is null or valid; `spec` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_cut_splits(
    cut: *const SiftCompactCut,
    spec: *const SiftPartSpecView,
) -> bool {
    // SAFETY: caller passes valid pointers (or null for `cut`).
    let (Some(cr), Some(sr)) = (unsafe { cut.as_ref() }, unsafe { spec.as_ref() }) else {
        return false;
    };
    let s = cr.slot as usize;
    if s >= sr.time_cols.len() || sr.time_cols[s] <= 0 {
        return false;
    }
    cr.epoch_kind != 0 || cr.at != i64::MIN
}

/// # Safety
/// `cut` must point to a valid `SiftCompactCut`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_of(cut: *const SiftCompactCut, val: i64) -> i64 {
    // SAFETY: caller passes a valid `SiftCompactCut`.
    let Some(cr) = (unsafe { cut.as_ref() }) else {
        return 0;
    };
    epoch_of(&to_rust_cut(cr), val)
}

/// # Safety
/// `cut`, `spec`, and `rb` must be valid; `0 <= r < rb.n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_of_row(
    cut: *const SiftCompactCut,
    spec: *const SiftPartSpecView,
    rb: *const SiftRowBufView,
    r: c_int,
) -> i64 {
    // SAFETY: caller passes valid pointers.
    let (Some(cr), Some(sr), Some(rbr)) =
        (unsafe { cut.as_ref() }, unsafe { spec.as_ref() }, unsafe {
            rb.as_ref()
        })
    else {
        return 0;
    };
    let s = cr.slot as usize;
    if s >= sr.time_cols.len() {
        return 0;
    }
    let c = i32::from(sr.time_cols[s]) - 1;
    if c < 0 || r < 0 || rbr.isnull.is_null() || rbr.i.is_null() {
        return 0;
    }
    let ci = c as usize;
    let ri = r as usize;
    // SAFETY: caller guarantees `isnull[ci][ri]` and `i[ci][ri]` are in bounds.
    let is_null = unsafe { *(*rbr.isnull.add(ci)).add(ri) };
    if cr.epoch_kind == 0 {
        if cr.at == i64::MIN || is_null {
            return 0;
        }
        // SAFETY: `i[ci][ri]` is valid for non-null row.
        let v = unsafe { *(*rbr.i.add(ci)).add(ri) };
        return i64::from(v < cr.at);
    }
    if is_null {
        return SIFT_EPOCH_NULL;
    }
    // SAFETY: `i[ci][ri]` is valid for non-null row.
    let v = unsafe { *(*rbr.i.add(ci)).add(ri) };
    epoch_of(&to_rust_cut(cr), v)
}

/// # Safety
/// `cut`, `z`, and `ok` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_of_granule(
    cut: *const SiftCompactCut,
    z: *const SiftZone,
    nrows: u16,
    ok: *mut bool,
) -> i64 {
    if ok.is_null() {
        return 0;
    }
    // SAFETY: `ok` is valid.
    unsafe { *ok = true };
    // SAFETY: caller passes valid `cut` and `z`.
    let (Some(cr), Some(zr)) = (unsafe { cut.as_ref() }, unsafe { z.as_ref() }) else {
        return 0;
    };
    if cr.epoch_kind == 0 {
        if cr.at == i64::MIN {
            return 0;
        }
        if (zr.flags & SIFT_ZONE_NONE) != 0 {
            // SAFETY: `ok` is valid.
            unsafe { *ok = zr.nnull == u32::from(nrows) };
            return 0;
        }
        if zr.min >= cr.at {
            return 0;
        }
        if zr.nnull == 0 && zr.max < cr.at {
            return 1;
        }
        // SAFETY: `ok` is valid.
        unsafe { *ok = false };
        return 0;
    }
    if (zr.flags & SIFT_ZONE_NONE) != 0 {
        // SAFETY: `ok` is valid.
        unsafe { *ok = zr.nnull == u32::from(nrows) };
        return SIFT_EPOCH_NULL;
    }
    if zr.nnull > 0 {
        // SAFETY: `ok` is valid.
        unsafe { *ok = false };
        return 0;
    }
    let rc = to_rust_cut(cr);
    let lo = epoch_of(&rc, zr.min);
    let hi = epoch_of(&rc, zr.max);
    if lo == hi {
        lo
    } else {
        // SAFETY: `ok` is valid.
        unsafe { *ok = false };
        0
    }
}

/// # Safety
/// `p`, `cut`, and `epoch_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_of_part(
    p: *const SiftPartDesc,
    cut: *const SiftCompactCut,
    bounds_hold_flag: bool,
    epoch_out: *mut i64,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(pr), Some(cr), Some(eout)) =
        (unsafe { p.as_ref() }, unsafe { cut.as_ref() }, unsafe {
            epoch_out.as_mut()
        })
    else {
        return false;
    };
    let s = cr.slot as usize;
    let has = if s == 0 {
        SIFT_PART_FLAG_HAS_TIME0
    } else {
        SIFT_PART_FLAG_HAS_TIME1
    };
    if cr.epoch_kind == 0 {
        if cr.at == i64::MIN {
            *eout = 0;
            return true;
        }
        if !bounds_hold_flag || (u32::from(pr.flags) & has) == 0 {
            return false;
        }
        if pr.time_min[s] > pr.time_max[s] || pr.time_min[s] >= cr.at {
            *eout = 0;
            return true;
        }
        if pr.time_max[s] < cr.at {
            *eout = 1;
            return true;
        }
        return false;
    }
    if !bounds_hold_flag || (u32::from(pr.flags) & has) == 0 {
        return false;
    }
    if pr.time_min[s] > pr.time_max[s] {
        *eout = SIFT_EPOCH_NULL;
        return true;
    }
    let rc = to_rust_cut(cr);
    let lo = epoch_of(&rc, pr.time_min[s]);
    let hi = epoch_of(&rc, pr.time_max[s]);
    if lo != hi {
        return false;
    }
    *eout = lo;
    true
}

/// # Safety
/// `p` is valid; `cut` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_part_aged(
    p: *const SiftPartDesc,
    cut: *const SiftCompactCut,
    bounds_hold_flag: bool,
) -> bool {
    // SAFETY: caller passes valid pointers (or null for `cut`).
    let (Some(pr), Some(cr)) = (unsafe { p.as_ref() }, unsafe { cut.as_ref() }) else {
        return false;
    };
    let s = cr.slot as usize;
    let has = if s == 0 {
        SIFT_PART_FLAG_HAS_TIME0
    } else {
        SIFT_PART_FLAG_HAS_TIME1
    };
    if !cr.tier
        || cr.at == i64::MIN
        || !bounds_hold_flag
        || (u32::from(pr.flags) & SIFT_PART_FLAG_TIME_HOT) == 0
        || (u32::from(pr.flags) & has) == 0
    {
        return false;
    }
    if pr.time_min[s] > pr.time_max[s] {
        return cr.epoch_kind != 0;
    }
    if cr.epoch_kind == 0 {
        return pr.time_max[s] < cr.at;
    }
    let rc = to_rust_cut(cr);
    epoch_of(&rc, pr.time_max[s]) < epoch_of(&rc, cr.at)
}

/// # Safety
/// `cut` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_bounds_hold(
    cut: *const SiftCompactCut,
    dirty_time: u16,
) -> bool {
    // SAFETY: caller passes null or valid `cut`.
    let Some(cr) = (unsafe { cut.as_ref() }) else {
        return true;
    };
    bounds_hold(Some(&to_rust_cut(cr)), dirty_time)
}

/// # Safety
/// `cut` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_part_flag(cut: *const SiftCompactCut, epoch_id: i64) -> u32 {
    // SAFETY: caller passes valid `cut`.
    let Some(cr) = (unsafe { cut.as_ref() }) else {
        return 0;
    };
    u32::from(part_flag(&to_rust_cut(cr), epoch_id))
}

// ---- open-addressed int64 -> index hash table matching `epoch.c` ----

unsafe fn ht_rebuild(
    ht_p: &mut *mut c_int,
    ht_cap_p: &mut c_int,
    base: *const u8,
    stride: usize,
    n: usize,
    cx: *mut HostMemCtx,
) {
    let mut ncap = 64usize;
    while ncap < n * 2 {
        ncap *= 2;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates in `cx` (or `CurrentMemoryContext` when null); never longjmps.
    let nht = unsafe {
        sift_host_alloc(
            cx,
            ptr::null_mut(),
            ncap * core::mem::size_of::<c_int>(),
            0,
            false,
            &mut eb,
        )
        .cast::<c_int>()
    };
    if nht.is_null() {
        return;
    }
    // SAFETY: `nht` holds `ncap` writable ints.
    let table = unsafe { slice::from_raw_parts_mut(nht, ncap) };
    table.fill(-1);
    let mask = (ncap - 1) as u32;
    for i in 0..n {
        // SAFETY: `base + i * stride` holds an `i64` epoch_id at offset 0.
        let k = unsafe { ptr::read(base.add(i * stride).cast::<i64>()) };
        let mut pos = (hash_i64(k) & mask) as usize;
        while table[pos] >= 0 {
            pos = (pos + 1) & (ncap - 1);
        }
        table[pos] = i as c_int;
    }
    if !ht_p.is_null() {
        // SAFETY: prior hash table was host-allocated.
        unsafe { sift_host_free((*ht_p).cast()) };
    }
    *ht_p = nht;
    *ht_cap_p = ncap as c_int;
}

unsafe fn ht_append(
    ht: &mut *mut c_int,
    cap: &mut c_int,
    base: *const u8,
    stride: usize,
    n: usize,
    cx: *mut HostMemCtx,
) {
    if ht.is_null() && n <= 16 {
        return;
    }
    if ht.is_null() || (n * 2) >= (*cap as usize) {
        // SAFETY: forwards validated parameters.
        unsafe { ht_rebuild(ht, cap, base, stride, n, cx) };
        return;
    }
    let mask = (*cap as usize) - 1;
    // SAFETY: `base + (n - 1) * stride` holds an `i64` epoch_id at offset 0.
    let k = unsafe { ptr::read(base.add((n - 1) * stride).cast::<i64>()) };
    let mut pos = (hash_i64(k) as usize) & mask;
    // SAFETY: `*ht` holds `*cap` ints.
    let table = unsafe { slice::from_raw_parts_mut(*ht, *cap as usize) };
    while table[pos] >= 0 {
        pos = (pos + 1) & mask;
    }
    table[pos] = (n - 1) as c_int;
}

unsafe fn ht_lookup(
    ht: *const c_int,
    ht_cap: c_int,
    base: *const u8,
    stride: usize,
    n: usize,
    key: i64,
) -> c_int {
    if ht.is_null() {
        for i in 0..n {
            // SAFETY: `base + i * stride` holds an `i64` epoch_id at offset 0.
            let k = unsafe { ptr::read(base.add(i * stride).cast::<i64>()) };
            if k == key {
                return i as c_int;
            }
        }
        return -1;
    }
    let mask = (ht_cap as usize) - 1;
    let mut pos = (hash_i64(key) as usize) & mask;
    // SAFETY: `ht` holds `ht_cap` readable ints.
    let table = unsafe { slice::from_raw_parts(ht, ht_cap as usize) };
    while table[pos] >= 0 {
        let idx = table[pos] as usize;
        // SAFETY: `idx < n`, so `base + idx * stride` is valid.
        let k = unsafe { ptr::read(base.add(idx * stride).cast::<i64>()) };
        if k == key {
            return idx as c_int;
        }
        pos = (pos + 1) & mask;
    }
    -1
}

#[allow(clippy::too_many_arguments)]
unsafe fn epoch_ensure_raw(
    ht: &mut *mut c_int,
    ht_cap: &mut c_int,
    items: &mut *mut u8,
    nbuckets: &mut c_int,
    cap: &mut c_int,
    elem_sz: usize,
    cx: *mut HostMemCtx,
    epoch_id: i64,
) -> c_int {
    let n = (*nbuckets).max(0) as usize;
    // SAFETY: `items` holds `n` elements of `elem_sz` bytes.
    let idx = unsafe { ht_lookup(*ht, *ht_cap, *items, elem_sz, n, epoch_id) };
    if idx >= 0 {
        return idx;
    }
    if *nbuckets == *cap {
        let old_cap = (*cap).max(0) as usize;
        let new_cap = (old_cap.saturating_mul(2).max(8)).min(MAX_ALLOC_SIZE / elem_sz);
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates in `cx` (or `CurrentMemoryContext` when null); never longjmps.
        let new_items = unsafe {
            sift_host_alloc(cx, ptr::null_mut(), new_cap * elem_sz, 0, false, &mut eb).cast::<u8>()
        };
        if new_items.is_null() {
            return -1;
        }
        if !items.is_null() {
            if n > 0 {
                // SAFETY: copies `n` existing elements to distinct buffer.
                unsafe { ptr::copy_nonoverlapping(*items, new_items, n * elem_sz) };
            }
            // SAFETY: frees previous host allocation.
            unsafe { sift_host_free((*items).cast()) };
        }
        *items = new_items;
        *cap = new_cap as c_int;
    }
    let out_idx = *nbuckets;
    *nbuckets += 1;
    // SAFETY: `out_idx < *cap`, so `slot` is valid for `elem_sz` bytes.
    unsafe {
        let slot = (*items).add((out_idx as usize) * elem_sz);
        ptr::write_bytes(slot, 0, elem_sz);
        ptr::write(slot.cast::<i64>(), epoch_id);
        ht_append(ht, ht_cap, *items, elem_sz, *nbuckets as usize, cx);
    }
    out_idx
}

/// # Safety
/// `es` must point to a valid `SiftEpochSink`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_sink_init(
    es: *mut SiftEpochSink,
    cx: *mut HostMemCtx,
    slack: u64,
) {
    if es.is_null() {
        return;
    }
    // SAFETY: `es` is valid.
    unsafe {
        *es = SiftEpochSink {
            items: ptr::null_mut(),
            nbuckets: 0,
            cap: 0,
            slack,
            cx,
            ht: ptr::null_mut(),
            ht_cap: 0,
        };
    }
}

/// # Safety
/// `es` must point to a valid `SiftEpochSink`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_sink_ensure(es: *mut SiftEpochSink, epoch_id: i64) -> c_int {
    // SAFETY: caller passes a valid `SiftEpochSink`.
    let Some(esr) = (unsafe { es.as_mut() }) else {
        return -1;
    };
    let mut raw_items = esr.items.cast::<u8>();
    // SAFETY: `epoch_id` sits at offset 0 of `SiftEpochSinkSlot`.
    let idx = unsafe {
        epoch_ensure_raw(
            &mut esr.ht,
            &mut esr.ht_cap,
            &mut raw_items,
            &mut esr.nbuckets,
            &mut esr.cap,
            core::mem::size_of::<SiftEpochSinkSlot>(),
            esr.cx,
            epoch_id,
        )
    };
    esr.items = raw_items.cast::<SiftEpochSinkSlot>();
    idx
}

/// # Safety
/// `es` and `slot` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_sink_preagg(
    es: *mut SiftEpochSink,
    slot: *mut SiftEpochSinkSlot,
) -> *mut c_void {
    // SAFETY: caller passes valid pointers.
    let (Some(esr), Some(sr)) = (unsafe { es.as_mut() }, unsafe { slot.as_mut() }) else {
        return ptr::null_mut();
    };
    if sr.preagg.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates zeroed `SiftPreaggShare` (13,544 bytes) in `esr.cx`.
        let p = unsafe {
            sift_host_alloc(
                esr.cx,
                ptr::null_mut(),
                SIFT_PREAGG_SHARE_SIZE,
                0,
                true,
                &mut eb,
            )
        };
        if p.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `budget.slack` sits at compiler-verified byte offset 13,528.
        unsafe {
            ptr::write(
                p.cast::<u8>()
                    .add(SIFT_PREAGG_SHARE_SLACK_OFF)
                    .cast::<u64>(),
                esr.slack,
            );
        }
        sr.preagg = p;
    }
    sr.preagg
}

/// # Safety
/// All pointers and callback must satisfy `sift_epoch_split_rb` in `col/f2/compact/epoch.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_epoch_split_rb(
    cut: *const SiftCompactCut,
    spec: *const SiftPartSpecView,
    src: *mut SiftRowBufView,
    es: *mut SiftEpochSink,
    new_rb: SiftEpochNewRbFn,
    rb_ctx: *mut c_void,
    single_ep: *mut i64,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(src_r), Some(es_r), Some(sep)) =
        (unsafe { src.as_ref() }, unsafe { es.as_mut() }, unsafe {
            single_ep.as_mut()
        })
    else {
        return false;
    };
    if src_r.n <= 0 {
        *sep = 0;
        return false;
    }
    // SAFETY: `0 < src_r.n`.
    let ep0 = unsafe { sift_epoch_of_row(cut, spec, src, 0) };
    let mut mixed = false;
    for r in 1..src_r.n {
        // SAFETY: `r < src_r.n`.
        if unsafe { sift_epoch_of_row(cut, spec, src, r) } != ep0 {
            mixed = true;
            break;
        }
    }
    if !mixed {
        *sep = ep0;
        return false;
    }
    for r in 0..src_r.n {
        // SAFETY: `r < src_r.n`.
        let ep = unsafe { sift_epoch_of_row(cut, spec, src, r) };
        // SAFETY: `es_r` is valid.
        let b = unsafe { sift_epoch_sink_ensure(es_r, ep) };
        if b < 0 {
            return true;
        }
        // SAFETY: `0 <= b < es_r.nbuckets`.
        let slot = unsafe { &mut *es_r.items.add(b as usize) };
        if slot.rb.is_null() {
            // SAFETY: caller-provided `new_rb` callback allocates a `SiftRowBuf`.
            slot.rb = unsafe { new_rb(rb_ctx, spec) };
        }
        // SAFETY: `xmin` and `cmin` hold `src_r.n` elements.
        let (xm, cm) = unsafe { (*src_r.xmin.add(r as usize), *src_r.cmin.add(r as usize)) };
        // SAFETY: copies row `r` from `src` to `slot.rb`.
        unsafe { sift_rowbuf_copy_row(slot.rb.cast(), src.cast(), r, xm, cm, 0) };
    }
    true
}

/// # Safety
/// `he` must point to a valid `SiftHybEpochs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hyb_epochs_init(he: *mut SiftHybEpochs) {
    if !he.is_null() {
        // SAFETY: `he` is valid; zero-init clears all pointers and counters.
        unsafe { ptr::write_bytes(he, 0, 1) };
    }
}

/// # Safety
/// `he` must point to a valid `SiftHybEpochs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hyb_epochs_find(he: *const SiftHybEpochs, epoch_id: i64) -> c_int {
    // SAFETY: caller passes a valid `SiftHybEpochs`.
    let Some(her) = (unsafe { he.as_ref() }) else {
        return -1;
    };
    let n = her.nbuckets.max(0) as usize;
    // SAFETY: `epoch_id` sits at offset 0 of `SiftHybEpochInfo`.
    unsafe {
        ht_lookup(
            her.ht,
            her.ht_cap,
            her.items.cast::<u8>(),
            core::mem::size_of::<SiftHybEpochInfo>(),
            n,
            epoch_id,
        )
    }
}

/// # Safety
/// `he` must point to a valid `SiftHybEpochs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hyb_epochs_ensure(he: *mut SiftHybEpochs, epoch_id: i64) -> c_int {
    // SAFETY: caller passes a valid `SiftHybEpochs`.
    let Some(her) = (unsafe { he.as_mut() }) else {
        return -1;
    };
    let mut raw_items = her.items.cast::<u8>();
    let stride = core::mem::size_of::<SiftHybEpochInfo>();
    // SAFETY: `epoch_id` sits at offset 0 of `SiftHybEpochInfo`.
    let idx = unsafe {
        epoch_ensure_raw(
            &mut her.ht,
            &mut her.ht_cap,
            &mut raw_items,
            &mut her.nbuckets,
            &mut her.cap,
            stride,
            ptr::null_mut(),
            epoch_id,
        )
    };
    her.items = raw_items.cast::<SiftHybEpochInfo>();
    idx
}
