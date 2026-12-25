//! Format 2.0 store descriptor cache, xact cache, and row/datum packing.
//!
//! Preserves the `beaa0feec8` cross-xact UAF fix in `sift_f2_store_open`
//! (`store_fast_ptr` + `store_fast_tick` + `RelFileLocator` match + touch on new xact).

pub(crate) mod jsonb;
pub(crate) mod jsonb_key;
pub(crate) mod op_dispatch;
pub(crate) mod op_dispatch_meta;
pub(crate) mod op_dispatch_scan;
pub(crate) mod op_spec;
pub(crate) mod ops_ext;
pub(crate) mod ops_scope;
pub(crate) mod pg_ops;
pub(crate) mod scan;
pub(crate) mod scan_filter;
pub(crate) mod scan_part;
pub(crate) mod scan_rows;
pub(crate) mod scan_views;
pub(crate) mod types;
pub(crate) mod types_scan;

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_f2_part::store_ops::{
    StoreCacheProbe, StoreCacheSlot, StoreCacheTable, classify_pack_kind,
};
use sift_f2_part::store_state::{
    StoreAttField, StoreXactLookup, StoreXactSlot, StoreXactTable, compute_att_sig, compute_idx_sig,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::r3_core_ffi::cachebudget_evict::{
    sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact,
};
use sift_abi::ffi::CRelFileLocator;

use self::pg_ops::{pg_close_rel, pg_open_rel};
use self::types::{
    CSiftCell, CSiftF2Packer, CSiftPartColIdentity, CStoreAttField, CStoreAttrPackInfo, CStorePgOp,
    PG_FLOAT4OID, PG_FLOAT8OID, PG_RELKIND_INDEX, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_F2_HOST_INDEX, pg_alloc, pg_alloc0, pg_free, run_store, sift_f2_rel_hash, store_op,
};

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
    let mut op = CStorePgOp {
        n0: if used { 0 } else { 1 },
        p0: ctx as *mut c_void,
        ..Default::default()
    };
    let _ = store_op(6, &mut op);
}

fn rel_locator_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

fn store_att_sig(rel: *mut c_void) -> Result<u64, SiftError> {
    let mut info = CStorePgOp {
        p0: rel,
        ..Default::default()
    };
    store_op(2, &mut info)?;
    let natts = info.n0.max(0) as usize;
    let mut cfields = vec![CStoreAttField::default(); natts.max(1)];
    let mut op = CStorePgOp {
        p0: rel,
        p1: cfields.as_mut_ptr().cast(),
        ..Default::default()
    };
    store_op(3, &mut op)?;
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

fn store_idx_sig(rel: *mut c_void) -> Result<u64, SiftError> {
    let mut info = CStorePgOp {
        p0: rel,
        ..Default::default()
    };
    store_op(2, &mut info)?;
    if info.u1 == PG_RELKIND_INDEX {
        return Ok(0);
    }
    let mut op = CStorePgOp {
        p0: rel,
        ..Default::default()
    };
    store_op(4, &mut op)?;
    let oids_ptr = op.p1.cast::<u32>();
    let n = op.n0.max(0) as usize;
    // SAFETY: `op.p1` was `palloc`ed with `n` `u32` OIDs.
    let sig = compute_idx_sig(
        false,
        unsafe { crate::guard::opt_slice(oids_ptr, n) },
        info.n1 as u32,
        info.n2 as u32,
    );
    pg_free(op.p1);
    Ok(sig)
}

fn verify_stale(
    rel: *mut c_void,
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

unsafe fn rel_hash_and_is_index(rel: *mut c_void, s: *const CSiftF2Store) -> (u32, bool) {
    // SAFETY: `s` and `(*s).host` are valid; `sift_f2_rel_hash` is pure.
    unsafe {
        (
            sift_f2_rel_hash(rel),
            (*(*s).host).host_kind == SIFT_F2_HOST_INDEX,
        )
    }
}

fn store_xact_find(rel: *mut c_void, relid: u32) -> Result<*mut CSiftF2Store, SiftError> {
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
    op_n0: c_int,
) -> Result<(), SiftError> {
    if STORE_FAST.with(|f| !check(&f.borrow())) {
        let mut op = CStorePgOp {
            n0: op_n0,
            ..Default::default()
        };
        store_op(6, &mut op)?;
        STORE_FAST.with(|f| set(&mut f.borrow_mut()));
    }
    Ok(())
}

fn store_xact_keep(
    rel: *mut c_void,
    relid: u32,
    s: *mut CSiftF2Store,
    ag: u64,
    ig: u64,
    asig: u64,
    isig: u64,
) -> Result<*mut CSiftF2Store, SiftError> {
    let mut touch = CStorePgOp {
        n0: 8,
        ..Default::default()
    };
    store_op(6, &mut touch)?;
    let subid = touch.u0 as u32;
    ensure_registered_hook(|b| b.xact_hooked, |b| b.xact_hooked = true, 11)?;
    let (relhash, is_index) = unsafe { rel_hash_and_is_index(rel, s) };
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
pub(crate) fn store_open_impl(rel: *mut c_void) -> Result<*mut CSiftF2Store, SiftError> {
    let mut loc = CRelFileLocator::default();
    let mut info = CStorePgOp {
        p0: rel,
        p1: (&raw mut loc).cast(),
        ..Default::default()
    };
    store_op(2, &mut info)?;
    let relid = info.u0 as u32;

    // Fast-path cache check preserving `beaa0feec8` cross-xact UAF fix.
    let fast_hit = STORE_FAST.with(|f| {
        let b = f.borrow();
        if b.fast_ptr != 0
            && b.fast_relid == relid
            && b.fast_ag == b.att_gen
            && b.fast_ig == b.idx_gen
        {
            // SAFETY: `fast_ptr` is invalidated on every cache eviction/invalidation.
            let ptr_s = b.fast_ptr as *mut CSiftF2Store;
            let same_loc = rel_locator_eq(unsafe { (*ptr_s).locator }, loc);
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

    let mut attach = CStorePgOp {
        n0: 7,
        ..Default::default()
    };
    store_op(6, &mut attach)?;

    ensure_registered_hook(|b| b.cache_registered, |b| b.cache_registered = true, 10)?;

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
        let mut i1 = CStorePgOp {
            ..Default::default()
        };
        store_op(2, &mut i1)?;
        let seen = i1.i0;
        let (ag, ig) = STORE_FAST.with(|f| {
            let b = f.borrow();
            (b.att_gen, b.idx_gen)
        });
        let asig = store_att_sig(rel)?;
        let isig = store_idx_sig(rel)?;
        let mut bld = CStorePgOp {
            p0: rel,
            ..Default::default()
        };
        store_op(5, &mut bld)?;
        let s = bld.p1.cast::<CSiftF2Store>();
        let mut i2 = CStorePgOp {
            ..Default::default()
        };
        store_op(2, &mut i2)?;
        if seen == i2.i0 {
            break (ag, ig, asig, isig, s);
        }
        // SAFETY: `s` was just built by op 5 with valid `cx`.
        let cx = unsafe { (*s).cx.cast::<c_void>() };
        let mut del = CStorePgOp {
            n0: 1,
            p0: cx,
            ..Default::default()
        };
        store_op(6, &mut del)?;
    };

    // SAFETY: `s` is valid and populated by `store_build`.
    let cx = unsafe { (*s).cx.cast::<c_void>() };
    let limit = sift_cache_limit_bytes();
    let mut mem_op = CStorePgOp {
        n0: 6,
        p0: cx,
        ..Default::default()
    };
    store_op(6, &mut mem_op)?;
    let sz = mem_op.u0 as usize;
    let has_room = if limit == 0 || sz > limit {
        false
    } else {
        let mut rm = CStorePgOp {
            n0: 3,
            u0: sz as u64,
            ..Default::default()
        };
        store_op(6, &mut rm)?;
        rm.b0
    };
    if !has_room {
        let mut ad = CStorePgOp {
            n0: 0,
            p0: cx,
            ..Default::default()
        };
        store_op(6, &mut ad)?;
        return store_xact_keep(rel, relid, s, ag, ig, asig, isig);
    }
    let mut ad = CStorePgOp {
        n0: 2,
        p0: cx,
        ..Default::default()
    };
    store_op(6, &mut ad)?;
    let tick = sift_cache_tick();
    let (relhash, is_index) = unsafe { rel_hash_and_is_index(rel, s) };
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
    let mut cmt = CStorePgOp {
        n0: 4,
        ..Default::default()
    };
    store_op(6, &mut cmt)?;
    if !cmt.b0 {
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

/// Internal Rust entry for `sift_f2_store_from_oid`.
pub(crate) fn store_from_oid_impl(relid: u32) -> Result<*mut CSiftF2Store, SiftError> {
    let rel = pg_open_rel(relid, 0)?;
    let res = store_open_impl(rel);
    pg_close_rel(rel, 0);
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
    rel: *mut c_void,
    att: *mut c_void,
    att_idx: c_int,
) -> Result<CStoreAttrPackInfo, SiftError> {
    let mut pi = CStoreAttrPackInfo::default();
    let mut op = CStorePgOp {
        n0: 1,
        p0: rel,
        p1: att,
        p2: (&raw mut pi).cast(),
        n1: att_idx,
        ..Default::default()
    };
    store_op(8, &mut op)?;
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
    row_cx: *mut c_void,
    spill: bool,
    c: *mut CSiftCell,
) -> Result<(), SiftError> {
    let mut op = CStorePgOp {
        n0: 0,
        n1: k.kind,
        n2: c_int::from(k.scale),
        i0: i64::from(k.len),
        u0: d,
        p0: row_cx,
        p1: c.cast(),
        b0: spill,
        ..Default::default()
    };
    store_op(8, &mut op)
}

fn packers_build(rel: *mut c_void, store: *mut CSiftF2Store) -> Result<(), SiftError> {
    // SAFETY: `store` is a valid `SiftF2Store`.
    let (cx, natts, headerless, att_first, relid) = unsafe {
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
    let k_ptr = pg_alloc(cx, size_of::<CSiftF2Packer>() * cap)?.cast::<CSiftF2Packer>();
    let mut n = 0usize;
    for a in 1..=natts {
        // SAFETY: `att_first` holds `natts + 1` entries.
        let leaf = unsafe { *att_first.add(a as usize) };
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
        // SAFETY: `n < cap`.
        unsafe { k_ptr.add(n).write(pk) };
        n += 1;
    }
    // SAFETY: `store` is valid writable `SiftF2Store`.
    unsafe {
        (*store).packers = k_ptr.cast();
        (*store).npackers = n as c_int;
    }
    let mut rs = CStorePgOp {
        n0: 5,
        p0: cx,
        ..Default::default()
    };
    store_op(6, &mut rs)?;
    let mut cmt = CStorePgOp {
        n0: 4,
        ..Default::default()
    };
    store_op(6, &mut cmt)?;
    if !cmt.b0 {
        let dropped = STORE_CACHE.with(|c| c.borrow_mut().remove_if_handle(relid, store as usize));
        if let Some(d) = dropped {
            drop_slot_ctx(d.ctx, d.tick);
        }
    }
    Ok(())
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

/// # Safety
/// Called from PG xact-end callback.
pub(crate) unsafe fn sift_rs_store_xact_end() {
    STORE_FAST.with(|f| f.borrow_mut().fast_ptr = 0);
    STORE_XACT.with(|t| t.borrow_mut().clear());
}

/// # Safety
/// Called from PG subxact-end callback.
pub(crate) unsafe fn sift_rs_store_subxact_end(is_commit: bool, my_subid: u32, parent_subid: u32) {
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
pub unsafe extern "C" fn sift_f2_store_open(rel: *mut c_void) -> *mut CSiftF2Store {
    run_store(rel, ptr::null_mut(), || store_open_impl(rel))
}

/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_scope_option(rel: *mut c_void) -> *const c_char {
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
    run_store(ptr::null_mut(), (), || {
        let mut op = CStorePgOp {
            n0: 9,
            u0: u64::from(relid),
            ..Default::default()
        };
        store_op(6, &mut op)
    });
}

/// # Safety
/// Pure lookup of cached `SiftF2Store` by OID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_cached(relid: u32) -> *mut CSiftF2Store {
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
    row_cx: *mut c_void,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_pack_row(
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    row_cx: *mut c_void,
    tid: *const c_void,
    values: *const u64,
    isnull: *const bool,
    spill_wide_blobs: bool,
    cells: *mut CSiftCell,
    elem: *mut *mut CSiftCell,
    key: *mut u8,
) {
    run_store(rel, (), || {
        // SAFETY: `store` and `(*store).host` are valid.
        let host_kind = unsafe { (*(*store).host).host_kind };
        if host_kind == SIFT_F2_HOST_INDEX {
            let mut args: [*mut c_void; 7] = [
                row_cx,
                tid.cast_mut(),
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                cells.cast(),
                elem.cast(),
                key.cast(),
            ];
            let mut op = CStorePgOp {
                n0: 2,
                p0: rel,
                p1: store.cast(),
                p2: args.as_mut_ptr().cast(),
                ..Default::default()
            };
            return store_op(8, &mut op);
        }
        // SAFETY: `store` is valid; check whether packers are initialized.
        if unsafe { (*store).packers.is_null() } {
            packers_build(rel, store)?;
        }
        // SAFETY: `store` has valid `ncols`, `packers`, `npackers`, `paths`, `has_groups`.
        let (ncols, packers_ptr, npackers, has_paths, has_groups, relid) = unsafe {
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
        // SAFETY: `cells` holds `ncols` writable `CSiftCell` entries.
        unsafe { ptr::write_bytes(cells, 0, ncols) };
        // SAFETY: `packers_ptr` holds `npackers` entries.
        let packers = unsafe { crate::guard::opt_slice(packers_ptr, npackers) };
        for pk in packers {
            let attr = pk.attr as usize;
            let leaf = pk.leaf as usize;
            // SAFETY: `isnull`, `values`, and `cells` cover all attribute/leaf indices.
            unsafe {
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
        }
        if !elem.is_null() {
            // SAFETY: `elem` holds `ncols` writable pointers.
            unsafe { ptr::write_bytes(elem, 0, ncols) };
        }
        if has_paths {
            if elem.is_null() && has_groups {
                return Err(SiftError::invariant(format!(
                    "the row of table {relid} has lists of declared paths and no room for their elements"
                )));
            }
            let mut op = CStorePgOp {
                n0: 3,
                p0: store.cast(),
                p1: row_cx,
                p2: values.cast_mut().cast(),
                p3: isnull.cast_mut().cast(),
                p4: cells.cast(),
                p5: elem.cast(),
                ..Default::default()
            };
            store_op(8, &mut op)?;
        }
        let mut rk = CStorePgOp {
            n0: 4,
            p0: store.cast(),
            p1: cells.cast(),
            p2: tid.cast_mut(),
            p3: key.cast(),
            ..Default::default()
        };
        store_op(8, &mut rk)
    });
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
                let mut op = CStorePgOp {
                    n0: 5,
                    // SAFETY: `path_def` holds `ncols` entries when `leaf_is_path_impl` is true.
                    p0: unsafe { path_def.add(c) }.cast(),
                    ..Default::default()
                };
                store_op(8, &mut op)?;
                // SAFETY: `keys` holds `ncols` writable bools.
                unsafe { keys.add(c).write(op.b0) };
            }
        }
        Ok(keys)
    })
}

/// # Safety
/// `s` must be a valid `SiftF2Store`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unnamed_path_ids(
    s: *const CSiftF2Store,
) -> *const CSiftPartColIdentity {
    run_store(ptr::null_mut(), ptr::null(), || {
        // SAFETY: `s` is valid.
        let (ncol_ids, src) = unsafe {
            (
                (*s).spec.ncol_ids.max(0) as usize,
                (*s).spec.col_ids.cast::<CSiftPartColIdentity>(),
            )
        };
        let bytes = ncol_ids * size_of::<CSiftPartColIdentity>();
        let dst = pg_alloc(ptr::null_mut(), bytes)?.cast::<CSiftPartColIdentity>();
        if ncol_ids > 0 && !src.is_null() {
            // SAFETY: `src` and `dst` cover `ncol_ids` elements.
            unsafe { ptr::copy_nonoverlapping(src, dst, ncol_ids) };
        }
        for c in 0..ncol_ids {
            if leaf_is_path_impl(s, c as c_int) {
                // SAFETY: `c < ncol_ids`.
                unsafe {
                    let cur = *dst.add(c);
                    dst.add(c).write(CSiftPartColIdentity {
                        attno: 0,
                        phys_kind: cur.phys_kind,
                        phys_hint: cur.phys_hint,
                        phys_scale: cur.phys_scale,
                        _pad: [0; 3],
                    });
                }
            }
        }
        Ok(dst.cast_const())
    })
}
