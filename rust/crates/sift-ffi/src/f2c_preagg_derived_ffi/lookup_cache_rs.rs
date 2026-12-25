//! Pure-Rust lookup cache, string pool, entity cache, and LRU entry management,
//! replacing non-PG orchestration and `SIFT_RS_CALL` ping-pong previously in
//! `src/host_pg/f2_lookup_pg_cache.c` and `src/host_pg/f2_lookup_pg_probe.c`.

use crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_derived_str_hash;
use crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_host_lookup_entity_full_find;
use crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_host_lookup_free_estate;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_r3_chunk_ctx;

#[inline]
unsafe fn sift_host_lookup_entity_probe_one(c: *mut c_void, key: i64) -> *const c_void {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_host_lookup_entity_probe_one(
            c.cast(),
            key,
        )
    }
}
#[inline]
unsafe fn sift_derived_cache_prefetch_fks(
    c: *mut c_void,
    fks: *mut i64,
    nfks: c_int,
    scratch_cx: *mut c_void,
) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_derived_cache_prefetch_fks(
            c.cast(),
            fks,
            nfks,
            scratch_cx,
        )
    }
}
#[inline]
unsafe fn sift_list_lookup_resolved_close(r: *mut c_void, lockmode: c_int) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_ddl::sift_list_lookup_resolved_close(
            r.cast(),
            lockmode,
        )
    }
}
use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::r3_core_ffi::memtrack::sift_mem_would_exceed;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::{
    sift_rs_entity_cache_erase, sift_rs_entity_cache_find, sift_rs_entity_cache_put,
    sift_rs_lookup_cache_free, sift_rs_lookup_lru_evict, sift_rs_lookup_lru_find,
    sift_rs_lookup_lru_insert, sift_rs_lookup_lru_stats, sift_rs_str_pool_find,
    sift_rs_str_pool_insert,
};
use crate::r3_f2_pc_ffi::lookup_dict_ffi::sift_rs_lookup_collect_prefetch_fks;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::lookup_read_api::{CDerivedLookupEntry, CDerivedLookupKey};

const SIFT_MEM_INIT_BLOCK: usize = 8 * 1024;
const SIFT_MEM_MAX_BLOCK: usize = 256 * 1024;
const MAXIMUM_ALIGNOF: usize = 8;
const DERIVED_DICT_BYTES: usize = 32 << 20;
const STR_POOL_BYTES: usize = 16 << 20;
const LOOKUP_CACHE_MAX_ENTRIES: usize = 262_144;
const LOOKUP_CACHE_BYTES: usize = DERIVED_DICT_BYTES + (2 << 20);
const LOOKUP_HEAP_CACHE_BYTES: usize = DERIVED_DICT_BYTES + (4 << 20);

// Verified offsets in `SiftDerivedListCache` (size 1184).
const OFF_VALIDATION: usize = 0;
const OFF_CX: usize = 8;
const OFF_RS_CACHE: usize = 40;
const OFF_STR_CX: usize = 48;
const OFF_LOOKUP_CX: usize = 56;
const OFF_SCAN_CX: usize = 64;
const OFF_SCRATCH_CX: usize = 72;
const OFF_RESOLVED: usize = 80;
const OFF_HDR_N_OUT: usize = 184 + 110;
const OFF_SNAP: usize = 368;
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

// Verified offsets in `SiftColIn` (size 120).
const COLIN_OFF_I: usize = 8;
const COLIN_OFF_ISNULL: usize = 40;
const COLIN_OFF_TAG: usize = 48;

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + (MAXIMUM_ALIGNOF - 1)) & !(MAXIMUM_ALIGNOF - 1)
}

#[inline]
const fn str_size(len: u32) -> usize {
    8 + (len as usize) + 1
}

#[inline]
const fn cache_charge(need: usize) -> usize {
    let a = maxalign(need) + SIFT_MEM_INIT_BLOCK;
    if a > SIFT_MEM_MAX_BLOCK {
        a
    } else {
        SIFT_MEM_MAX_BLOCK
    }
}

#[inline]
fn entity_attr_null() -> *const c_void {
    core::ptr::without_provenance::<c_void>(1)
}

#[inline]
unsafe fn read_ptr(base: *const c_void, off: usize) -> *mut c_void {
    // SAFETY: caller guarantees valid `SiftDerivedListCache`.
    unsafe { *base.cast::<u8>().add(off).cast::<*mut c_void>() }
}

#[inline]
unsafe fn write_ptr(base: *mut c_void, off: usize, val: *mut c_void) {
    // SAFETY: caller guarantees valid `SiftDerivedListCache`.
    unsafe { *base.cast::<u8>().add(off).cast::<*mut c_void>() = val };
}

unsafe extern "C" {
    fn MemoryContextAlloc(cx: *mut c_void, size: usize) -> *mut c_void;
    fn MemoryContextMemAllocated(cx: *mut c_void, recurse: bool) -> usize;
    fn MemoryContextReset(cx: *mut c_void);
    fn MemoryContextDelete(cx: *mut c_void);

    fn sift_ixscan_end(scan: *mut c_void);
    fn index_endscan(scan: *mut c_void);

    fn index_close(rel: *mut c_void, lockmode: c_int);

    fn UnregisterSnapshot(snap: *mut c_void);
}

#[inline]
unsafe fn validation_room(c: *const c_void, reserve: usize) -> bool {
    // SAFETY: `c` is a valid `SiftDerivedListCache`.
    unsafe {
        let v = read_ptr(c, OFF_VALIDATION);
        v.is_null() || !sift_mem_would_exceed(v.cast(), reserve)
    }
}

#[inline]
unsafe fn cache_room(cx: *mut c_void, need: usize, budget: usize) -> bool {
    // SAFETY: `cx` is a valid `MemoryContext`.
    unsafe { MemoryContextMemAllocated(cx, true) + cache_charge(need) <= budget }
}

unsafe fn str_make(cx: *mut c_void, p: *const c_char, len: u32, hash: u32) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let s = MemoryContextAlloc(cx, str_size(len)).cast::<u8>();
        *s.cast::<u32>() = len;
        *s.add(4).cast::<u32>() = hash;
        if len > 0 {
            ptr::copy_nonoverlapping(p.cast::<u8>(), s.add(8), len as usize);
        }
        *s.add(8 + len as usize) = 0;
        s.cast()
    }
}

/// Interns a string into the bounded pool or `fallback_cx` (`sift_rs_lookup_str_intern`).
pub unsafe extern "C" fn sift_rs_lookup_str_intern(
    c: *mut c_void,
    p: *const c_char,
    len: u32,
    fallback_cx: *mut c_void,
    budget: usize,
) -> *const c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        let mut existing: *const c_void = ptr::null();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_str_pool_find(rs_cache, p, len, &mut existing, eb)
        });
        if !existing.is_null() {
            return existing;
        }
        let need = str_size(len);
        let reserve = cache_charge(need);
        let str_cx = read_ptr(c, OFF_STR_CX);
        if MemoryContextMemAllocated(str_cx, true) + reserve <= STR_POOL_BYTES
            && validation_room(c, reserve)
        {
            let h = sift_derived_str_hash(p, len);
            let atom = str_make(str_cx, p, len, h);
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_str_pool_insert(rs_cache, atom.cast::<c_char>().add(8), len, atom, eb)
            });
            return atom;
        }
        if fallback_cx.is_null()
            || !validation_room(c, reserve)
            || (budget != 0 && !cache_room(fallback_cx, need, budget))
        {
            return ptr::null();
        }
        let h = sift_derived_str_hash(p, len);
        str_make(fallback_cx, p, len, h)
    }
}

/// Inserts an entity attribute into the Rust entity cache (`sift_rs_lookup_entity_cache_put`).
pub unsafe extern "C" fn sift_rs_lookup_entity_cache_put(
    c: *mut c_void,
    key: i64,
    attr: *const c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let allow_grow = validation_room(c, cache_charge(4096));
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_entity_cache_put(rs_cache, key, attr, allow_grow, eb)
        });
    }
}

/// Erases a key from the Rust entity cache (`sift_rs_lookup_entity_cache_erase`).
pub unsafe extern "C" fn sift_rs_lookup_entity_cache_erase(c: *mut c_void, key: i64) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_entity_cache_erase(rs_cache, key, eb)
        });
    }
}

/// Prefetches entity rows for a granule's FK column (`sift_derived_cache_prefetch_entities`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_prefetch_entities(
    c: *mut c_void,
    fk: *const c_void,
    flag: *const c_void,
    nrows: c_int,
    selected: *const bool,
    granule_cx: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if read_ptr(c, OFF_ENTITY_IDX).is_null() || nrows <= 0 {
            return;
        }
        let old = MemoryContextSwitchTo(granule_cx);
        let miss =
            host_alloc_bytes((nrows as usize) * core::mem::size_of::<i64>(), false).cast::<i64>();
        let mut nmiss: c_int = 0;
        let fk_i = *fk.cast::<u8>().add(COLIN_OFF_I).cast::<*const i64>();
        let fk_null = *fk.cast::<u8>().add(COLIN_OFF_ISNULL).cast::<*const bool>();
        let flag_null = if !flag.is_null() {
            *flag
                .cast::<u8>()
                .add(COLIN_OFF_ISNULL)
                .cast::<*const bool>()
        } else {
            ptr::null()
        };
        let flag_tag = if !flag.is_null() {
            *flag.cast::<u8>().add(COLIN_OFF_TAG).cast::<*const u8>()
        } else {
            ptr::null()
        };
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_lookup_collect_prefetch_fks(
                fk_i,
                fk_null,
                !flag.is_null(),
                flag_null,
                flag_tag,
                selected,
                nrows,
                miss,
                &mut nmiss,
                eb,
            )
        });
        sift_derived_cache_prefetch_fks(c, miss, nmiss, granule_cx);
        let _ = MemoryContextSwitchTo(old);
    }
}

/// Resolves an entity attribute by FK (`sift_derived_cache_entity`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_entity(
    c: *mut c_void,
    fk: i64,
    out: *mut *const c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let base = c.cast::<u8>();
        let last_fk_valid = *base.add(OFF_LAST_FK_VALID).cast::<bool>();
        let last_fk = *base.add(OFF_LAST_FK).cast::<i64>();
        let attr = if last_fk_valid && last_fk == fk {
            *base.add(OFF_LAST_ATTR).cast::<*const c_void>()
        } else {
            if !read_ptr(c, OFF_ENTITY_IDX).is_null() {
                MemoryContextReset(read_ptr(c, OFF_ENTITY_WIDE_CX));
            }
            let entity_full = read_ptr(c, OFF_ENTITY_FULL);
            let mut found = if !entity_full.is_null() {
                sift_host_lookup_entity_full_find(entity_full, fk)
            } else {
                let mut a: *const c_void = ptr::null();
                let rs_cache = read_ptr(c, OFF_RS_CACHE);
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_rs_entity_cache_find(rs_cache, fk, &mut a, eb)
                });
                a
            };
            if found.is_null() {
                found = sift_host_lookup_entity_probe_one(c, fk);
            }
            *base.add(OFF_LAST_FK).cast::<i64>() = fk;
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

/// Ends active entity and lookup index scans (`sift_derived_cache_end_scans`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_end_scans(c: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls.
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
            index_endscan(lscan);
            write_ptr(c, OFF_LOOKUP_SCAN, ptr::null_mut());
        }
        let scan_cx = read_ptr(c, OFF_SCAN_CX);
        if !scan_cx.is_null() {
            MemoryContextReset(scan_cx);
        }
    }
}

/// Closes a `SiftDerivedListCache` and all PG resources (`sift_derived_cache_close`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_close(c: *mut c_void, lock: c_int) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if c.is_null() {
            return;
        }
        sift_derived_cache_end_scans(c);
        let estate = read_ptr(c, OFF_ESTATE);
        if !estate.is_null() {
            sift_host_lookup_free_estate(estate);
        }
        let btree = read_ptr(c, OFF_BTREE);
        if !btree.is_null() {
            index_close(btree, lock);
        }
        let entity_idx = read_ptr(c, OFF_ENTITY_IDX);
        if !entity_idx.is_null() {
            index_close(entity_idx, lock);
        }
        sift_list_lookup_resolved_close(c.cast::<u8>().add(OFF_RESOLVED).cast(), lock);
        let snap = read_ptr(c, OFF_SNAP);
        if !snap.is_null() {
            UnregisterSnapshot(snap);
        }
        MemoryContextDelete(read_ptr(c, OFF_CX));
    }
}

/// MemoryContext reset callback freeing the Rust lookup cache (`sift_rs_lookup_cache_reset_cb`).
pub unsafe extern "C" fn sift_rs_lookup_cache_reset_cb(arg: *mut c_void) {
    // SAFETY: `arg` is a `SiftDerivedListCache`.
    unsafe {
        let rs_cache = read_ptr(arg, OFF_RS_CACHE);
        if !rs_cache.is_null() {
            sift_rs_lookup_cache_free(rs_cache);
            write_ptr(arg, OFF_RS_CACHE, ptr::null_mut());
        }
    }
}

/// No-op legacy init symbol (`sift_derived_lookup_cache_init`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lookup_cache_init(_c: *mut c_void) {}

/// Looks up a key in the Rust lookup LRU (`sift_rs_lookup_find_entry`).
pub unsafe extern "C" fn sift_rs_lookup_find_entry(
    c: *mut c_void,
    key: *const CDerivedLookupKey,
) -> *mut CDerivedLookupEntry {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let k = &*key;
        let rs_cache = read_ptr(c, OFF_RS_CACHE);
        let has_btree = !read_ptr(c, OFF_BTREE).is_null();
        let mut entry: *mut c_void = ptr::null_mut();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_lookup_lru_find(
                rs_cache,
                k.p[0].cast(),
                k.len[0],
                k.p[1].cast(),
                k.len[1],
                k.p[2].cast(),
                k.len[2],
                has_btree,
                &mut entry,
                eb,
            )
        });
        entry.cast()
    }
}

/// Allocates, copies, and inserts an entry into the lookup LRU (`sift_rs_lookup_cache_key_insert`).
pub unsafe extern "C" fn sift_rs_lookup_cache_key_insert(
    c: *mut c_void,
    key: *const CDerivedLookupKey,
    value: *const CDerivedLookupEntry,
) -> *mut CDerivedLookupEntry {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let k = &*key;
        let val = &*value;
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
        for i in 0..3 {
            if k.p[i].is_null() {
                break;
            }
            need += (k.len[i] as usize) + 1;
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

        let charge = maxalign(need) + MAXIMUM_ALIGNOF;
        let mut members = 0usize;
        let mut lbytes = 0usize;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_lookup_lru_stats(rs_cache, &mut members, &mut lbytes, eb)
        });
        if has_btree {
            while members >= LOOKUP_CACHE_MAX_ENTRIES
                || lbytes + charge > budget
                || !cache_room(lookup_cx, need, budget)
            {
                let mut victim: *mut c_void = ptr::null_mut();
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_rs_lookup_lru_evict(rs_cache, &mut victim, eb)
                });
                if victim.is_null() {
                    break;
                }
                sift_host_free(victim);
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_rs_lookup_lru_stats(rs_cache, &mut members, &mut lbytes, eb)
                });
            }
            if !cache_room(lookup_cx, need, budget) {
                return ptr::null_mut();
            }
        } else if members >= LOOKUP_CACHE_MAX_ENTRIES || !cache_room(lookup_cx, need, budget) {
            return ptr::null_mut();
        }

        let e = MemoryContextAlloc(lookup_cx, need).cast::<CDerivedLookupEntry>();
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
        for i in 0..3 {
            if k.p[i].is_null() {
                break;
            }
            let len = k.len[i] as usize;
            if len > 0 {
                ptr::copy_nonoverlapping(k.p[i].cast::<u8>(), data, len);
            }
            *data.add(len) = 0;
            (*e).key.p[i] = data.cast::<c_char>();
            (*e).key.len[i] = k.len[i];
            data = data.add(len + 1);
        }
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_lookup_lru_insert(
                rs_cache,
                (*e).key.p[0].cast(),
                (*e).key.len[0],
                (*e).key.p[1].cast(),
                (*e).key.len[1],
                (*e).key.p[2].cast(),
                (*e).key.len[2],
                e.cast(),
                (*e).charge,
                has_btree,
                eb,
            )
        });
        e
    }
}
