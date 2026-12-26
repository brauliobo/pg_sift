//! Live C-ABI cutover for `src/table/f2/col_delta/compact.c`.

use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_col_delta_batch_free;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::collections::{HashMap, HashSet, VecDeque};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;
use crate::table::common::err_from_buf;

const SIFT_H_COMMITTED_OLD: c_int = 1;
use crate::table::common::SIFT_H_ABORTED;

const SIFT_CDC_DROP: c_int = 0;
use crate::table::common::SIFT_CDC_FOLD;
const SIFT_CDC_CARRY_REMAP: c_int = 2;
const SIFT_CDC_CARRY_KEEP: c_int = 3;

const FATE_GONE: u8 = 0;
const FATE_STAYS: u8 = 1;
const FATE_MOVES: u8 = 2;
const FATE_MASK: u8 = 3;
const FATE_SETTLED: u8 = 4;
const FATE_FREEZE: u8 = 8;

const SIFT_CDENT_FLAG_SUBXID: u8 = 1 << 0;
use crate::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;
use crate::table::common::SIFT_COL_DELTA_MAX_REC_BYTES;
use crate::table::common::SIFT_COL_DELTA_PAGE_ROOM;
use crate::table::common::SIFT_COL_DELTA_RUN_OUT_BYTES;
const FROZEN_TRANSACTION_ID: u32 = 2;
const FIRST_NORMAL_TRANSACTION_ID: u32 = 3;
const FIRST_COMMAND_ID: u32 = 0;

/// C-ABI mirror of `SiftColDeltaEntryHdr` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaEntryHdr {
    pub part_gen: u64,
    pub granule_id: u32,
    pub tid_blk: u32,
    pub tid_off: u16,
    pub row_ordinal: u16,
    pub rec_bytes: u16,
    pub ncols: u8,
    pub flags: u8,
    pub xmin: u32,
    pub cid: u32,
}

const _: () = assert!(core::mem::size_of::<CSiftColDeltaEntryHdr>() == 32);

impl CSiftColDeltaEntryHdr {
    #[inline]
    pub(crate) const fn tid(&self) -> u64 {
        ((self.tid_blk as u64) << 16) | (self.tid_off as u64)
    }
}

/// C-ABI mirror of `SiftColDeltaHorizon`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaHorizon {
    pub ctx: *mut c_void,
    pub status: unsafe extern "C" fn(*mut c_void, u32, *mut u64) -> c_int,
}

/// C-ABI mirror of `SiftColDeltaCompactPlan`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaCompactPlan {
    pub fate: *mut c_void,
    pub want: *mut c_void,
    pub nwant: c_int,
    pub ncarry: c_int,
    pub nfolded: c_int,
    pub ndropped: c_int,
    pub nrecords: c_int,
    pub stripped: u64,
}

/// C-ABI mirror of `SiftColDeltaPageSource`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPageSource {
    pub ctx: *mut c_void,
    pub npages: c_int,
    pub page: unsafe extern "C" fn(*mut c_void, c_int, *mut u32) -> *const c_char,
    pub skip: u32,
}

/// C-ABI mirror of `SiftColDeltaRemap`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaRemap {
    pub ctx: *mut c_void,
    pub locate: unsafe extern "C" fn(*mut c_void, u64, *mut u64, *mut u32, *mut u16) -> bool,
}

/// C-ABI mirror of `SiftColDeltaBatch`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaBatch {
    pub bytes: *mut u8,
    pub nbytes: u32,
    pub cap: u32,
    pub nentries: u16,
    pub page_flags: u16,
    pub dir_flags: u16,
    pub part_gen: u64,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub part_gen_bloom: u64,
    pub attnum_bloom: u64,
    pub tid_bloom: u64,
}

impl Default for CSiftColDeltaBatch {
    fn default() -> Self {
        // SAFETY: all-zero `SiftColDeltaBatch` is the standard C `{0}` initial state.
        unsafe { core::mem::zeroed() }
    }
}

/// C-ABI mirror of `SiftColDeltaChain`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaChain {
    pub npages: c_int,
    pub arena: *mut c_char,
    pub blks: *mut u32,
    pub ndir: c_int,
    pub dir_blks: *mut u32,
    pub nchain: c_int,
}

/// Rust-owned state for `SiftColDeltaPass`.
#[derive(Debug)]
pub struct SiftColDeltaPassRs {
    gens: Vec<u64>,
    live: Vec<u64>,
    hz: CSiftColDeltaHorizon,
    fold_limit: u32,
    blocked: HashMap<(u64, u64), u64>,
}

/// Rust-owned state for `SiftColDeltaCarry`.
pub struct SiftColDeltaCarryRs {
    mm: HashMap<u64, (u64, u32, u16)>,
    page: CSiftColDeltaBatch,
    run_opaque: *mut c_void,
    next: u64,
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    emit_ctx: *mut c_void,
}

impl core::fmt::Debug for SiftColDeltaCarryRs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftColDeltaCarryRs")
            .field("mm_len", &self.mm.len())
            .finish()
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct SeenPatchKey {
    tid: u64,
    part_gen: u64,
    granule_id: u32,
    row_ordinal: u16,
    attnum: i16,
}

struct SeenPatchesRs {
    set: HashSet<SeenPatchKey>,
    fifo: VecDeque<SeenPatchKey>,
    cap: usize,
}

impl SeenPatchesRs {
    fn new(cap: usize) -> Self {
        Self {
            set: HashSet::with_capacity(cap.min(256)),
            fifo: VecDeque::with_capacity(cap.min(256)),
            cap,
        }
    }

    fn insert_was_seen(&mut self, key: SeenPatchKey) -> bool {
        if self.set.contains(&key) {
            return true;
        }
        if self.set.len() >= self.cap
            && let Some(old) = self.fifo.pop_front()
        {
            self.set.remove(&old);
        }
        self.set.insert(key);
        self.fifo.push_back(key);
        false
    }
}

use crate::table::pg_leaf::cd_disk::{
    cdc_batch_add_try as sift_r3_cdc_batch_add_try, cdc_chain_page as sift_r3_cdc_chain_page,
    cdc_decode_col_attnums as sift_r3_cdc_decode_col_attnums,
    cdc_decode_move_tid as sift_r3_cdc_decode_move_tid, cdc_emit_try as sift_r3_cdc_emit_try,
    cdc_fate_free as sift_r3_cdc_fate_free,
    cdc_page_recs_begin_try as sift_r3_cdc_page_recs_begin_try,
    cdc_page_room as sift_r3_cdc_page_room, cdc_run_feed as sift_r3_cdc_run_feed,
    cdc_run_free as sift_r3_cdc_run_free, cdc_run_new as sift_r3_cdc_run_new,
    cdc_seen_cap as sift_r3_cdc_seen_cap, cdc_want_add as sift_r3_cdc_want_add,
};

#[inline]
fn in_sorted(v: &[u64], x: u64) -> bool {
    v.binary_search(&x).is_ok()
}

#[inline]
fn class_of(eligible: bool, st: c_int, rewritten: bool) -> c_int {
    if st == SIFT_H_ABORTED {
        return SIFT_CDC_DROP;
    }
    if !rewritten {
        return SIFT_CDC_CARRY_KEEP;
    }
    if st == SIFT_H_COMMITTED_OLD && eligible {
        SIFT_CDC_FOLD
    } else {
        SIFT_CDC_CARRY_REMAP
    }
}

/// Allocates a new `SiftColDeltaPass` handle.
///
/// # Safety
/// `gens`, `live`, and `hz` must be valid pointers for their lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_pass_begin(
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    fold_limit: u32,
) -> *mut SiftColDeltaPassRs {
    let g = if !gens.is_null() && ngens > 0 {
        // SAFETY: `gens` has `ngens` elements.
        unsafe { core::slice::from_raw_parts(gens, ngens as usize) }.to_vec()
    } else {
        Vec::new()
    };
    let l = if !live.is_null() && nlive > 0 {
        // SAFETY: `live` has `nlive` elements.
        unsafe { core::slice::from_raw_parts(live, nlive as usize) }.to_vec()
    } else {
        Vec::new()
    };
    // SAFETY: `hz` is non-null.
    let hz_copy = unsafe { *hz };
    Box::into_raw(Box::new(SiftColDeltaPassRs {
        gens: g,
        live: l,
        hz: hz_copy,
        fold_limit,
        blocked: HashMap::new(),
    }))
}

/// Frees a `SiftColDeltaPass` handle.
///
/// # Safety
/// `p` must have been returned by `sift_col_delta_pass_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_pass_end(p: *mut SiftColDeltaPassRs) {
    if !p.is_null() {
        // SAFETY: reclaims Box allocated in `sift_col_delta_pass_begin`.
        drop(unsafe { Box::from_raw(p) });
    }
}

/// Classifies one delta record `rec` at sequence `seq`.
///
/// # Safety
/// `p`, `rec`, `settled`, and `fxid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_pass_class(
    p: *mut SiftColDeltaPassRs,
    rec: *const u8,
    seq: u32,
    settled: *mut bool,
    fxid: *mut u64,
) -> c_int {
    // SAFETY: `p`, `rec`, `settled`, `fxid` are valid.
    let pass = unsafe { &mut *p };
    // SAFETY: `rec` starts with 32-byte `SiftColDeltaEntryHdr`.
    let h = unsafe { ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>()) };
    // SAFETY: caller provides writable `settled`.
    unsafe { *settled = false };
    if !in_sorted(&pass.live, h.part_gen) {
        return SIFT_CDC_DROP;
    }
    // SAFETY: calls host horizon status callback.
    let st = unsafe { (pass.hz.status)(pass.hz.ctx, h.xmin, fxid) };
    // SAFETY: caller provides writable `settled`.
    unsafe { *settled = st == SIFT_H_COMMITTED_OLD };
    let mut cls = class_of(seq < pass.fold_limit, st, in_sorted(&pass.gens, h.part_gen));
    let key = (
        h.part_gen,
        (u64::from(h.granule_id) << 16) | u64::from(h.row_ordinal & !63),
    );
    let bit = 1u64 << (h.row_ordinal % 64);
    if cls == SIFT_CDC_CARRY_REMAP {
        *pass.blocked.entry(key).or_insert(0) |= bit;
    } else if cls == SIFT_CDC_FOLD
        && pass
            .blocked
            .get(&key)
            .is_some_and(|&bits| (bits & bit) != 0)
    {
        cls = SIFT_CDC_CARRY_REMAP;
    }
    cls
}

#[inline]
fn fate_of(fates: &[u8], seq: usize) -> u8 {
    let idx = seq / 2;
    if idx >= fates.len() {
        return FATE_GONE;
    }
    if seq & 1 == 0 {
        fates[idx] & 0x0F
    } else {
        (fates[idx] >> 4) & 0x0F
    }
}

#[inline]
fn fate_set(fates: &mut Vec<u8>, seq: usize, fate: u8) {
    let idx = seq / 2;
    if idx >= fates.len() {
        fates.resize(idx + 1, 0);
    }
    if seq & 1 == 0 {
        fates[idx] = (fates[idx] & 0xF0) | (fate & 0x0F);
    } else {
        fates[idx] = (fates[idx] & 0x0F) | ((fate & 0x0F) << 4);
    }
}

fn stream_records_impl(
    src: &CSiftColDeltaPageSource,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    fold_limit: u32,
    freeze: bool,
    plan: &mut CSiftColDeltaCompactPlan,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: creates Rust-owned `SiftColDeltaPassRs`.
    let pass = unsafe { sift_col_delta_pass_begin(gens, ngens, live, nlive, hz, fold_limit) };
    struct PassGuard(*mut SiftColDeltaPassRs);
    impl Drop for PassGuard {
        fn drop(&mut self) {
            // SAFETY: frees `pass`.
            unsafe { sift_col_delta_pass_end(self.0) };
        }
    }
    let _pg = PassGuard(pass);

    *plan = CSiftColDeltaCompactPlan {
        fate: ptr::null_mut(),
        want: ptr::null_mut(),
        nwant: 0,
        ncarry: 0,
        nfolded: 0,
        ndropped: 0,
        nrecords: 0,
        stripped: 0,
    };
    let mut fates: Vec<u8> = Vec::new();
    let mut seq = 0u32;

    for i in 0..src.npages {
        crate::guard::host_try(|eb| {
            // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        let mut recs: *mut u8 = ptr::null_mut();
        let mut offs: *mut u32 = ptr::null_mut();
        let mut n: u32 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback reads one page's records inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdc_page_recs_begin_try(src, i, &mut recs, &mut offs, &mut n, eb) }
        })?;
        for k in 0..n {
            // SAFETY: `k < n` and `offs[k]` points to valid record in `recs`.
            let rec = unsafe { recs.add(*offs.add(k as usize) as usize) };
            // SAFETY: record starts with `CSiftColDeltaEntryHdr`.
            let h = unsafe { ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>()) };
            let mut fxid = 0u64;
            let mut settled = false;
            // SAFETY: classifies record using `pass`.
            let cls = unsafe { sift_col_delta_pass_class(pass, rec, seq, &mut settled, &mut fxid) };
            if cls == SIFT_CDC_DROP {
                plan.ndropped += 1;
            } else if cls == SIFT_CDC_FOLD {
                plan.nfolded += 1;
                if fxid > plan.stripped {
                    plan.stripped = fxid;
                }
            } else {
                let mut f = if cls == SIFT_CDC_CARRY_REMAP {
                    FATE_MOVES
                } else {
                    FATE_STAYS
                };
                if settled {
                    f |= FATE_SETTLED;
                    if freeze && h.xmin >= FIRST_NORMAL_TRANSACTION_ID {
                        f |= FATE_FREEZE;
                        if fxid > plan.stripped {
                            plan.stripped = fxid;
                        }
                    }
                }
                fate_set(&mut fates, seq as usize, f);
                plan.ncarry += 1;
            }
            seq += 1;
        }
        // SAFETY: frees temporary buffers allocated by host callback.
        unsafe {
            crate::c_host::sift_host_free(recs.cast());
            crate::c_host::sift_host_free(offs.cast());
        }
    }
    plan.nrecords = seq as c_int;

    // Walk backward to drop overwritten settled patches and collect `want` TIDs
    // SAFETY: reads maintenance budget cap.
    let seen_cap = sift_r3_cdc_seen_cap() as usize;
    let mut seen = SeenPatchesRs::new(seen_cap);
    let mut end_seq = seq;
    let mut attnums = [0i16; 64];

    for i in (0..src.npages).rev() {
        crate::guard::host_try(|eb| {
            // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        let mut recs: *mut u8 = ptr::null_mut();
        let mut offs: *mut u32 = ptr::null_mut();
        let mut n: u32 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback reads one page's records inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdc_page_recs_begin_try(src, i, &mut recs, &mut offs, &mut n, eb) }
        })?;
        end_seq -= n;
        for k in (0..n).rev() {
            let cur_seq = (end_seq + k) as usize;
            let f = fate_of(&fates, cur_seq);
            if (f & FATE_MASK) == FATE_GONE {
                continue;
            }
            // SAFETY: `k < n` and `offs[k]` points to valid record in `recs`.
            let rec = unsafe { recs.add(*offs.add(k as usize) as usize) };
            // SAFETY: record starts with `CSiftColDeltaEntryHdr`.
            let h = unsafe { ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>()) };
            if (f & FATE_SETTLED) != 0 && h.ncols > 0 && (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) == 0
            {
                let nc = usize::from(h.ncols).min(attnums.len());
                // SAFETY: decodes `ncols` attribute numbers from checked record.
                unsafe {
                    sift_r3_cdc_decode_col_attnums(rec, h.rec_bytes, h.ncols, attnums.as_mut_ptr())
                };
                let mut overwritten = true;
                for &attnum in &attnums[..nc] {
                    overwritten &= seen.insert_was_seen(SeenPatchKey {
                        tid: h.tid(),
                        part_gen: h.part_gen,
                        granule_id: h.granule_id,
                        row_ordinal: h.row_ordinal,
                        attnum,
                    });
                }
                if overwritten {
                    fate_set(&mut fates, cur_seq, FATE_GONE);
                    plan.ndropped += 1;
                    plan.ncarry -= 1;
                    continue;
                }
            }
            if (f & FATE_MASK) == FATE_MOVES {
                // SAFETY: records `h.tid()` into `plan->want` (`FoldStore`).
                unsafe { sift_r3_cdc_want_add(plan, h.tid()) };
            }
        }
        // SAFETY: frees temporary buffers.
        unsafe {
            crate::c_host::sift_host_free(recs.cast());
            crate::c_host::sift_host_free(offs.cast());
        }
    }

    plan.fate = Box::into_raw(Box::new(fates)).cast::<c_void>();
    Ok(())
}

/// Entrypoint for `sift_col_delta_compact_stream`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_delta_compact_stream(
    src: *const CSiftColDeltaPageSource,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    fold_limit: u32,
    freeze: bool,
    plan: *mut CSiftColDeltaCompactPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `src` and `plan` are valid non-null pointers.
        stream_records_impl(
            unsafe { &*src },
            gens,
            ngens,
            live,
            nlive,
            hz,
            fold_limit,
            freeze,
            unsafe { &mut *plan },
        )
    })
}

unsafe extern "C" fn chain_page_cb(ctx: *mut c_void, i: c_int, count: *mut u32) -> *const c_char {
    // SAFETY: caller provides writable `count`.
    unsafe { *count = u32::MAX };
    // SAFETY: `ctx` is `*const CSiftColDeltaChain`.
    unsafe { sift_r3_cdc_chain_page(ctx.cast(), i) }
}

/// Entrypoint for `sift_col_delta_compact_plan`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_delta_compact_plan(
    chain: *const CSiftColDeltaChain,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    fold_limit: u32,
    plan: *mut CSiftColDeltaCompactPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `chain` is valid non-null pointer.
        let npages = unsafe { (*chain).npages };
        let src = CSiftColDeltaPageSource {
            ctx: chain.cast_mut().cast(),
            npages,
            page: chain_page_cb,
            skip: 0,
        };
        // SAFETY: `plan` is valid non-null pointer.
        stream_records_impl(
            &src,
            gens,
            ngens,
            live,
            nlive,
            hz,
            fold_limit,
            false,
            unsafe { &mut *plan },
        )
    })
}

/// Frees a `SiftColDeltaCompactPlan`.
///
/// # Safety
/// `plan` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_compact_plan_free(plan: *mut CSiftColDeltaCompactPlan) {
    if plan.is_null() {
        return;
    }
    // SAFETY: `plan` is valid.
    let p = unsafe { &mut *plan };
    if !p.fate.is_null() {
        // SAFETY: reclaims `Box<Vec<u8>>` created in `stream_records_impl`.
        drop(unsafe { Box::from_raw(p.fate.cast::<Vec<u8>>()) });
        p.fate = ptr::null_mut();
    }
    // SAFETY: frees `plan->want` (`FoldStore`).
    unsafe { sift_r3_cdc_fate_free(plan) };
    // SAFETY: zeroes struct.
    unsafe { ptr::write_bytes(plan, 0, 1) };
}

/// Allocates a new `SiftColDeltaCarry`.
///
/// # Safety
/// `emit` must be a valid C callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_carry_begin(
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    emit_ctx: *mut c_void,
) -> *mut SiftColDeltaCarryRs {
    // SAFETY: allocates run encoder struct in C.
    let run_opaque = unsafe { sift_r3_cdc_run_new() };
    Box::into_raw(Box::new(SiftColDeltaCarryRs {
        mm: HashMap::new(),
        page: CSiftColDeltaBatch::default(),
        run_opaque,
        next: 0,
        emit,
        emit_ctx,
    }))
}

/// Frees a `SiftColDeltaCarry`.
///
/// # Safety
/// `c` must have been returned by `sift_col_delta_carry_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_carry_free(c: *mut SiftColDeltaCarryRs) {
    if c.is_null() {
        return;
    }
    // SAFETY: reclaims Box allocated in `sift_col_delta_carry_begin`.
    let mut b = unsafe { Box::from_raw(c) };
    // SAFETY: frees batch bytes and run encoder.
    unsafe {
        sift_col_delta_batch_free((&raw mut b.page).cast());
        sift_r3_cdc_run_free(b.run_opaque);
    }
}

fn carry_put(
    c: &mut SiftColDeltaCarryRs,
    next: u64,
    recs: &[u8],
) -> Result<(), sift_host::SiftError> {
    // SAFETY: returns exact `SIFT_COL_DELTA_PAGE_ROOM`.
    let room = sift_r3_cdc_page_room();
    let _ = SIFT_COL_DELTA_PAGE_ROOM;
    let mut off = 0usize;
    while off < recs.len() {
        // SAFETY: `recs[off..]` begins with `CSiftColDeltaEntryHdr`.
        let h =
            unsafe { ptr::read_unaligned(recs.as_ptr().add(off).cast::<CSiftColDeltaEntryHdr>()) };
        if c.page.nentries > 0 && c.page.nbytes + u32::from(h.rec_bytes) > room {
            crate::guard::host_try(|eb| {
                // SAFETY: emits full batch inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_cdc_emit_try(c.emit, c.emit_ctx, &mut c.page, eb) }
            })?;
            c.page = CSiftColDeltaBatch::default();
        }
        crate::guard::host_try(|eb| {
            // SAFETY: appends record into batch inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdc_batch_add_try(&mut c.page, next, recs.as_ptr().add(off), eb) }
        })?;
        off += usize::from(h.rec_bytes);
    }
    Ok(())
}

/// Entrypoint for `sift_col_delta_carry_feed`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_carry_feed(
    c_ptr: *mut SiftColDeltaCarryRs,
    plan_ptr: *const CSiftColDeltaCompactPlan,
    src_ptr: *const CSiftColDeltaPageSource,
    next: u64,
    remap: *const CSiftColDeltaRemap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c_ptr`, `plan_ptr`, and `src_ptr` are valid non-null pointers.
        let (c, plan, src) = unsafe { (&mut *c_ptr, &*plan_ptr, &*src_ptr) };
        let fates: &[u8] = if plan.fate.is_null() {
            &[]
        } else {
            // SAFETY: `plan.fate` is `Box<Vec<u8>>`.
            unsafe { &*plan.fate.cast::<Vec<u8>>() }.as_slice()
        };
        c.next = next;
        let mut seq = 0usize;
        let mut buf = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
        let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];

        for i in 0..src.npages {
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            let mut recs: *mut u8 = ptr::null_mut();
            let mut offs: *mut u32 = ptr::null_mut();
            let mut n: u32 = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: host callback reads one page's records inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_cdc_page_recs_begin_try(src, i, &mut recs, &mut offs, &mut n, eb) }
            })?;
            for k in 0..n {
                let f = fate_of(fates, seq);
                seq += 1;
                if (f & FATE_MASK) == FATE_GONE {
                    continue;
                }
                // SAFETY: `k < n` and `offs[k]` points to valid record.
                let rec = unsafe { recs.add(*offs.add(k as usize) as usize) };
                // SAFETY: record starts with `CSiftColDeltaEntryHdr`.
                let mut h = unsafe { ptr::read_unaligned(rec.cast::<CSiftColDeltaEntryHdr>()) };
                let rlen = usize::from(h.rec_bytes);
                // SAFETY: `rlen <= SIFT_COL_DELTA_MAX_REC_BYTES`.
                unsafe { ptr::copy_nonoverlapping(rec, buf.as_mut_ptr(), rlen) };
                if (f & FATE_FREEZE) != 0 {
                    h.xmin = FROZEN_TRANSACTION_ID;
                    h.cid = FIRST_COMMAND_ID;
                    h.flags &= !SIFT_CDENT_FLAG_SUBXID;
                    // SAFETY: writes updated header into `buf`.
                    unsafe {
                        ptr::write_unaligned(buf.as_mut_ptr().cast::<CSiftColDeltaEntryHdr>(), h)
                    };
                }
                if (f & FATE_MASK) == FATE_MOVES {
                    let tid = h.tid();
                    // SAFETY: decodes move target if present.
                    let new_tid = unsafe { sift_r3_cdc_decode_move_tid(buf.as_ptr(), &h) };
                    let mut located = false;
                    if !remap.is_null() {
                        // SAFETY: calls remap locator callback.
                        let rm = unsafe { &*remap };
                        // SAFETY: calls non-throwing `locate`.
                        located = unsafe {
                            (rm.locate)(
                                rm.ctx,
                                tid,
                                &mut h.part_gen,
                                &mut h.granule_id,
                                &mut h.row_ordinal,
                            )
                        };
                    }
                    if !located && let Some(&(pg, gr, rw)) = c.mm.get(&tid) {
                        h.part_gen = pg;
                        h.granule_id = gr;
                        h.row_ordinal = rw;
                        located = true;
                    }
                    if !located {
                        continue;
                    }
                    if new_tid != 0 {
                        c.mm.insert(new_tid, (h.part_gen, h.granule_id, h.row_ordinal));
                    }
                    // SAFETY: writes updated header into `buf`.
                    unsafe {
                        ptr::write_unaligned(buf.as_mut_ptr().cast::<CSiftColDeltaEntryHdr>(), h)
                    };
                }
                // SAFETY: feeds record into run encoder.
                let produced =
                    unsafe { sift_r3_cdc_run_feed(c.run_opaque, buf.as_ptr(), out.as_mut_ptr()) }
                        as usize;
                carry_put(c, next, &out[..produced])?;
            }
            // SAFETY: frees temporary buffers.
            unsafe {
                crate::c_host::sift_host_free(recs.cast());
                crate::c_host::sift_host_free(offs.cast());
            }
        }
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_carry_end`.
///
/// # Safety
/// `c_ptr` must have been returned by `sift_col_delta_carry_begin`.
pub(crate) unsafe fn sift_rs_col_delta_carry_end(
    c_ptr: *mut SiftColDeltaCarryRs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c_ptr` is valid.
        let c = unsafe { &mut *c_ptr };
        let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
        // SAFETY: flushes run encoder.
        let produced =
            unsafe { sift_r3_cdc_run_feed(c.run_opaque, ptr::null(), out.as_mut_ptr()) } as usize;
        let next = c.next;
        let res = carry_put(c, next, &out[..produced]);
        if let Err(e) = res {
            // SAFETY: frees carry state on error.
            unsafe { sift_col_delta_carry_free(c_ptr) };
            return Err(e);
        }
        if c.page.nentries > 0 {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: emits final batch inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_r3_cdc_emit_try(c.emit, c.emit_ctx, &mut c.page, &mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: frees carry state on error.
                unsafe { sift_col_delta_carry_free(c_ptr) };
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: frees carry state.
        unsafe { sift_col_delta_carry_free(c_ptr) };
        Ok(())
    })
}
