//! Format 1 group-scan point-fetch cache (`fetch_scan_rs`, `fetch_trim_rs`,
//! `group_locate_rs`, `group_fetch_rs`), split from `f1_gscan_exec.rs` to stay
//! under the 1,000 LOC hygiene limit.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::dml::c_prims::{
    MemoryContextMemAllocated, MemoryContextSwitchTo, col_off, dir_off, mcxt_create_small,
    mcxt_delete, rd_at, rel_off, sift_dir_version, sift_key_to_tid,
};
use crate::dml::gcache::{
    sift_rs_f1_fcache_drain_all, sift_rs_f1_fcache_find, sift_rs_f1_fcache_install,
    sift_rs_f1_fcache_pick, sift_rs_f1_fcache_push_dropped, sift_rs_f1_fcache_slots,
    sift_rs_f1_fcache_sweep_dropped, sift_rs_f1_fcache_take, sift_rs_f1_fcache_valid,
    sift_rs_f1_gcache_schema_by_gen, sift_rs_f1_gcache_schema_by_hash,
    sift_rs_f1_gcache_schema_put,
};
use crate::dml::gscan_exec::{
    GscanState, find_tid_rs, gscan_begin_rs, gscan_end_rs, gscan_park_rs, row_tuple_rs,
    unit_load_rs,
};
use crate::dml::leaf::{SIFT_SB_PAGES, SIFT_TBL_FETCH_SCANS, tid_key};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::host::sift_cache_delete_context;
use crate::host::sift_cache_scan_bytes;
use crate::scan::source::ops::sift_col_unit_bytes;
use crate::store::types::CSiftSegEntry;

pub(crate) unsafe extern "C" fn fetch_live_dir_ver(rel: *mut sift_abi::HostRel) -> u32 {
    unsafe { sift_dir_version(rel) }
}

pub(crate) unsafe extern "C" fn fetch_can_free(p: *mut c_void) -> bool {
    unsafe { (*p.cast::<GscanState>()).refs == 0 }
}

pub(crate) unsafe extern "C" fn fetch_free_ctx(p: *mut c_void) {
    let cxt = unsafe { (*p.cast::<GscanState>()).cxt };
    unsafe { sift_cache_delete_context(cxt) };
}

pub(crate) fn schema_of_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    seg_entry: *const CSiftSegEntry,
) -> Result<*const c_void, SiftError> {
    // SAFETY: `seg_entry` is valid; checks Rust schema cache before opening segment.
    let gen_id = unsafe { (*seg_entry).generation };
    let cached = sift_rs_f1_gcache_schema_by_gen(st, gen_id);
    if !cached.is_null() {
        return Ok(cached);
    }
    let cx = mcxt_create_small(ptr::null_mut(), c"sift_table segment layout")?;
    let res = (|| -> Result<*const c_void, SiftError> {
        let seg = crate::dml::stor_direct::cseg_open(rel.cast(), seg_entry.cast_mut().cast(), cx)?;
        let step = (|| -> Result<*const c_void, SiftError> {
            // SAFETY: reads `seg->schema` and its hash/cols/ncols at verified offsets.
            let seg_sc: *const c_void = unsafe { rd_at(seg, col_off::SEG_SCHEMA) };
            let hash: u64 = unsafe { rd_at(seg_sc, col_off::SCHEMA_HASH) };
            let mut sc = sift_rs_f1_gcache_schema_by_hash(st, hash);
            if sc.is_null() {
                let ncols: c_int = unsafe { rd_at(seg_sc, col_off::SCHEMA_NCOLS) };
                let cols: *mut c_void = unsafe { rd_at(seg_sc, col_off::SCHEMA_COLS) };
                let st_cxt: *mut sift_abi::HostMemCtx = unsafe { rd_at(st, rel_off::CXT) };
                sc = crate::table::f2::pg::schema_create(st_cxt.cast(), cols, ncols)?;
            }
            sift_rs_f1_gcache_schema_put(st, gen_id, hash, sc);
            Ok(sc)
        })();
        let _ = crate::dml::stor_direct::cseg_close(seg);
        step
    })();
    let _ = mcxt_delete(cx);
    res
}

unsafe extern "C" {
    static TransactionXmin: u32;
}

fn fetch_drop_scan_rs(
    st: *mut sift_abi::HostTableState,
    g: *mut GscanState,
) -> Result<(), SiftError> {
    if unsafe { (*g).refs } > 0 {
        sift_rs_f1_fcache_push_dropped(st, g.cast());
    }
    gscan_end_rs(g)
}

fn fetch_fit_rs(st: *mut sift_abi::HostTableState, begin: bool) -> Result<c_int, SiftError> {
    loop {
        let mut slots = [ptr::null_mut::<c_void>(); SIFT_TBL_FETCH_SCANS];
        let mut bytes = [u64::MAX; SIFT_TBL_FETCH_SCANS];
        unsafe { sift_rs_f1_fcache_slots(st, slots.as_mut_ptr()) };
        for i in 0..SIFT_TBL_FETCH_SCANS {
            if !slots[i].is_null() {
                let gs = unsafe { &*slots[i].cast::<GscanState>() };
                let mut total = unsafe { MemoryContextMemAllocated(gs.cxt, true) as u64 };
                for s in &gs.sources {
                    total += unsafe { sift_col_unit_bytes(s.src) as u64 };
                }
                bytes[i] = total;
            }
        }
        let budget = sift_cache_scan_bytes() as u64;
        let res = unsafe { sift_rs_f1_fcache_pick(st, bytes.as_ptr(), budget, begin) };
        if res >= 0 {
            return Ok(res);
        }
        let g = sift_rs_f1_fcache_take(st, -res - 1);
        if !g.is_null() {
            fetch_drop_scan_rs(st, g.cast())?;
        }
    }
}

fn fetch_scan_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    sb: u32,
) -> Result<*mut GscanState, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        sift_rs_f1_fcache_sweep_dropped(st, false, Some(fetch_can_free), Some(fetch_free_ctx));
        let dir: *const c_void = rd_at(st, rel_off::DIR);
        let dir_ver: u32 = rd_at(dir, dir_off::VERSION);
        let tx_xmin = TransactionXmin;
        let valid = sift_rs_f1_fcache_valid(st, dir_ver, tx_xmin, Some(fetch_live_dir_ver), rel);
        if !valid {
            let mut old = [ptr::null_mut::<c_void>(); SIFT_TBL_FETCH_SCANS];
            let n = sift_rs_f1_fcache_drain_all(st, old.as_mut_ptr(), SIFT_TBL_FETCH_SCANS as c_int)
                as usize;
            for &g in &old[..n] {
                fetch_drop_scan_rs(st, g.cast())?;
            }
        }
        let existing = sift_rs_f1_fcache_find(st, sb);
        if !existing.is_null() {
            return Ok(existing.cast());
        }
        let pick = fetch_fit_rs(st, true)?;
        let prev = sift_rs_f1_fcache_take(st, pick);
        if !prev.is_null() {
            fetch_drop_scan_rs(st, prev.cast())?;
        }
        let st_cxt: *mut sift_abi::HostMemCtx = rd_at(st, rel_off::CXT);
        let old_cx = MemoryContextSwitchTo(st_cxt);
        let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
        let res = gscan_begin_rs(rel, desc, st, dir, ptr::null_mut(), sb);
        MemoryContextSwitchTo(old_cx);
        let g = res?;
        (*g).cached = true;
        sift_rs_f1_fcache_install(st, pick, g.cast(), sb, dir_ver, tx_xmin);
        Ok(g)
    }
}

pub(crate) fn fetch_trim_rs(st: *mut sift_abi::HostTableState) -> Result<(), SiftError> {
    unsafe {
        sift_rs_f1_fcache_sweep_dropped(st, true, Some(fetch_can_free), Some(fetch_free_ctx))
    };
    let _ = fetch_fit_rs(st, false)?;
    Ok(())
}

pub(crate) fn group_locate_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
) -> Result<Option<(*mut GscanState, u32, u32)>, SiftError> {
    let init: bool = unsafe { rd_at(st, rel_off::INITIALIZED) };
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let next_vb: u64 = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
    if !init || u64::from(tid.block()) >= next_vb {
        return Ok(None);
    }
    let sb = tid.block() / SIFT_SB_PAGES;
    let scan = fetch_scan_rs(rel, st, sb)?;
    let gs = unsafe { &mut *scan };
    let res = (|| -> Result<Option<(u32, u32)>, SiftError> {
        let Some((k, pos)) = find_tid_rs(gs, tid)? else {
            return Ok(None);
        };
        unit_load_rs(gs, k, sb)?;
        Ok(Some((gs.token, pos)))
    })();
    let _ = gscan_park_rs(gs);
    Ok(res?.map(|(tok, pos)| (scan, tok, pos)))
}

pub(crate) fn group_fetch_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
    rv: &mut CSiftTblRowVer,
    lazy: bool,
) -> Result<bool, SiftError> {
    let init: bool = unsafe { rd_at(st, rel_off::INITIALIZED) };
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let next_vb: u64 = unsafe { rd_at(dir, dir_off::META_NEXT_VB) };
    if !init || u64::from(tid.block()) >= next_vb {
        return Ok(false);
    }
    let sb = tid.block() / SIFT_SB_PAGES;
    let g = fetch_scan_rs(rel, st, sb)?;
    *rv = CSiftTblRowVer {
        key: tid_key(tid),
        wbuf: false,
        _pad0: [0; 3],
        xmin: 0,
        cmin: 0,
        flags: 0,
        _pad1: [0; 2],
        token: 0,
        _pad2: 0,
        tuple: ptr::null_mut(),
    };
    let gs = unsafe { &mut *g };
    let res = (|| -> Result<bool, SiftError> {
        let Some((k, pos)) = find_tid_rs(gs, tid)? else {
            return Ok(false);
        };
        if !gs.cu[k].xmin.is_empty() {
            rv.xmin = gs.cu[k].xmin[pos as usize];
            rv.cmin = gs.cu[k].cmin[pos as usize];
        }
        if !lazy {
            unit_load_rs(gs, k, sb)?;
            let mut tc = CItemPointerData::new(0, 0);
            unsafe { sift_key_to_tid(rv.key, &mut tc) };
            rv.tuple = row_tuple_rs(gs, pos, tc)?;
        }
        Ok(true)
    })();
    let _ = gscan_park_rs(gs);
    res
}
