//! Rust orchestration for scope journal creation, managed-journal memo, validation,
//! cleanup, candidate ranking, and alter guards (`col_scope_make.c`).

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2b_scope_ffi::scope_state_extra_ffi::{
    sift_rs_f2b_group_journals_by_heap, sift_rs_f2b_managed_journal_comment,
    sift_rs_f2b_pending_journal_clear, sift_rs_f2b_pending_journal_has,
    sift_rs_f2b_pending_journal_list,
};
use crate::r3_ajsp_ffi::col_scope_guard::{sift_rs_scope_hop_attrs, sift_rs_scope_journal_rank};
use crate::r3_col_ffi::pg_prim::{CpgCall, cpg_call, sift_cpg_pfree};

const MANAGED_MEMO_N: usize = 8;
const SIFT_JOURNAL_EMPTY: c_int = 2;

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

unsafe extern "C" {
    fn sift_cpg_sm_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
}

const OP_MANAGED_PRECHECK: i32 = 1;
const OP_CATMEMO_BEGIN: i32 = 2;
const OP_CATMEMO_VALID: i32 = 3;
const OP_GET_COMMENT: i32 = 4;
const OP_MAKE_LOCK_CHECK: i32 = 5;
const OP_MAKE_BUILD_AND_FINISH: i32 = 6;
const OP_DROP_SCAN_MADE: i32 = 7;
const OP_DROP_ONE: i32 = 8;
const OP_INDEX_GET_REL: i32 = 9;
const OP_VALIDATE_GROUP: i32 = 10;
const OP_VALIDATE_FINISH: i32 = 11;
const OP_REL_INDEX_LIST: i32 = 12;
const OP_JOURNAL_CAND_CHECK: i32 = 13;
const OP_JOURNAL_CAND_RANK: i32 = 14;
const OP_JOURNAL_CLOSE: i32 = 15;
const OP_IS_BINARY_UPGRADE: i32 = 16;
const OP_ALTER_CHECK: i32 = 17;

fn sm_is_binary_upgrade() -> Result<bool, SiftError> {
    let mut c = CpgCall::default();
    cpg_call(sift_cpg_sm_op, OP_IS_BINARY_UPGRADE, &mut c)?;
    Ok(c.b[0])
}

fn journal_managed_inner(index: u32) -> Result<bool, SiftError> {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(index);
    cpg_call(sift_cpg_sm_op, OP_MANAGED_PRECHECK, &mut c)?;
    if !c.b[0] {
        return Ok(false);
    }
    let mut bc = CpgCall::default();
    cpg_call(sift_cpg_sm_op, OP_CATMEMO_BEGIN, &mut bc)?;
    let gen_val = bc.u[0];
    if let Some(m) = MANAGED_MEMO.with(|s| {
        s.borrow()
            .entries
            .iter()
            .find(|e| e.index == index && e.gen_val == gen_val)
            .map(|e| e.managed)
    }) {
        return Ok(m);
    }
    let mut cc = CpgCall::default();
    cc.u[0] = u64::from(index);
    cpg_call(sift_cpg_sm_op, OP_GET_COMMENT, &mut cc)?;
    let managed = unsafe { sift_rs_f2b_managed_journal_comment(cc.p[0].cast::<c_char>()) };
    let mut vc = CpgCall::default();
    vc.u[0] = gen_val;
    cpg_call(sift_cpg_sm_op, OP_CATMEMO_VALID, &mut vc)?;
    if vc.b[0] {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_journal_managed(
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
    if sm_is_binary_upgrade()? {
        return Ok(if journal_managed_inner(ioid)? { 2 } else { 0 });
    }
    let mut c = CpgCall::default();
    c.u[0] = u64::from(ioid);
    c.p[0] = open_idx;
    cpg_call(sift_cpg_sm_op, OP_JOURNAL_CAND_RANK, &mut c)?;
    Ok(sift_rs_scope_journal_rank(c.i[0] as i16, scope_key))
}

fn journal_index_inner(
    rel: *mut c_void,
    member: i16,
    scope_key: i16,
    pair_btree: u32,
) -> Result<u32, SiftError> {
    let mut lc = CpgCall::default();
    lc.p[0] = rel;
    cpg_call(sift_cpg_sm_op, OP_REL_INDEX_LIST, &mut lc)?;
    let oids_ptr = lc.p[1].cast::<u32>();
    let n = lc.u[0] as usize;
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
        let mut cc = CpgCall::default();
        cc.u[0] = u64::from(ioid);
        cc.u[1] = u64::from(pair_btree);
        cc.i[0] = i64::from(member);
        cc.i[1] = i64::from(scope_key);
        cc.b[0] = sift_rs_f2b_pending_journal_has(ioid);
        cc.b[1] = have_pair_pred;
        cc.p[0] = pair_pred;
        cpg_call(sift_cpg_sm_op, OP_JOURNAL_CAND_CHECK, &mut cc)?;
        have_pair_pred = cc.b[1];
        pair_pred = cc.p[0];
        let idx_rel = cc.p[1];
        if !cc.b[2] {
            continue;
        }
        let close_idx = |r: *mut c_void| -> Result<(), SiftError> {
            let mut cl = CpgCall::default();
            cl.p[0] = r;
            cpg_call(sift_cpg_sm_op, OP_JOURNAL_CLOSE, &mut cl)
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_journal_index(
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_hop_journal(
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
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_journal_make(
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
        let mut lc = CpgCall::default();
        lc.p[0] = spec.cast_mut();
        lc.p[1] = rel;
        lc.i[0] = i64::from(member);
        lc.i[1] = i64::from(key);
        cpg_call(sift_cpg_sm_op, OP_MAKE_LOCK_CHECK, &mut lc)?;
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
        let mut bc = CpgCall::default();
        bc.p[0] = spec.cast_mut();
        bc.p[1] = rel;
        bc.i[0] = i64::from(member);
        bc.i[1] = i64::from(key);
        bc.b[0] = make == SIFT_JOURNAL_EMPTY;
        cpg_call(sift_cpg_sm_op, OP_MAKE_BUILD_AND_FINISH, &mut bc)?;
        unsafe { *out_oid = bc.u[0] as u32 };
        Ok(())
    })
}

/// `sift_scope_journal_drop_unused` in Rust.
///
/// # Safety
/// `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_journal_drop_unused(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut sc = CpgCall::default();
        cpg_call(sift_cpg_sm_op, OP_DROP_SCAN_MADE, &mut sc)?;
        let ptr = sc.p[0].cast::<u32>();
        let n = sc.u[0] as usize;
        let made: Vec<u32> = if n > 0 && !ptr.is_null() {
            unsafe { core::slice::from_raw_parts(ptr, n) }.to_vec()
        } else {
            Vec::new()
        };
        if !ptr.is_null() {
            unsafe { sift_cpg_pfree(ptr.cast()) };
        }
        for index in made {
            let mut dc = CpgCall::default();
            dc.u[0] = u64::from(index);
            cpg_call(sift_cpg_sm_op, OP_DROP_ONE, &mut dc)?;
        }
        Ok(())
    })
}

/// `sift_scope_journals_validate` in Rust.
///
/// # Safety
/// `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_journals_validate(eb: *mut SiftErrBuf) -> SiftStatus {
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
            let mut ic = CpgCall::default();
            ic.u[0] = u64::from(oid);
            cpg_call(sift_cpg_sm_op, OP_INDEX_GET_REL, &mut ic)?;
            heaps[i] = ic.u[1] as u32;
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
            let mut vc = CpgCall::default();
            vc.u[0] = u64::from(gheaps[g]);
            vc.p[0] = sorted[s..e].as_ptr().cast_mut().cast();
            vc.u[1] = (e - s) as u64;
            vc.u[2] = u64::from(limit);
            cpg_call(sift_cpg_sm_op, OP_VALIDATE_GROUP, &mut vc)?;
            limit = vc.u[2] as u32;
        }
        let mut fc = CpgCall::default();
        fc.u[0] = u64::from(limit);
        fc.p[0] = sorted.as_ptr().cast_mut().cast();
        fc.u[1] = sorted.len() as u64;
        cpg_call(sift_cpg_sm_op, OP_VALIDATE_FINISH, &mut fc)?;
        sift_rs_f2b_pending_journal_clear();
        Ok(())
    })
}

/// `sift_scope_journal_alter` in Rust.
///
/// # Safety
/// `index` and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_journal_alter(
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = index;
        cpg_call(sift_cpg_sm_op, OP_ALTER_CHECK, &mut c)
    })
}
