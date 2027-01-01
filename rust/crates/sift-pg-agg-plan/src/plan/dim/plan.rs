use crate::hooks::{
    caches_sift_cache_adopt_in as sift_cache_adopt_in, caches_sift_cache_commit as sift_cache_commit,
    caches_sift_cache_delete_context as sift_cache_delete_context, caches_sift_cache_room as sift_cache_room,
    caches_sift_cache_tick as sift_cache_tick, sift_cache_cx_bytes,
};
use crate::plan::dim::cache::{
    CACHE_CX, DimEnt, DimStamp, SiftDimTry, cache_ptr, dimcache_ent_pin, dimcache_expr_changed, dimcache_init,
    dimcache_journal_stamp, dimcache_journal_try, dimcache_pin_release_cb, dimcache_readable, dimcache_same_storage,
    dimcache_type_sensitive, dimcache_unstable, index_loc_and_hash, journal_index, node_to_string, plain_scan,
    rel_meta, scan_expr,
};
use crate::plan::dim::registry::{
    CDimHashPair, dimcache_find_live_inner, dimcache_publish_inner, dimcache_retire_key_inner, expr_epoch, type_epoch,
};
use crate::plan::node::ca::{self, LocatorOp};
use crate::plan::node::{pg_alloc_cx, pg_mcxt_create};
use core::cell::Cell;
use core::ptr::{self, NonNull};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgNode};
use sift_agg_vexpr::dim_cache::{
    BitmapNodeSnap, DimCacheRefuse, DimPlanHost, DimShapeId, PlanNodeSnap, collect_plan, format_multi_identity_prefix,
    format_plain_identity,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::Node;
struct RsDimPlanHost<'a> {
    t: &'a mut SiftDimTry,
}
impl RsDimPlanHost<'_> {
    fn add_stamp(&mut self, heap: &HostRel) -> Result<DimCacheRefuse, SiftError> {
        let mut loc = CRelFileLocator::default();
        let (relid, rel_hash, _, _, has_rls) = rel_meta(heap, Some(&mut loc), None)?;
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
        self.t.stamps.push(DimStamp::new(heap, relid, ioid, rel_hash, index_hash, loc, index_loc));
        Ok(DimCacheRefuse::Ok)
    }
}
impl DimPlanHost for RsDimPlanHost<'_> {
    type Err = SiftError;
    fn inspect_plan(&mut self, ps: usize) -> Result<PlanNodeSnap, SiftError> {
        unsafe {
            let ps_ptr = ps as *mut u8;
            let a = crate::plan::node::snapshot::plan_state(ps_ptr.cast(), true)?;
            let mut snap = PlanNodeSnap { node_tag: a.tag, has_subplan: a.has_subplans, ..PlanNodeSnap::default() };
            if snap.has_subplan {
                return Ok(snap);
            }
            let plan = a.plan;
            let p0 = crate::plan::node::snapshot::plan_tree(plan, ptr::null_mut())?;
            let (qual, tlist) = (p0.quals, p0.targets);
            let (qual_r, tlist_r) = (PgRef::<Node>::from_raw(qual.cast()), PgRef::<Node>::from_raw(tlist.cast()));
            snap.unstable_base = dimcache_unstable(qual_r)? || dimcache_unstable(tlist_r)?;
            if snap.unstable_base {
                return Ok(snap);
            }
            snap.type_sensitive = dimcache_type_sensitive(PgRef::from_raw(qual.cast()))?
                || dimcache_type_sensitive(PgRef::from_raw(tlist.cast()))?;
            snap.qual_str = node_to_string(qual_r, None)?;
            snap.tlist_str = node_to_string(tlist_r, None)?;
            let p1 = crate::plan::node::snapshot::plan_details(plan)?;
            let fill_rel =
                |snap: &mut PlanNodeSnap, kind: i32, q: *mut PgNode, heap: *mut PgNode| -> Result<(), SiftError> {
                    let q_r = PgRef::<Node>::from_raw(q.cast());
                    let heap_r =
                        heap.cast::<HostRel>().as_ref().ok_or_else(|| SiftError::invariant("missing relation"))?;
                    snap.kind = kind;
                    snap.extra_unstable = dimcache_unstable(q_r)?;
                    snap.extra_type_sensitive =
                        !snap.extra_unstable && dimcache_type_sensitive(PgRef::from_raw(q.cast()))?;
                    snap.relid = rel_meta(heap_r, None, None)?.0;
                    snap.extra_str = if snap.extra_unstable { String::new() } else { node_to_string(q_r, None)? };
                    snap.heap_ptr = heap as usize;
                    Ok(())
                };
            if a.scan_ok {
                fill_rel(&mut snap, 1, a.quals, a.relation)?;
                snap.indexid = p1.index_id;
                return Ok(snap);
            }
            let b = crate::plan::node::snapshot::scan_state(ps_ptr.cast(), core::ptr::null_mut())?;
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
                    fill_rel(&mut snap, 4, p1.expressions, b.relation)?;
                    snap.child0 = a.outer as usize;
                }
                5 | 6 => {
                    snap.kind = b.kind as i32;
                    let n = b.children.max(0) as usize;
                    if n > 0 && !b.child_or_index.is_null() {
                        snap.children = crate::guard::opt_slice(b.child_or_index.cast::<*mut PgNode>(), n)
                            .iter()
                            .map(|&p| p as usize)
                            .collect();
                    }
                }
                7 | 8 => {
                    let jq = p1.expressions;
                    let jq_r = PgRef::<Node>::from_raw(jq.cast());
                    snap.kind = 7;
                    snap.join_type = p1.option;
                    let unstable = dimcache_unstable(jq_r)?;
                    snap.extra_unstable = unstable;
                    snap.extra_type_sensitive = !unstable && dimcache_type_sensitive(PgRef::from_raw(jq.cast()))?;
                    snap.extra_str = if unstable { String::new() } else { node_to_string(jq_r, None)? };
                    snap.child0 = a.outer as usize;
                    snap.child1 = a.inner as usize;
                }
                _ => {}
            }
            Ok(snap)
        }
    }
    fn inspect_bitmap(&mut self, ps: usize) -> Result<BitmapNodeSnap, SiftError> {
        unsafe {
            let ps_ptr = ps as *mut u8;
            let a = crate::plan::node::snapshot::plan_state(ps_ptr.cast(), false)?;
            let mut snap = BitmapNodeSnap { has_subplan: a.has_subplans, ..BitmapNodeSnap::default() };
            if snap.has_subplan {
                return Ok(snap);
            }
            let b = crate::plan::node::snapshot::scan_state(ps_ptr.cast(), core::ptr::null_mut())?;
            if !b.index_quals.is_null() {
                let quals = b.index_quals;
                let quals_r = PgRef::<Node>::from_raw(quals.cast());
                let p1 = crate::plan::node::snapshot::plan_details(a.plan)?;
                snap.kind = 1;
                snap.indexid = p1.index_id;
                snap.unstable = dimcache_unstable(quals_r)?;
                snap.type_sensitive = !snap.unstable && dimcache_type_sensitive(PgRef::from_raw(quals.cast()))?;
                snap.quals_str = if snap.unstable { String::new() } else { node_to_string(quals_r, None)? };
            } else if b.bitmap_kind == 2 || b.bitmap_kind == 3 {
                snap.kind = b.bitmap_kind as i32;
                let n = b.children.max(0) as usize;
                if n > 0 && !b.child_or_index.is_null() {
                    snap.children = crate::guard::opt_slice(b.child_or_index.cast::<*mut PgNode>(), n)
                        .iter()
                        .map(|&p| p as usize)
                        .collect();
                }
            }
            Ok(snap)
        }
    }
    fn add_stamp(&mut self, heap: usize) -> Result<DimCacheRefuse, SiftError> {
        let heap = unsafe { (heap as *mut HostRel).as_ref() }
            .ok_or_else(|| SiftError::invariant("missing dimension stamp relation"))?;
        RsDimPlanHost::add_stamp(self, heap)
    }
}
pub unsafe fn sift_dimcache_try(
    ps: Option<PgRef<'_, sift_pg_sys::pg::PlanState>>,
    xd_ptr: *const CSiftAggXDim,
    sh_ptr: *const CSiftStarShape,
    mcx: *mut HostMemCtx,
) -> Result<*mut SiftDimTry, SiftError> {
    unsafe {
        let (xd, sh) = (&*xd_ptr, &*sh_ptr);
        let a = crate::plan::node::snapshot::plan_state(ps.as_ptr().cast(), false)?;
        if xd.prow_ref != 0 || !a.cache_enabled || (xd.nkeys == 0 && a.rows <= 16.0) {
            return Ok(ptr::null_mut());
        }
        let snap = a.snapshot.cast::<HostSnap>().as_ref();
        let mcx_ref = (!mcx.is_null()).then(|| McxtRef::from_raw(mcx));
        let mut t = Box::new(SiftDimTry::new(mcx_ref, snap));
        let sid = shape_id(sh);
        let nk = sh.nkeys.max(0) as usize;
        let np = sh.npay.max(0) as usize;
        if let Some(s) = plain_scan(ps.as_ptr().cast())? {
            let p0 = crate::plan::node::snapshot::plan_tree(a.plan, ptr::null_mut())?;
            let sp0 = crate::plan::node::snapshot::plan_state(cache_ptr(s.scan).cast(), false)?;
            let sp_plan = crate::plan::node::snapshot::plan_tree(sp0.plan, ptr::null_mut())?;
            let (Some(heap_r), Some(snap_r)) = (s.heap.map(|h| h.as_ref()), snap) else {
                return Ok(ptr::null_mut());
            };
            let fl_r = PgRef::<Node>::from_raw(cache_ptr(s.filters).cast());
            if dimcache_unstable(fl_r)?
                || dimcache_unstable(PgRef::from_raw(p0.targets.cast()))?
                || dimcache_unstable(PgRef::from_raw(sp_plan.targets.cast()))?
                || !dimcache_journal_try(&mut t, heap_r, snap_r)?
            {
                return Ok(ptr::null_mut());
            }
            let sp1 = crate::plan::node::snapshot::plan_details(sp0.plan)?;
            let scanrelid = sp1.scan_rel;
            t.type_sensitive = dimcache_type_sensitive(PgRef::from_raw(cache_ptr(s.filters).cast()))?;
            let mut kexprs = Vec::with_capacity(nk);
            for k in 0..nk {
                let e = scan_expr(ps.as_ptr().cast(), xd.kcol[k])?;
                t.type_sensitive |= dimcache_type_sensitive(PgRef::from_raw(e.cast()))?;
                kexprs.push(node_to_string(PgRef::from_raw(e.cast()), Some(scanrelid))?);
            }
            let mut pexprs = Vec::with_capacity(np);
            for c in 0..np {
                let e = scan_expr(ps.as_ptr().cast(), xd.pcol[c])?;
                t.type_sensitive |= dimcache_type_sensitive(PgRef::from_raw(e.cast()))?;
                pexprs.push(node_to_string(PgRef::from_raw(e.cast()), Some(scanrelid))?);
            }
            let fstr = node_to_string(fl_r, Some(scanrelid))?;
            let (relid, _, userid, _, _) = rel_meta(heap_r, None, None)?;
            let keys_ref: Vec<(i32, &str)> = (0..nk).map(|i| (sh.kcls[i] as i32, kexprs[i].as_str())).collect();
            let pays_ref: Vec<(i32, u8, &str)> =
                (0..np).map(|i| (sh.pcls[i] as i32, sh.pwidth[i], pexprs[i].as_str())).collect();
            t.key = format_plain_identity(relid, userid, s.indexid, &sid, &keys_ref, &pays_ref, &fstr);
        } else {
            let userid = ca::catalogs(8)?.1;
            let keys: Vec<(i32, i16)> = (0..nk).map(|i| (sh.kcls[i] as i32, xd.kcol[i])).collect();
            let pays: Vec<(i32, u8, i16)> = (0..np).map(|i| (sh.pcls[i] as i32, sh.pwidth[i], xd.pcol[i])).collect();
            let mut id = format_multi_identity_prefix(userid, &sid, &keys, &pays);
            let mut ts = false;
            let res = {
                let mut host = RsDimPlanHost { t: &mut t };
                collect_plan(&mut host, ps.as_ptr() as usize, &mut id, &mut ts)?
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
        let (raw, _) = sift_pg_base::pg::mcxt::pg_own_box(mcx, *t)?;
        Ok(raw)
    }
}
fn multi_readable(t: &SiftDimTry, stamps: &[DimStamp]) -> Result<bool, SiftError> {
    let (_, Some(snap)) = t.rel_snap()? else {
        return Err(SiftError::invariant("missing dimension snapshot"));
    };
    for (i, s) in stamps.iter().enumerate() {
        if !ca::locator(s.index, LocatorOp::Unchanged(t.stamps[i].heap_ref()?, &s.stamp, snap))?.0 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn multi_stamp(t: &mut SiftDimTry) -> Result<bool, SiftError> {
    if t.stamped {
        return Ok(true);
    }
    let (_, Some(snap)) = t.rel_snap()? else {
        return Err(SiftError::invariant("missing dimension snapshot"));
    };
    let snap = snap.as_ptr();
    let snap_ref = unsafe { &*snap };
    for s in &mut t.stamps {
        let heap = s.heap_ref()?;
        let mut stamp = s.stamp;
        if !ca::locator(s.index, LocatorOp::Take(heap, &mut stamp, snap_ref))?.0 {
            return Ok(false);
        }
        s.stamp = stamp;
        s.stamped = true;
    }
    t.stamped = true;
    Ok(true)
}
pub unsafe fn sift_dimcache_find(
    t_ptr: *mut SiftDimTry,
    budget: u64,
    out: *mut CSiftStarDim,
) -> Result<bool, SiftError> {
    unsafe {
        let t = &mut *t_ptr;
        let found_ptr = dimcache_ent_find(t);
        if found_ptr.is_null() {
            let _ = if !t.stamps.is_empty() { multi_stamp(t)? } else { dimcache_journal_stamp(t)? };
            return Ok(false);
        }
        let dim = (*found_ptr).dim.ok_or_else(|| SiftError::invariant("missing cached dimension"))?;
        {
            let found = &*found_ptr;
            let dim_bytes = dim.as_ref().bytes;
            if dimcache_expr_changed(found, t) || dim_bytes > budget || !dimcache_same_storage(found, t)? {
                let _ = if !t.stamps.is_empty() { multi_stamp(t)? } else { dimcache_journal_stamp(t)? };
                return Ok(false);
            }
        }
        let mcx = PgRef::from_raw(cache_ptr(t.mcx)).ok_or_else(|| SiftError::invalid("sift: null dimcache context"))?;
        let pin = dimcache_ent_pin(&mut *found_ptr, mcx)?;
        let found = &*found_ptr;
        let ok =
            if !t.stamps.is_empty() { multi_readable(t, &found.stamps)? } else { dimcache_readable(t, &found.stamp)? };
        if !ok || found.dead || dimcache_expr_changed(found, t) {
            dimcache_pin_release_cb(pin.as_ptr().cast());
            let _ = if !t.stamps.is_empty() { multi_stamp(t)? } else { dimcache_journal_stamp(t)? };
            return Ok(false);
        }
        *out = *dim.as_ptr();
        if !(*out).matched.is_null() {
            let bytes = (usize::try_from((*out).nrows).unwrap_or(0).div_ceil(64)) * 8;
            (*out).matched = pg_alloc_cx(cache_ptr(t.mcx), bytes, 8, true)?.cast::<u64>();
        }
        Ok(true)
    }
}
pub fn dimcache_read_cx_res(t: &mut SiftDimTry) -> Result<*mut PgNode, SiftError> {
    if t.rcx.is_none() {
        t.rcx = NonNull::new(pg_mcxt_create(4, cache_ptr(t.mcx), c"sift cache dimension")?);
    }
    Ok(cache_ptr(t.rcx).cast())
}
pub fn dimcache_ent_new(t: &SiftDimTry) -> Result<*mut DimEnt, SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cache_ptr(t.rcx));
        let res: Result<*mut DimEnt, SiftError> = (|| {
            let rcx_ref = t.rcx.map(|cx| McxtRef::from_raw(cx.as_ptr()));
            let mut e = Box::new(DimEnt::new(t.key.clone(), t.expr_epoch, t.type_epoch, rcx_ref));
            if !t.stamps.is_empty() {
                e.stamps.reserve(t.stamps.len());
                for s in &t.stamps {
                    let mut desc = ptr::null_mut();
                    let _ = rel_meta(s.heap_ref()?, None, Some(&mut desc))?;
                    e.stamps.push((*s).with_desc(desc));
                }
            } else {
                let (Some(heap), _) = t.rel_snap()? else {
                    return Err(SiftError::invariant("missing dimension relation"));
                };
                let (mut loc, mut desc) = (CRelFileLocator::default(), ptr::null_mut());
                let (_, rhash, _, _, _) = rel_meta(heap, Some(&mut loc), Some(&mut desc))?;
                let (_, ihash) = index_loc_and_hash(t.index)?;
                e.set_desc(desc);
                e.rel_hash = rhash;
                e.index_hash = ihash;
                e.loc = loc;
                e.index = t.index;
                e.index_loc = t.index_loc;
                e.stamp = t.stamp;
            }
            let (raw, _) = sift_pg_base::pg::mcxt::pg_own_box(cache_ptr(t.rcx), *e)?;
            Ok(raw)
        })();
        drop(_old_mcxt);
        res
    }
}
pub fn dimcache_ent_publish(t: &SiftDimTry, e: &mut DimEnt) -> Result<bool, SiftError> {
    let e_ptr: *mut DimEnt = e;
    // SAFETY: `e.cx` and `CACHE_CX` are live PG memory contexts; retired entries are backend-local.
    unsafe {
        if dimcache_expr_changed(e, t) {
            return Ok(false);
        }
        let bytes = sift_cache_cx_bytes(cache_ptr(e.cx));
        if !sift_cache_room(bytes)? {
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
        sift_cache_adopt_in(cache_ptr(e.cx), cache_cx.cast::<HostMemCtx>())?;
        let committed = sift_cache_commit();
        if !matches!(committed, Ok(true)) {
            sift_cache_adopt_in(cache_ptr(e.cx), cache_ptr(t.mcx))?;
            return committed;
        }
        let hashes: Vec<CDimHashPair> = if !e.stamps.is_empty() {
            e.stamps.iter().map(|s| CDimHashPair { rel_hash: s.rel_hash, index_hash: s.index_hash }).collect()
        } else {
            vec![CDimHashPair { rel_hash: e.rel_hash, index_hash: e.index_hash }]
        };
        dimcache_publish_inner(
            PgRef::from_raw(e_ptr.cast()),
            PgRef::from_raw(cache_ptr(e.cx).cast()),
            &e.key,
            e.used,
            &hashes,
        );
        Ok(true)
    }
}
pub unsafe fn sift_dimcache_keep(t_ptr: *mut SiftDimTry, dim: *const CSiftStarDim) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees `t_ptr` and `dim` are valid pointers for this dimension cache build.
    unsafe {
        let t = &mut *t_ptr;
        if !t.stamped {
            return Ok(false);
        }
        let ok = if !t.stamps.is_empty() { multi_readable(t, &t.stamps)? } else { dimcache_readable(t, &t.stamp)? };
        if !ok {
            return Ok(false);
        }
        let e = dimcache_ent_new(t)?;
        let dst = pg_alloc_cx(cache_ptr(t.rcx), size_of::<CSiftStarDim>(), align_of::<CSiftStarDim>(), false)?
            .cast::<CSiftStarDim>();
        *dst = *dim;
        (*e).dim = NonNull::new(dst);
        if !dimcache_ent_publish(t, &mut *e)? {
            return Ok(false);
        }
        let mcx = PgRef::from_raw(cache_ptr(t.mcx)).ok_or_else(|| SiftError::invalid("sift: null dimcache context"))?;
        let _ = dimcache_ent_pin(&mut *e, mcx)?;
        Ok(true)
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
pub fn dimcache_ent_find(t: &SiftDimTry) -> *mut DimEnt {
    dimcache_find_live_inner(&t.key).cast::<DimEnt>()
}
