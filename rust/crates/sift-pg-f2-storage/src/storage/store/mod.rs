use sift_pg_base::pg::borrow::PgRef;
mod filter;
pub mod jpath_slot;
pub mod jsonb;
pub(crate) mod jsonb_key;
pub mod op_dispatch;
pub(crate) mod op_dispatch_meta;
pub mod op_dispatch_scan;
pub(crate) mod op_spec;
pub mod ops_scope;
pub mod order_preagg;
pub mod pg;
pub mod scan;
pub(crate) mod scan_filter;
pub(crate) mod scan_part;
pub mod scan_rows;
pub(crate) mod scan_views;
pub mod types;
pub mod types_scan;
use self::types::{
    CSiftCell, CSiftF2Packer, CSiftPartColIdentity, CStoreAttField, CStoreAttrPackInfo, PG_FLOAT4OID, PG_FLOAT8OID,
    PG_RELKIND_INDEX, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_F2_HOST_INDEX, run_store, sift_f2_rel_hash,
};
use crate::f2::storage::abi::structs::CSiftF2Store;
use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};

use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_f2_part::store::ops::{StoreCacheProbe, StoreCacheSlot, StoreCacheTable, classify_pack_kind};
use sift_f2_part::store::state::{
    StoreAttField, StoreXactLookup, StoreXactSlot, StoreXactTable, compute_att_sig, compute_idx_sig,
};
use sift_host::SiftError;
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::pg::xact;
use sift_pg_base::pg::{LockMode, OpenRel, RelFields};
#[derive(Default)]
struct StoreFastState {
    cache_registered: bool,
    xact_hooked: bool,
    att_gen: u64,
    idx_gen: u64,
    fast_relid: u32,
    fast_ag: u64,
    fast_ig: u64,
    fast_tick: u64,
    fast_ptr: usize,
}
sift_pg_base::pg_backend_local! {
    static STORE_CACHE: StateCell<StoreCacheTable> = StateCell::new(StoreCacheTable::new());
    static STORE_XACT: RefCell<StoreXactTable> = const { RefCell::new(StoreXactTable::new()) };
    static STORE_FAST: RefCell<StoreFastState> = RefCell::new(StoreFastState::default());
}
fn drop_slot_ctx(ctx: usize, tick: u64) {
    STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
    if ctx == 0 {
        return;
    }
    let used = (crate::host::bindings().crt.sift_cache_used_in_xact)(tick);
    let _ = unsafe {
        let cx = &*(ctx as *mut sift_abi::HostMemCtx);
        if used { op_dispatch::adopt_in_xact(cx) } else { op_dispatch::delete_cache(cx) }
    };
}
fn rel_locator_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
fn store_att_sig(rel: &sift_abi::HostRel) -> Result<u64, SiftError> {
    unsafe {
        let info_natts = types::sift_store_natts(rel);
        let natts = info_natts.max(0) as usize;
        let mut cfields = vec![CStoreAttField::default(); natts.max(1)];
        types::sift_store_attributes(rel, &mut cfields);
        let fields: Vec<StoreAttField<'_>> = cfields[..natts]
            .iter()
            .map(|a| {
                let name = if a.name.is_null() { &[][..] } else { CStr::from_ptr(a.name).to_bytes() };
                StoreAttField {
                    atttypid: a.atttypid,
                    atttypmod: a.atttypmod,
                    attcollation: a.attcollation,
                    attisdropped: a.attisdropped,
                    attgenerated: a.attgenerated,
                    name,
                }
            })
            .collect();
        Ok(compute_att_sig(&fields))
    }
}
fn store_idx_sig(rel: &sift_abi::HostRel) -> Result<u64, SiftError> {
    unsafe {
        let (info_kind, info_primary, info_replica) = {
            let (mut pk, mut repl) = (0, 0);
            types::sift_store_index_keys(rel.as_ptr(), &mut pk, &mut repl);
            (types::sift_store_kind(rel), pk, repl)
        };
        if info_kind == PG_RELKIND_INDEX {
            return Ok(0);
        }
        let oids = op_dispatch::indexes(rel)?;
        let sig = compute_idx_sig(false, oids.as_deref().unwrap_or_default(), info_primary, info_replica);
        Ok(sig)
    }
}
fn verify_stale(
    rel: &sift_abi::HostRel,
    need_att: bool,
    need_idx: bool,
    att_sig: u64,
    idx_sig: u64,
) -> Result<(u64, u64, bool), SiftError> {
    let (ag, ig) = STORE_FAST.with(|f| {
        let b = f.borrow();
        (b.att_gen, b.idx_gen)
    });
    let stale = (need_att && store_att_sig(rel)? != att_sig) || (need_idx && store_idx_sig(rel)? != idx_sig);
    Ok((ag, ig, stale))
}
fn rel_hash_and_is_index(rel: &sift_abi::HostRel, s: &CSiftF2Store) -> (u32, bool) {
    unsafe { (sift_f2_rel_hash(rel.as_ptr()), (*s.host).host_kind == SIFT_F2_HOST_INDEX) }
}
fn store_xact_find(rel: &sift_abi::HostRel, relid: u32) -> Result<Option<PgRef<'_, CSiftF2Store>>, SiftError> {
    let mut start = 0usize;
    while 8 > start {
        let (ag, ig) = STORE_FAST.with(|f| {
            let b = f.borrow();
            (b.att_gen, b.idx_gen)
        });
        let lookup = STORE_XACT.with(|t| t.borrow().find_from(relid, ag, ig, start));
        let hit = match lookup {
            StoreXactLookup::Miss => return Ok(None),
            StoreXactLookup::Hit(h) => Some(h),
            StoreXactLookup::NeedsVerify { slot, handle, need_att, need_idx, att_sig, idx_sig } => {
                let (ag2, ig2, stale) = verify_stale(rel, need_att, need_idx, att_sig, idx_sig)?;
                let verified = STORE_XACT.with(|t| t.borrow_mut().finish_verify(slot, handle, ag2, ig2, stale));
                if verified.is_none() {
                    start = slot + 1;
                }
                verified
            }
        };
        if let Some(h) = hit {
            return Ok(unsafe { PgRef::from_raw(h as *mut CSiftF2Store) });
        }
    }
    Ok(None)
}
fn ensure_registered_hook(
    check: impl Fn(&StoreFastState) -> bool,
    set: impl Fn(&mut StoreFastState),
    register: fn() -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if STORE_FAST.with(|f| !check(&f.borrow())) {
        register()?;
        STORE_FAST.with(|f| set(&mut f.borrow_mut()));
    }
    Ok(())
}
fn store_xact_keep<'a>(
    rel: &sift_abi::HostRel,
    relid: u32,
    s: &'a CSiftF2Store,
    ag: u64,
    ig: u64,
    asig: u64,
    isig: u64,
) -> Result<PgRef<'a, CSiftF2Store>, SiftError> {
    let subid = op_dispatch::touch_xact()?;
    ensure_registered_hook(|b| b.xact_hooked, |b| b.xact_hooked = true, op_dispatch::register_xact)?;
    let (relhash, is_index) = rel_hash_and_is_index(rel, s);
    let s_ptr = ptr::from_ref(s).cast_mut();
    STORE_XACT.with(|t| {
        t.borrow_mut().keep(StoreXactSlot {
            relid,
            relhash,
            subid,
            att_gen: ag,
            idx_gen: ig,
            att_sig: asig,
            idx_sig: isig,
            is_index,
            handle: s_ptr as usize,
        });
    });
    Ok(unsafe { PgRef::from_raw(s_ptr).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))? })
}
pub fn store_open_impl(rel: &sift_abi::HostRel) -> Result<PgRef<'_, CSiftF2Store>, SiftError> {
    unsafe {
        let (loc, info_oid) = (rel.locator(), rel.oid());
        let relid = info_oid;
        let fast_hit = STORE_FAST.with(|f| {
            let b = f.borrow();
            if b.fast_ptr != 0 && b.fast_relid == relid && b.fast_ag == b.att_gen && b.fast_ig == b.idx_gen {
                let ptr_s = b.fast_ptr as *mut CSiftF2Store;
                let same_loc = rel_locator_eq((*ptr_s).locator, loc);
                if same_loc {
                    return Some((ptr_s, b.fast_tick));
                }
            }
            None
        });
        if let Some((ptr_s, fast_tick)) = fast_hit {
            if (crate::host::bindings().crt.sift_cache_used_in_xact)(fast_tick) {
                return Ok(
                    PgRef::from_raw(ptr_s).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?
                );
            }
            let tick = (crate::host::bindings().crt.sift_cache_tick)();
            let h = STORE_CACHE.with_data(|s| s.touch(relid, tick));
            if h == ptr_s as usize {
                STORE_FAST.with(|f| f.borrow_mut().fast_tick = tick);
                return Ok(
                    PgRef::from_raw(ptr_s).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?
                );
            }
            STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
        }
        op_dispatch::attach_recycled()?;
        ensure_registered_hook(|b| b.cache_registered, |b| b.cache_registered = true, op_dispatch::register_cache)?;
        let (ag_cur, ig_cur) = STORE_FAST.with(|f| {
            let b = f.borrow();
            (b.att_gen, b.idx_gen)
        });
        let probe = STORE_CACHE.with_data(|s| s.probe(relid, ag_cur, ig_cur));
        let mut hit = false;
        match probe {
            StoreCacheProbe::Miss => {}
            StoreCacheProbe::Hit(_) => hit = true,
            StoreCacheProbe::NeedsVerify { need_att, need_idx, att_sig, idx_sig } => {
                let (ag2, ig2, stale) = verify_stale(&*rel, need_att, need_idx, att_sig, idx_sig)?;
                let (still_present, dropped) = STORE_CACHE.with_data(|tbl| {
                    if stale { (false, tbl.remove(relid)) } else { (tbl.update_gens(relid, ag2, ig2), None) }
                });
                if let Some(d) = dropped {
                    drop_slot_ctx(d.ctx, d.tick);
                }
                hit = still_present;
            }
        }
        if hit {
            let tick = (crate::host::bindings().crt.sift_cache_tick)();
            let h = STORE_CACHE.with_data(|s| s.touch(relid, tick));
            STORE_FAST.with(|f| {
                let mut b = f.borrow_mut();
                b.fast_relid = relid;
                b.fast_ag = b.att_gen;
                b.fast_ig = b.idx_gen;
                b.fast_tick = tick;
                b.fast_ptr = h;
            });
            return Ok(PgRef::from_raw(h as *mut CSiftF2Store)
                .ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?);
        }
        if let Some(xs) = store_xact_find(rel, relid)? {
            return Ok(xs);
        }
        let (ag, ig, asig, isig, s) = loop {
            let i1_generation = xact::invalidation_count();
            let seen = i1_generation;
            let (ag, ig) = STORE_FAST.with(|f| {
                let b = f.borrow();
                (b.att_gen, b.idx_gen)
            });
            let asig = store_att_sig(rel)?;
            let isig = store_idx_sig(rel)?;
            let s = op_dispatch::build(rel)?.as_ptr();
            let i2_generation = xact::invalidation_count();
            if seen == i2_generation {
                break (ag, ig, asig, isig, s);
            }
            let cx = (*s).cx;
            op_dispatch::delete_cache(&*cx)?;
        };
        let cx = (*s).cx;
        let limit = (crate::host::bindings().crt.sift_cache_limit_bytes)();
        let sz = op_dispatch::cache_bytes(&*cx);
        let has_room = if limit == 0 || sz > limit { false } else { op_dispatch::cache_room(sz)? };
        if !has_room {
            op_dispatch::adopt_in_xact(&*cx)?;
            return store_xact_keep(rel, relid, &*s, ag, ig, asig, isig);
        }
        op_dispatch::adopt_cache(&*cx)?;
        let tick = (crate::host::bindings().crt.sift_cache_tick)();
        let (relhash, is_index) = rel_hash_and_is_index(&*rel, &*(s));
        STORE_CACHE.with_data(|cache| {
            cache.insert(StoreCacheSlot {
                relid,
                handle: s as usize,
                ctx: cx as usize,
                tick,
                relhash,
                att_gen: ag,
                idx_gen: ig,
                att_sig: asig,
                idx_sig: isig,
                is_index,
            });
        });
        let cmt_committed = op_dispatch::commit_cache()?;
        if !cmt_committed {
            let dropped = STORE_CACHE.with_data(|cache| cache.remove_if_handle(relid, s as usize));
            if let Some(d) = dropped {
                drop_slot_ctx(d.ctx, d.tick);
            }
            return store_xact_keep(rel, relid, &*s, ag, ig, asig, isig);
        }
        STORE_FAST.with(|f| {
            let mut b = f.borrow_mut();
            b.fast_relid = relid;
            b.fast_ag = ag;
            b.fast_ig = ig;
            b.fast_tick = tick;
            b.fast_ptr = s as usize;
        });
        Ok(PgRef::from_raw(s).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?)
    }
}
pub(crate) fn store_from_oid_impl(relid: u32) -> Result<PgRef<'static, CSiftF2Store>, SiftError> {
    let rel = OpenRel::<sift_abi::HostRel>::open(relid, LockMode::ACCESS_SHARE)?;
    let res = store_open_impl(&rel)
        .and_then(|s| unsafe { PgRef::from_raw(s.as_ptr()).ok_or_else(|| SiftError::invariant("missing open store")) });
    rel.keep_lock();
    res
}
pub(crate) fn store_from_oid_ref(relid: u32) -> Result<&'static CSiftF2Store, SiftError> {
    let st = store_from_oid_impl(relid)?;
    Ok(unsafe { &*st.as_ptr() })
}
#[inline]
pub(crate) fn leaf_is_path_impl(s: Option<&CSiftF2Store>, leaf: c_int) -> bool {
    let s = s;
    let Some(st) = s else {
        return false;
    };
    if leaf < 0 {
        return false;
    }
    unsafe { !st.path_def.is_null() && !(*st.path_def.add(leaf as usize)).path.is_null() }
}
fn attr_pack_info(
    rel: Option<&sift_abi::HostRel>,
    att: Option<&sift_abi::handles::FormDataPgAttribute>,
    att_idx: c_int,
) -> Result<CStoreAttrPackInfo, SiftError> {
    let mut pi = CStoreAttrPackInfo::default();
    op_dispatch::pack_info(rel, att, att_idx, &mut pi)?;
    Ok(pi)
}
fn pack_kind_of(headerless: bool, pi: &CStoreAttrPackInfo) -> c_int {
    c_int::from(classify_pack_kind(pi.is_num64, headerless, pi.is_bare_bytes, pi.atttypid, pi.attbyval, pi.attlen) as u8)
}
fn pack_cell_raw(
    k: &CSiftF2Packer,
    d: u64,
    row_cx: Option<sift_pg_base::pg::McxtRef<'_>>,
    spill: bool,
    c: &mut CSiftCell,
) -> Result<(), SiftError> {
    op_dispatch::pack(row_cx, c, k.kind, k.scale, k.len, d, spill)
}
fn packers_build(rel: &sift_abi::HostRel, store: &mut CSiftF2Store) -> Result<(), SiftError> {
    unsafe {
        let (cx, natts, headerless, att_first, relid) =
            (store.cx, store.natts, store.headerless, store.att_first, store.relid);
        let cap = natts.max(1) as usize;
        let k_ptr = sift_pg_base::pg::mem::alloc_typed_in::<CSiftF2Packer>(cx, cap, false)?;
        let mut n = 0usize;
        for a in 1..=natts {
            let leaf = *att_first.add(a as usize);
            if leaf < 0 {
                continue;
            }
            let pi = attr_pack_info(Some(rel), None, a - 1)?;
            let pk = CSiftF2Packer {
                kind: pack_kind_of(headerless, &pi),
                scale: pi.scale,
                _pad0: 0,
                len: pi.attlen,
                attr: a - 1,
                leaf,
            };
            k_ptr.add(n).write(pk);
            n += 1;
        }
        store.packers = k_ptr.cast();
        store.npackers = n as i32;
        op_dispatch::resync_cache(&*cx)?;
        let cmt_committed = op_dispatch::commit_cache()?;
        if !cmt_committed {
            let dropped = STORE_CACHE.with_data(|s| s.remove_if_handle(relid, ptr::from_mut(store) as usize));
            if let Some(d) = dropped {
                drop_slot_ctx(d.ctx, d.tick);
            }
        }
        Ok(())
    }
}
pub extern "C" fn sift_rs_store_invalidate(hashvalue: u32) {
    STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
    STORE_XACT.with(|t| t.borrow_mut().invalidate(hashvalue));
    let removed = STORE_CACHE.with_data(|s| s.invalidate(hashvalue));
    for d in removed {
        drop_slot_ctx(d.ctx, d.tick);
    }
}
pub(crate) fn sift_rs_store_xact_end() {
    STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
    STORE_XACT.with(|t| t.borrow_mut().clear());
}
pub(crate) fn sift_rs_store_subxact_end(is_commit: bool, my_subid: u32, parent_subid: u32) {
    STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
    STORE_XACT.with(|t| {
        t.borrow_mut().on_subxact_end(is_commit, my_subid, parent_subid);
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_store_oldest(_ctx: usize) -> u64 {
    let old = STORE_CACHE.with_data(|s| s.oldest());
    match old {
        Some(s) if !(crate::host::bindings().crt.sift_cache_used_in_xact)(s.tick) => s.tick,
        _ => u64::MAX,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_store_evict_one(_ctx: usize) -> bool {
    let old = STORE_CACHE.with_data(|s| s.oldest());
    let Some(s) = old else { return false };
    if (crate::host::bindings().crt.sift_cache_used_in_xact)(s.tick) {
        return false;
    }
    let dropped = STORE_CACHE.with_data(|cache| cache.remove(s.relid));
    let Some(d) = dropped else { return false };
    drop_slot_ctx(d.ctx, d.tick);
    true
}
pub extern "C" fn sift_rs_store_att_bump(_a: usize, _c: c_int, _h: u32) {
    STORE_FAST.with(|f| {
        let mut b = f.borrow_mut();
        b.att_gen = b.att_gen.wrapping_add(1);
    });
}
pub extern "C" fn sift_rs_store_idx_bump(_a: usize, _c: c_int, _h: u32) {
    STORE_FAST.with(|f| {
        let mut b = f.borrow_mut();
        b.idx_gen = b.idx_gen.wrapping_add(1);
    });
}
pub unsafe extern "C" fn sift_f2_store_open(rel: *mut sift_abi::HostRel) -> *mut CSiftF2Store {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_store(Some(open), ptr::null_mut(), || store_open_impl(open).map(PgRef::as_ptr))
    }
}
pub fn sift_table_scope_option(rel: &sift_abi::HostRel) -> Result<Option<&core::ffi::CStr>, SiftError> {
    let store = store_open_impl(rel)?.as_ptr();
    unsafe {
        let scope = (*store).opts.scope;
        if scope.is_null() {
            return Ok(None);
        }
        crate::storage::root::required_cstr(sift_pg_base::pg::borrow::PgRef::from_raw(scope)).map(Some)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_rel_invalidate(relid: u32) {
    run_store(None, (), || op_dispatch::invalidate(relid));
}
pub fn sift_f2_store_cached(relid: u32) -> Option<PgRef<'static, CSiftF2Store>> {
    STORE_CACHE.with_data(|s| unsafe { PgRef::from_raw(s.cached_handle(relid) as *mut CSiftF2Store) })
}
pub fn sift_f2_store_from_oid(relid: u32) -> PgRef<'static, CSiftF2Store> {
    crate::manifest::pg_io::pg_call_res(None, || store_from_oid_impl(relid))
}
pub extern "C" fn sift_f2_cell_of_datum(
    store: Option<&CSiftF2Store>,
    att: Option<&sift_abi::handles::FormDataPgAttribute>,
    d: u64,
    row_cx: Option<&sift_abi::HostMemCtx>,
    spill: bool,
    c: Option<&mut CSiftCell>,
) {
    run_store(None, (), || {
        let headerless = store.ok_or_else(|| SiftError::invariant("missing store"))?.headerless;
        let cell = c.ok_or_else(|| SiftError::invariant("missing cell"))?;
        let pi = attr_pack_info(None, att, 0)?;
        let pk = CSiftF2Packer {
            kind: pack_kind_of(headerless, &pi),
            scale: pi.scale,
            _pad0: 0,
            len: pi.attlen,
            attr: 0,
            leaf: 0,
        };
        pack_cell_raw(&pk, d, row_cx, spill, cell)
    });
}
#[derive(Debug)]
pub struct SiftF2StorePackRowArgs {
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut CSiftF2Store,
    pub row_cx: *mut sift_abi::HostMemCtx,
    pub tid: *const c_void,
    pub values: *const u64,
    pub isnull: *const bool,
    pub spill_wide_blobs: bool,
    pub cells: *mut CSiftCell,
    pub elem: *mut *mut CSiftCell,
    pub key: *mut u8,
}
pub unsafe fn sift_f2_store_pack_row(
    SiftF2StorePackRowArgs {
        rel,
        store,
        row_cx,
        tid,
        values,
        isnull,
        spill_wide_blobs,
        cells,
        elem,
        key,
    }: SiftF2StorePackRowArgs,
) {
    unsafe {
        run_store(rel.as_ref(), (), || {
            let host_kind = (*(*store).host).host_kind;
            if host_kind == SIFT_F2_HOST_INDEX {
                return crate::f2::storage::compact::runner::pg_try::pg_try(move || {
                    types::sift_store_row(
                        rel,
                        store,
                        row_cx.cast(),
                        tid.cast(),
                        values,
                        isnull,
                        cells.cast(),
                        elem.cast(),
                        key,
                    )
                });
            }
            if (*store).packers.is_null() {
                packers_build(&*rel, &mut *store)?;
            }
            let (ncols, natts, packers_ptr, npackers, has_paths, has_groups, relid) = {
                let st = &*store;
                (
                    st.ncols.max(0) as usize,
                    st.natts.max(0) as usize,
                    st.packers.cast::<CSiftF2Packer>(),
                    st.npackers.max(0) as usize,
                    !st.paths.is_null(),
                    st.has_groups,
                    st.relid,
                )
            };
            let cells_s = sift_pg_base::guard::opt_slice_mut(cells, ncols);
            cells_s.fill(sift_pg_base::zero::FromZeros::new_zeroed());
            let packers = crate::guard::opt_slice(packers_ptr, npackers);
            for pk in packers {
                let attr = pk.attr as usize;
                let leaf = pk.leaf as usize;
                if *isnull.add(attr) {
                    cells_s[leaf].isnull = true;
                } else {
                    pack_cell_raw(pk, *values.add(attr), row_cx.as_ref(), spill_wide_blobs, &mut cells_s[leaf])?;
                }
            }
            let mut elem_s = (!elem.is_null())
                .then(|| sift_pg_base::guard::opt_slice_mut(elem.cast::<Option<PgRef<'_, CSiftCell>>>(), ncols));
            if let Some(es) = elem_s.as_deref_mut() {
                es.fill(None);
            }
            if has_paths {
                if elem_s.is_none() && has_groups {
                    return Err(SiftError::invariant(format!(
                        "the row of table {relid} has lists of declared paths and no room for their elements"
                    )));
                }
                let vals_s = crate::guard::opt_slice(values, natts);
                let nulls_s = crate::guard::opt_slice(isnull, natts);
                op_dispatch::shred(&*store, row_cx.as_ref(), vals_s, nulls_s, cells_s, elem_s)?;
            }
            let key_s = crate::guard::opt_slice_mut(key, crate::abi::consts::SIFT_KEY_BYTES_MAX as usize);
            op_dispatch::row_key(&*store, cells_s, &*tid.cast(), key_s)
        });
    }
}
pub extern "C" fn sift_f2_kind_of_attribute(att: Option<&sift_abi::handles::FormDataPgAttribute>) -> c_int {
    run_store(None, SIFT_CELL_STR as i32, || {
        let pi = attr_pack_info(None, att, 0)?;
        if pi.is_num64 {
            Ok(SIFT_CELL_INT as i32)
        } else if pi.attbyval {
            Ok(if pi.atttypid == PG_FLOAT4OID || pi.atttypid == PG_FLOAT8OID {
                SIFT_CELL_F8 as i32
            } else {
                SIFT_CELL_INT as i32
            })
        } else {
            Ok(SIFT_CELL_STR as i32)
        }
    })
}
pub unsafe extern "C" fn sift_f2_leaf_is_path(s: *const CSiftF2Store, leaf: c_int) -> bool {
    leaf_is_path_impl(unsafe { s.as_ref().map(|x| x) }, leaf)
}
pub unsafe extern "C" fn sift_f2_path_key_leaves(s: *const CSiftF2Store) -> *mut bool {
    unsafe {
        run_store(None, ptr::null_mut(), || {
            let (ncols, path_def) = ((*s).ncols.max(0) as usize, (*s).path_def);
            let keys = sift_pg_base::pg::mem::alloc_typed_in::<bool>(ptr::null_mut(), ncols.max(1), true)?;
            for c in 0..ncols {
                if leaf_is_path_impl(s.as_ref().map(|x| x), c as i32) {
                    let op_has_key = op_dispatch::has_top_key(&*path_def.add(c))?;
                    keys.add(c).write(op_has_key);
                }
            }
            Ok(keys)
        })
    }
}
pub(crate) fn sift_f2_unnamed_path_ids(
    s: &CSiftF2Store,
) -> Result<sift_pg_base::pg::PgSlice<'_, CSiftPartColIdentity>, SiftError> {
    unsafe {
        let ids =
            sift_pg_base::pg::borrow::PgArray::from_raw(s.spec.col_ids.cast::<CSiftPartColIdentity>(), s.spec.ncol_ids);
        let dst = sift_pg_base::pg::mem::alloc_typed::<CSiftPartColIdentity>(ids.len(), false)?;
        for (c, mut id) in ids.iter().enumerate() {
            if leaf_is_path_impl(Some(s), c as i32) {
                id.attnum = 0;
                id.flags = 0;
                id.path_hash16 = 0;
            }
            dst.add(c).write(id);
        }
        sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(dst, ids.len()))
            .ok_or_else(crate::storage::common::oom_err)
    }
}
