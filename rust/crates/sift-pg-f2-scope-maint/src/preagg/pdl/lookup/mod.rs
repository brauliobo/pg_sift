use crate::f2::preagg::api::abi::{CColSchema, CListLookupSource};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::derived::abi::SiftConnStamp;
use crate::f2::preagg::lookup::cache::{
    sift_derived_cache_close, sift_rs_lookup_cache_reset_cb, sift_rs_lookup_entity_cache_erase,
    sift_rs_lookup_entity_cache_put, sift_rs_lookup_str_intern,
};
use crate::f2::preagg::lookup::deps::{SiftDerivedListHdr, SiftDerivedListPart, sift_lookup_spec_sig};
use crate::f2::preagg::lookup::orch::{CDerivedListCache, CLookupDirtyView, sift_host_lookup_begin_open};
use crate::f2::preagg::lookup::rdep::sift_derived_list_refs_current;
use crate::f2::preagg::lookup::read_api::{
    sift_derived_list_load_deps, sift_derived_list_matches_view, sift_rs_derived_list_decode_api,
};
use crate::host::decode_raw_cube;
use crate::preagg::pdl::lookup_ddl::{
    list_lookup_journal_rs, list_lookup_open_index_rs, list_lookup_option_ptr, list_lookup_parse_rs,
    list_lookup_predicate_rs, list_lookup_resolve_rs, list_lookup_resolved_close_rs, list_lookup_source_rs,
};
use crate::preagg::pdl::lookup_probe::{
    derived_lookup_open_probe_rs, derived_lookup_plan_rs, derived_qual_direct_rs, derived_scan_lookup_rs,
};
use crate::preagg::pdl::*;
use crate::shared::CDerivedListBuildView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
#[repr(C)]
pub(super) struct PkMeta {
    pub(super) ty: u32,
    pub(super) eq: u32,
    pub(super) typlen: i16,
    pub(super) byval: bool,
    pub(super) align: u8,
}
#[repr(C)]
pub(in crate::preagg::pdl) struct ExecFields {
    pub(in crate::preagg::pdl) estate: *mut sift_abi::PgExecutorState,
    pub(in crate::preagg::pdl) qual: *mut sift_abi::PgList,
    pub(in crate::preagg::pdl) slot: *mut sift_abi::HostSlot,
    pub(in crate::preagg::pdl) qual_direct: bool,
}
mod alter;
mod entity;
mod view;
pub(super) use crate::f2::preagg::common::{DERIVED_DICT_BYTES, STR_POOL_BYTES};
pub use crate::preagg::pdl::lookup::entity::*;
pub use crate::preagg::pdl::lookup::view::*;
pub(super) const ENTITY_CACHE_MAX: u64 = 262_144;
pub(super) const ENTITY_BATCH_MAX: usize = 512;
pub(super) use crate::f2::consts::SIFT_DERIVED_MAGIC;
pub(super) use crate::f2::preagg::common::{DERIVED_LOOKUP_HEAP_PAGES, SIFT_MEM_MAX_BLOCK};
pub(super) const SIFT_DERIVED_VERSION: u32 = 1;
pub(super) use crate::f2::consts::SIFT_PAG_DERIVED_CARD;
pub(crate) const ENTITY_ATTR_NULL: *const c_void = (1usize as *const u8).cast();
#[inline]
pub(super) fn journal_attr(att: i16) -> u64 {
    if att > 0 && att <= 64 { 1u64 << ((att - 1) as u32) } else { 0 }
}
#[inline]
pub(super) fn kj_make_spec(lk_attr: i16, k0: i16, k1: i16) -> u64 {
    (1u64 << 48) | (u64::from(lk_attr as u16) << 32) | (u64::from(k0 as u16) << 16) | u64::from(k1 as u16)
}
pub(super) use crate::shared::CJournalDirty;
const _: () = assert!(size_of::<CJournalDirty>() == 88);
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct EntityFullEntry {
    key: i64,
    attr: *const c_void,
}
#[repr(C)]
pub(crate) struct OldLookupDeps {
    table: [u32; 2],
    fact: u32,
    predicate: *mut sift_abi::PgNode,
    expressions: *mut sift_abi::PgNode,
    standalone: bool,
}
pub(crate) fn cache_ptrs(c: *const c_void) -> [*mut c_void; 11] {
    let mut out: [*mut c_void; 11] = [ptr::null_mut(); 11];
    sift_pdl_cache_fields(c, out.as_mut_ptr().cast());
    out
}
pub(crate) fn derived_str_intern_datum_rs(
    c: *mut sift_abi::HostLookupCache,
    value: u64,
    fallback_cx: Option<&sift_abi::HostMemCtx>,
    budget: usize,
) -> Result<*const c_void, SiftError> {
    let sz = sift_pdl_pg_toast_raw_datum_size(value)?;
    let len = (sz as u32).saturating_sub(4);
    let str_sz = 8usize + (len as usize) + 1;
    if (len as usize) + 4 > DERIVED_DICT_BYTES || (fallback_cx.is_none() && str_sz > STR_POOL_BYTES) {
        return Ok(ptr::null());
    }
    let dt = sift_pdl_pg_datum_get_text_pp(value)?;
    let t = dt.0;
    let data = dt.1.cast::<c_char>();
    let copied = dt.3 != 0;
    let s = unsafe { sift_rs_lookup_str_intern(&*c.cast(), data, len, fallback_cx, budget) };
    if copied {
        pfree_pg(t)?;
    }
    Ok(s)
}
pub(super) fn entity_key_datum(pk_type: u32, key: i64) -> Option<u64> {
    match pk_type {
        PDL_INT2OID => {
            if key < i64::from(i16::MIN) || key > i64::from(i16::MAX) {
                None
            } else {
                Some(sift_abi::datum::from_i16(key as i16) as u64)
            }
        }
        PDL_INT4OID => {
            if key < i64::from(i32::MIN) || key > i64::from(i32::MAX) {
                None
            } else {
                Some(sift_abi::datum::from_i32(key as i32) as u64)
            }
        }
        _ => Some(key as u64),
    }
}
pub(super) fn entity_pk_i64(pk_type: u32, val: u64) -> i64 {
    if pk_type == PDL_INT8OID {
        val as i64
    } else if pk_type == PDL_INT4OID {
        i64::from(val as u32 as i32)
    } else {
        i64::from(val as u16 as i16)
    }
}
pub(super) fn entity_eq(pk_type: u32) -> u32 {
    if pk_type == PDL_INT8OID {
        PDL_F_INT8EQ
    } else if pk_type == PDL_INT4OID {
        PDL_F_INT4EQ
    } else {
        PDL_F_INT2EQ
    }
}
pub(super) fn entity_btree_matches(
    r: &CPdlListLookupResolved,
    idx: &sift_abi::HostRel,
    ty: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let indkey = sift_pdl_indkey(idx.as_ptr().cast());
        if *indkey != r.entity_pk || sift_pdl_has_predicate(idx.as_ptr().cast()) != 0 {
            return Ok(false);
        }
        let opfam = *(sift_pdl_opfamily(idx.as_ptr().cast()));
        let om = sift_pdl_pg_get_opfamily_member(PDL_BTEQUAL_STRAT, u64::from(opfam), u64::from(ty), u64::from(ty))?;
        let op = om as u32;
        if op == 0 {
            return Ok(false);
        }
        Ok(sift_pg_base::pg::guarded::get_opcode(op)? == entity_eq(ty))
    }
}
pub(super) fn entity_open_index(
    r: &CPdlListLookupResolved,
    snap: Option<&sift_abi::HostSnap>,
    result: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let at = sift_pdl_pg_get_atttype(i64::from(r.entity_pk), u64::from(rel_oid(r.heap[0].cast())))?;
    let bt = sift_pdl_pg_get_base_type(at)?;
    let ty = bt as u32;
    let (ok, idx) = list_lookup_open_index_rs(r.unique, false)?;
    if !ok {
        return Ok(false);
    }
    unsafe {
        let mut blocked = false;
        if !idx.is_null() {
            let idx_r = &*idx.cast::<sift_abi::HostRel>();
            if sift_pdl_btree_usable(idx.cast(), snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr())) != 0
                && entity_btree_matches(r, idx_r, ty)?
            {
                *result = idx;
                return Ok(true);
            }
            if sift_pdl_xmin_pending(idx.cast(), snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr())) != 0
                && entity_btree_matches(r, idx_r, ty)?
            {
                blocked = true;
            }
            sift_pdl_pg_index_close(idx.cast(), PDL_ACCESS_SHARE_LOCK)?;
        }
        let il = sift_pdl_pg_relation_get_index_list(r.heap[0].cast())?;
        let oids = il;
        for oid in sift_pg_base::pg::ast::list_iter_oid(oids.cast()) {
            if oid == r.unique {
                continue;
            }
            let (ok2, idx2) = list_lookup_open_index_rs(oid, false)?;
            if !ok2 {
                blocked = true;
                continue;
            }
            if !idx2.is_null() {
                let idx2_r = &*idx2.cast::<sift_abi::HostRel>();
                if sift_pdl_btree_usable(idx2.cast(), snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr())) != 0
                    && entity_btree_matches(r, idx2_r, ty)?
                {
                    *result = idx2;
                    break;
                }
                if sift_pdl_xmin_pending(idx2.cast(), snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr())) != 0
                    && entity_btree_matches(r, idx2_r, ty)?
                {
                    blocked = true;
                }
                sift_pdl_pg_index_close(idx2.cast(), PDL_ACCESS_SHARE_LOCK)?;
            }
        }
        list_free_pg(oids.cast())?;
        Ok(!(*result).is_null() || !blocked)
    }
}
pub(super) fn scan_entity_fallback(c: &mut CDerivedListCache) -> Result<bool, SiftError> {
    unsafe {
        let c_ptr = ptr::from_mut(c);
        let r = &*(&raw const c.r).cast::<CPdlListLookupResolved>();
        let heap = r.heap[0];
        if rel_nblocks(heap.cast()) > DERIVED_LOOKUP_HEAP_PAGES {
            return Ok(false);
        }
        let ptrs = cache_ptrs(c_ptr.cast());
        let pk_type = core::ptr::read_unaligned(ptrs[1].cast::<u32>());
        let hc = sift_pdl_pg_hash_create(
            256,
            c"sift derived entity fallback".as_ptr().cast(),
            c.cx.cast(),
            size_of::<i64>() as u64,
            size_of::<EntityFullEntry>() as u64,
        )?;
        let entity_full = hc;
        *ptrs[3].cast::<*mut c_void>() = entity_full;
        let bs = sift_pdl_pg_table_beginscan(heap.cast(), c.snap.cast())?;
        let scan = bs;
        let sl = sift_pdl_pg_table_slot_create(heap.cast(), core::ptr::null_mut())?;
        let slot = sl;
        let mut ok = true;
        loop {
            let nx = sift_pdl_pg_table_scan_getnextslot(scan, slot)?;
            if nx == 0 {
                break;
            }
            let ga = sift_pdl_pg_slot_getattr(i64::from(r.entity_pk), slot)?;
            if ga.1 != 0 {
                continue;
            }
            let pk_val = ga.0;
            let ne = sift_pdl_pg_hash_get_num_entries(entity_full);
            if ne >= ENTITY_CACHE_MAX || sift_pdl_validation_room(c_ptr.cast(), (SIFT_MEM_MAX_BLOCK) as usize) == 0 {
                ok = false;
                break;
            }
            let key = entity_pk_i64(pk_type, pk_val);
            let hs = sift_pdl_pg_hash_search(true, entity_full, (&raw const key).cast())?;
            if hs.1 != 0 {
                ok = false;
                break;
            }
            let entry = hs.0.cast::<EntityFullEntry>();
            let aa = sift_pdl_pg_slot_getattr(i64::from(r.entity_attr), slot)?;
            let attr = if aa.1 != 0 {
                ENTITY_ATTR_NULL
            } else {
                derived_str_intern_datum_rs(c_ptr.cast(), aa.0, c.entity_wide_cx.as_ref(), DERIVED_DICT_BYTES)?
            };
            if attr.is_null() {
                ok = false;
                break;
            }
            (*entry).attr = attr;
        }
        sift_pdl_pg_exec_drop_single_tuple_table_slot(slot)?;
        sift_pdl_pg_table_endscan(scan)?;
        Ok(ok)
    }
}
pub(super) fn entity_ensure_scan(
    c: &mut CDerivedListCache,
    sk: &mut sift_pg_sys::pg::ScanKeyData,
) -> Result<(), SiftError> {
    unsafe {
        let c_ptr = ptr::from_mut(c);
        let ptrs = cache_ptrs(c_ptr.cast());
        let r = &*(&raw const c.r).cast::<CPdlListLookupResolved>();
        let scan_ptr = ptrs[2];
        #[repr(C)]
        struct CacheScanInit {
            _head: [u8; 504],
            init: bool,
        }
        const _: () = assert!(core::mem::offset_of!(CacheScanInit, init) == 504);
        let init_flag = &raw mut (*c_ptr.cast::<CacheScanInit>()).init;
        if !(*init_flag) {
            let _ = sift_pdl_pg_ixscan_init2(
                i64::from(r.entity_pk),
                i64::from(r.entity_attr),
                scan_ptr,
                r.heap[0],
                c.entity_idx.cast(),
                c.snap.cast(),
            )?;
            *init_flag = true;
        }
        sift_pdl_pg_ixscan_rescan(scan_ptr, ptr::from_mut(sk).cast())
    }
}
pub(super) fn derived_header(r: &CPdlListLookupResolved, view: &CDerivedListBuildView) -> CPdlDerivedListHdr {
    let mut h = <CPdlDerivedListHdr as sift_pg_base::zero::FromZeros>::new_zeroed();
    let hp = &raw mut h;
    unsafe {
        let hp = &mut *hp;
        hp.magic = SIFT_DERIVED_MAGIC;
        hp.version = SIFT_DERIVED_VERSION as u16;
        hp.entity_relid = rel_oid(r.heap[0].cast());
        hp.entity_jrnl_oid = rel_oid(r.journal[0].cast());
        hp.entity_rel_loc = rel_loc(sift_pg_base::pg::held(r.heap[0].cast::<sift_abi::HostRel>()));
        hp.entity_jrnl_loc = rel_loc(sift_pg_base::pg::held(r.journal[0].cast::<sift_abi::HostRel>()));
        hp.entity_stamp = view.stamps.stamp[0];
        hp.lookup_relid = rel_oid(r.heap[1].cast());
        hp.lookup_jrnl_oid = rel_oid(r.journal[1].cast());
        hp.lookup_rel_loc = rel_loc(&*r.heap[1].cast::<sift_abi::HostRel>());
        hp.lookup_jrnl_loc = rel_loc(&*r.journal[1].cast::<sift_abi::HostRel>());
        hp.lookup_stamp = view.stamps.stamp[1];
        hp.fk_leaf = r.fk as i16;
        hp.list_group1 = (r.group + 1) as i16;
        hp.bypass_leaf = r.bypass as i16;
        hp.n_out = if r.out[1] != 0 { 2 } else { 1 };
        hp.raw_key_leaf = [r.raw[0] as i16, r.raw[1] as i16];
        hp.out_attnum = r.out;
        hp.entity_pk_attnum = r.entity_pk;
        hp.entity_attr_attnum = r.entity_attr;
        hp.lk_attr_attnum = r.lk_attr;
        hp.lk_key_attnum = r.key;
    }
    h
}
pub(super) fn take_stamps(
    r: &CPdlListLookupResolved,
    snap: *mut sift_abi::HostSnap,
    latest: bool,
    stamps: &mut [SiftConnStamp; 2],
) -> Result<u64, SiftError> {
    for i in 0..2 {
        let a =
            sift_pdl_pg_f2_journal_take(r.heap[i], r.journal[i], snap, (&raw mut stamps[i]).cast(), u64::from(latest))?;
        if a != PDL_CONN_OK {
            return Ok(a);
        }
    }
    Ok(PDL_CONN_OK)
}
pub(super) fn where_attrs_mask(qual: Option<&sift_abi::PgList>) -> Result<u64, SiftError> {
    let attnos =
        sift_pdl_pg_pull_varattnos(qual.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(), ptr::null_mut())?;
    let mut mask = 0u64;
    for x in unsafe { sift_pg_base::pg::ast::bms_iter(attnos.cast()) } {
        let col = x + PDL_FIRST_LOW_ATTNO;
        if col <= 0 || col > 64 {
            bms_free_pg(attnos)?;
            return Ok(u64::MAX);
        }
        mask |= journal_attr(col as i16);
    }
    bms_free_pg(attnos)?;
    Ok(mask)
}
pub(super) fn lookup_attrs_mask(
    h: &CPdlDerivedListHdr,
    index: Option<&sift_abi::HostRel>,
    lookup_heap: Option<&sift_abi::HostRel>,
    where_str: *const c_char,
    where_qual: Option<&sift_abi::PgList>,
) -> Result<u64, SiftError> {
    f2c_phase_visit(159);
    let mut lookup = {
        crate::host::sift_rs_lookup_hdr_attrs_mask(
            h.lk_attr_attnum,
            h.lk_key_attnum[0],
            h.lk_key_attnum[1],
            h.n_out,
            h.out_attnum[0],
            h.out_attnum[1],
        )
    };
    if where_qual.is_some() {
        lookup |= where_attrs_mask(where_qual)?;
    } else if h.where_str_len != 0 || !where_str.is_null() {
        if !where_str.is_null() && !index.is_none() && !lookup_heap.is_none() {
            let cur = sift_pdl_current_context();
            let tmp = mcxt_create(cur, c"sift lookup where attrs", false)?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(tmp) };
            let mut qual = ptr::null_mut();
            let res = list_lookup_predicate_rs(
                index,
                lookup_heap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                where_str,
                &mut qual,
            );
            match res {
                Ok(true) => {
                    lookup |= where_attrs_mask(unsafe { qual.cast::<sift_abi::PgList>().as_ref() })?;
                }
                Ok(false) => {
                    lookup = u64::MAX;
                }
                Err(e) => {
                    drop(_mcxt);
                    let _ = mcxt_delete(tmp);
                    return Err(e);
                }
            }
            drop(_mcxt);
            mcxt_delete(tmp)?;
        } else {
            lookup = u64::MAX;
        }
    }
    Ok(lookup)
}
pub(super) fn rel_loc_eq(loc: [u32; 3], rel: &sift_abi::HostRel) -> bool {
    loc[0] == sift_pdl_tablespace(rel.as_ptr().cast())
        && loc[1] == sift_pdl_database(rel.as_ptr().cast())
        && loc[2] == sift_pdl_rel_number(rel.as_ptr().cast())
}
pub(super) fn unchanged_rel(
    heap_oid: u32,
    jrnl_oid: u32,
    heap_loc: [u32; 3],
    jrnl_loc: [u32; 3],
    stamp: Option<&SiftConnStamp>,
    snap: &sift_abi::HostSnap,
    attrs: u64,
    lookup_dlp: Option<&SiftDerivedListPart>,
) -> Result<bool, SiftError> {
    let l1 = sift_pdl_pg_conditional_lock_relation_oid(u64::from(heap_oid), PDL_ACCESS_SHARE_LOCK)?;
    if l1 == 0 {
        return Ok(false);
    }
    let l2 = sift_pdl_pg_conditional_lock_relation_oid(u64::from(jrnl_oid), PDL_ACCESS_SHARE_LOCK)?;
    if l2 == 0 {
        sift_pdl_pg_unlock_relation_oid(u64::from(heap_oid), PDL_ACCESS_SHARE_LOCK)?;
        return Ok(false);
    }
    let heap = sift_pdl_pg_try_table_open(u64::from(heap_oid), PDL_NO_LOCK)?;
    let journal =
        if !heap.is_null() { sift_pdl_pg_try_index_open(u64::from(jrnl_oid), PDL_NO_LOCK)? } else { ptr::null_mut() };
    let rls = sift_pdl_pg_agg_relid_has_rls(u64::from(heap_oid))?;
    let mut ok = !journal.is_null()
        && rls == 0
        && unsafe {
            rel_loc_eq(heap_loc, &*heap.cast::<sift_abi::HostRel>())
                && rel_loc_eq(jrnl_loc, &*journal.cast::<sift_abi::HostRel>())
                && list_lookup_journal_rs(&*journal.cast::<sift_abi::HostRel>(), heap_oid)?
        };
    if ok
        && !journal.is_null()
        && let Some(stamp) = stamp
    {
        let stamp_ptr = ptr::from_ref(stamp);
        let unc = sift_pdl_pg_jrnl_unchanged(heap, journal, stamp_ptr.cast(), snap.as_ptr())?;
        if unc == 0 {
            let mask = if let Some(dlp) = lookup_dlp {
                unsafe {
                    lookup_attrs_mask(
                        &*(&raw const dlp.hdr).cast::<CPdlDerivedListHdr>(),
                        dlp.source.cast::<sift_abi::HostRel>().as_ref(),
                        heap.cast::<sift_abi::HostRel>().as_ref(),
                        dlp.where_str,
                        None,
                    )?
                }
            } else {
                attrs
            };
            let unaf = sift_pdl_pg_f2_journal_unaffected(heap, journal, stamp_ptr.cast(), snap.as_ptr(), mask)?;
            ok = unaf != 0;
        }
    }
    if !journal.is_null() {
        sift_pdl_pg_index_close(journal, PDL_NO_LOCK)?;
    }
    if !heap.is_null() {
        sift_pdl_pg_table_close(heap, PDL_NO_LOCK)?;
    }
    if !ok {
        sift_pdl_pg_unlock_relation_oid(u64::from(jrnl_oid), PDL_ACCESS_SHARE_LOCK)?;
        sift_pdl_pg_unlock_relation_oid(u64::from(heap_oid), PDL_ACCESS_SHARE_LOCK)?;
    }
    Ok(ok)
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_pdl_pg_lookup_core: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    alter::sift_list_lookup_check_type as *const (),
    alter::sift_list_lookup_journal_alter as *const (),
    entity::sift_derived_cache_open as *const (),
    entity::sift_list_lookup_ddl as *const (),
    entity::sift_list_lookup_reset as *const (),
]);
