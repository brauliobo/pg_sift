use crate::f2::preagg::api::abi::{CColSchema, CListLookupSource};
use crate::f2::preagg::common::ACCESS_SHARE_LOCK;
use crate::f2::preagg::lookup::cache::{sift_derived_cache_close, sift_derived_cache_entity};
use crate::f2::preagg::pdl::lookup::sift_derived_cache_open;
use crate::f2::preagg::pdl::lookup_ddl::{
    sift_list_lookup_option, sift_list_lookup_parse, sift_list_lookup_source,
};
use crate::f2::preagg::pdl::lookup_probe::sift_derived_cache_probe;
use crate::preagg::lookup::orch::CDerivedListCache;
use crate::preagg::pdl::abi::CPdlDerivedOptions;
use sift_pg_sys::pg_relation_options;
use crate::scope::store::cfg::structs::{
    CF2Store, CGranuleView, sift_pg_granule_ints, sift_pg_granule_strs, sift_pg_slot_phys_direct,
};
use crate::scope::store::list::cube::{
    CSiftScopeListCubeGroup, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR,
};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::structs::CScopeParts;
use crate::shared::{CDerivedLookupEntry, CDerivedLookupKey, DerivedStrHdr};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

pub(crate) const SLC_GRP_LIST_LOOKUP: u8 = 2;

/// Exact C ABI mirror of `ScopeReloptions` in `postgres/buf/scope/options.c`.
#[repr(C)]
struct CScopeReloptions {
    common: CPdlDerivedOptions,
    pairs: c_int,
    dims: c_int,
    measures: c_int,
    topk: c_int,
    ring_cols: c_int,
    list_lookup: c_int,
}
const _: () = assert!(core::mem::offset_of!(CScopeReloptions, list_lookup) == 68);

unsafe fn scope_list_lookup_opt(
    scope_rel: *mut sift_abi::HostRel,
    base_rel: *mut sift_abi::HostRel,
) -> *const c_char {
    if scope_rel.is_null() || scope_rel == base_rel {
        return ptr::null();
    }
    let opts = unsafe { pg_relation_options(scope_rel.cast()) }.cast::<CScopeReloptions>();
    if opts.is_null() {
        return ptr::null();
    }
    let off = unsafe { (*opts).list_lookup };
    if off <= 0 {
        return ptr::null();
    }
    unsafe { opts.cast::<c_char>().add(off as usize) }
}

pub(crate) struct SlcLookupState {
    cache: *mut sift_abi::HostLookupCache,
    pub(crate) group_idx: u8,
    pub(crate) fk_leaf: i32,
    pub(crate) bypass_leaf: i32,
    pub(crate) has_key1: bool,
    pub(crate) n_out: u8,
}

impl SlcLookupState {
    /// If the `sift_scope` index (or, as fallback, the base `sift_col` index)
    /// declares `list_lookup` on one of the detected list-cube groups, open a
    /// lookup cache and append a mapped group (`complete = 1 | SLC_GRP_LIST_LOOKUP`)
    /// to `groups`.
    pub(crate) unsafe fn try_open(
        scope_rel: *mut sift_abi::HostRel,
        base_rel: *mut sift_abi::HostRel,
        store: *const sift_pg_table::types::CSiftF2Store,
        snap: *mut sift_abi::HostSnap,
        cx: *mut sift_abi::HostMemCtx,
        groups: &mut [CSiftScopeListCubeGroup; SIFT_SLC_MAX_GROUPS],
        ng: &mut u16,
    ) -> Option<Self> {
        unsafe {
            if base_rel.is_null()
                || store.is_null()
                || usize::from(*ng) >= SIFT_SLC_MAX_GROUPS
            {
                return None;
            }
            let st = &*store.cast::<CF2Store>();
            let scope_opt = scope_list_lookup_opt(scope_rel, base_rel);
            let from_scope = !scope_opt.is_null();
            let source = if from_scope {
                let decl = sift_list_lookup_parse(scope_opt, ptr::null());
                if decl.is_null() {
                    return None;
                }
                CListLookupSource {
                    index: scope_rel,
                    base: base_rel.cast(),
                    schema: st.schema.cast::<CColSchema>(),
                    decl: decl.cast(),
                }
            } else if !sift_list_lookup_option(base_rel).is_null() {
                sift_list_lookup_source(base_rel)
            } else {
                return None;
            };
            if source.decl.is_null() {
                return None;
            }
            let mut cache = sift_derived_cache_open(
                &source,
                st.ncols,
                ptr::null(),
                snap,
                cx,
                ptr::null_mut(),
            );
            if cache.is_null() && from_scope {
                // Enable and bind lookup journals on first build when list_lookup
                // is declared directly on sift_scope (bypassing base sift_col DDL).
                crate::preagg::pdl::lookup::sift_list_lookup_ddl(&source);
                cache = sift_derived_cache_open(
                    &source,
                    st.ncols,
                    ptr::null(),
                    snap,
                    cx,
                    ptr::null_mut(),
                );
            }
            if cache.is_null() {
                return None;
            }
            let c = &*cache.cast::<CDerivedListCache>();
            let r = &c.r;
            let raw_gi = (0..usize::from(*ng)).find(|&i| groups[i].parent_leaf == r.group as u16);
            let Some(raw_gi) = raw_gi else {
                sift_derived_cache_close(cache.cast(), ACCESS_SHARE_LOCK);
                return None;
            };
            let n_out = c.h.n_out;
            if n_out == 0 || n_out > 2 || r.raw[0] < 0 {
                sift_derived_cache_close(cache.cast(), ACCESS_SHARE_LOCK);
                return None;
            }
            let raw_grp = groups[raw_gi];
            let mut mapped = CSiftScopeListCubeGroup {
                parent_leaf: raw_grp.parent_leaf,
                complete: 1 | SLC_GRP_LIST_LOOKUP,
                nval: raw_grp.nval,
                val_leaf: raw_grp.val_leaf,
                val_is_float: raw_grp.val_is_float,
                ..CSiftScopeListCubeGroup::default()
            };
            // Put lookup input/output leaves first so str_mask prefixes 0b001, 0b011
            // align with (mapped_cat) and (mapped_cat, mapped_sub).
            mapped.str_leaf[0] = r.raw[0] as u16;
            mapped.nstr = 1;
            let has_key1 = r.key[1] != 0 && r.raw[1] >= 0;
            if n_out >= 2 && r.raw[1] >= 0 {
                mapped.str_leaf[1] = r.raw[1] as u16;
                mapped.nstr = 2;
            }
            for j in 0..usize::from(raw_grp.nstr) {
                let lf = raw_grp.str_leaf[j];
                let already = (0..usize::from(mapped.nstr)).any(|k| mapped.str_leaf[k] == lf);
                if !already && usize::from(mapped.nstr) < SIFT_SLC_MAX_STR {
                    mapped.str_leaf[usize::from(mapped.nstr)] = lf;
                    mapped.nstr += 1;
                }
            }
            let group_idx = *ng as u8;
            groups[usize::from(*ng)] = mapped;
            *ng += 1;
            // Also append a compact raw enum-only group keeping only unmapped
            // string leaves (e.g. tag/enum) so overall/unmapped rollups remain
            // complete even if the full raw group overflows its string dict on
            // high-cardinality unmapped lookup-key columns.
            if usize::from(*ng) < SIFT_SLC_MAX_GROUPS {
                let mut raw_compact = CSiftScopeListCubeGroup {
                    parent_leaf: raw_grp.parent_leaf,
                    complete: 1,
                    nval: raw_grp.nval,
                    val_leaf: raw_grp.val_leaf,
                    val_is_float: raw_grp.val_is_float,
                    ..CSiftScopeListCubeGroup::default()
                };
                for j in 0..usize::from(raw_grp.nstr) {
                    let lf = raw_grp.str_leaf[j];
                    let is_lk_key = lf == r.raw[0] as u16
                        || (n_out >= 2 && r.raw[1] >= 0 && lf == r.raw[1] as u16);
                    if !is_lk_key && usize::from(raw_compact.nstr) < SIFT_SLC_MAX_STR {
                        raw_compact.str_leaf[usize::from(raw_compact.nstr)] = lf;
                        raw_compact.nstr += 1;
                    }
                }
                if raw_compact.nstr < raw_grp.nstr {
                    groups[usize::from(*ng)] = raw_compact;
                    *ng += 1;
                }
            }
            Some(Self {
                cache: cache.cast(),
                group_idx,
                fk_leaf: r.fk,
                bypass_leaf: r.bypass,
                has_key1,
                n_out: n_out as u8,
            })
        }
    }

    /// Read per-row FK values (if `fk_leaf != member_leaf`) and per-row bypass
    /// flags for the current granule. Returns `Ok(None)` if tags are not exact.
    pub(crate) unsafe fn read_granule_meta(
        &self,
        p_ptr: *mut CScopeParts,
        s_ptr: *mut u8,
        v: &CGranuleView,
        nr: usize,
        member_leaf: i32,
        mem: &[i64],
        mn: &[bool],
    ) -> Result<Option<(Vec<i64>, Vec<bool>, Vec<bool>)>, SiftError> {
        unsafe {
            let (fks, fk_nulls) = if self.fk_leaf == member_leaf {
                (mem.to_vec(), mn.to_vec())
            } else {
                let mut fp = -1i32;
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), self.fk_leaf, false, &mut fp)?;
                if fp < 0 {
                    return Ok(None);
                }
                let mut vals = vec![0i64; nr];
                let mut nulls = vec![false; nr];
                sift_pg_granule_ints(v, fp, vals.as_mut_ptr(), nulls.as_mut_ptr())?;
                (vals, nulls)
            };
            let mut bypass = vec![false; nr];
            if self.bypass_leaf >= 0 {
                let mut bp = -1i32;
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), self.bypass_leaf, false, &mut bp)?;
                if bp < 0 {
                    return Ok(None);
                }
                let mut cells: Vec<CSiftStrCell> =
                    vec![sift_pg_base::zero::FromZeros::new_zeroed(); nr];
                sift_pg_granule_strs(v, bp, cells.as_mut_ptr())?;
                for r in 0..nr {
                    bypass[r] = !cells[r].isnull;
                }
            }
            Ok(Some((fks, fk_nulls, bypass)))
        }
    }

    /// Map a single fact's elements in place, storing owned mapped strings in
    /// `arena` and returning the mapped `(strs, vals)` vectors (skipping
    /// elements whose mapped `cat` is NULL).
    pub(crate) unsafe fn map_fact_elems<'a>(
        &self,
        fk: i64,
        fk_null: bool,
        is_bypass: bool,
        raw_strs: &[[Option<&'a [u8]>; SIFT_SLC_MAX_STR]],
        raw_vals: &[[Option<f64>; 2]],
        arena: &'a mut Vec<Vec<u8>>,
        out_strs: &mut Vec<[Option<&'a [u8]>; SIFT_SLC_MAX_STR]>,
        out_vals: &mut Vec<[Option<f64>; 2]>,
    ) -> bool {
        unsafe {
            out_strs.clear();
            out_vals.clear();
            if is_bypass {
                for (sr, vr) in raw_strs.iter().zip(raw_vals.iter()) {
                    if sr[0].is_some() {
                        out_strs.push(*sr);
                        out_vals.push(*vr);
                    }
                }
                return true;
            }
            if fk_null {
                return true;
            }
            let mut attr: *const DerivedStrHdr = ptr::null();
            if !sift_derived_cache_entity(self.cache, fk, (&raw mut attr).cast()) {
                return false;
            }
            if attr.is_null() {
                return true;
            }
            let attr_p = attr.add(1).cast::<c_char>();
            let attr_len = (*attr).len;
            // Collect mapped output bytes first into `arena` so slices stay valid.
            let mut pending: Vec<(
                Option<usize>,
                Option<usize>,
                Option<&'a [u8]>,
                [Option<f64>; 2],
            )> = Vec::with_capacity(raw_strs.len());
            arena.clear();
            for (sr, vr) in raw_strs.iter().zip(raw_vals.iter()) {
                let Some(k0) = sr[0] else {
                    continue;
                };
                if self.has_key1 && sr[1].is_none() {
                    continue;
                }
                let mut key = CDerivedLookupKey {
                    attribute: attr_p,
                    attribute_len: attr_len,
                    keys: [k0.as_ptr().cast(), ptr::null()],
                    lengths: [k0.len() as u32, 0],
                    ..CDerivedLookupKey::default()
                };
                if let Some(k1) = sr[1].filter(|_| self.has_key1) {
                    key.keys[1] = k1.as_ptr().cast();
                    key.lengths[1] = k1.len() as u32;
                }
                let mut scratch = CDerivedLookupEntry::default();
                let entry = sift_derived_cache_probe(
                    self.cache.cast(),
                    (&raw const key).cast(),
                    (&raw mut scratch).cast(),
                )
                .cast::<CDerivedLookupEntry>();
                if entry.is_null() {
                    continue;
                }
                if (*entry).invalid {
                    return false;
                }
                let s0 = (*entry).out[0];
                if s0.is_null() {
                    continue;
                }
                let idx0 = arena.len();
                arena.push(opt_slice(s0.add(1).cast::<u8>(), (*s0).len as usize).to_vec());
                let idx1 = if self.n_out >= 2 {
                    let s1 = (*entry).out[1];
                    if s1.is_null() {
                        None
                    } else {
                        let i = arena.len();
                        arena.push(opt_slice(s1.add(1).cast::<u8>(), (*s1).len as usize).to_vec());
                        Some(i)
                    }
                } else {
                    None
                };
                let extra_str = if self.n_out >= 2 { sr[2] } else { sr[1] };
                pending.push((Some(idx0), idx1, extra_str, *vr));
            }
            for (i0, i1, extra, vr) in pending {
                let mut row: [Option<&'a [u8]>; SIFT_SLC_MAX_STR] = [None; SIFT_SLC_MAX_STR];
                if let Some(a0) = i0 {
                    row[0] = Some(arena[a0].as_slice());
                }
                if self.n_out >= 2 {
                    if let Some(a1) = i1 {
                        row[1] = Some(arena[a1].as_slice());
                    }
                    row[2] = extra;
                } else {
                    row[1] = extra;
                }
                out_strs.push(row);
                out_vals.push(vr);
            }
            true
        }
    }
}

impl Drop for SlcLookupState {
    fn drop(&mut self) {
        if !self.cache.is_null() {
            unsafe {
                sift_derived_cache_close(self.cache, ACCESS_SHARE_LOCK);
            }
            self.cache = ptr::null_mut();
        }
    }
}
