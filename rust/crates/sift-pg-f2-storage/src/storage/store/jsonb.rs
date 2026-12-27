use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_f2_part::prune::SiftVariantExcSummary;
use sift_f2_part::store::cover::PathCoverage;
use sift_f2_part::store::cover::PathKey;
use sift_f2_part::store::cover::paths_covered;
use sift_f2_part::store::scan::JpathColMeta;
use sift_f2_part::store::scan::cd_att_bloom;
use sift_f2_part::store::scan::col_float8_all_bounded;
use sift_f2_part::store::scan::col_tags_all_exact;
use sift_f2_part::store::scan::find_jsonb_leaf_at;
use sift_f2_part::store::scan::find_jsonb_map_value_leaf;
use sift_f2_part::store::scan::float8_col_zones_bounded;
use sift_f2_part::store::scan::is_value_leaf;
use sift_f2_part::store::state::JpathLocalCache;
use sift_f2_scope_store::list_meas::path_tag_exact;
use sift_host::SiftError;

use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::CExcReader;
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry, CSiftRowBuf,
};

use super::scan::store_part_phys_impl;
use super::types::{
    CPlanSnapshot, JPATH_MAX_LEAF, JpathKey, PG_INVALID_BLOCK, SIFT_CELL_F8, SIFT_SEC_VARIANT_EXC,
    StoreMcxtGuard, partentry_disk_tail_blk, pg_alloc_huge, pg_check_interrupts, pg_free, pin_gdir,
    run_store,
};
use super::{store_from_oid_impl, store_open_impl};
use crate::storage::store::pg::pg_part_open_desc;
use crate::storage::store::pg::pg_pin_exc;
use crate::storage::store::pg::pg_pin_open;
use crate::storage::store::pg::pg_pin_release;
use crate::storage::store::pg::pg_pin_zones;

thread_local! {
    static JPATH_LOCAL: RefCell<JpathLocalCache> = RefCell::new(JpathLocalCache::new());
}

#[inline]
pub(crate) fn cstr_str<'a>(p: *const c_char) -> &'a str {
    // SAFETY: caller provides null or a NUL-terminated C string.
    unsafe { crate::f2::storage::common::opt_cstr_str(p) }
}

use super::jsonb_key::{
    extract_bms, jpath_key_bytes, jpath_make_key, jpath_shm_lookup, jpath_shm_store,
    plan_unhydrated_tail_hash,
};

fn resolve_jsonb_leaf(
    st: *const CSiftF2Store,
    att: c_int,
    path: *const c_void,
    mode: c_int,
) -> Result<c_int, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (sch, first) = {
            let s = &*st;
            let f = if att >= 1 && att <= s.natts {
                *s.att_first.add(att as usize)
            } else {
                -1
            };
            (&*s.schema, f)
        };
        let lc_length = super::types::sift_store_strings(path.cast_mut(), core::ptr::null_mut(), 0);
        let nkeys = lc_length.max(0) as usize;
        let mut kptrs: Vec<*const c_char> = vec![ptr::null(); nkeys.max(1)];
        if nkeys > 0 {
            super::types::sift_store_strings(
                path.cast_mut(),
                kptrs.as_mut_ptr().cast(),
                nkeys as c_int,
            );
        }
        let ncols = sch.ncols.max(0) as usize;
        let cdefs = crate::guard::opt_slice(sch.cols, ncols);
        let metas: Vec<JpathColMeta<'_>> = cdefs
            .iter()
            .map(|d| JpathColMeta {
                attno: c_int::from(d.attno),
                parent: c_int::from(d.parent),
                lane: d.lane,
                kind: d.kind,
                store: d.store,
                col_type: d.r#type,
                name: cstr_str(d.name),
                path: cstr_str(d.path),
            })
            .collect();
        let kstrs: Vec<&str> = kptrs[..nkeys].iter().map(|&p| cstr_str(p)).collect();
        let first_opt = (first >= 0).then_some(first as usize);
        let res = match mode {
            0 => find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "", true)
                .map_or(-1, |i| i as c_int),
            1 => {
                if let Some(l) = find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "", true) {
                    if is_value_leaf(metas[l].store, metas[l].col_type) {
                        l as c_int
                    } else {
                        -1
                    }
                } else {
                    find_jsonb_map_value_leaf(&metas, first_opt, att, &kstrs)
                        .map_or(-1, |i| i as c_int)
                }
            }
            _ => {
                let ok = find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "", false).is_some()
                    || find_jsonb_leaf_at(&metas, first_opt, att, &kstrs, "[]", false).is_some()
                    || (!kstrs.is_empty()
                        && find_jsonb_leaf_at(
                            &metas,
                            first_opt,
                            att,
                            &kstrs[..kstrs.len() - 1],
                            ".*",
                            false,
                        )
                        .is_some());
                c_int::from(ok)
            }
        };
        Ok(res)
    }
}

fn path_granule_exact_impl(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    exc: &SiftVariantExcSummary,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (ncols, gd) = ((*part).hdr.ncols as usize, dir.add(exc.granule as usize));
        let mut want = vec![false; ncols.max(1)];
        if (exc.col as usize) < want.len() {
            want[exc.col as usize] = true;
        }
        let data_len = (*gd).data_len as usize;
        let rec = pg_alloc_huge(ptr::null_mut(), data_len)?;
        let mut reader = MaybeUninit::<CExcReader>::zeroed();
        let st = super::op_dispatch::open_reader(
            rel,
            part.cast_mut(),
            want.as_ptr().cast_mut().cast(),
            gd.cast_mut().cast(),
            rec,
            reader.as_mut_ptr().cast(),
            u64::from(exc.granule),
            u64::from(exc.col),
        );
        if let Err(e) = st {
            pg_free(rec);
            return Err(e);
        }
        let mut reader = reader.assume_init();
        let entries = crate::guard::opt_slice(reader.entries, reader.n_entries as usize);
        let exact = entries.iter().all(|e| path_tag_exact(e.reserved));
        let _ = super::op_dispatch::close_reader((&raw mut reader).cast());
        pg_free(rec);
        Ok(exact)
    }
}

fn part_paths_exact(
    rel: *mut sift_abi::HostRel,
    store: *const CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
    leaves: &[i32],
    strict_leaf: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let part = pg_part_open_desc(rel, d, part_id)?;
        let (sec_data, sec_len) =
            super::op_dispatch::read_section(rel, part, SIFT_SEC_VARIANT_EXC)?;
        let exc_ptr = sec_data.cast::<SiftVariantExcSummary>();
        let nexc = if exc_ptr.is_null() {
            0
        } else {
            (sec_len as usize) / size_of::<SiftVariantExcSummary>()
        };
        let dir = if exc_ptr.is_null() {
            ptr::null()
        } else {
            let gd_dir = super::op_dispatch::granule_dir(rel, part)?;
            gd_dir.cast::<CGranuleDesc>()
        };
        let phys = if store.is_null() {
            ptr::null()
        } else {
            let cm_map =
                super::op_dispatch::build_map(store.cast_mut(), rel, part, core::ptr::null_mut())?;
            store_part_phys_impl(store, cm_map.cast(), ptr::null_mut())?
        };
        let (pncols, exc) = (
            (*part).hdr.ncols as c_int,
            crate::guard::opt_slice(exc_ptr, nexc),
        );
        for &leaf in leaves {
            let col = if phys.is_null() {
                leaf
            } else {
                c_int::from(*phys.add(leaf as usize))
            };
            if col < 0 || col >= pncols {
                return Ok(false);
            }
            for e in exc {
                if e.col as c_int == col
                    && (leaf == strict_leaf || !path_granule_exact_impl(rel, part, dir, e)?)
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

fn part_float8_paths_bounded(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
    leaves: &[i32],
    limit: f64,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let pin = pg_pin_open(rel, store, d, part_id)?;
        let res = (|| -> Result<bool, SiftError> {
            let col_map = (*pin).col_map.cast();
            let phys = store_part_phys_impl(store, col_map, ptr::null_mut())?;
            let (ep, ne) = pg_pin_exc(rel, pin)?;
            let exc = crate::guard::opt_slice(ep, ne.max(0) as usize);
            let ng = (*(*pin).part).hdr.ngranules;
            for &leaf in leaves {
                let col = if phys.is_null() {
                    leaf
                } else {
                    c_int::from(*phys.add(leaf as usize))
                };
                let scalar = (*(*(*store).schema).cols.add(leaf as usize)).parent < 0;
                let zones = if col >= 0 {
                    pg_pin_zones(rel, pin, col)?
                } else {
                    ptr::null()
                };
                if zones.is_null() || exc.iter().any(|e| e.col as c_int == col) {
                    return Ok(false);
                }
                let zslice = crate::guard::opt_slice(zones, ng as usize);
                let tuples: Vec<(u32, f64, f64, u32, u32)> = (0..ng)
                    .map(|g| {
                        let z = &zslice[g as usize];
                        let nrows = u32::from((*pin_gdir(pin, g)).nrows);
                        (
                            z.flags,
                            f64::from_bits(z.min_bits),
                            f64::from_bits(z.max_bits),
                            z.nnull,
                            nrows,
                        )
                    })
                    .collect();
                if !float8_col_zones_bounded(&tuples, scalar, limit) {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        pg_pin_release(pin);
        res
    }
}

fn l0_paths_covered(
    rel: *mut sift_abi::HostRel,
    store: *const CSiftF2Store,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    leaves: &[i32],
    limit: Option<f64>,
    strict_leaf: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (ncols, parent_ptr, spec_ptr) = {
            let st = &*store;
            (st.spec.ncols as usize, st.spec.parent, &raw const st.spec)
        };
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
        let (op_buffer, op_budget) = super::op_dispatch::read_slab(
            rel,
            spec_ptr.cast_mut(),
            want.as_ptr().cast_mut().cast(),
            e.part_id,
            u64::from(l0_head),
        )?;
        let rb = op_buffer.cast::<CSiftRowBuf>();
        let budget = op_budget as usize;
        let rb_ref = &*rb;
        let rb_bytes = rb_ref.mem_bytes as usize;
        let mut ok = rb_bytes <= budget;
        for &leaf in leaves {
            if !ok {
                break;
            }
            let l = leaf as usize;
            ok = {
                let par = if rb_ref.parent.is_null() {
                    -1
                } else {
                    *rb_ref.parent.add(l)
                };
                let n = if par >= 0 {
                    *(*rb_ref.estart.add(par as usize)).add(rb_ref.n as usize) as usize
                } else {
                    rb_ref.n as usize
                };
                let tags_p = if rb_ref.tag.is_null() {
                    ptr::null()
                } else {
                    *rb_ref.tag.add(l)
                };
                if let Some(lim) = limit {
                    if (*rb_ref.kinds.add(l)) as u32 != SIFT_CELL_F8 {
                        false
                    } else if n == 0 {
                        true
                    } else {
                        let vals_p = *rb_ref.f.add(l);
                        if vals_p.is_null() {
                            false
                        } else {
                            let vs = crate::guard::opt_slice(vals_p, n);
                            let ns_p = if rb_ref.isnull.is_null() {
                                ptr::null()
                            } else {
                                *rb_ref.isnull.add(l)
                            };
                            let ns = (!ns_p.is_null()).then(|| crate::guard::opt_slice(ns_p, n));
                            let ts =
                                (!tags_p.is_null()).then(|| crate::guard::opt_slice(tags_p, n));
                            col_float8_all_bounded(vs, ns, ts, lim)
                        }
                    }
                } else if tags_p.is_null() {
                    true
                } else {
                    col_tags_all_exact(crate::guard::opt_slice(tags_p, n), leaf == strict_leaf)
                }
            };
        }
        let _ = super::op_dispatch::free_rows(rb.cast(), rb_bytes as u64);
        Ok(ok)
    }
}

struct SealedHost<'a> {
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    leaves: &'a [i32],
    limit: Option<f64>,
    strict_leaf: c_int,
    store: *mut CSiftF2Store,
    plan: *const CPlanSnapshot,
    cx: Option<StoreMcxtGuard>,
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
        JPATH_LOCAL.with(|c| c.borrow_mut().store(jpath_key_bytes(&self.key), covered));
        Ok(())
    }

    fn keep_shared(&mut self, covered: bool) -> Result<(), SiftError> {
        jpath_shm_store(self.rel, &self.key, covered)
    }

    fn hydrate(&mut self) -> Result<usize, SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let hy_hydrated = super::op_dispatch::hydrate_plan(
                self.rel,
                self.plan.cast_mut().cast(),
                core::ptr::null_mut(),
            )?;
            self.plan = hy_hydrated.cast();
            let schema = if !self.store.is_null() {
                (*self.store).schema
            } else {
                let sc_schema = super::op_dispatch::schema(self.rel)?;
                sc_schema.cast::<CSiftColSchema>()
            };
            let mut atts = Vec::with_capacity(self.leaves.len() * 2);
            let (ncols, cols) = ((*schema).ncols, (*schema).cols);
            for &leaf in self.leaves {
                if atts.len() + 2 > JPATH_MAX_LEAF * 2 {
                    break;
                }
                atts.push((leaf + 1) as i16);
                if !self.is_table && leaf < ncols {
                    let par = (*cols.add(leaf as usize)).parent;
                    if par >= 0 {
                        atts.push(par + 1);
                    }
                }
            }
            self.att_bloom = cd_att_bloom(&atts);
            self.cx = Some(StoreMcxtGuard::new_small(
                ptr::null_mut(),
                c"sift sealed paths",
            )?);
            Ok((*self.plan).npartitions.max(0) as usize)
        }
    }

    fn l0(&mut self, partition: usize) -> Result<Option<bool>, SiftError> {
        pg_check_interrupts()?;
        // SAFETY: `self.plan` is hydrated and `partition < npartitions`.
        let (e, l0_head) = unsafe {
            let pl = &*self.plan;
            let ep = pl.partitions.add(partition);
            let tv = pl.tails.add(partition);
            (&*ep, (*tv).l0_head)
        };
        if l0_head == PG_INVALID_BLOCK {
            return Ok(None);
        }
        let cx = self
            .cx
            .as_mut()
            .ok_or_else(|| SiftError::invariant("missing sealed paths cx"))?;
        cx.switch_to();
        let res = (|| -> Result<bool, SiftError> {
            if self.store.is_null() {
                self.store = store_open_impl(self.rel)?;
            }
            l0_paths_covered(
                self.rel,
                self.store,
                e,
                l0_head,
                self.leaves,
                self.limit,
                self.strict_leaf,
            )
        })();
        cx.restore();
        let _ = super::op_dispatch::reset_context(cx.cx);
        Ok(Some(res?))
    }

    fn nparts(&mut self, partition: usize) -> Result<usize, SiftError> {
        // SAFETY: `self.plan` is hydrated and `partition < npartitions`.
        Ok(unsafe { (*(*self.plan).partlists.add(partition)).nparts.max(0) as usize })
    }

    fn part(&mut self, partition: usize, part: usize) -> Result<bool, SiftError> {
        // SAFETY: `self.plan` is hydrated and indices are in range.
        let (e, tv, d, mver) = unsafe {
            let pl = &*self.plan;
            let ep = pl.partitions.add(partition);
            let tp = pl.tails.add(partition);
            let dp = (*pl.partlists.add(partition)).parts.add(part);
            (ep, tp, dp, pl.manifest_version)
        };
        let cx = self
            .cx
            .as_mut()
            .ok_or_else(|| SiftError::invariant("missing sealed paths cx"))?;
        cx.switch_to();
        let res = (|| -> Result<bool, SiftError> {
            // SAFETY: `d` and `tv` are valid pointers.
            let has_cd = unsafe { (*d).col_delta_blk != PG_INVALID_BLOCK || (*tv).has_col_delta };
            if has_cd {
                let bl_bits = super::op_dispatch::att_bloom(
                    self.rel,
                    e.cast_mut().cast(),
                    tv.cast_mut().cast(),
                    d.cast_mut().cast(),
                    mver,
                    self.att_bloom,
                )?;
                if (bl_bits & self.att_bloom) != 0 {
                    return Ok(false);
                }
            }
            let part_id = unsafe { (*e).part_id as u32 };
            if let Some(lim) = self.limit {
                part_float8_paths_bounded(self.rel, self.store, d, part_id, self.leaves, lim)
            } else {
                let st = if self.is_table {
                    self.store.cast_const()
                } else {
                    ptr::null()
                };
                part_paths_exact(self.rel, st, d, part_id, self.leaves, self.strict_leaf)
            }
        })();
        cx.restore();
        let _ = super::op_dispatch::reset_context(cx.cx);
        res
    }

    fn still_current(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `self.plan` is valid.
        let pl = unsafe { &*self.plan };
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
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    paths: *const c_void,
    limit: Option<f64>,
    strict_leaf: c_int,
) -> Result<bool, SiftError> {
    let info_recovery = unsafe { super::types::sift_store_recovery() };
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
    let store = if is_table || limit.is_some() {
        store_open_impl(rel)?
    } else {
        ptr::null_mut()
    };
    let pl_op_plan = super::op_dispatch::cached_plan(rel, flushed)?;
    let plan = pl_op_plan.cast::<CPlanSnapshot>();
    // SAFETY: `plan` is valid.
    let pl_ref = unsafe { &*plan };
    let (leaves, overflow) = extract_bms(paths)?;
    let key_opt = jpath_make_key(
        rel,
        is_table,
        store,
        pl_ref,
        &leaves,
        overflow,
        limit,
        strict_leaf,
    )?;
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
        store,
        plan,
        cx: None,
        att_bloom: 0,
        had_tails: !pl_ref.tails.is_null(),
        key: key_opt.unwrap_or_default(),
    };
    paths_covered(&mut host, path_key)
}

// ---- Public JSONB C-ABI exports ----

/// # Safety
/// `path` must be a valid PG `List` of `String`.
pub(crate) unsafe fn sift_f2_jsonb_path_leaf(relid: u32, att: c_int, path: *const c_void) -> c_int {
    run_store(ptr::null_mut(), -1, || {
        let st = store_from_oid_impl(relid)?;
        resolve_jsonb_leaf(st, att, path, 0)
    })
}

/// # Safety
/// `path` must be a valid PG `List` of `String`.
pub unsafe extern "C" fn sift_f2_jsonb_member_leaf(
    relid: u32,
    att: c_int,
    path: *const c_void,
) -> c_int {
    run_store(ptr::null_mut(), -1, || {
        let st = store_from_oid_impl(relid)?;
        resolve_jsonb_leaf(st, att, path, 1)
    })
}

/// # Safety
/// `path` must be a valid PG `List` of `String`.
pub unsafe extern "C" fn sift_f2_jsonb_path_declared(
    relid: u32,
    is_table: bool,
    att: c_int,
    path: *const c_void,
) -> bool {
    if is_table {
        return true;
    }
    run_store(ptr::null_mut(), false, || {
        let st = store_from_oid_impl(relid)?;
        Ok(resolve_jsonb_leaf(st, att, path, 2)? != 0)
    })
}

/// # Safety
/// `rel`, `part`, `dir`, `exc` must be valid.
pub unsafe fn sift_f2_path_granule_exact(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    exc: *const SiftVariantExcSummary,
) -> bool {
    run_store(rel, false, || {
        // SAFETY: `exc` is valid.
        path_granule_exact_impl(rel, part, dir, unsafe { &*exc })
    })
}

/// # Safety
/// `rel` must be a valid PG `Relation`.
pub unsafe extern "C" fn sift_f2_jsonb_paths_plan_cheap(
    rel: *mut sift_abi::HostRel,
    _is_table: bool,
) -> bool {
    run_store(rel, false, || {
        let pend_pending = super::op_dispatch::stage_pending(rel)?;
        if pend_pending {
            return Ok(false);
        }
        let pl_op_plan = super::op_dispatch::cached_plan(rel, false)?;
        // SAFETY: `pl_op_plan` is a valid `CPlanSnapshot`.
        let pl = unsafe { &*pl_op_plan.cast::<CPlanSnapshot>() };
        let np = pl.npartitions.max(0) as usize;
        if !pl.tails.is_null() {
            let tails = unsafe { crate::guard::opt_slice(pl.tails, np) };
            return Ok(tails.iter().all(|t| t.l0_head == PG_INVALID_BLOCK));
        }
        let parts = unsafe { crate::guard::opt_slice(pl.partitions, np) };
        Ok(parts
            .iter()
            .all(|e| partentry_disk_tail_blk(e) == PG_INVALID_BLOCK))
    })
}

/// # Safety
/// `rel` and `paths` must be valid PG pointers.
pub unsafe extern "C" fn sift_f2_jsonb_paths_exact(
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    paths: *const c_void,
) -> bool {
    run_store(rel, false, || sealed_paths(rel, is_table, paths, None, -1))
}

/// # Safety
/// `rel` and `paths` must be valid PG pointers.
pub unsafe extern "C" fn sift_f2_jsonb_recordset_exact(
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    group_leaf: c_int,
    paths: *const c_void,
) -> bool {
    run_store(rel, false, || {
        sealed_paths(rel, is_table, paths, None, group_leaf)
    })
}

/// # Safety
/// `rel` and `paths` must be valid PG pointers.
pub unsafe extern "C" fn sift_f2_jsonb_float8_paths_bounded(
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    paths: *const c_void,
    limit: f64,
) -> bool {
    run_store(rel, false, || {
        sealed_paths(rel, is_table, paths, Some(limit), -1)
    })
}

/// # Safety
/// `SiftDictOps.has_dict32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dict_has_dict32(relid: u32, is_table: bool, att: c_int) -> bool {
    if is_table {
        return false;
    }
    run_store(ptr::null_mut(), false, || {
        let op_holds = super::op_dispatch_meta::leaf_holds(
            u64::from(relid),
            is_table,
            att,
            super::types::SAGG_C_TEXT as c_int,
        )?;
        Ok(op_holds)
    })
}

/// # Safety
/// `SiftJsonbOps.key_leaf`.
pub unsafe extern "C" fn sift_rs_jsonb_key_leaf(
    relid: u32,
    _is_table: bool,
    att: c_int,
    path: *const c_void,
) -> c_int {
    run_store(ptr::null_mut(), -1, || {
        let lc_length =
            unsafe { super::types::sift_store_strings(path.cast_mut(), core::ptr::null_mut(), 0) };
        if lc_length > 1 {
            // SAFETY: `path` is a valid PG `List` of `String`.
            return Ok(unsafe { sift_f2_jsonb_path_leaf(relid, att, path) });
        }
        let st = store_from_oid_impl(relid)?;
        let op_leaf = super::op_dispatch_meta::key_leaf(st, path.cast_mut(), att)?;
        Ok(op_leaf)
    })
}
