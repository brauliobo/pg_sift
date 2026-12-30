use sift_pg_base::zero::FromZeros;
pub mod ixscan;
pub mod journal;
use crate::host::{p_bms_free, p_bms_members, p_list_free, p_list_len, p_list_nth_oid};
use crate::scope::store::cfg::structs::{CScopeCfgFull, CScopeKeyDecl};
use crate::scope::store::pg::part_manifest::{sift_pg_w5b_rel_index, sift_pg_w6b_index_open_share};
use crate::scope::store::pg::phase_stats::{
    gate_scope_deltas, sift_pg_rel_oid, sift_pg_w4_index_close_nolock, sift_pg_w4_rel_close_nolock,
    sift_pg_w4_table_close_nolock, sift_pg_w5b_rel_is_scope_am, sift_pg_w6b_index_close_share,
};
use crate::scope::store::pg::{access, host_try_copy};
use crate::scope::store::pg::{reads, storage};
use crate::scope::store::spool::ScopeSpool;
use crate::scope::store::{mem_replace, pairs_probe};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftStatus};
use sift_pg_base::abi::engine;
use sift_pg_base::pg::frame;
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
pub(crate) struct ListLookupDeclPrefix {
    pub(crate) list_path: *mut c_char,
    pub(crate) fk: *mut c_char,
    pub(crate) schema: [*mut c_char; 2],
    pub(crate) relation: [*mut c_char; 2],
}
#[derive(Copy, Clone)]
pub(crate) struct AttrMeta {
    pub(crate) attnum: i16,
    pub(crate) typid: u32,
    pub(crate) collation: u32,
    pub(crate) byval: bool,
    pub(crate) len: i16,
    pub(crate) align: i8,
}
#[repr(C)]
pub(crate) struct JournalCtx {
    pub(crate) pred: [*mut c_void; 2],
    pub(crate) att_a: i16,
    pub(crate) att_b: i16,
    pub(crate) ma: *mut engine::CSiftKeyMap,
    pub(crate) mb: *mut engine::CSiftKeyMap,
    pub(crate) filter: *const i64,
    pub(crate) nfilter: u32,
    pub(crate) reverse: bool,
    pub(crate) out: *mut ScopeSpool,
    pub(crate) visits: u64,
}
pub(crate) struct ProberState {
    pub(crate) scan: [u64; 10], // SiftIxScan (80 bytes)
    pub(crate) rel: *mut HostRel,
    pub(crate) ix: *mut c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) a: AttrMeta,
    pub(crate) b: AttrMeta,
    pub(crate) ma: *mut engine::CSiftKeyMap,
    pub(crate) mb: *mut engine::CSiftKeyMap,
    pub(crate) cacheable: bool,
    pub(crate) sk: [u64; 9], // ScanKeyData (72 bytes)
    pub(crate) collected: Vec<i64>,
    pub(crate) visits: u64,
}
pub(crate) unsafe fn rel_attr_meta(rel: *mut HostRel, attnum: i16) -> AttrMeta {
    let mut attr = AttrMeta {
        attnum,
        typid: 0,
        collation: 0,
        byval: false,
        len: 0,
        align: 0,
    };
    unsafe {
        let desc = sift_pg_sys::pg_relation_desc(rel.cast());
        let att = sift_pg_sys::pg_tupdesc_full_attr(desc, (attnum - 1) as usize);
        attr.typid = sift_pg_sys::pg_att_type(att);
        attr.collation = sift_pg_sys::pg_att_collation(att);
        attr.byval = sift_pg_sys::pg_att_byval(att);
        attr.len = sift_pg_sys::pg_att_len(att);
        attr.align = att
            .cast::<u8>()
            .byte_add(sift_pg_sys::pg_layout().att_align)
            .cast::<i8>()
            .read();
    };
    attr
}
/* ---- BMS to Bloom & Delta Chain Overlap ---- */
#[inline]
pub(crate) unsafe fn sift_pg_w5b_bms_to_bloom(attrs: *mut c_void) -> u64 {
    {
        let mut bloom = 0u64;
        for bit in p_bms_members(attrs.cast()) {
            bloom |= unsafe { reads::sift_f2s_pg_cd_att_bit(i64::from(bit)) };
        }
        p_bms_free(attrs.cast());
        bloom
    }
}
pub unsafe extern "C" fn sift_rs_f2b_delta_overlap_cb(
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    arg: *mut c_void,
) -> bool {
    let bloom = unsafe { core::ptr::read_unaligned(arg.cast::<u64>()) };
    let mut chain: crate::shared::CSiftColDeltaChain = FromZeros::new_zeroed();
    let mut ok = false;
    unsafe {
        frame::pg_rs_call(rel, |eb| {
            host_try_copy(eb, || {
                let mut prune: crate::shared::CSiftColDeltaPrune = FromZeros::new_zeroed();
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
            frame::pg_rs_call(rel, |eb| {
                storage::sift_f2s_pg_col_delta_page_hdr(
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
) -> Result<(), sift_host::SiftError> {
    if gated {
        unsafe { gate_scope_deltas() }?;
    }
    let mut a_u2: u64 = 0;
    let mut a_u4: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_struct_read_begin(
            rel.cast(),
            ptr::null_mut(),
            (&raw mut bloom).cast(),
            1,
            version,
            &raw mut a_u2,
            &raw mut a_u4,
            err,
        )
    })?;
    *clear_out = a_u4 == 0;
    Ok(())
}
/* ---- Scope / Derived Conditional Table & Index Locking ---- */
pub(crate) unsafe fn lock_nowait_push(
    oid: u32,
    locks: *mut *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    let mut a_u2: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_f2s_lock_oid_nowait(u64::from(oid), &raw mut a_u2, err)
    })?;
    if a_u2 == 0 {
        return Ok(false);
    }
    if let Err(e) = sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_lappend_oid(locks.cast(), u64::from(oid), err)
    }) {
        unsafe {
            sift_pg_base::pg::externs::UnlockRelationOid(
                oid,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            )
        };
        return Err(e);
    }
    Ok(true)
}
pub(crate) unsafe fn lock_inputs_vec(
    mut tables: Vec<u32>,
    mut indexes: Vec<u32>,
    locks: *mut *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    tables.sort_unstable();
    tables.dedup();
    for &oid in &tables {
        if !unsafe { lock_nowait_push(oid, locks)? } {
            return Ok(false);
        }
        let mut rel = ptr::null_mut();
        sift_pg_base::guard::call_host(|err| unsafe {
            storage::sift_f2s_pg_try_relation_open(u64::from(oid), &raw mut rel, err)
        })?;
        if rel.is_null() {
            return Ok(false);
        }
        let mut children = ptr::null_mut();
        if let Err(e) = sift_pg_base::guard::call_host(|err| unsafe {
            storage::sift_f2s_pg_relation_get_index_list(rel, &raw mut children, err)
        }) {
            unsafe { sift_pg_w4_rel_close_nolock(rel.cast()) };
            return Err(e);
        }
        let nc = p_list_len(children.cast());
        for i in 0..nc {
            let ix = p_list_nth_oid(children.cast(), i);
            let mut da_u2: u64 = 0;
            if let Err(e) = sift_pg_base::guard::call_host(|err| unsafe {
                storage::sift_f2s_pg_am_oid_is_derived(u64::from(ix), &raw mut da_u2, err)
            }) {
                p_list_free(children.cast());
                unsafe { sift_pg_w4_rel_close_nolock(rel.cast()) };
                return Err(e);
            }
            if da_u2 == 0 {
                indexes.push(ix);
            }
        }
        p_list_free(children.cast());
        unsafe { sift_pg_w4_rel_close_nolock(rel.cast()) };
    }
    indexes.sort_unstable();
    for &oid in &indexes {
        if !unsafe { lock_nowait_push(oid, locks)? } {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(crate) unsafe fn push_input_table(
    tables: &mut Vec<u32>,
    fact: u32,
    schema: *const c_char,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    let mut a_u2: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_conn_relation_oid(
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
pub(crate) unsafe fn lock_scope_tables_inner(
    rel: *mut HostRel,
    ord: i32,
    locks: *mut *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    let specs = unsafe {
        ({
            let mut result_p1 = ptr::null_mut();
            reads::sift_f2s_pg_scope_specs_w6a_validate_index_shape(rel.cast(), &raw mut result_p1)
        }) as usize as *const ScopeSpecsPrefix
    };
    if specs.is_null() || ord >= unsafe { (*specs).n } {
        return Ok(true);
    }
    let s = unsafe { &*(*specs).s[ord as usize] };
    let mut fa_u1: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_scope_fact_oid(rel.cast(), &raw mut fa_u1, err)
    })?;
    let fact = fa_u1 as u32;
    let mut tables = vec![fact];
    unsafe { push_input_table(&mut tables, fact, s.rel.schema, s.rel.name)? };
    if !s.joined.is_null() {
        let j = unsafe { &*s.joined };
        unsafe { push_input_table(&mut tables, fact, j.schema, j.name)? };
    }
    if !s.via.is_null() {
        let v = unsafe { &*s.via };
        unsafe { push_input_table(&mut tables, fact, v.schema, v.name)? };
    }
    unsafe { lock_inputs_vec(tables, Vec::new(), locks) }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5b_scope_tables_lock_nowait(
    rel: *mut HostRel,
    ord: i32,
    locks: *mut *mut c_void,
    locked_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *locked_out = unsafe { lock_scope_tables_inner(rel, ord, locks)? };
    Ok(())
}
pub(crate) unsafe fn sift_pg_w5b_derived_lock_inputs(
    heap: *mut HostRel,
    index: *mut HostRel,
    locks: *mut *mut c_void,
    locked_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if sift_pg_w5b_rel_is_scope_am(index) {
            return sift_pg_w5b_scope_tables_lock_nowait(index, 0, locks, locked_out);
        }
        let fact = sift_pg_rel_oid(heap);
        let mut ba_u2: u64 = 0;
        sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_derived_base_oid(
                heap.cast(),
                u64::from(sift_pg_rel_oid(index)),
                &raw mut ba_u2,
                err,
            )
        })?;
        let base = ba_u2 as u32;
        let mut tables = Vec::new();
        let mut indexes = Vec::new();
        if base != 0 && base != fact {
            indexes.push(base);
        }
        let (_, preagg_am) = crate::scope::store::pg::pg_catalog_ams()?;
        let mut ra_u2: u64 = 0;
        sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_relid_relam(u64::from(sift_pg_rel_oid(index)), &raw mut ra_u2, err)
        })?;
        if ra_u2 as u32 == preagg_am {
            let mut la_p1 = ptr::null_mut();
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_list_lookup_option(index.cast(), &raw mut la_p1, err)
            })?;
            if !la_p1.is_null() {
                let d = &*la_p1.cast::<ListLookupDeclPrefix>();
                push_input_table(&mut tables, fact, d.schema[0], d.relation[0])?;
                push_input_table(&mut tables, fact, d.schema[1], d.relation[1])?;
            }
        }
        *locked_out = lock_inputs_vec(tables, indexes, locks)?;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5b_scope_tables_unlock(locks: *mut c_void) {
    unsafe {
        let n = p_list_len(locks.cast());
        for i in 0..n {
            let oid = p_list_nth_oid(locks.cast(), i);

            sift_pg_base::pg::externs::UnlockRelationOid(
                oid,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            );
        }
        p_list_free(locks.cast());
    }
}
/* ---- Pair Types / Keymap Open / Build Pairs Leads / Covering Key Index ---- */
pub(crate) unsafe fn sift_pg_w5b_check_pair_types(
    rel: *mut HostRel,
    member: i16,
    key: i16,
    what: *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let tm = unsafe { rel_attr_meta(rel, member) }.typid;
        let tk = unsafe { rel_attr_meta(rel, key) }.typid;
        if !crate::scope::store::pg::phase_stats::sift_pg_w4_pair_types(tm, tk) {
            return unsafe {
                access::sift_f2s_pg_error_w5b_check_pair_types(what.cast_mut().cast(), err)
            };
        }
        SiftStatus::Ok
    })
}
#[inline]
pub(crate) unsafe fn sift_pg_key_map_open_rel(
    heap: *mut HostRel,
    ix: *mut c_void,
    spec: *const c_void,
    write: bool,
    out: &mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sub = if heap == ix.cast() { 13 } else { 12 };

        crate::scope::store::pg::pg_open_keymap_rel(
            sub,
            heap,
            ix.cast(),
            spec.cast(),
            true,
            write,
            out,
            ptr::null_mut(),
        )
    }
}
pub(crate) unsafe fn sift_pg_build_pairs_leads(
    heap: *mut HostRel,
    ix: *mut c_void,
    sc_ptr: *const CScopeCfgFull,
    leads_out: &mut bool,
    reltuples_out: &mut f64,
) -> Result<(), sift_host::SiftError> {
    *leads_out = false;
    *reltuples_out = 0.0;
    let sc = unsafe { &*sc_ptr };
    let (rel, bix, m, _k) = match unsafe { open_pair_rel_and_bt(heap, ix, sc.spec) } {
        Ok(v) => v,
        Err(e) => return Err(e),
    };
    let spec_full = unsafe { &*sc.spec.cast::<ScopeSpecFull>() };
    let mem_map = unsafe { mem_replace::sift_f2s_mem_map(sc.mem.cast()) };
    let tm = unsafe { rel_attr_meta(rel.cast(), m) }.typid;
    let mut ka_p1 = ptr::null_mut();
    let _ = unsafe { reads::sift_f2s_pg_rel_indkey_find(bix.cast(), &raw mut ka_p1) };
    let ind0 = if ka_p1.is_null() {
        0
    } else {
        unsafe { core::ptr::read_unaligned(ka_p1.cast::<i16>()) }
    };
    let rta_u2 = unsafe {
        f64::from(sift_pg_sys::pg_pg_class_tuples(
            sift_pg_sys::pg_relation_class(rel.cast()),
        ))
        .to_bits()
    };
    unsafe {
        *leads_out = spec_full.joined.is_null()
            && mem_map.is_null()
            && pairs_probe::sift_f2s_int_type(tm)
            && ind0 == m;
        *reltuples_out = f64::from_bits(rta_u2);
        sift_pg_w4_index_close_nolock(bix.cast());
        sift_pg_w4_table_close_nolock(rel.cast());
    }
    Ok(())
}
pub(crate) unsafe fn sift_pg_w5b_key_index(
    rel: *mut HostRel,
    btree: u32,
    key_att: i16,
    cover_att: i16,
    ix_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let key = rel_attr_meta(rel, key_att);
        let mut def = ptr::null_mut();
        sift_pg_w6b_index_open_share(btree, &mut def)?;
        let mut sk = [0u64; 9];
        if let Err(e) = sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_scope_key_eq_init(
                1,
                sk.as_mut_ptr().cast(),
                u64::from(key.typid),
                u64::from(key.collation),
                0,
                err,
            )
        }) {
            sift_pg_w6b_index_close_share(def);
            return Err(e);
        }
        let mut fna_u1: u64 = 0;
        let _ = sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_w5b_key_index(sk.as_ptr().cast_mut().cast(), &raw mut fna_u1, err)
        });
        let eq_oid = fna_u1 as u32;
        let check_leads = |ix: *mut c_void| -> Result<bool, sift_host::SiftError> {
            let mut a_u4: u64 = 0;
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_transaction_id_precedes(
                    i64::from(key.attnum),
                    ix.cast(),
                    u64::from(key.collation),
                    u64::from(eq_oid),
                    &raw mut a_u4,
                    err,
                )
            })?;
            Ok(a_u4 != 0)
        };
        let covers = |ix: *mut c_void| -> Result<bool, sift_host::SiftError> {
            if cover_att == 0 {
                return Ok(true);
            }
            let mut a1_i1: i64 = 0;
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_ix_att_pos(
                    i64::from(key.attnum),
                    ix.cast(),
                    &raw mut a1_i1,
                    err,
                )
            })?;
            if a1_i1 <= 0 {
                return Ok(false);
            }
            let mut a2_i1: i64 = 0;
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_ix_att_pos(
                    i64::from(cover_att),
                    ix.cast(),
                    &raw mut a2_i1,
                    err,
                )
            })?;
            Ok(a2_i1 > 0)
        };
        let mut found: *mut c_void = ptr::null_mut();
        let mut best: *mut c_void = ptr::null_mut();
        let res: Result<(), sift_host::SiftError> = (|| {
            if check_leads(def.cast())? {
                if covers(def.cast())? {
                    best = def.cast();
                } else {
                    found = def.cast();
                }
            }
            if best.is_null() {
                let mut oids = ptr::null_mut();
                sift_pg_base::guard::call_host(|err| {
                    storage::sift_f2s_pg_relation_get_index_list(rel.cast(), &raw mut oids, err)
                })?;
                let loop_res: Result<(), sift_host::SiftError> = (|| {
                    let n = p_list_len(oids.cast());
                    for i in 0..n {
                        let oid = p_list_nth_oid(oids.cast(), i);
                        if oid == btree {
                            continue;
                        }
                        let mut ix = ptr::null_mut();
                        sift_pg_w6b_index_open_share(oid, &mut ix)?;
                        let ix_res: Result<bool, sift_host::SiftError> = (|| {
                            if check_leads(ix.cast())? {
                                let mut pa: u64 = 0;
                                sift_pg_base::guard::call_host(|err| {
                                    storage::sift_f2s_pg_f2s_pred_with_nonnull(
                                        i64::from(key.attnum),
                                        i64::from(cover_att),
                                        rel.cast(),
                                        ix.cast(),
                                        def.cast(),
                                        &raw mut pa,
                                        err,
                                    )
                                })?;
                                if pa != 0 {
                                    if covers(ix.cast())? {
                                        best = ix.cast();
                                        return Ok(true);
                                    }
                                    if found.is_null() {
                                        found = ix.cast();
                                        return Ok(false);
                                    }
                                }
                            }
                            sift_pg_w6b_index_close_share(ix);
                            Ok(false)
                        })(
                        );
                        match ix_res {
                            Ok(true) => break,
                            Ok(false) => {}
                            Err(e) => {
                                sift_pg_w6b_index_close_share(ix);
                                return Err(e);
                            }
                        }
                    }
                    Ok(())
                })();
                p_list_free(oids.cast());
                loop_res?;
            }
            Ok(())
        })();
        if let Err(e) = res {
            if !found.is_null() && found != def.cast() {
                sift_pg_w6b_index_close_share(found.cast());
            }
            sift_pg_w6b_index_close_share(def);
            return Err(e);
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
        Ok(())
    }
}
/* ---- IxScan & Prober Helpers ---- */
pub(crate) unsafe fn open_pair_rel_and_bt(
    heap: *mut HostRel,
    ix: *mut c_void,
    spec: *const CScopeKeyDecl,
) -> Result<(*mut c_void, *mut c_void, i16, i16), sift_host::SiftError> {
    let mut rel = ptr::null_mut();
    let mut att_a = 0i16;
    let mut att_b = 0i16;
    let mut bt = 0u32;
    unsafe {
        sift_pg_w5b_rel_index(
            heap,
            ix.cast(),
            spec,
            &mut rel,
            &mut att_a,
            &mut att_b,
            &mut bt,
        )
    }?;
    let mut bix = ptr::null_mut();
    if let Err(e) = unsafe { sift_pg_w6b_index_open_share(bt, &mut bix) } {
        unsafe { sift_pg_w4_table_close_nolock(rel) };
        return Err(e);
    }
    Ok((rel.cast(), bix.cast(), att_a, att_b))
}
#[inline]
pub(crate) unsafe fn ixscan_key_datum(
    typid: u32,
    km: *mut engine::CSiftKeyMap,
    id: i64,
) -> Result<u64, sift_host::SiftError> {
    let mut a_u2: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_scope_key_datum(id, km, u64::from(typid), &raw mut a_u2, err)
    })?;
    Ok(a_u2)
}
pub(crate) use crate::scope::store::pg::probe::ixscan::*;
pub(crate) use crate::scope::store::pg::probe::journal::*;
