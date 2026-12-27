//! Rust orchestration replacing ALL probing, caching, batching, two-hop
//! spooling, table/index conditional locking, covering-index search, and
//! journal probing loops from `f2_scope_pg_w5b_leaf.c` & `f2_scope_pg_v3_leaf.c`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::host::p_bms_free;
use crate::host::p_bms_members;
use crate::host::p_list_free;
use crate::host::p_list_len;
use crate::host::p_list_nth_oid;
use crate::shared::CSiftPartTailView;
use crate::shared::CSiftPartitionEntry;

use super::super::cfg_structs::{CScopeCfgFull, CScopeKeyDecl};
use super::super::spool::ScopeSpool;
use super::host_try_copy;
use super::part_manifest::{sift_pg_w5b_rel_index, sift_pg_w6b_index_open_share};
use super::phase_stats::{
    sift_pg_f2_gate, sift_pg_rel_oid, sift_pg_w4_index_close_nolock, sift_pg_w4_rel_close_nolock,
    sift_pg_w4_table_close_nolock, sift_pg_w5b_rel_is_scope_am, sift_pg_w6b_index_close_share,
};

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
pub(crate) struct ScopeSpecsPrefix {
    pub n: i32,
    pub _pad: i32,
    pub s: [*const ScopeSpecFull; 4],
}

#[repr(C)]
pub(super) struct ListLookupDeclPrefix {
    pub(super) list_path: *mut c_char,
    pub(super) fk: *mut c_char,
    pub(super) schema: [*mut c_char; 2],
    pub(super) relation: [*mut c_char; 2],
}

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
    pub(super) ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(super) mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(super) filter: *const i64,
    pub(super) nfilter: u32,
    pub(super) reverse: bool,
    pub(super) out: *mut ScopeSpool,
    pub(super) visits: u64,
}

pub(super) struct ProberState {
    pub(super) scan: [u64; 10], // SiftIxScan (80 bytes)
    pub(super) rel: *mut HostRel,
    pub(super) ix: *mut c_void,
    pub(super) snap: *mut sift_abi::HostSnap,
    pub(super) a: AttrMeta,
    pub(super) b: AttrMeta,
    pub(super) ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(super) mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(super) cacheable: bool,
    pub(super) sk: [u64; 9], // ScanKeyData (72 bytes)
    pub(super) collected: Vec<i64>,
    pub(super) visits: u64,
}

pub(super) unsafe fn rel_attr_meta(rel: *mut HostRel, attnum: i16) -> AttrMeta {
    let mut attr = AttrMeta {
        attnum,
        typid: 0,
        collation: 0,
        byval: false,
        len: 0,
        align: 0,
    };
    unsafe {
        super::pg_reads::sift_f2s_pg_attribute_metadata(
            rel,
            attnum,
            &mut attr.typid,
            &mut attr.collation,
            &mut attr.byval,
            &mut attr.len,
            &mut attr.align,
        )
    };
    attr
}

/* ---- BMS to Bloom & Delta Chain Overlap ---- */

pub(crate) unsafe fn sift_pg_w5b_bms_to_bloom(attrs: *mut c_void) -> u64 {
    let mut bloom = 0u64;
    for bit in p_bms_members(attrs as usize as u64) {
        bloom |= unsafe { super::pg_reads::sift_f2s_pg_cd_att_bit(i64::from(bit)) };
    }
    p_bms_free(attrs as usize as u64);
    bloom
}

/// Callback invoked from `sift_manifest_walk_partitions` (`f2_scope_pg_access.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_delta_overlap_cb(
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    arg: *mut c_void,
) -> bool {
    let bloom = unsafe { *arg.cast::<u64>() };
    let mut chain: crate::shared::CSiftColDeltaChain = unsafe { core::mem::zeroed() };
    let mut ok = false;
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(rel, |eb| {
            host_try_copy(eb, || {
                let mut prune: crate::shared::CSiftColDeltaPrune = core::mem::zeroed();
                prune.attnum_bloom = bloom;
                ok = crate::host::sift_col_delta_read_captured_chain(
                    rel.cast(),
                    entry.cast(),
                    tail.cast(),
                    version,
                    &prune,
                    &raw mut chain,
                );
            })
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
        let mut a_u2: u64 = 0;
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(rel, |eb| {
                super::pg_storage::sift_f2s_pg_col_delta_page_hdr(
                    i64::from(i),
                    (&raw const chain).cast_mut().cast(),
                    &raw mut a_u2,
                    eb,
                )
            });
        }
        overlaps = (a_u2 & bloom) != 0;
    }
    unsafe { crate::host::sift_col_delta_chain_free(&raw mut chain) };
    overlaps
}

pub(crate) unsafe fn sift_pg_w5b_deltas_clear_ex(
    rel: *mut HostRel,
    version: u64,
    mut bloom: u64,
    gated: bool,
    clear_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if gated {
        crate::try_status!(unsafe { sift_pg_f2_gate(7, err) });
    }
    let mut a_u2: u64 = 0;
    let mut a_u4: u64 = 0;
    let st = unsafe {
        super::pg_access::sift_f2s_pg_struct_read_begin(
            rel.cast(),
            core::ptr::null_mut(),
            (&raw mut bloom).cast(),
            1,
            version,
            &raw mut a_u2,
            &raw mut a_u4,
            err,
        )
    };
    if st == SiftStatus::Ok {
        *clear_out = a_u4 == 0;
    }
    st
}

/* ---- Scope / Derived Conditional Table & Index Locking ---- */

pub(super) unsafe fn lock_nowait_push(
    oid: u32,
    locks: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut a_u2: u64 = 0;
    crate::check_status(unsafe {
        super::pg_storage::sift_f2s_pg_f2s_lock_oid_nowait(u64::from(oid), &raw mut a_u2, err)
    })?;
    if a_u2 == 0 {
        return Ok(false);
    }

    let st2 =
        unsafe { super::pg_storage::sift_f2s_pg_lappend_oid(locks.cast(), u64::from(oid), err) };
    if st2 != SiftStatus::Ok {
        unsafe { super::pg_reads::sift_f2s_pg_unlock_relation_oid(u64::from(oid)) };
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
        let mut oa_p0 = core::ptr::null_mut();
        crate::check_status(unsafe {
            super::pg_storage::sift_f2s_pg_try_relation_open(u64::from(oid), &raw mut oa_p0, err)
        })?;
        let rel = oa_p0;
        if rel.is_null() {
            return Ok(false);
        }
        let mut la_p1 = core::ptr::null_mut();
        let st2 = unsafe {
            super::pg_storage::sift_f2s_pg_relation_get_index_list(rel, &raw mut la_p1, err)
        };
        if st2 != SiftStatus::Ok {
            unsafe { sift_pg_w4_rel_close_nolock(rel.cast()) };
            return Err(st2);
        }
        let children = la_p1;
        let nc = p_list_len(children as usize as u64);
        for i in 0..nc {
            let ix = p_list_nth_oid(children as usize as u64, i);
            let mut da_u2: u64 = 0;
            let st3 = unsafe {
                super::pg_storage::sift_f2s_pg_am_oid_is_derived(u64::from(ix), &raw mut da_u2, err)
            };
            if st3 != SiftStatus::Ok {
                p_list_free(children as usize as u64);
                unsafe { sift_pg_w4_rel_close_nolock(rel.cast()) };
                return Err(st3);
            }
            if da_u2 == 0 {
                indexes.push(ix);
            }
        }
        p_list_free(children as usize as u64);
        unsafe { sift_pg_w4_rel_close_nolock(rel.cast()) };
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
    let mut a_u2: u64 = 0;
    crate::check_status(unsafe {
        super::pg_storage::sift_f2s_pg_conn_relation_oid(
            schema.cast_mut().cast(),
            name.cast_mut().cast(),
            u64::from(fact),
            &raw mut a_u2,
            err,
        )
    })?;
    let oid = a_u2 as u32;
    if oid != 0 && !tables.contains(&oid) {
        tables.push(oid);
    }
    Ok(())
}

pub(super) unsafe fn lock_scope_tables_inner(
    rel: *mut HostRel,
    ord: i32,
    locks: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let specs = unsafe {
        ({
            let mut result_p1 = core::ptr::null_mut();
            super::pg_reads::sift_f2s_pg_scope_specs_w6a_validate_index_shape(
                rel.cast(),
                &raw mut result_p1,
            )
        }) as usize as *const ScopeSpecsPrefix
    };
    if specs.is_null() || ord >= unsafe { (*specs).n } {
        return Ok(true);
    }
    let s = unsafe { &*(*specs).s[ord as usize] };
    let mut fa_u1: u64 = 0;
    crate::check_status(unsafe {
        super::pg_storage::sift_f2s_pg_scope_fact_oid(rel.cast(), &raw mut fa_u1, err)
    })?;
    let fact = fa_u1 as u32;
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
    rel: *mut HostRel,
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
    heap: *mut HostRel,
    index: *mut HostRel,
    locks: *mut *mut c_void,
    locked_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if sift_pg_w5b_rel_is_scope_am(index) {
            return sift_pg_w5b_scope_tables_lock_nowait(index, 0, locks, locked_out, err);
        }
        let fact = sift_pg_rel_oid(heap);
        let mut ba_u2: u64 = 0;
        crate::try_status!(super::pg_storage::sift_f2s_pg_derived_base_oid(
            heap.cast(),
            u64::from(sift_pg_rel_oid(index)),
            &raw mut ba_u2,
            err,
        ));
        let base = ba_u2 as u32;
        let mut tables = Vec::new();
        let mut indexes = Vec::new();
        if base != 0 && base != fact {
            indexes.push(base);
        }
        let mut ca_u1: u64 = 0;
        let mut ca_u2: u64 = 0;
        let mut ca_u3: u64 = 0;
        let mut ca_u4: u64 = 0;
        crate::try_status!(super::pg_storage::sift_f2s_pg_catalog_ams(
            &raw mut ca_u1,
            &raw mut ca_u2,
            &raw mut ca_u3,
            &raw mut ca_u4,
            err,
        ));
        let preagg_am = ca_u2 as u32;
        let mut ra_u2: u64 = 0;
        crate::try_status!(super::pg_storage::sift_f2s_pg_relid_relam(
            u64::from(sift_pg_rel_oid(index)),
            &raw mut ra_u2,
            err,
        ));
        if ra_u2 as u32 == preagg_am {
            let mut la_p1 = core::ptr::null_mut();
            crate::try_status!(super::pg_storage::sift_f2s_pg_list_lookup_option(
                index.cast(),
                &raw mut la_p1,
                err
            ));
            if !la_p1.is_null() {
                let d = &*la_p1.cast::<ListLookupDeclPrefix>();
                if let Err(e) = push_input_table(&mut tables, fact, d.schema[0], d.relation[0], err)
                {
                    return e;
                }
                if let Err(e) = push_input_table(&mut tables, fact, d.schema[1], d.relation[1], err)
                {
                    return e;
                }
            }
        }
        match lock_inputs_vec(tables, indexes, locks, err) {
            Ok(ok) => {
                *locked_out = ok;
                SiftStatus::Ok
            }
            Err(st_e) => st_e,
        }
    }
}

pub(crate) unsafe fn sift_pg_w5b_scope_tables_unlock(locks: *mut c_void) {
    let n = p_list_len(locks as usize as u64);
    for i in 0..n {
        let oid = p_list_nth_oid(locks as usize as u64, i);

        unsafe { super::pg_reads::sift_f2s_pg_unlock_relation_oid(u64::from(oid)) };
    }
    p_list_free(locks as usize as u64);
}

/* ---- Pair Types / Keymap Open / Build Pairs Leads / Covering Key Index ---- */

pub(crate) unsafe fn sift_pg_w5b_check_pair_types(
    rel: *mut HostRel,
    member: i16,
    key: i16,
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let tm = unsafe { rel_attr_meta(rel, member) }.typid;
    let tk = unsafe { rel_attr_meta(rel, key) }.typid;
    if !super::phase_stats::sift_pg_w4_pair_types(tm, tk) {
        return unsafe {
            super::pg_access::sift_f2s_pg_error_w5b_check_pair_types(what.cast_mut().cast(), err)
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_key_map_open_rel(
    heap: *mut HostRel,
    ix: *mut c_void,
    spec: *const c_void,
    write: bool,
    out: *mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sub = if heap == ix.cast() { 13 } else { 12 };
    unsafe {
        super::pg_open_keymap_rel(sub, heap, ix, spec, true, write, out, ptr::null_mut(), err)
    }
}

pub(crate) unsafe fn sift_pg_build_pairs_leads(
    heap: *mut HostRel,
    ix: *mut c_void,
    sc_ptr: *const CScopeCfgFull,
    leads_out: &mut bool,
    reltuples_out: &mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *leads_out = false;
    *reltuples_out = 0.0;
    let sc = unsafe { &*sc_ptr };
    let (rel, bix, m, _k) = match unsafe { open_pair_rel_and_bt(heap, ix, sc.spec, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let spec_full = unsafe { &*sc.spec.cast::<ScopeSpecFull>() };
    let mem_map = unsafe { super::super::mem_replace::sift_f2s_mem_map(sc.mem.cast()) };
    let tm = unsafe { rel_attr_meta(rel.cast(), m) }.typid;
    let mut ka_p1 = core::ptr::null_mut();
    let _ = unsafe { super::pg_reads::sift_f2s_pg_rel_indkey_find(bix, &raw mut ka_p1) };
    let ind0 = unsafe { *ka_p1.cast::<i16>() };
    let mut rta_u2: u64 = 0;
    let _ = unsafe { super::pg_reads::sift_f2s_pg_build_pairs_leads(rel, &raw mut rta_u2) };
    unsafe {
        *leads_out = spec_full.joined.is_null()
            && mem_map.is_null()
            && super::super::pairs_probe::sift_f2s_int_type(tm)
            && ind0 == m;
        *reltuples_out = f64::from_bits(rta_u2);
        sift_pg_w4_index_close_nolock(bix.cast());
        sift_pg_w4_table_close_nolock(rel.cast());
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w5b_key_index(
    rel: *mut HostRel,
    btree: u32,
    key_att: i16,
    cover_att: i16,
    ix_out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let key = rel_attr_meta(rel, key_att);
        let mut def = ptr::null_mut();
        crate::try_status!(sift_pg_w6b_index_open_share(btree, &mut def, err));
        let mut sk = [0u64; 9];

        let st_sk = super::pg_storage::sift_f2s_pg_scope_key_eq_init(
            1,
            sk.as_mut_ptr().cast(),
            u64::from(key.typid),
            u64::from(key.collation),
            0,
            err,
        );
        if st_sk != SiftStatus::Ok {
            sift_pg_w6b_index_close_share(def);
            return st_sk;
        }
        let mut fna_u1: u64 = 0;
        let _ = super::pg_storage::sift_f2s_pg_w5b_key_index(
            sk.as_ptr().cast_mut().cast(),
            &raw mut fna_u1,
            err,
        );
        let eq_oid = fna_u1 as u32;

        let check_leads = |ix: *mut c_void, err: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
            let mut a_u4: u64 = 0;
            let st = super::pg_storage::sift_f2s_pg_transaction_id_precedes(
                i64::from(key.attnum),
                ix,
                u64::from(key.collation),
                u64::from(eq_oid),
                &raw mut a_u4,
                err,
            );
            if st != SiftStatus::Ok {
                Err(st)
            } else {
                Ok(a_u4 != 0)
            }
        };
        let covers = |ix: *mut c_void, err: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
            if cover_att == 0 {
                return Ok(true);
            }
            let mut a1_i1: i64 = 0;
            crate::check_status(super::pg_storage::sift_f2s_pg_ix_att_pos(
                i64::from(key.attnum),
                ix,
                &raw mut a1_i1,
                err,
            ))?;
            if a1_i1 <= 0 {
                return Ok(false);
            }
            let mut a2_i1: i64 = 0;
            let st2 = super::pg_storage::sift_f2s_pg_ix_att_pos(
                i64::from(cover_att),
                ix,
                &raw mut a2_i1,
                err,
            );
            if st2 != SiftStatus::Ok {
                Err(st2)
            } else {
                Ok(a2_i1 > 0)
            }
        };

        let mut found: *mut c_void = ptr::null_mut();
        let mut best: *mut c_void = ptr::null_mut();
        match check_leads(def.cast(), err) {
            Ok(true) => match covers(def.cast(), err) {
                Ok(true) => best = def.cast(),
                Ok(false) => found = def.cast(),
                Err(e) => {
                    sift_pg_w6b_index_close_share(def);
                    return e;
                }
            },
            Ok(false) => {}
            Err(e) => {
                sift_pg_w6b_index_close_share(def);
                return e;
            }
        }
        if best.is_null() {
            let mut la_p1 = core::ptr::null_mut();
            let st_l = super::pg_storage::sift_f2s_pg_relation_get_index_list(
                rel.cast(),
                &raw mut la_p1,
                err,
            );
            if st_l != SiftStatus::Ok {
                sift_pg_w6b_index_close_share(def);
                return st_l;
            }
            let oids = la_p1;
            let n = p_list_len(oids as usize as u64);
            for i in 0..n {
                let oid = p_list_nth_oid(oids as usize as u64, i);
                if oid == btree {
                    continue;
                }
                let mut ix = ptr::null_mut();
                let st_o = sift_pg_w6b_index_open_share(oid, &mut ix, err);
                if st_o != SiftStatus::Ok {
                    p_list_free(oids as usize as u64);
                    if !found.is_null() && found != def.cast() {
                        sift_pg_w6b_index_close_share(found.cast());
                    }
                    sift_pg_w6b_index_close_share(def);
                    return st_o;
                }
                let fail_close = |ix: *mut c_void, found: *mut c_void| {
                    sift_pg_w6b_index_close_share(ix.cast());
                    p_list_free(oids as usize as u64);
                    if !found.is_null() && found != def.cast() {
                        sift_pg_w6b_index_close_share(found.cast());
                    }
                    sift_pg_w6b_index_close_share(def);
                };
                let leads = match check_leads(ix.cast(), err) {
                    Ok(v) => v,
                    Err(e) => {
                        fail_close(ix.cast(), found);
                        return e;
                    }
                };
                if leads {
                    let pa = match {
                        let mut result_u1: u64 = 0;
                        crate::check_status(super::pg_storage::sift_f2s_pg_f2s_pred_with_nonnull(
                            i64::from(key.attnum),
                            i64::from(cover_att),
                            rel.cast(),
                            ix.cast(),
                            def.cast(),
                            &raw mut result_u1,
                            err,
                        ))
                        .map(|()| result_u1)
                    } {
                        Ok(a) => a,
                        Err(st) => {
                            fail_close(ix.cast(), found);
                            return st;
                        }
                    };
                    if pa != 0 {
                        let is_cov = match covers(ix.cast(), err) {
                            Ok(v) => v,
                            Err(e) => {
                                fail_close(ix.cast(), found);
                                return e;
                            }
                        };
                        if is_cov {
                            best = ix.cast();
                            break;
                        }
                        if found.is_null() {
                            found = ix.cast();
                            continue;
                        }
                    }
                }
                sift_pg_w6b_index_close_share(ix);
            }
            p_list_free(oids as usize as u64);
        }
        if !best.is_null() {
            if !found.is_null() && found != def.cast() {
                sift_pg_w6b_index_close_share(found.cast());
            }
            found = best;
        }
        if found != def.cast() {
            sift_pg_w6b_index_close_share(def);
        }
        *ix_out = found;
        SiftStatus::Ok
    }
}

/* ---- IxScan & Prober Helpers ---- */

pub(super) unsafe fn open_pair_rel_and_bt(
    heap: *mut HostRel,
    ix: *mut c_void,
    spec: *const CScopeKeyDecl,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void, i16, i16), SiftStatus> {
    let mut rel = ptr::null_mut();
    let mut att_a = 0i16;
    let mut att_b = 0i16;
    let mut bt = 0u32;
    crate::check_status(unsafe {
        sift_pg_w5b_rel_index(
            heap,
            ix.cast(),
            spec,
            &mut rel,
            &mut att_a,
            &mut att_b,
            &mut bt,
            err,
        )
    })?;
    let mut bix = ptr::null_mut();
    let st2 = unsafe { sift_pg_w6b_index_open_share(bt, &mut bix, err) };
    if st2 != SiftStatus::Ok {
        unsafe { sift_pg_w4_table_close_nolock(rel) };
        return Err(st2);
    }
    Ok((rel.cast(), bix.cast(), att_a, att_b))
}

pub(super) unsafe fn ixscan_key_datum(
    typid: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    id: i64,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let mut a_u2: u64 = 0;
    crate::check_status(unsafe {
        super::pg_storage::sift_f2s_pg_scope_key_datum(id, km, u64::from(typid), &raw mut a_u2, err)
    })?;
    Ok(a_u2)
}

pub(crate) use super::probe_ops_2::*;
pub(crate) use super::probe_ops_3::*;
