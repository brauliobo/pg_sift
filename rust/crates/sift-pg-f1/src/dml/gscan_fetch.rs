use crate::dml::c_prims::{sift_dir_version, small_mcxt};
use crate::dml::core_orch::F1TblRel;
use crate::dml::gcache::{
    CachedGscan, fcache_drain_if_invalid, fcache_evict_slot, fcache_find, fcache_fit, fcache_install,
    fcache_sweep_dropped, gcache_schema_by_gen, gcache_schema_by_hash, gcache_schema_put, with_cached_scan,
};
use crate::dml::gscan_exec::{
    GroupDirectory, ScanPin, find_tid_rs, gscan_begin_rs, gscan_park_rs, row_tuple_rs, unit_load_rs,
};
use crate::dml::leaf::{SIFT_SB_PAGES, key_tid, tid_key};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::host::sift_cache_scan_bytes;
use crate::store::types::CSiftSegEntry;
use crate::table::col::api::SiftColSchema;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
unsafe extern "C" {
    static TransactionXmin: u32;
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
    let seg_sc = crate::abi::F1SchemaView::from_ref(seg.get().schema());
    let hash = u64::from(seg_sc.raw().hash);
    let sc = match gcache_schema_by_hash(st, hash) {
        Some(sc) => sc,
        None => {
            let raw = crate::table::f2::pg::schema_create(
                st.context().as_ptr().cast(),
                seg_sc.cols().as_ptr().cast_mut().cast(),
                seg_sc.ncols() as i32,
            )?;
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
    fcache_drain_if_invalid(st, dir_ver, tx_xmin, || {
        sift_pg_base::fault_point!();
        // SAFETY: `rel` is open.
        unsafe { sift_dir_version(rel_ptr) }
    })?;
    if let Some(existing) = fcache_find(st, sb) {
        return Ok(existing);
    }
    let pick = fcache_fit(st, sift_cache_scan_bytes() as u64, true, |scan| scan.memory_bytes())?;
    fcache_evict_slot(st, pick)?;
    // SAFETY: `st.cxt` is the table's relcache memory context; `desc` is live.
    let g = unsafe {
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.context().as_ptr());
        let desc = crate::table::f2::leaf_fast::relation_desc(rel);
        gscan_begin_rs(rel, desc, st, GroupDirectory::Point(sb), None)
    }?;
    Ok(fcache_install(st, pick, g, sb, dir_ver, tx_xmin))
}
pub(crate) fn fetch_trim_rs(st: &F1TblRel) -> Result<(), SiftError> {
    fcache_sweep_dropped(st, true);
    let _ = fcache_fit(st, sift_cache_scan_bytes() as u64, false, |scan| scan.memory_bytes())?;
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
    with_cached_scan(&entry, |scan| {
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
    })?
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
    with_cached_scan(&entry, |scan| {
        sift_pg_base::fault_point!();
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
                rv.tuple = Some(row_tuple_rs(gs, pos, key_tid(rv.key))?);
            }
            Ok(true)
        })();
        let _ = gscan_park_rs(gs);
        res
    })?
}
