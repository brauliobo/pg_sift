use crate::f2::storage::common::pg_alloc_cur;
use crate::guard::opt_slice;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_part::lookup::cache::{
    DirtyViewCache, EntitySetAssocCache, LookupCacheKey, LookupLruCache, StrPoolIndex,
};
use sift_f2_part::lookup::decl::{
    LookupDeclErr, SchemaLeafMeta, base_part_zones_pruned, is_bypass_suffix, lookup_stage_name,
    match_schema_leaf, parse_lookup_decl,
};
/// C-ABI mirror of `SiftListLookupDecl` (`src/col/api/predicate.h`, 136 bytes).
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
pub use crate::f2::storage::abi::granule::CZone;
const _: () = assert!(size_of::<CZone>() == 24);
fn pg_strdup(s: &str) -> Result<*mut c_char, sift_host::SiftError> {
    let b = s.as_bytes();
    let p = pg_alloc_cur(b.len() + 1, false)?;
    unsafe {
        sift_pg_base::guard::write_slice(p, b.as_ref());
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
pub unsafe fn sift_rs_lookup_decl_parse(
    input: *const c_char,
    unnest: *const c_char,
    out: *mut CListLookupDecl,
    where_tail_out: *mut *mut c_char,
    expected_out: *mut *const c_char,
    rc_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let inp = CStr::from_ptr(input).to_str().unwrap_or("");
        let unn = if unnest.is_null() {
            None
        } else {
            Some(CStr::from_ptr(unnest).to_str().unwrap_or(""))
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
                out.write(cdecl);
                where_tail_out.write(wt);
                expected_out.write(ptr::null());
                rc_out.write(0);
            }
            Err(LookupDeclErr::UnclosedQuote) => {
                expected_out.write(c"unterminated quoted identifier".as_ptr());
                rc_out.write(1);
            }
            Err(LookupDeclErr::Expected(tok)) => {
                let p = pg_strdup(tok)?;
                expected_out.write(p);
                rc_out.write(2);
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_lookup_is_bypass_suffix(
    s: *const c_char,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let text = crate::f2::storage::common::opt_cstr_str(s);
        ok_out.write(is_bypass_suffix(text));
        Ok(())
    }
}
pub unsafe fn sift_rs_lookup_match_leaf(
    cols: &[CSchemaLeafMeta],
    name: *const c_char,
    parent: c_int,
    idx_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cslice, name_s) = (cols, CStr::from_ptr(name).to_str().unwrap_or(""));
        let metas: Vec<SchemaLeafMeta<'_>> = cslice
            .iter()
            .map(|c| {
                let att = CStr::from_ptr(c.att_name).to_str().unwrap_or("");
                let path = crate::f2::storage::common::opt_cstr_str(c.path);
                SchemaLeafMeta {
                    parent: c.parent,
                    lane: c.lane,
                    derived: c.derived,
                    att_name: att,
                    path,
                }
            })
            .collect();
        let idx = match_schema_leaf(&metas, name_s, parent).map_or(-1, |i| i as i32);
        idx_out.write(idx);
        Ok(())
    }
}
/* ---- Base zone pruning (`f2_lookup_pg.c`) ---- */
pub unsafe fn sift_rs_deps_base_zones_pruned(
    zones: &[CZone],

    dirty_ids: &[i64],

    pruned_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (zs, ids) = (zones, dirty_ids);
        let tuples: Vec<(u32, i64, i64)> = zs.iter().map(|z| (z.flags, z.min, z.max)).collect();
        pruned_out.write(base_part_zones_pruned(&tuples, ids));
        Ok(())
    }
}
/* ---- Lookup caches (`cache.c`, `probe.c`) ---- */
pub(crate) struct LookupCacheHost {
    entity: EntitySetAssocCache,
    str_pool: StrPoolIndex,
    lookup: LookupLruCache,
    dirty: DirtyViewCache,
}
pub unsafe fn sift_rs_lookup_cache_new(out: *mut *mut c_void) -> Result<(), sift_host::SiftError> {
    let h = Box::new(LookupCacheHost {
        entity: EntitySetAssocCache::new(),
        str_pool: StrPoolIndex::new(),
        lookup: LookupLruCache::new(),
        dirty: DirtyViewCache::new(),
    });
    unsafe { out.write(Box::into_raw(h).cast()) };
    Ok(())
}
pub unsafe fn sift_rs_dirty_view_probe(
    h: *mut c_void,
    key32: &[u8],
    budget: usize,
    entry_out: *mut *mut c_void,
    reset_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (host, ksl) = (&mut *h.cast::<LookupCacheHost>(), key32);
        let mut key = [0u8; 32];
        key.copy_from_slice(ksl);
        let found = host.dirty.find(&key);
        let reset = if found == 0 && host.dirty.needs_reset(budget) {
            host.dirty.clear();
            true
        } else {
            false
        };
        entry_out.write((found as *mut u8).cast());
        reset_out.write(reset);
        Ok(())
    }
}
pub unsafe fn sift_rs_dirty_view_insert(
    h: *mut c_void,
    key32: &[u8],
    entry: *mut c_void,
    entry_bytes: usize,
) -> Result<(), sift_host::SiftError> {
    let (host, ksl) = unsafe { (&mut *h.cast::<LookupCacheHost>(), key32) };
    let mut key = [0u8; 32];
    key.copy_from_slice(ksl);
    host.dirty.insert(key, entry as usize, entry_bytes);
    Ok(())
}
pub unsafe fn sift_rs_lookup_cache_free(h: *mut c_void) {
    if !h.is_null() {
        unsafe { drop(Box::from_raw(h.cast::<LookupCacheHost>())) };
    }
}
pub unsafe fn sift_rs_str_pool_find(
    h: *const c_void,
    bytes: *const c_char,
    len: u32,
    atom_out: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (host, sl) = (
            &*h.cast::<LookupCacheHost>(),
            opt_slice(bytes.cast::<u8>(), len as usize),
        );
        let p = host.str_pool.find(sl) as *const u8;
        atom_out.write(p.cast());
        Ok(())
    }
}
pub unsafe fn sift_rs_str_pool_insert(
    h: *mut c_void,
    bytes: *const c_char,
    len: u32,
    atom: *const c_void,
) -> Result<(), sift_host::SiftError> {
    let (host, sl) = unsafe {
        (
            &mut *h.cast::<LookupCacheHost>(),
            opt_slice(bytes.cast::<u8>(), len as usize),
        )
    };
    host.str_pool.insert(sl, atom as usize);
    Ok(())
}
pub unsafe fn sift_rs_entity_cache_find(
    h: *const c_void,
    key: i64,
    attr_out: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let host = &*h.cast::<LookupCacheHost>();
        let p = host.entity.find(key) as *const u8;
        attr_out.write(p.cast());
        Ok(())
    }
}
pub unsafe fn sift_rs_entity_cache_put(
    h: *mut c_void,
    key: i64,
    attr: *const c_void,
    allow_grow: bool,
) -> Result<(), sift_host::SiftError> {
    let host = unsafe { &mut *h.cast::<LookupCacheHost>() };
    host.entity.put(key, attr as usize, |_| allow_grow);
    Ok(())
}
pub unsafe fn sift_rs_entity_cache_erase(
    h: *mut c_void,
    key: i64,
) -> Result<(), sift_host::SiftError> {
    let host = unsafe { &mut *h.cast::<LookupCacheHost>() };
    host.entity.erase(key);
    Ok(())
}
pub unsafe fn sift_rs_entity_filter_missing_fks(
    h: *const c_void,
    fks: &mut [i64],

    has_last: bool,
    last_fk: i64,
    out_n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (host, sl) = (&*h.cast::<LookupCacheHost>(), fks);
        let n = host
            .entity
            .filter_missing_fks(sl, has_last.then_some(last_fk));
        out_n.write(n as i32);
        Ok(())
    }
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
            Some(unsafe { opt_slice(p.cast::<u8>(), l as usize) })
        }
    };
    LookupCacheKey::from_slices(opt(p0, l0), opt(p1, l1), opt(p2, l2))
}
#[derive(Debug)]
pub struct SiftRsLookupLruFindArgs {
    pub h: *mut c_void,
    pub p0: *const c_char,
    pub l0: u32,
    pub p1: *const c_char,
    pub l1: u32,
    pub p2: *const c_char,
    pub l2: u32,
    pub touch_lru: bool,
    pub entry_out: *mut *mut c_void,
}
pub unsafe fn sift_rs_lookup_lru_find(
    SiftRsLookupLruFindArgs {
        h,
        p0,
        l0,
        p1,
        l1,
        p2,
        l2,
        touch_lru,
        entry_out,
    }: SiftRsLookupLruFindArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (host, key) = (
            &mut *h.cast::<LookupCacheHost>(),
            build_lookup_key(p0, l0, p1, l1, p2, l2),
        );
        let ptr = host.lookup.find(&key, touch_lru) as *mut u8;
        entry_out.write(ptr.cast());
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsLookupLruInsertArgs {
    pub h: *mut c_void,
    pub p0: *const c_char,
    pub l0: u32,
    pub p1: *const c_char,
    pub l1: u32,
    pub p2: *const c_char,
    pub l2: u32,
    pub entry: *mut c_void,
    pub charge: usize,
    pub track_lru: bool,
}
pub unsafe fn sift_rs_lookup_lru_insert(
    SiftRsLookupLruInsertArgs {
        h,
        p0,
        l0,
        p1,
        l1,
        p2,
        l2,
        entry,
        charge,
        track_lru,
    }: SiftRsLookupLruInsertArgs,
) -> Result<(), sift_host::SiftError> {
    let (host, key) = unsafe {
        (
            &mut *h.cast::<LookupCacheHost>(),
            build_lookup_key(p0, l0, p1, l1, p2, l2),
        )
    };
    host.lookup.insert(key, entry as usize, charge, track_lru);
    Ok(())
}
pub unsafe fn sift_rs_lookup_lru_evict(
    h: *mut c_void,
    victim_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let host = &mut *h.cast::<LookupCacheHost>();
        let v = host
            .lookup
            .evict_lru()
            .map_or(ptr::null_mut(), |p| p as *mut u8);
        victim_out.write(v.cast());
        Ok(())
    }
}
pub unsafe fn sift_rs_lookup_lru_stats(
    h: *const c_void,
    members_out: *mut usize,
    bytes_out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let host = &*h.cast::<LookupCacheHost>();
        if !members_out.is_null() {
            members_out.write(host.lookup.len());
        }
        if !bytes_out.is_null() {
            bytes_out.write(host.lookup.total_bytes);
        }
        Ok(())
    }
}
pub fn sift_rs_lookup_stage_name(status: c_int) -> *const c_char {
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
