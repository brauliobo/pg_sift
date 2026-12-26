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

use crate::scope::journal::sift_rs_scope_start;
use crate::{
    host::f2::sift_rs_f2b_btree_memo_get, host::f2::sift_rs_f2b_btree_memo_put,
    host::f2::sift_rs_f2b_find_dup_hop, host::f2::sift_rs_f2b_select_pair_btree,
    host::types::CPairBtreeCand,
};
use crate::{
    pg_prim::CpgCall, pg_prim::cpg_call, pg_prim::sift_cpg_pfree, pg_prim::sift_cpg_rel_oid,
};
use crate::{
    scope::make::sift_rs_scope_hop_journal, scope::make::sift_rs_scope_journal_drop_unused,
    scope::make::sift_rs_scope_journal_index, scope::make::sift_rs_scope_journal_make,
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

use crate::scope::host_a::sift_cpg_sd_op;

const OP_SPECS_META: i32 = 1;
const OP_CHECK_SCOPE_REL: i32 = 2;
const OP_OPEN_HOP: i32 = 3;
const OP_CHECK_READABLE_NOTICE: i32 = 4;
const OP_PAIR_BTREE_CANDS: i32 = 5;
const OP_PAIR_BTREE_ERR: i32 = 6;
const OP_FIND_RECORDED_BTREE: i32 = 7;
const OP_MEMO_PUT_PREP: i32 = 8;
const OP_TABLE_PAIRS_BTREE: i32 = 9;
const OP_NO_RECORDED_ERR: i32 = 10;
const OP_CHOOSE_ERR_OR_NOTICE: i32 = 11;
const OP_CHECK_PRED_AND_SAME_TYPE: i32 = 12;
const OP_RESOLVE_PRECHECK: i32 = 13;
const OP_KEYSTORE_NEEDS_AND_ENSURE: i32 = 14;
const OP_SYNC_EDGES: i32 = 15;
const OP_RECORD_LIMITS: i32 = 16;
const OP_ALTER_CHECK_MAJOR: i32 = 17;
const OP_COL_IS_TEXT: i32 = 18;
const OP_STAMP_KEY_OF: i32 = 19;
const OP_INIT_SCOPE_LEAF: i32 = 20;
const OP_SCOPE_KEPT_DATA: i32 = 21;
const OP_PAIRS_MULTISET_INDEX: i32 = 22;
const OP_LEG_PRED: i32 = 23;
const OP_TABLE_OPEN_CLOSE: i32 = 24;
const OP_DEF_INFO: i32 = 25;
const OP_INDEX_PLAN_COUNT: i32 = 26;
const OP_CHECK_DUP_HOP_ERR: i32 = 27;
const OP_CHECK_MAX_COLS_ERR: i32 = 28;
const OP_BTREE_UNIQUE: i32 = 29;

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
    let mut pc = CpgCall::default();
    cpg_call(sift_cpg_sd_op, OP_INDEX_PLAN_COUNT, &mut pc)?;
    let rel_oid = unsafe { sift_cpg_rel_oid(rel) };
    let cached = sift_rs_f2b_btree_memo_get(index_oid, rel_oid, member, key);
    if cached != 0 {
        return Ok(cached);
    }
    let mut fc = CpgCall::default();
    fc.u[0] = u64::from(index_oid);
    fc.p[0] = rel;
    fc.i[0] = i64::from(member);
    fc.i[1] = i64::from(key);
    cpg_call(sift_cpg_sd_op, OP_FIND_RECORDED_BTREE, &mut fc)?;
    let btree = fc.u[1] as u32;
    if btree == 0 {
        return Ok(0);
    }
    let mut mc = CpgCall::default();
    mc.u[0] = u64::from(index_oid);
    mc.u[1] = u64::from(btree);
    cpg_call(sift_cpg_sd_op, OP_MEMO_PUT_PREP, &mut mc)?;
    sift_rs_f2b_btree_memo_put(
        btree_memo_slot(),
        index_oid,
        mc.u[2] as u32,
        mc.u[3] as u32,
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
    let mut cc = CpgCall::default();
    cc.p[0] = rel;
    cc.p[1] = spec.cast_mut();
    cc.i[0] = i64::from(path);
    cc.i[1] = i64::from(member);
    cc.i[2] = i64::from(key);
    cpg_call(sift_cpg_sd_op, OP_PAIR_BTREE_CANDS, &mut cc)?;
    let cands_ptr = cc.p[2].cast::<CPairBtreeCand>().cast_const();
    let n = cc.u[0] as u32;
    let want_named = cc.b[0];
    let mut chosen = 0u32;
    let rc = unsafe { sift_rs_f2b_select_pair_btree(cands_ptr, n, want_named, &mut chosen) };
    if !cands_ptr.is_null() {
        unsafe { sift_cpg_pfree(cands_ptr.cast_mut().cast()) };
    }
    if rc == 0 {
        return Ok(chosen);
    }
    let mut ec = CpgCall::default();
    ec.p[0] = spec.cast_mut();
    ec.i[0] = i64::from(path);
    ec.i[1] = i64::from(rc);
    cpg_call(sift_cpg_sd_op, OP_PAIR_BTREE_ERR, &mut ec)?;
    Ok(0)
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
    let mut mc = CpgCall::default();
    mc.p[0] = index;
    cpg_call(sift_cpg_sd_op, OP_SPECS_META, &mut mc)?;
    if !mc.b[0] {
        *rel_out = ptr::null_mut();
        if path != 0 {
            return Ok(0);
        }
        let mut tc = CpgCall::default();
        tc.p[0] = heap;
        tc.p[1] = spec.cast_mut();
        cpg_call(sift_cpg_sd_op, OP_TABLE_PAIRS_BTREE, &mut tc)?;
        *rel_out = tc.p[2];
        *a_out = tc.i[0] as i16;
        *b_out = tc.i[1] as i16;
        return Ok(tc.u[0] as u32);
    }
    if path == 0 {
        let mut rc = CpgCall::default();
        rc.p[0] = heap;
        rc.p[1] = index;
        rc.p[2] = spec.cast_mut();
        cpg_call(sift_cpg_sd_op, OP_CHECK_SCOPE_REL, &mut rc)?;
        *rel_out = rc.p[3];
        *a_out = rc.i[0] as i16;
        *b_out = rc.i[1] as i16;
    } else {
        let mut hc = CpgCall::default();
        hc.p[0] = heap;
        hc.p[1] = spec.cast_mut();
        hc.i[0] = i64::from(path);
        cpg_call(sift_cpg_sd_op, OP_OPEN_HOP, &mut hc)?;
        *rel_out = hc.p[2];
        *a_out = hc.i[1] as i16;
        *b_out = hc.i[2] as i16;
    }
    let idx_oid = unsafe { sift_cpg_rel_oid(index) };
    let bt = recorded_btree(idx_oid, *rel_out, *a_out, *b_out)?;
    if bt == 0 {
        let mut ec = CpgCall::default();
        ec.p[0] = index;
        ec.p[1] = spec.cast_mut();
        ec.i[0] = i64::from(path);
        cpg_call(sift_cpg_sd_op, OP_NO_RECORDED_ERR, &mut ec)?;
    }
    Ok(bt)
}

/// `sift_scope_relation_index` and `sift_scope_hop_index` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_path_index(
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_resolve(
    heap: *mut c_void,
    index: *mut c_void,
    sticky: bool,
    make: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut pc = CpgCall::default();
        pc.p[0] = heap;
        pc.p[1] = index;
        pc.b[0] = sticky;
        cpg_call(sift_cpg_sd_op, OP_RESOLVE_PRECHECK, &mut pc)?;
        let nscopes = pc.i[0] as usize;
        let owner = pc.u[0] as u32;
        let is_col = pc.b[1];
        let mut keep: Vec<u32> = Vec::new();
        let mut needs: Vec<JournalNeed> = Vec::new();
        let mut opened: Vec<*mut c_void> = Vec::new();
        let mut ks_list: *mut c_void = ptr::null_mut();
        let work_res = (|| -> Result<(), SiftError> {
            for i in 0..nscopes {
                let mut mc = CpgCall::default();
                mc.p[0] = index;
                mc.i[0] = i as i64;
                cpg_call(sift_cpg_sd_op, OP_SPECS_META, &mut mc)?;
                let spec = mc.p[1];
                let joined = mc.b[1];
                let npath: usize = if joined { 3 } else { 1 };
                let mut rels = [ptr::null_mut(); 3];
                let mut atts = [[0i16; 2]; 3];
                let mut btrees = [0u32; 3];
                let mut rc0 = CpgCall::default();
                rc0.p[0] = heap;
                rc0.p[1] = index;
                rc0.p[2] = spec;
                cpg_call(sift_cpg_sd_op, OP_CHECK_SCOPE_REL, &mut rc0)?;
                rels[0] = rc0.p[3];
                atts[0] = [rc0.i[0] as i16, rc0.i[1] as i16];
                opened.push(rels[0]);
                for h in 1..npath {
                    let mut hc = CpgCall::default();
                    hc.p[0] = heap;
                    hc.p[1] = spec;
                    hc.i[0] = h as i64;
                    cpg_call(sift_cpg_sd_op, OP_OPEN_HOP, &mut hc)?;
                    rels[h] = hc.p[2];
                    atts[h] = [hc.i[1] as i16, hc.i[2] as i16];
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
                        let mut dc = CpgCall::default();
                        dc.p[0] = spec;
                        dc.i[0] = i64::from(dup);
                        cpg_call(sift_cpg_sd_op, OP_CHECK_DUP_HOP_ERR, &mut dc)?;
                    }
                    let mut tc = CpgCall::default();
                    tc.p[0] = spec;
                    tc.p[1] = rels[0];
                    tc.p[2] = rels[1];
                    tc.p[3] = rels[2];
                    tc.i[0] = i64::from(atts[0][0]);
                    tc.i[1] = i64::from(atts[0][1]);
                    tc.i[2] = i64::from(atts[1][0]);
                    tc.i[3] = i64::from(atts[1][1]);
                    tc.i[4] = i64::from(atts[2][0]);
                    tc.i[5] = i64::from(atts[2][1]);
                    tc.b[0] = true;
                    cpg_call(sift_cpg_sd_op, OP_CHECK_PRED_AND_SAME_TYPE, &mut tc)?;
                }
                if !sticky {
                    for h in 0..npath {
                        let mut rn = CpgCall::default();
                        rn.p[0] = spec;
                        rn.p[1] = rels[h];
                        rn.i[0] = h as i64;
                        rn.i[1] = i64::from(atts[h][0]);
                        rn.i[2] = i64::from(atts[h][1]);
                        cpg_call(sift_cpg_sd_op, OP_CHECK_READABLE_NOTICE, &mut rn)?;
                    }
                }
                for h in 0..npath {
                    let rec = recorded_btree(owner, rels[h], atts[h][0], atts[h][1])?;
                    let mut bt = rec;
                    let mut nc = CpgCall::default();
                    nc.p[0] = spec;
                    nc.i[0] = h as i64;
                    let has_named = {
                        let mut sc = CpgCall::default();
                        sc.p[0] = index;
                        sc.p[2] = spec;
                        sc.i[0] = i as i64;
                        sc.i[1] = h as i64;
                        cpg_call(sift_cpg_sd_op, OP_SPECS_META, &mut sc)?;
                        sc.b[2]
                    };
                    if bt != 0 && has_named {
                        let named_bt =
                            pair_index(rels[h], spec, h as c_int, atts[h][0], atts[h][1])?;
                        if named_bt != bt {
                            nc.u[0] = u64::from(bt);
                            nc.i[1] = 1;
                            cpg_call(sift_cpg_sd_op, OP_CHOOSE_ERR_OR_NOTICE, &mut nc)?;
                        }
                    }
                    if bt == 0 {
                        bt = pair_index(rels[h], spec, h as c_int, atts[h][0], atts[h][1])?;
                        if bt == 0 {
                            nc.i[1] = 2;
                            cpg_call(sift_cpg_sd_op, OP_CHOOSE_ERR_OR_NOTICE, &mut nc)?;
                        }
                    }
                    if !sticky || rec == 0 {
                        nc.p[1] = rels[h];
                        nc.u[0] = u64::from(bt);
                        nc.i[1] = 0;
                        cpg_call(sift_cpg_sd_op, OP_CHOOSE_ERR_OR_NOTICE, &mut nc)?;
                    }
                    btrees[h] = bt;
                    if !sticky {
                        let mut pr = CpgCall::default();
                        pr.p[0] = spec;
                        pr.p[1] = rels[h];
                        pr.u[0] = u64::from(bt);
                        pr.b[0] = false;
                        cpg_call(sift_cpg_sd_op, OP_CHECK_PRED_AND_SAME_TYPE, &mut pr)?;
                    }
                    push_unique(&mut keep, bt);
                }
                let mut kc = CpgCall::default();
                kc.p[0] = ks_list;
                kc.p[1] = rels[0];
                kc.i[0] = i64::from(atts[0][0]);
                kc.i[1] = i64::from(atts[0][1]);
                kc.b[0] = false;
                cpg_call(sift_cpg_sd_op, OP_KEYSTORE_NEEDS_AND_ENSURE, &mut kc)?;
                ks_list = kc.p[0];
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
            let mut kc = CpgCall::default();
            kc.p[0] = ks_list;
            kc.p[1] = index;
            kc.b[0] = true;
            cpg_call(sift_cpg_sd_op, OP_KEYSTORE_NEEDS_AND_ENSURE, &mut kc)?;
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
            let mut tc = CpgCall::default();
            tc.p[0] = r;
            tc.b[0] = false;
            let _ = cpg_call(sift_cpg_sd_op, OP_TABLE_OPEN_CLOSE, &mut tc);
        }
        work_res?;
        let mut sc = CpgCall::default();
        sc.p[0] = index;
        sc.p[1] = keep.as_ptr().cast_mut().cast();
        sc.u[0] = keep.len() as u64;
        cpg_call(sift_cpg_sd_op, OP_SYNC_EDGES, &mut sc)?;
        if nscopes > 0 && !sticky && is_col {
            let mut lc = CpgCall::default();
            lc.p[0] = index;
            cpg_call(sift_cpg_sd_op, OP_RECORD_LIMITS, &mut lc)?;
        }
        Ok(())
    })
}

/// `sift_scope_alter` in Rust.
///
/// # Safety
/// `heap`, `index`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_alter(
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
            let mut c = CpgCall::default();
            c.p[0] = index;
            cpg_call(sift_cpg_sd_op, OP_ALTER_CHECK_MAJOR, &mut c)?;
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_time_leaf(
    defs: *const c_void,
    n: c_int,
    out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut found = -1;
        for id in 0..n {
            let mut c = CpgCall::default();
            c.p[0] = defs.cast_mut();
            c.i[0] = i64::from(id);
            cpg_call(sift_cpg_sd_op, OP_DEF_INFO, &mut c)?;
            let parent = c.i[1] as c_int;
            let lane = c.i[2] as c_int;
            let flags = c.u[0] as u16;
            let ty = c.i[3] as u8;
            if parent < 0
                && lane == 0
                && (flags & SIFT_COLD_DERIVED) == 0
                && (ty == SIFT_COLT_DATE
                    || ty == SIFT_COLT_TIMESTAMP
                    || ty == SIFT_COLT_TIMESTAMPTZ)
            {
                found = id;
                break;
            }
        }
        unsafe { *out = found };
        Ok(())
    })
}

fn specs_count(index: *mut c_void) -> Result<c_int, SiftError> {
    let mut mc = CpgCall::default();
    mc.p[0] = index;
    mc.i[0] = -1;
    cpg_call(sift_cpg_sd_op, OP_SPECS_META, &mut mc)?;
    Ok(mc.i[0] as c_int)
}

/// `sift_scope_coded` in Rust.
///
/// # Safety
/// `index`, `out`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_coded(
    index: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let n = specs_count(index)? as usize;
        let mut coded = false;
        for c in 0..n {
            let mut tc = CpgCall::default();
            tc.p[0] = index;
            tc.i[0] = c as i64;
            cpg_call(sift_cpg_sd_op, OP_COL_IS_TEXT, &mut tc)?;
            if tc.b[0] || tc.b[1] {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_stamp_key_of(
    index: *mut c_void,
    ord: c_int,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = index;
        c.i[0] = i64::from(ord);
        cpg_call(sift_cpg_sd_op, OP_STAMP_KEY_OF, &mut c)?;
        unsafe { *out = c.b[0] };
        Ok(())
    })
}

/// `sift_scope_stamp_key` in Rust.
///
/// # Safety
/// `index`, `out`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_stamp_key(
    index: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let n = specs_count(index)?;
        let mut any = false;
        for ord in 0..n {
            let mut c = CpgCall::default();
            c.p[0] = index;
            c.i[0] = i64::from(ord);
            cpg_call(sift_cpg_sd_op, OP_STAMP_KEY_OF, &mut c)?;
            if c.b[0] {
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
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_leaves(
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
            let mut ec = CpgCall::default();
            ec.i[0] = i64::from(lim);
            cpg_call(sift_cpg_sd_op, OP_CHECK_MAX_COLS_ERR, &mut ec)?;
        }
        let first = n_in;
        let mut n = n_in;
        for c in 0..nsp {
            let mut ic = CpgCall::default();
            ic.p[0] = index;
            ic.p[1] = defs;
            ic.i[0] = i64::from(c);
            ic.i[1] = i64::from(n);
            cpg_call(sift_cpg_sd_op, OP_INIT_SCOPE_LEAF, &mut ic)?;
            unsafe { *leaf.add(c as usize) = n };
            n += 1;
        }
        unsafe { *nscope_out = nsp };
        let mut time = -1;
        crate::guard::host_try(|heb| unsafe {
            sift_rs_scope_time_leaf(defs, first, &mut time, heb)
        })?;
        for c in 0..(nsp as usize) {
            let mut kc = CpgCall::default();
            kc.p[0] = index;
            kc.i[0] = c as i64;
            cpg_call(sift_cpg_sd_op, OP_SCOPE_KEPT_DATA, &mut kc)?;
            let row = unsafe { kept_flat.add(c * SIFT_COL_MAX_COLS) };
            if !kc.b[0] {
                for id in 0..(n as usize) {
                    unsafe { *row.add(id) = true };
                }
            } else {
                let natt = kc.u[0] as usize;
                let att_ptr = kc.p[1].cast::<i16>();
                let mut atts: HashSet<i16> = HashSet::new();
                if natt > 0 && !att_ptr.is_null() {
                    for k in 0..natt {
                        atts.insert(unsafe { *att_ptr.add(k) });
                    }
                    unsafe { sift_cpg_pfree(att_ptr.cast()) };
                }
                let own = unsafe { *leaf.add(c) };
                for id in 0..n {
                    let mut dc = CpgCall::default();
                    dc.p[0] = defs;
                    dc.i[0] = i64::from(id);
                    cpg_call(sift_cpg_sd_op, OP_DEF_INFO, &mut dc)?;
                    let flags = dc.u[0] as u16;
                    let attno = dc.i[4] as i16;
                    let keep = if (flags & SIFT_COLD_SCOPE) != 0 {
                        id == own
                    } else {
                        id == time || atts.contains(&attno)
                    };
                    unsafe { *row.add(id as usize) = keep };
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_pairs_multiset(
    index: *mut c_void,
    spec: *const c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut mc = CpgCall::default();
        mc.p[0] = index;
        mc.p[2] = spec.cast_mut();
        mc.i[0] = -2;
        cpg_call(sift_cpg_sd_op, OP_SPECS_META, &mut mc)?;
        if mc.b[1] {
            unsafe { *out = false };
            return Ok(());
        }
        if !mc.b[0] {
            let mut tc = CpgCall::default();
            tc.p[0] = index;
            tc.p[1] = spec.cast_mut();
            cpg_call(sift_cpg_sd_op, OP_TABLE_PAIRS_BTREE, &mut tc)?;
            if !tc.p[2].is_null() {
                let mut cc = CpgCall::default();
                cc.p[0] = tc.p[2];
                cc.b[0] = false;
                cpg_call(sift_cpg_sd_op, OP_TABLE_OPEN_CLOSE, &mut cc)?;
            }
            unsafe { *out = tc.u[0] == 0 };
            return Ok(());
        }
        let mut pc = CpgCall::default();
        pc.p[0] = index;
        pc.p[1] = spec.cast_mut();
        cpg_call(sift_cpg_sd_op, OP_PAIRS_MULTISET_INDEX, &mut pc)?;
        let rel = pc.p[2];
        let a = pc.i[0] as i16;
        let b = pc.i[1] as i16;
        let bt = recorded_btree(unsafe { sift_cpg_rel_oid(index) }, rel, a, b);
        let mut cc = CpgCall::default();
        cc.p[0] = rel;
        cc.b[0] = false;
        let cr = cpg_call(sift_cpg_sd_op, OP_TABLE_OPEN_CLOSE, &mut cc);
        let bt = bt?;
        cr?;
        let mut uniq = false;
        if bt != 0 {
            let mut uc = CpgCall::default();
            uc.u[0] = u64::from(bt);
            cpg_call(sift_cpg_sd_op, OP_BTREE_UNIQUE, &mut uc)?;
            uniq = uc.b[0];
        }
        unsafe { *out = bt == 0 || !uniq };
        Ok(())
    })
}

/// `sift_scope_legs_find` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_legs_find(
    index: *mut c_void,
    scope: c_int,
    legs: *mut SiftScopeLegC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut mc = CpgCall::default();
        mc.p[0] = index;
        mc.i[0] = i64::from(scope);
        cpg_call(sift_cpg_sd_op, OP_SPECS_META, &mut mc)?;
        let is_idx = mc.b[0];
        let joined = mc.b[1];
        let spec = mc.p[1];
        let fact_oid = mc.u[0] as u32;
        let mut oc = CpgCall::default();
        oc.u[0] = u64::from(fact_oid);
        oc.b[0] = true;
        cpg_call(sift_cpg_sd_op, OP_TABLE_OPEN_CLOSE, &mut oc)?;
        let heap = oc.p[0];
        let close_rel = |r: *mut c_void| -> Result<(), SiftError> {
            let mut cc = CpgCall::default();
            cc.p[0] = r;
            cc.b[0] = false;
            cpg_call(sift_cpg_sd_op, OP_TABLE_OPEN_CLOSE, &mut cc)
        };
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
            let mut pc0 = CpgCall::default();
            pc0.u[0] = u64::from(bt0);
            cpg_call(sift_cpg_sd_op, OP_LEG_PRED, &mut pc0)?;
            l0.pred = pc0.p[0];
            l0.via_rel = 0;
            close_rel(rel)?;
            if !joined {
                return Ok(1);
            }
            let l1 = unsafe { &mut *legs.add(1) };
            let mut rel1 = ptr::null_mut();
            let mut via = ptr::null_mut();
            let bt1 = path_index(heap, index, spec, 1, &mut rel1, &mut l1.member, &mut l1.key)?;
            l1.btree = bt1;
            l1.rel = unsafe { sift_cpg_rel_oid(rel1) };
            let mut pc1 = CpgCall::default();
            pc1.u[0] = u64::from(bt1);
            cpg_call(sift_cpg_sd_op, OP_LEG_PRED, &mut pc1)?;
            l1.pred = pc1.p[0];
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
            let mut pc2 = CpgCall::default();
            pc2.u[0] = u64::from(bt2);
            cpg_call(sift_cpg_sd_op, OP_LEG_PRED, &mut pc2)?;
            l1.via_pred = pc2.p[0];
            close_rel(rel1)?;
            close_rel(via)?;
            Ok(2)
        })();
        let cr = close_rel(heap);
        let n = work?;
        cr?;
        unsafe { *out_n = n };
        Ok(())
    })
}

const _: usize = core::mem::size_of::<*const c_char>();
