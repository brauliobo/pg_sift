//! Direct C-ABI implementation of `sift_f2s_named_parts` over `sift_f2_scope_store::named_parts`
//! (replaces `src/col/f2/scope/named_parts.c`).

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::named_parts::{
    BridgeRecord, NamedPartsHost, PartSource, PlanPartition, resolve_named_parts,
};
use sift_host::SiftError;

use super::bridge_skip::sift_f2s_bridge_is_replacement;
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::ffi_guard;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::status_to_err;

const BRIDGE_MAX_OLD: usize = 32;
const BRIDGE_MAX_NEW: usize = 8;
const NO_DEAD: u32 = u32::MAX;

/// Exact C ABI mirror of `F2bBridgeRecord` (408 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBridgeRecord {
    pub part_id: u64,
    pub old_gens: [u64; BRIDGE_MAX_OLD],
    pub new_gens: [u64; BRIDGE_MAX_NEW],
    pub new_sigs: [u64; BRIDGE_MAX_NEW],
    pub handle: u32,
    pub nold: u32,
    pub nnew: u32,
    pub found: bool,
}

/// Exact C ABI mirror of `F2bPlanPartition` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanPartition {
    pub part_id: u64,
    pub nparts: u32,
    pub has_col_delta: bool,
}

/// Exact C ABI mirror of `SiftBridgeDeletes` (`src/col/f2/scope/bridge.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CBridgeDeletes {
    pub tids: *mut u64,
    pub n: u32,
    pub cap: u32,
}

/// Exact C ABI mirror of `SiftScopeReadMask` (`src/col/f2/cube/mask.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CScopeReadMask {
    pub n: u32,
    pub _pad0: u32,
    pub want: *mut u64,
    pub kept: u64,
}

/// Prefix of `SiftF2ScopeParts` for reading `p->rel`.
#[repr(C)]
struct ScopePartsRelHead {
    _predicate: *mut c_void,
    rel: *mut c_void,
}

/// One retired part and its compaction inputs stored in Rust `Vec<RetiredEntry>`.
struct RetiredEntry {
    out: SiftPartDesc,
    old: [SiftPartDesc; BRIDGE_MAX_OLD],
}

use super::open_rt::{
    sift_f2b_np_add, sift_f2b_np_deletes, sift_f2b_np_fill_inputs, sift_f2b_np_finish,
    sift_f2b_np_index_dead, sift_f2b_np_lookup, sift_f2b_np_mark_replacements,
    sift_f2b_np_mark_unnamed, sift_f2b_np_pin, sift_f2b_np_plan_counts, sift_f2b_np_skippable,
};

struct NamedPartsHostState {
    p: *mut c_void,
    plan: *const c_void,
    meta: *const c_void,
    retired: Vec<Box<RetiredEntry>>,
    dead_indexes: Vec<*const c_void>,
    dead: CBridgeDeletes,
    mask: CScopeReadMask,
    mask_ready: bool,
    can_prune: bool,
    time_dirty: bool,
    pinned: bool,
}

impl NamedPartsHostState {
    fn retired_desc(&self, source: PartSource) -> (*const SiftPartDesc, u32, u32) {
        match source {
            PartSource::Live { partition, index } => (ptr::null(), partition, index),
            PartSource::Retired(handle) => (&raw const self.retired[handle as usize].out, 0, 0),
        }
    }

    fn dead_ptr(&self, dead: Option<u32>) -> *const c_void {
        match dead {
            Some(i) if i != NO_DEAD => self.dead_indexes[i as usize],
            _ => ptr::null(),
        }
    }

    fn call(f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        let st = f(&mut eb);
        status_to_err(st, &eb)
    }
}

impl NamedPartsHost for NamedPartsHostState {
    type Error = SiftError;

    fn pin_bridge(&mut self) -> Result<(), SiftError> {
        // SAFETY: `self.p` is a live `SiftF2ScopeParts`.
        Self::call(|eb| unsafe { sift_f2b_np_pin(self.p, eb) })?;
        self.pinned = true;
        Ok(())
    }

    fn lookup(&mut self, part_gen: u64) -> Result<Option<BridgeRecord>, SiftError> {
        // SAFETY: zeroed POD `RetiredEntry`.
        let mut entry: Box<RetiredEntry> = Box::new(unsafe { MaybeUninit::zeroed().assume_init() });
        let mut r = CBridgeRecord {
            part_id: 0,
            old_gens: [0; BRIDGE_MAX_OLD],
            new_gens: [0; BRIDGE_MAX_NEW],
            new_sigs: [0; BRIDGE_MAX_NEW],
            handle: 0,
            nold: 0,
            nnew: 0,
            found: false,
        };
        // SAFETY: `self.p` is live and output pointers are valid.
        Self::call(|eb| unsafe {
            sift_f2b_np_lookup(
                self.p,
                part_gen,
                &mut entry.out,
                entry.old.as_mut_ptr(),
                &mut r,
                eb,
            )
        })?;
        if !r.found {
            return Ok(None);
        }
        let handle = self.retired.len() as u32;
        for j in 0..(r.nold as usize).min(BRIDGE_MAX_OLD) {
            r.old_gens[j] = entry.old[j].part_gen;
        }
        self.retired.push(entry);
        let new = r.new_gens.iter().zip(&r.new_sigs).take(r.nnew as usize);
        Ok(Some(BridgeRecord {
            handle,
            part_id: r.part_id,
            old_gens: r.old_gens.iter().take(r.nold as usize).copied().collect(),
            new_gens: new.map(|(&g, &s)| (g, s)).collect(),
        }))
    }

    fn deletes(&mut self, source: PartSource, part_id: u64, sig: u64) -> Result<bool, SiftError> {
        let (rdesc, at, idx) = self.retired_desc(source);
        let mut ok = false;
        // SAFETY: `self.p`, `self.plan`, `rdesc`, and `self.dead` are valid.
        Self::call(|eb| unsafe {
            sift_f2b_np_deletes(
                self.p,
                self.plan,
                rdesc,
                at,
                idx,
                part_id,
                sig,
                &mut self.dead,
                &mut ok,
                eb,
            )
        })?;
        Ok(ok)
    }

    fn mark_replacements(&mut self, new_gens: &[(u64, u64)]) -> Result<(), SiftError> {
        let gens: Vec<u64> = new_gens.iter().map(|&(g, _)| g).collect();
        // SAFETY: `self.p` is live and `gens` covers its length.
        Self::call(|eb| unsafe {
            sift_f2b_np_mark_replacements(self.p, gens.as_ptr(), gens.len() as u32, eb)
        })
    }

    fn is_replacement(&mut self, part_gen: u64) -> Result<bool, SiftError> {
        // SAFETY: `self.p` is live; non-throwing lookup.
        Ok(unsafe { sift_f2s_bridge_is_replacement(self.p, part_gen) })
    }

    fn mark_unnamed(
        &mut self,
        handle: u32,
        old: u32,
        part_id: u64,
        dead: Option<u32>,
    ) -> Result<(), SiftError> {
        let old_desc = &raw const self.retired[handle as usize].old[old as usize];
        let dead_ptr = self.dead_ptr(dead);
        // SAFETY: `self.p`, `old_desc`, and `dead_ptr` are valid.
        Self::call(|eb| unsafe {
            sift_f2b_np_mark_unnamed(self.p, old_desc, part_id, dead_ptr, eb)
        })
    }

    fn dead_len(&self) -> u32 {
        self.dead.n
    }

    fn index_dead(&mut self, from: u32) -> Result<Option<u32>, SiftError> {
        if from >= self.dead.n {
            return Ok(None);
        }
        let mut idx_ptr: *const c_void = ptr::null();
        // SAFETY: `self.dead.tids + from` covers `self.dead.n - from` entries.
        Self::call(|eb| unsafe {
            sift_f2b_np_index_dead(
                self.dead.tids.add(from as usize),
                (self.dead.n - from) as i32,
                &mut idx_ptr,
                eb,
            )
        })?;
        let handle = self.dead_indexes.len() as u32;
        self.dead_indexes.push(idx_ptr);
        Ok(Some(handle))
    }

    fn skippable(&mut self, entry: u32) -> Result<bool, SiftError> {
        let mut ok = false;
        // SAFETY: pointers are valid for the duration of this call.
        Self::call(|eb| unsafe {
            sift_f2b_np_skippable(
                self.p,
                self.meta,
                entry,
                self.time_dirty,
                &mut self.mask_ready,
                &mut self.can_prune,
                &mut self.mask,
                &mut ok,
                eb,
            )
        })?;
        Ok(ok)
    }

    fn add(
        &mut self,
        entry: u32,
        source: PartSource,
        part_id: u64,
        dead: Option<u32>,
    ) -> Result<(), SiftError> {
        let (rdesc, at, idx) = self.retired_desc(source);
        let dead_ptr = self.dead_ptr(dead);
        // SAFETY: pointers are valid for the duration of this call.
        Self::call(|eb| unsafe {
            sift_f2b_np_add(
                self.p, self.plan, self.meta, entry, rdesc, at, idx, part_id, dead_ptr, eb,
            )
        })
    }
}

unsafe fn run_named_parts(
    p: *mut c_void,
    plan: *const c_void,
    meta: *const c_void,
    missing_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut nparts_cnt = 0u32;
        let mut ngens = 0u32;
        let mut nnamed = 0u32;
        // SAFETY: `plan` and `meta` are valid.
        unsafe { sift_f2b_np_plan_counts(plan, meta, &mut nparts_cnt, &mut ngens, &mut nnamed) };
        let mut cparts = vec![
            CPlanPartition {
                part_id: 0,
                nparts: 0,
                has_col_delta: false,
            };
            nparts_cnt as usize
        ];
        let mut gens = vec![0u64; ngens as usize];
        let mut named = vec![0u64; nnamed as usize];
        let mut time_dirty = false;
        // SAFETY: buffers match counts returned by `sift_f2b_np_plan_counts`.
        NamedPartsHostState::call(|eb| unsafe {
            sift_f2b_np_fill_inputs(
                p,
                plan,
                meta,
                cparts.as_mut_ptr(),
                gens.as_mut_ptr(),
                named.as_mut_ptr(),
                &mut time_dirty,
                eb,
            )
        })?;
        let partitions: Vec<PlanPartition> = cparts
            .iter()
            .map(|cp| PlanPartition {
                part_id: cp.part_id,
                nparts: cp.nparts,
                has_col_delta: cp.has_col_delta,
            })
            .collect();
        let mut state = NamedPartsHostState {
            p,
            plan,
            meta,
            retired: Vec::new(),
            dead_indexes: Vec::new(),
            dead: CBridgeDeletes {
                tids: ptr::null_mut(),
                n: 0,
                cap: 0,
            },
            mask: CScopeReadMask {
                n: 0,
                _pad0: 0,
                want: ptr::null_mut(),
                kept: 0,
            },
            mask_ready: false,
            can_prune: false,
            time_dirty,
            pinned: false,
        };
        let r = resolve_named_parts(&mut state, &partitions, &gens, &named)?;
        // SAFETY: finalizes slot sort, bridge unpin, and PG frees.
        NamedPartsHostState::call(|eb| unsafe {
            sift_f2b_np_finish(
                p,
                r.missing,
                r.skipped,
                r.bridged,
                state.pinned,
                state.mask.want,
                &mut state.dead,
                eb,
            )
        })?;
        // SAFETY: `missing_out` is writable.
        unsafe { *missing_out = r.missing };
        Ok(())
    })
}

/// Resolves the parts named by a scope summary (`sift_f2s_named_parts`).
///
/// # Safety
/// `p`, `plan`, and `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_named_parts(
    p: *mut c_void,
    plan: *const c_void,
    m: *const c_void,
) -> u64 {
    let mut missing = 0u64;
    // SAFETY: reads `p->rel` and runs `run_named_parts` under `pg_rs_call`.
    let rel = if p.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: caller guarantees valid C-ABI pointers and bounds.
        unsafe { (*p.cast::<ScopePartsRelHead>()).rel }
    };
    // SAFETY: caller guarantees valid C-ABI pointers and bounds.
    unsafe {
        pg_rs_call(rel, |eb| run_named_parts(p, plan, m, &mut missing, eb));
    }
    missing
}
