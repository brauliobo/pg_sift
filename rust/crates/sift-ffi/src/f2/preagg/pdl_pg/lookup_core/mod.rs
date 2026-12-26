//! Pure-Rust port of `src/host_pg/f2_lookup_pg.c` and `src/host_pg/f2_lookup_pg_cache.c`:
//! MVCC locks, journal dirty-views, entity cache/fallback/prefetch, cache open/view,
//! and `pg_depend` DDL/reset/alter/check_type hooks.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use super::lookup_ddl::{
    list_lookup_journal_rs, list_lookup_open_index_rs, list_lookup_option_ptr,
    list_lookup_parse_rs, list_lookup_predicate_rs, list_lookup_resolve_rs,
    list_lookup_resolved_close_rs, list_lookup_source_rs,
};
use super::lookup_probe::{
    derived_lookup_open_probe_rs, derived_lookup_plan_rs, derived_qual_direct_rs,
    derived_scan_lookup_rs,
};
use super::*;
use crate::f2::preagg::api::abi::{CColSchema, CListLookupSource};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::derived_abi::SiftConnStamp;
use crate::f2::preagg::lookup_cache_rs::{
    sift_derived_cache_close, sift_derived_lookup_cache_init, sift_rs_lookup_cache_reset_cb,
    sift_rs_lookup_entity_cache_erase, sift_rs_lookup_entity_cache_put, sift_rs_lookup_str_intern,
};
use crate::f2::preagg::lookup_deps::{
    SiftDerivedListHdr, SiftDerivedListPart, sift_lookup_spec_sig,
};
use crate::f2::preagg::lookup_host_rs::{
    CDerivedListCache, CLookupDirtyView, sift_host_lookup_begin_open,
};
use crate::f2::preagg::lookup_rdep::sift_derived_list_refs_current;
use crate::f2::preagg::lookup_read_api::{
    sift_derived_list_load_deps, sift_derived_list_matches_view, sift_rs_derived_list_decode_api,
};
use crate::f2::storage::lookup::codecs::sift_rs_lookup_raw_decode_api;
use crate::f2::storage::lookup::route::CDerivedListBuildView;

#[repr(C)]
pub(super) struct PkMeta {
    pub(super) ty: u32,
    pub(super) eq: u32,
    pub(super) typlen: i16,
    pub(super) byval: bool,
    pub(super) align: u8,
}

#[repr(C)]
pub(in crate::f2::preagg::pdl_pg) struct ExecFields {
    pub(in crate::f2::preagg::pdl_pg) estate: *mut c_void,
    pub(in crate::f2::preagg::pdl_pg) qual: *mut c_void,
    pub(in crate::f2::preagg::pdl_pg) slot: *mut c_void,
    pub(in crate::f2::preagg::pdl_pg) qual_direct: bool,
}

mod part1;
pub use self::part1::*;
mod part2;
pub use self::part2::*;
mod part3;

pub(super) use crate::f2::preagg::common::{DERIVED_DICT_BYTES, STR_POOL_BYTES};
pub(super) const ENTITY_CACHE_MAX: u64 = 262_144;
pub(super) const ENTITY_BATCH_MAX: usize = 512;
pub(super) use crate::f2::consts::SIFT_DERIVED_MAGIC;
pub(super) use crate::f2::preagg::common::{DERIVED_LOOKUP_HEAP_PAGES, SIFT_MEM_MAX_BLOCK};
pub(super) const SIFT_DERIVED_VERSION: u32 = 1;
pub(super) const SIFT_LDEP_HDR_BYPASS_ONLY: u32 = 1 << 0;

pub(super) use crate::f2::consts::SIFT_PAG_DERIVED_CARD;
pub(super) const ENTITY_ATTR_NULL: *const c_void = 1usize as *const c_void;

#[inline]
pub(super) fn journal_attr(att: i16) -> u64 {
    if att > 0 && att <= 64 {
        1u64 << ((att - 1) as u32)
    } else {
        0
    }
}

#[inline]
pub(super) fn kj_make_spec(lk_attr: i16, k0: i16, k1: i16) -> u64 {
    (1u64 << 48)
        | (u64::from(lk_attr as u16) << 32)
        | (u64::from(k0 as u16) << 16)
        | u64::from(k1 as u16)
}

pub(super) use crate::f2::storage::root::journal::prims::CJournalDirty;
const _: () = assert!(size_of::<CJournalDirty>() == 88);

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct EntityFullEntry {
    key: i64,
    attr: *const c_void,
}

#[repr(C)]
pub(super) struct OldLookupDeps {
    table: [u32; 2],
    fact: u32,
    predicate: *mut c_void,
    expressions: *mut c_void,
    standalone: bool,
}

pub(crate) fn cache_ptrs(c: *const c_void) -> [*mut c_void; 11] {
    let mut out: [*mut c_void; 11] = [ptr::null_mut(); 11];
    qb(1, c, out.as_mut_ptr().cast(), 11);
    out
}

pub(crate) fn derived_str_intern_datum_rs(
    c: *mut c_void,
    value: u64,
    fallback_cx: *mut c_void,
    budget: usize,
) -> Result<*const c_void, SiftError> {
    let sz = call_b(2, &[], &[value], &[3, 7])?;
    let len = (sz.u[0] as u32).saturating_sub(4);
    let str_sz = 8usize + (len as usize) + 1;
    if (len as usize) + 4 > DERIVED_DICT_BYTES || (fallback_cx.is_null() && str_sz > STR_POOL_BYTES)
    {
        return Ok(ptr::null());
    }
    let dt = call_b(2, &[], &[value], &[3, 8])?;
    let t = dt.p[0];
    let data = dt.p[1].cast::<c_char>();
    let copied = dt.u[2] != 0;
    let s = unsafe { sift_rs_lookup_str_intern(c.cast(), data, len, fallback_cx, budget) };
    if copied {
        pfree_pg(t)?;
    }
    Ok(s.cast())
}

pub(super) fn entity_key_datum(pk_type: u32, key: i64) -> Option<u64> {
    match pk_type {
        PDL_INT2OID => {
            if key < i64::from(i16::MIN) || key > i64::from(i16::MAX) {
                None
            } else {
                Some((key as i16) as u16 as u64)
            }
        }
        PDL_INT4OID => {
            if key < i64::from(i32::MIN) || key > i64::from(i32::MAX) {
                None
            } else {
                Some((key as i32) as u32 as u64)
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
    idx: *mut c_void,
    ty: u32,
) -> Result<bool, SiftError> {
    let indkey = qa(0, idx, ptr::null(), 16) as *const i16;
    if unsafe { *indkey } != r.entity_pk || qb(1, idx, ptr::null(), 3) != 0 {
        return Ok(false);
    }
    let opfam = unsafe { *(qa(0, idx, ptr::null(), 19) as *const u32) };
    let om = call_b(
        1,
        &[],
        &[u64::from(opfam), u64::from(ty), u64::from(ty)],
        &[5, 9, PDL_BTEQUAL_STRAT],
    )?;
    let op = om.u[0] as u32;
    if op == 0 {
        return Ok(false);
    }
    let oc = call_b(1, &[], &[u64::from(op)], &[5, 10])?;
    Ok(oc.u[0] as u32 == entity_eq(ty))
}

pub(super) fn entity_open_index(
    r: &CPdlListLookupResolved,
    snap: *mut c_void,
    result: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let at = call_b(
        1,
        &[],
        &[u64::from(rel_oid(r.heap[0]))],
        &[5, 3, i64::from(r.entity_pk)],
    )?;
    let bt = call_b(1, &[], &[at.u[0]], &[5, 2])?;
    let ty = bt.u[0] as u32;
    let (ok, idx) = list_lookup_open_index_rs(r.unique, false)?;
    if !ok {
        return Ok(false);
    }
    let mut blocked = false;
    if !idx.is_null() && qb(1, idx, snap, 1) != 0 && entity_btree_matches(r, idx, ty)? {
        *result = idx;
        return Ok(true);
    }
    if !idx.is_null() {
        if qb(1, idx, snap, 2) != 0 && entity_btree_matches(r, idx, ty)? {
            blocked = true;
        }
        rel_close_op(3, idx, PDL_ACCESS_SHARE_LOCK)?;
    }
    let il = call_a(4, &[r.heap[0]], &[], &[0])?;
    let oids = il.u[0] as *mut c_void;
    for i in 0..list_len(oids) {
        let oid = list_nth_oid(oids, i);
        if oid == r.unique {
            continue;
        }
        let (ok2, idx2) = list_lookup_open_index_rs(oid, false)?;
        if !ok2 {
            blocked = true;
            continue;
        }
        if !idx2.is_null() && qb(1, idx2, snap, 1) != 0 && entity_btree_matches(r, idx2, ty)? {
            *result = idx2;
            break;
        }
        if !idx2.is_null() {
            if qb(1, idx2, snap, 2) != 0 && entity_btree_matches(r, idx2, ty)? {
                blocked = true;
            }
            rel_close_op(3, idx2, PDL_ACCESS_SHARE_LOCK)?;
        }
    }
    list_free_pg(oids)?;
    Ok(!(*result).is_null() || !blocked)
}

pub(super) fn scan_entity_fallback(c: *mut CDerivedListCache) -> Result<bool, SiftError> {
    let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
    let heap = r.heap[0];
    if rel_nblocks(heap) > DERIVED_LOOKUP_HEAP_PAGES {
        return Ok(false);
    }
    let ptrs = cache_ptrs(c.cast());
    let pk_type = unsafe { *ptrs[1].cast::<u32>() };
    let hc = call_b(
        2,
        &[
            c"sift derived entity fallback".as_ptr().cast_mut().cast(),
            unsafe { (*c).cx },
        ],
        &[size_of::<i64>() as u64, size_of::<EntityFullEntry>() as u64],
        &[5, 0, 256],
    )?;
    let entity_full = hc.p[2];
    unsafe { *ptrs[3].cast::<*mut c_void>() = entity_full };
    let bs = call_b(2, &[heap, unsafe { (*c).snap }], &[], &[3, 0])?;
    let scan = bs.u[0] as *mut c_void;
    let sl = call_b(2, &[heap], &[], &[3, 3])?;
    let slot = sl.u[0] as *mut c_void;
    let mut ok = true;
    loop {
        let nx = call_b(2, &[scan, slot], &[], &[3, 1])?;
        if nx.u[0] == 0 {
            break;
        }
        let ga = call_b(2, &[slot], &[], &[3, 6, i64::from(r.entity_pk)])?;
        if ga.u[1] != 0 {
            continue;
        }
        let pk_val = ga.u[0];
        let ne = call_b(2, &[entity_full], &[], &[5, 2])?;
        if ne.u[0] >= ENTITY_CACHE_MAX
            || qb(1, c.cast(), SIFT_MEM_MAX_BLOCK as *const c_void, 5) == 0
        {
            ok = false;
            break;
        }
        let key = entity_pk_i64(pk_type, pk_val);
        let mut hs = SiftPdlArgs::default();
        hs.i[0] = 5;
        hs.i[1] = 1;
        hs.p[0] = entity_full;
        hs.p[1] = (&raw const key).cast_mut().cast();
        hs.i[2] = 1; // HASH_ENTER
        leaf_b(2, &mut hs)?;
        if hs.u[0] != 0 {
            ok = false;
            break;
        }
        let entry = hs.p[2].cast::<EntityFullEntry>();
        let aa = call_b(2, &[slot], &[], &[3, 6, i64::from(r.entity_attr)])?;
        let attr = if aa.u[1] != 0 {
            ENTITY_ATTR_NULL
        } else {
            derived_str_intern_datum_rs(
                c.cast(),
                aa.u[0],
                unsafe { (*c).entity_wide_cx },
                DERIVED_DICT_BYTES,
            )?
        };
        if attr.is_null() {
            ok = false;
            break;
        }
        unsafe { (*entry).attr = attr };
    }
    let _ds = call_b(2, &[slot], &[], &[3, 4])?;
    let _es = call_b(2, &[scan], &[], &[3, 2])?;
    Ok(ok)
}

pub(super) fn entity_ensure_scan(
    c: *mut CDerivedListCache,
    sk: *mut c_void,
) -> Result<(), SiftError> {
    let ptrs = cache_ptrs(c.cast());
    let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
    let scan_ptr = ptrs[2];
    let init_flag = unsafe { c.cast::<u8>().add(504).cast::<bool>() };
    if !unsafe { *init_flag } {
        let _ = call_b(
            2,
            &[scan_ptr, r.heap[0], unsafe { (*c).entity_idx }, unsafe {
                (*c).snap
            }],
            &[],
            &[4, 0, i64::from(r.entity_pk), i64::from(r.entity_attr)],
        )?;
        unsafe { *init_flag = true };
    }
    let mut rs = SiftPdlArgs::default();
    rs.i[0] = 4;
    rs.i[1] = 1;
    rs.p[0] = scan_ptr;
    rs.p[1] = sk;
    leaf_b(2, &mut rs)
}

pub(super) fn derived_header(
    r: &CPdlListLookupResolved,
    view: &CDerivedListBuildView,
) -> CPdlDerivedListHdr {
    let mut h = unsafe { core::mem::zeroed::<CPdlDerivedListHdr>() };
    let hp = &raw mut h;
    unsafe {
        (*hp).magic = SIFT_DERIVED_MAGIC;
        (*hp).version = SIFT_DERIVED_VERSION as u16;
        (*hp).entity_relid = rel_oid(r.heap[0]);
        (*hp).entity_jrnl_oid = rel_oid(r.journal[0]);
        (*hp).entity_rel_loc = rel_loc(r.heap[0]);
        (*hp).entity_jrnl_loc = rel_loc(r.journal[0]);
        (*hp).entity_stamp = *(view.stamps_raw.as_ptr().add(16).cast::<SiftConnStamp>());
        (*hp).lookup_relid = rel_oid(r.heap[1]);
        (*hp).lookup_jrnl_oid = rel_oid(r.journal[1]);
        (*hp).lookup_rel_loc = rel_loc(r.heap[1]);
        (*hp).lookup_jrnl_loc = rel_loc(r.journal[1]);
        (*hp).lookup_stamp = *(view.stamps_raw.as_ptr().add(32).cast::<SiftConnStamp>());
        (*hp).fk_leaf = r.fk as i16;
        (*hp).list_group1 = (r.group + 1) as i16;
        (*hp).bypass_leaf = r.bypass as i16;
        (*hp).n_out = if r.out[1] != 0 { 2 } else { 1 };
        (*hp).raw_key_leaf = [r.raw[0] as i16, r.raw[1] as i16];
        (*hp).out_attnum = r.out;
        (*hp).entity_pk_attnum = r.entity_pk;
        (*hp).entity_attr_attnum = r.entity_attr;
        (*hp).lk_attr_attnum = r.lk_attr;
        (*hp).lk_key_attnum = r.key;
    }
    h
}

pub(super) fn take_stamps(
    r: &CPdlListLookupResolved,
    snap: *mut c_void,
    latest: bool,
    stamps: &mut [SiftConnStamp; 2],
) -> Result<u64, SiftError> {
    for i in 0..2 {
        let a = call_b(
            2,
            &[r.heap[i], r.journal[i], snap, (&raw mut stamps[i]).cast()],
            &[u64::from(latest)],
            &[0, 0],
        )?;
        if a.u[0] != PDL_CONN_OK {
            return Ok(a.u[0]);
        }
    }
    Ok(PDL_CONN_OK)
}

pub(super) fn where_attrs_mask(qual: *mut c_void) -> Result<u64, SiftError> {
    let mut attnos = ptr::null_mut();
    let pv = call_a(5, &[qual, attnos], &[], &[11])?;
    attnos = pv.p[1];
    let mut mask = 0u64;
    let mut x = -1;
    loop {
        x = bms_next(attnos, x);
        if x < 0 {
            break;
        }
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
    index: *mut c_void,
    lookup_heap: *mut c_void,
    where_str: *const c_char,
    where_qual: *mut c_void,
) -> Result<u64, SiftError> {
    f2c_phase_visit(159);
    let mut lookup = {
        crate::f2::storage::lookup::dict::sift_rs_lookup_hdr_attrs_mask(
            h.lk_attr_attnum,
            h.lk_key_attnum[0],
            h.lk_key_attnum[1],
            h.n_out,
            h.out_attnum[0],
            h.out_attnum[1],
        )
    };
    if !where_qual.is_null() {
        lookup |= where_attrs_mask(where_qual)?;
    } else if h.where_str_len != 0 || !where_str.is_null() {
        if !where_str.is_null() && !index.is_null() && !lookup_heap.is_null() {
            let cur = qa(1, ptr::null(), ptr::null(), 12) as *mut c_void;
            let tmp = mcxt_create(cur, c"sift lookup where attrs", false)?;
            let old = mcxt_switch(tmp)?;
            let mut qual = ptr::null_mut();
            let res = list_lookup_predicate_rs(index, lookup_heap, where_str, &mut qual);
            match res {
                Ok(true) => {
                    lookup |= where_attrs_mask(qual)?;
                }
                Ok(false) => {
                    lookup = u64::MAX;
                }
                Err(e) => {
                    let _ = mcxt_switch(old);
                    let _ = mcxt_delete(tmp);
                    return Err(e);
                }
            }
            mcxt_switch(old)?;
            mcxt_delete(tmp)?;
        } else {
            lookup = u64::MAX;
        }
    }
    Ok(lookup)
}

pub(super) fn rel_loc_eq(loc: [u32; 3], rel: *const c_void) -> bool {
    loc[0] == qa(0, rel, ptr::null(), 9) as u32
        && loc[1] == qa(0, rel, ptr::null(), 10) as u32
        && loc[2] == qa(0, rel, ptr::null(), 8) as u32
}

pub(super) fn unchanged_rel(
    heap_oid: u32,
    jrnl_oid: u32,
    heap_loc: [u32; 3],
    jrnl_loc: [u32; 3],
    stamp: *const SiftConnStamp,
    snap: *mut c_void,
    attrs: u64,
    lookup_dlp: *const SiftDerivedListPart,
) -> Result<bool, SiftError> {
    let l1 = call_a(3, &[], &[u64::from(heap_oid), PDL_ACCESS_SHARE_LOCK], &[10])?;
    if l1.u[0] == 0 {
        return Ok(false);
    }
    let l2 = call_a(3, &[], &[u64::from(jrnl_oid), PDL_ACCESS_SHARE_LOCK], &[10])?;
    if l2.u[0] == 0 {
        let _ul = call_a(3, &[], &[u64::from(heap_oid), PDL_ACCESS_SHARE_LOCK], &[11])?;
        return Ok(false);
    }
    let heap = rel_open_op(8, heap_oid, PDL_NO_LOCK, false)?;
    let journal = if !heap.is_null() {
        rel_open_op(7, jrnl_oid, PDL_NO_LOCK, false)?
    } else {
        ptr::null_mut()
    };
    let rls = call_b(2, &[], &[u64::from(heap_oid)], &[0, 16])?;
    let mut ok = !journal.is_null()
        && rel_loc_eq(heap_loc, heap)
        && rel_loc_eq(jrnl_loc, journal)
        && rls.u[0] == 0
        && list_lookup_journal_rs(journal, heap_oid)?;
    if ok && !stamp.is_null() {
        let unc = call_b(
            2,
            &[heap, journal, stamp.cast_mut().cast(), snap],
            &[],
            &[0, 1],
        )?;
        if unc.u[0] == 0 {
            let mask = if !lookup_dlp.is_null() {
                let dlp = unsafe { &*lookup_dlp };
                lookup_attrs_mask(
                    unsafe { &*(&raw const dlp.hdr).cast::<CPdlDerivedListHdr>() },
                    dlp.source,
                    heap,
                    dlp.where_str,
                    ptr::null_mut(),
                )?
            } else {
                attrs
            };
            let unaf = call_b(
                2,
                &[heap, journal, stamp.cast_mut().cast(), snap],
                &[mask],
                &[0, 2],
            )?;
            ok = unaf.u[0] != 0;
        }
    }
    if !journal.is_null() {
        rel_close_op(3, journal, PDL_NO_LOCK)?;
    }
    if !heap.is_null() {
        rel_close_op(1, heap, PDL_NO_LOCK)?;
    }
    if !ok {
        let _u1 = call_a(3, &[], &[u64::from(jrnl_oid), PDL_ACCESS_SHARE_LOCK], &[11])?;
        let _u2 = call_a(3, &[], &[u64::from(heap_oid), PDL_ACCESS_SHARE_LOCK], &[11])?;
    }
    Ok(ok)
}
