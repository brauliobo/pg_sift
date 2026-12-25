//! Format 1 update supersede & held-tombstone buffer (`src/col/f1/supersede.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::conn::SIFT_TOMB_KEPT;
use crate::r3_f1_bm_ffi::track::{
    INVALID_OID, SIFT_TOMB_DELETE, SIFT_TOMB_UPDATE, SiftTombC, tid_to_key,
};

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

unsafe extern "C" {
    fn sift_r3_sup_is_speculative(
        heap: *mut c_void,
        blk: u32,
        off: u16,
        out_spec: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sup_flush_ents(
        index_oid: u32,
        relnumber: u32,
        ents: *const SiftTombC,
        n: c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sup_index_info(
        index: *mut c_void,
        out_known_out: *mut bool,
        out_oid: *mut u32,
        out_relnumber: *mut u32,
    );
    fn sift_r3_sup_batch_hook(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_sup_ensure_appender(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_sup_test_tombs_at_once() -> bool;
    fn sift_r3_sup_cur_xid_cid(
        out_xid: *mut u32,
        out_cid: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sup_prep(
        index: *mut c_void,
        heap: *mut c_void,
        isnull: *const bool,
        new_blk: u32,
        new_off: u16,
        speculative_stmt: bool,
        out: *mut SupPrepC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sup_conn_record(
        index: *mut c_void,
        keytype: u32,
        values: *const usize,
        attno: c_int,
        flags: u16,
        out_rec: *mut SiftTombC,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sup_probe(
        index: *mut c_void,
        heap: *mut c_void,
        uoid: u32,
        is_heap_am: bool,
        attno: c_int,
        hatt: i16,
        values: *const usize,
        new_blk: u32,
        new_off: u16,
        succ: u64,
        out_found: *mut bool,
        out_old_blk: *mut u32,
        out_old_off: *mut u16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

fn flush_slot(slot: &mut HeldSlot) -> Result<(), SiftError> {
    if slot.ents.is_empty() {
        return Ok(());
    }
    let idx = slot.index;
    let rn = slot.relnumber;
    // Drain into local vec so reentrant error/flush leaves slot empty, matching C (`h->n = 0`).
    let drained = core::mem::take(&mut slot.ents);
    crate::guard::host_try(|eb| {
        // SAFETY: `drained` has `drained.len()` valid `SiftTombC` entries.
        unsafe { sift_r3_sup_flush_ents(idx, rn, drained.as_ptr(), drained.len() as c_int, eb) }
    })
}

pub fn tombs_flush_impl() -> Result<(), SiftError> {
    // SAFETY: single-threaded backend state.
    let g = unsafe { &mut *SUP_G.0.get() };
    for slot in &mut g.held {
        flush_slot(slot)?;
    }
    Ok(())
}

pub(crate) fn tomb_hold_impl(index: *mut c_void, ent: &SiftTombC) -> Result<(), SiftError> {
    let mut known_out = false;
    let mut idx_oid = INVALID_OID;
    let mut relnumber = 0u32;
    // SAFETY: `index` is valid.
    unsafe { sift_r3_sup_index_info(index, &mut known_out, &mut idx_oid, &mut relnumber) };
    if known_out {
        return Ok(());
    }
    // SAFETY: registers batch xact hooks.
    crate::guard::host_try(|eb| unsafe { sift_r3_sup_batch_hook(eb) })?;

    // SAFETY: single-threaded backend state.
    let g = unsafe { &mut *SUP_G.0.get() };
    let mut found_idx: Option<usize> = None;
    for (i, slot) in g.held.iter().enumerate() {
        if !slot.ents.is_empty() && slot.index == idx_oid && slot.relnumber == relnumber {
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
            crate::guard::host_try(|eb2| {
                // SAFETY: ensures tombstone log segment exists before first buffered entry.
                unsafe { sift_r3_sup_ensure_appender(index, eb2) }
            })?;
            g.held[i].index = idx_oid;
            g.held[i].relnumber = relnumber;
            i
        }
    };

    g.held[slot_idx].ents.push(*ent);
    // SAFETY: reads test flag.
    let at_once = unsafe { sift_r3_sup_test_tombs_at_once() };
    if g.held[slot_idx].ents.len() >= TOMB_HOLD || at_once {
        flush_slot(&mut g.held[slot_idx])?;
    }
    Ok(())
}

fn journal_hold(
    index: *mut c_void,
    keytype: u32,
    values: *const usize,
    attno: c_int,
) -> Result<(), SiftError> {
    let mut rec = SiftTombC::default();
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `index` and `values` are valid.
        unsafe {
            sift_r3_sup_conn_record(
                index,
                keytype,
                values,
                attno,
                SIFT_TOMB_KEPT,
                &mut rec,
                &mut ok,
                eb,
            )
        }
    })?;
    if ok {
        tomb_hold_impl(index, &rec)?;
    }
    Ok(())
}

/// # Safety
/// `heap`, `out_spec`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_is_speculative(
    heap: *mut c_void,
    blk: u32,
    off: u16,
    out_spec: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `heap` and `out_spec` are valid.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_sup_is_speculative(heap, blk, off, out_spec, heb)
        })
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_tombs_flush(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, { tombs_flush_impl() })
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
pub unsafe fn sift_rs_col_tombs_end() {
    // SAFETY: single-threaded backend state.
    let g = unsafe { &mut *SUP_G.0.get() };
    for slot in &mut g.held {
        slot.ents.clear();
        slot.ents.shrink_to_fit();
    }
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
pub unsafe fn sift_rs_col_tombs_discard() {
    // SAFETY: single-threaded backend state.
    let g = unsafe { &mut *SUP_G.0.get() };
    for slot in &mut g.held {
        slot.ents.clear();
    }
}

/// # Safety
/// `index`, `rec`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_tomb_hold_rec(
    index: *mut c_void,
    rec: *const SiftTombC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `rec` is valid.
        tomb_hold_impl(index, unsafe { &*rec })
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_tomb_hold_tid(
    index: *mut c_void,
    blk: u32,
    off: u16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut xid = 0u32;
        let mut cid = 0u32;
        crate::guard::host_try(|heb| {
            // SAFETY: obtains current xid and statement cid.
            unsafe { sift_r3_sup_cur_xid_cid(&mut xid, &mut cid, heb) }
        })?;
        let ent = SiftTombC {
            key: tid_to_key(blk, off),
            xid,
            cid,
            succ: 0,
            kind: SIFT_TOMB_DELETE,
            flags: 0,
            seq: 0,
        };
        tomb_hold_impl(index, &ent)
    })
}

/// # Safety
/// `index`, `heap`, `values`, `isnull`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_supersede(
    index: *mut c_void,
    heap: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    new_blk: u32,
    new_off: u16,
    speculative_stmt: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut p = SupPrepC::default();
        crate::guard::host_try(|heb| {
            // SAFETY: `index`, `heap`, `isnull` are valid.
            unsafe {
                sift_r3_sup_prep(
                    index,
                    heap,
                    isnull,
                    new_blk,
                    new_off,
                    speculative_stmt,
                    &mut p,
                    heb,
                )
            }
        })?;
        if p.skip {
            return Ok(());
        }
        let succ = tid_to_key(new_blk, new_off);

        // Check per-row-version probe cache shared across indexes on the same table.
        {
            // SAFETY: single-threaded backend state.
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

        let mut found = false;
        let mut old_blk = 0u32;
        let mut old_off = 0u16;
        crate::guard::host_try(|heb2| {
            // SAFETY: probes unique index or index scan for replaced tuple, calling `tomb_hold_rec` on hit.
            unsafe {
                sift_r3_sup_probe(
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
                    &mut found,
                    &mut old_blk,
                    &mut old_off,
                    heb2,
                )
            }
        })?;

        if found {
            journal_hold(index, p.key_typid, values, p.attno)?;
        }
        let mut xid2 = 0u32;
        let mut cid2 = 0u32;
        crate::guard::host_try(|heb3| {
            // SAFETY: reads current xid/cid for cache entry.
            unsafe { sift_r3_sup_cur_xid_cid(&mut xid2, &mut cid2, heb3) }
        })?;
        // SAFETY: single-threaded backend state.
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
    })
}
