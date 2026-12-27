//! Multi-table dimension plan walker and cache lifecycle (`src/agg/ffi.h`).

use crate::plan::node::ca::{self, Request};
use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostMemCtx, HostRel};
use sift_agg_vexpr::dim_cache::BitmapNodeSnap;
use sift_agg_vexpr::dim_cache::DimCacheRefuse;
use sift_agg_vexpr::dim_cache::DimPlanHost;
use sift_agg_vexpr::dim_cache::DimShapeId;
use sift_agg_vexpr::dim_cache::PlanNodeSnap;
use sift_agg_vexpr::dim_cache::collect_plan;
use sift_agg_vexpr::dim_cache::format_multi_identity_prefix;
use sift_agg_vexpr::dim_cache::format_plain_identity;
use sift_host::SiftError;

use crate::hooks::{
    caches_sift_cache_adopt_in as sift_cache_adopt_in,
    caches_sift_cache_commit as sift_cache_commit,
    caches_sift_cache_delete_context as sift_cache_delete_context,
    caches_sift_cache_room as sift_cache_room, caches_sift_cache_tick as sift_cache_tick,
    sift_cache_cx_bytes,
};
use crate::plan::dim::registry::{
    CDimHashPair, dimcache_find_live_inner, dimcache_publish_inner, dimcache_retire_key_inner,
    expr_epoch, type_epoch,
};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::ffi::CSiftConnStamp;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};

use crate::plan::dim::cache::{
    CACHE_CX, DimEnt, DimStamp, SiftDimTry, dimcache_ent_pin, dimcache_expr_changed, dimcache_init,
    dimcache_journal_stamp, dimcache_journal_try, dimcache_pin_release_cb, dimcache_readable,
    dimcache_same_storage, dimcache_type_sensitive, dimcache_unstable, drop_dim_ent, drop_dim_try,
    index_loc_and_hash, journal_index, node_to_string, plain_scan, rel_meta, scan_expr,
};
use crate::plan::node::{own_in_cx, pg_alloc_cx, pg_mcxt_create, rs_out};

struct RsDimPlanHost<'a> {
    t: &'a mut SiftDimTry,
}

impl RsDimPlanHost<'_> {
    fn add_stamp(&mut self, heap: *mut HostRel) -> Result<DimCacheRefuse, SiftError> {
        let mut loc = CRelFileLocator::default();
        let (relid, rel_hash, _, _, has_rls) = rel_meta(heap, &mut loc, ptr::null_mut())?;
        if self.t.stamps.iter().any(|s| s.relid == relid) {
            return Ok(DimCacheRefuse::Ok);
        }
        if has_rls {
            return Ok(DimCacheRefuse::Rls);
        }
        let ioid = journal_index(heap)?;
        if ioid == 0 {
            return Ok(DimCacheRefuse::NoJournal);
        }
        let (index_loc, index_hash) = index_loc_and_hash(ioid)?;
        self.t.stamps.push(DimStamp {
            heap,
            relid,
            index: ioid,
            rel_hash,
            index_hash,
            loc,
            index_loc,
            desc: ptr::null_mut(),
            stamp: CSiftConnStamp::default(),
            stamped: false,
        });
        Ok(DimCacheRefuse::Ok)
    }
}

impl DimPlanHost for RsDimPlanHost<'_> {
    type Err = SiftError;

    fn inspect_plan(&mut self, ps: usize) -> Result<PlanNodeSnap, SiftError> {
        let ps_ptr = ps as *mut c_void;
        let a = crate::plan::node::snapshot::plan_state(ps_ptr, true)?;
        let mut snap = PlanNodeSnap {
            node_tag: a.tag,
            has_subplan: a.has_subplans,
            ..PlanNodeSnap::default()
        };
        if snap.has_subplan {
            return Ok(snap);
        }
        let plan = a.plan;
        let p0 = crate::plan::node::snapshot::plan_tree(plan, ptr::null_mut())?;
        let qual = p0.quals;
        let tlist = p0.targets;
        snap.unstable_base = dimcache_unstable(qual)? || dimcache_unstable(tlist)?;
        if snap.unstable_base {
            return Ok(snap);
        }
        snap.type_sensitive = dimcache_type_sensitive(qual)? || dimcache_type_sensitive(tlist)?;
        snap.qual_str = node_to_string(qual, None)?;
        snap.tlist_str = node_to_string(tlist, None)?;

        let p1 = crate::plan::node::snapshot::plan_details(plan)?;

        if a.scan_ok {
            let filters = a.quals;
            let heap = a.relation;
            snap.kind = 1;
            snap.extra_unstable = dimcache_unstable(filters)?;
            snap.extra_type_sensitive = !snap.extra_unstable && dimcache_type_sensitive(filters)?;
            let (relid, _, _, _, _) = rel_meta(heap.cast(), ptr::null_mut(), ptr::null_mut())?;
            snap.relid = relid;
            snap.indexid = p1.index_id;
            snap.extra_str = if snap.extra_unstable {
                String::new()
            } else {
                node_to_string(filters, None)?
            };
            snap.heap_ptr = heap as usize;
            return Ok(snap);
        }

        let b = crate::plan::node::snapshot::scan_state(ps_ptr, core::ptr::null_mut())?;
        match b.kind {
            2 | 9 => {
                snap.kind = 2;
                snap.child0 = a.outer as usize;
            }
            3 => {
                snap.kind = 3;
                snap.child0 = b.child_or_index as usize;
            }
            4 => {
                let bqual = p1.expressions;
                let heap = b.relation;
                snap.kind = 4;
                snap.extra_unstable = dimcache_unstable(bqual)?;
                snap.extra_type_sensitive = !snap.extra_unstable && dimcache_type_sensitive(bqual)?;
                let (relid, _, _, _, _) = rel_meta(heap.cast(), ptr::null_mut(), ptr::null_mut())?;
                snap.relid = relid;
                snap.extra_str = if snap.extra_unstable {
                    String::new()
                } else {
                    node_to_string(bqual, None)?
                };
                snap.heap_ptr = heap as usize;
                snap.child0 = a.outer as usize;
            }
            5 | 6 => {
                snap.kind = b.kind as i32;
                let n = b.children.max(0) as usize;
                if n > 0 && !b.child_or_index.is_null() {
                    // SAFETY: `b.child_or_index` is `PlanState **` with `n` entries.
                    snap.children = unsafe {
                        core::slice::from_raw_parts(b.child_or_index.cast::<*mut c_void>(), n)
                    }
                    .iter()
                    .map(|&p| p as usize)
                    .collect();
                }
            }
            7 | 8 => {
                let jq = p1.expressions;
                snap.kind = 7;
                snap.join_type = p1.option;
                snap.extra_unstable = dimcache_unstable(jq)?;
                snap.extra_type_sensitive = !snap.extra_unstable && dimcache_type_sensitive(jq)?;
                snap.extra_str = if snap.extra_unstable {
                    String::new()
                } else {
                    node_to_string(jq, None)?
                };
                snap.child0 = a.outer as usize;
                snap.child1 = a.inner as usize;
            }
            _ => {}
        }
        Ok(snap)
    }

    fn inspect_bitmap(&mut self, ps: usize) -> Result<BitmapNodeSnap, SiftError> {
        let ps_ptr = ps as *mut c_void;
        let a = crate::plan::node::snapshot::plan_state(ps_ptr, false)?;
        let mut snap = BitmapNodeSnap {
            has_subplan: a.has_subplans,
            ..BitmapNodeSnap::default()
        };
        if snap.has_subplan {
            return Ok(snap);
        }
        let b = crate::plan::node::snapshot::scan_state(ps_ptr, core::ptr::null_mut())?;
        if !b.index_quals.is_null() {
            let quals = b.index_quals;
            let p1 = crate::plan::node::snapshot::plan_details(a.plan)?;
            snap.kind = 1;
            snap.indexid = p1.index_id;
            snap.unstable = dimcache_unstable(quals)?;
            snap.type_sensitive = !snap.unstable && dimcache_type_sensitive(quals)?;
            snap.quals_str = if snap.unstable {
                String::new()
            } else {
                node_to_string(quals, None)?
            };
        } else if b.bitmap_kind == 2 || b.bitmap_kind == 3 {
            snap.kind = b.bitmap_kind as i32;
            let n = b.children.max(0) as usize;
            if n > 0 && !b.child_or_index.is_null() {
                // SAFETY: `b.child_or_index` is `PlanState **` of length `n`.
                snap.children = unsafe {
                    core::slice::from_raw_parts(b.child_or_index.cast::<*mut c_void>(), n)
                }
                .iter()
                .map(|&p| p as usize)
                .collect();
            }
        }
        Ok(snap)
    }

    fn add_stamp(&mut self, heap: usize) -> Result<DimCacheRefuse, SiftError> {
        RsDimPlanHost::add_stamp(self, heap as *mut HostRel)
    }
}

fn shape_id(sh: &CSiftStarShape) -> DimShapeId {
    DimShapeId {
        mode: sh.mode as i32,
        nkeys: sh.nkeys,
        npay: sh.npay,
        on: sh.on,
        lo_inc: sh.lo_inc,
        hi_inc: sh.hi_inc,
        sparse: sh.sparse,
        null_safe: sh.null_safe,
        date_to_ts_mask: sh.date_to_ts_mask,
        dim_date_to_ts_mask: sh.dim_date_to_ts_mask,
    }
}

/// Checks whether a star-join dimension plan can be cached (`sift_dimcache_try`).
///
/// # Safety
/// `ps`, `xd`, `sh`, and `mcx` must be valid pointers.
pub unsafe extern "C" fn sift_dimcache_try(
    ps: *mut c_void,
    xd_ptr: *const CSiftAggXDim,
    sh_ptr: *const CSiftStarShape,
    mcx: *mut HostMemCtx,
) -> *mut SiftDimTry {
    rs_out(|| {
        // SAFETY: caller guarantees `xd_ptr` and `sh_ptr` are valid.
        let (xd, sh) = unsafe { (&*xd_ptr, &*sh_ptr) };
        let a = crate::plan::node::snapshot::plan_state(ps, false)?;
        if xd.prow_ref != 0 || !a.cache_enabled || (xd.nkeys == 0 && a.rows <= 16.0) {
            return Ok(ptr::null_mut());
        }
        let snap = a.snapshot;
        let mut t = Box::new(SiftDimTry {
            mcx,
            rcx: ptr::null_mut(),
            snap: snap.cast(),
            heap: ptr::null_mut(),
            index: 0,
            index_loc: CRelFileLocator::default(),
            stamp: CSiftConnStamp::default(),
            stamps: Vec::new(),
            key: String::new(),
            expr_epoch: 0,
            type_epoch: 0,
            type_sensitive: false,
            stamped: false,
            _owned: ptr::null_mut(),
        });
        let sid = shape_id(sh);
        let nk = sh.nkeys.max(0) as usize;
        let np = sh.npay.max(0) as usize;
        if let Some(s) = plain_scan(ps)? {
            let p0 = crate::plan::node::snapshot::plan_tree(a.plan, ptr::null_mut())?;
            let sp0 = crate::plan::node::snapshot::plan_state(s.scan, false)?;
            let sp_plan = crate::plan::node::snapshot::plan_tree(sp0.plan, ptr::null_mut())?;
            if dimcache_unstable(s.filters)?
                || dimcache_unstable(p0.targets)?
                || dimcache_unstable(sp_plan.targets)?
                || !dimcache_journal_try(&mut t, s.heap, snap.cast())?
            {
                return Ok(ptr::null_mut());
            }
            let sp1 = crate::plan::node::snapshot::plan_details(sp0.plan)?;
            let scanrelid = sp1.scan_rel;
            t.type_sensitive = dimcache_type_sensitive(s.filters)?;
            let mut kexprs = Vec::with_capacity(nk);
            for k in 0..nk {
                let e = scan_expr(ps, xd.kcol[k])?;
                t.type_sensitive |= dimcache_type_sensitive(e)?;
                kexprs.push(node_to_string(e, Some(scanrelid))?);
            }
            let mut pexprs = Vec::with_capacity(np);
            for c in 0..np {
                let e = scan_expr(ps, xd.pcol[c])?;
                t.type_sensitive |= dimcache_type_sensitive(e)?;
                pexprs.push(node_to_string(e, Some(scanrelid))?);
            }
            let fstr = node_to_string(s.filters, Some(scanrelid))?;
            let (relid, _, userid, _, _) = rel_meta(s.heap, ptr::null_mut(), ptr::null_mut())?;
            let keys_ref: Vec<(i32, &str)> = (0..nk)
                .map(|i| (sh.kcls[i] as i32, kexprs[i].as_str()))
                .collect();
            let pays_ref: Vec<(i32, u8, &str)> = (0..np)
                .map(|i| (sh.pcls[i] as i32, sh.pwidth[i], pexprs[i].as_str()))
                .collect();
            t.key =
                format_plain_identity(relid, userid, s.indexid, &sid, &keys_ref, &pays_ref, &fstr);
        } else {
            let uarg = ca::Catalogs {
                oid0: 8,
                ..Default::default()
            }
            .run()?;
            let userid = uarg.oid3;
            let keys: Vec<(i32, i16)> = (0..nk).map(|i| (sh.kcls[i] as i32, xd.kcol[i])).collect();
            let pays: Vec<(i32, u8, i16)> = (0..np)
                .map(|i| (sh.pcls[i] as i32, sh.pwidth[i], xd.pcol[i]))
                .collect();
            let mut id = format_multi_identity_prefix(userid, &sid, &keys, &pays);
            let mut ts = false;
            let res = {
                let mut host = RsDimPlanHost { t: &mut t };
                collect_plan(&mut host, ps as usize, &mut id, &mut ts)?
            };
            if res != DimCacheRefuse::Ok || t.stamps.is_empty() {
                return Ok(ptr::null_mut());
            }
            dimcache_init()?;
            t.type_sensitive = ts;
            t.key = id;
            t.expr_epoch = expr_epoch();
            t.type_epoch = type_epoch();
        }
        let raw = Box::into_raw(t);
        let owned = own_in_cx(mcx, raw.cast(), drop_dim_try)?;
        // SAFETY: `raw` is live.
        unsafe { (*raw)._owned = owned };
        Ok(raw)
    })
}

fn multi_readable(t: &SiftDimTry, stamps: &[DimStamp]) -> Result<bool, SiftError> {
    for (i, s) in stamps.iter().enumerate() {
        let mut a = ca::Locator::default();
        a.oid0 = 4;
        a.oid1 = s.index;
        a.arg0 = t.stamps[i].heap.cast();
        a.arg1 = (&raw const s.stamp).cast_mut().cast();
        a.arg2 = t.snap.cast();
        a.execute()?;
        if !a.flag0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn multi_stamp(t: &mut SiftDimTry) -> Result<bool, SiftError> {
    if t.stamped {
        return Ok(true);
    }
    for s in &mut t.stamps {
        let mut a = ca::Locator::default();
        a.oid0 = 5;
        a.oid1 = s.index;
        a.arg0 = s.heap.cast();
        a.arg1 = (&raw mut s.stamp).cast();
        a.arg2 = t.snap.cast();
        a.execute()?;
        if !a.flag0 {
            return Ok(false);
        }
        s.stamped = true;
    }
    t.stamped = true;
    Ok(true)
}

pub fn dimcache_ent_find(t: &SiftDimTry) -> *mut DimEnt {
    dimcache_find_live_inner(&t.key).cast::<DimEnt>()
}

/// Looks up a cached star-join dimension table (`sift_dimcache_find`).
///
/// # Safety
/// `t` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_dimcache_find(
    t_ptr: *mut SiftDimTry,
    budget: u64,
    out: *mut CSiftStarDim,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        rs_out(|| {
            let t = &mut *t_ptr;
            let found_ptr = dimcache_ent_find(t);
            if found_ptr.is_null() {
                let _ = if !t.stamps.is_empty() {
                    multi_stamp(t)?
                } else {
                    dimcache_journal_stamp(t)?
                };
                return Ok(false);
            }
            let found = &*found_ptr;
            let dim_bytes = (*found.dim).bytes;
            if dimcache_expr_changed(found, t)
                || dim_bytes > budget
                || !dimcache_same_storage(found, t)?
            {
                let _ = if !t.stamps.is_empty() {
                    multi_stamp(t)?
                } else {
                    dimcache_journal_stamp(t)?
                };
                return Ok(false);
            }
            let pin = dimcache_ent_pin(found_ptr, t.mcx)?;
            let ok = if !t.stamps.is_empty() {
                multi_readable(t, &found.stamps)?
            } else {
                dimcache_readable(t, &found.stamp)?
            };
            if !ok || (*found_ptr).dead || dimcache_expr_changed(found, t) {
                dimcache_pin_release_cb(pin.cast());
                let _ = if !t.stamps.is_empty() {
                    multi_stamp(t)?
                } else {
                    dimcache_journal_stamp(t)?
                };
                return Ok(false);
            }

            *out = *found.dim;
            if !(*out).matched.is_null() {
                let bytes = (usize::try_from((*out).nrows).unwrap_or(0).div_ceil(64)) * 8;
                (*out).matched = pg_alloc_cx(t.mcx, bytes, 8, true)?.cast::<u64>();
            }

            Ok(true)
        })
    }
}

pub fn dimcache_read_cx_res(t: &mut SiftDimTry) -> Result<*mut c_void, SiftError> {
    if t.rcx.is_null() {
        t.rcx = pg_mcxt_create(4, t.mcx, c"sift cache dimension")?;
    }
    Ok(t.rcx.cast())
}

/// Returns the child `MemoryContext` to build a cacheable dimension into (`sift_dimcache_read_cx`).
///
/// # Safety
/// `t` must be a valid `SiftDimTry` pointer.
pub unsafe extern "C" fn sift_dimcache_read_cx(t: *mut SiftDimTry) -> *mut c_void {
    // SAFETY: caller guarantees `t` is valid.
    rs_out(|| dimcache_read_cx_res(unsafe { &mut *t }))
}

pub fn dimcache_ent_new(t: &SiftDimTry) -> Result<*mut DimEnt, SiftError> {
    let old = unsafe { sift_r3_mcxt_switch(t.rcx) };
    let res: Result<*mut DimEnt, SiftError> = (|| {
        let mut e = Box::new(DimEnt {
            key: t.key.clone(),
            rel_hash: 0,
            index_hash: 0,
            loc: CRelFileLocator::default(),
            index: 0,
            index_loc: CRelFileLocator::default(),
            desc: ptr::null_mut(),
            stamp: CSiftConnStamp::default(),
            stamps: Vec::new(),
            dim: ptr::null_mut(),
            probes: ptr::null_mut(),
            expr_epoch: t.expr_epoch,
            type_epoch: t.type_epoch,
            cx: t.rcx,
            used: 0,
            pins: 0,
            dead: false,
            stale: false,
            _owned: ptr::null_mut(),
        });
        if !t.stamps.is_empty() {
            e.stamps.reserve(t.stamps.len());
            for s in &t.stamps {
                let mut ns = *s;
                ns.heap = ptr::null_mut();
                let _ = rel_meta(s.heap, ptr::null_mut(), &mut ns.desc)?;
                e.stamps.push(ns);
            }
        } else {
            let mut loc = CRelFileLocator::default();
            let (_, rhash, _, _, _) = rel_meta(t.heap, &mut loc, &mut e.desc)?;
            let (_, ihash) = index_loc_and_hash(t.index)?;
            e.rel_hash = rhash;
            e.index_hash = ihash;
            e.loc = loc;
            e.index = t.index;
            e.index_loc = t.index_loc;
            e.stamp = t.stamp;
        }
        let raw = Box::into_raw(e);
        let owned = own_in_cx(t.rcx, raw.cast(), drop_dim_ent)?;
        // SAFETY: `raw` is live.
        unsafe { (*raw)._owned = owned };
        Ok(raw)
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    res
}

pub fn dimcache_ent_publish(t: &SiftDimTry, e_ptr: *mut DimEnt) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let e = &mut *e_ptr;
        if dimcache_expr_changed(e, t) {
            return Ok(false);
        }
        let bytes = sift_cache_cx_bytes(e.cx);
        if !sift_cache_room(bytes) {
            return Ok(false);
        }
        let (dead, drops) = dimcache_retire_key_inner(&t.key);
        for d in dead {
            if !d.is_null() {
                (*d.cast::<DimEnt>()).dead = true;
            }
        }
        for cx in drops {
            if !cx.is_null() {
                sift_cache_delete_context(cx.cast::<HostMemCtx>());
            }
        }
        e.used = sift_cache_tick();
        let cache_cx = CACHE_CX.with(Cell::get);
        sift_cache_adopt_in(e.cx, cache_cx.cast::<HostMemCtx>());
        if !sift_cache_commit() {
            sift_cache_adopt_in(e.cx, t.mcx);
            return Ok(false);
        }
        let hashes: Vec<CDimHashPair> = if !e.stamps.is_empty() {
            e.stamps
                .iter()
                .map(|s| CDimHashPair {
                    rel_hash: s.rel_hash,
                    index_hash: s.index_hash,
                })
                .collect()
        } else {
            vec![CDimHashPair {
                rel_hash: e.rel_hash,
                index_hash: e.index_hash,
            }]
        };
        dimcache_publish_inner(e_ptr.cast(), e.cx.cast(), &e.key, e.used, &hashes);
        Ok(true)
    }
}

/// Publishes a freshly built dimension table into the cache (`sift_dimcache_keep`).
///
/// # Safety
/// `t` and `dim` must be valid pointers.
pub unsafe extern "C" fn sift_dimcache_keep(
    t_ptr: *mut SiftDimTry,
    dim: *const CSiftStarDim,
) -> bool {
    rs_out(|| {
        // SAFETY: caller guarantees `t_ptr` and `dim` are valid.
        let t = unsafe { &mut *t_ptr };
        if !t.stamped {
            return Ok(false);
        }
        let ok = if !t.stamps.is_empty() {
            multi_readable(t, &t.stamps)?
        } else {
            dimcache_readable(t, &t.stamp)?
        };
        if !ok {
            return Ok(false);
        }
        let e = dimcache_ent_new(t)?;
        let dst = pg_alloc_cx(
            t.rcx,
            size_of::<CSiftStarDim>(),
            align_of::<CSiftStarDim>(),
            false,
        )?
        .cast::<CSiftStarDim>();
        // SAFETY: `dst` and `dim` are valid `CSiftStarDim`.
        unsafe {
            *dst = *dim;
            (*e).dim = dst;
        }
        if !dimcache_ent_publish(t, e)? {
            return Ok(false);
        }
        let _ = dimcache_ent_pin(e, t.mcx)?;
        Ok(true)
    })
}
