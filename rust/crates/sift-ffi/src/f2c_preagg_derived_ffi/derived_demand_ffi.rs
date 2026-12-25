//! C-ABI exports backing the refresh demand and base memos of
//! `src/col/f2/derived/{am_base,bind}.c` (`sift-f2-derived::demand`).

use core::ffi::c_int;
use std::cell::RefCell;

pub(crate) use sift_f2_derived::demand::SiftDerivedDemand;
use sift_f2_derived::demand::{Demands, Ring};

use super::derived_abi::SiftDerivedLinkHeader;
use crate::guard::{opt_slice, opt_slice_mut};

const DEPS_MAX: usize = 16;

#[derive(Copy, Clone)]
struct Deps {
    n: usize,
    oids: [u32; DEPS_MAX],
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct PlanKey {
    index: u32,
    heap: u32,
    inval: u64,
    cid: u32,
}

thread_local! {
    static DEMANDS: RefCell<Option<Demands>> = const { RefCell::new(None) };
    static DEPS: RefCell<Ring<(u32, u64), Deps, 16>> = const { RefCell::new(Ring::new()) };
    static PLAN_BASES: RefCell<Ring<PlanKey, u32, 64>> = const { RefCell::new(Ring::new()) };
}

/// Opens the demand of this transaction; true when it was not open yet.
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_demand_open() -> bool {
    DEMANDS.with_borrow_mut(|d| {
        let opened = d.is_none();
        d.get_or_insert_with(Demands::new);
        opened
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_demand_reset() {
    DEMANDS.with_borrow_mut(|d| *d = None);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_demand_note(
    base: u32,
    change: c_int,
    sub: u32,
    rows: u64,
    journal: bool,
) -> bool {
    DEMANDS.with_borrow_mut(|d| {
        d.as_mut()
            .is_some_and(|d| d.note(base, change, sub, rows, journal))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_demand_end_sub(abort: bool, sub: u32, parent: u32) {
    DEMANDS.with_borrow_mut(|d| match d.as_mut() {
        Some(d) if abort => d.abort_sub(sub),
        Some(d) => d.commit_sub(sub, parent),
        None => {}
    });
}

/// Stores the demand of the next base after `after`; false when none is left.
///
/// # Safety
/// `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_demand_next(after: u32, out: *mut SiftDerivedDemand) -> bool {
    let found = DEMANDS.with_borrow(|d| d.as_ref().and_then(|d| d.next_after(after)));
    if let Some(found) = found {
        // SAFETY: `out` is writable per the caller contract.
        unsafe { *out = found };
    }
    found.is_some()
}

/// Copies the remembered derived indexes of `base`; -1 when unknown.
///
/// # Safety
/// `out` has room for 16 OIDs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_deps_get(base: u32, generation: u64, out: *mut u32) -> c_int {
    let found = DEPS.with_borrow(|r| r.find(|k| *k == (base, generation)));
    found.map_or(-1, |deps| {
        // SAFETY: `out` holds `DEPS_MAX` entries per the caller contract.
        let out = unsafe { opt_slice_mut(out, DEPS_MAX) };
        out[..deps.n].copy_from_slice(&deps.oids[..deps.n]);
        deps.n as c_int
    })
}

/// # Safety
/// `oids` covers `n` entries, at most 16.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_deps_put(
    base: u32,
    generation: u64,
    oids: *const u32,
    n: c_int,
) {
    // SAFETY: `oids` covers `n` entries per the caller contract.
    let oids = unsafe { opt_slice(oids, (n.max(0) as usize).min(DEPS_MAX)) };
    let mut deps = Deps {
        n: oids.len(),
        oids: [0; DEPS_MAX],
    };
    deps.oids[..oids.len()].copy_from_slice(oids);
    DEPS.with_borrow_mut(|r| r.put((base, generation), deps, |_| false));
}

/// # Safety
/// `base` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_plan_base_get(
    index: u32,
    heap: u32,
    inval: u64,
    cid: u32,
    base: *mut u32,
) -> bool {
    let key = PlanKey {
        index,
        heap,
        inval,
        cid,
    };
    let found = PLAN_BASES.with_borrow(|r| r.find(|k| *k == key));
    if let Some(found) = found {
        // SAFETY: `base` is writable per the caller contract.
        unsafe { *base = found };
    }
    found.is_some()
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_plan_base_put(
    index: u32,
    heap: u32,
    inval: u64,
    cid: u32,
    base: u32,
) {
    let key = PlanKey {
        index,
        heap,
        inval,
        cid,
    };
    PLAN_BASES.with_borrow_mut(|r| {
        r.put(key, base, |k| k.index == index && k.heap == heap);
    });
}

/// Index of the first leading key the base sorts differently than the derived index.
///
/// # Safety
/// `indkey` and `indoption` cover `nkey` entries, as do `sort_flags` and `key_cols`;
/// `leaf` is indexed by attribute number.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_order_prefix(
    nkey: c_int,
    indkey: *const i16,
    indoption: *const i16,
    sort_flags: *const u8,
    key_cols: *const u16,
    leaf: *const i16,
) -> c_int {
    let n = nkey.max(0) as usize;
    // SAFETY: every array covers the length the caller contract states.
    let (indkey, indoption, sort_flags, key_cols) = unsafe {
        (
            opt_slice(indkey, n),
            opt_slice(indoption, n),
            opt_slice(sort_flags, n),
            opt_slice(key_cols, n),
        )
    };
    let top = indkey.iter().copied().max().unwrap_or(0).max(0) as usize;
    // SAFETY: `leaf` has an entry for every attribute the index names.
    let leaf = unsafe { opt_slice(leaf, top + 1) };
    let same = |i: &usize| {
        let att = indkey[*i];
        att > 0
            && leaf.get(att as usize).map(|&l| i32::from(l)) == Some(i32::from(key_cols[*i]))
            && u16::from(sort_flags[*i]) & 3 == indoption[*i] as u16 & 3
    };
    (0..n).take_while(same).count() as c_int
}

/// Whether two ledger headers name the same base and specification.
///
/// # Safety
/// `a` and `b` are readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_same_base(
    a: *const SiftDerivedLinkHeader,
    b: *const SiftDerivedLinkHeader,
) -> bool {
    // SAFETY: both headers are readable per the caller contract.
    let (a, b) = unsafe { (&*a, &*b) };
    a.base_relnumber == b.base_relnumber
        && a.base_spc_oid == b.base_spc_oid
        && a.base_schema_hash == b.base_schema_hash
        && a.spec_hash == b.spec_hash
}
