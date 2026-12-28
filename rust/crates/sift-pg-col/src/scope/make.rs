use crate::host::agg::sift_rs_scope_hop_attrs;
use crate::pg_prim::sift_cpg_pfree;
use crate::{
    host::f2::sift_rs_f2b_group_journals_by_heap, host::f2::sift_rs_f2b_managed_journal_comment,
    host::f2::sift_rs_f2b_pending_journal_clear, host::f2::sift_rs_f2b_pending_journal_has,
    host::f2::sift_rs_f2b_pending_journal_list,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
const MANAGED_MEMO_N: usize = 8;
use crate::abi::consts::SIFT_JOURNAL_EMPTY;
#[derive(Copy, Clone, Default)]
struct ManagedMemoEntry {
    index: u32,
    gen_val: u64,
    managed: bool,
}
struct ManagedMemoState {
    entries: [ManagedMemoEntry; MANAGED_MEMO_N],
    slot: u32,
}
sift_pg_base::pg_backend_local! {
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
    let c_pair: bool = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_b2::journal_managed_precheck(u64::from(index), output, eb)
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
    let cc_comment: *mut c_char =
        sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
            super::ffi::sift_sc_comment(index, output, eb)
        })?;
    let managed = unsafe { sift_rs_f2b_managed_journal_comment(cc_comment) };
    if unsafe { super::ffi::sift_sc_memo_valid(2, gen_val) } {
        MANAGED_MEMO.with(|s| {
            let mut st = s.borrow_mut();
            let slot =
                crate::datum_cache::memo_slot(&mut st.slot, MANAGED_MEMO_N, c"managed_memo_ring");
            st.entries[slot] = ManagedMemoEntry {
                index,
                gen_val,
                managed,
            };
        });
    }
    Ok(managed)
}
pub unsafe fn sift_rs_scope_journal_managed(index: u32, out: *mut bool) -> Result<(), SiftError> {
    unsafe { *out = journal_managed_inner(index)? };
    Ok(())
}
fn journal_cand_rank(
    ioid: u32,
    open_idx: *mut sift_abi::HostRel,
    scope_key: i16,
) -> Result<c_int, SiftError> {
    if unsafe { crate::ks::sift_ks_binary_upgrade() } {
        return Ok(if journal_managed_inner(ioid)? { 2 } else { 0 });
    }
    let c_att: i64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_b2::journal_cand_rank(u64::from(ioid), open_idx, output, eb)
    })?;
    Ok(sift_scope_plan::scan_routing::journal_rank_score(
        c_att as i16,
        scope_key,
    ))
}
fn journal_index_inner(
    rel: *mut HostRel,
    member: i16,
    scope_key: i16,
    pair_btree: u32,
) -> Result<u32, SiftError> {
    let mut lc_oids = core::ptr::null_mut();
    let lc_count: u64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_b2::journal_rel_index_list(rel.cast(), &mut lc_oids, output, eb)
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
        let mut cc_predicate = core::ptr::null_mut();
        let mut cc_index = core::ptr::null_mut();
        let cc_valid: bool =
            sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                super::host_b2::journal_cand_check(super::host_b2::JournalCandCheckArgs {
                    arg_oid: u64::from(ioid),
                    arg_btree: u64::from(pair_btree),
                    arg_member: i64::from(member),
                    arg_key: i64::from(scope_key),
                    arg_pending: sift_rs_f2b_pending_journal_has(ioid),
                    arg_have_pred: have_pair_pred,
                    arg_pred: pair_pred,
                    out_loaded: &mut cc_loaded,
                    out_predicate: &mut cc_predicate,
                    out_index: &mut cc_index,
                    out_valid: output,
                    eb,
                })
            })?;
        have_pair_pred = cc_loaded;
        pair_pred = cc_predicate;
        let idx_rel = cc_index;
        if !cc_valid {
            continue;
        }
        let close_idx = |r: *mut c_void| -> Result<(), SiftError> {
            {
                unsafe { super::host_b2::journal_close(r.cast()) };
                Ok(())
            }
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
        let rank = journal_cand_rank(ioid, idx_rel.cast(), scope_key)?;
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
pub unsafe fn sift_rs_scope_journal_index(
    rel: *mut HostRel,
    member: i16,
    scope_key: i16,
    pair_btree: u32,
    out: *mut u32,
) -> Result<(), SiftError> {
    unsafe { *out = journal_index_inner(rel, member, scope_key, pair_btree)? };
    Ok(())
}
pub unsafe fn sift_rs_scope_hop_journal(
    rel: *mut HostRel,
    hop: c_int,
    a: i16,
    b: i16,
    btree: u32,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let (mut member, mut scope_key) = (0i16, 0i16);
                {
                    sift_rs_scope_hop_attrs(hop, a, b, &mut member, &mut scope_key)
                };
                *out = journal_index_inner(rel, member, scope_key, btree)?;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(eb, _f)
        }
    }
}
#[derive(Debug)]
pub struct SiftRsScopeJournalMakeArgs<'a0> {
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub rel: *mut HostRel,
    pub hop: c_int,
    pub member: i16,
    pub key: i16,
    pub btree: u32,
    pub make: c_int,
    pub out_oid: &'a0 mut u32,
}
pub unsafe fn sift_rs_scope_journal_make(
    SiftRsScopeJournalMakeArgs {
        spec,
        rel,
        hop,
        member,
        key,
        btree,
        make,
        out_oid,
    }: SiftRsScopeJournalMakeArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(super::host_b2::journal_make_lock_check(
            spec.cast_mut().cast(),
            rel.cast(),
            i64::from(member),
            i64::from(key)
        ))
    }?;
    let (a, b) = if hop == 2 {
        (key, member)
    } else {
        (member, key)
    };
    let existing = {
        let mut m = 0i16;
        let mut k = 0i16;
        sift_rs_scope_hop_attrs(hop, a, b, &mut m, &mut k);
        journal_index_inner(rel, m, k, btree)?
    };
    if existing != 0 {
        *out_oid = existing;
        return Ok(());
    }
    let bc_journal: u32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_b2::journal_make_build_and_finish(
            spec.cast_mut().cast(),
            rel.cast(),
            i64::from(member),
            i64::from(key),
            make == SIFT_JOURNAL_EMPTY,
            output,
            eb,
        )
    })?;
    *out_oid = bc_journal;
    Ok(())
}
pub unsafe fn sift_rs_scope_journal_drop_unused() -> Result<(), SiftError> {
    let mut sc_journals: *mut u32 = Default::default();
    let sc_count: i32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::ffi::sift_sc_managed_journals(&mut sc_journals, output, eb)
    })?;
    let ptr = sc_journals;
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
        unsafe { host_result!(super::host_b2::journal_drop_one(u64::from(index))) }?;
    }
    Ok(())
}
pub unsafe fn sift_rs_scope_journals_validate() -> Result<(), SiftError> {
    unsafe {
        let mut raw = ptr::null_mut();
        let mut n = 0u32;
        sift_rs_f2b_pending_journal_list(&mut raw, &mut n)?;
        if n == 0 {
            return Ok(());
        }
        let nu = n as usize;
        let raw_vec = core::slice::from_raw_parts(raw, nu).to_vec();
        sift_cpg_pfree(raw.cast());
        let mut heaps = vec![0u32; nu];
        for (i, &oid) in raw_vec.iter().enumerate() {
            let ic_heap: u32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                super::ffi::sift_sc_index_heap(oid, false, output, eb)
            })?;
            heaps[i] = ic_heap;
        }
        let mut sorted = vec![0u32; nu];
        let mut gheaps = vec![0u32; nu];
        let mut gstarts = vec![0u32; nu + 1];
        let ngroups = sift_rs_f2b_group_journals_by_heap(
            raw_vec.as_ptr(),
            heaps.as_ptr(),
            n,
            sorted.as_mut_ptr(),
            gheaps.as_mut_ptr(),
            gstarts.as_mut_ptr(),
        ) as usize;
        let mut limit = 0u32;
        for g in 0..ngroups {
            let s = gstarts[g] as usize;
            let e = gstarts[g + 1] as usize;
            host_result!(super::ffi::sift_sc_validate_group(
                gheaps[g],
                &mut limit,
                sorted[s..e].as_ptr(),
                (e - s) as i32
            ))?;
        }
        sift_pg_base::host_result!(super::ffi::sift_sc_validate_finish(
            limit,
            sorted.as_ptr(),
            sorted.len() as i32
        ))?;
        sift_rs_f2b_pending_journal_clear();
        Ok(())
    }
}
pub unsafe fn sift_rs_scope_journal_alter(index: *mut HostRel, eb: &mut SiftErrBuf) -> SiftStatus {
    {
        let _f = || unsafe { host_result!(super::host_b2::journal_alter_check(index.cast())) };
        unsafe { sift_pg_base::guard::run_ffi(eb, _f) }
    }
}
