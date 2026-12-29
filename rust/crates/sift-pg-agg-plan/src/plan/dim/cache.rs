use crate::hooks::pg_children_iter;
use crate::hooks::pg_fields;
use crate::hooks::{
    caches_sift_cache_delete_context as sift_cache_delete_context,
    caches_sift_cache_tick as sift_cache_tick,
};
use crate::hooks::{sift_cache_register, sift_syscache_register};
use crate::plan::dim::keyed::{shm_bump_expr, shm_bump_type};
use crate::plan::dim::registry::{
    bump_expr_epoch, bump_type_epoch, dimcache_evict_one_inner, dimcache_expr_changed_inner,
    dimcache_inval_inner, dimcache_oldest_inner, dimcache_pin_inner, dimcache_unpin_inner,
    expr_epoch, type_epoch,
};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::snapshot;
use crate::plan::node::{
    FIRST_NORMAL_OBJECT_ID, OwnedSlot, RECORDARRAYOID, RECORDOID, pg_alloc_cx, pg_list_free,
    pg_list_len, pg_list_nth, pg_list_nth_oid, pg_mcxt_create, pg_mcxt_register, rs_out,
};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::ffi::{CRelFileLocator, CSiftConnStamp};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star;
use sift_pg_agg_abi::sys_crt_cachebudget::CCacheKind;
use sift_pg_core::sys::crt::host_cb as native_ast;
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
    pub heap: *mut HostRel,
    pub relid: u32,
    pub index: u32,
    pub rel_hash: u32,
    pub index_hash: u32,
    pub loc: CRelFileLocator,
    pub index_loc: CRelFileLocator,
    pub desc: *mut sift_abi::PgNode,
    pub stamp: CSiftConnStamp,
    pub stamped: bool,
}
#[derive(Debug)]
pub struct DimEnt {
    pub key: String,
    pub rel_hash: u32,
    pub index_hash: u32,
    pub loc: CRelFileLocator,
    pub index: u32,
    pub index_loc: CRelFileLocator,
    pub desc: *mut sift_abi::PgNode,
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
pub unsafe extern "C" fn drop_dim_ent(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<DimEnt>()) });
    }
}
pub struct SiftDimTry {
    pub mcx: *mut HostMemCtx,
    pub rcx: *mut HostMemCtx,
    pub snap: *mut sift_abi::HostSnap,
    pub heap: *mut HostRel,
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
    pub(crate) fn new(mcx: *mut HostMemCtx, snap: *mut sift_abi::HostSnap) -> Self {
        Self {
            mcx,
            rcx: ptr::null_mut(),
            snap,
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
        }
    }
}
impl core::fmt::Debug for SiftDimTry {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftDimTry")
            .field("key", &self.key)
            .finish()
    }
}
pub unsafe extern "C" fn drop_dim_try(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<SiftDimTry>()) });
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct DimPin {
    pub ent: *mut DimEnt,
}
#[inline]
fn rel_loc_eq(a: &CRelFileLocator, b: &CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
#[inline]
pub fn dimcache_expr_changed(e: &DimEnt, t: &SiftDimTry) -> bool {
    dimcache_expr_changed_inner(e.expr_epoch, e.type_epoch, t.type_sensitive)
}
pub fn rel_meta(
    heap: *mut HostRel,
    loc_out: *mut CRelFileLocator,
    desc_copy_out: *mut *mut sift_abi::PgNode,
) -> Result<(u32, u32, u32, *mut sift_abi::PgNode, bool), SiftError> {
    let mut a = ca::Relation::default();
    a.oid0 = 2;
    a.arg0 = heap.cast();
    a.arg1 = loc_out.cast();
    a.arg2 = desc_copy_out.cast();
    a.execute()?;
    Ok((a.oid1, a.oid2, a.oid3, a.arg3, a.flag0))
}
fn equal_tupdescs(d1: *mut sift_abi::PgNode, d2: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let a = ca::DescEqual {
        arg0: d1,
        arg1: d2,
        ..Default::default()
    }
    .run()?;
    Ok(a.flag0)
}
pub fn dimcache_same_storage(e: &DimEnt, t: &SiftDimTry) -> Result<bool, SiftError> {
    if !t.stamps.is_empty() || !e.stamps.is_empty() {
        if e.stamps.len() != t.stamps.len() {
            return Ok(false);
        }
        for i in 0..t.stamps.len() {
            let es = &e.stamps[i];
            let ts = &t.stamps[i];
            if !rel_loc_eq(&es.loc, &ts.loc) || es.index != ts.index {
                return Ok(false);
            }
            if e.stale || !e.probes.is_null() {
                let (_, _, _, tdesc, _) = rel_meta(ts.heap, ptr::null_mut(), ptr::null_mut())?;
                if !rel_loc_eq(&es.index_loc, &ts.index_loc) || !equal_tupdescs(es.desc, tdesc)? {
                    return Ok(false);
                }
            }
        }
        return Ok(true);
    }
    let mut tloc = CRelFileLocator::default();
    let (_, _, _, tdesc, _) = rel_meta(t.heap, &mut tloc, ptr::null_mut())?;
    if !rel_loc_eq(&e.loc, &tloc) || e.index != t.index {
        return Ok(false);
    }
    if !e.stale && e.probes.is_null() {
        return Ok(true);
    }
    Ok(rel_loc_eq(&e.index_loc, &t.index_loc) && equal_tupdescs(e.desc, tdesc)?)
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
pub fn dimcache_ent_pin(e: *mut DimEnt, mcx: *mut HostMemCtx) -> Result<*mut DimPin, SiftError> {
    unsafe {
        let pin =
            pg_alloc_cx(mcx, size_of::<DimPin>(), align_of::<DimPin>(), false)?.cast::<DimPin>();
        let tick = sift_cache_tick();
        (*e).pins = dimcache_pin_inner(e.cast(), tick);
        (*e).used = tick;
        (*pin).ent = e;
        pg_mcxt_register(mcx, dimcache_pin_release_cb, pin.cast())?;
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
        let a = ca::Catalogs {
            oid0: 8,
            ..Default::default()
        }
        .run()?;
        let ids = [a.index0, a.index1, a.index2, a.index3, a.oid4 as i32];
        let boxed = Box::into_raw(Box::new(ids));
        if SYSCACHE_IDS_CACHE
            .compare_exchange(ptr::null_mut(), boxed, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            drop(Box::from_raw(boxed));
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
            stack.push(ch as usize as *mut sift_abi::PgNode);
        }
    }
    Ok(false)
}
pub fn dimcache_unstable(filters: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if filters.is_null() {
        return Ok(false);
    }
    if has_unstable_node(filters)? {
        return Ok(true);
    }
    let a = ca::Session {
        arg0: filters.cast_mut(),
        ..Default::default()
    }
    .run()?;
    Ok(a.flag0)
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
pub fn journal_index(heap: *mut HostRel) -> Result<u32, SiftError> {
    let a = ca::Indexes {
        arg0: heap.cast(),
        ..Default::default()
    }
    .run()?;
    let oids = a.arg1;
    let n = pg_list_len(oids.cast())?;
    let mut found = 0u32;
    for i in 0..n {
        let ioid = pg_list_nth_oid(oids.cast(), i)?;
        let mut c = ca::Covers::default();
        c.oid1 = ioid;
        c.arg0 = heap.cast();
        c.execute()?;
        if c.flag0 {
            found = ioid;
            break;
        }
    }
    pg_list_free(oids.cast())?;
    Ok(found)
}
pub fn index_loc_and_hash(ioid: u32) -> Result<(CRelFileLocator, u32), SiftError> {
    let mut loc = CRelFileLocator::default();
    let mut a = ca::Locator::default();
    a.oid0 = 3;
    a.oid1 = ioid;
    a.arg0 = (&raw mut loc).cast();
    a.execute()?;
    Ok((loc, a.oid2))
}
pub fn dimcache_readable(t: &SiftDimTry, stamp: &CSiftConnStamp) -> Result<bool, SiftError> {
    let mut a = ca::Locator::default();
    a.oid0 = 4;
    a.oid1 = t.index;
    a.arg0 = t.heap.cast();
    a.arg1 = core::ptr::from_ref(stamp).cast_mut().cast();
    a.arg2 = t.snap.cast();
    a.execute()?;
    Ok(a.flag0)
}
pub fn dimcache_journal_try(
    t: &mut SiftDimTry,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    let (_, _, _, _, has_rls) = rel_meta(heap, ptr::null_mut(), ptr::null_mut())?;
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
    t.snap = snap;
    t.heap = heap;
    t.stamped = false;
    let (iloc, _) = index_loc_and_hash(ioid)?;
    t.index_loc = iloc;
    Ok(true)
}
pub fn dimcache_journal_stamp(t: &mut SiftDimTry) -> Result<bool, SiftError> {
    if t.stamped {
        return Ok(true);
    }
    let mut a = ca::Locator::default();
    a.oid0 = 5;
    a.oid1 = t.index;
    a.arg0 = t.heap.cast();
    a.arg1 = (&raw mut t.stamp).cast();
    a.arg2 = t.snap.cast();
    a.execute()?;
    t.stamped = a.flag0;
    Ok(t.stamped)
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
        return Ok(Some(PlainScan {
            heap: a.relation.cast(),
            scan: ps,
            indexid: p1.index_id,
            filters: a.quals,
        }));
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
pub fn node_to_string(
    n: *mut sift_abi::PgNode,
    renumber_scanrelid: Option<u32>,
) -> Result<String, SiftError> {
    let mut a = ca::Rewrite::default();
    a.arg0 = n;
    a.flag3 = true;
    if let Some(relid) = renumber_scanrelid {
        a.flag1 = true;
        a.oid1 = 0;
        a.oid2 = relid;
    }
    a.execute()?;
    if a.arg3.is_null() {
        return Ok(String::new());
    }
    Ok(unsafe { CStr::from_ptr(a.arg3.cast::<c_char>()) }
        .to_string_lossy()
        .into_owned())
}
pub unsafe extern "C" fn sift_dimcache_whole_table(
    ps: *mut c_void,
    col: c_int,
    att: *mut i16,
) -> *mut c_void {
    (rs_out(|| {
        let Some(s) = plain_scan(ps.cast())? else {
            return Ok(ptr::null_mut());
        };
        if !s.filters.is_null() {
            return Ok(ptr::null_mut());
        }
        let e = scan_expr(ps.cast(), col as i16)?;
        let mut attno = 0i16;
        if node_tag_code(e)? == 1 {
            let vpacked = pg_fields::var_info(e as *const _);
            let varattno = ((vpacked >> 16) & 0xffff) as i16;
            let varlevelsup = ((vpacked >> 32) & 0xffff) as u32;
            if varlevelsup == 0 {
                attno = varattno;
            }
        }
        unsafe { *att = attno };
        Ok(s.heap)
    }))
    .cast()
}
pub unsafe extern "C" fn sift_dimcache_stamped(t: *const SiftDimTry) -> bool {
    unsafe { t.as_ref().is_some_and(|x| x.stamped) }
}
