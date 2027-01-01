use crate::guard::opt_slice;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_part::lookup::cache::{DirtyViewCache, EntitySetAssocCache, LookupCacheKey, LookupLruCache, StrPoolIndex};
pub use sift_f2_part::lookup::decl::{LookupDeclErr, is_bypass_suffix, lookup_stage_name, parse_lookup_decl};
use sift_f2_part::lookup::decl::{ParsedLookupDecl, SchemaLeafMeta, base_part_zones_pruned, match_schema_leaf};
use sift_pg_base::pg::{McxtOps as _, McxtRef};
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
pub fn lookup_decl(cx: McxtRef<'_>, d: &ParsedLookupDecl) -> Result<CListLookupDecl, sift_host::SiftError> {
    let copy = |s: &str| -> Result<_, sift_host::SiftError> {
        let bytes = cx.alloc_zeroed_slice::<u8>(s.len() + 1)?;
        bytes[..s.len()].copy_from_slice(s.as_bytes());
        Ok(bytes.as_mut_ptr().cast())
    };
    let optional = |s: Option<&str>| s.map(copy).transpose().map(Option::unwrap_or_default);
    let pair = |p: &[Option<String>; 2]| -> Result<_, sift_host::SiftError> {
        Ok([optional(p[0].as_deref())?, optional(p[1].as_deref())?])
    };
    Ok(CListLookupDecl {
        list_path: copy(&d.list_path)?,
        fk: copy(&d.fk)?,
        schema: pair(&d.schema)?,
        relation: [copy(&d.relation[0])?, copy(&d.relation[1])?],
        entity_pk: copy(&d.entity_pk)?,
        entity_attr: copy(&d.entity_attr)?,
        lk_attr: copy(&d.lk_attr)?,
        key: pair(&d.key)?,
        raw: pair(&d.raw)?,
        out: pair(&d.out)?,
        where_sql: ptr::null_mut(),
        bypass: optional(d.bypass.as_deref())?,
    })
}
pub unsafe fn sift_rs_lookup_match_leaf(cols: &[CSchemaLeafMeta], name: &CStr, parent: c_int) -> c_int {
    unsafe {
        let metas: Vec<SchemaLeafMeta<'_>> = cols
            .iter()
            .map(|c| {
                let att = sift_pg_base::guard::cstr_or_empty(c.att_name);
                let path = crate::f2::storage::common::cstr_or_empty(c.path);
                SchemaLeafMeta { parent: c.parent, lane: c.lane, derived: c.derived, att_name: att, path }
            })
            .collect();
        match_schema_leaf(&metas, name.to_str().unwrap_or(""), parent).map_or(-1, |i| i as i32)
    }
}
pub fn sift_rs_deps_base_zones_pruned(zones: &[CZone], dirty_ids: &[i64]) -> bool {
    let tuples: Vec<_> = zones.iter().map(|z| (z.flags, z.min, z.max)).collect();
    base_part_zones_pruned(&tuples, dirty_ids)
}
use super::build_read::CDerivedLookupEntry;
use super::raw_remap::CDerivedLookupKey;
#[derive(Debug, Default)]
pub struct LookupCacheHost {
    entity: EntitySetAssocCache,
    str_pool: StrPoolIndex,
    lookup: LookupLruCache,
    dirty: DirtyViewCache,
}
pub fn sift_rs_dirty_view_probe(
    host: &mut LookupCacheHost,
    key: &[u8; 32],
    budget: usize,
    entry_out: &mut *mut c_void,
    reset_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let found = host.dirty.find(key);
    *reset_out = found == 0 && host.dirty.needs_reset(budget);
    if *reset_out {
        host.dirty.clear();
    }
    *entry_out = found as *mut c_void;
    Ok(())
}
pub fn sift_rs_dirty_view_insert(
    host: &mut LookupCacheHost,
    key: &[u8; 32],
    entry: *mut c_void,
    entry_bytes: usize,
) -> Result<(), sift_host::SiftError> {
    host.dirty.insert(*key, entry as usize, entry_bytes);
    Ok(())
}
pub fn sift_rs_str_pool_find(
    host: &LookupCacheHost,
    bytes: &[u8],
    atom_out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    *atom_out = host.str_pool.find(bytes) as *const c_void;
    Ok(())
}
pub fn sift_rs_str_pool_insert(
    host: &mut LookupCacheHost,
    bytes: &[u8],
    atom: *const c_void,
) -> Result<(), sift_host::SiftError> {
    host.str_pool.insert(bytes, atom as usize);
    Ok(())
}
pub fn sift_rs_entity_cache_find(
    host: &LookupCacheHost,
    key: i64,
    attr_out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    *attr_out = host.entity.find(key) as *const c_void;
    Ok(())
}
pub fn sift_rs_entity_cache_put(
    host: &mut LookupCacheHost,
    key: i64,
    attr: *const c_void,
    allow_grow: bool,
) -> Result<(), sift_host::SiftError> {
    host.entity.put(key, attr as usize, |_| allow_grow);
    Ok(())
}
pub fn sift_rs_entity_cache_erase(host: &mut LookupCacheHost, key: i64) -> Result<(), sift_host::SiftError> {
    host.entity.erase(key);
    Ok(())
}
pub fn sift_rs_entity_filter_missing_fks(
    host: &LookupCacheHost,
    fks: &mut [i64],
    last: Option<i64>,
    out_n: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    *out_n = host.entity.filter_missing_fks(fks, last) as c_int;
    Ok(())
}
impl CDerivedLookupKey {
    unsafe fn cache_key(&self) -> LookupCacheKey {
        let part = |p: *const c_char, len: u32| (!p.is_null()).then(|| unsafe { opt_slice(p.cast(), len as usize) });
        LookupCacheKey::from_slices(
            part(self.attribute, self.attribute_len),
            part(self.keys[0], self.lengths[0]),
            part(self.keys[1], self.lengths[1]),
        )
    }
}
pub unsafe fn sift_rs_lookup_lru_find(
    host: &mut LookupCacheHost,
    key: &CDerivedLookupKey,
    touch_lru: bool,
    entry_out: &mut *mut CDerivedLookupEntry,
) -> Result<(), sift_host::SiftError> {
    *entry_out = host.lookup.find(&unsafe { key.cache_key() }, touch_lru) as *mut CDerivedLookupEntry;
    Ok(())
}
pub unsafe fn sift_rs_lookup_lru_insert(
    host: &mut LookupCacheHost,
    entry: *mut CDerivedLookupEntry,
    track_lru: bool,
) -> Result<(), sift_host::SiftError> {
    let e = unsafe { &*entry };
    host.lookup.insert(unsafe { e.key.cache_key() }, entry as usize, e.charge, track_lru);
    Ok(())
}
pub fn sift_rs_lookup_lru_evict(
    host: &mut LookupCacheHost,
    victim_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    *victim_out = host.lookup.evict_lru().map_or(ptr::null_mut(), |v| v as *mut c_void);
    Ok(())
}
pub fn sift_rs_lookup_lru_stats(
    host: &LookupCacheHost,
    members_out: &mut usize,
    bytes_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    *members_out = host.lookup.len();
    *bytes_out = host.lookup.total_bytes;
    Ok(())
}
