//! PostgreSQL `IndexAmRoutine` scan orchestration.

use crate::index_access::build::progress::am_bitmap_open_rs;
use crate::index_access::build::progress::scan_close_state_rs;
use crate::index_access::build::progress::table_open_rs;
use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::host_result;

use crate::SiftQuery;
use crate::eval_abi::CSiftPageMatch;
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::index_access::host::system::Bm25aScanKey;
use crate::index_access::host::system::bm25a_am_build_query_try;
use crate::index_access::host::system::bm25a_am_iter_begin_try;
use crate::index_access::host::system::bm25a_am_iter_end;
use crate::index_access::host::system::bm25a_am_iter_next_try;
use crate::index_access::host::system::bm25a_am_scan_alloc_try;
use crate::index_access::host::system::bm25a_am_scan_copy_keys;
use crate::index_access::host::system::bm25a_am_scan_get_key;
use crate::index_access::host::system::bm25a_am_scan_meta;
use crate::index_access::host::system::bm25a_am_scan_opaque;
use crate::index_access::host::system::bm25a_am_scan_set_tid;
use crate::index_access::host::system::bm25a_am_tbm_add_page_try;
use crate::index_access::host::system::bm25a_am_tbm_add_tuples_try;
use crate::index_access::host::system::bm25a_index_info;
use crate::index_access::host::system::bm25a_mcxt_current;
use crate::index_access::host::system::bm25a_mcxt_delete;
use crate::index_access::host::system::bm25a_mcxt_reset;
use crate::index_access::host::system::bm25a_now_us;
use crate::index_access::host::system::bm25a_rs_own_try;
use crate::index_access::host::system::bm25a_rs_owned_drop;
use crate::index_access::host::system::bm25a_table_close;
use crate::index_access::host::system::bm25a_vis_nblocks_try;
use crate::index_access::{pg_call, pg_ereport, unpack_tid, with_mcxt};

use crate::consts::ERR_FEATURE_NOT_SUPPORTED;
const SIFT_STRATEGY_MATCH: u16 = 1;

struct AmScanState {
    cxt: *mut sift_abi::HostMemCtx,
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
    index: *mut sift_abi::HostRel,
    nkeys: c_int,
    norderbys: c_int,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let parent_cx = bm25a_mcxt_current();
        let cxt = super::create_child_mcxt(parent_cx, c"sift scan", true)?;
        let raw = Box::into_raw(Box::new(AmScanState {
            cxt,
            own_slot: core::ptr::null_mut(),
            twins: Vec::new(),
            next: 0,
            probed: false,
        }));
        let mut slot = core::ptr::null_mut();
        if let Err(e) = host_result!(bm25a_rs_own_try(
            parent_cx,
            raw.cast::<c_void>(),
            drop_am_scan_state,
            &mut slot
        )) {
            drop(Box::from_raw(raw));
            bm25a_mcxt_delete(cxt);
            return Err(e);
        }
        (*raw).own_slot = slot.cast();
        let mut scan = core::ptr::null_mut();
        if let Err(e) =
            bm25a_am_scan_alloc_try(index, nkeys, norderbys, raw.cast::<c_void>(), &mut scan)
        {
            bm25a_rs_owned_drop(slot.cast());
            bm25a_mcxt_delete(cxt);
            return Err(e);
        }
        Ok(scan)
    }
}

fn am_rescan_impl(scan: *mut c_void, keys: *const c_void) -> Result<(), SiftError> {
    // SAFETY: `scan->opaque` holds `AmScanState *` allocated by `am_beginscan_impl`.
    let so = unsafe { &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>()) };
    unsafe {
        bm25a_am_scan_copy_keys(scan, keys);
        bm25a_mcxt_reset(so.cxt);
    }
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
            crate::index_access::unique::unique_twins_vec(index, heap, keys, nkeys)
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
    unsafe {
        bm25a_am_tbm_add_tuples_try(
            tbm,
            pm.blk,
            offs.as_ptr(),
            n as c_int,
            pm.recheck || recheck,
        )
    }?;
    Ok(n as i64)
}

fn add_all_pages(heap_oid: u32, tbm: *mut c_void) -> Result<i64, SiftError> {
    let mut heap = core::ptr::null_mut();
    unsafe { table_open_rs(heap_oid, false, &mut heap) }?;
    let res = (|| {
        let mut nblocks = 0u32;
        unsafe { bm25a_vis_nblocks_try(heap, &mut nblocks) }?;
        for blk in 0..nblocks {
            unsafe { bm25a_am_tbm_add_page_try(tbm, blk) }?;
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
        unsafe { am_bitmap_open_rs(scan, so.cxt, &mut st, &mut errctx) }?;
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
            let q = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| unsafe {
                bm25a_am_build_query_try(st, columns, key.attno, key.arg, output, eb)
            })?;
            if q.is_null() {
                mode = 2;
                break;
            }
            queries.push(q);
        }
        let mut ntids = 0i64;
        if mode == 1 {
            let it = unsafe {
                bm25a_am_iter_begin_try(st, queries.as_mut_ptr(), queries.len() as c_int)
            }?;
            let iter_res: Result<(), SiftError> = (|| {
                let mut pm = CSiftPageMatch {
                    blk: 0,
                    offmask: [0; SIFT_OFFMASK_WORDS],
                    sure: [0; SIFT_OFFMASK_WORDS],
                    attr_sure: [0; SIFT_OFFMASK_WORDS],
                    recheck: false,
                };
                loop {
                    let ok = unsafe { bm25a_am_iter_next_try(it, &mut pm) }?;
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
    unsafe {
        scan_close_state_rs(st, errctx.cast(), elapsed);
        bm25a_mcxt_reset(so.cxt);
    }
    res
}

fn am_endscan_impl(scan: *mut c_void) -> Result<(), SiftError> {
    let so = unsafe { &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>()) };
    let cxt = so.cxt;
    let slot = so.own_slot;
    unsafe {
        bm25a_rs_owned_drop(slot);
        bm25a_mcxt_delete(cxt);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ambeginscan(
    index: *mut sift_abi::HostRel,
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
