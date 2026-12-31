use crate::dml::c_prims::{MemoryContextMemAllocated, sift_dir_version, small_mcxt};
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
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
unsafe extern "C" {
    static TransactionXmin: u32;
}
fn sweep_dropped(st: &F1TblRel, force: bool) {
    // SAFETY: fetch cache tracks live dropped `GscanState` pointers; deleting `cxt` frees unreferenced ones once.
    sift_rs_f1_fcache_sweep_dropped(
        st,
        force,
        |p| unsafe { p.as_ref().refs == 0 },
        |p| unsafe { sift_cache_delete_context(p.as_ref().cxt) },
    );
}
pub(crate) fn schema_of_rs<'a>(
    rel: &HostRel,
    st: &'a F1TblRel,
    seg_entry: &CSiftSegEntry,
) -> Result<&'a SiftColSchema, SiftError> {
    let gen_id = seg_entry.generation;
    if let Some(cached) = sift_rs_f1_gcache_schema_by_gen(st, gen_id) {
        // SAFETY: cached schemas are allocated in `st.cxt` and live as long as `st`.
        return Ok(unsafe { cached.as_ref() });
    }
    let cx = small_mcxt(c"sift_table segment layout")?;
    let seg =
        crate::dml::stor_direct::cseg_open(rel.as_ptr().cast(), ptr::from_ref(seg_entry).cast(), cx.mcxt().as_ptr())?;
    let step = (|| -> Result<&'a SiftColSchema, SiftError> {
        // SAFETY: `seg` is open and owns a live `SiftColSchema`.
        let seg_sc = unsafe { &*(*seg).schema.cast::<SiftColSchema>() };
        let hash = u64::from(seg_sc.hash);
        let sc = match sift_rs_f1_gcache_schema_by_hash(st, hash) {
            Some(sc) => sc,
            None => {
                let raw = crate::table::f2::pg::schema_create(st.cxt.get().cast(), seg_sc.cols.cast(), seg_sc.ncols)?;
                NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("schema_create returned null"))?
            }
        };
        sift_rs_f1_gcache_schema_put(st, gen_id, hash, sc);
        // SAFETY: `sc` is allocated in `st.cxt` and lives as long as `st`.
        Ok(unsafe { sc.as_ref() })
    })();
    let _ = crate::dml::stor_direct::cseg_close(seg);
    step
}
unsafe fn fetch_drop_scan_rs(st: &F1TblRel, g: NonNull<GscanState>) -> Result<(), SiftError> {
    // SAFETY: `g` is a live `GscanState` taken from the fetch cache.
    if unsafe { g.as_ref().refs } > 0 {
        sift_rs_f1_fcache_push_dropped(st, g);
    }
    unsafe { gscan_end_rs(g.as_ptr()) }
}
fn fetch_fit_rs(st: &F1TblRel, begin: bool) -> Result<c_int, SiftError> {
    loop {
        let slots = sift_rs_f1_fcache_slots(st);
        let mut bytes = [u64::MAX; SIFT_TBL_FETCH_SCANS];
        for (slot, dst) in slots.iter().zip(&mut bytes) {
            if let Some(gs_ptr) = *slot {
                // SAFETY: fetch cache slots hold live `GscanState` pointers with live contexts and column sources.
                *dst = unsafe {
                    let gs = gs_ptr.as_ref();
                    let mut total = MemoryContextMemAllocated(gs.cxt, true) as u64;
                    for s in &gs.sources {
                        total += sift_col_unit_bytes(s.src) as u64;
                    }
                    total
                };
            }
        }
        let budget = sift_cache_scan_bytes() as u64;
        let res = sift_rs_f1_fcache_pick(st, &bytes, budget, begin);
        if res >= 0 {
            return Ok(res);
        }
        if let Some(g) = sift_rs_f1_fcache_take(st, -res - 1) {
            // SAFETY: `g` was just removed from the fetch cache.
            unsafe { fetch_drop_scan_rs(st, g)? };
        }
    }
}
fn fetch_scan_rs(rel: &HostRel, st: &F1TblRel, sb: u32) -> Result<*mut GscanState, SiftError> {
    let rel_ptr = rel.as_ptr();
    sweep_dropped(st, false);
    let dir_ver = st.dir_version();
    // SAFETY: `TransactionXmin` is a plain `u32` PostgreSQL global.
    let tx_xmin = unsafe { TransactionXmin };
    // SAFETY: `rel` is open.
    let valid = sift_rs_f1_fcache_valid(st, dir_ver, tx_xmin, || unsafe { sift_dir_version(rel_ptr) });
    if !valid {
        for g in sift_rs_f1_fcache_drain_all(st) {
            // SAFETY: `g` was drained from the fetch cache.
            unsafe { fetch_drop_scan_rs(st, g)? };
        }
    }
    if let Some(existing) = sift_rs_f1_fcache_find(st, sb) {
        return Ok(existing.as_ptr());
    }
    let pick = fetch_fit_rs(st, true)?;
    if let Some(prev) = sift_rs_f1_fcache_take(st, pick) {
        // SAFETY: `prev` was evicted from slot `pick`.
        unsafe { fetch_drop_scan_rs(st, prev)? };
    }
    // SAFETY: `st.cxt` is the table's relcache memory context; `desc` and `st.dir` are live.
    let res = unsafe {
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.cxt.get());
        let desc = crate::table::f2::leaf_fast::relation_desc(rel_ptr.cast());
        gscan_begin_rs(rel, &*desc.cast(), st, &*st.dir.get(), None, sb)
    };
    let g = res?;
    // SAFETY: `g` was just allocated by `gscan_begin_rs`.
    unsafe { (*g).cached = true };
    let g_nn = NonNull::new(g).ok_or_else(|| SiftError::invariant("gscan_begin_rs returned null"))?;
    sift_rs_f1_fcache_install(st, pick, g_nn, sb, dir_ver, tx_xmin);
    Ok(g)
}
pub(crate) fn fetch_trim_rs(st: &F1TblRel) -> Result<(), SiftError> {
    sweep_dropped(st, true);
    let _ = fetch_fit_rs(st, false)?;
    Ok(())
}
pub(crate) fn group_locate_rs(
    rel: &HostRel,
    st: &F1TblRel,
    tid: CItemPointerData,
) -> Result<Option<(*mut GscanState, u32, u32)>, SiftError> {
    if !st.initialized.get() || u64::from(tid.block()) >= st.dir_next_vb() {
        return Ok(None);
    }
    let sb = tid.block() / SIFT_SB_PAGES;
    let scan = fetch_scan_rs(rel, st, sb)?;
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
    rel: &HostRel,
    st: &F1TblRel,
    tid: CItemPointerData,
    rv: &mut CSiftTblRowVer,
    lazy: bool,
) -> Result<bool, SiftError> {
    if !st.initialized.get() || u64::from(tid.block()) >= st.dir_next_vb() {
        return Ok(false);
    }
    let sb = tid.block() / SIFT_SB_PAGES;
    let g = fetch_scan_rs(rel, st, sb)?;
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
            rv.tuple = row_tuple_rs(gs, pos, key_tid(rv.key))?.into_raw();
        }
        Ok(true)
    })();
    let _ = gscan_park_rs(gs);
    res
}
