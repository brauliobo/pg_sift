use crate::f2::consts::SIFT_MEM_INIT_BLOCK;
use crate::f2::preagg::common::SIFT_MEM_MAX_BLOCK;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::pdl::lookup::{
    sift_derived_cache_prefetch_fks, sift_derived_str_hash, sift_host_lookup_entity_full_find,
    sift_host_lookup_entity_probe_one, sift_host_lookup_free_estate,
};
use crate::f2::preagg::pdl::lookup_ddl::sift_list_lookup_resolved_close;
use crate::f2::preagg::pdl::preagg::sift_r3_chunk_ctx;
use crate::host::{
    SiftRsLookupCollectPrefetchFksArgs, sift_mem_would_exceed, sift_rs_entity_cache_erase, sift_rs_entity_cache_find,
    sift_rs_entity_cache_put, sift_rs_lookup_collect_prefetch_fks, sift_rs_lookup_lru_evict, sift_rs_lookup_lru_find,
    sift_rs_lookup_lru_insert, sift_rs_lookup_lru_stats, sift_rs_str_pool_find, sift_rs_str_pool_insert,
};
use crate::preagg::lookup::read_api::{CDerivedLookupEntry, CDerivedLookupKey};
use crate::preagg::pdl::lookup::ENTITY_ATTR_NULL;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub use sift_pg_agg_abi::externs::index_endscan;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::host::{CDerivedListCache, SiftColIn};
use sift_pg_f2_storage::storage::lookup::decl_cache::EntityHit;
const CACHE_ALIGNMENT: usize = sift_pg_base::abi::consts_shared::MAXIMUM_ALIGNOF as usize;
use crate::f2::preagg::common::{DERIVED_DICT_BYTES, STR_POOL_BYTES};
use sift_f2_preagg::lookup_cache_records::{
    LOOKUP_CACHE_MAX_ENTRIES, OFF_BTREE, OFF_ENTITY_FULL, OFF_ENTITY_SCAN, OFF_ENTITY_SCAN_INIT, OFF_ESTATE,
    OFF_LAST_ATTR, OFF_LAST_FK, OFF_LAST_FK_VALID, OFF_LOOKUP_SCAN,
};
const LOOKUP_CACHE_BYTES: usize = DERIVED_DICT_BYTES + (2 << 20);
const LOOKUP_HEAP_CACHE_BYTES: usize = DERIVED_DICT_BYTES + (4 << 20);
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
    if a > SIFT_MEM_MAX_BLOCK as usize { a } else { SIFT_MEM_MAX_BLOCK as usize }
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
    MemoryContextAlloc, MemoryContextDelete, MemoryContextMemAllocated, MemoryContextReset, UnregisterSnapshot,
    index_close,
};
use crate::host::sift_ixscan_end;
#[inline]
unsafe fn validation_room(c: &CDerivedListCache, reserve: usize) -> bool {
    unsafe {
        let v = c.validation;
        v.is_null() || !sift_mem_would_exceed(v.cast(), reserve)
    }
}
#[inline]
unsafe fn cache_room(cx: Option<&sift_abi::HostMemCtx>, need: usize, budget: usize) -> bool {
    unsafe {
        MemoryContextMemAllocated(cx.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(), true) + cache_charge(need)
            <= budget
    }
}
unsafe fn str_make(cx: Option<&sift_abi::HostMemCtx>, p: *const c_char, len: u32, hash: u32) -> *mut c_void {
    unsafe {
        let s =
            MemoryContextAlloc(cx.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(), str_size(len)).cast::<u8>();
        core::ptr::write_unaligned(s.cast::<u32>(), len);
        core::ptr::write_unaligned(s.add(4).cast::<u32>(), hash);
        if len > 0 {
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), s.add(8), len as usize);
        }
        *s.add(8 + len as usize) = 0;
        s.cast()
    }
}
pub unsafe fn sift_rs_lookup_str_intern(
    c: &CDerivedListCache,
    p: *const c_char,
    len: u32,
    fallback_cx: Option<&sift_abi::HostMemCtx>,
    budget: usize,
) -> *const c_void {
    unsafe {
        let rs_cache = c.rs_cache;
        let bytes = sift_pg_base::guard::opt_slice(p.cast(), len as usize);
        if let Some(existing) = sift_rs_str_pool_find(&*rs_cache.cast(), bytes) {
            return existing.as_ptr().cast();
        }
        let need = str_size(len);
        let reserve = cache_charge(need);
        let str_cx = c.str_cx;
        if MemoryContextMemAllocated(str_cx.cast(), true) + reserve <= STR_POOL_BYTES && validation_room(c, reserve) {
            let h = sift_derived_str_hash(p, len);
            let atom = str_make(str_cx.as_ref(), p, len, h);
            pg_global::result(|| sift_rs_str_pool_insert(&mut *rs_cache.cast(), bytes, &*atom.cast()));
            return atom;
        }
        if fallback_cx.is_none()
            || !validation_room(c, reserve)
            || (budget != 0 && !cache_room(fallback_cx, need, budget))
        {
            return ptr::null();
        }
        let h = sift_derived_str_hash(p, len);
        str_make(fallback_cx, p, len, h)
    }
}
pub unsafe fn sift_rs_lookup_entity_cache_put(c: &CDerivedListCache, key: i64, attr: *const c_void) {
    unsafe {
        let allow_grow = validation_room(c, cache_charge(4096));
        let rs_cache = c.rs_cache;
        pg_global::result(|| {
            sift_rs_entity_cache_put(
                &mut *rs_cache.cast(),
                key,
                (attr != ENTITY_ATTR_NULL).then(|| &*attr.cast()),
                allow_grow,
            )
        });
    }
}
pub unsafe fn sift_rs_lookup_entity_cache_erase(c: &CDerivedListCache, key: i64) {
    unsafe {
        let rs_cache = c.rs_cache;
        pg_global::result(|| sift_rs_entity_cache_erase(&mut *rs_cache.cast(), key));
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
        if (*c.cast::<CDerivedListCache>()).entity_idx.is_null() || nrows <= 0 {
            return;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(granule_cx);
        let miss = host_alloc_array::<i64>(nrows as usize, false);
        let mut nmiss: c_int = 0;
        let fk = &*fk.cast::<SiftColIn>();
        let flag = flag.cast::<SiftColIn>().as_ref();
        pg_global::result(|| {
            sift_rs_lookup_collect_prefetch_fks(SiftRsLookupCollectPrefetchFksArgs {
                fks: fk.i,
                fk_nulls: fk.isnull,
                has_flag: flag.is_some(),
                flag_nulls: flag.map_or(ptr::null(), |f| f.isnull),
                flag_tags: flag.map_or(ptr::null(), |f| f.tag),
                selected,
                nrows,
                out_fks: miss,
                out_n: &mut nmiss,
            })
        });
        sift_derived_cache_prefetch_fks(c.cast(), miss, nmiss, granule_cx);
        drop(_mcxt);
    }
}
pub unsafe fn sift_derived_cache_entity(c: *mut sift_abi::HostLookupCache, fk: i64, out: *mut *const c_void) -> bool {
    unsafe {
        let base = c.cast::<u8>();
        let last_fk_valid = *base.add(OFF_LAST_FK_VALID).cast::<bool>();
        let last_fk = core::ptr::read_unaligned(base.add(OFF_LAST_FK).cast::<i64>());
        let attr = if last_fk_valid && last_fk == fk {
            *base.add(OFF_LAST_ATTR).cast::<*const c_void>()
        } else {
            let cache = &*c.cast::<CDerivedListCache>();
            if !cache.entity_idx.is_null() {
                MemoryContextReset(cache.entity_wide_cx.cast());
            }
            let entity_full = read_ptr(c, OFF_ENTITY_FULL);
            let mut found = if !entity_full.is_null() {
                sift_host_lookup_entity_full_find(entity_full, fk)
            } else {
                match sift_rs_entity_cache_find(&*cache.rs_cache.cast(), fk) {
                    None => ptr::null(),
                    Some(EntityHit::Null) => ENTITY_ATTR_NULL,
                    Some(EntityHit::Value(atom)) => atom.as_ptr().cast(),
                }
            };
            if found.is_null() {
                found = sift_host_lookup_entity_probe_one(c.cast(), fk);
            }
            core::ptr::write_unaligned(base.add(OFF_LAST_FK).cast::<i64>(), fk);
            *base.add(OFF_LAST_ATTR).cast::<*const c_void>() = found;
            *base.add(OFF_LAST_FK_VALID).cast::<bool>() = true;
            found
        };
        *out = if attr == entity_attr_null() { ptr::null() } else { attr };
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
        let scan_cx = (*c.cast::<CDerivedListCache>()).scan_cx;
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
            sift_host_lookup_free_estate(&*estate.cast::<sift_abi::PgExecutorState>());
        }
        let btree = read_ptr(c, OFF_BTREE);
        if !btree.is_null() {
            index_close(btree.cast(), lock);
        }
        let cache = &mut *c.cast::<CDerivedListCache>();
        let entity_idx = cache.entity_idx;
        if !entity_idx.is_null() {
            index_close(entity_idx.cast(), lock);
        }
        sift_list_lookup_resolved_close(ptr::from_mut(&mut cache.r).cast(), lock);
        let snap = cache.snap;
        if !snap.is_null() {
            UnregisterSnapshot(snap.cast());
        }
        MemoryContextDelete(cache.cx.cast());
    }
}
pub unsafe extern "C" fn sift_rs_lookup_cache_reset_cb(arg: *mut sift_abi::HostLookupCache) {
    unsafe {
        let cache = &mut *arg.cast::<CDerivedListCache>();
        let rs_cache = cache.rs_cache;
        if !rs_cache.is_null() {
            sift_pg_base::guard::drop_raw_box(rs_cache.cast::<crate::host::LookupCacheHost>());
            cache.rs_cache = ptr::null_mut();
        }
    }
}
pub unsafe fn sift_rs_lookup_find_entry(c: &CDerivedListCache, k: &CDerivedLookupKey) -> *mut CDerivedLookupEntry {
    unsafe {
        let rs_cache = c.rs_cache;
        let has_btree = !read_ptr(ptr::from_ref(c).cast(), OFF_BTREE).is_null();
        sift_rs_lookup_lru_find(&mut *rs_cache.cast(), k, has_btree).as_ptr()
    }
}
pub unsafe fn sift_rs_lookup_cache_key_insert(
    c: &CDerivedListCache,
    k: &CDerivedLookupKey,
    val: &CDerivedLookupEntry,
) -> *mut CDerivedLookupEntry {
    unsafe {
        let has_btree = !read_ptr(ptr::from_ref(c).cast(), OFF_BTREE).is_null();
        let budget = if has_btree { LOOKUP_CACHE_BYTES } else { LOOKUP_HEAP_CACHE_BYTES };
        let n_out = usize::from(c.h.n_out);
        let scratch_cx = c.scratch_cx;
        let lookup_cx = c.lookup_cx;
        let rs_cache = c.rs_cache;
        let mut need = maxalign(core::mem::size_of::<CDerivedLookupEntry>());
        for component in k.components() {
            need += component.len() + 1;
        }
        let mut out_size = [0usize; 2];
        for i in 0..n_out.min(2) {
            let out_p = val.out[i];
            if !out_p.is_null() && sift_r3_chunk_ctx(out_p.cast()) == scratch_cx.cast() {
                let olen = core::ptr::read_unaligned(out_p.cast::<u32>());
                out_size[i] = str_size(olen);
                need += maxalign(out_size[i]);
            }
        }
        if need > budget || !validation_room(c, cache_charge(need)) {
            return ptr::null_mut();
        }
        let charge = maxalign(need) + CACHE_ALIGNMENT;
        let (mut members, mut lbytes) = (0usize, 0usize);
        pg_global::result(|| sift_rs_lookup_lru_stats(&*rs_cache.cast(), &mut members, &mut lbytes));
        if has_btree {
            while members >= LOOKUP_CACHE_MAX_ENTRIES
                || lbytes + charge > budget
                || !cache_room(lookup_cx.as_ref(), need, budget)
            {
                if !sift_rs_lookup_lru_evict(&mut *rs_cache.cast()) {
                    break;
                }
                pg_global::result(|| sift_rs_lookup_lru_stats(&*rs_cache.cast(), &mut members, &mut lbytes));
            }
            if !cache_room(lookup_cx.as_ref(), need, budget) {
                return ptr::null_mut();
            }
        } else if members >= LOOKUP_CACHE_MAX_ENTRIES || !cache_room(lookup_cx.as_ref(), need, budget) {
            return ptr::null_mut();
        }
        let e = MemoryContextAlloc(lookup_cx.cast(), need).cast::<CDerivedLookupEntry>();
        *e = *val;
        (*e).charge = charge;
        let mut data = e.cast::<u8>().add(maxalign(core::mem::size_of::<CDerivedLookupEntry>()));
        for i in 0..n_out.min(2) {
            if out_size[i] != 0 {
                sift_pg_base::guard::copy_opt(val.out[i].cast::<u8>(), data, out_size[i]);
                (*e).out[i] = data.cast();
                data = data.add(maxalign(out_size[i]));
            }
        }
        let target = &mut (*e).key;
        let slots = core::iter::once((&mut target.attribute, &mut target.attribute_len))
            .chain(target.keys.iter_mut().zip(&mut target.lengths));
        for (source, (dest, dest_len)) in k.components().zip(slots) {
            let len = source.len();
            sift_pg_base::guard::write_slice(data, source);
            *data.add(len) = 0;
            *dest = data.cast();
            *dest_len = len as u32;
            data = data.add(len + 1);
        }
        pg_global::result(|| sift_rs_lookup_lru_insert(&mut *rs_cache.cast(), &mut *e, has_btree));
        e
    }
}
