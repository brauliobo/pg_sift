use crate::hooks::{
    caches_sift_cache_delete_context as sift_cache_delete_context, caches_sift_cache_tick as sift_cache_tick,
    pg_children_iter, pg_fields, sift_cache_register, sift_syscache_register,
};
use crate::pg::NodeOpt;
use crate::plan::dim::keyed::{shm_bump_expr, shm_bump_type};
use crate::plan::dim::registry::{
    bump_expr_epoch, bump_type_epoch, dimcache_evict_one_inner, dimcache_expr_changed_inner, dimcache_inval_inner,
    dimcache_oldest_inner, dimcache_pin_inner, dimcache_unpin_inner, expr_epoch, type_epoch,
};
use crate::plan::node::ca::{self, LocatorOp, RewriteSrc};
use crate::plan::node::{
    FIRST_NORMAL_OBJECT_ID, RECORDARRAYOID, RECORDOID, pg_alloc_cx, pg_list_free, pg_list_nth, pg_mcxt_create,
    pg_mcxt_register, snapshot,
};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::ffi::{CRelFileLocator, CSiftConnStamp};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgNode, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star;
use sift_pg_agg_abi::sys_crt_cachebudget::CCacheKind;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::Node;
sift_pg_base::pg_backend_local! {
    pub static CACHE_CX: Cell<*mut PgNode> = const { Cell::new(ptr::null_mut()) };
}
unsafe extern "C" fn dimcache_oldest_cb(_ctx: *mut c_void) -> u64 {
    dimcache_oldest_inner()
}
unsafe extern "C" fn dimcache_evict_one_cb(_ctx: *mut c_void) -> bool {
    let cx = dimcache_evict_one_inner();
    if cx.is_null() {
        return false;
    }
    unsafe { sift_cache_delete_context(cx.cast::<HostMemCtx>()) };
    true
}
pub unsafe extern "C" fn dimcache_inval_cb(_arg: usize, _cacheid: i32, hash: u32) {
    let ents = dimcache_inval_inner(hash);
    for ptr in ents {
        if !ptr.is_null() {
            unsafe { (*ptr.cast::<DimEnt>()).stale = true };
        }
    }
    crate::plan::star::lazy::lazy_persist_inval(hash);
}
pub unsafe extern "C" fn keyed_expr_inval_cb(_arg: usize, _cacheid: i32, _hash: u32) {
    let _ = bump_expr_epoch();
    shm_bump_expr();
}
pub unsafe extern "C" fn dim_type_inval_cb(_arg: usize, _cacheid: i32, _hash: u32) {
    let _ = bump_type_epoch();
    shm_bump_type();
}
pub(super) fn cache_ptr<T>(handle: Option<NonNull<T>>) -> *mut T {
    handle.map_or(ptr::null_mut(), NonNull::as_ptr)
}
#[derive(Copy, Clone, Default, Debug)]
pub struct DimStamp {
    heap: Option<NonNull<HostRel>>,
    pub relid: u32,
    pub index: u32,
    pub rel_hash: u32,
    pub index_hash: u32,
    pub loc: CRelFileLocator,
    pub index_loc: CRelFileLocator,
    desc: Option<NonNull<PgTupleDesc>>,
    pub stamp: CSiftConnStamp,
    pub stamped: bool,
}
impl DimStamp {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        heap: &HostRel,
        relid: u32,
        index: u32,
        rel_hash: u32,
        index_hash: u32,
        loc: CRelFileLocator,
        index_loc: CRelFileLocator,
    ) -> Self {
        Self { heap: Some(NonNull::from(heap)), relid, index, rel_hash, index_hash, loc, index_loc, ..Self::default() }
    }
    pub(crate) fn with_desc(mut self, desc: *mut PgTupleDesc) -> Self {
        self.heap = None;
        self.desc = NonNull::new(desc);
        self
    }
    pub(crate) fn heap_ref(&self) -> Result<&HostRel, SiftError> {
        unsafe { self.heap.map(|v| v.as_ref()) }.ok_or_else(|| SiftError::invariant("missing dimension stamp relation"))
    }
}
#[derive(Default, Debug)]
pub struct DimEnt {
    pub key: String,
    pub rel_hash: u32,
    pub index_hash: u32,
    pub loc: CRelFileLocator,
    pub index: u32,
    pub index_loc: CRelFileLocator,
    desc: Option<NonNull<PgTupleDesc>>,
    pub stamp: CSiftConnStamp,
    pub stamps: Vec<DimStamp>,
    pub dim: Option<NonNull<plan_star::CSiftStarDim>>,
    pub probes: Option<NonNull<sift_pg_sys::pg::HTAB>>,
    pub expr_epoch: u64,
    pub type_epoch: u64,
    pub cx: Option<NonNull<HostMemCtx>>,
    pub used: u64,
    pub pins: i32,
    pub dead: bool,
    pub stale: bool,
}
impl DimEnt {
    pub(crate) fn new(key: String, expr_epoch: u64, type_epoch: u64, cx: Option<McxtRef<'_>>) -> Self {
        Self { key, expr_epoch, type_epoch, cx: cx.map(NonNull::from), ..Self::default() }
    }
    pub(crate) fn set_desc(&mut self, desc: *mut PgTupleDesc) {
        self.desc = NonNull::new(desc);
    }
}
#[derive(Default)]
pub struct SiftDimTry {
    pub mcx: Option<NonNull<HostMemCtx>>,
    pub rcx: Option<NonNull<HostMemCtx>>,
    snap: Option<NonNull<HostSnap>>,
    heap: Option<NonNull<HostRel>>,
    pub index: u32,
    pub index_loc: CRelFileLocator,
    pub stamp: CSiftConnStamp,
    pub stamps: Vec<DimStamp>,
    pub key: String,
    pub expr_epoch: u64,
    pub type_epoch: u64,
    pub type_sensitive: bool,
    pub stamped: bool,
}
impl SiftDimTry {
    pub(crate) fn new(mcx: Option<McxtRef<'_>>, snap: Option<&HostSnap>) -> Self {
        Self { mcx: mcx.map(NonNull::from), snap: snap.map(NonNull::from), ..Self::default() }
    }
    pub(crate) fn rel_snap(&self) -> Result<(Option<&HostRel>, Option<&HostSnap>), SiftError> {
        Ok(unsafe { (self.heap.map(|v| v.as_ref()), self.snap.map(|v| v.as_ref())) })
    }
}
impl core::fmt::Debug for SiftDimTry {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftDimTry").field("key", &self.key).finish()
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct DimPin {
    pub ent: Option<NonNull<DimEnt>>,
}
pub fn rel_meta<'a>(
    heap: &'a HostRel,
    loc_out: Option<&mut CRelFileLocator>,
    desc_copy_out: Option<&mut *mut PgTupleDesc>,
) -> Result<(u32, u32, u32, Option<&'a PgTupleDesc>, bool), SiftError> {
    ca::relation_info(heap, loc_out, desc_copy_out)
}
pub fn dimcache_same_storage(e: &DimEnt, t: &SiftDimTry) -> Result<bool, SiftError> {
    unsafe {
        if !t.stamps.is_empty() || !e.stamps.is_empty() {
            if e.stamps.len() != t.stamps.len() {
                return Ok(false);
            }
            for (es, ts) in e.stamps.iter().zip(&t.stamps) {
                if !rel_loc_eq(&es.loc, &ts.loc) || es.index != ts.index {
                    return Ok(false);
                }
                if e.stale || e.probes.is_some() {
                    let heap =
                        ts.heap.map(|v| v.as_ref()).ok_or_else(|| SiftError::invariant("missing stamp relation"))?;
                    let (_, _, _, tdesc, _) = rel_meta(heap, None, None)?;
                    let (Some(ed), Some(td)) = (es.desc.map(|v| v.as_ref()), tdesc) else {
                        return Err(SiftError::invariant("missing relation descriptor"));
                    };
                    if !rel_loc_eq(&es.index_loc, &ts.index_loc) || !ca::desc_equal(ed, td)? {
                        return Ok(false);
                    }
                }
            }
            return Ok(true);
        }
        let mut tloc = CRelFileLocator::default();
        let heap = t.heap.map(|v| v.as_ref()).ok_or_else(|| SiftError::invariant("missing dimension relation"))?;
        let (_, _, _, tdesc, _) = rel_meta(heap, Some(&mut tloc), None)?;
        if !rel_loc_eq(&e.loc, &tloc) || e.index != t.index {
            return Ok(false);
        }
        if !e.stale && e.probes.is_none() {
            return Ok(true);
        }
        let (Some(ed), Some(td)) = (e.desc.map(|v| v.as_ref()), tdesc) else {
            return Err(SiftError::invariant("missing relation descriptor"));
        };
        Ok(rel_loc_eq(&e.index_loc, &t.index_loc) && ca::desc_equal(ed, td)?)
    }
}
pub unsafe extern "C" fn dimcache_pin_release_cb(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let pin = &mut *arg.cast::<DimPin>();
        let Some(mut entry) = pin.ent.take() else {
            return;
        };
        let ent = entry.as_mut();
        let mut pins = 0i32;
        let tick = sift_cache_tick();
        let drop_cx = dimcache_unpin_inner(entry.as_ptr().cast(), ent.dead, tick, &mut pins);
        if !drop_cx.is_null() {
            sift_cache_delete_context(drop_cx.cast::<HostMemCtx>());
        } else {
            ent.pins = pins;
        }
    }
}
pub fn dimcache_ent_pin(e: &mut DimEnt, mcx: PgRef<'_, HostMemCtx>) -> Result<NonNull<DimPin>, SiftError> {
    let e_ptr: *mut DimEnt = e;
    // SAFETY: `mcx` is a live PostgreSQL memory context and `e` stays alive until unpinned.
    unsafe {
        let pin = pg_alloc_cx(mcx.as_ptr(), size_of::<DimPin>(), align_of::<DimPin>(), false)?.cast::<DimPin>();
        let pin = NonNull::new(pin).ok_or_else(|| SiftError::invariant("missing dimension pin"))?;
        let tick = sift_cache_tick();
        e.pins = dimcache_pin_inner(PgRef::from_raw(e_ptr.cast()), tick);
        e.used = tick;
        pin.as_ptr().write(DimPin { ent: NonNull::new(e_ptr) });
        pg_mcxt_register(mcx.as_ptr(), dimcache_pin_release_cb, PgRef::from_raw(pin.as_ptr().cast()))?;
        Ok(pin)
    }
}
pub fn dimcache_init() -> Result<(), SiftError> {
    let cur = CACHE_CX.with(Cell::get);
    if !cur.is_null() {
        return Ok(());
    }
    let cx = pg_mcxt_create(4, ptr::null_mut(), c"sift cache dimensions")?;
    CACHE_CX.with(|c| c.set(cx.cast()));
    let kind = Box::into_raw(Box::new(CCacheKind {
        name: c"agg_dimensions".as_ptr(),
        oldest: Some(dimcache_oldest_cb),
        evict_one: Some(dimcache_evict_one_cb),
        evict_all: None,
        counts: ptr::null_mut(),
        bytes: None,
        ctx: ptr::null_mut(),
    }));
    unsafe { sift_cache_register(kind) };
    let ids = syscache_ids()?;
    sift_syscache_register(ids[0], Some(dimcache_inval_cb), 0);
    sift_syscache_register(ids[1], Some(keyed_expr_inval_cb), 0);
    sift_syscache_register(ids[2], Some(keyed_expr_inval_cb), 0);
    sift_syscache_register(ids[3], Some(dim_type_inval_cb), 0);
    sift_syscache_register(ids[4], Some(keyed_expr_inval_cb), 0);
    Ok(())
}
static SYSCACHE_IDS_CACHE: AtomicPtr<[i32; 5]> = AtomicPtr::new(ptr::null_mut());
fn syscache_ids() -> Result<[i32; 5], SiftError> {
    unsafe {
        let p = SYSCACHE_IDS_CACHE.load(Ordering::Acquire);
        if !p.is_null() {
            return Ok(*p);
        }
        let ([i0, i1, i2, i3], _, o4) = ca::catalogs(8)?;
        let ids = [i0, i1, i2, i3, o4 as i32];
        let boxed = Box::into_raw(Box::new(ids));
        if SYSCACHE_IDS_CACHE.compare_exchange(ptr::null_mut(), boxed, Ordering::AcqRel, Ordering::Acquire).is_err() {
            sift_pg_base::guard::drop_raw_box(boxed);
        }
        Ok(ids)
    }
}
fn node_tag_code(n: *const PgNode) -> Result<u32, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(pg_fields::tag(n as *const _) as u32)
}
fn has_unstable_node(node: *const PgNode) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let mut stack = vec![node.cast_mut()];
    while let Some(cur) = stack.pop() {
        if cur.is_null() {
            continue;
        }
        let tag = pg_fields::tag(cur as *const _) as u32;
        if matches!(tag, 3 | 21 | 22) {
            return Ok(true);
        }
        for ch in pg_children_iter(cur as usize as u64, 0, 0, false)? {
            stack.push(crate::pg::node_ptr(ch));
        }
    }
    Ok(false)
}
pub fn dimcache_unstable(filters: Option<PgRef<'_, Node>>) -> Result<bool, SiftError> {
    let Some(f) = filters else {
        return Ok(false);
    };
    if has_unstable_node(f.as_ptr().cast())? {
        return Ok(true);
    }
    Ok(ca::session_flags(0, Some(f))?.0)
}
pub fn dimcache_type_sensitive(node: NodeOpt<'_>) -> Result<bool, SiftError> {
    if node.is_none() {
        return Ok(false);
    }
    let mut stack = vec![(node.as_ptr()) as usize as u64];
    while let Some(cur) = stack.pop() {
        if cur == 0 {
            continue;
        }
        let tag = pg_fields::tag(cur as *const _) as u32;
        match tag {
            38 => {
                for ch in pg_children_iter(cur, 0, 0, false)? {
                    stack.push(ch);
                }
                continue;
            }
            1 | 2 => {} // T_Var | T_Const
            4 => {
                let opno = (pg_fields::operator(cur as *const _) & 0xffff_ffff) as u32;
                if opno >= FIRST_NORMAL_OBJECT_ID {
                    return Ok(true);
                }
            }
            9 => {
                let opno = (native_ast::scalar_op(cur as *const _) & 0xffff_ffff) as u32;
                if opno >= FIRST_NORMAL_OBJECT_ID {
                    return Ok(true);
                }
            }
            _ => return Ok(true),
        }
        let typid = native_ast::expr_type(cur as *const _)? as u32;
        if typid >= FIRST_NORMAL_OBJECT_ID || typid == RECORDOID || typid == RECORDARRAYOID {
            return Ok(true);
        }
        for ch in pg_children_iter(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}
pub fn journal_index(heap: &HostRel) -> Result<u32, SiftError> {
    let oids = ca::indexes(heap)?;
    let mut found = 0u32;
    for ioid in crate::plan::host::client::list_oids(oids.cast()) {
        if ca::covers(heap, ioid)? {
            found = ioid;
            break;
        }
    }
    pg_list_free(oids)?;
    Ok(found)
}
pub fn index_loc_and_hash(ioid: u32) -> Result<(CRelFileLocator, u32), SiftError> {
    let (_, loc, hash) = ca::locator(ioid, LocatorOp::Info)?;
    Ok((loc, hash))
}
pub fn dimcache_readable(t: &SiftDimTry, stamp: &CSiftConnStamp) -> Result<bool, SiftError> {
    let (Some(heap), Some(snap)) = t.rel_snap()? else {
        return Err(SiftError::invariant("missing dimension relation or snapshot"));
    };
    Ok(ca::locator(t.index, LocatorOp::Unchanged(heap, stamp, snap))?.0)
}
pub fn dimcache_journal_try(t: &mut SiftDimTry, heap: &HostRel, snap: &HostSnap) -> Result<bool, SiftError> {
    let (_, _, _, _, has_rls) = rel_meta(heap, None, None)?;
    if has_rls {
        return Ok(false);
    }
    let ioid = journal_index(heap)?;
    if ioid == 0 {
        return Ok(false);
    }
    dimcache_init()?;
    t.index = ioid;
    t.expr_epoch = expr_epoch();
    t.type_epoch = type_epoch();
    t.snap = Some(NonNull::from(snap));
    t.heap = Some(NonNull::from(heap));
    t.stamped = false;
    let (iloc, _) = index_loc_and_hash(ioid)?;
    t.index_loc = iloc;
    Ok(true)
}
pub fn dimcache_journal_stamp(t: &mut SiftDimTry) -> Result<bool, SiftError> {
    if t.stamped {
        return Ok(true);
    }
    let (Some(heap), Some(snap)) = t.rel_snap()? else {
        return Err(SiftError::invariant("missing dimension relation or snapshot"));
    };
    let mut stamp = t.stamp;
    let ok = ca::locator(t.index, LocatorOp::Take(heap, &mut stamp, snap))?.0;
    t.stamp = stamp;
    t.stamped = ok;
    Ok(ok)
}
#[derive(Debug)]
pub struct PlainScan {
    pub heap: Option<NonNull<HostRel>>,
    pub scan: Option<NonNull<sift_pg_sys::pg::PlanState>>,
    pub indexid: u32,
    pub filters: Option<NonNull<sift_pg_sys::pg::Node>>,
}
pub fn plain_scan(mut ps: *mut PgNode) -> Result<Option<PlainScan>, SiftError> {
    loop {
        let a = snapshot::plan_state(ps, true)?;
        if a.has_subplans {
            return Ok(None);
        }
        if a.plain_gather {
            ps = a.outer;
            continue;
        }
        if !a.scan_ok {
            return Ok(None);
        }
        let p1 = snapshot::plan_details(a.plan)?;
        return Ok(Some(PlainScan {
            heap: NonNull::new(a.relation.cast()),
            scan: NonNull::new(ps.cast()),
            indexid: p1.index_id,
            filters: NonNull::new(a.quals.cast()),
        }));
    }
}
pub fn scan_expr(ps: *mut PgNode, col: i16) -> Result<*mut PgNode, SiftError> {
    let a = snapshot::plan_state(ps, false)?;
    let (plan, outer) = (a.plan, a.outer);
    let p0 = snapshot::plan_tree(plan, ptr::null_mut())?;
    let tle = pg_list_nth(p0.targets.cast(), (col - 1) as usize)?;
    let expr = pg_fields::target_expr(tle as *const _).cast::<c_void>();
    if node_tag_code(expr.cast_const().cast())? == 1 {
        let vpacked = pg_fields::var_info(expr as *const _);
        let varno = (vpacked & 0xffff) as i32;
        let varattno = ((vpacked >> 16) & 0xffff) as i16;
        if a.plain_gather && (varno == 65534 || varno == 65001) {
            return scan_expr(outer, varattno);
        }
        let p1 = snapshot::plan_details(plan)?;
        if !p1.ordering.is_null() && (varno == 65533 || varno == 65002) {
            let itle = pg_list_nth(p1.ordering.cast(), (varattno - 1) as usize)?;
            return Ok(pg_fields::target_expr(itle as *const _).cast());
        }
    }
    Ok(expr.cast())
}
pub fn node_to_string(n: Option<PgRef<'_, Node>>, renumber_scanrelid: Option<u32>) -> Result<String, SiftError> {
    let Some(n) = n else {
        return Ok(String::new());
    };
    let (f1, o2) = match renumber_scanrelid {
        Some(relid) => (true, relid),
        None => (false, 0),
    };
    let out = ca::rewrite(false, f1, false, true, n, PgListRef::NIL, RewriteSrc::None, 0, o2)?;
    if out.is_null() {
        return Ok(String::new());
    }
    Ok(unsafe { CStr::from_ptr(out.cast::<c_char>()) }.to_string_lossy().into_owned())
}
pub(crate) fn dimcache_whole_table(ps: NodeOpt<'_>, col: i16) -> Result<(*mut PgNode, i16), SiftError> {
    let Some(s) = plain_scan(ps.as_ptr())? else {
        return Ok((ptr::null_mut(), 0));
    };
    if s.filters.is_some() {
        return Ok((ptr::null_mut(), 0));
    }
    let e = scan_expr(ps.as_ptr(), col)?;
    let mut attno = 0i16;
    if node_tag_code(e)? == 1 {
        let vpacked = pg_fields::var_info(e as *const _);
        let varattno = ((vpacked >> 16) & 0xffff) as i16;
        let varlevelsup = ((vpacked >> 32) & 0xffff) as u32;
        if varlevelsup == 0 {
            attno = varattno;
        }
    }
    Ok((cache_ptr(s.heap).cast(), attno))
}
fn rel_loc_eq(a: &CRelFileLocator, b: &CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
pub fn dimcache_expr_changed(e: &DimEnt, t: &SiftDimTry) -> bool {
    dimcache_expr_changed_inner(e.expr_epoch, e.type_epoch, t.type_sensitive)
}
