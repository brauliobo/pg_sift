use super::scan::store_part_phys_impl;
use super::types::{
    CPlanSnapshot, JPATH_MAX_LEAF, JpathKey, PG_INVALID_BLOCK, SIFT_SEC_VARIANT_EXC, partentry_disk_tail_blk,
    pg_check_interrupts, pin_gdir, run_store,
};
use super::{store_from_oid_ref, store_open_impl};
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::CExcReader;
use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::cstr_or_empty;
use crate::storage::store::pg::{pg_part_open_desc, pg_pin_exc, pg_pin_open, pg_pin_release, pg_pin_zones};
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_f2_l0::rows::Values;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_f2_part::store::cover::{PathCoverage, PathKey, paths_covered};
use sift_f2_part::store::scan::{
    JpathColMeta, cd_att_bloom, col_float8_all_bounded, col_tags_all_exact, find_jsonb_leaf_at,
    find_jsonb_map_value_leaf, float8_col_zones_bounded, is_value_leaf,
};
use sift_f2_part::store::state::JpathLocalCache;
use sift_f2_scope_store::list_meas::path_tag_exact;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMemCtx};
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static JPATH_LOCAL: RefCell<JpathLocalCache> = RefCell::new(JpathLocalCache::new());
}
use super::jsonb_key::{jpath_key_bytes, jpath_make_key, jpath_shm_lookup, jpath_shm_store, plan_unhydrated_tail_hash};
fn resolve_jsonb_leaf(
    s: &CSiftF2Store,
    att: c_int,
    path: Option<&sift_abi::PgList>,
    mode: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        let (sch, first) = {
            let f = if att >= 1 && att <= s.natts { *s.att_first.add(att as usize) } else { -1 };
            (&*s.schema, f)
        };
        let cdefs = sch.cols();
        let metas: Vec<JpathColMeta<'_>> = cdefs
            .iter()
            .map(|d| JpathColMeta {
                attno: c_int::from(d.attno),
                parent: c_int::from(d.parent),
                lane: d.lane,
                kind: d.kind,
                store: d.store,
                col_type: d.r#type,
                name: cstr_or_empty(d.name),
                path: cstr_or_empty(d.path),
            })
            .collect();
        let path_ptr = path.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
        let kstrs: Vec<_> = sift_pg_base::pg::list_iter::<sift_pg_base::sys::String>(path_ptr)
            .map(|s| cstr_or_empty(sift_pg_base::sys::pg_str_value(s)))
            .collect();
        let first_opt = (first >= 0).then_some(first as usize);
        let res = match mode {
            0 => find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "", true).map_or(-1, |i| i as c_int),
            1 => {
                if let Some(l) = find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "", true) {
                    if is_value_leaf(metas[l].store, metas[l].col_type) { l as c_int } else { -1 }
                } else {
                    find_jsonb_map_value_leaf(&metas, first_opt, att, &kstrs).map_or(-1, |i| i as c_int)
                }
            }
            _ => {
                let ok = find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "", false).is_some()
                    || find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "[]", false).is_some()
                    || (!kstrs.is_empty()
                        && find_jsonb_leaf_at(&metas, first_opt, att, &kstrs[..kstrs.len() - 1], ".*", false)
                            .is_some());
                c_int::from(ok)
            }
        };
        Ok(res)
    }
}
fn path_granule_exact_impl(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    dir: &[CGranuleDesc],
    exc: &SiftVariantExcSummary,
) -> Result<bool, SiftError> {
    unsafe {
        let (ncols, gd) = (part.hdr().ncols as usize, &dir[exc.granule as usize]);
        let mut want = vec![false; ncols.max(1)];
        if (exc.col as usize) < want.len() {
            want[exc.col as usize] = true;
        }
        let data_len = gd.data_len as usize;
        let mut rec = crate::storage::root::stor::sift_f2d_alloc_huge(None, data_len, true)?;
        let rec_s = crate::guard::opt_slice_mut(rec.as_mut_ptr().cast(), data_len);
        let mut reader = CExcReader::new_zeroed();
        let st = super::op_dispatch::open_reader(
            rel,
            part,
            &want,
            gd,
            rec_s,
            &mut reader,
            u64::from(exc.granule),
            u64::from(exc.col),
        );
        st?;
        let entries = crate::guard::opt_slice(reader.entries, reader.n_entries as usize);
        let exact = entries.iter().all(|e| path_tag_exact(e.reserved));
        super::op_dispatch::close_reader(&mut reader)?;

        Ok(exact)
    }
}
fn part_paths_exact(
    rel: &sift_abi::HostRel,
    store: Option<&CSiftF2Store>,
    d: &CSiftPartDesc,
    part_id: u32,
    leaves: &[i32],
    strict_leaf: c_int,
) -> Result<bool, SiftError> {
    let store = store;
    unsafe {
        let part = &*pg_part_open_desc(rel, d, part_id)?.as_ptr();
        use sift_pg_base::pg::OnRelation;
        let reader = sift_pg_col::host::types::PartReader::borrow(rel, part)?;
        let section = crate::storage::part::base::api::sift_r3_part_read_section(reader, SIFT_SEC_VARIANT_EXC as u16)
            .on_relation(rel)?;
        let exc = crate::storage::abi::plain::records::<SiftVariantExcSummary>(section.as_deref().unwrap_or_default())?;
        let dir = if section.is_some() { super::op_dispatch::granule_dir(rel, part)? } else { &[] };
        let phys = match store {
            None => None,
            Some(st) => {
                let cm_map = super::op_dispatch::build_map(st, rel, part, None)?;
                store_part_phys_impl(st, cm_map.map(|m| m), None)?
            }
        };
        let pncols = i32::from(part.hdr().ncols);
        for &leaf in leaves {
            let col = phys.as_ref().map_or(leaf, |cols| c_int::from(cols[leaf as usize]));
            if col < 0 || col >= pncols {
                return Ok(false);
            }
            for e in exc {
                if i32::from(e.col) == col && (leaf == strict_leaf || !path_granule_exact_impl(rel, part, dir, e)?) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
fn part_float8_paths_bounded(
    rel: &sift_abi::HostRel,
    store: &CSiftF2Store,
    d: &CSiftPartDesc,
    part_id: u32,
    leaves: &[i32],
    limit: f64,
) -> Result<bool, SiftError> {
    unsafe {
        let pin = pg_pin_open(rel, store, d, part_id)?.as_ptr();
        let res = (|| -> Result<bool, SiftError> {
            let col_map = (*pin).col_map.cast::<super::types::CSiftF2ColMap>().as_ref();
            let phys = store_part_phys_impl(store, col_map.map(|m| m), None)?;
            let exc = pg_pin_exc(rel, &mut *pin)?;
            let ng = (*pin).granules().len() as u32;
            for &leaf in leaves {
                let col = phys.as_ref().map_or(leaf, |cols| c_int::from(cols[leaf as usize]));
                let scalar = ((*store.schema).cols()[leaf as usize]).parent < 0;
                let zones = if col >= 0 { pg_pin_zones(rel, &mut *pin, col)? } else { &[] };
                if zones.is_empty() || exc.iter().any(|e| i32::from(e.col) == col) {
                    return Ok(false);
                }
                let zslice = zones;
                let tuples: Vec<(u32, f64, f64, u32, u32)> = (0..ng)
                    .map(|g| {
                        let z = &zslice[g as usize];
                        let nrows = u32::from(pin_gdir(&*pin, g).nrows);
                        (z.flags, f64::from_bits(z.min_bits), f64::from_bits(z.max_bits), z.nnull, nrows)
                    })
                    .collect();
                if !float8_col_zones_bounded(&tuples, scalar, limit) {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        pg_pin_release(PgRef::from_raw(pin));
        res
    }
}
fn l0_paths_covered(
    rel: &sift_abi::HostRel,
    store: &CSiftF2Store,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    leaves: &[i32],
    limit: Option<f64>,
    strict_leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let (ncols, parent_ptr, spec_ptr) = (store.spec.ncols as usize, store.spec.parent, &store.spec);
        let mut want = vec![false; ncols.max(1)];
        for &leaf in leaves {
            let l = leaf as usize;
            if leaf < 0 || l >= ncols {
                return Ok(false);
            }
            want[l] = true;
            if !parent_ptr.is_null() {
                let par = *parent_ptr.add(l);
                if par >= 0 {
                    want[par as usize] = true;
                }
            }
        }
        let rows = super::op_dispatch::slab_rows_within_budget(rel, spec_ptr, &want, e.part_id, l0_head)?;
        let Some(rows) = rows else {
            return Ok(false);
        };
        Ok(leaves.iter().all(|&leaf| {
            let column = rows.column(leaf as usize);
            let tags = (!column.tags().is_empty()).then(|| column.tags());
            match (limit, column.values()) {
                (Some(limit), Values::Float(values)) => {
                    col_float8_all_bounded(values, Some(column.nulls()), tags, limit)
                }
                (Some(_), _) => false,
                (None, _) => tags.is_none_or(|tags| col_tags_all_exact(tags, leaf == strict_leaf)),
            }
        }))
    }
}
struct SealedHost<'a> {
    rel: &'a sift_abi::HostRel,
    is_table: bool,
    leaves: &'a [i32],
    limit: Option<f64>,
    strict_leaf: c_int,
    store: Option<&'a CSiftF2Store>,
    plan: &'a CPlanSnapshot,
    cx: Option<PgMemCtx<'a>>,
    att_bloom: u64,
    had_tails: bool,
    key: JpathKey,
}
impl PathCoverage for SealedHost<'_> {
    fn local(&mut self) -> Result<Option<bool>, SiftError> {
        Ok(JPATH_LOCAL.with(|c| c.borrow().lookup(jpath_key_bytes(&self.key))))
    }
    fn shared(&mut self) -> Result<Option<bool>, SiftError> {
        jpath_shm_lookup(self.rel, &self.key)
    }
    fn keep_local(&mut self, covered: bool) -> Result<(), SiftError> {
        let hyd_key = {
            if !self.had_tails && self.plan.has_tails() {
                jpath_make_key(
                    self.rel,
                    self.is_table,
                    self.store.map(|s| s),
                    self.plan,
                    self.leaves,
                    false,
                    self.limit,
                    self.strict_leaf,
                )?
            } else {
                None
            }
        };
        JPATH_LOCAL.with(|c| {
            let mut cache = c.borrow_mut();
            cache.store(jpath_key_bytes(&self.key), covered);
            if let Some(ref hk) = hyd_key {
                cache.store(jpath_key_bytes(hk), covered);
            }
        });
        Ok(())
    }
    fn keep_shared(&mut self, covered: bool) -> Result<(), SiftError> {
        jpath_shm_store(self.rel, &self.key, covered)
    }
    fn hydrate(&mut self) -> Result<usize, SiftError> {
        unsafe {
            let hy_hydrated = super::op_dispatch::hydrate_plan(self.rel, self.plan, None)?;
            self.plan = hy_hydrated;
            let schema = if let Some(st) = self.store { &*st.schema } else { super::op_dispatch::schema(self.rel)? };
            let mut atts = Vec::with_capacity(self.leaves.len() * 2);
            let cols = schema.cols();
            for &leaf in self.leaves {
                if atts.len() + 2 > JPATH_MAX_LEAF * 2 {
                    break;
                }
                atts.push((leaf + 1) as i16);
                if !self.is_table
                    && let Some(c) = cols.get(leaf as usize)
                {
                    let par = c.parent;
                    if par >= 0 {
                        atts.push(par + 1);
                    }
                }
            }
            self.att_bloom = cd_att_bloom(&atts);
            self.cx = Some(PgMemCtx::small(McxtRef::from_raw(ptr::null_mut()), c"sift sealed paths")?);
            Ok(self.plan.npartitions())
        }
    }
    fn l0(&mut self, partition: usize) -> Result<Option<bool>, SiftError> {
        pg_check_interrupts()?;
        let (e, l0_head) = {
            let ep = &self.plan.partitions()[partition];
            let tv = &self.plan.tails()[partition];
            (ep, tv.l0_head)
        };
        if l0_head == PG_INVALID_BLOCK {
            return Ok(None);
        }
        let cx = self.cx.as_mut().ok_or_else(|| SiftError::invariant("missing sealed paths cx"))?;
        let res = cx.mcxt().switch(|| unsafe {
            let st = match self.store {
                Some(st) => st,
                None => {
                    let opened = &*store_open_impl(self.rel)?.as_ptr();
                    self.store = Some(opened);
                    opened
                }
            };
            l0_paths_covered(self.rel, st, e, l0_head, self.leaves, self.limit, self.strict_leaf)
        });
        cx.reset()?;
        Ok(Some(res?))
    }
    fn nparts(&mut self, partition: usize) -> Result<usize, SiftError> {
        Ok(self.plan.partition_nparts(partition))
    }
    fn part(&mut self, partition: usize, part: usize) -> Result<bool, SiftError> {
        let (e, tv, d_val, mver) = {
            let ep = &self.plan.partitions()[partition];
            let tp = &self.plan.tails()[partition];
            let Some(d) = self.plan.part_at(self.rel, partition, part)? else {
                return Ok(true);
            };
            (ep, tp, d, self.plan.manifest_version)
        };
        let cx = self.cx.as_mut().ok_or_else(|| SiftError::invariant("missing sealed paths cx"))?;
        let res = cx.mcxt().switch(|| {
            if d_val.col_delta_blk != PG_INVALID_BLOCK || tv.has_col_delta {
                let bl_bits = super::op_dispatch::att_bloom(self.rel, e, tv, &d_val, mver, self.att_bloom)?;
                if (bl_bits & self.att_bloom) != 0 {
                    return Ok(false);
                }
            }
            let part_id = e.part_id as u32;
            if let Some(lim) = self.limit {
                let Some(st) = self.store else {
                    return Ok(false);
                };
                part_float8_paths_bounded(self.rel, st, &d_val, part_id, self.leaves, lim)
            } else {
                let st = if self.is_table { self.store } else { None };
                part_paths_exact(self.rel, st.map(|s| s), &d_val, part_id, self.leaves, self.strict_leaf)
            }
        });
        cx.reset()?;
        res
    }
    fn still_current(&mut self) -> Result<bool, SiftError> {
        let pl = self.plan;
        if pl.manifest_version != self.key.manifest_version
            || pl.total_rows != self.key.total_rows
            || pl.total_bytes != self.key.total_bytes
        {
            return Ok(false);
        }
        if self.had_tails {
            return Ok(true);
        }
        Ok(match plan_unhydrated_tail_hash(self.rel, pl)? {
            Some((h, l0)) => l0 == self.key.has_l0 && h == self.key.l0_hash,
            None => false,
        })
    }
}
fn sealed_paths(
    rel: &sift_abi::HostRel,
    is_table: bool,
    paths: Option<&sift_abi::PgBitmapset>,
    limit: Option<f64>,
    strict_leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let info_recovery = super::types::sift_store_recovery();
        let pend_pending = super::op_dispatch::stage_pending(rel)?;
        let mut flushed = false;
        if !info_recovery && pend_pending {
            super::op_dispatch::flush_stage(rel)?;
            flushed = true;
        }
        let pend2_pending = super::op_dispatch::stage_pending(rel)?;
        if pend2_pending {
            return Ok(false);
        }
        let store = if is_table || limit.is_some() { store_open_impl(rel)?.as_ptr() } else { ptr::null_mut() };
        let pl_op_plan = super::op_dispatch::cached_plan(rel, flushed)?;
        let pl_ref = pl_op_plan;
        let mut leaves = Vec::new();
        let mut overflow = false;
        let paths_ptr = paths.map_or(ptr::null(), ptr::from_ref);
        for leaf in sift_pg_base::pg::ast::bms_iter(paths_ptr.cast()) {
            if leaf >= JPATH_MAX_LEAF as i32 {
                overflow = true;
            } else {
                leaves.push(leaf);
            }
        }
        let key_opt =
            jpath_make_key(rel, is_table, store.as_ref().map(|s| s), pl_ref, &leaves, overflow, limit, strict_leaf)?;
        let path_key = match &key_opt {
            None => PathKey::None,
            Some(k) if k.has_l0 => PathKey::Local,
            Some(_) => PathKey::Shared,
        };
        let mut host = SealedHost {
            rel,
            is_table,
            leaves: &leaves,
            limit,
            strict_leaf,
            store: store.as_ref(),
            plan: pl_ref,
            cx: None,
            att_bloom: 0,
            had_tails: pl_ref.has_tails(),
            key: key_opt.unwrap_or_default(),
        };
        paths_covered(&mut host, path_key)
    }
}
pub extern "C" fn sift_f2_jsonb_member_leaf(relid: u32, att: c_int, path: Option<&sift_abi::PgList>) -> c_int {
    run_store(None, -1, || resolve_jsonb_leaf(store_from_oid_ref(relid)?, att, path, 1))
}
pub extern "C" fn sift_f2_jsonb_path_declared(
    relid: u32,
    is_table: bool,
    att: c_int,
    path: Option<&sift_abi::PgList>,
) -> bool {
    if is_table {
        return true;
    }
    run_store(None, false, || Ok(resolve_jsonb_leaf(store_from_oid_ref(relid)?, att, path, 2)? != 0))
}
pub fn sift_f2_path_granule_exact(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    dir: &[CGranuleDesc],
    exc: &SiftVariantExcSummary,
) -> bool {
    run_store(Some(rel), false, || path_granule_exact_impl(rel, part, dir, exc))
}
pub extern "C" fn sift_f2_jsonb_paths_plan_cheap(rel: Option<&sift_abi::HostRel>, _is_table: bool) -> bool {
    let Some(rel) = rel else { return false };
    run_store(Some(rel), false, || {
        let pend_pending = super::op_dispatch::stage_pending(rel)?;
        if pend_pending {
            return Ok(false);
        }
        let pl_op_plan = super::op_dispatch::cached_plan(rel, false)?;
        let pl = pl_op_plan;
        if pl.has_tails() {
            let tails = pl.tails();
            return Ok(tails.iter().all(|t| t.l0_head == PG_INVALID_BLOCK));
        }
        let parts = pl.partitions();
        Ok(parts.iter().all(|e| partentry_disk_tail_blk(e) == PG_INVALID_BLOCK))
    })
}
fn run_sealed_paths(
    rel: &sift_abi::HostRel,
    is_table: bool,
    paths: Option<&sift_abi::PgBitmapset>,
    limit: Option<f64>,
    strict_leaf: c_int,
) -> bool {
    run_store(Some(rel), false, || sealed_paths(rel, is_table, paths, limit, strict_leaf))
}
pub extern "C" fn sift_f2_jsonb_paths_exact(
    rel: &sift_abi::HostRel,
    is_table: bool,
    paths: Option<&sift_abi::PgBitmapset>,
) -> bool {
    run_sealed_paths(rel, is_table, paths, None, -1)
}
pub extern "C" fn sift_f2_jsonb_recordset_exact(
    rel: &sift_abi::HostRel,
    is_table: bool,
    group_leaf: c_int,
    paths: Option<&sift_abi::PgBitmapset>,
) -> bool {
    run_sealed_paths(rel, is_table, paths, None, group_leaf)
}
pub extern "C" fn sift_f2_jsonb_float8_paths_bounded(
    rel: &sift_abi::HostRel,
    is_table: bool,
    paths: Option<&sift_abi::PgBitmapset>,
    limit: f64,
) -> bool {
    run_sealed_paths(rel, is_table, paths, Some(limit), -1)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dict_has_dict32(relid: u32, is_table: bool, att: c_int) -> bool {
    if is_table {
        return false;
    }
    run_store(None, false, || {
        super::op_dispatch_meta::leaf_holds(u64::from(relid), is_table, att, super::types::SAGG_C_TEXT as c_int)
    })
}
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CSiftDictOps {
    pub has_dict32: extern "C" fn(u32, bool, c_int) -> bool,
}
#[unsafe(no_mangle)]
pub static sift_f2_dict_ops: CSiftDictOps = CSiftDictOps { has_dict32: sift_rs_dict_has_dict32 };
pub extern "C" fn sift_rs_jsonb_key_leaf(
    relid: u32,
    _is_table: bool,
    att: c_int,
    path: Option<&sift_abi::PgList>,
) -> c_int {
    run_store(None, -1, || {
        if path.is_some_and(|p| unsafe { sift_pg_base::pg::list_len(ptr::from_ref(p).cast_mut()) } > 1) {
            return resolve_jsonb_leaf(store_from_oid_ref(relid)?, att, path, 0);
        }
        super::op_dispatch_meta::key_leaf(store_from_oid_ref(relid)?, path, att)
    })
}
