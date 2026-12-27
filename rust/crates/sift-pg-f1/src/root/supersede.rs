//! Format 1 update supersede & held-tombstone buffer (`src/col/f1/supersede.c` cutover).

use crate::abi::pg_req::{RootOpen, RootPage, RootWriteBuffer};
use core::cell::UnsafeCell;
use core::ffi::c_int;
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::conn::SIFT_TOMB_KEPT;
use crate::root::am::{batch_hook_impl, stmt_cid_impl};
use crate::root::pg_callbacks::{NO_LOCK, ROW_EXCLUSIVE_LOCK, rel_meta_info, test_flag, xid_op};
use crate::root::tomblog::col_log_appender_impl;
use crate::root::tombstone_vacuum::{sup_prep_rs, sup_probe_rs};
use crate::track::{INVALID_OID, SIFT_TOMB_DELETE, SIFT_TOMB_UPDATE, SiftTombC, tid_to_key};

const TOMB_HOLD: usize = 2048;
const TOMB_SLOTS: usize = 8;

struct HeldSlot {
    index: u32,
    relnumber: u32,
    ents: Vec<SiftTombC>,
}

impl HeldSlot {
    const fn new() -> Self {
        Self {
            index: INVALID_OID,
            relnumber: 0,
            ents: Vec::new(),
        }
    }
}

struct ProbedCache {
    heap: u32,
    att: i16,
    new_blk: u32,
    new_off: u16,
    xid: u32,
    cid: u32,
    found: bool,
    old_blk: u32,
    old_off: u16,
}

impl ProbedCache {
    const fn empty() -> Self {
        Self {
            heap: INVALID_OID,
            att: 0,
            new_blk: 0,
            new_off: 0,
            xid: 0,
            cid: 0,
            found: false,
            old_blk: 0,
            old_off: 0,
        }
    }
}

struct SupersedeGlobals {
    held: [HeldSlot; TOMB_SLOTS],
    probed: ProbedCache,
}

impl SupersedeGlobals {
    const fn new() -> Self {
        Self {
            held: [
                HeldSlot::new(),
                HeldSlot::new(),
                HeldSlot::new(),
                HeldSlot::new(),
                HeldSlot::new(),
                HeldSlot::new(),
                HeldSlot::new(),
                HeldSlot::new(),
            ],
            probed: ProbedCache::empty(),
        }
    }
}

struct SyncSup(UnsafeCell<SupersedeGlobals>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncSup {}

static SUP_G: SyncSup = SyncSup(UnsafeCell::new(SupersedeGlobals::new()));

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SupPrepC {
    pub skip: bool,
    pub is_heap_am: bool,
    pub _pad0: [u8; 2],
    pub heap_oid: u32,
    pub attno: c_int,
    pub hatt: i16,
    pub _pad1: u16,
    pub key_typid: u32,
    pub xid: u32,
    pub cid: u32,
    pub uoid: u32,
}

fn flush_slot(slot: &mut HeldSlot) -> Result<(), SiftError> {
    if slot.ents.is_empty() {
        return Ok(());
    }
    let idx_oid = slot.index;
    let rn = slot.relnumber;
    let drained = core::mem::take(&mut slot.ents);
    let mut r_op = pg_leaf!(RootOpen; i32s_0: 4, u32s_0: idx_oid, i32s_2: ROW_EXCLUSIVE_LOCK);
    unsafe { r_op.try_call()? };
    let idx = r_op.p0;
    if idx.is_null() {
        return Ok(());
    }
    let res = (|| -> Result<(), SiftError> {
        let meta = unsafe { rel_meta_info(idx.cast())? };
        if meta.relnum == rn {
            let mut r_fl = pg_leaf!(RootWriteBuffer; i32s_0: 5, p0: idx, p1: drained.as_ptr().cast_mut().cast(), i32s_2: drained.len() as c_int);
            unsafe { r_fl.try_call()? };
        }
        Ok(())
    })();
    let mut r_cl = pg_leaf!(RootOpen; i32s_0: 5, p0: idx, i32s_2: NO_LOCK);
    unsafe {
        let _ = r_cl.try_call();
    };
    res
}

pub(crate) fn tombs_flush_impl() -> Result<(), SiftError> {
    let g = unsafe { &mut *SUP_G.0.get() };
    for slot in &mut g.held {
        flush_slot(slot)?;
    }
    Ok(())
}

pub(crate) fn tombs_end_impl() {
    let g = unsafe { &mut *SUP_G.0.get() };
    for slot in &mut g.held {
        slot.ents.clear();
        slot.ents.shrink_to_fit();
    }
}

pub(crate) fn tombs_discard_impl() {
    let g = unsafe { &mut *SUP_G.0.get() };
    for slot in &mut g.held {
        slot.ents.clear();
    }
}

pub(crate) fn tomb_hold_impl(
    index: *mut sift_abi::HostRel,
    ent: &SiftTombC,
) -> Result<(), SiftError> {
    let meta = unsafe { rel_meta_info(index)? };
    if meta.known_out {
        return Ok(());
    }
    batch_hook_impl()?;

    let g = unsafe { &mut *SUP_G.0.get() };
    let mut found_idx: Option<usize> = None;
    for (i, slot) in g.held.iter().enumerate() {
        if !slot.ents.is_empty() && slot.index == meta.oid && slot.relnumber == meta.relnum {
            found_idx = Some(i);
            break;
        }
    }
    let slot_idx = match found_idx {
        Some(i) => i,
        None => {
            let empty_idx = g.held.iter().position(|s| s.ents.is_empty());
            let i = match empty_idx {
                Some(i) => i,
                None => {
                    tombs_flush_impl()?;
                    0
                }
            };
            let _ = col_log_appender_impl(index)?;
            g.held[i].index = meta.oid;
            g.held[i].relnumber = meta.relnum;
            i
        }
    };

    g.held[slot_idx].ents.push(*ent);
    if g.held[slot_idx].ents.len() >= TOMB_HOLD || unsafe { test_flag(0) } {
        flush_slot(&mut g.held[slot_idx])?;
    }
    Ok(())
}

fn journal_hold(
    index: *mut sift_abi::HostRel,
    keytype: u32,
    values: *const usize,
    attno: c_int,
) -> Result<(), SiftError> {
    let mut rec = SiftTombC::default();
    let val = unsafe { *values.add((attno - 1) as usize) } as u64;
    let mut r_cr = pg_leaf!(RootPage; i32s_0: 1, p0: index.cast(), p1: (&raw mut rec).cast(), u32s_0: keytype, u32s_1: u32::from(SIFT_TOMB_KEPT), u64s_0: val);
    unsafe { r_cr.try_call()? };
    if r_cr.b0 {
        tomb_hold_impl(index, &rec)?;
    }
    Ok(())
}

pub(crate) unsafe fn is_speculative_impl(
    heap: *mut sift_abi::HostRel,
    blk: u32,
    off: u16,
) -> Result<bool, SiftError> {
    let mut r = pg_leaf!(RootPage; i32s_0: 0, p0: heap.cast(), u32s_0: blk, u32s_1: u32::from(off));
    unsafe { r.try_call()? };
    Ok(r.b0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn supersede_impl(
    index: *mut sift_abi::HostRel,
    heap: *mut sift_abi::HostRel,
    values: *const usize,
    isnull: *const bool,
    new_blk: u32,
    new_off: u16,
    speculative_stmt: bool,
) -> Result<(), SiftError> {
    let p = unsafe { sup_prep_rs(index, heap, isnull, new_blk, new_off, speculative_stmt)? };
    if p.skip {
        return Ok(());
    }
    let succ = tid_to_key(new_blk, new_off);

    {
        let pr = unsafe { &(*SUP_G.0.get()).probed };
        if pr.heap == p.heap_oid
            && pr.att == p.hatt
            && pr.new_blk == new_blk
            && pr.new_off == new_off
            && pr.xid == p.xid
            && pr.cid == p.cid
        {
            if pr.found {
                let ent = SiftTombC {
                    key: tid_to_key(pr.old_blk, pr.old_off),
                    xid: pr.xid,
                    cid: pr.cid,
                    succ,
                    kind: SIFT_TOMB_UPDATE,
                    flags: 0,
                    seq: 0,
                };
                tomb_hold_impl(index, &ent)?;
                journal_hold(index, p.key_typid, values, p.attno)?;
            }
            return Ok(());
        }
    }

    let (found, old_blk, old_off) = unsafe {
        sup_probe_rs(
            index,
            heap,
            p.uoid,
            p.is_heap_am,
            p.attno,
            p.hatt,
            values,
            new_blk,
            new_off,
            succ,
        )?
    };
    if found {
        journal_hold(index, p.key_typid, values, p.attno)?;
    }
    let xid2 = unsafe { xid_op(1)? };
    let cid2 = stmt_cid_impl()?;
    let pr = unsafe { &mut (*SUP_G.0.get()).probed };
    *pr = ProbedCache {
        heap: p.heap_oid,
        att: p.hatt,
        new_blk,
        new_off,
        xid: xid2,
        cid: cid2,
        found,
        old_blk,
        old_off,
    };
    Ok(())
}

#[inline]
fn tid_parts(tid: *const CItemPointerData) -> (u32, u16) {
    let t = unsafe { *tid };
    ((u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo), t.ip_posid)
}

/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
pub unsafe fn sift_col_is_speculative(
    heap: *mut sift_abi::HostRel,
    newtid: *const CItemPointerData,
) -> bool {
    let (blk, off) = tid_parts(newtid);
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = is_speculative_impl(heap, blk, off)?;
            Ok(())
        });
    }
    out
}

/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
pub unsafe fn sift_col_tombs_flush() {
    unsafe {
        pg_result(ptr::null_mut(), || tombs_flush_impl());
    }
}

/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
pub unsafe fn sift_col_tomb_hold_rec(index: *mut sift_abi::HostRel, rec: *const SiftTombC) {
    unsafe {
        pg_result(ptr::null_mut(), || tomb_hold_impl(index, &*rec));
    }
}

/// Public C entrypoint `sift_col_tomb_hold_tid`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_tomb_hold_tid(
    index: *mut sift_abi::HostRel,
    tid: *const CItemPointerData,
) {
    let (blk, off) = tid_parts(tid);
    unsafe {
        pg_result(ptr::null_mut(), || {
            let ent = SiftTombC {
                key: tid_to_key(blk, off),
                xid: xid_op(1)?,
                cid: stmt_cid_impl()?,
                succ: 0,
                kind: SIFT_TOMB_DELETE as u16,
                flags: 0,
                seq: 0,
            };
            tomb_hold_impl(index, &ent)
        });
    }
}

/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
pub unsafe fn sift_col_supersede(
    index: *mut sift_abi::HostRel,
    heap: *mut sift_abi::HostRel,
    values: *const usize,
    isnull: *const bool,
    newtid: *const CItemPointerData,
    speculative_stmt: bool,
) {
    let (blk, off) = tid_parts(newtid);
    unsafe {
        pg_result(ptr::null_mut(), || {
            supersede_impl(index, heap, values, isnull, blk, off, speculative_stmt)
        });
    }
}
