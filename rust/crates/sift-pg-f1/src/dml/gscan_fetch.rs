use crate::dml::c_prims::{MemoryContextMemAllocated, mcxt_create_small_here, mcxt_delete, sift_dir_version};
use crate::dml::core_orch::F1TblRel;
use crate::dml::gcache::{
    sift_rs_f1_fcache_drain_all, sift_rs_f1_fcache_find, sift_rs_f1_fcache_install, sift_rs_f1_fcache_pick,
    sift_rs_f1_fcache_push_dropped, sift_rs_f1_fcache_slots, sift_rs_f1_fcache_sweep_dropped, sift_rs_f1_fcache_take,
    sift_rs_f1_fcache_valid, sift_rs_f1_gcache_schema_by_gen, sift_rs_f1_gcache_schema_by_hash,
    sift_rs_f1_gcache_schema_put,
};
use crate::dml::gscan_exec::{
    GscanState, find_tid_rs, gscan_begin_rs, gscan_end_rs, gscan_park_rs, row_tuple_rs, unit_load_rs,
};
use crate::dml::leaf::{SIFT_SB_PAGES, SIFT_TBL_FETCH_SCANS, key_tid, tid_key};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::host::{sift_cache_delete_context, sift_cache_scan_bytes};
use crate::scan::source::ops::sift_col_unit_bytes;
use crate::store::types::CSiftSegEntry;
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostTableState};
use sift_host::SiftError;
unsafe extern "C" {
    static TransactionXmin: u32;
}
fn fetch_can_free(p: *mut c_void) -> bool {
    // SAFETY: `p` is a live dropped `GscanState` tracked by the fetch cache.
    unsafe { (*p.cast::<GscanState>()).refs == 0 }
}
fn fetch_free_ctx(p: *mut c_void) {
    // SAFETY: `p` is an unreferenced dropped `GscanState`; deleting its `cxt` frees it once.
    unsafe { sift_cache_delete_context((*p.cast::<GscanState>()).cxt) };
}
pub(crate) fn schema_of_rs(
    rel: *mut HostRel,
    st: *mut HostTableState,
    seg_entry: &CSiftSegEntry,
) -> Result<*const c_void, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    let gen_id = seg_entry.generation;
    let cached = sift_rs_f1_gcache_schema_by_gen(st, gen_id);
    if !cached.is_null() {
        return Ok(cached);
    }
    let cx = mcxt_create_small_here(c"sift_table segment layout")?;
    let res = (|| -> Result<*const c_void, SiftError> {
        let seg = crate::dml::stor_direct::cseg_open(rel.cast(), ptr::from_ref(seg_entry).cast(), cx)?;
        let step = (|| -> Result<*const c_void, SiftError> {
            // SAFETY: `seg` is open and owns a live `SiftColSchema`.
            let seg_sc = unsafe { &*(*seg).schema.cast::<SiftColSchema>() };
            let hash = u64::from(seg_sc.hash);
            let mut sc = sift_rs_f1_gcache_schema_by_hash(st, hash);
            if sc.is_null() {
                sc = crate::table::f2::pg::schema_create(
                    st_ref.cxt.get().cast(),
                    seg_sc.cols().as_ptr().cast_mut().cast(),
                    seg_sc.ncols_raw(),
                )?
                .cast();
            }
            sift_rs_f1_gcache_schema_put(st, gen_id, hash, sc.cast());
            Ok(sc)
        })();
        let _ = crate::dml::stor_direct::cseg_close(seg);
        step
    })();
    let _ = mcxt_delete(cx);
    res
}
fn fetch_drop_scan_rs(st: *mut HostTableState, g: *mut GscanState) -> Result<(), SiftError> {
    // SAFETY: `g` is a live `GscanState` taken from the fetch cache.
    if unsafe { (*g).refs } > 0 {
        sift_rs_f1_fcache_push_dropped(st, g.cast());
    }
    gscan_end_rs(g)
}
fn fetch_fit_rs(st: *mut HostTableState, begin: bool) -> Result<c_int, SiftError> {
    loop {
        let slots = sift_rs_f1_fcache_slots(st);
        let mut bytes = [u64::MAX; SIFT_TBL_FETCH_SCANS];
        for i in 0..SIFT_TBL_FETCH_SCANS {
            if !slots[i].is_null() {
                // SAFETY: non-null fetch cache slots hold live `GscanState` pointers.
                let gs = unsafe { &*slots[i].cast::<GscanState>() };
                // SAFETY: `gs.cxt` is a live memory context and each `s.src` is a live column source.
                let mut total = unsafe { MemoryContextMemAllocated(gs.cxt, true) } as u64;
                for s in &gs.sources {
                    // SAFETY: `s.src` is a live `SiftColSourceC`.
                    total += unsafe { sift_col_unit_bytes(s.src) } as u64;
                }
                bytes[i] = total;
            }
        }
        let budget = sift_cache_scan_bytes() as u64;
        let res = sift_rs_f1_fcache_pick(st, &bytes, budget, begin);
        if res >= 0 {
            return Ok(res);
        }
        let g = sift_rs_f1_fcache_take(st, -res - 1);
        if !g.is_null() {
            fetch_drop_scan_rs(st, g.cast())?;
        }
    }
}
fn fetch_scan_rs(rel: *mut HostRel, st: &F1TblRel, sb: u32) -> Result<*mut GscanState, SiftError> {
    let st_raw = st.as_host();
    sift_rs_f1_fcache_sweep_dropped(st_raw, false, fetch_can_free, fetch_free_ctx);
    let dir_ver = st.dir_version();
    // SAFETY: `TransactionXmin` is a plain `u32` PostgreSQL global.
    let tx_xmin = unsafe { TransactionXmin };
    // SAFETY: `rel` is open.
    let valid = sift_rs_f1_fcache_valid(st_raw, dir_ver, tx_xmin, || unsafe { sift_dir_version(rel) });
    if !valid {
        for g in sift_rs_f1_fcache_drain_all(st_raw) {
            fetch_drop_scan_rs(st_raw, g.cast())?;
        }
    }
    let existing = sift_rs_f1_fcache_find(st_raw, sb);
    if !existing.is_null() {
        return Ok(existing.cast());
    }
    let pick = fetch_fit_rs(st_raw, true)?;
    let prev = sift_rs_f1_fcache_take(st_raw, pick);
    if !prev.is_null() {
        fetch_drop_scan_rs(st_raw, prev.cast())?;
    }
    // SAFETY: `st.cxt` is the table's relcache memory context.
    let _old_cx_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(st.cxt.get()) };
    let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
    let res = gscan_begin_rs(rel, desc.cast(), st_raw, st.dir.get().cast(), ptr::null_mut(), sb);
    drop(_old_cx_mcxt);
    let g = res?;
    // SAFETY: `g` was just allocated by `gscan_begin_rs`.
    unsafe { (*g).cached = true };
    sift_rs_f1_fcache_install(st_raw, pick, g.cast(), sb, dir_ver, tx_xmin);
    Ok(g)
}
pub(crate) fn fetch_trim_rs(st: *mut HostTableState) -> Result<(), SiftError> {
    sift_rs_f1_fcache_sweep_dropped(st, true, fetch_can_free, fetch_free_ctx);
    let _ = fetch_fit_rs(st, false)?;
    Ok(())
}
pub(crate) fn group_locate_rs(
    rel: *mut HostRel,
    st: *mut HostTableState,
    tid: CItemPointerData,
) -> Result<Option<(*mut GscanState, u32, u32)>, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    if !st_ref.initialized.get() || u64::from(tid.block()) >= st_ref.dir_next_vb() {
        return Ok(None);
    }
    let sb = tid.block() / SIFT_SB_PAGES;
    let scan = fetch_scan_rs(rel, st_ref, sb)?;
    // SAFETY: `scan` is a live `GscanState` in the fetch cache.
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
    rel: *mut HostRel,
    st: *mut HostTableState,
    tid: CItemPointerData,
    rv: &mut CSiftTblRowVer,
    lazy: bool,
) -> Result<bool, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st_ref = unsafe { F1TblRel::from_host(st) };
    if !st_ref.initialized.get() || u64::from(tid.block()) >= st_ref.dir_next_vb() {
        return Ok(false);
    }
    let sb = tid.block() / SIFT_SB_PAGES;
    let g = fetch_scan_rs(rel, st_ref, sb)?;
    *rv = CSiftTblRowVer { key: tid_key(tid), ..CSiftTblRowVer::default() };
    // SAFETY: `g` is a live `GscanState` in the fetch cache.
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
            rv.tuple = row_tuple_rs(gs, pos, key_tid(rv.key))?.cast();
        }
        Ok(true)
    })();
    let _ = gscan_park_rs(gs);
    res
}
