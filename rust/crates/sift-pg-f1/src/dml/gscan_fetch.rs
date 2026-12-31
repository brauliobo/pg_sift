use crate::dml::c_prims::{MemoryContextMemAllocated, sift_dir_version, small_mcxt};
use crate::dml::core_orch::F1TblRel;
use crate::dml::gcache::{
    CachedGscan, fcache_drain_if_invalid, fcache_evict_slot, fcache_find, fcache_fit, fcache_install,
    fcache_sweep_dropped, gcache_schema_by_gen, gcache_schema_by_hash, gcache_schema_put,
};
use crate::dml::gscan_exec::{
    GscanState, ScanPin, find_tid_rs, gscan_begin_rs, gscan_park_rs, row_tuple_rs, unit_load_rs,
};
use crate::dml::leaf::{SIFT_SB_PAGES, key_tid, tid_key};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::host::sift_cache_scan_bytes;
use crate::scan::source::ops::sift_col_unit_bytes;
use crate::store::types::CSiftSegEntry;
use crate::table::col::api::SiftColSchema;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
unsafe extern "C" {
    static TransactionXmin: u32;
}
fn gscan_mem_bytes(gs: &GscanState) -> u64 {
    // SAFETY: `gs.cxt` is a live memory context and each `s.src` is a live column source.
    unsafe {
        let mut total = MemoryContextMemAllocated(gs.cxt, true) as u64;
        for s in &gs.sources {
            total += sift_col_unit_bytes(s.src) as u64;
        }
        total
    }
}
pub(crate) fn schema_of_rs<'a>(
    rel: &HostRel,
    st: &'a F1TblRel,
    seg_entry: &CSiftSegEntry,
) -> Result<&'a SiftColSchema, SiftError> {
    let gen_id = seg_entry.generation;
    if let Some(cached) = gcache_schema_by_gen(st, gen_id) {
        return Ok(cached);
    }
    let cx = small_mcxt(c"sift_table segment layout")?;
    let seg = crate::dml::segment::OpenSegment::open(rel, seg_entry, Some(cx.mcxt()))?;
    // SAFETY: `seg` is open and owns a live `SiftColSchema`.
    let seg_sc = unsafe { &*seg.get().schema.cast::<SiftColSchema>() };
    let hash = u64::from(seg_sc.hash);
    let sc = match gcache_schema_by_hash(st, hash) {
        Some(sc) => sc,
        None => {
            let raw = crate::table::f2::pg::schema_create(st.cxt.get().cast(), seg_sc.cols.cast(), seg_sc.ncols)?;
            // SAFETY: `schema_create` allocates a live `SiftColSchema` in `st.cxt`.
            unsafe { raw.cast::<SiftColSchema>().as_ref() }
                .ok_or_else(|| SiftError::invariant("schema_create returned null"))?
        }
    };
    // SAFETY: both cached and newly copied schemas live in st.cxt.
    unsafe { gcache_schema_put(st, gen_id, hash, sc) };
    Ok(sc)
}
fn fetch_scan_rs(rel: &HostRel, st: &F1TblRel, sb: u32) -> Result<CachedGscan, SiftError> {
    let rel_ptr = rel.as_ptr();
    fcache_sweep_dropped(st, false);
    let dir_ver = st.dir_version();
    // SAFETY: `TransactionXmin` is a plain `u32` PostgreSQL global.
    let tx_xmin = unsafe { TransactionXmin };
    // SAFETY: `rel` is open.
    fcache_drain_if_invalid(st, dir_ver, tx_xmin, || unsafe { sift_dir_version(rel_ptr) })?;
    if let Some(existing) = fcache_find(st, sb) {
        return Ok(existing);
    }
    let pick = fcache_fit(st, sift_cache_scan_bytes() as u64, true, gscan_mem_bytes)?;
    fcache_evict_slot(st, pick)?;
    // SAFETY: `st.cxt` is the table's relcache memory context; `desc` and `st.dir` are live.
    let g = unsafe {
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.cxt.get());
        let desc = crate::table::f2::leaf_fast::relation_desc(rel_ptr.cast());
        gscan_begin_rs(rel, &*desc.cast(), st, &*st.dir.get(), None, sb)
    }?;
    Ok(fcache_install(st, pick, g, sb, dir_ver, tx_xmin))
}
pub(crate) fn fetch_trim_rs(st: &F1TblRel) -> Result<(), SiftError> {
    fcache_sweep_dropped(st, true);
    let _ = fcache_fit(st, sift_cache_scan_bytes() as u64, false, gscan_mem_bytes)?;
    Ok(())
}
pub(crate) fn group_locate_rs(
    rel: &HostRel,
    st: &F1TblRel,
    tid: CItemPointerData,
) -> Result<Option<(ScanPin, u32, u32)>, SiftError> {
    if !st.initialized.get() || u64::from(tid.block()) >= st.dir_next_vb() {
        return Ok(None);
    }
    let sb = tid.block() / SIFT_SB_PAGES;
    let entry = fetch_scan_rs(rel, st, sb)?;
    let mut scan = entry.try_borrow_mut().map_err(|_| SiftError::invariant("recursive point fetch"))?;
    let gs = scan.get_mut();
    let res = (|| -> Result<Option<(u32, u32)>, SiftError> {
        let Some((k, pos)) = find_tid_rs(gs, tid)? else {
            return Ok(None);
        };
        unit_load_rs(gs, k, sb)?;
        Ok(Some((gs.token, pos)))
    })();
    let _ = gscan_park_rs(gs);
    Ok(res?.map(|(tok, pos)| (scan.pin(), tok, pos)))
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
    let entry = fetch_scan_rs(rel, st, sb)?;
    let mut scan = entry.try_borrow_mut().map_err(|_| SiftError::invariant("recursive point fetch"))?;
    let gs = scan.get_mut();
    *rv = CSiftTblRowVer { key: tid_key(tid), ..CSiftTblRowVer::default() };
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
