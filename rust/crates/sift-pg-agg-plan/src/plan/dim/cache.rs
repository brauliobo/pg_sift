use crate::hooks::{
    caches_sift_cache_delete_context as sift_cache_delete_context, caches_sift_cache_tick as sift_cache_tick,
};
use crate::hooks::{pg_children_iter, pg_fields};
use crate::hooks::{sift_cache_register, sift_syscache_register};
use crate::plan::dim::keyed::{shm_bump_expr, shm_bump_type};
use crate::plan::dim::registry::{
    bump_expr_epoch, bump_type_epoch, dimcache_evict_one_inner, dimcache_expr_changed_inner, dimcache_inval_inner,
    dimcache_oldest_inner, dimcache_pin_inner, dimcache_unpin_inner, expr_epoch, type_epoch,
};
use crate::plan::node::ca::{self, LocatorOp, RewriteSrc};
use crate::plan::node::snapshot;
use crate::plan::node::{
    FIRST_NORMAL_OBJECT_ID, OwnedSlot, RECORDARRAYOID, RECORDOID, pg_alloc_cx, pg_list_free, pg_list_nth,
    pg_mcxt_create, pg_mcxt_register,
};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::ffi::{CRelFileLocator, CSiftConnStamp};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star;
use sift_pg_agg_abi::sys_crt_cachebudget::CCacheKind;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::Node;
sift_pg_base::pg_backend_local! {
    pub static CACHE_CX: Cell<*mut sift_abi::PgNode> = const { Cell::new(ptr::null_mut()) };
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
#[derive(Copy, Clone, Default, Debug)]
pub struct DimStamp {
    heap: *mut HostRel,
    pub relid: u32,
    pub index: u32,
    pub rel_hash: u32,
    pub index_hash: u32,
    pub loc: CRelFileLocator,
    pub index_loc: CRelFileLocator,
    desc: *mut PgTupleDesc,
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
        Self { heap: heap.as_ptr(), relid, index, rel_hash, index_hash, loc, index_loc, ..Self::default() }
    }
    pub(crate) fn with_desc(mut self, desc: *mut PgTupleDesc) -> Self {
        self.heap = ptr::null_mut();
        self.desc = desc;
        self
    }
    pub(crate) fn heap_ref(&self) -> Result<&HostRel, SiftError> {
        unsafe { self.heap.as_ref() }.ok_or_else(|| SiftError::invariant("missing dimension stamp relation"))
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
    desc: *mut PgTupleDesc,
    pub stamp: CSiftConnStamp,
    pub stamps: Vec<DimStamp>,
    pub dim: *mut plan_star::CSiftStarDim,
    pub probes: *mut sift_abi::PgNode,
    pub expr_epoch: u64,
    pub type_epoch: u64,
    pub cx: *mut HostMemCtx,
    pub used: u64,
    pub pins: i32,
    pub dead: bool,
    pub stale: bool,
    pub _owned: *mut OwnedSlot,
}
impl DimEnt {
    pub(crate) fn new(key: String, expr_epoch: u64, type_epoch: u64, cx: Option<McxtRef<'_>>) -> Self {
        Self { key, expr_epoch, type_epoch, cx: cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr), ..Self::default() }
    }
    pub(crate) fn set_desc(&mut self, desc: *mut PgTupleDesc) {
        self.desc = desc;
    }
}
#[derive(Default)]
pub struct SiftDimTry {
    pub mcx: *mut HostMemCtx,
    pub rcx: *mut HostMemCtx,
    snap: *mut HostSnap,
    heap: *mut HostRel,
    pub index: u32,
    pub index_loc: CRelFileLocator,
    pub stamp: CSiftConnStamp,
    pub stamps: Vec<DimStamp>,
    pub key: String,
    pub expr_epoch: u64,
    pub type_epoch: u64,
    pub type_sensitive: bool,
    pub stamped: bool,
    pub _owned: *mut OwnedSlot,
}
impl SiftDimTry {
    pub(crate) fn new(mcx: Option<McxtRef<'_>>, snap: Option<&HostSnap>) -> Self {
        Self {
            mcx: mcx.map_or(ptr::null_mut(), HostMemCtx::as_ptr),
            snap: snap.map_or(ptr::null_mut(), HostSnap::as_ptr),
            ..Self::default()
        }
    }
    pub(crate) fn rel_snap(&self) -> Result<(Option<&HostRel>, Option<&HostSnap>), SiftError> {
        Ok(unsafe { (self.heap.as_ref(), self.snap.as_ref()) })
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
    pub ent: *mut DimEnt,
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
                if e.stale || !e.probes.is_null() {
                    let heap = ts.heap.as_ref().ok_or_else(|| SiftError::invariant("missing stamp relation"))?;
                    let (_, _, _, tdesc, _) = rel_meta(heap, None, None)?;
                    let (Some(ed), Some(td)) = (es.desc.as_ref(), tdesc) else {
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
        let heap = t.heap.as_ref().ok_or_else(|| SiftError::invariant("missing dimension relation"))?;
        let (_, _, _, tdesc, _) = rel_meta(heap, Some(&mut tloc), None)?;
        if !rel_loc_eq(&e.loc, &tloc) || e.index != t.index {
            return Ok(false);
        }
        if !e.stale && e.probes.is_null() {
            return Ok(true);
        }
        let (Some(ed), Some(td)) = (e.desc.as_ref(), tdesc) else {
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
        if pin.ent.is_null() {
            return;
        }
        let ent = &mut *pin.ent;
        let mut pins = 0i32;
        let tick = sift_cache_tick();
        let drop_cx = dimcache_unpin_inner(pin.ent.cast(), ent.dead, tick, &mut pins);
        if !drop_cx.is_null() {
            sift_cache_delete_context(drop_cx.cast::<HostMemCtx>());
        } else {
            ent.pins = pins;
        }
        pin.ent = ptr::null_mut();
    }
}
pub fn dimcache_ent_pin(e: &mut DimEnt, mcx: PgRef<'_, HostMemCtx>) -> Result<*mut DimPin, SiftError> {
    let e_ptr: *mut DimEnt = e;
    // SAFETY: `mcx` is a live PostgreSQL memory context and `e` stays alive until unpinned.
    unsafe {
        let pin = pg_alloc_cx(mcx.as_ptr(), size_of::<DimPin>(), align_of::<DimPin>(), false)?.cast::<DimPin>();
        let tick = sift_cache_tick();
        e.pins = dimcache_pin_inner(e_ptr.cast(), tick);
        e.used = tick;
        (*pin).ent = e_ptr;
        pg_mcxt_register(mcx.as_ptr(), dimcache_pin_release_cb, pin.cast())?;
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
fn node_tag_code(n: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(pg_fields::tag(n as *const _) as u32)
}
fn has_unstable_node(node: *const sift_abi::PgNode) -> Result<bool, SiftError> {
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
pub fn dimcache_type_sensitive(node: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let mut stack = vec![(node.cast_mut()) as usize as u64];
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
    for ioid in unsafe { sift_pg_base::pg::ast::list_iter_oid(oids.cast()) } {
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
    t.snap = snap.as_ptr();
    t.heap = heap.as_ptr();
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
    pub heap: *mut HostRel,
    pub scan: *mut sift_abi::PgNode,
    pub indexid: u32,
    pub filters: *mut sift_abi::PgNode,
}
pub fn plain_scan(mut ps: *mut sift_abi::PgNode) -> Result<Option<PlainScan>, SiftError> {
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
        return Ok(Some(PlainScan { heap: a.relation.cast(), scan: ps, indexid: p1.index_id, filters: a.quals }));
    }
}
pub fn scan_expr(ps: *mut sift_abi::PgNode, col: i16) -> Result<*mut sift_abi::PgNode, SiftError> {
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
pub(crate) fn dimcache_whole_table(
    ps: *mut sift_abi::PgNode,
    col: i16,
) -> Result<(*mut sift_abi::PgNode, i16), SiftError> {
    let Some(s) = plain_scan(ps)? else {
        return Ok((ptr::null_mut(), 0));
    };
    if !s.filters.is_null() {
        return Ok((ptr::null_mut(), 0));
    }
    let e = scan_expr(ps, col)?;
    let mut attno = 0i16;
    if node_tag_code(e)? == 1 {
        let vpacked = pg_fields::var_info(e as *const _);
        let varattno = ((vpacked >> 16) & 0xffff) as i16;
        let varlevelsup = ((vpacked >> 32) & 0xffff) as u32;
        if varlevelsup == 0 {
            attno = varattno;
        }
    }
    Ok((s.heap.cast(), attno))
}
fn rel_loc_eq(a: &CRelFileLocator, b: &CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
pub fn dimcache_expr_changed(e: &DimEnt, t: &SiftDimTry) -> bool {
    dimcache_expr_changed_inner(e.expr_epoch, e.type_epoch, t.type_sensitive)
}
