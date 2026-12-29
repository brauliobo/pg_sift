use crate::f2::preagg::pdl::lookup::{
    sift_derived_str_hash, sift_host_lookup_entity_full_find, sift_host_lookup_free_estate,
};
use crate::f2::preagg::pdl::preagg::sift_r3_chunk_ctx;
pub use sift_pg_agg_abi::externs::index_endscan;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
unsafe fn sift_host_lookup_entity_probe_one(
    c: *mut sift_abi::HostLookupCache,
    key: i64,
) -> *const c_void {
    unsafe { crate::f2::preagg::pdl::lookup::sift_host_lookup_entity_probe_one(c.cast(), key) }
}
#[inline]
unsafe fn sift_derived_cache_prefetch_fks(
    c: *mut sift_abi::HostLookupCache,
    fks: *mut i64,
    nfks: c_int,
    scratch_cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        crate::f2::preagg::pdl::lookup::sift_derived_cache_prefetch_fks(
            c.cast(),
            fks,
            nfks,
            scratch_cx,
        )
    }
}
#[inline]
unsafe fn sift_list_lookup_resolved_close(r: *mut sift_abi::HostLookupCache, lockmode: c_int) {
    unsafe {
        crate::f2::preagg::pdl::lookup_ddl::sift_list_lookup_resolved_close(r.cast(), lockmode)
    }
}
use crate::c::sift_host_free;
use crate::f2::consts::SIFT_MEM_INIT_BLOCK;
use crate::f2::preagg::common::SIFT_MEM_MAX_BLOCK;
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::host::{
    SiftRsLookupCollectPrefetchFksArgs, SiftRsLookupLruFindArgs, SiftRsLookupLruInsertArgs,
    host_alloc_bytes, sift_mem_would_exceed, sift_rs_entity_cache_erase, sift_rs_entity_cache_find,
    sift_rs_entity_cache_put, sift_rs_lookup_cache_free, sift_rs_lookup_collect_prefetch_fks,
    sift_rs_lookup_lru_evict, sift_rs_lookup_lru_find, sift_rs_lookup_lru_insert,
    sift_rs_lookup_lru_stats, sift_rs_str_pool_find, sift_rs_str_pool_insert,
};
use crate::preagg::lookup::read_api::{CDerivedLookupEntry, CDerivedLookupKey};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
const CACHE_ALIGNMENT: usize = sift_pg_base::abi::consts_shared::MAXIMUM_ALIGNOF as usize;
use crate::f2::preagg::common::{DERIVED_DICT_BYTES, STR_POOL_BYTES};
const LOOKUP_CACHE_MAX_ENTRIES: usize = 262_144;
const LOOKUP_CACHE_BYTES: usize = DERIVED_DICT_BYTES + (2 << 20);
const LOOKUP_HEAP_CACHE_BYTES: usize = DERIVED_DICT_BYTES + (4 << 20);
const OFF_VALIDATION: usize = 0;
const OFF_ENTRY_CX: usize = 8;
const OFF_RS_CACHE: usize = 40;
const OFF_STR_CX: usize = 48;
const OFF_LOOKUP_CX: usize = 56;
const OFF_SCAN_CX: usize = 64;
const OFF_SCRATCH_CX: usize = 72;
const OFF_RESOLVED: usize = 80;
const OFF_HDR_N_OUT: usize = 184 + 110;
const OFF_ENTRY_SNAP: usize = 368;
const OFF_ENTITY_WIDE_CX: usize = 392;
const OFF_ENTITY_IDX: usize = 400;
const OFF_ENTITY_SCAN: usize = 424;
const OFF_ENTITY_SCAN_INIT: usize = 504;
const OFF_ENTITY_FULL: usize = 512;
const OFF_LAST_FK: usize = 520;
const OFF_LAST_ATTR: usize = 528;
const OFF_LAST_FK_VALID: usize = 536;
const OFF_BTREE: usize = 544;
const OFF_LOOKUP_SCAN: usize = 1144;
const OFF_ESTATE: usize = 1152;
const COLIN_OFF_I: usize = 8;
const COLIN_OFF_ISNULL: usize = 40;
const COLIN_OFF_TAG: usize = 48;
#[inline]
const fn maxalign(n: usize) -> usize {
    (n + (CACHE_ALIGNMENT - 1)) & !(CACHE_ALIGNMENT - 1)
}
#[inline]
const fn str_size(len: u32) -> usize {
    8 + (len as usize) + 1
}
#[inline]
const fn cache_charge(need: usize) -> usize {
    let a = maxalign(need) + SIFT_MEM_INIT_BLOCK;
    if a > SIFT_MEM_MAX_BLOCK as usize {
        a
    } else {
        SIFT_MEM_MAX_BLOCK as usize
    }
}
#[inline]
fn entity_attr_null() -> *const c_void {
    core::ptr::without_provenance::<c_void>(1)
}
#[inline]
unsafe fn read_ptr(base: *const sift_abi::HostLookupCache, off: usize) -> *mut c_void {
    unsafe { *base.byte_add(off).cast::<*mut c_void>() }
}
#[inline]
unsafe fn write_ptr(base: *mut sift_abi::HostLookupCache, off: usize, val: *mut u8) {
    unsafe { *base.byte_add(off).cast::<*mut c_void>() = val.cast() };
}
use crate::f2::preagg::common::{
    MemoryContextAlloc, MemoryContextDelete, MemoryContextMemAllocated, MemoryContextReset,
    UnregisterSnapshot, index_close,
};
use crate::host::sift_ixscan_end;
#[inline]
unsafe fn validation_room(c: *const sift_abi::HostLookupCache, reserve: usize) -> bool {
    unsafe {
        let v = read_ptr(c, OFF_VALIDATION);
        v.is_null() || !sift_mem_would_exceed(v.cast(), reserve)
    }
}
#[inline]
unsafe fn cache_room(cx: *mut sift_abi::HostMemCtx, need: usize, budget: usize) -> bool {
    unsafe { MemoryContextMemAllocated(cx.cast(), true) + cache_charge(need) <= budget }
}
unsafe fn str_make(
    cx: *mut sift_abi::HostMemCtx,
    p: *const c_char,
    len: u32,
    hash: u32,
) -> *mut c_void {
    unsafe {
        let s = MemoryContextAlloc(cx.cast(), str_size(len)).cast::<u8>();
        *s.cast::<u32>() = len;
        core::ptr::write_unaligned(s.add(4).cast::<u32>(), hash);
        if len > 0 {
            ptr::copy_nonoverlapping(p.cast::<u8>(), s.add(8), len as usize);
        }
        *s.add(8 + len as usize) = 0;
        s.cast()
    }
}
pub unsafe fn sift_rs_lookup_str_intern(
    c: *mut sift_abi::HostLookupCache,
    p: *const c_char,
    len: u32,
    fallback_cx: *mut sift_abi::HostMemCtx,
    budget: usize,
) -> *const c_void {
    unsafe {
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        let mut existing = ptr::null();
        pg_global::result(|| sift_rs_str_pool_find(rs_cache, p, len, &mut existing));
        if !existing.is_null() {
            return existing;
        }
        let need = str_size(len);
        let reserve = cache_charge(need);
        let str_cx = read_ptr(c, OFF_STR_CX);
        if MemoryContextMemAllocated(str_cx.cast(), true) + reserve <= STR_POOL_BYTES
            && validation_room(c, reserve)
        {
            let h = sift_derived_str_hash(p, len);
            let atom = str_make(str_cx.cast(), p, len, h);
            pg_global::result(|| {
                sift_rs_str_pool_insert(rs_cache, atom.cast::<c_char>().add(8), len, atom)
            });
            return atom;
        }
        if fallback_cx.is_null()
            || !validation_room(c, reserve)
            || (budget != 0 && !cache_room(fallback_cx.cast(), need, budget))
        {
            return ptr::null();
        }
        let h = sift_derived_str_hash(p, len);
        str_make(fallback_cx.cast(), p, len, h)
    }
}
pub unsafe fn sift_rs_lookup_entity_cache_put(
    c: *mut sift_abi::HostLookupCache,
    key: i64,
    attr: *const c_void,
) {
    unsafe {
        let allow_grow = validation_room(c, cache_charge(4096));
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        pg_global::result(|| sift_rs_entity_cache_put(rs_cache, key, attr, allow_grow));
    }
}
pub unsafe fn sift_rs_lookup_entity_cache_erase(c: *mut sift_abi::HostLookupCache, key: i64) {
    unsafe {
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        pg_global::result(|| sift_rs_entity_cache_erase(rs_cache, key));
    }
}
pub unsafe fn sift_derived_cache_prefetch_entities(
    c: *mut sift_abi::HostLookupCache,
    fk: *const c_void,
    flag: *const c_void,
    nrows: c_int,
    selected: *const bool,
    granule_cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        if read_ptr(c, OFF_ENTITY_IDX).is_null() || nrows <= 0 {
            return;
        }
        let old = MemoryContextSwitchTo(granule_cx);
        let miss =
            host_alloc_bytes((nrows as usize) * core::mem::size_of::<i64>(), false).cast::<i64>();
        let mut nmiss: c_int = 0;
        let fk_i = *fk.byte_add(COLIN_OFF_I).cast::<*const i64>();
        let fk_null = *fk.byte_add(COLIN_OFF_ISNULL).cast::<*const bool>();
        let flag_null = if !flag.is_null() {
            *flag.byte_add(COLIN_OFF_ISNULL).cast::<*const bool>()
        } else {
            ptr::null()
        };
        let flag_tag = if !flag.is_null() {
            *flag.byte_add(COLIN_OFF_TAG).cast::<*const u8>()
        } else {
            ptr::null()
        };
        pg_global::result(|| {
            sift_rs_lookup_collect_prefetch_fks(SiftRsLookupCollectPrefetchFksArgs {
                fks: fk_i,
                fk_nulls: fk_null,
                has_flag: !flag.is_null(),
                flag_nulls: flag_null,
                flag_tags: flag_tag,
                selected,
                nrows,
                out_fks: miss,
                out_n: &mut nmiss,
            })
        });
        sift_derived_cache_prefetch_fks(c, miss, nmiss, granule_cx);
        let _ = MemoryContextSwitchTo(old);
    }
}
pub unsafe fn sift_derived_cache_entity(
    c: *mut sift_abi::HostLookupCache,
    fk: i64,
    out: *mut *const c_void,
) -> bool {
    unsafe {
        let base = c.cast::<u8>();
        let last_fk_valid = *base.add(OFF_LAST_FK_VALID).cast::<bool>();
        let last_fk = core::ptr::read_unaligned(base.add(OFF_LAST_FK).cast::<i64>());
        let attr = if last_fk_valid && last_fk == fk {
            *base.add(OFF_LAST_ATTR).cast::<*const c_void>()
        } else {
            if !read_ptr(c, OFF_ENTITY_IDX).is_null() {
                MemoryContextReset(read_ptr(c, OFF_ENTITY_WIDE_CX).cast());
            }
            let entity_full = read_ptr(c, OFF_ENTITY_FULL);
            let mut found = if !entity_full.is_null() {
                sift_host_lookup_entity_full_find(entity_full, fk)
            } else {
                let mut a = ptr::null();
                let rs_cache = read_ptr(c, OFF_RS_CACHE);
                pg_global::result(|| sift_rs_entity_cache_find(rs_cache, fk, &mut a));
                a
            };
            if found.is_null() {
                found = sift_host_lookup_entity_probe_one(c, fk);
            }
            core::ptr::write_unaligned(base.add(OFF_LAST_FK).cast::<i64>(), fk);
            *base.add(OFF_LAST_ATTR).cast::<*const c_void>() = found;
            *base.add(OFF_LAST_FK_VALID).cast::<bool>() = true;
            found
        };
        *out = if attr == entity_attr_null() {
            ptr::null()
        } else {
            attr
        };
        !attr.is_null()
    }
}
pub(crate) unsafe fn sift_derived_cache_end_scans(c: *mut sift_abi::HostLookupCache) {
    unsafe {
        if c.is_null() {
            return;
        }
        let base = c.cast::<u8>();
        if *base.add(OFF_ENTITY_SCAN_INIT).cast::<bool>() {
            sift_ixscan_end(base.add(OFF_ENTITY_SCAN).cast());
            *base.add(OFF_ENTITY_SCAN_INIT).cast::<bool>() = false;
        }
        let lscan = read_ptr(c, OFF_LOOKUP_SCAN);
        if !lscan.is_null() {
            index_endscan(lscan.cast());
            write_ptr(c, OFF_LOOKUP_SCAN, ptr::null_mut());
        }
        let scan_cx = read_ptr(c, OFF_SCAN_CX);
        if !scan_cx.is_null() {
            MemoryContextReset(scan_cx.cast());
        }
    }
}
pub unsafe extern "C" fn sift_derived_cache_close(c: *mut sift_abi::HostLookupCache, lock: c_int) {
    unsafe {
        if c.is_null() {
            return;
        }
        sift_derived_cache_end_scans(c);
        let estate = read_ptr(c, OFF_ESTATE);
        if !estate.is_null() {
            sift_host_lookup_free_estate(estate.cast());
        }
        let btree = read_ptr(c, OFF_BTREE);
        if !btree.is_null() {
            index_close(btree.cast(), lock);
        }
        let entity_idx = read_ptr(c, OFF_ENTITY_IDX);
        if !entity_idx.is_null() {
            index_close(entity_idx.cast(), lock);
        }
        sift_list_lookup_resolved_close(c.byte_add(OFF_RESOLVED), lock);
        let snap = read_ptr(c, OFF_ENTRY_SNAP);
        if !snap.is_null() {
            UnregisterSnapshot(snap.cast());
        }
        MemoryContextDelete(read_ptr(c, OFF_ENTRY_CX).cast());
    }
}
pub unsafe extern "C" fn sift_rs_lookup_cache_reset_cb(arg: *mut sift_abi::HostLookupCache) {
    unsafe {
        let rs_cache = read_ptr(arg, OFF_RS_CACHE);
        if !rs_cache.is_null() {
            sift_rs_lookup_cache_free(rs_cache);
            write_ptr(arg, OFF_RS_CACHE, ptr::null_mut());
        }
    }
}
pub(crate) fn sift_derived_lookup_cache_init(_c: *mut c_void) {}
pub unsafe fn sift_rs_lookup_find_entry(
    c: *mut sift_abi::HostLookupCache,
    key: *const CDerivedLookupKey,
) -> *mut CDerivedLookupEntry {
    unsafe {
        let k = &*key;
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        let has_btree = !read_ptr(c, OFF_BTREE).is_null();
        let mut entry = ptr::null_mut();
        pg_global::result(|| {
            sift_rs_lookup_lru_find(SiftRsLookupLruFindArgs {
                h: rs_cache,
                p0: k.attribute,
                l0: k.attribute_len,
                p1: k.keys[0],
                l1: k.lengths[0],
                p2: k.keys[1],
                l2: k.lengths[1],
                touch_lru: has_btree,
                entry_out: &mut entry,
            })
        });
        entry.cast()
    }
}
pub unsafe fn sift_rs_lookup_cache_key_insert(
    c: *mut sift_abi::HostLookupCache,
    key: *const CDerivedLookupKey,
    value: *const CDerivedLookupEntry,
) -> *mut CDerivedLookupEntry {
    unsafe {
        let (k, val) = (&*key, &*value);
        let has_btree = !read_ptr(c, OFF_BTREE).is_null();
        let budget = if has_btree {
            LOOKUP_CACHE_BYTES
        } else {
            LOOKUP_HEAP_CACHE_BYTES
        };
        let n_out = usize::from(*c.cast::<u8>().add(OFF_HDR_N_OUT));
        let scratch_cx = read_ptr(c, OFF_SCRATCH_CX);
        let lookup_cx = read_ptr(c, OFF_LOOKUP_CX);
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        let mut need = maxalign(core::mem::size_of::<CDerivedLookupEntry>());
        for (_, len) in k.components() {
            need += len as usize + 1;
        }
        let mut out_size = [0usize; 2];
        for i in 0..n_out.min(2) {
            let out_p = val.out[i];
            if !out_p.is_null() && sift_r3_chunk_ctx(out_p.cast()) == scratch_cx {
                let olen = *out_p.cast::<u32>();
                out_size[i] = str_size(olen);
                need += maxalign(out_size[i]);
            }
        }
        if need > budget || !validation_room(c, cache_charge(need)) {
            return ptr::null_mut();
        }
        let charge = maxalign(need) + CACHE_ALIGNMENT;
        let (mut members, mut lbytes) = (0usize, 0usize);
        pg_global::result(|| sift_rs_lookup_lru_stats(rs_cache, &mut members, &mut lbytes));
        if has_btree {
            while members >= LOOKUP_CACHE_MAX_ENTRIES
                || lbytes + charge > budget
                || !cache_room(lookup_cx.cast(), need, budget)
            {
                let mut victim = ptr::null_mut();
                pg_global::result(|| sift_rs_lookup_lru_evict(rs_cache, &mut victim));
                if victim.is_null() {
                    break;
                }
                sift_host_free(victim);
                pg_global::result(|| sift_rs_lookup_lru_stats(rs_cache, &mut members, &mut lbytes));
            }
            if !cache_room(lookup_cx.cast(), need, budget) {
                return ptr::null_mut();
            }
        } else if members >= LOOKUP_CACHE_MAX_ENTRIES || !cache_room(lookup_cx.cast(), need, budget)
        {
            return ptr::null_mut();
        }
        let e = MemoryContextAlloc(lookup_cx.cast(), need).cast::<CDerivedLookupEntry>();
        *e = *val;
        (*e).charge = charge;
        let mut data = e
            .cast::<u8>()
            .add(maxalign(core::mem::size_of::<CDerivedLookupEntry>()));
        for i in 0..n_out.min(2) {
            if out_size[i] != 0 {
                ptr::copy_nonoverlapping(val.out[i].cast::<u8>(), data, out_size[i]);
                (*e).out[i] = data.cast();
                data = data.add(maxalign(out_size[i]));
            }
        }
        let target = &mut (*e).key;
        let slots = core::iter::once((&mut target.attribute, &mut target.attribute_len))
            .chain(target.keys.iter_mut().zip(&mut target.lengths));
        for ((source, length), (dest, dest_len)) in k.components().zip(slots) {
            let len = length as usize;
            ptr::copy_nonoverlapping(source.cast::<u8>(), data, len);
            *data.add(len) = 0;
            *dest = data.cast();
            *dest_len = length;
            data = data.add(len + 1);
        }
        pg_global::result(|| {
            sift_rs_lookup_lru_insert(SiftRsLookupLruInsertArgs {
                h: rs_cache,
                p0: (*e).key.attribute,
                l0: (*e).key.attribute_len,
                p1: (*e).key.keys[0],
                l1: (*e).key.lengths[0],
                p2: (*e).key.keys[1],
                l2: (*e).key.lengths[1],
                entry: e.cast(),
                charge: (*e).charge,
                track_lru: has_btree,
            })
        });
        e
    }
}
