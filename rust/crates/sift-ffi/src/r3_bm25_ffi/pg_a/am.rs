//! PostgreSQL `IndexAmRoutine` scan orchestration (`bm25_am.c` cutover).

use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::bm25_engine::SiftQuery;
use crate::guard::host_try;
use crate::r3_bm25_ffi::eval_abi::CSiftPageMatch;
use crate::r3_bm25_ffi::pg_a::host_a::{
    Bm25aIndexInfo, Bm25aScanKey, bm25a_am_bitmap_setup_try, bm25a_am_bitmap_teardown,
    bm25a_am_build_query_try, bm25a_am_iter_begin_try, bm25a_am_iter_end, bm25a_am_iter_next_try,
    bm25a_am_scan_alloc_try, bm25a_am_scan_copy_keys, bm25a_am_scan_get_key, bm25a_am_scan_meta,
    bm25a_am_scan_opaque, bm25a_am_scan_set_tid, bm25a_am_tbm_add_page_try,
    bm25a_am_tbm_add_tuples_try, bm25a_index_info, bm25a_mcxt_create_try, bm25a_mcxt_current,
    bm25a_mcxt_delete_try, bm25a_mcxt_reset_try, bm25a_now_us, bm25a_rs_own_try,
    bm25a_rs_owned_drop, bm25a_table_close, bm25a_table_open_try, bm25a_vis_nblocks_try,
};
use crate::r3_bm25_ffi::pg_a::{pg_call, pg_ereport, unpack_tid, with_mcxt};

const SIFT_STRATEGY_MATCH: u16 = 1;
const ERR_FEATURE_NOT_SUPPORTED: c_int = 1;

struct AmScanState {
    cxt: *mut c_void,
    own_slot: *mut c_void,
    twins: Vec<u64>,
    next: usize,
    probed: bool,
}

unsafe extern "C" fn drop_am_scan_state(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw(Box<AmScanState>)`.
        drop(unsafe { Box::from_raw(p.cast::<AmScanState>()) });
    }
}

fn am_beginscan_impl(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `bm25a_mcxt_current` returns the active PG `MemoryContext`.
    let parent_cx = unsafe { bm25a_mcxt_current() };
    let mut cxt = core::ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_mcxt_create_try(parent_cx, c"sift scan".as_ptr(), true, &mut cxt, eb)
    })?;
    let raw = Box::into_raw(Box::new(AmScanState {
        cxt,
        own_slot: core::ptr::null_mut(),
        twins: Vec::new(),
        next: 0,
        probed: false,
    }));
    let mut slot = core::ptr::null_mut();
    if let Err(e) = host_try(|eb| unsafe {
        bm25a_rs_own_try(
            parent_cx,
            raw.cast::<c_void>(),
            drop_am_scan_state,
            &mut slot,
            eb,
        )
    }) {
        drop(unsafe { Box::from_raw(raw) });
        let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(cxt, eb) });
        return Err(e);
    }
    // SAFETY: `raw` is live and uniquely owned here.
    unsafe { (*raw).own_slot = slot };
    let mut scan = core::ptr::null_mut();
    if let Err(e) = host_try(|eb| unsafe {
        bm25a_am_scan_alloc_try(index, nkeys, norderbys, raw.cast::<c_void>(), &mut scan, eb)
    }) {
        unsafe { bm25a_rs_owned_drop(slot) };
        let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(cxt, eb) });
        return Err(e);
    }
    Ok(scan)
}

fn am_rescan_impl(scan: *mut c_void, keys: *const c_void) -> Result<(), SiftError> {
    // SAFETY: `scan->opaque` holds `AmScanState *` allocated by `am_beginscan_impl`.
    let so = unsafe { &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>()) };
    unsafe { bm25a_am_scan_copy_keys(scan, keys) };
    host_try(|eb| unsafe { bm25a_mcxt_reset_try(so.cxt, eb) })?;
    so.twins.clear();
    so.next = 0;
    so.probed = false;
    Ok(())
}

fn am_gettuple_impl(scan: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: `scan->opaque` holds `AmScanState *`.
    let so = unsafe { &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>()) };
    if !so.probed {
        let (mut index, mut heap, mut keys) = (
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null(),
        );
        let mut nkeys = 0;
        unsafe { bm25a_am_scan_meta(scan, &mut index, &mut heap, &mut keys, &mut nkeys) };
        so.twins = with_mcxt(so.cxt, || {
            crate::r3_bm25_ffi::pg_a::unique::unique_twins_vec(index, heap, keys, nkeys)
        })?;
        so.probed = true;
    }
    if so.next >= so.twins.len() {
        return Ok(false);
    }
    let (blk, off) = unpack_tid(so.twins[so.next]);
    so.next += 1;
    unsafe { bm25a_am_scan_set_tid(scan, blk, off) };
    Ok(true)
}

fn add_tbm_page(tbm: *mut c_void, pm: &CSiftPageMatch, recheck: bool) -> Result<i64, SiftError> {
    let mut offs = [0u16; SIFT_OFFMASK_WORDS * 64];
    let mut n = 0usize;
    for wd in 0..SIFT_OFFMASK_WORDS {
        let mut m = pm.offmask[wd];
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            offs[n] = (wd * 64 + bit + 1) as u16;
            n += 1;
            m &= m - 1;
        }
    }
    host_try(|eb| unsafe {
        bm25a_am_tbm_add_tuples_try(
            tbm,
            pm.blk,
            offs.as_ptr(),
            n as c_int,
            pm.recheck || recheck,
            eb,
        )
    })?;
    Ok(n as i64)
}

fn add_all_pages(heap_oid: u32, tbm: *mut c_void) -> Result<i64, SiftError> {
    let mut heap = core::ptr::null_mut();
    host_try(|eb| unsafe { bm25a_table_open_try(heap_oid, false, &mut heap, eb) })?;
    let res = (|| {
        let mut nblocks = 0u32;
        host_try(|eb| unsafe { bm25a_vis_nblocks_try(heap, &mut nblocks, eb) })?;
        for blk in 0..nblocks {
            host_try(|eb| unsafe { bm25a_am_tbm_add_page_try(tbm, blk, eb) })?;
        }
        Ok(i64::from(nblocks))
    })();
    unsafe { bm25a_table_close(heap, false) };
    res
}

fn am_getbitmap_impl(scan: *mut c_void, tbm: *mut c_void) -> Result<i64, SiftError> {
    let so = unsafe { &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>()) };
    let began = unsafe { bm25a_now_us() };
    let (mut index, mut _heap, mut keys) = (
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null(),
    );
    let mut nkeys = 0;
    unsafe { bm25a_am_scan_meta(scan, &mut index, &mut _heap, &mut keys, &mut nkeys) };
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(index, &mut info) };
    let columns = info.nkeyatts > 1;
    let mut st = core::ptr::null_mut();
    let mut errctx = core::ptr::null_mut();

    let res = with_mcxt(so.cxt, || {
        host_try(|eb| unsafe {
            bm25a_am_bitmap_setup_try(scan, so.cxt, &mut st, &mut errctx, eb)
        })?;
        let mut queries: Vec<*mut SiftQuery> = Vec::with_capacity(nkeys.max(0) as usize);
        let mut mode = 1i32;
        for i in 0..nkeys {
            let mut key = Bm25aScanKey::default();
            unsafe { bm25a_am_scan_get_key(keys, i, &mut key) };
            if key.strategy != SIFT_STRATEGY_MATCH {
                return Err(pg_ereport(
                    ERR_FEATURE_NOT_SUPPORTED,
                    "sift.=== is the equality of a UNIQUE sift key, for INSERT ... ON CONFLICT: it is not a query operator",
                    None,
                    Some("Search with col @@> 'query'."),
                ));
            }
            if key.is_null {
                mode = 0;
                break;
            }
            let mut q = core::ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_am_build_query_try(st, columns, key.attno, key.arg, &mut q, eb)
            })?;
            if q.is_null() {
                mode = 2;
                break;
            }
            queries.push(q);
        }
        let mut ntids = 0i64;
        if mode == 1 {
            let mut it = core::ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_am_iter_begin_try(
                    st,
                    queries.as_mut_ptr(),
                    queries.len() as c_int,
                    &mut it,
                    eb,
                )
            })?;
            let iter_res: Result<(), SiftError> = (|| {
                let mut pm = CSiftPageMatch {
                    blk: 0,
                    offmask: [0; SIFT_OFFMASK_WORDS],
                    sure: [0; SIFT_OFFMASK_WORDS],
                    attr_sure: [0; SIFT_OFFMASK_WORDS],
                    recheck: false,
                };
                loop {
                    let mut ok = false;
                    host_try(|eb| unsafe { bm25a_am_iter_next_try(it, &mut pm, &mut ok, eb) })?;
                    if !ok {
                        break;
                    }
                    ntids += add_tbm_page(tbm, &pm, columns)?;
                }
                Ok(())
            })();
            unsafe { bm25a_am_iter_end(it) };
            iter_res?;
        } else if mode == 2 {
            ntids = add_all_pages(info.heap_relid, tbm)?;
        }
        Ok(ntids)
    });

    let elapsed = unsafe { bm25a_now_us() - began };
    unsafe { bm25a_am_bitmap_teardown(st, errctx, elapsed) };
    let _ = host_try(|eb| unsafe { bm25a_mcxt_reset_try(so.cxt, eb) });
    res
}

fn am_endscan_impl(scan: *mut c_void) -> Result<(), SiftError> {
    let so = unsafe { &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>()) };
    let cxt = so.cxt;
    let slot = so.own_slot;
    unsafe { bm25a_rs_owned_drop(slot) };
    host_try(|eb| unsafe { bm25a_mcxt_delete_try(cxt, eb) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ambeginscan(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
) -> *mut c_void {
    pg_call(index, || am_beginscan_impl(index, nkeys, norderbys))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_amrescan(
    scan: *mut c_void,
    keys: *const c_void,
    _nkeys: c_int,
    _orderbys: *const c_void,
    _norderbys: c_int,
) {
    pg_call(core::ptr::null_mut(), || am_rescan_impl(scan, keys));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_amgettuple(scan: *mut c_void, _dir: c_int) -> bool {
    pg_call(core::ptr::null_mut(), || am_gettuple_impl(scan))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_amgetbitmap(scan: *mut c_void, tbm: *mut c_void) -> i64 {
    pg_call(core::ptr::null_mut(), || am_getbitmap_impl(scan, tbm))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_amendscan(scan: *mut c_void) {
    pg_call(core::ptr::null_mut(), || am_endscan_impl(scan));
}
