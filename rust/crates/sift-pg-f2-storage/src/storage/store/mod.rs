mod filter;
pub mod jsonb;
pub(crate) mod jsonb_key;
pub mod op_dispatch;
pub(crate) mod op_dispatch_meta;
pub mod op_dispatch_scan;
pub(crate) mod op_spec;
pub mod ops_scope;
pub mod order_preagg;
pub(crate) mod pg;
pub mod scan;
pub(crate) mod scan_filter;
pub(crate) mod scan_part;
pub mod scan_rows;
pub(crate) mod scan_views;
pub mod types;
pub mod types_scan;

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_f2_part::store::ops::StoreCacheProbe;
use sift_f2_part::store::ops::StoreCacheSlot;
use sift_f2_part::store::ops::StoreCacheTable;
use sift_f2_part::store::ops::classify_pack_kind;
use sift_f2_part::store::state::StoreAttField;
use sift_f2_part::store::state::StoreXactLookup;
use sift_f2_part::store::state::StoreXactSlot;
use sift_f2_part::store::state::StoreXactTable;
use sift_f2_part::store::state::compute_att_sig;
use sift_f2_part::store::state::compute_idx_sig;
use sift_host::SiftError;

use crate::f2::storage::abi::structs::CSiftF2Store;
use crate::host::{sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact};
use sift_abi::ffi::CRelFileLocator;

use self::types::{
    CSiftCell, CSiftF2Packer, CSiftPartColIdentity, CStoreAttField, CStoreAttrPackInfo,
    PG_FLOAT4OID, PG_FLOAT8OID, PG_RELKIND_INDEX, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_F2_HOST_INDEX, pg_alloc, pg_alloc0, pg_free, run_store, sift_f2_rel_hash,
};
use crate::storage::store::pg::pg_close_rel;
use crate::storage::store::pg::pg_open_rel;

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

thread_local! {
    static STORE_CACHE: RefCell<StoreCacheTable> = RefCell::new(StoreCacheTable::new());
    static STORE_XACT: RefCell<StoreXactTable> = const { RefCell::new(StoreXactTable::new()) };
    static STORE_FAST: RefCell<StoreFastState> = RefCell::new(StoreFastState::default());
}

fn drop_slot_ctx(ctx: usize, tick: u64) {
    STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
    if ctx == 0 {
        return;
    }
    let used = sift_cache_used_in_xact(tick);
    let drop_ctx = if used {
        op_dispatch::adopt_in_xact
    } else {
        op_dispatch::delete_cache
    };
    let _ = drop_ctx(ctx as *mut sift_abi::HostMemCtx);
}

fn rel_locator_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

fn store_att_sig(rel: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    let info_natts = unsafe { types::sift_store_natts(rel) };
    let natts = info_natts.max(0) as usize;
    let mut cfields = vec![CStoreAttField::default(); natts.max(1)];
    unsafe { types::sift_store_attributes(rel, cfields.as_mut_ptr().cast()) };
    let fields: Vec<StoreAttField<'_>> = cfields[..natts]
        .iter()
        .map(|a| {
            let name = if a.name.is_null() {
                &[][..]
            } else {
                // SAFETY: `a.name` is a NUL-terminated PG attribute name.
                unsafe { CStr::from_ptr(a.name) }.to_bytes()
            };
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

fn store_idx_sig(rel: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    let (info_kind, info_primary, info_replica) = unsafe {
        let (mut pk, mut repl) = (0, 0);
        types::sift_store_index_keys(rel, &mut pk, &mut repl);
        (types::sift_store_kind(rel), pk, repl)
    };
    if info_kind == PG_RELKIND_INDEX {
        return Ok(0);
    }
    let (op_oids, op_count) = op_dispatch::indexes(rel)?;
    let oids_ptr = op_oids.cast::<u32>();
    let n = op_count.max(0) as usize;
    // SAFETY: `op_oids` was `palloc`ed with `n` `u32` OIDs.
    let sig = compute_idx_sig(
        false,
        unsafe { crate::guard::opt_slice(oids_ptr, n) },
        info_primary,
        info_replica,
    );
    pg_free(op_oids);
    Ok(sig)
}

fn verify_stale(
    rel: *mut sift_abi::HostRel,
    need_att: bool,
    need_idx: bool,
    att_sig: u64,
    idx_sig: u64,
) -> Result<(u64, u64, bool), SiftError> {
    let (ag, ig) = STORE_FAST.with(|f| {
        let b = f.borrow();
        (b.att_gen, b.idx_gen)
    });
    let stale = (need_att && store_att_sig(rel)? != att_sig)
        || (need_idx && store_idx_sig(rel)? != idx_sig);
    Ok((ag, ig, stale))
}

unsafe fn rel_hash_and_is_index(rel: *mut sift_abi::HostRel, s: &CSiftF2Store) -> (u32, bool) {
    // SAFETY: `s` and `s.host` are valid; `sift_f2_rel_hash` is pure.
    unsafe {
        (
            sift_f2_rel_hash(rel),
            (*s.host).host_kind == SIFT_F2_HOST_INDEX,
        )
    }
}

fn store_xact_find(
    rel: *mut sift_abi::HostRel,
    relid: u32,
) -> Result<*mut CSiftF2Store, SiftError> {
    let mut start = 0usize;
    while start < 8 {
        let (ag, ig) = STORE_FAST.with(|f| {
            let b = f.borrow();
            (b.att_gen, b.idx_gen)
        });
        let lookup = STORE_XACT.with(|t| t.borrow().find_from(relid, ag, ig, start));
        match lookup {
            StoreXactLookup::Miss => return Ok(ptr::null_mut()),
            StoreXactLookup::Hit(h) => return Ok(h as *mut CSiftF2Store),
            StoreXactLookup::NeedsVerify {
                slot,
                handle,
                need_att,
                need_idx,
                att_sig,
                idx_sig,
            } => {
                let (ag2, ig2, stale) = verify_stale(rel, need_att, need_idx, att_sig, idx_sig)?;
                let verified = STORE_XACT
                    .with(|t| t.borrow_mut().finish_verify(slot, handle, ag2, ig2, stale));
                if let Some(h) = verified {
                    return Ok(h as *mut CSiftF2Store);
                }
                start = slot + 1;
            }
        }
    }
    Ok(ptr::null_mut())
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

fn store_xact_keep(
    rel: *mut sift_abi::HostRel,
    relid: u32,
    s: *mut CSiftF2Store,
    ag: u64,
    ig: u64,
    asig: u64,
    isig: u64,
) -> Result<*mut CSiftF2Store, SiftError> {
    let subid = op_dispatch::touch_xact()?;
    ensure_registered_hook(
        |b| b.xact_hooked,
        |b| b.xact_hooked = true,
        op_dispatch::register_xact,
    )?;
    let (relhash, is_index) = unsafe { rel_hash_and_is_index(rel, &*(s)) };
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
            handle: s as usize,
        });
    });
    Ok(s)
}

/// Internal Rust entry for `sift_f2_store_open`.
pub fn store_open_impl(rel: *mut sift_abi::HostRel) -> Result<*mut CSiftF2Store, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut loc = CRelFileLocator::default();
        let info_oid = types::sift_store_locator(rel, (&raw mut loc).cast());
        let relid = info_oid;

        // Fast-path cache check preserving `beaa0feec8` cross-xact UAF fix.
        let fast_hit = STORE_FAST.with(|f| {
            let b = f.borrow();
            if b.fast_ptr != 0
                && b.fast_relid == relid
                && b.fast_ag == b.att_gen
                && b.fast_ig == b.idx_gen
            {
                let ptr_s = b.fast_ptr as *mut CSiftF2Store;
                let same_loc = rel_locator_eq((*ptr_s).locator, loc);
                if same_loc {
                    return Some((ptr_s, b.fast_tick));
                }
            }
            None
        });
        if let Some((ptr_s, fast_tick)) = fast_hit {
            if sift_cache_used_in_xact(fast_tick) {
                return Ok(ptr_s);
            }
            let tick = sift_cache_tick();
            let h = STORE_CACHE.with(|c| c.borrow_mut().touch(relid, tick));
            if h == ptr_s as usize {
                STORE_FAST.with(|f| f.borrow_mut().fast_tick = tick);
                return Ok(ptr_s);
            }
            STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
        }

        op_dispatch::attach_recycled()?;

        ensure_registered_hook(
            |b| b.cache_registered,
            |b| b.cache_registered = true,
            op_dispatch::register_cache,
        )?;

        let (ag_cur, ig_cur) = STORE_FAST.with(|f| {
            let b = f.borrow();
            (b.att_gen, b.idx_gen)
        });
        let probe = STORE_CACHE.with(|c| c.borrow().probe(relid, ag_cur, ig_cur));
        let mut hit = false;
        match probe {
            StoreCacheProbe::Miss => {}
            StoreCacheProbe::Hit(_) => hit = true,
            StoreCacheProbe::NeedsVerify {
                need_att,
                need_idx,
                att_sig,
                idx_sig,
            } => {
                let (ag2, ig2, stale) = verify_stale(rel, need_att, need_idx, att_sig, idx_sig)?;
                let (still_present, dropped) = STORE_CACHE.with(|c| {
                    let mut tbl = c.borrow_mut();
                    if stale {
                        (false, tbl.remove(relid))
                    } else {
                        (tbl.update_gens(relid, ag2, ig2), None)
                    }
                });
                if let Some(d) = dropped {
                    drop_slot_ctx(d.ctx, d.tick);
                }
                hit = still_present;
            }
        }
        if hit {
            let tick = sift_cache_tick();
            let h = STORE_CACHE.with(|c| c.borrow_mut().touch(relid, tick));
            STORE_FAST.with(|f| {
                let mut b = f.borrow_mut();
                b.fast_relid = relid;
                b.fast_ag = b.att_gen;
                b.fast_ig = b.idx_gen;
                b.fast_tick = tick;
                b.fast_ptr = h;
            });
            return Ok(h as *mut CSiftF2Store);
        }

        let xs = store_xact_find(rel, relid)?;
        if !xs.is_null() {
            return Ok(xs);
        }

        let (ag, ig, asig, isig, s) = loop {
            let i1_generation = types::sift_store_invalidations();
            let seen = i1_generation;
            let (ag, ig) = STORE_FAST.with(|f| {
                let b = f.borrow();
                (b.att_gen, b.idx_gen)
            });
            let asig = store_att_sig(rel)?;
            let isig = store_idx_sig(rel)?;
            let bld_store = op_dispatch::build(rel)?;
            let s = bld_store.cast::<CSiftF2Store>();
            let i2_generation = types::sift_store_invalidations();
            if seen == i2_generation {
                break (ag, ig, asig, isig, s);
            }
            let cx = (*s).cx.cast::<c_void>();
            op_dispatch::delete_cache(cx.cast())?;
        };

        let cx = (*s).cx.cast::<c_void>();
        let limit = sift_cache_limit_bytes();
        let sz = op_dispatch::cache_bytes(cx);
        let has_room = if limit == 0 || sz > limit {
            false
        } else {
            op_dispatch::cache_room(sz)?
        };
        if !has_room {
            op_dispatch::adopt_in_xact(cx.cast())?;
            return store_xact_keep(rel, relid, s, ag, ig, asig, isig);
        }
        op_dispatch::adopt_cache(cx.cast())?;
        let tick = sift_cache_tick();
        let (relhash, is_index) = rel_hash_and_is_index(rel, &*(s));
        STORE_CACHE.with(|c| {
            c.borrow_mut().insert(StoreCacheSlot {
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
            let dropped = STORE_CACHE.with(|c| c.borrow_mut().remove_if_handle(relid, s as usize));
            if let Some(d) = dropped {
                drop_slot_ctx(d.ctx, d.tick);
            }
            return store_xact_keep(rel, relid, s, ag, ig, asig, isig);
        }
        STORE_FAST.with(|f| {
            let mut b = f.borrow_mut();
            b.fast_relid = relid;
            b.fast_ag = ag;
            b.fast_ig = ig;
            b.fast_tick = tick;
            b.fast_ptr = s as usize;
        });
        Ok(s)
    }
}

/// Internal Rust entry for `sift_f2_store_from_oid`.
pub(crate) fn store_from_oid_impl(relid: u32) -> Result<*mut CSiftF2Store, SiftError> {
    let rel = pg_open_rel(relid)?;
    let res = store_open_impl(rel.cast());
    pg_close_rel(rel.cast(), false);
    res
}

/// Internal Rust entry for `sift_f2_leaf_is_path`.
#[inline]
pub(crate) fn leaf_is_path_impl(s: *const CSiftF2Store, leaf: c_int) -> bool {
    if s.is_null() || leaf < 0 {
        return false;
    }
    // SAFETY: `s` is a valid `SiftF2Store`; `path_def` holds `ncols` entries when non-null.
    unsafe {
        let st = &*s;
        !st.path_def.is_null() && !(*st.path_def.add(leaf as usize)).path.is_null()
    }
}

fn attr_pack_info(
    rel: *mut sift_abi::HostRel,
    att: *mut c_void,
    att_idx: c_int,
) -> Result<CStoreAttrPackInfo, SiftError> {
    let mut pi = CStoreAttrPackInfo::default();
    op_dispatch::pack_info(rel, att, att_idx, (&raw mut pi).cast())?;
    Ok(pi)
}

fn pack_kind_of(headerless: bool, pi: &CStoreAttrPackInfo) -> c_int {
    c_int::from(classify_pack_kind(
        pi.is_num64,
        headerless,
        pi.is_bare_bytes,
        pi.atttypid,
        pi.attbyval,
        pi.attlen,
    ) as u8)
}

fn pack_cell_raw(
    k: &CSiftF2Packer,
    d: u64,
    row_cx: *mut sift_abi::HostMemCtx,
    spill: bool,
    c: *mut CSiftCell,
) -> Result<(), SiftError> {
    op_dispatch::pack(row_cx.cast(), c.cast(), k.kind, k.scale, k.len, d, spill)
}

fn packers_build(rel: *mut sift_abi::HostRel, store: *mut CSiftF2Store) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (cx, natts, headerless, att_first, relid) = {
            let st = &*store;
            (
                st.cx.cast::<c_void>(),
                st.natts,
                st.headerless,
                st.att_first,
                st.relid,
            )
        };
        let cap = natts.max(1) as usize;
        let k_ptr = pg_alloc(cx.cast(), size_of::<CSiftF2Packer>() * cap)?.cast::<CSiftF2Packer>();
        let mut n = 0usize;
        for a in 1..=natts {
            let leaf = *att_first.add(a as usize);
            if leaf < 0 {
                continue;
            }
            let pi = attr_pack_info(rel, ptr::null_mut(), a - 1)?;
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

        (*store).packers = k_ptr.cast();
        (*store).npackers = n as c_int;

        op_dispatch::resync_cache(cx.cast())?;
        let cmt_committed = op_dispatch::commit_cache()?;
        if !cmt_committed {
            let dropped =
                STORE_CACHE.with(|c| c.borrow_mut().remove_if_handle(relid, store as usize));
            if let Some(d) = dropped {
                drop_slot_ctx(d.ctx, d.tick);
            }
        }
        Ok(())
    }
}

// ---- PG hook & syscache callbacks exported to `f2_store_pg.c` ----

/// # Safety
/// Called from PG RELOID syscache invalidation callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_store_invalidate(hashvalue: u32) {
    STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
    STORE_XACT.with(|t| t.borrow_mut().invalidate(hashvalue));
    let removed = STORE_CACHE.with(|c| c.borrow_mut().invalidate(hashvalue));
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
        t.borrow_mut()
            .on_subxact_end(is_commit, my_subid, parent_subid);
    });
}

/// # Safety
/// Called from PG `SiftCacheKind.oldest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_store_oldest(_ctx: *mut c_void) -> u64 {
    let old = STORE_CACHE.with(|c| c.borrow().oldest());
    match old {
        Some(s) if !sift_cache_used_in_xact(s.tick) => s.tick,
        _ => u64::MAX,
    }
}

/// # Safety
/// Called from PG `SiftCacheKind.evict_one`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_store_evict_one(_ctx: *mut c_void) -> bool {
    let old = STORE_CACHE.with(|c| c.borrow().oldest());
    let Some(s) = old else { return false };
    if sift_cache_used_in_xact(s.tick) {
        return false;
    }
    let dropped = STORE_CACHE.with(|c| c.borrow_mut().remove(s.relid));
    let Some(d) = dropped else { return false };
    drop_slot_ctx(d.ctx, d.tick);
    true
}

/// # Safety
/// Called from PG ATTNUM syscache callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_store_att_bump(_a: usize, _c: c_int, _h: u32) {
    STORE_FAST.with(|f| {
        let mut b = f.borrow_mut();
        b.att_gen = b.att_gen.wrapping_add(1);
    });
}

/// # Safety
/// Called from PG INDEXRELID syscache callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_store_idx_bump(_a: usize, _c: c_int, _h: u32) {
    STORE_FAST.with(|f| {
        let mut b = f.borrow_mut();
        b.idx_gen = b.idx_gen.wrapping_add(1);
    });
}

// ---- Public `store.h` C-ABI exports ----

/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_open(rel: *mut sift_abi::HostRel) -> *mut CSiftF2Store {
    run_store(rel, ptr::null_mut(), || store_open_impl(rel))
}

/// # Safety
/// `rel` must be a valid PG `Relation`.
pub unsafe extern "C" fn sift_table_scope_option(rel: *mut sift_abi::HostRel) -> *const c_char {
    run_store(rel, ptr::null(), || {
        let s = store_open_impl(rel)?;
        // SAFETY: `store_open_impl` returns a valid `SiftF2Store`.
        Ok(unsafe { (*s).opts.scope })
    })
}

/// # Safety
/// Called from PG backend with valid OID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rel_invalidate(relid: u32) {
    run_store(ptr::null_mut(), (), || op_dispatch::invalidate(relid));
}

pub fn sift_f2_store_cached(relid: u32) -> *mut CSiftF2Store {
    STORE_CACHE.with(|c| c.borrow().cached_handle(relid) as *mut CSiftF2Store)
}

/// # Safety
/// Opens `relid` under AccessShareLock, builds/fetches its store, and closes with NoLock.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_from_oid(relid: u32) -> *mut CSiftF2Store {
    run_store(ptr::null_mut(), ptr::null_mut(), || {
        store_from_oid_impl(relid)
    })
}

/// # Safety
/// `store`, `att`, `row_cx`, `c` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_cell_of_datum(
    store: *const CSiftF2Store,
    att: *mut c_void,
    d: u64,
    row_cx: *mut sift_abi::HostMemCtx,
    spill: bool,
    c: *mut CSiftCell,
) {
    run_store(ptr::null_mut(), (), || {
        // SAFETY: `store` is valid.
        let headerless = unsafe { (*store).headerless };
        let pi = attr_pack_info(ptr::null_mut(), att, 0)?;
        let pk = CSiftF2Packer {
            kind: pack_kind_of(headerless, &pi),
            scale: pi.scale,
            _pad0: 0,
            len: pi.attlen,
            attr: 0,
            leaf: 0,
        };
        pack_cell_raw(&pk, d, row_cx, spill, c)
    });
}

/// # Safety
/// All row packing pointers must match the relation's descriptor and store schema.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2_store_pack_row(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    row_cx: *mut sift_abi::HostMemCtx,
    tid: *const c_void,
    values: *const u64,
    isnull: *const bool,
    spill_wide_blobs: bool,
    cells: *mut CSiftCell,
    elem: *mut *mut CSiftCell,
    key: *mut u8,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        run_store(rel, (), || {
            let host_kind = (*(*store).host).host_kind;
            if host_kind == SIFT_F2_HOST_INDEX {
                return crate::f2::storage::compact::runner::pg_try::pg_try(move || {
                    types::sift_store_row(
                        rel,
                        store,
                        row_cx.cast(),
                        tid,
                        values,
                        isnull,
                        cells.cast(),
                        elem.cast(),
                        key,
                    )
                });
            }
            if (*store).packers.is_null() {
                packers_build(rel, store)?;
            }
            let (ncols, packers_ptr, npackers, has_paths, has_groups, relid) = {
                let st = &*store;
                (
                    st.ncols.max(0) as usize,
                    st.packers.cast::<CSiftF2Packer>(),
                    st.npackers.max(0) as usize,
                    !st.paths.is_null(),
                    st.has_groups,
                    st.relid,
                )
            };
            ptr::write_bytes(cells, 0, ncols);
            let packers = crate::guard::opt_slice(packers_ptr, npackers);
            for pk in packers {
                let attr = pk.attr as usize;
                let leaf = pk.leaf as usize;

                if *isnull.add(attr) {
                    (*cells.add(leaf)).isnull = true;
                } else {
                    pack_cell_raw(
                        pk,
                        *values.add(attr),
                        row_cx,
                        spill_wide_blobs,
                        cells.add(leaf),
                    )?;
                }
            }
            if !elem.is_null() {
                ptr::write_bytes(elem, 0, ncols);
            }
            if has_paths {
                if elem.is_null() && has_groups {
                    return Err(SiftError::invariant(format!(
                        "the row of table {relid} has lists of declared paths and no room for their elements"
                    )));
                }
                op_dispatch::shred(
                    store,
                    row_cx.cast(),
                    values.cast_mut().cast(),
                    isnull.cast_mut().cast(),
                    cells.cast(),
                    elem.cast(),
                )?;
            }
            op_dispatch::row_key(store, cells.cast(), tid.cast_mut(), key.cast())
        });
    }
}

/// # Safety
/// `att` must be a valid `Form_pg_attribute`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kind_of_attribute(att: *mut c_void) -> c_int {
    run_store(ptr::null_mut(), SIFT_CELL_STR as c_int, || {
        let pi = attr_pack_info(ptr::null_mut(), att, 0)?;
        if pi.is_num64 {
            Ok(SIFT_CELL_INT as c_int)
        } else if pi.attbyval {
            Ok(
                if pi.atttypid == PG_FLOAT4OID || pi.atttypid == PG_FLOAT8OID {
                    SIFT_CELL_F8 as c_int
                } else {
                    SIFT_CELL_INT as c_int
                },
            )
        } else {
            Ok(SIFT_CELL_STR as c_int)
        }
    })
}

/// # Safety
/// `s` must be a valid `SiftF2Store`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_leaf_is_path(s: *const CSiftF2Store, leaf: c_int) -> bool {
    leaf_is_path_impl(s, leaf)
}

/// # Safety
/// `s` must be a valid `SiftF2Store`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_path_key_leaves(s: *const CSiftF2Store) -> *mut bool {
    run_store(ptr::null_mut(), ptr::null_mut(), || {
        // SAFETY: `s` is valid.
        let (ncols, path_def) = unsafe { ((*s).ncols.max(0) as usize, (*s).path_def) };
        let keys = pg_alloc0(ptr::null_mut(), ncols.max(1))?.cast::<bool>();
        for c in 0..ncols {
            if leaf_is_path_impl(s, c as c_int) {
                let op_has_key = op_dispatch::has_top_key(unsafe { path_def.add(c) }.cast())?;
                // SAFETY: `keys` holds `ncols` writable bools.
                unsafe { keys.add(c).write(op_has_key) };
            }
        }
        Ok(keys)
    })
}

/// # Safety
/// `s` must be a valid `SiftF2Store`.
pub(crate) unsafe fn sift_f2_unnamed_path_ids(
    s: *const CSiftF2Store,
) -> *const CSiftPartColIdentity {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        run_store(ptr::null_mut(), ptr::null(), || {
            let (ncol_ids, src) = (
                (*s).spec.ncol_ids.max(0) as usize,
                (*s).spec.col_ids.cast::<CSiftPartColIdentity>(),
            );
            let bytes = ncol_ids * size_of::<CSiftPartColIdentity>();
            let dst = pg_alloc(ptr::null_mut(), bytes)?.cast::<CSiftPartColIdentity>();
            if ncol_ids > 0 && !src.is_null() {
                ptr::copy_nonoverlapping(src, dst, ncol_ids);
            }
            for c in 0..ncol_ids {
                if leaf_is_path_impl(s, c as c_int) {
                    let cur = *dst.add(c);
                    dst.add(c).write(CSiftPartColIdentity {
                        attnum: 0,
                        phys_kind: cur.phys_kind,
                        phys_hint: cur.phys_hint,
                        phys_scale: cur.phys_scale,
                        flags: 0,
                        path_hash16: 0,
                    });
                }
            }
            Ok(dst.cast_const())
        })
    }
}
