//! Thin C-ABI shims bridging `src/col/f2/lookup/{decl.c, read.c, cache.c,
//! probe.c, impact.c, build.c, pg_bridge.c}` to `#![forbid(unsafe_code)]`
//! `sift-f2-part::{lookup_decl, lookup_cache}`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::lookup_cache::{
    DirtyViewCache, EntitySetAssocCache, LookupCacheKey, LookupLruCache, StrPoolIndex,
};
use sift_f2_part::lookup_decl::{
    LookupDeclErr, SchemaLeafMeta, base_part_zones_pruned, is_bypass_suffix, lookup_stage_name,
    match_schema_leaf, parse_lookup_decl,
};

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::pg_alloc_cur;

/// C-ABI mirror of `SiftListLookupDecl` (`src/col/api/lookup_decl.h`, 136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CListLookupDecl {
    pub list_path: *mut c_char,
    pub fk: *mut c_char,
    pub schema: [*mut c_char; 2],
    pub relation: [*mut c_char; 2],
    pub entity_pk: *mut c_char,
    pub entity_attr: *mut c_char,
    pub lk_attr: *mut c_char,
    pub key: [*mut c_char; 2],
    pub raw: [*mut c_char; 2],
    pub out: [*mut c_char; 2],
    pub where_sql: *mut c_char,
    pub bypass: *mut c_char,
}

const _: () = assert!(size_of::<CListLookupDecl>() == 136);

/// C-ABI descriptor for `match_schema_leaf` (`decl.c`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSchemaLeafMeta {
    pub att_name: *const c_char,
    pub path: *const c_char,
    pub parent: c_int,
    pub lane: u8,
    pub derived: bool,
    pub _pad: [u8; 2],
}

const _: () = assert!(size_of::<CSchemaLeafMeta>() == 24);

/// C-ABI mirror of `SiftZone` (`src/col/granule/granule.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<CZone>() == 24);

fn pg_strdup(s: &str) -> Result<*mut c_char, sift_host::SiftError> {
    let b = s.as_bytes();
    let p = pg_alloc_cur(b.len() + 1, false)?;
    // SAFETY: `p` has `b.len() + 1` writable bytes.
    unsafe {
        if !b.is_empty() {
            ptr::copy_nonoverlapping(b.as_ptr(), p, b.len());
        }
        p.add(b.len()).write(0);
    }
    Ok(p.cast::<c_char>())
}

fn pg_strdup_opt(opt: Option<&str>) -> Result<*mut c_char, sift_host::SiftError> {
    match opt {
        Some(s) => pg_strdup(s),
        None => Ok(ptr::null_mut()),
    }
}

/* ---- Declaration parser & schema leaf matcher (`decl.c`) ---- */

fn pg_strdup_pair(p: &[Option<String>; 2]) -> Result<[*mut c_char; 2], sift_host::SiftError> {
    Ok([
        pg_strdup_opt(p[0].as_deref())?,
        pg_strdup_opt(p[1].as_deref())?,
    ])
}

/// Parses a `list_lookup` option string into a PG-allocated `SiftListLookupDecl`.
/// `rc_out`: 0 = ok, 1 = unclosed quote, 2 = syntax error (`expected_out` set).
///
/// # Safety
/// `input`, `out`, `where_tail_out`, `expected_out`, `rc_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_decl_parse(
    input: *const c_char,
    unnest: *const c_char,
    out: *mut CListLookupDecl,
    where_tail_out: *mut *mut c_char,
    expected_out: *mut *const c_char,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `input` is a valid C string; `unnest` is optional.
        let inp = unsafe { CStr::from_ptr(input) }.to_str().unwrap_or("");
        let unn = if unnest.is_null() {
            None
        } else {
            // SAFETY: `unnest` is a valid C string.
            Some(unsafe { CStr::from_ptr(unnest) }.to_str().unwrap_or(""))
        };
        match parse_lookup_decl(inp, unn) {
            Ok(d) => {
                let cdecl = CListLookupDecl {
                    list_path: pg_strdup(&d.list_path)?,
                    fk: pg_strdup(&d.fk)?,
                    schema: pg_strdup_pair(&d.schema)?,
                    relation: [pg_strdup(&d.relation[0])?, pg_strdup(&d.relation[1])?],
                    entity_pk: pg_strdup(&d.entity_pk)?,
                    entity_attr: pg_strdup(&d.entity_attr)?,
                    lk_attr: pg_strdup(&d.lk_attr)?,
                    key: pg_strdup_pair(&d.key)?,
                    raw: pg_strdup_pair(&d.raw)?,
                    out: pg_strdup_pair(&d.out)?,
                    where_sql: ptr::null_mut(),
                    bypass: pg_strdup_opt(d.bypass.as_deref())?,
                };
                let wt = pg_strdup_opt(d.where_tail.as_deref())?;
                // SAFETY: out pointers are writable.
                unsafe {
                    out.write(cdecl);
                    where_tail_out.write(wt);
                    expected_out.write(ptr::null());
                    rc_out.write(0);
                }
            }
            Err(LookupDeclErr::UnclosedQuote) => {
                // SAFETY: out pointers are writable.
                unsafe {
                    expected_out.write(c"unterminated quoted identifier".as_ptr());
                    rc_out.write(1);
                }
            }
            Err(LookupDeclErr::Expected(tok)) => {
                let p = pg_strdup(tok)?;
                // SAFETY: out pointers are writable.
                unsafe {
                    expected_out.write(p);
                    rc_out.write(2);
                }
            }
        }
        Ok(())
    })
}

/// Checks `bypass_suffix(s)` (`decl.c`).
///
/// # Safety
/// `s`, `ok_out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_is_bypass_suffix(
    s: *const c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is null or a valid C string.
        let text = unsafe { super::opt_cstr_str(s) };
        // SAFETY: `ok_out` is writable.
        unsafe { ok_out.write(is_bypass_suffix(text)) };
        Ok(())
    })
}

/// Matches a schema leaf name (`leaf()` in `decl.c`).
///
/// # Safety
/// `cols` holds `ncols` readable entries; `name` is a valid C string; `idx_out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_match_leaf(
    cols: *const CSchemaLeafMeta,
    ncols: c_int,
    name: *const c_char,
    parent: c_int,
    idx_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cols` holds `ncols` readable entries and `name` is a valid C string.
        let (cslice, name_s) = unsafe {
            (
                opt_slice(cols, ncols.max(0) as usize),
                CStr::from_ptr(name).to_str().unwrap_or(""),
            )
        };
        let metas: Vec<SchemaLeafMeta<'_>> = cslice
            .iter()
            .map(|c| {
                // SAFETY: `c.att_name` and `c.path` are valid NUL-terminated C strings.
                let att = unsafe { CStr::from_ptr(c.att_name) }.to_str().unwrap_or("");
                // SAFETY: `c.path` is null or a valid NUL-terminated C string.
                let path = unsafe { super::opt_cstr_str(c.path) };
                SchemaLeafMeta {
                    parent: c.parent,
                    lane: c.lane,
                    derived: c.derived,
                    att_name: att,
                    path,
                }
            })
            .collect();
        let idx = match_schema_leaf(&metas, name_s, parent).map_or(-1, |i| i as c_int);
        // SAFETY: `idx_out` is writable.
        unsafe { idx_out.write(idx) };
        Ok(())
    })
}

/* ---- Base zone pruning (`f2_lookup_pg.c`) ---- */

/// Checks whether base part FK zones are completely disjoint from sorted dirty entity IDs.
///
/// # Safety
/// `zones` holds `ng` readable entries; `dirty_ids` holds `ndirty` sorted `i64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_deps_base_zones_pruned(
    zones: *const CZone,
    ng: u32,
    dirty_ids: *const i64,
    ndirty: u32,
    pruned_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `zones` and `dirty_ids` are valid slices.
        let (zs, ids) = unsafe {
            (
                opt_slice(zones, ng as usize),
                opt_slice(dirty_ids, ndirty as usize),
            )
        };
        let tuples: Vec<(u32, i64, i64)> = zs.iter().map(|z| (z.flags, z.min, z.max)).collect();
        // SAFETY: `pruned_out` is writable.
        unsafe { pruned_out.write(base_part_zones_pruned(&tuples, ids)) };
        Ok(())
    })
}

/* ---- Lookup caches (`cache.c`, `probe.c`) ---- */

/// Combined Rust cache helper owned by `SiftDerivedListCache`.
struct LookupCacheHost {
    entity: EntitySetAssocCache,
    str_pool: StrPoolIndex,
    lookup: LookupLruCache,
    dirty: DirtyViewCache,
}

/// Allocates a `LookupCacheHost`.
///
/// # Safety
/// `out` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_cache_new(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let h = Box::new(LookupCacheHost {
            entity: EntitySetAssocCache::new(),
            str_pool: StrPoolIndex::new(),
            lookup: LookupLruCache::new(),
            dirty: DirtyViewCache::new(),
        });
        // SAFETY: `out` is writable.
        unsafe { out.write(Box::into_raw(h).cast::<c_void>()) };
        Ok(())
    })
}

/// Probes `DirtyViewCache` for `key32` and reports whether reset is needed (`sift_derived_list_dirty_view`).
///
/// # Safety
/// `h`, `key32` (32 readable bytes), and out pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dirty_view_probe(
    h: *mut c_void,
    key32: *const u8,
    budget: usize,
    entry_out: *mut *mut c_void,
    reset_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` and `key32` (32 bytes) are valid.
        let (host, ksl) = unsafe { (&mut *h.cast::<LookupCacheHost>(), opt_slice(key32, 32)) };
        let mut key = [0u8; 32];
        key.copy_from_slice(ksl);
        let found = host.dirty.find(&key);
        let reset = if found == 0 && host.dirty.needs_reset(budget) {
            host.dirty.clear();
            true
        } else {
            false
        };
        // SAFETY: out pointers are writable.
        unsafe {
            entry_out.write(found as *mut c_void);
            reset_out.write(reset);
        }
        Ok(())
    })
}

/// Inserts `(key32, entry, entry_bytes)` into `DirtyViewCache`.
///
/// # Safety
/// `h` and `key32` (32 readable bytes) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dirty_view_insert(
    h: *mut c_void,
    key32: *const u8,
    entry: *mut c_void,
    entry_bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` and `key32` (32 bytes) are valid.
        let (host, ksl) = unsafe { (&mut *h.cast::<LookupCacheHost>(), opt_slice(key32, 32)) };
        let mut key = [0u8; 32];
        key.copy_from_slice(ksl);
        host.dirty.insert(key, entry as usize, entry_bytes);
        Ok(())
    })
}

/// Frees a `LookupCacheHost`.
///
/// # Safety
/// `h` is null or returned by `sift_rs_lookup_cache_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_cache_free(h: *mut c_void) {
    if !h.is_null() {
        // SAFETY: `h` was created by `Box::into_raw` in `sift_rs_lookup_cache_new`.
        unsafe { drop(Box::from_raw(h.cast::<LookupCacheHost>())) };
    }
}

/// Finds `bytes[..len]` in `StrPoolIndex`.
///
/// # Safety
/// `h`, `bytes`, and `atom_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_str_pool_find(
    h: *const c_void,
    bytes: *const c_char,
    len: u32,
    atom_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` and `bytes` are valid.
        let (host, sl) = unsafe {
            (
                &*h.cast::<LookupCacheHost>(),
                opt_slice(bytes.cast::<u8>(), len as usize),
            )
        };
        let p = host.str_pool.find(sl) as *const c_void;
        // SAFETY: `atom_out` is writable.
        unsafe { atom_out.write(p) };
        Ok(())
    })
}

/// Inserts `(bytes[..len], atom)` into `StrPoolIndex`.
///
/// # Safety
/// `h` and `bytes` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_str_pool_insert(
    h: *mut c_void,
    bytes: *const c_char,
    len: u32,
    atom: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` and `bytes` are valid.
        let (host, sl) = unsafe {
            (
                &mut *h.cast::<LookupCacheHost>(),
                opt_slice(bytes.cast::<u8>(), len as usize),
            )
        };
        host.str_pool.insert(sl, atom as usize);
        Ok(())
    })
}

/// Finds `key` in the 4-way set-associative entity cache.
///
/// # Safety
/// `h` and `attr_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_entity_cache_find(
    h: *const c_void,
    key: i64,
    attr_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` is a valid `LookupCacheHost`.
        let host = unsafe { &*h.cast::<LookupCacheHost>() };
        let p = host.entity.find(key) as *const c_void;
        // SAFETY: `attr_out` is writable.
        unsafe { attr_out.write(p) };
        Ok(())
    })
}

/// Puts `(key, attr)` into the 4-way entity cache (`allow_grow` controls validation budget).
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_entity_cache_put(
    h: *mut c_void,
    key: i64,
    attr: *const c_void,
    allow_grow: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` is a valid `LookupCacheHost`.
        let host = unsafe { &mut *h.cast::<LookupCacheHost>() };
        host.entity.put(key, attr as usize, |_| allow_grow);
        Ok(())
    })
}

/// Erases `key` from the 4-way entity cache.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_entity_cache_erase(
    h: *mut c_void,
    key: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` is a valid `LookupCacheHost`.
        let host = unsafe { &mut *h.cast::<LookupCacheHost>() };
        host.entity.erase(key);
        Ok(())
    })
}

/// Filters `fks[0..nfks)` to uncached distinct sorted keys (`sift_derived_cache_prefetch_fks`).
///
/// # Safety
/// `h` and `fks[0..nfks)` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_entity_filter_missing_fks(
    h: *const c_void,
    fks: *mut i64,
    nfks: c_int,
    has_last: bool,
    last_fk: i64,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` and `fks` are valid.
        let (host, sl) = unsafe {
            (
                &*h.cast::<LookupCacheHost>(),
                opt_slice_mut(fks, nfks.max(0) as usize),
            )
        };
        let n = host
            .entity
            .filter_missing_fks(sl, has_last.then_some(last_fk));
        // SAFETY: `out_n` is writable.
        unsafe { out_n.write(n as c_int) };
        Ok(())
    })
}

unsafe fn build_lookup_key(
    p0: *const c_char,
    l0: u32,
    p1: *const c_char,
    l1: u32,
    p2: *const c_char,
    l2: u32,
) -> LookupCacheKey {
    let opt = |p: *const c_char, l: u32| -> Option<&[u8]> {
        if p.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `p` holds `l` readable bytes when non-null.
            Some(unsafe { opt_slice(p.cast::<u8>(), l as usize) })
        }
    };
    LookupCacheKey::from_slices(opt(p0, l0), opt(p1, l1), opt(p2, l2))
}

/// Finds a composite lookup key in `LookupLruCache` (`lookup_find` in `probe.c`).
///
/// # Safety
/// `h`, key parts, and `entry_out` must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_lru_find(
    h: *mut c_void,
    p0: *const c_char,
    l0: u32,
    p1: *const c_char,
    l1: u32,
    p2: *const c_char,
    l2: u32,
    touch_lru: bool,
    entry_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` and key pointers are valid.
        let (host, key) = unsafe {
            (
                &mut *h.cast::<LookupCacheHost>(),
                build_lookup_key(p0, l0, p1, l1, p2, l2),
            )
        };
        let ptr = host.lookup.find(&key, touch_lru) as *mut c_void;
        // SAFETY: `entry_out` is writable.
        unsafe { entry_out.write(ptr) };
        Ok(())
    })
}

/// Inserts `(key, entry, charge)` into `LookupLruCache`.
///
/// # Safety
/// `h` and key parts must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_lru_insert(
    h: *mut c_void,
    p0: *const c_char,
    l0: u32,
    p1: *const c_char,
    l1: u32,
    p2: *const c_char,
    l2: u32,
    entry: *mut c_void,
    charge: usize,
    track_lru: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` and key pointers are valid.
        let (host, key) = unsafe {
            (
                &mut *h.cast::<LookupCacheHost>(),
                build_lookup_key(p0, l0, p1, l1, p2, l2),
            )
        };
        host.lookup.insert(key, entry as usize, charge, track_lru);
        Ok(())
    })
}

/// Evicts the LRU entry from `LookupLruCache` and returns its handle (`lookup_evict`).
///
/// # Safety
/// `h` and `victim_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_lru_evict(
    h: *mut c_void,
    victim_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` is valid.
        let host = unsafe { &mut *h.cast::<LookupCacheHost>() };
        let v = host
            .lookup
            .evict_lru()
            .map_or(ptr::null_mut(), |p| p as *mut c_void);
        // SAFETY: `victim_out` is writable.
        unsafe { victim_out.write(v) };
        Ok(())
    })
}

/// Queries `(members, total_bytes)` of `LookupLruCache`.
///
/// # Safety
/// `h` and non-null out pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_lru_stats(
    h: *const c_void,
    members_out: *mut usize,
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `h` is valid.
        let host = unsafe { &*h.cast::<LookupCacheHost>() };
        // SAFETY: non-null out pointers are writable.
        unsafe {
            if !members_out.is_null() {
                members_out.write(host.lookup.len());
            }
            if !bytes_out.is_null() {
                bytes_out.write(host.lookup.total_bytes);
            }
        }
        Ok(())
    })
}

/// Returns static C string for `lookup_stage` (`f2_lookup_pg.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_lookup_stage_name(status: c_int) -> *const c_char {
    match lookup_stage_name(status) {
        "lock acquisition" => c"lock acquisition".as_ptr(),
        "relation and column resolution" => c"relation and column resolution".as_ptr(),
        "predicate preparation" => c"predicate preparation".as_ptr(),
        "journal validation" => c"journal validation".as_ptr(),
        "snapshot acquisition" => c"snapshot acquisition".as_ptr(),
        "probe planning" => c"probe planning".as_ptr(),
        "cache initialization" => c"cache initialization".as_ptr(),
        _ => c"unknown".as_ptr(),
    }
}
