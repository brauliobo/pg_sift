use crate::SiftQuery;
use crate::consts::ERR_FEATURE_NOT_SUPPORTED;
use crate::eval_abi::CSiftPageMatch;
use crate::index_access::build::progress::{am_bitmap_open_rs, scan_close_state_rs, table_open_rs};
use crate::index_access::host::system::{
    Bm25aIndexInfo, Bm25aScanKey, bm25a_am_build_query_try, bm25a_am_iter_begin_try,
    bm25a_am_iter_end, bm25a_am_iter_next_try, bm25a_am_scan_alloc_try, bm25a_am_scan_copy_keys,
    bm25a_am_scan_get_key, bm25a_am_scan_meta, bm25a_am_scan_opaque, bm25a_am_scan_set_tid,
    bm25a_am_tbm_add_page_try, bm25a_am_tbm_add_tuples_try, bm25a_index_info, bm25a_mcxt_current,
    bm25a_mcxt_delete, bm25a_mcxt_reset, bm25a_now_us, bm25a_rs_own_try, bm25a_rs_owned_drop,
    bm25a_table_close, bm25a_vis_nblocks_try,
};
use crate::index_access::{pg_call, pg_ereport, unpack_tid, with_errctx, with_mcxt};
use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::host_result;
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
        drop(unsafe { Box::from_raw(p.cast::<AmScanState>()) });
    }
}
fn am_beginscan_impl(
    index: *mut sift_abi::HostRel,
    nkeys: c_int,
    norderbys: c_int,
) -> Result<*mut c_void, SiftError> {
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
            raw.cast(),
            drop_am_scan_state,
            &mut slot
        )) {
            drop(Box::from_raw(raw));
            bm25a_mcxt_delete(cxt);
            return Err(e);
        }
        (*raw).own_slot = slot.cast();
        let mut scan = core::ptr::null_mut();
        if let Err(e) = bm25a_am_scan_alloc_try(index, nkeys, norderbys, raw.cast(), &mut scan) {
            bm25a_rs_owned_drop(slot.cast());
            bm25a_mcxt_delete(cxt);
            return Err(e);
        }
        Ok(scan)
    }
}
fn am_rescan_impl(
    scan: *mut sift_abi::HostIndexScan,
    keys: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let so = &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>());
        bm25a_am_scan_copy_keys(scan, keys);
        bm25a_mcxt_reset(so.cxt);
        so.twins.clear();
        so.next = 0;
        so.probed = false;
        Ok(())
    }
}
fn am_gettuple_impl(scan: *mut sift_abi::HostIndexScan) -> Result<bool, SiftError> {
    unsafe {
        let so = &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>());
        if !so.probed {
            let (mut index, mut heap, mut keys) = (
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null(),
            );
            let mut nkeys = 0;
            bm25a_am_scan_meta(scan, &mut index, &mut heap, &mut keys, &mut nkeys);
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
        bm25a_am_scan_set_tid(scan, blk, off);
        Ok(true)
    }
}
fn add_tbm_page(
    tbm: *mut sift_abi::handles::TIDBitmap,
    pm: &CSiftPageMatch,
    recheck: bool,
) -> Result<i64, SiftError> {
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
        bm25a_am_tbm_add_tuples_try(tbm, pm.blk, offs.as_ptr(), n as i32, pm.recheck || recheck)
    }?;
    Ok(n as i64)
}
fn add_all_pages(heap_oid: u32, tbm: *mut sift_abi::handles::TIDBitmap) -> Result<i64, SiftError> {
    unsafe {
        let mut heap = core::ptr::null_mut();
        (table_open_rs(heap_oid, false, &mut heap))?;
        let res = (|| {
            let mut nblocks = 0u32;
            (bm25a_vis_nblocks_try(heap, &mut nblocks))?;
            for blk in 0..nblocks {
                bm25a_am_tbm_add_page_try(tbm, blk)?;
            }
            Ok(i64::from(nblocks))
        })();
        bm25a_table_close(heap, false);
        res
    }
}
fn am_getbitmap_impl(
    scan: *mut sift_abi::HostIndexScan,
    tbm: *mut sift_abi::handles::TIDBitmap,
) -> Result<i64, SiftError> {
    unsafe {
        let so = &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>());
        let began = bm25a_now_us();
        let (mut index, mut _heap, mut keys) = (
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null(),
        );
        let mut nkeys = 0;
        bm25a_am_scan_meta(scan, &mut index, &mut _heap, &mut keys, &mut nkeys);
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(index, &mut info);
        let columns = info.nkeyatts > 1;
        let mut st = core::ptr::null_mut();
        let res = with_mcxt(so.cxt, || {
            am_bitmap_open_rs(scan, so.cxt, &mut st)?;
            with_errctx(info.relid, || {
                let mut queries: Vec<*mut SiftQuery> = Vec::with_capacity(nkeys.max(0) as usize);
                let mut mode = 1i32;
                for i in 0..nkeys {
                    let mut key = Bm25aScanKey::default();
                    bm25a_am_scan_get_key(keys, i, &mut key);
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
                    let q = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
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
                    let it =
                        (bm25a_am_iter_begin_try(st, queries.as_mut_ptr(), queries.len() as i32))?;
                    let iter_res: Result<(), SiftError> = (|| {
                        let mut pm = CSiftPageMatch {
                            blk: 0,
                            offmask: [0; SIFT_OFFMASK_WORDS],
                            sure: [0; SIFT_OFFMASK_WORDS],
                            attr_sure: [0; SIFT_OFFMASK_WORDS],
                            recheck: false,
                        };
                        loop {
                            let ok = (bm25a_am_iter_next_try(it, &mut pm))?;
                            if !ok {
                                break;
                            }
                            ntids += add_tbm_page(tbm, &pm, columns)?;
                        }
                        Ok(())
                    })();
                    bm25a_am_iter_end(it);
                    iter_res?;
                } else if mode == 2 {
                    ntids = add_all_pages(info.heap_relid, tbm)?;
                }
                Ok(ntids)
            })
        });
        let elapsed = bm25a_now_us() - began;
        scan_close_state_rs(st, elapsed);
        bm25a_mcxt_reset(so.cxt);
        res
    }
}
fn am_endscan_impl(scan: *mut sift_abi::HostIndexScan) -> Result<(), SiftError> {
    let so = unsafe { &mut *(bm25a_am_scan_opaque(scan).cast::<AmScanState>()) };
    let cxt = so.cxt;
    let slot = so.own_slot;
    unsafe {
        bm25a_rs_owned_drop(slot.cast());
        bm25a_mcxt_delete(cxt);
    }
    Ok(())
}
pub unsafe extern "C" fn sift_ambeginscan(
    index: *mut sift_abi::HostRel,
    nkeys: c_int,
    norderbys: c_int,
) -> *mut sift_abi::HostIndexScan {
    pg_call(index, || am_beginscan_impl(index, nkeys, norderbys)).cast()
}
pub unsafe extern "C" fn sift_amrescan(
    scan: *mut sift_abi::HostIndexScan,
    keys: *const sift_abi::handles::ScanKeyData,
    _nkeys: c_int,
    _orderbys: *const sift_abi::handles::ScanKeyData,
    _norderbys: c_int,
) {
    pg_call(core::ptr::null_mut(), || {
        am_rescan_impl(scan.cast(), keys.cast())
    });
}
pub unsafe extern "C" fn sift_amgettuple(scan: *mut sift_abi::HostIndexScan, _dir: c_int) -> bool {
    pg_call(core::ptr::null_mut(), || am_gettuple_impl(scan.cast()))
}
pub unsafe extern "C" fn sift_amgetbitmap(
    scan: *mut sift_abi::HostIndexScan,
    tbm: *mut sift_abi::handles::TIDBitmap,
) -> i64 {
    pg_call(core::ptr::null_mut(), || {
        am_getbitmap_impl(scan.cast(), tbm)
    })
}
pub unsafe extern "C" fn sift_amendscan(scan: *mut sift_abi::HostIndexScan) {
    pg_call(core::ptr::null_mut(), || am_endscan_impl(scan.cast()));
}
