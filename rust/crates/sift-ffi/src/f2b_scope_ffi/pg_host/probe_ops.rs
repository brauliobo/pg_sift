//! Rust orchestration replacing ALL probing, caching, batching, two-hop
//! spooling, table/index conditional locking, covering-index search, and
//! journal probing loops from `f2_scope_pg_w5b_leaf.c` & `f2_scope_pg_v3_leaf.c`.

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_check_interrupts, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeMemberKeyC, SiftScopePairMapC};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::flip7_core_root::cache_slot::{SiftCachePin, sift_pin_cache_unpin};
use crate::planner_ir_ffi::pl_cte_leaf::{
    p_bms_free, p_bms_members, p_list_free, p_list_len, p_list_nth_oid,
};

use super::super::cfg_structs::{CScopeCfgFull, CScopeSpec};
use super::super::scope_structs::CScopeParts;
use super::super::spool::ScopeSpool;
use super::super::twohop_rt::CMemberRead;
use super::leaves_a::{
    sift_pg_f2_gate, sift_pg_phase_visit_w5b, sift_pg_rel_oid, sift_pg_w4_index_close_nolock,
    sift_pg_w4_rel_close_nolock, sift_pg_w4_table_close_nolock, sift_pg_w5a_snap_is_mvcc,
    sift_pg_w5b_rel_is_scope_am, sift_pg_w6b_index_close_share,
};
use super::leaves_b::{sift_pg_w5b_rel_index, sift_pg_w6b_index_open_share};
use super::{F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_err_a, pg_q, pg_q_p};

#[repr(C)]
pub(crate) struct ScopeRelFull {
    pub schema: *mut c_char,
    pub name: *mut c_char,
    pub a: *mut c_char,
    pub b: *mut c_char,
    pub index_name: *mut c_char,
}

#[repr(C)]
pub(crate) struct ScopeSpecFull {
    pub key_name: *mut c_char,
    pub fk: *mut c_char,
    pub rel: ScopeRelFull,
    pub joined: *const ScopeRelFull,
    pub via: *const ScopeRelFull,
    pub cols: *mut c_void,
    pub max_multiplicity: f64,
    pub text: *mut c_char,
}

#[repr(C)]
pub(super) struct ScopeSpecsPrefix {
    pub(super) n: i32,
    pub(super) _pad: i32,
    pub(super) s: [*const ScopeSpecFull; 4],
}

#[repr(C)]
pub(super) struct ListLookupDeclPrefix {
    pub(super) list_path: *mut c_char,
    pub(super) fk: *mut c_char,
    pub(super) schema: [*mut c_char; 2],
    pub(super) relation: [*mut c_char; 2],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct AttrMeta {
    pub(super) attnum: i16,
    pub(super) typid: u32,
    pub(super) collation: u32,
    pub(super) byval: bool,
    pub(super) len: i16,
    pub(super) align: i8,
}

#[repr(C)]
pub(super) struct JournalCtx {
    pub(super) pred: [*mut c_void; 2],
    pub(super) att_a: i16,
    pub(super) att_b: i16,
    pub(super) ma: *mut c_void,
    pub(super) mb: *mut c_void,
    pub(super) filter: *const i64,
    pub(super) nfilter: u32,
    pub(super) reverse: bool,
    pub(super) out: *mut ScopeSpool,
    pub(super) visits: u64,
}

pub(super) struct ProberState {
    pub(super) scan: [u64; 10], // SiftIxScan (80 bytes)
    pub(super) rel: *mut c_void,
    pub(super) ix: *mut c_void,
    pub(super) snap: *mut c_void,
    pub(super) a: AttrMeta,
    pub(super) b: AttrMeta,
    pub(super) ma: *mut c_void,
    pub(super) mb: *mut c_void,
    pub(super) cacheable: bool,
    pub(super) sk: [u64; 9], // ScanKeyData (72 bytes)
    pub(super) collected: Vec<i64>,
    pub(super) visits: u64,
}

pub(super) unsafe fn rel_attr_meta(rel: *mut c_void, attnum: i16) -> AttrMeta {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 16;
    a.p[0] = rel;
    a.i[0] = i64::from(attnum);
    let _ = unsafe { pg_q(20, &mut a) };
    AttrMeta {
        attnum,
        typid: a.u[1] as u32,
        collation: a.u[2] as u32,
        byval: a.u[3] != 0,
        len: a.i[1] as i16,
        align: a.i[2] as i8,
    }
}

/* ---- BMS to Bloom & Delta Chain Overlap ---- */

pub(crate) unsafe fn sift_pg_w5b_bms_to_bloom(attrs: *mut c_void) -> u64 {
    let mut bloom = 0u64;
    for bit in p_bms_members(attrs as usize as u64) {
        let mut a = F2ScopeArgs::default();
        a.u[0] = 7;
        a.i[0] = i64::from(bit);
        bloom |= unsafe { pg_q(29, &mut a) };
    }
    p_bms_free(attrs as usize as u64);
    bloom
}

/// Callback invoked from `sift_manifest_walk_partitions` (`f2_scope_pg_a.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_delta_overlap_cb(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    arg: *mut c_void,
) -> bool {
    let bloom = unsafe { *arg.cast::<u64>() };
    let mut chain: crate::r3_tbl2_ffi::cd_compact::CSiftColDeltaChain =
        unsafe { core::mem::zeroed() };
    let mut ok = false;
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            host_try_copy(
                || {
                    let mut prune: crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaPrune =
                        core::mem::zeroed();
                    prune.attnum_bloom = bloom;
                    ok = crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_read_captured_chain(
                        rel,
                        entry.cast(),
                        tail.cast(),
                        version,
                        &prune,
                        (&raw mut chain).cast(),
                    );
                },
                eb,
            )
        });
    }
    if !ok {
        return false;
    }
    let mut overlaps = false;
    for i in 0..chain.npages.max(0) {
        if overlaps {
            break;
        }
        let mut a = F2ScopeArgs::default();
        a.u[0] = 7;
        a.p[0] = (&raw const chain).cast_mut().cast();
        a.i[0] = i64::from(i);
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| pg_b(20, &mut a, eb));
        }
        overlaps = (a.u[2] & bloom) != 0;
    }
    unsafe {
        crate::r3_f2_fm_ffi::col_delta_core::chain::sift_col_delta_chain_free(
            (&raw mut chain).cast(),
        );
    }
    overlaps
}

pub(crate) unsafe fn sift_pg_w5b_deltas_clear_ex(
    rel: *mut c_void,
    version: u64,
    mut bloom: u64,
    gated: bool,
    clear_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if gated {
        let st = unsafe { sift_pg_f2_gate(7, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.u[1] = 1;
    a.u[3] = version;
    a.p[0] = rel;
    a.p[2] = (&raw mut bloom).cast();
    let st = unsafe { pg_a(30, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *clear_out = a.u[4] == 0 };
    }
    st
}

/* ---- Scope / Derived Conditional Table & Index Locking ---- */

pub(super) unsafe fn lock_nowait_push(
    oid: u32,
    locks: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut a = F2ScopeArgs::default();
    a.u[1] = u64::from(oid);
    let st = unsafe { pg_b(1, &mut a, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if a.u[2] == 0 {
        return Ok(false);
    }
    let mut la = F2ScopeArgs::default();
    la.u[0] = 2;
    la.p[0] = locks.cast();
    la.u[1] = u64::from(oid);
    let st2 = unsafe { pg_b(3, &mut la, err) };
    if st2 != SiftStatus::Ok {
        let mut ua = F2ScopeArgs::default();
        ua.u[0] = 2;
        ua.u[1] = u64::from(oid);
        let _ = unsafe { pg_q(32, &mut ua) };
        return Err(st2);
    }
    Ok(true)
}

pub(super) unsafe fn lock_inputs_vec(
    mut tables: Vec<u32>,
    mut indexes: Vec<u32>,
    locks: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    tables.sort_unstable();
    tables.dedup();
    for &oid in &tables {
        if !unsafe { lock_nowait_push(oid, locks, err)? } {
            return Ok(false);
        }
        let mut oa = F2ScopeArgs::default();
        oa.u[0] = 4;
        oa.u[1] = u64::from(oid);
        let st = unsafe { pg_b(0, &mut oa, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let rel = oa.p[0];
        if rel.is_null() {
            return Ok(false);
        }
        let mut la = F2ScopeArgs::default();
        la.u[0] = 6;
        la.p[0] = rel;
        let st2 = unsafe { pg_b(1, &mut la, err) };
        if st2 != SiftStatus::Ok {
            unsafe { sift_pg_w4_rel_close_nolock(rel) };
            return Err(st2);
        }
        let children = la.p[1];
        let nc = p_list_len(children as usize as u64);
        for i in 0..nc {
            let ix = p_list_nth_oid(children as usize as u64, i);
            let mut da = F2ScopeArgs::default();
            da.u[0] = 4;
            da.u[1] = u64::from(ix);
            let st3 = unsafe { pg_b(1, &mut da, err) };
            if st3 != SiftStatus::Ok {
                p_list_free(children as usize as u64);
                unsafe { sift_pg_w4_rel_close_nolock(rel) };
                return Err(st3);
            }
            if da.u[2] == 0 {
                indexes.push(ix);
            }
        }
        p_list_free(children as usize as u64);
        unsafe { sift_pg_w4_rel_close_nolock(rel) };
    }
    indexes.sort_unstable();
    for &oid in &indexes {
        if !unsafe { lock_nowait_push(oid, locks, err)? } {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) unsafe fn push_input_table(
    tables: &mut Vec<u32>,
    fact: u32,
    schema: *const c_char,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.u[1] = u64::from(fact);
    a.p[0] = schema.cast_mut().cast();
    a.p[1] = name.cast_mut().cast();
    let st = unsafe { pg_b(1, &mut a, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let oid = a.u[2] as u32;
    if oid != 0 && !tables.contains(&oid) {
        tables.push(oid);
    }
    Ok(())
}

pub(super) unsafe fn lock_scope_tables_inner(
    rel: *mut c_void,
    ord: i32,
    locks: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let specs = unsafe { pg_q_p(20, 23, rel) as usize as *const ScopeSpecsPrefix };
    if specs.is_null() || ord >= unsafe { (*specs).n } {
        return Ok(true);
    }
    let s = unsafe { &*(*specs).s[ord as usize] };
    let mut fa = F2ScopeArgs::default();
    fa.u[0] = 7;
    fa.p[0] = rel;
    let st = unsafe { pg_b(0, &mut fa, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let fact = fa.u[1] as u32;
    let mut tables = vec![fact];
    unsafe { push_input_table(&mut tables, fact, s.rel.schema, s.rel.name, err)? };
    if !s.joined.is_null() {
        let j = unsafe { &*s.joined };
        unsafe { push_input_table(&mut tables, fact, j.schema, j.name, err)? };
    }
    if !s.via.is_null() {
        let v = unsafe { &*s.via };
        unsafe { push_input_table(&mut tables, fact, v.schema, v.name, err)? };
    }
    unsafe { lock_inputs_vec(tables, Vec::new(), locks, err) }
}

pub(crate) unsafe fn sift_pg_w5b_scope_tables_lock_nowait(
    rel: *mut c_void,
    ord: i32,
    locks: *mut *mut c_void,
    locked_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { lock_scope_tables_inner(rel, ord, locks, err) } {
        Ok(ok) => {
            unsafe { *locked_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_pg_w5b_derived_lock_inputs(
    heap: *mut c_void,
    index: *mut c_void,
    locks: *mut *mut c_void,
    locked_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { sift_pg_w5b_rel_is_scope_am(index) } {
        return unsafe { sift_pg_w5b_scope_tables_lock_nowait(index, 0, locks, locked_out, err) };
    }
    let fact = unsafe { sift_pg_rel_oid(heap) };
    let mut ba = F2ScopeArgs::default();
    ba.u[0] = 3;
    ba.p[0] = heap;
    ba.u[1] = u64::from(unsafe { sift_pg_rel_oid(index) });
    let st = unsafe { pg_b(1, &mut ba, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let base = ba.u[2] as u32;
    let mut tables = Vec::new();
    let mut indexes = Vec::new();
    if base != 0 && base != fact {
        indexes.push(base);
    }
    let mut ca = F2ScopeArgs::default();
    ca.u[0] = 7;
    let st_c = unsafe { pg_b(1, &mut ca, err) };
    if st_c != SiftStatus::Ok {
        return st_c;
    }
    let preagg_am = ca.u[2] as u32;
    let mut ra = F2ScopeArgs::default();
    ra.u[0] = 2;
    ra.u[1] = u64::from(unsafe { sift_pg_rel_oid(index) });
    let st_r = unsafe { pg_b(1, &mut ra, err) };
    if st_r != SiftStatus::Ok {
        return st_r;
    }
    if ra.u[2] as u32 == preagg_am {
        let mut la = F2ScopeArgs::default();
        la.u[0] = 5;
        la.p[0] = index;
        let st_l = unsafe { pg_b(1, &mut la, err) };
        if st_l != SiftStatus::Ok {
            return st_l;
        }
        if !la.p[1].is_null() {
            let d = unsafe { &*la.p[1].cast::<ListLookupDeclPrefix>() };
            if let Err(e) =
                unsafe { push_input_table(&mut tables, fact, d.schema[0], d.relation[0], err) }
            {
                return e;
            }
            if let Err(e) =
                unsafe { push_input_table(&mut tables, fact, d.schema[1], d.relation[1], err) }
            {
                return e;
            }
        }
    }
    match unsafe { lock_inputs_vec(tables, indexes, locks, err) } {
        Ok(ok) => {
            unsafe { *locked_out = ok };
            SiftStatus::Ok
        }
        Err(st_e) => st_e,
    }
}

pub(crate) unsafe fn sift_pg_w5b_scope_tables_unlock(locks: *mut c_void) {
    let n = p_list_len(locks as usize as u64);
    for i in 0..n {
        let oid = p_list_nth_oid(locks as usize as u64, i);
        let mut a = F2ScopeArgs::default();
        a.u[0] = 2;
        a.u[1] = u64::from(oid);
        let _ = unsafe { pg_q(32, &mut a) };
    }
    p_list_free(locks as usize as u64);
}

/* ---- Pair Types / Keymap Open / Build Pairs Leads / Covering Key Index ---- */

pub(crate) unsafe fn sift_pg_w5b_check_pair_types(
    rel: *mut c_void,
    member: i16,
    key: i16,
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let tm = unsafe { rel_attr_meta(rel, member) }.typid;
    let tk = unsafe { rel_attr_meta(rel, key) }.typid;
    if !unsafe { super::leaves_a::sift_pg_w4_pair_types(tm, tk) } {
        return unsafe { pg_err_a(10, what.cast(), ptr::null(), 0, 0, 0, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_key_map_open_rel(
    heap: *mut c_void,
    ix: *mut c_void,
    spec: *const c_void,
    write: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sub = if heap == ix { 13 } else { 12 };
    unsafe {
        super::pg_open_keymap_rel(sub, heap, ix, spec, true, write, out, ptr::null_mut(), err)
    }
}

pub(crate) unsafe fn sift_pg_build_pairs_leads(
    heap: *mut c_void,
    ix: *mut c_void,
    sc_ptr: *const c_void,
    leads_out: *mut bool,
    reltuples_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *leads_out = false;
        *reltuples_out = 0.0;
    }
    let sc = unsafe { &*sc_ptr.cast::<CScopeCfgFull>() };
    let (rel, bix, m, k) = match unsafe { open_pair_rel_and_bt(heap, ix, sc.spec, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let spec_full = unsafe { &*sc.spec.cast::<ScopeSpecFull>() };
    let mem_map = unsafe { super::super::mem_replace::sift_f2s_mem_map(sc.mem.cast()) };
    let tm = unsafe { rel_attr_meta(rel, m) }.typid;
    let mut ka = F2ScopeArgs::default();
    ka.u[0] = 14;
    ka.p[0] = bix;
    let _ = unsafe { pg_q(20, &mut ka) };
    let ind0 = unsafe { *ka.p[1].cast::<i16>() };
    let mut rta = F2ScopeArgs::default();
    rta.u[0] = 15;
    rta.p[0] = rel;
    let _ = unsafe { pg_q(20, &mut rta) };
    unsafe {
        *leads_out = spec_full.joined.is_null()
            && mem_map.is_null()
            && super::super::pairs_probe_ffi::sift_f2s_int_type(tm)
            && ind0 == m;
        *reltuples_out = f64::from_bits(rta.u[2]);
        sift_pg_w4_index_close_nolock(bix);
        sift_pg_w4_table_close_nolock(rel);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w5b_key_index(
    rel: *mut c_void,
    btree: u32,
    key_att: i16,
    cover_att: i16,
    ix_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let key = unsafe { rel_attr_meta(rel, key_att) };
    let mut def: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_w6b_index_open_share(btree, &mut def, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut sk = [0u64; 9];
    let mut ska = F2ScopeArgs::default();
    ska.u[0] = 4;
    ska.p[0] = sk.as_mut_ptr().cast();
    ska.i[0] = 1;
    ska.u[1] = u64::from(key.typid);
    ska.u[2] = u64::from(key.collation);
    let st_sk = unsafe { pg_b(38, &mut ska, err) };
    if st_sk != SiftStatus::Ok {
        unsafe { sift_pg_w6b_index_close_share(def) };
        return st_sk;
    }
    let mut fna = F2ScopeArgs::default();
    fna.u[0] = 12;
    fna.p[0] = sk.as_ptr().cast_mut().cast();
    let _ = unsafe { pg_b(38, &mut fna, err) };
    let eq_oid = fna.u[1] as u32;

    let check_leads = |ix: *mut c_void, err: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
        let mut a = F2ScopeArgs::default();
        a.u[0] = 8;
        a.p[0] = ix;
        a.i[0] = i64::from(key.attnum);
        a.u[1] = u64::from(key.collation);
        a.u[2] = u64::from(eq_oid);
        let st = unsafe { pg_b(38, &mut a, err) };
        if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(a.u[4] != 0)
        }
    };
    let covers = |ix: *mut c_void, err: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
        if cover_att == 0 {
            return Ok(true);
        }
        let mut a1 = F2ScopeArgs::default();
        a1.u[0] = 10;
        a1.p[0] = ix;
        a1.i[0] = i64::from(key.attnum);
        let st1 = unsafe { pg_b(38, &mut a1, err) };
        if st1 != SiftStatus::Ok {
            return Err(st1);
        }
        if a1.i[1] <= 0 {
            return Ok(false);
        }
        let mut a2 = F2ScopeArgs::default();
        a2.u[0] = 10;
        a2.p[0] = ix;
        a2.i[0] = i64::from(cover_att);
        let st2 = unsafe { pg_b(38, &mut a2, err) };
        if st2 != SiftStatus::Ok {
            Err(st2)
        } else {
            Ok(a2.i[1] > 0)
        }
    };

    let mut found: *mut c_void = ptr::null_mut();
    let mut best: *mut c_void = ptr::null_mut();
    match check_leads(def, err) {
        Ok(true) => match covers(def, err) {
            Ok(true) => best = def,
            Ok(false) => found = def,
            Err(e) => {
                unsafe { sift_pg_w6b_index_close_share(def) };
                return e;
            }
        },
        Ok(false) => {}
        Err(e) => {
            unsafe { sift_pg_w6b_index_close_share(def) };
            return e;
        }
    }
    if best.is_null() {
        let mut la = F2ScopeArgs::default();
        la.u[0] = 6;
        la.p[0] = rel;
        let st_l = unsafe { pg_b(1, &mut la, err) };
        if st_l != SiftStatus::Ok {
            unsafe { sift_pg_w6b_index_close_share(def) };
            return st_l;
        }
        let oids = la.p[1];
        let n = p_list_len(oids as usize as u64);
        for i in 0..n {
            let oid = p_list_nth_oid(oids as usize as u64, i);
            if oid == btree {
                continue;
            }
            let mut ix: *mut c_void = ptr::null_mut();
            let st_o = unsafe { sift_pg_w6b_index_open_share(oid, &mut ix, err) };
            if st_o != SiftStatus::Ok {
                p_list_free(oids as usize as u64);
                if !found.is_null() && found != def {
                    unsafe { sift_pg_w6b_index_close_share(found) };
                }
                unsafe { sift_pg_w6b_index_close_share(def) };
                return st_o;
            }
            let fail_close = |ix: *mut c_void, found: *mut c_void| {
                unsafe { sift_pg_w6b_index_close_share(ix) };
                p_list_free(oids as usize as u64);
                if !found.is_null() && found != def {
                    unsafe { sift_pg_w6b_index_close_share(found) };
                }
                unsafe { sift_pg_w6b_index_close_share(def) };
            };
            let leads = match check_leads(ix, err) {
                Ok(v) => v,
                Err(e) => {
                    fail_close(ix, found);
                    return e;
                }
            };
            if leads {
                let pa = match unsafe {
                    super::pg_b_call(
                        38,
                        9,
                        &[rel, ix, def],
                        &[],
                        &[i64::from(key.attnum), i64::from(cover_att)],
                        err,
                    )
                } {
                    Ok(a) => a,
                    Err(st) => {
                        fail_close(ix, found);
                        return st;
                    }
                };
                if pa.u[1] != 0 {
                    let is_cov = match covers(ix, err) {
                        Ok(v) => v,
                        Err(e) => {
                            fail_close(ix, found);
                            return e;
                        }
                    };
                    if is_cov {
                        best = ix;
                        break;
                    }
                    if found.is_null() {
                        found = ix;
                        continue;
                    }
                }
            }
            unsafe { sift_pg_w6b_index_close_share(ix) };
        }
        p_list_free(oids as usize as u64);
    }
    if !best.is_null() {
        if !found.is_null() && found != def {
            unsafe { sift_pg_w6b_index_close_share(found) };
        }
        found = best;
    }
    if found != def {
        unsafe { sift_pg_w6b_index_close_share(def) };
    }
    unsafe { *ix_out = found };
    SiftStatus::Ok
}

/* ---- IxScan & Prober Helpers ---- */

pub(super) unsafe fn open_pair_rel_and_bt(
    heap: *mut c_void,
    ix: *mut c_void,
    spec: *const CScopeSpec,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void, i16, i16), SiftStatus> {
    let mut rel: *mut c_void = ptr::null_mut();
    let mut att_a = 0i16;
    let mut att_b = 0i16;
    let mut bt = 0u32;
    let st = unsafe {
        sift_pg_w5b_rel_index(
            heap, ix, spec, &mut rel, &mut att_a, &mut att_b, &mut bt, err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut bix: *mut c_void = ptr::null_mut();
    let st2 = unsafe { sift_pg_w6b_index_open_share(bt, &mut bix, err) };
    if st2 != SiftStatus::Ok {
        unsafe { sift_pg_w4_table_close_nolock(rel) };
        return Err(st2);
    }
    Ok((rel, bix, att_a, att_b))
}

pub(super) unsafe fn ixscan_key_op(
    sub: u64,
    typid: u32,
    km: *mut c_void,
    i0: i64,
    u2: u64,
    err: *mut SiftErrBuf,
) -> Result<F2ScopeArgs, SiftStatus> {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = km;
    a.u[1] = u64::from(typid);
    a.u[2] = u2;
    a.i[0] = i0;
    let st = unsafe { pg_b(38, &mut a, err) };
    if st != SiftStatus::Ok { Err(st) } else { Ok(a) }
}

pub(super) unsafe fn ixscan_key_datum(
    typid: u32,
    km: *mut c_void,
    id: i64,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    unsafe { ixscan_key_op(6, typid, km, id, 0, err) }.map(|a| a.u[2])
}

#[allow(unused_imports)]
pub(crate) use super::probe_ops_2::*;
#[allow(unused_imports)]
pub(crate) use super::probe_ops_3::*;
