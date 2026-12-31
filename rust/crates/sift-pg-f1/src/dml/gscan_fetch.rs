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
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
unsafe extern "C" {
    static TransactionXmin: u32;
}
fn sweep_dropped(st: &F1TblRel, force: bool) {
    // SAFETY: fetch cache tracks live dropped `GscanState` pointers; deleting `cxt` frees unreferenced ones once.
    sift_rs_f1_fcache_sweep_dropped(
        st.as_host(),
        force,
        |p| unsafe { (*p.cast::<GscanState>()).refs == 0 },
        |p| unsafe { sift_cache_delete_context((*p.cast::<GscanState>()).cxt) },
    );
}
pub(crate) fn schema_of_rs<'a>(
    rel: &HostRel,
    st: &'a F1TblRel,
    seg_entry: &CSiftSegEntry,
) -> Result<&'a SiftColSchema, SiftError> {
    let st_raw = st.as_host();
    let gen_id = seg_entry.generation;
    let cached = sift_rs_f1_gcache_schema_by_gen(st_raw, gen_id);
    if !cached.is_null() {
        // SAFETY: cached schemas are allocated in `st.cxt` and live as long as `st`.
        return Ok(unsafe { &*cached.cast() });
    }
    let cx = small_mcxt(c"sift_table segment layout")?;
    let seg =
        crate::dml::stor_direct::cseg_open(rel.as_ptr().cast(), ptr::from_ref(seg_entry).cast(), cx.mcxt().as_ptr())?;
    let step = (|| -> Result<&'a SiftColSchema, SiftError> {
        // SAFETY: `seg` is open and owns a live `SiftColSchema`; `sc` is allocated in `st.cxt`.
        let seg_sc = unsafe { &*(*seg).schema.cast::<SiftColSchema>() };
        let hash = u64::from(seg_sc.hash);
        let mut sc = sift_rs_f1_gcache_schema_by_hash(st_raw, hash);
        if sc.is_null() {
            sc = crate::table::f2::pg::schema_create(
                st.cxt.get().cast(),
                seg_sc.cols().as_ptr().cast_mut().cast(),
                seg_sc.ncols_raw(),
            )?
            .cast();
        }
        sift_rs_f1_gcache_schema_put(st_raw, gen_id, hash, sc.cast());
        // SAFETY: `sc` is allocated in `st.cxt` and lives as long as `st`.
        Ok(unsafe { &*sc.cast() })
    })();
    let _ = crate::dml::stor_direct::cseg_close(seg);
    step
}
unsafe fn fetch_drop_scan_rs(st: &F1TblRel, g: *mut GscanState) -> Result<(), SiftError> {
    // SAFETY: `g` is a live `GscanState` taken from the fetch cache.
    if unsafe { (*g).refs } > 0 {
        sift_rs_f1_fcache_push_dropped(st.as_host(), g.cast());
    }
    unsafe { gscan_end_rs(g) }
}
fn fetch_fit_rs(st: &F1TblRel, begin: bool) -> Result<c_int, SiftError> {
    let st_raw = st.as_host();
    loop {
        let slots = sift_rs_f1_fcache_slots(st_raw);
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
        let res = sift_rs_f1_fcache_pick(st_raw, &bytes, budget, begin);
        if res >= 0 {
            return Ok(res);
        }
        let g = sift_rs_f1_fcache_take(st_raw, -res - 1);
        if !g.is_null() {
            // SAFETY: `g` was just removed from the fetch cache.
            unsafe { fetch_drop_scan_rs(st, g.cast())? };
        }
    }
}
fn fetch_scan_rs(rel: &HostRel, st: &F1TblRel, sb: u32) -> Result<*mut GscanState, SiftError> {
    let rel_ptr = rel.as_ptr();
    let st_raw = st.as_host();
    sweep_dropped(st, false);
    let dir_ver = st.dir_version();
    // SAFETY: `TransactionXmin` is a plain `u32` PostgreSQL global.
    let tx_xmin = unsafe { TransactionXmin };
    // SAFETY: `rel` is open.
    let valid = sift_rs_f1_fcache_valid(st_raw, dir_ver, tx_xmin, || unsafe { sift_dir_version(rel_ptr) });
    if !valid {
        for g in sift_rs_f1_fcache_drain_all(st_raw) {
            // SAFETY: `g` was drained from the fetch cache.
            unsafe { fetch_drop_scan_rs(st, g.cast())? };
        }
    }
    let existing = sift_rs_f1_fcache_find(st_raw, sb);
    if !existing.is_null() {
        return Ok(existing.cast());
    }
    let pick = fetch_fit_rs(st, true)?;
    let prev = sift_rs_f1_fcache_take(st_raw, pick);
    if !prev.is_null() {
        // SAFETY: `prev` was evicted from slot `pick`.
        unsafe { fetch_drop_scan_rs(st, prev.cast())? };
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
    sift_rs_f1_fcache_install(st_raw, pick, g.cast(), sb, dir_ver, tx_xmin);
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
            rv.tuple = row_tuple_rs(gs, pos, key_tid(rv.key))?.cast();
        }
        Ok(true)
    })();
    let _ = gscan_park_rs(gs);
    res
}
