//! Rust orchestration for scope declaration validation, btree selection/memoization,
//! dependency edge reconciliation, leaf construction, and leg discovery (`col_scope_decl.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_SCOPE, SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::host::f2::{
    sift_rs_f2b_btree_memo_get, sift_rs_f2b_btree_memo_put, sift_rs_f2b_find_dup_hop,
    sift_rs_f2b_select_pair_btree,
};
use crate::host::types::CPairBtreeCand;
use crate::pg_prim::{sift_cpg_pfree, sift_cpg_rel_oid};
use crate::scope::journal::sift_rs_scope_start;
use crate::scope::make::{
    sift_rs_scope_hop_journal, sift_rs_scope_journal_drop_unused, sift_rs_scope_journal_index,
    sift_rs_scope_journal_make,
};

const BTREE_MEMO_N: u32 = 8;
pub use crate::abi::consts::SIFT_COL_MAX_COLS;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_JOURNAL_DEFER;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_JOURNAL_PLAIN;

/// C-ABI mirror of `SiftScopeLeg` (`src/col/scope/scope.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeLegC {
    pub rel: u32,
    pub member: i16,
    pub key: i16,
    pub btree: u32,
    pub _pad0: u32,
    pub pred: *mut c_void,
    pub via_rel: u32,
    pub via_join: i16,
    pub via_member: i16,
    pub via_btree: u32,
    pub _pad1: u32,
    pub via_pred: *mut c_void,
}

use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, sift_cpg_table_close, sift_cpg_table_open,
};
use sift_pg_core::abi::SiftColDef;

fn leg_predicate(btree: u32) -> Result<*mut c_void, SiftError> {
    let mut pred = ptr::null_mut();
    crate::guard::host_try(|eb| unsafe { super::ffi::sift_sc_predicate(btree, &mut pred, eb) })?;
    Ok(pred)
}

fn time_leaf(defs: &[SiftColDef]) -> c_int {
    defs.iter()
        .position(|d| {
            d.parent < 0
                && d.lane == 0
                && d.flags & SIFT_COLD_DERIVED == 0
                && matches!(
                    d.col_type,
                    SIFT_COLT_DATE | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ
                )
        })
        .map_or(-1, |id| id as c_int)
}

fn btree_memo_slot() -> u32 {
    use core::cell::Cell;
    thread_local! {
        static RING: Cell<u32> = const { Cell::new(0) };
    }
    RING.with(|r| {
        let v = r.get();
        r.set(v.wrapping_add(1));
        v % BTREE_MEMO_N
    })
}

fn recorded_btree(
    index_oid: u32,
    rel: *mut c_void,
    member: i16,
    key: i16,
) -> Result<u32, SiftError> {
    unsafe { super::ffi::sift_sc_count_btree() };
    let rel_oid = unsafe { sift_cpg_rel_oid(rel) };
    let cached = sift_rs_f2b_btree_memo_get(index_oid, rel_oid, member, key);
    if cached != 0 {
        return Ok(cached);
    }
    let mut fc_btree: u64 = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::host_a2::find_recorded_btree(
            rel,
            u64::from(index_oid),
            i64::from(member),
            i64::from(key),
            &mut fc_btree,
            eb,
        )
    })?;
    let btree = fc_btree as u32;
    if btree == 0 {
        return Ok(0);
    }
    let mut mc_index_hash: u32 = Default::default();
    let mut mc_btree_hash: u32 = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::ffi::sift_sc_memo_hashes(
            index_oid,
            btree,
            &mut mc_index_hash,
            &mut mc_btree_hash,
            eb,
        )
    })?;
    sift_rs_f2b_btree_memo_put(
        btree_memo_slot(),
        index_oid,
        mc_index_hash,
        mc_btree_hash,
        rel_oid,
        member,
        key,
        btree,
    );
    Ok(btree)
}

fn pair_index(
    rel: *mut c_void,
    spec: *const c_void,
    path: c_int,
    member: i16,
    key: i16,
) -> Result<u32, SiftError> {
    let mut cc_candidates: *mut c_void = Default::default();
    let mut cc_count: u64 = Default::default();
    let mut cc_named: bool = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::host_a2::pair_btree_cands(
            rel,
            spec.cast_mut(),
            i64::from(path),
            i64::from(member),
            i64::from(key),
            &mut cc_candidates,
            &mut cc_count,
            &mut cc_named,
            eb,
        )
    })?;
    let cands_ptr = cc_candidates.cast::<CPairBtreeCand>().cast_const();
    let n = cc_count as u32;
    let want_named = cc_named;
    let mut chosen = 0u32;
    let rc = unsafe { sift_rs_f2b_select_pair_btree(cands_ptr, n, want_named, &mut chosen) };
    if !cands_ptr.is_null() {
        unsafe { sift_cpg_pfree(cands_ptr.cast_mut().cast()) };
    }
    if rc == 0 {
        return Ok(chosen);
    }
    crate::guard::host_try(|eb| unsafe {
        super::host_a2::pair_btree_err(spec.cast_mut(), i64::from(path), i64::from(rc), eb)
    })?;
    Ok(0)
}

fn open_path(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    path: i32,
) -> Result<(*mut c_void, [i16; 2]), SiftError> {
    let (mut rel, mut a, mut b) = (ptr::null_mut(), 0, 0);
    crate::guard::host_try(|eb| unsafe {
        if path == 0 {
            super::declaration::scope_relation_rs(heap, index, spec, &mut rel, &mut a, &mut b, eb)
        } else {
            match super::declaration::open_table_and_cols(heap, spec, i64::from(path), eb) {
                Ok(cols) => {
                    (rel, a, b) = cols;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        }
    })?;
    Ok((rel, [a, b]))
}

fn path_index(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    path: c_int,
    rel_out: &mut *mut c_void,
    a_out: &mut i16,
    b_out: &mut i16,
) -> Result<u32, SiftError> {
    let mc_has_heap = unsafe { crate::am::relation_access::cm_rel_info(index) }.heap_oid != 0;
    if !mc_has_heap {
        *rel_out = ptr::null_mut();
        if path != 0 {
            return Ok(0);
        }
        let mut tc_relation: *mut c_void = Default::default();
        let mut tc_a: i64 = Default::default();
        let mut tc_b: i64 = Default::default();
        let mut tc_btree: u64 = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::host_a2::table_pairs_btree(
                heap,
                spec.cast_mut(),
                &mut tc_relation,
                &mut tc_a,
                &mut tc_b,
                &mut tc_btree,
                eb,
            )
        })?;
        *rel_out = tc_relation;
        *a_out = tc_a as i16;
        *b_out = tc_b as i16;
        return Ok(tc_btree as u32);
    }
    let (rel, [a, b]) = open_path(heap, index, spec, path)?;
    *rel_out = rel;
    *a_out = a;
    *b_out = b;
    let idx_oid = unsafe { sift_cpg_rel_oid(index) };
    let bt = recorded_btree(idx_oid, *rel_out, *a_out, *b_out)?;
    if bt == 0 {
        crate::guard::host_try(|eb| unsafe {
            super::host_a2::no_recorded_err(index, spec.cast_mut(), i64::from(path), eb)
        })?;
    }
    Ok(bt)
}

/// `sift_scope_relation_index` and `sift_scope_hop_index` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scope_path_index(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    path: c_int,
    rel_out: *mut *mut c_void,
    a_out: *mut i16,
    b_out: *mut i16,
    bt_out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut rel = ptr::null_mut();
        let mut a = 0i16;
        let mut b = 0i16;
        let bt = path_index(heap, index, spec, path, &mut rel, &mut a, &mut b)?;
        unsafe {
            *rel_out = rel;
            *a_out = a;
            *b_out = b;
            *bt_out = bt;
        }
        Ok(())
    })
}

struct JournalNeed {
    spec: *const c_void,
    rel: *mut c_void,
    rel_oid: u32,
    hop: c_int,
    member: i16,
    key: i16,
    btree: u32,
}

fn push_unique(v: &mut Vec<u32>, oid: u32) {
    if oid != 0 && !v.contains(&oid) {
        v.push(oid);
    }
}

/// `sift_scope_resolve` in Rust.
///
/// # Safety
/// `heap`, `index`, and `eb` must be valid.
pub unsafe fn sift_rs_scope_resolve(
    heap: *mut c_void,
    index: *mut c_void,
    sticky: bool,
    make: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut pc_count: i64 = Default::default();
        let mut pc_owner: u64 = Default::default();
        let mut pc_columnar: bool = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::host_a3::resolve_precheck(
                heap,
                index,
                sticky,
                &mut pc_count,
                &mut pc_owner,
                &mut pc_columnar,
                eb,
            )
        })?;
        let nscopes = pc_count as usize;
        let owner = pc_owner as u32;
        let is_col = pc_columnar;
        let mut keep: Vec<u32> = Vec::new();
        let mut needs: Vec<JournalNeed> = Vec::new();
        let mut opened: Vec<*mut c_void> = Vec::new();
        let mut ks_list: *mut c_void = ptr::null_mut();
        let work_res = (|| -> Result<(), SiftError> {
            for i in 0..nscopes {
                let (spec, joined) = spec_at(index, i as i32)?;
                let npath: usize = if joined { 3 } else { 1 };
                let mut rels = [ptr::null_mut(); 3];
                let mut atts = [[0i16; 2]; 3];
                let mut btrees = [0u32; 3];
                for h in 0..npath {
                    (rels[h], atts[h]) = open_path(heap, index, spec, h as i32)?;
                    opened.push(rels[h]);
                }
                if npath == 3 {
                    let dup = sift_rs_f2b_find_dup_hop(
                        unsafe { sift_cpg_rel_oid(rels[0]) },
                        atts[0][0],
                        atts[0][1],
                        unsafe { sift_cpg_rel_oid(rels[1]) },
                        atts[1][0],
                        atts[1][1],
                        unsafe { sift_cpg_rel_oid(rels[2]) },
                        atts[2][0],
                        atts[2][1],
                    );
                    if dup >= 0 {
                        crate::guard::host_try(|eb| unsafe {
                            super::host_a3::check_dup_hop_err(spec, i64::from(dup), eb)
                        })?;
                    }
                    crate::guard::host_try(|eb| unsafe {
                        super::host_a2::check_join_types(spec, &rels, &atts, eb)
                    })?;
                }
                if !sticky {
                    for h in 0..npath {
                        crate::guard::host_try(|eb| unsafe {
                            super::host_a2::check_readable_notice(
                                spec,
                                rels[h],
                                h as i64,
                                i64::from(atts[h][0]),
                                i64::from(atts[h][1]),
                                eb,
                            )
                        })?;
                    }
                }
                for h in 0..npath {
                    let rec = recorded_btree(owner, rels[h], atts[h][0], atts[h][1])?;
                    let mut bt = rec;
                    let has_named = !unsafe { super::declaration::read_spec(spec, h as i64) }
                        .index_name
                        .is_null();
                    if bt != 0 && has_named {
                        let named_bt =
                            pair_index(rels[h], spec, h as c_int, atts[h][0], atts[h][1])?;
                        if named_bt != bt {
                            crate::guard::host_try(|eb| unsafe {
                                super::host_a2::choose_err_or_notice(
                                    spec,
                                    h as i64,
                                    ptr::null_mut(),
                                    u64::from(bt),
                                    1,
                                    eb,
                                )
                            })?;
                        }
                    }
                    if bt == 0 {
                        bt = pair_index(rels[h], spec, h as c_int, atts[h][0], atts[h][1])?;
                        if bt == 0 {
                            crate::guard::host_try(|eb| unsafe {
                                super::host_a2::choose_err_or_notice(
                                    spec,
                                    h as i64,
                                    ptr::null_mut(),
                                    0,
                                    2,
                                    eb,
                                )
                            })?;
                        }
                    }
                    if !sticky || rec == 0 {
                        crate::guard::host_try(|eb| unsafe {
                            super::host_a2::choose_err_or_notice(
                                spec,
                                h as i64,
                                rels[h],
                                u64::from(bt),
                                0,
                                eb,
                            )
                        })?;
                    }
                    btrees[h] = bt;
                    if !sticky {
                        crate::guard::host_try(|eb| unsafe {
                            super::host_a2::check_predicate(spec, rels[h], bt, eb)
                        })?;
                    }
                    push_unique(&mut keep, bt);
                }
                crate::guard::host_try(|eb| unsafe {
                    super::ffi::sift_sc_needs(
                        ks_list,
                        rels[0],
                        atts[0][0],
                        atts[0][1],
                        &mut ks_list,
                        eb,
                    )
                })?;
                for h in 0..npath {
                    let mut joid = 0u32;
                    crate::guard::host_try(|heb| unsafe {
                        if joined {
                            sift_rs_scope_hop_journal(
                                rels[h], h as c_int, atts[h][0], atts[h][1], btrees[h], &mut joid,
                                heb,
                            )
                        } else {
                            sift_rs_scope_journal_index(
                                rels[h], atts[h][0], atts[h][1], btrees[h], &mut joid, heb,
                            )
                        }
                    })?;
                    if joid != 0 {
                        push_unique(&mut keep, joid);
                    } else {
                        needs.push(JournalNeed {
                            spec,
                            rel: rels[h],
                            rel_oid: unsafe { sift_cpg_rel_oid(rels[h]) },
                            hop: h as c_int,
                            member: atts[h][usize::from(h == 2)],
                            key: atts[h][usize::from(h != 2)],
                            btree: btrees[h],
                        });
                    }
                }
            }
            crate::guard::host_try(|eb| unsafe { super::ffi::sift_sc_ensure(ks_list, index, eb) })?;
            if make != SIFT_JOURNAL_DEFER {
                needs.sort_by_key(|n| n.rel_oid);
                for n in &needs {
                    let mut joid = 0u32;
                    crate::guard::host_try(|heb| unsafe {
                        sift_rs_scope_journal_make(
                            n.spec, n.rel, n.hop, n.member, n.key, n.btree, make, &mut joid, heb,
                        )
                    })?;
                    push_unique(&mut keep, joid);
                }
            }
            Ok(())
        })();
        for r in opened {
            unsafe { sift_cpg_table_close(r, NO_LOCK) };
        }
        work_res?;
        crate::guard::host_try(|eb| unsafe {
            super::host_a3::sync_edges(
                index,
                keep.as_ptr().cast_mut().cast(),
                keep.len() as u64,
                eb,
            )
        })?;
        if nscopes > 0 && !sticky && is_col {
            crate::guard::host_try(|eb| unsafe { super::host_a3::record_limits(index, eb) })?;
        }
        Ok(())
    })
}

/// `sift_scope_alter` in Rust.
///
/// # Safety
/// `heap`, `index`, and `eb` must be valid.
pub unsafe fn sift_rs_scope_alter(
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut has_stamp = false;
        crate::guard::host_try(|heb| unsafe {
            sift_rs_scope_stamp_key(index, &mut has_stamp, heb)
        })?;
        if has_stamp {
            crate::guard::host_try(|eb| unsafe { super::host_a3::alter_check_major(index, eb) })?;
        }
        crate::guard::host_try(|heb| unsafe {
            sift_rs_scope_resolve(heap, index, true, SIFT_JOURNAL_PLAIN, heb)
        })?;
        crate::guard::host_try(|heb| unsafe { sift_rs_scope_journal_drop_unused(heb) })?;
        crate::guard::host_try(|heb| unsafe { sift_rs_scope_start(index, false, heb) })
    })
}

/// `sift_scope_time_leaf` in Rust.
///
/// # Safety
/// `defs` must have `n` elements.
pub unsafe fn sift_rs_scope_time_leaf(
    defs: *const c_void,
    n: c_int,
    out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let cols = unsafe { crate::guard::opt_slice(defs.cast::<SiftColDef>(), n.max(0) as usize) };
        unsafe { *out = time_leaf(cols) };
        Ok(())
    })
}

pub(super) fn specs_count(index: *mut c_void) -> Result<c_int, SiftError> {
    let mut n = 0;
    crate::guard::host_try(|eb| unsafe {
        super::ffi::sift_sc_spec(index, -1, &mut n, &mut ptr::null_mut(), eb)
    })?;
    Ok(n)
}

fn spec_at(index: *mut c_void, scope: i32) -> Result<(*mut c_void, bool), SiftError> {
    let mut spec = ptr::null_mut();
    crate::guard::host_try(|eb| unsafe {
        super::ffi::sift_sc_spec(index, scope, &mut 0, &mut spec, eb)
    })?;
    let joined = !spec.is_null() && unsafe { super::declaration::read_spec(spec, 0) }.has_joined;
    Ok((spec, joined))
}

/// `sift_scope_coded` in Rust.
///
/// # Safety
/// `index`, `out`, and `eb` must be valid.
pub unsafe fn sift_rs_scope_coded(
    index: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let n = specs_count(index)? as usize;
        let mut coded = false;
        for c in 0..n {
            let mut tc_key_text: bool = Default::default();
            let mut tc_member_text: bool = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::host_a3::scope_text_columns(
                    index,
                    c as i64,
                    &mut tc_key_text,
                    &mut tc_member_text,
                    eb,
                )
            })?;
            if tc_key_text || tc_member_text {
                coded = true;
                break;
            }
        }
        unsafe { *out = coded };
        Ok(())
    })
}

/// `sift_scope_stamp_key_of` in Rust.
///
/// # Safety
/// `index`, `out`, and `eb` must be valid.
pub unsafe fn sift_rs_scope_stamp_key_of(
    index: *mut c_void,
    ord: c_int,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut c_stamp: bool = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::host_a3::stamp_key_of(index, i64::from(ord), &mut c_stamp, eb)
        })?;
        unsafe { *out = c_stamp };
        Ok(())
    })
}

/// `sift_scope_stamp_key` in Rust.
///
/// # Safety
/// `index`, `out`, and `eb` must be valid.
pub unsafe fn sift_rs_scope_stamp_key(
    index: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let n = specs_count(index)?;
        let mut any = false;
        for ord in 0..n {
            let mut c_stamp: bool = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::host_a3::stamp_key_of(index, i64::from(ord), &mut c_stamp, eb)
            })?;
            if c_stamp {
                any = true;
                break;
            }
        }
        unsafe { *out = any };
        Ok(())
    })
}

/// `sift_scope_leaves` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scope_leaves(
    index: *mut c_void,
    defs: *mut c_void,
    n_in: c_int,
    max: c_int,
    leaf: *mut c_int,
    nscope_out: *mut c_int,
    kept_flat: *mut bool,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *nscope_out = 0 };
        let nsp = specs_count(index)?;
        let lim = max.min(SIFT_COL_MAX_COLS as c_int);
        if nsp > 0 && n_in + nsp > lim {
            crate::guard::host_try(|eb| unsafe {
                super::host_a3::check_max_cols_err(i64::from(lim), eb)
            })?;
        }
        let first = n_in;
        let mut n = n_in;
        for c in 0..nsp {
            crate::guard::host_try(|eb| unsafe {
                super::host_a3::init_scope_leaf(index, defs, i64::from(c), i64::from(n), eb)
            })?;
            unsafe { *leaf.add(c as usize) = n };
            n += 1;
        }
        unsafe { *nscope_out = nsp };
        let cols = unsafe { crate::guard::opt_slice(defs.cast::<SiftColDef>(), n as usize) };
        let time = time_leaf(&cols[..first as usize]);
        for c in 0..(nsp as usize) {
            let mut kc_has_cols: bool = Default::default();
            let mut kc_attrs: *mut c_void = Default::default();
            let mut kc_count: u64 = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::host_a3::scope_kept_data(
                    index,
                    c as i64,
                    &mut kc_has_cols,
                    &mut kc_attrs,
                    &mut kc_count,
                    eb,
                )
            })?;
            let row = unsafe {
                core::slice::from_raw_parts_mut(kept_flat.add(c * SIFT_COL_MAX_COLS), cols.len())
            };
            if !kc_has_cols {
                row.fill(true);
            } else {
                let natt = kc_count as usize;
                let att_ptr = kc_attrs.cast::<i16>();
                let mut atts: HashSet<i16> = HashSet::new();
                if natt > 0 && !att_ptr.is_null() {
                    for k in 0..natt {
                        atts.insert(unsafe { *att_ptr.add(k) });
                    }
                    unsafe { sift_cpg_pfree(att_ptr.cast()) };
                }
                let own = unsafe { *leaf.add(c) };
                for (id, (keep, col)) in row.iter_mut().zip(cols).enumerate() {
                    *keep = if col.flags & SIFT_COLD_SCOPE != 0 {
                        id as c_int == own
                    } else {
                        id as c_int == time || atts.contains(&col.attno)
                    };
                }
            }
        }
        unsafe { *out_n = n };
        Ok(())
    })
}

/// `sift_scope_pairs_multiset` in Rust.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_scope_pairs_multiset(
    index: *mut c_void,
    spec: *const c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mc_has_heap = unsafe { crate::am::relation_access::cm_rel_info(index) }.heap_oid != 0;
        let mc_joined = unsafe { super::declaration::read_spec(spec, 0) }.has_joined;
        if mc_joined {
            unsafe { *out = false };
            return Ok(());
        }
        if !mc_has_heap {
            let mut tc_relation: *mut c_void = Default::default();
            let mut tc_btree: u64 = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::host_a2::table_pairs_btree(
                    index,
                    spec.cast_mut(),
                    &mut tc_relation,
                    &mut Default::default(),
                    &mut Default::default(),
                    &mut tc_btree,
                    eb,
                )
            })?;
            if !tc_relation.is_null() {
                unsafe { sift_cpg_table_close(tc_relation, NO_LOCK) };
            }
            unsafe { *out = tc_btree == 0 };
            return Ok(());
        }
        let mut pc_relation: *mut c_void = Default::default();
        let mut pc_member: i64 = Default::default();
        let mut pc_key: i64 = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::host_a3::pairs_multiset_index(
                index,
                spec.cast_mut(),
                &mut pc_relation,
                &mut pc_member,
                &mut pc_key,
                eb,
            )
        })?;
        let rel = pc_relation;
        let a = pc_member as i16;
        let b = pc_key as i16;
        let bt = recorded_btree(unsafe { sift_cpg_rel_oid(index) }, rel, a, b);
        unsafe { sift_cpg_table_close(rel, NO_LOCK) };
        let bt = bt?;
        let mut uniq = false;
        if bt != 0 {
            let mut uc_unique: bool = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::host_a3::btree_unique(u64::from(bt), &mut uc_unique, eb)
            })?;
            uniq = uc_unique;
        }
        unsafe { *out = bt == 0 || !uniq };
        Ok(())
    })
}

/// `sift_scope_legs_find` in Rust.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_scope_legs_find(
    index: *mut c_void,
    scope: c_int,
    legs: *mut SiftScopeLegC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let (spec, joined) = spec_at(index, scope)?;
        let is_idx = unsafe { crate::am::relation_access::cm_rel_info(index) }.heap_oid != 0;
        let fact_oid = unsafe { super::tramps::sift_scope_fact_oid(index) };
        let mut heap = ptr::null_mut();
        crate::guard::host_try(|err| unsafe {
            sift_cpg_table_open(fact_oid, ACCESS_SHARE_LOCK, &mut heap, err)
        })?;
        let work = (|| -> Result<c_int, SiftError> {
            if !is_idx && joined {
                return Ok(0);
            }
            let l0 = unsafe { &mut *legs };
            let mut rel = ptr::null_mut();
            let bt0 = path_index(heap, index, spec, 0, &mut rel, &mut l0.member, &mut l0.key)?;
            l0.btree = bt0;
            if bt0 == 0 {
                return Ok(0);
            }
            l0.rel = unsafe { sift_cpg_rel_oid(rel) };
            l0.pred = leg_predicate(bt0)?;
            l0.via_rel = 0;
            unsafe { sift_cpg_table_close(rel, NO_LOCK) };
            if !joined {
                return Ok(1);
            }
            let l1 = unsafe { &mut *legs.add(1) };
            let mut rel1 = ptr::null_mut();
            let mut via = ptr::null_mut();
            let bt1 = path_index(heap, index, spec, 1, &mut rel1, &mut l1.member, &mut l1.key)?;
            l1.btree = bt1;
            l1.rel = unsafe { sift_cpg_rel_oid(rel1) };
            l1.pred = leg_predicate(bt1)?;
            let bt2 = path_index(
                heap,
                index,
                spec,
                2,
                &mut via,
                &mut l1.via_join,
                &mut l1.via_member,
            )?;
            l1.via_btree = bt2;
            l1.via_rel = unsafe { sift_cpg_rel_oid(via) };
            l1.via_pred = leg_predicate(bt2)?;
            unsafe { sift_cpg_table_close(rel1, NO_LOCK) };
            unsafe { sift_cpg_table_close(via, NO_LOCK) };
            Ok(2)
        })();
        unsafe { sift_cpg_table_close(heap, NO_LOCK) };
        let n = work?;
        unsafe { *out_n = n };
        Ok(())
    })
}

const _: usize = core::mem::size_of::<*const c_char>();
