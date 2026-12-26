//! Format 1 segment small-set summaries, presence, HLL sketches, key tables,
//! and sorted runs (`seg/sets.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_runs::{SiftCRunC, sift_crun_head, sift_crun_leaf_ok};
use crate::am_table_ffi::f1_setsum::{SiftCSetC, sift_cset_leaf_ok};
use crate::am_table_ffi::f1_setsum_query::{
    sift_cset_may_hold, sift_cset_members, sift_cset_open, sift_cset_span,
};
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::f1::abi::bm::{
    HLL_MAGIC, RUNS_IDENT, RUNS_MAGIC, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_MAGIC, SETS_PRES,
    SIFT_COL_FORMAT_HLL, SIFT_COL_FORMAT_KTAB, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS,
    SIFT_SEC_DICTIDX, SetsHeaderC, SetsLeafC, sift_r3_mcxt_create,
};
use crate::f1::common::align8_u64;
use crate::f1::common::check_host_st;
use crate::f1::core::SIFT_COLZ_INLINE;
use crate::f1::core::SIFT_COLZ_OVERFLOW;
use crate::f1::core::bit_test;
use crate::f1::core::ctest::{SIFT_CT_LUT, SIFT_CT_RANGE, SIFT_CT_SET, SiftCTestC};
use crate::f1::seg::zone_prune::zone_arrays_impl;
use crate::f1::seg::{
    HLL_DENSE, HLL_LIST, SIFT_CRUN_HDR, SIFT_CSET_EXACT_K, SIFT_CSET_LIMIT_MAX, SIFT_CSET_PROBES,
    SiftColSegmentC, head_cached, seg_corrupt, seg_sec_ref, sift_r3_seg_pagg_header,
    sift_r3_seg_read, sift_r3_seg_unit_blob,
};
use crate::flip7_core_root::col_dictcache_api::{sift_cseg_sets_find, sift_cseg_sets_keep};
use crate::hll_ffi::sift_hll_leaf_ok;

const SET_PROBE_KEYS: usize = 64;
const SET_PROBE_WORK: u64 = 4 * 1024 * 1024;
const SET_OPEN_MAX: u64 = 1 << 20;
const SET_MEMO_N: usize = 4;
const SET_UNSEEN: u8 = 0;
const SET_NONE: u8 = 1;
const SET_OPEN: u8 = 2;

#[repr(C)]
struct SetsOpenC {
    dir: *mut u64,
    set: *mut SiftCSetC,
    state: *mut u8,
    memo: *mut u8,
    mlo: [i64; SET_MEMO_N],
    mhi: [i64; SET_MEMO_N],
    mnext: c_int,
    blobs: *mut u8,
}

#[inline]
fn seg_within(room: u64, off: u64, a: u64, b: u64) -> bool {
    off <= room && a <= room - off && b <= room - off - a
}

#[inline]
pub(crate) fn crun_bytes(kind: u8, n: u32) -> u64 {
    if kind == 1 {
        let w: u64 = if n <= 256 {
            1
        } else if n <= 65536 {
            2
        } else {
            4
        };
        (SIFT_CRUN_HDR as u64) + u64::from(n) * w
    } else {
        SIFT_CRUN_HDR as u64
    }
}

unsafe fn blob_records(
    seg: *mut SiftColSegmentC,
    what: &str,
    magic: u32,
    off: u64,
    room: u64,
    flags_ok: u32,
    leaf_ok: unsafe fn(*const SiftColSchema, *const SiftColDef) -> bool,
) -> Result<*mut SetsLeafC, SiftError> {
    // SAFETY: `seg`, `seg.schema`, `seg.hdr`, `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
    let sec = unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX) };
    // SAFETY: `s.priv_ptr` is valid and non-null per caller contract.
    let pagg_end = unsafe { (*s.priv_ptr).pagg_end as u64 };
    let at = sec.off + pagg_end + off;
    // SAFETY: reads `SetsHeaderC`.
    let sh: SetsHeaderC = unsafe { seg_read_struct(seg, at)? };
    if sh.magic != magic
        || sh.version != 1
        || sh.nsb != s.nsb
        || sh.nleaves < 1
        || sh.nleaves > (ncols as u32)
        || (size_of::<SetsHeaderC>() as u64)
            + u64::from(sh.nleaves) * (size_of::<SetsLeafC>() as u64)
            > room
    {
        return Err(seg_corrupt(format!(
            "The {what} start with 0x{:08x}, version {}, {} leaves, {} units.",
            sh.magic, sh.version, sh.nleaves, sh.nsb
        )));
    }
    let mut rec = vec![SetsLeafC::default(); sh.nleaves as usize];
    crate::guard::host_try(|eb| {
        // SAFETY: reads `sh.nleaves` `SetsLeafC` records.
        unsafe {
            sift_r3_seg_read(
                seg,
                at + (size_of::<SetsHeaderC>() as u64),
                (sh.nleaves as usize) * size_of::<SetsLeafC>(),
                rec.as_mut_ptr().cast(),
                eb,
            )
        }
    })?;
    let mut lowest = off
        + (size_of::<SetsHeaderC>() as u64)
        + u64::from(sh.nleaves) * (size_of::<SetsLeafC>() as u64);
    // SAFETY: allocates zeroed `SetsLeafC[ncols]` in `s.mcxt`.
    let out: *mut SetsLeafC =
        unsafe { host_alloc(s.mcxt, ncols.max(1) * size_of::<SetsLeafC>(), 8, true) }.cast();
    let mut prev: i64 = -1;
    for (i, r) in rec.iter().enumerate() {
        let rel = r.dir_off.wrapping_sub(off);
        // SAFETY: checks leaf validity when `r.leaf < ncols`.
        let valid_leaf = (r.leaf as usize) < ncols
            && i64::from(r.leaf) > prev
            && r.flags != 0
            && (r.flags & !flags_ok) == 0
            && unsafe { leaf_ok(s.schema, (*s.schema).cols.add(r.leaf as usize)) };
        if !valid_leaf {
            return Err(seg_corrupt(format!(
                "The {what} record {i} names leaf {}, which cannot have one.",
                r.leaf
            )));
        }
        if r.dir_off < lowest
            || !r.dir_off.is_multiple_of(8)
            || !seg_within(room, rel, u64::from(s.nsb + 1) * 8, r.bytes)
        {
            return Err(seg_corrupt(format!(
                "The {what} of leaf {} ({} bytes at {}) lie outside the section.",
                r.leaf, r.bytes, r.dir_off
            )));
        }
        lowest = align8_u64(r.dir_off + u64::from(s.nsb + 1) * 8 + r.bytes);
        prev = i64::from(r.leaf);
        // SAFETY: `r.leaf < ncols`.
        unsafe { *out.add(r.leaf as usize) = *r };
    }
    if lowest != off + room {
        return Err(seg_corrupt(format!(
            "The {what} end at {lowest}, not at the {} the section has.",
            off + room
        )));
    }
    Ok(out)
}

unsafe fn hll_leaf_ok_wrap(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    // SAFETY: `hll_ffi::SiftColDef` and `col_api::SiftColDef` share identical C-ABI layout.
    unsafe { sift_hll_leaf_ok(s.cast(), d.cast()) }
}

unsafe fn set_leaf_ok_wrap(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    // SAFETY: `sift_cset_leaf_ok` is a Rust FFI helper.
    unsafe { sift_cset_leaf_ok(s, d) }
}

unsafe fn run_leaf_ok_wrap(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    // SAFETY: `sift_crun_leaf_ok` is a Rust FFI helper.
    unsafe { sift_crun_leaf_ok(s, d) }
}

pub(super) unsafe fn seg_read_struct<T: Default>(
    seg: *mut SiftColSegmentC,
    at: u64,
) -> Result<T, SiftError> {
    let mut val = T::default();
    crate::guard::host_try(|eb| {
        // SAFETY: reads `size_of::<T>()` bytes into stack `val`.
        unsafe { sift_r3_seg_read(seg, at, size_of::<T>(), (&mut val as *mut T).cast(), eb) }
    })?;
    Ok(val)
}

pub(super) unsafe fn create_small_mcxt(
    parent: *mut sift_abi::HostMemCtx,
    name: &'static core::ffi::CStr,
) -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    let mut cx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates small child MemoryContext under `parent`.
        unsafe { sift_r3_mcxt_create(parent, name.as_ptr(), true, &mut cx, eb) }
    })?;
    Ok(cx)
}

pub(super) unsafe fn pagg_sub_span(
    seg: *mut SiftColSegmentC,
    min_fmt: u8,
    min_ver: u32,
    slot_off: usize,
) -> Result<Option<(u64, u64, usize)>, SiftError> {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    if s.entry.format < min_fmt {
        return Ok(None);
    }
    let mut hptr = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: reads preagg header.
        unsafe { sift_r3_seg_pagg_header(seg, &mut hptr, eb) }
    })?;
    // SAFETY: `hptr` is valid.
    let h = unsafe { &*hptr };
    let ncols = h.ncols as usize;
    if h.version < min_ver {
        return Ok(None);
    }
    // SAFETY: `h.version >= min_ver` guarantees slots `ncols + slot_off..=ncols + slot_off + 1`.
    let (sub_off, sub_len) = unsafe {
        (
            h.lagg_off(ncols + slot_off),
            h.lagg_off(ncols + slot_off + 1),
        )
    };
    if sub_off == 0 {
        return Ok(None);
    }
    // SAFETY: computes absolute stream offset for subblock.
    let base_off =
        unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX).off + ((*s.priv_ptr).pagg_end as u64) } + sub_off;
    Ok(Some((base_off, sub_len, ncols)))
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn read_sets_unit_blob(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    sl: SetsLeafC,
    dir_slot: *mut *mut u64,
    buf: &mut *mut u8,
    cap: &mut usize,
    len_out: *mut u32,
    label: &str,
) -> Result<*const u8, SiftError> {
    // SAFETY: `seg` is valid.
    let nsb = unsafe { (*seg).nsb };
    let mut blob = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: reads unit blob via `sift_r3_seg_unit_blob`.
        unsafe {
            sift_r3_seg_unit_blob(
                seg, nsb, u, sl.dir_off, sl.bytes, dir_slot, buf, cap, len_out, &mut blob, eb,
            )
        }
    })?;
    // SAFETY: verifies directory end matches `sl.bytes`.
    let dir = unsafe { *dir_slot };
    if !dir.is_null() {
        // SAFETY: `dir` has `nsb + 1` entries.
        let end = unsafe { *dir.add(nsb as usize) };
        if end != sl.bytes {
            return Err(seg_corrupt(format!(
                "The directory of the {label} of leaf {col} ends at {end}, not at {}.",
                sl.bytes
            )));
        }
    }
    Ok(blob)
}

#[allow(clippy::too_many_arguments)]
unsafe fn load_sets_like_leaf(
    seg: *mut SiftColSegmentC,
    col: c_int,
    min_fmt: u8,
    min_ver: u32,
    slot_off: usize,
    what: &str,
    magic: u32,
    flags_ok: u32,
    leaf_ok: unsafe fn(*const SiftColSchema, *const SiftColDef) -> bool,
    with_open: bool,
    get_slots: impl FnOnce(
        &mut super::SegPrivC,
    ) -> (
        &mut *mut SetsLeafC,
        &mut *mut *mut u64,
        Option<&mut *mut *mut c_void>,
    ),
) -> Result<Option<SetsLeafC>, SiftError> {
    // SAFETY: resolves subblock span.
    let Some((base_off, sub_bytes, ncols)) =
        (unsafe { pagg_sub_span(seg, min_fmt, min_ver, slot_off)? })
    else {
        return Ok(None);
    };
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid.
    let pv = unsafe { &mut *s.priv_ptr };
    // SAFETY: recovers section-relative offset.
    let sub_off = base_off - unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX).off + (pv.pagg_end as u64) };
    let (rec_slot, dir_slot, open_slot) = get_slots(pv);
    if rec_slot.is_null() {
        // SAFETY: loads and validates records.
        *rec_slot =
            unsafe { blob_records(seg, what, magic, sub_off, sub_bytes, flags_ok, leaf_ok)? };
        // SAFETY: allocates per-leaf directory array in `s.mcxt`.
        *dir_slot =
            unsafe { host_alloc(s.mcxt, ncols.max(1) * size_of::<*mut u64>(), 8, true) }.cast();
        if with_open && let Some(os) = open_slot {
            // SAFETY: allocates per-leaf open-cache array in `s.mcxt`.
            *os = unsafe { host_alloc(s.mcxt, ncols.max(1) * size_of::<*mut c_void>(), 8, true) }
                .cast();
        }
    }
    // SAFETY: `col < ncols`.
    let r = unsafe { *(*rec_slot).add(col as usize) };
    Ok((r.dir_off != 0).then_some(r))
}

pub(crate) unsafe fn seg_set_leaf_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<Option<SetsLeafC>, SiftError> {
    // SAFETY: loads small-set leaf metadata.
    unsafe {
        load_sets_like_leaf(
            seg,
            col,
            SIFT_COL_FORMAT_SETS,
            3,
            2,
            "small-set summaries",
            SETS_MAGIC,
            SETS_EXACT | SETS_BLOOM | SETS_PRES,
            set_leaf_ok_wrap,
            true,
            |pv| (&mut pv.sets, &mut pv.setdir, Some(&mut pv.setopen)),
        )
    }
}

pub(crate) unsafe fn cseg_set_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    *len_out = 0;
    // SAFETY: loads leaf record.
    let Some(sl) = (unsafe { seg_set_leaf_impl(seg, col)? }) else {
        return Ok(ptr::null());
    };
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let pv = unsafe { &mut *(*seg).priv_ptr };
    // SAFETY: reads small-set unit blob.
    unsafe {
        read_sets_unit_blob(
            seg,
            col,
            u,
            sl,
            pv.setdir.add(col as usize),
            &mut pv.setbuf,
            &mut pv.setcap,
            len_out,
            "small-set summaries",
        )
    }
}

pub(crate) unsafe fn hll_leaf_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<Option<SetsLeafC>, SiftError> {
    // SAFETY: loads sketch leaf metadata.
    unsafe {
        load_sets_like_leaf(
            seg,
            col,
            SIFT_COL_FORMAT_HLL,
            7,
            12,
            "sketches",
            HLL_MAGIC,
            HLL_LIST | HLL_DENSE,
            hll_leaf_ok_wrap,
            false,
            |pv| (&mut pv.hlls, &mut pv.hlldir, None),
        )
    }
}

pub(crate) unsafe fn seg_ktab_span_impl(
    seg: *mut SiftColSegmentC,
    off_out: &mut u64,
    len_out: &mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: looks up key-table span in pagg header.
    let Some((base_off, sec_len, _)) =
        (unsafe { pagg_sub_span(seg, SIFT_COL_FORMAT_KTAB, 8, 14)? })
    else {
        return Ok(false);
    };
    *off_out = base_off;
    *len_out = sec_len;
    Ok(true)
}

pub(crate) unsafe fn seg_run_leaf_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<Option<SetsLeafC>, SiftError> {
    // SAFETY: loads sorted-run leaf metadata.
    unsafe {
        load_sets_like_leaf(
            seg,
            col,
            SIFT_COL_FORMAT_RUNS,
            5,
            6,
            "sorted runs",
            RUNS_MAGIC,
            RUNS_ORD | RUNS_IDENT,
            run_leaf_ok_wrap,
            false,
            |pv| (&mut pv.runs, &mut pv.rundir, None),
        )
    }
}

pub(crate) unsafe fn cseg_run_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    r: *mut SiftCRunC,
    at_out: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: loads sorted-run leaf record.
    let Some(rl) = (unsafe { seg_run_leaf_impl(seg, col)? }) else {
        return Ok(false);
    };
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &*s.priv_ptr };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
    let base = unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX).off } + (pv.pagg_end as u64) + rl.dir_off;
    let c = col as usize;
    // SAFETY: `pv.rundir` covers `ncols`.
    let rslot = unsafe { pv.rundir.add(c) };
    // SAFETY: reads directory on first use.
    if unsafe { (*rslot).is_null() } {
        let label = format!("sorted-run directory of leaf {col}");
        // SAFETY: reads monotone u64 directory into `s.mcxt`.
        unsafe {
            *rslot = super::pagg::read_monotone_u64_dir(seg, s.mcxt, base, s.nsb, rl.bytes, &label)?
        };
    }
    // SAFETY: `u + 1 <= s.nsb`.
    let (b0, b1) = unsafe {
        let dir = *rslot;
        (*dir.add(u as usize), *dir.add(u as usize + 1))
    };
    if b1 == b0 {
        return Ok(false);
    }
    let at = base + u64::from(s.nsb + 1) * 8 + b0;
    // SAFETY: `at_out` is valid.
    unsafe { *at_out = at };
    let blen = b1 - b0;
    if blen > u64::from(u32::MAX) {
        return Err(seg_corrupt(format!(
            "The sorted run of leaf {col} in unit {u} is {blen} bytes."
        )));
    }
    let mut hdr = [0u8; SIFT_CRUN_HDR];
    let to_read = (SIFT_CRUN_HDR as u64).min(blen) as usize;
    crate::guard::host_try(|eb| {
        // SAFETY: reads run header.
        unsafe { sift_r3_seg_read(seg, at, to_read, hdr.as_mut_ptr().cast(), eb) }
    })?;
    // SAFETY: `s.sbdir[u]` is valid and `sift_crun_head` is a Rust FFI helper.
    let nrows = unsafe { (*s.sbdir.add(u as usize)).nrows };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_crun_head`.
    if !unsafe { sift_crun_head(hdr.as_ptr(), blen as u32, nrows, r) } {
        return Err(seg_corrupt(format!(
            "The sorted run of leaf {col} in unit {u} is malformed."
        )));
    }
    Ok(true)
}

pub(crate) unsafe fn cseg_run_kinds_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<u32, SiftError> {
    // SAFETY: `seg` is valid.
    Ok(unsafe { seg_run_leaf_impl(seg, col)? }.map_or(0, |r| r.flags))
}

unsafe fn set_may_pass(s: &SiftCSetC, t: &SiftCTestC, codes: &[i64], ncodes: i32) -> bool {
    match t.kind {
        SIFT_CT_RANGE => {
            // SAFETY: `sift_cset_may_hold` is a Rust FFI helper.
            unsafe { sift_cset_may_hold(s, t.lo, t.hi) }
        }
        SIFT_CT_SET => {
            let mut lo = 0i64;
            let mut hi = 0i64;
            // SAFETY: `sift_cset_span` is a Rust FFI helper.
            let span = unsafe { sift_cset_span(s, &mut lo, &mut hi) };
            // SAFETY: `t.set` has `t.nset` entries.
            let slice = unsafe { core::slice::from_raw_parts(t.set, t.nset as usize) };
            let start = if span {
                slice.partition_point(|&v| v < lo)
            } else {
                0
            };
            for &val in &slice[start..] {
                if span && val > hi {
                    break;
                }
                // SAFETY: `sift_cset_may_hold` is a Rust FFI helper.
                if unsafe { sift_cset_may_hold(s, val, val) } {
                    return true;
                }
            }
            false
        }
        _ => {
            if ncodes >= 0 {
                for &code in codes.iter().take(ncodes as usize) {
                    // SAFETY: `sift_cset_may_hold` is a Rust FFI helper.
                    if unsafe { sift_cset_may_hold(s, code, code) } {
                        return true;
                    }
                }
                return false;
            }
            if s.kind == SIFT_CSET_EXACT_K {
                let mut member = [0i64; SIFT_CSET_LIMIT_MAX];
                // SAFETY: `s.n <= SIFT_CSET_LIMIT_MAX` for exact summary.
                unsafe { sift_cset_members(s, member.as_mut_ptr()) };
                for &m in member.iter().take(s.n as usize) {
                    if m >= 0
                        && (m as u64) < u64::from(t.lutbits)
                        // SAFETY: `m < t.lutbits`.
                        && unsafe { bit_test(t.lut, m as u32) }
                    {
                        return true;
                    }
                }
                return false;
            }
            true
        }
    }
}

unsafe fn set_open(
    seg: *mut SiftColSegmentC,
    col: c_int,
    sl: &SetsLeafC,
) -> Result<*mut SetsOpenC, SiftError> {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &*s.priv_ptr };
    let c = col as usize;
    // SAFETY: `pv.setopen` covers `ncols`.
    let mut o: *mut SetsOpenC = unsafe { (*pv.setopen.add(c)).cast() };
    if !o.is_null() || sl.bytes > SET_OPEN_MAX {
        return Ok(o);
    }
    if head_cached() {
        // SAFETY: `sift_cseg_sets_find` is a Rust FFI helper.
        o = unsafe { sift_cseg_sets_find(seg.cast(), col) }.cast();
    }
    if o.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates child MemoryContext for cached summaries.
        let cx = unsafe { create_small_mcxt(s.mcxt, c"sift cache small-set summaries")? };
        // SAFETY: allocates `SetsOpenC` in `cx`.
        o = unsafe { host_alloc(cx, size_of::<SetsOpenC>(), 8, true) }.cast();
        let mut dummy_len = 0u32;
        // SAFETY: forces `pv.setdir[col]` to load.
        let _ = unsafe { cseg_set_impl(seg, col, 0, &mut dummy_len)? };
        let nsb = s.nsb as usize;
        // SAFETY: allocates internal arrays in `cx` and copies directory.
        unsafe {
            let or = &mut *o;
            or.dir = host_alloc(cx, (nsb + 1) * size_of::<u64>(), 8, false).cast();
            ptr::copy_nonoverlapping(*pv.setdir.add(c), or.dir, nsb + 1);
            or.set = host_alloc(cx, nsb.max(1) * size_of::<SiftCSetC>(), 8, false).cast();
            or.state = host_alloc(cx, nsb.max(1), 1, true).cast();
            or.memo = host_alloc(cx, (SET_MEMO_N * nsb).max(1), 1, true).cast();
            for i in 0..SET_MEMO_N {
                or.mlo[i] = 1;
                or.mhi[i] = 0;
            }
            or.blobs = host_alloc(cx, (sl.bytes as usize).max(1), 1, false).cast();
            if sl.bytes > 0 {
                let off = seg_sec_ref(s, SIFT_SEC_DICTIDX).off
                    + (pv.pagg_end as u64)
                    + sl.dir_off
                    + u64::from(s.nsb + 1) * 8;
                let st = sift_r3_seg_read(seg, off, sl.bytes as usize, or.blobs.cast(), &mut eb);
                check_host_st(st, &eb)?;
            }
            if head_cached() {
                sift_cseg_sets_keep(seg.cast(), col, cx, o.cast());
            }
        }
    }
    // SAFETY: stores open handle on segment.
    unsafe { *pv.setopen.add(c) = o.cast() };
    Ok(o)
}

unsafe fn set_unit(
    seg: *mut SiftColSegmentC,
    col: c_int,
    o: *mut SetsOpenC,
    u: u32,
    tmp: &mut SiftCSetC,
) -> Result<*const SiftCSetC, SiftError> {
    if o.is_null() {
        let mut blen = 0u32;
        // SAFETY: reads single unit blob.
        let blob = unsafe { cseg_set_impl(seg, col, u, &mut blen)? };
        if blob.is_null() {
            return Ok(ptr::null());
        }
        // SAFETY: `sift_cset_open` is a Rust FFI helper.
        if !unsafe { sift_cset_open(blob, blen, tmp) } {
            return Err(seg_corrupt(format!(
                "The small-set summary of leaf {col} in unit {u} is malformed."
            )));
        }
        return Ok(tmp);
    }
    // SAFETY: `o` is valid and `u < nsb`.
    let or = unsafe { &mut *o };
    let idx = u as usize;
    // SAFETY: `idx < nsb`.
    if unsafe { *or.state.add(idx) } == SET_UNSEEN {
        // SAFETY: `idx + 1 <= nsb`.
        let (d0, d1) = unsafe { (*or.dir.add(idx), *or.dir.add(idx + 1)) };
        let len = (d1 - d0) as u32;
        // SAFETY: opens summary from contiguous `or.blobs`.
        if len != 0 && !unsafe { sift_cset_open(or.blobs.add(d0 as usize), len, or.set.add(idx)) } {
            return Err(seg_corrupt(format!(
                "The small-set summary of leaf {col} in unit {u} is malformed."
            )));
        }
        // SAFETY: records state.
        unsafe { *or.state.add(idx) = if len == 0 { SET_NONE } else { SET_OPEN } };
    }
    // SAFETY: returns pointer if open.
    if unsafe { *or.state.add(idx) } == SET_OPEN {
        // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
        Ok(unsafe { or.set.add(idx) })
    } else {
        Ok(ptr::null())
    }
}

pub(crate) unsafe fn cseg_prune_sets_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
) -> Result<(), SiftError> {
    if t.kind != SIFT_CT_RANGE && t.kind != SIFT_CT_SET && t.kind != SIFT_CT_LUT {
        return Ok(());
    }
    let mut codes = [0i64; SET_PROBE_KEYS];
    let mut ncodes = -1i32;
    if t.kind == SIFT_CT_LUT && t.lo <= t.hi {
        let mut m = 0usize;
        let mut c = t.lo.max(0);
        let limit = t.hi.min(i64::from(t.lutbits) - 1);
        while c <= limit && m <= SET_PROBE_KEYS {
            // SAFETY: `c < t.lutbits`.
            if unsafe { bit_test(t.lut, c as u32) } {
                if m < SET_PROBE_KEYS {
                    codes[m] = c;
                }
                m += 1;
            }
            c += 1;
        }
        ncodes = if m <= SET_PROBE_KEYS { m as i32 } else { -1 };
    }
    // SAFETY: checks whether leaf has summaries.
    let Some(sl) = (unsafe { seg_set_leaf_impl(seg, col)? }) else {
        return Ok(());
    };
    if (sl.flags & (SETS_EXACT | SETS_PRES)) == 0
        && ((t.kind == SIFT_CT_RANGE
            && (t.hi as u64).wrapping_sub(t.lo as u64) >= SIFT_CSET_PROBES)
            || (t.kind == SIFT_CT_LUT && ncodes < 0))
    {
        return Ok(());
    }
    let mut todo = 0u64;
    for u in ulo..uhi {
        // SAFETY: `keep` covers `uhi`.
        todo += (unsafe { *keep.add((u as usize) / 64) } >> (u % 64)) & 1;
    }
    if t.kind == SIFT_CT_SET && (t.nset as u64) * todo > SET_PROBE_WORK {
        return Ok(());
    }
    // SAFETY: loads zone arrays and optional cached summaries.
    let z = unsafe { &*zone_arrays_impl(seg, col)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_open`.
    let o = unsafe { set_open(seg, col, &sl)? };
    // SAFETY: `seg` is valid and non-null per caller contract.
    let nsb = unsafe { (*seg).nsb as usize };
    let mut memo: *mut u8 = ptr::null_mut();
    if !o.is_null() && t.kind == SIFT_CT_RANGE {
        // SAFETY: `o` is valid.
        let or = unsafe { &mut *o };
        for i in 0..SET_MEMO_N {
            if or.mlo[i] == t.lo && or.mhi[i] == t.hi {
                // SAFETY: `or.memo` has `SET_MEMO_N * nsb` bytes.
                memo = unsafe { or.memo.add(i * nsb) };
                break;
            }
        }
        if memo.is_null() {
            let slot = or.mnext as usize;
            // SAFETY: clears memo slot.
            unsafe {
                memo = or.memo.add(slot * nsb);
                ptr::write_bytes(memo, 0, nsb);
            }
            or.mlo[slot] = t.lo;
            or.mhi[slot] = t.hi;
            or.mnext = ((slot + 1) % SET_MEMO_N) as c_int;
        }
    }
    // SAFETY: zero-init temporary `SiftCSetC`.
    let mut tmp: SiftCSetC = unsafe { core::mem::zeroed() };
    for u in ulo..uhi {
        let wi = (u as usize) / 64;
        let bit = 1u64 << (u % 64);
        // SAFETY: `u < nsb` and `wi` in `keep`.
        let skip = unsafe {
            (*keep.add(wi) & bit) == 0
                || (*z.flags.add(u as usize) & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE)) != 0
                || *z.nnull.add(u as usize) >= *z.nvals.add(u as usize)
                || (t.kind == SIFT_CT_RANGE
                    && ((*z.min.add(u as usize) >= t.lo && *z.min.add(u as usize) <= t.hi)
                        || (*z.max.add(u as usize) >= t.lo && *z.max.add(u as usize) <= t.hi)))
        };
        if skip {
            continue;
        }
        // SAFETY: `memo.add` is valid and within bounds per caller contract.
        let pass = if !memo.is_null() && unsafe { *memo.add(u as usize) } != 0 {
            // SAFETY: `u < nsb`.
            unsafe { *memo.add(u as usize) == 1 }
        } else {
            // SAFETY: opens summary for unit `u`.
            let sp = unsafe { set_unit(seg, col, o, u, &mut tmp)? };
            if sp.is_null() {
                continue;
            }
            // SAFETY: evaluates predicate against summary.
            let p = unsafe { set_may_pass(&*sp, t, &codes, ncodes) };
            if !memo.is_null() {
                // SAFETY: `u < nsb`.
                unsafe { *memo.add(u as usize) = if p { 1 } else { 2 } };
            }
            p
        };
        if !pass {
            // SAFETY: clears bit in `keep` and marks `setcut` if non-null.
            unsafe {
                *keep.add(wi) &= !bit;
                if !setcut.is_null() {
                    *setcut.add(wi) |= bit;
                }
            }
        }
    }
    Ok(())
}
