//! Rust orchestration for scope journal creation, managed-journal memo, validation,
//! cleanup, candidate ranking, and alter guards (`col_scope_make.c`).

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::pg_prim::sift_cpg_pfree;
use crate::{host::agg::sift_rs_scope_hop_attrs, host::agg::sift_rs_scope_journal_rank};
use crate::{
    host::f2::sift_rs_f2b_group_journals_by_heap, host::f2::sift_rs_f2b_managed_journal_comment,
    host::f2::sift_rs_f2b_pending_journal_clear, host::f2::sift_rs_f2b_pending_journal_has,
    host::f2::sift_rs_f2b_pending_journal_list,
};

const MANAGED_MEMO_N: usize = 8;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_JOURNAL_EMPTY;

#[derive(Copy, Clone, Default)]
struct ManagedMemoEntry {
    index: u32,
    gen_val: u64,
    managed: bool,
}

struct ManagedMemoState {
    entries: [ManagedMemoEntry; MANAGED_MEMO_N],
    slot: usize,
}

thread_local! {
    static MANAGED_MEMO: RefCell<ManagedMemoState> = const {
        RefCell::new(ManagedMemoState {
            entries: [ManagedMemoEntry {
                index: 0,
                gen_val: 0,
                managed: false,
            }; MANAGED_MEMO_N],
            slot: 0,
        })
    };
}

fn journal_managed_inner(index: u32) -> Result<bool, SiftError> {
    let mut c_pair: bool = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::host_b2::journal_managed_precheck(u64::from(index), &mut c_pair, eb)
    })?;
    if !c_pair {
        return Ok(false);
    }
    let gen_val = super::journal::catmemo_begin(2)?;
    if let Some(m) = MANAGED_MEMO.with(|s| {
        s.borrow()
            .entries
            .iter()
            .find(|e| e.index == index && e.gen_val == gen_val)
            .map(|e| e.managed)
    }) {
        return Ok(m);
    }
    let mut cc_comment: *mut c_char = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::ffi::sift_sc_comment(index, &mut cc_comment, eb)
    })?;
    let managed = unsafe { sift_rs_f2b_managed_journal_comment(cc_comment) };
    if unsafe { super::ffi::sift_sc_memo_valid(2, gen_val) } {
        MANAGED_MEMO.with(|s| {
            let mut st = s.borrow_mut();
            let slot = st.slot % MANAGED_MEMO_N;
            st.slot = st.slot.wrapping_add(1);
            st.entries[slot] = ManagedMemoEntry {
                index,
                gen_val,
                managed,
            };
        });
    }
    Ok(managed)
}

/// `sift_scope_journal_managed` in Rust.
///
/// # Safety
/// `out` and `eb` must be valid.
pub unsafe fn sift_rs_scope_journal_managed(
    index: u32,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out = journal_managed_inner(index)? };
        Ok(())
    })
}

fn journal_cand_rank(ioid: u32, open_idx: *mut c_void, scope_key: i16) -> Result<c_int, SiftError> {
    if unsafe { crate::ks_host::sift_ks_binary_upgrade() } {
        return Ok(if journal_managed_inner(ioid)? { 2 } else { 0 });
    }
    let mut c_att: i64 = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::host_b2::journal_cand_rank(u64::from(ioid), open_idx, &mut c_att, eb)
    })?;
    Ok(sift_rs_scope_journal_rank(c_att as i16, scope_key))
}

fn journal_index_inner(
    rel: *mut c_void,
    member: i16,
    scope_key: i16,
    pair_btree: u32,
) -> Result<u32, SiftError> {
    let mut lc_oids: *mut c_void = Default::default();
    let mut lc_count: u64 = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::host_b2::journal_rel_index_list(rel, &mut lc_oids, &mut lc_count, eb)
    })?;
    let oids_ptr = lc_oids.cast::<u32>();
    let n = lc_count as usize;
    let oids: Vec<u32> = if n > 0 && !oids_ptr.is_null() {
        unsafe { core::slice::from_raw_parts(oids_ptr, n) }.to_vec()
    } else {
        Vec::new()
    };
    if !oids_ptr.is_null() {
        unsafe { sift_cpg_pfree(oids_ptr.cast()) };
    }
    let mut pair_pred: *mut c_void = ptr::null_mut();
    let mut have_pair_pred = false;
    let mut best: u32 = 0;
    let mut best_rank: c_int = -1;
    for ioid in oids {
        if ioid == pair_btree {
            continue;
        }
        let mut cc_loaded: bool = Default::default();
        let mut cc_predicate: *mut c_void = Default::default();
        let mut cc_index: *mut c_void = Default::default();
        let mut cc_valid: bool = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::host_b2::journal_cand_check(
                u64::from(ioid),
                u64::from(pair_btree),
                i64::from(member),
                i64::from(scope_key),
                sift_rs_f2b_pending_journal_has(ioid),
                have_pair_pred,
                pair_pred,
                &mut cc_loaded,
                &mut cc_predicate,
                &mut cc_index,
                &mut cc_valid,
                eb,
            )
        })?;
        have_pair_pred = cc_loaded;
        pair_pred = cc_predicate;
        let idx_rel = cc_index;
        if !cc_valid {
            continue;
        }
        let close_idx = |r: *mut c_void| -> Result<(), SiftError> {
            crate::guard::host_try(|eb| unsafe { super::host_b2::journal_close(r, eb) })
        };
        if best == 0 {
            best = ioid;
            close_idx(idx_rel)?;
            continue;
        }
        if best_rank < 0 {
            best_rank = journal_cand_rank(best, ptr::null_mut(), scope_key)?;
            if best_rank == 2 {
                close_idx(idx_rel)?;
                return Ok(best);
            }
        }
        let rank = journal_cand_rank(ioid, idx_rel, scope_key)?;
        close_idx(idx_rel)?;
        if rank == 2 {
            return Ok(ioid);
        }
        if rank > best_rank {
            best = ioid;
            best_rank = rank;
        }
    }
    Ok(best)
}

/// `sift_scope_journal_index` in Rust.
///
/// # Safety
/// `rel`, `out`, and `eb` must be valid.
pub unsafe fn sift_rs_scope_journal_index(
    rel: *mut c_void,
    member: i16,
    scope_key: i16,
    pair_btree: u32,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out = journal_index_inner(rel, member, scope_key, pair_btree)? };
        Ok(())
    })
}

/// `sift_scope_hop_journal` in Rust.
///
/// # Safety
/// `rel`, `out`, and `eb` must be valid.
pub unsafe fn sift_rs_scope_hop_journal(
    rel: *mut c_void,
    hop: c_int,
    a: i16,
    b: i16,
    btree: u32,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut member = 0i16;
        let mut scope_key = 0i16;
        unsafe { sift_rs_scope_hop_attrs(hop, a, b, &mut member, &mut scope_key) };
        unsafe { *out = journal_index_inner(rel, member, scope_key, btree)? };
        Ok(())
    })
}

/// `sift_scope_journal_make` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scope_journal_make(
    spec: *const c_void,
    rel: *mut c_void,
    hop: c_int,
    member: i16,
    key: i16,
    btree: u32,
    make: c_int,
    out_oid: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        crate::guard::host_try(|eb| unsafe {
            super::host_b2::journal_make_lock_check(
                spec.cast_mut(),
                rel,
                i64::from(member),
                i64::from(key),
                eb,
            )
        })?;
        let (a, b) = if hop == 2 {
            (key, member)
        } else {
            (member, key)
        };
        let existing = {
            let mut m = 0i16;
            let mut k = 0i16;
            unsafe { sift_rs_scope_hop_attrs(hop, a, b, &mut m, &mut k) };
            journal_index_inner(rel, m, k, btree)?
        };
        if existing != 0 {
            unsafe { *out_oid = existing };
            return Ok(());
        }
        let mut bc_journal: u32 = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::host_b2::journal_make_build_and_finish(
                spec.cast_mut(),
                rel,
                i64::from(member),
                i64::from(key),
                make == SIFT_JOURNAL_EMPTY,
                &mut bc_journal,
                eb,
            )
        })?;
        unsafe { *out_oid = bc_journal };
        Ok(())
    })
}

/// `sift_scope_journal_drop_unused` in Rust.
///
/// # Safety
/// `eb` must be valid.
pub unsafe fn sift_rs_scope_journal_drop_unused(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut sc_journals: *mut u32 = Default::default();
        let mut sc_count: i32 = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::ffi::sift_sc_managed_journals(&mut sc_journals, &mut sc_count, eb)
        })?;
        let ptr = sc_journals.cast::<u32>();
        let n = sc_count as usize;
        let made: Vec<u32> = if n > 0 && !ptr.is_null() {
            unsafe { core::slice::from_raw_parts(ptr, n) }.to_vec()
        } else {
            Vec::new()
        };
        if !ptr.is_null() {
            unsafe { sift_cpg_pfree(ptr.cast()) };
        }
        for index in made {
            crate::guard::host_try(|eb| unsafe {
                super::host_b2::journal_drop_one(u64::from(index), eb)
            })?;
        }
        Ok(())
    })
}

/// `sift_scope_journals_validate` in Rust.
///
/// # Safety
/// `eb` must be valid.
pub unsafe fn sift_rs_scope_journals_validate(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut raw: *mut u32 = ptr::null_mut();
        let mut n = 0u32;
        crate::guard::host_try(|heb| unsafe {
            sift_rs_f2b_pending_journal_list(&mut raw, &mut n, heb)
        })?;
        if n == 0 {
            return Ok(());
        }
        let nu = n as usize;
        let raw_vec = unsafe { core::slice::from_raw_parts(raw, nu) }.to_vec();
        unsafe { sift_cpg_pfree(raw.cast()) };
        let mut heaps = vec![0u32; nu];
        for (i, &oid) in raw_vec.iter().enumerate() {
            let mut ic_heap: u32 = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::ffi::sift_sc_index_heap(oid, false, &mut ic_heap, eb)
            })?;
            heaps[i] = ic_heap;
        }
        let mut sorted = vec![0u32; nu];
        let mut gheaps = vec![0u32; nu];
        let mut gstarts = vec![0u32; nu + 1];
        let ngroups = unsafe {
            sift_rs_f2b_group_journals_by_heap(
                raw_vec.as_ptr(),
                heaps.as_ptr(),
                n,
                sorted.as_mut_ptr(),
                gheaps.as_mut_ptr(),
                gstarts.as_mut_ptr(),
            )
        } as usize;
        let mut limit = 0u32;
        for g in 0..ngroups {
            let s = gstarts[g] as usize;
            let e = gstarts[g + 1] as usize;
            crate::guard::host_try(|eb| unsafe {
                super::ffi::sift_sc_validate_group(
                    gheaps[g],
                    &mut limit,
                    sorted[s..e].as_ptr(),
                    (e - s) as i32,
                    eb,
                )
            })?;
        }
        crate::guard::host_try(|eb| unsafe {
            super::ffi::sift_sc_validate_finish(limit, sorted.as_ptr(), sorted.len() as i32, eb)
        })?;
        sift_rs_f2b_pending_journal_clear();
        Ok(())
    })
}

/// `sift_scope_journal_alter` in Rust.
///
/// # Safety
/// `index` and `eb` must be valid.
pub unsafe fn sift_rs_scope_journal_alter(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        crate::guard::host_try(|eb| unsafe { super::host_b2::journal_alter_check(index, eb) })
    })
}
