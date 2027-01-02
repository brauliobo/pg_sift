//! Ported from `postgres/am/table/page.c`: F1 page edit/WAL helpers, `sift_inspect_pg_*`
//! accessors, F1 table cost hooks, `sift_f1_json_member`, and `sift_f1_delta_ops`.

use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::store::host::{InspectCache, InspectLimits, InspectPage, InspectRelation, InspectRuntime, PageEdit};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{Ordering, fence};
use sift_abi::HostRel;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
use sift_abi::handles::SiftPageEdit;
use sift_abi::pg::BLCKSZ;
use sift_page::page::{SiftPageOpaque, page_layout_ok, page_used};
use sift_pg_base::backend_cell::PgBackendRaw;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::guard::{copy_opt, cstr_or_empty, opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_col::host::types::CCacheKind;
use sift_pg_sys::pg as pg_sys;

const EDIT_FRAGS: usize = 11;
const SIFT_EDIT_PAGES: usize = 3;
const SIFT_PAGE_OPAQUE_OFFSET: usize = BLCKSZ - size_of::<SiftPageOpaque>();
const SIFT_SEG_VERS: u16 = 1024;
const SIFT_COL_FORMAT_VERS: u8 = 4;
const SIFT_COL_UNIT_MAX_ROWS: i64 = 74496;
const SIFT_COL_FORMAT_PRESENCE: i32 = 15;
const SIFT_SB_PAGES: u32 = 256;

#[repr(C)]
struct SiftColF1RelC {
    nconn: c_int,
    conn_found: [c_int; 8],
    policy: *mut u8,
    pagg: crate::pagg::types::SiftCPaggSpecC,
    hint: sift_pg_col::host::types::SiftCWbufHintC,
    cut: [c_int; 4],
    ncut: c_int,
    journal_tagatt: u16,
}

unsafe extern "C-unwind" {
    static sift_maintenance_naptime: c_int;
    static sift_col_unit_rows: c_int;
    static sift_format_version: c_int;
    static sift_async_maintenance: bool;
    static sift_col_format_minor: c_int;
    static mut sift_stat_v: [i64; 256];
    #[cfg(feature = "testing")]
    static sift_test_col_net: bool;
    #[cfg(feature = "testing")]
    static sift_test_space_error: bool;
    fn sift_tbl_priced_index_cost(
        root: *mut pg_sys::PlannerInfo,
        path: *mut pg_sys::IndexPath,
        loop_count: f64,
        startup: *mut f64,
        total: *mut f64,
        selectivity: *mut f64,
        correlation: *mut f64,
        pages: *mut f64,
        price: unsafe extern "C-unwind" fn(*mut pg_sys::PlannerInfo, *const pg_sys::IndexPath, f64, f64) -> f64,
    );
}

#[inline]
const fn sift_crun_key(store: u8, key: i64) -> i64 {
    if (store == SIFT_COLS_F4 || store == SIFT_COLS_F8) && key == -1 { 0 } else { key }
}

#[inline]
const fn sift_tbl_seg_unfrozen(e: &crate::store::types::CSiftSegEntry) -> bool {
    e.kind == SIFT_SEG_IMMUTABLE
        && ((e.flags & SIFT_SEG_VERS) != 0 || (e.format < SIFT_COL_FORMAT_VERS && e.reserved != 0))
}

unsafe extern "C" fn dc_oldest_cb(_ctx: *mut c_void) -> u64 {
    crate::store::dirchain_memo::sift_rs_f1_dirchain_memo_oldest()
}
unsafe extern "C" fn dc_evict_cb(_ctx: *mut c_void) -> bool {
    crate::store::dirchain_memo::sift_rs_f1_dirchain_memo_evict()
}
unsafe extern "C" fn dm_oldest_cb(_ctx: *mut c_void) -> u64 {
    crate::store::store::sift_rs_f1_dir_memo_oldest()
}
unsafe extern "C" fn dm_evict_cb(_ctx: *mut c_void) -> bool {
    crate::store::store::sift_rs_f1_dir_memo_evict()
}

#[repr(transparent)]
struct SyncCacheKind(CCacheKind);
unsafe impl Sync for SyncCacheKind {}

static DC_CACHE_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"core_dirchain".as_ptr(),
    oldest: Some(dc_oldest_cb),
    evict_one: Some(dc_evict_cb),
    evict_all: None,
    bytes: None,
    counts: ptr::null_mut(),
    ctx: ptr::null_mut(),
});
static DM_CACHE_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"core_dir_memo".as_ptr(),
    oldest: Some(dm_oldest_cb),
    evict_one: Some(dm_evict_cb),
    evict_all: None,
    bytes: None,
    counts: ptr::null_mut(),
    ctx: ptr::null_mut(),
});

#[inline]
fn page_opaque(page: &[u8; BLCKSZ]) -> SiftPageOpaque {
    unsafe { ptr::read_unaligned(page[SIFT_PAGE_OPAQUE_OFFSET..].as_ptr().cast::<SiftPageOpaque>()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_f1_page_edit_begin_raw(
    e: *mut SiftPageEdit,
    buf: i32,
    before: *mut c_char,
    headlen: usize,
) {
    unsafe {
        let page = pg_sys::BufferGetPage(buf).cast::<u8>();
        if pg_sys::CritSectionCount == 0 {
            pg_sys::XLogEnsureRecordSpace((SIFT_EDIT_PAGES - 1) as c_int, (SIFT_EDIT_PAGES * EDIT_FRAGS * 2) as c_int);
        }
        let ed = &mut *e.cast::<PageEdit>();
        ed.buf = buf;
        ed.page = page;
        ed.before = before.cast();
        ed.headlen = headlen;
        ed.lower = (*page.cast::<pg_sys::PageHeaderData>()).pd_lower;
        ed.extra_off = 0;
        ed.extra_len = 0;
        ed.special = page_opaque(&*page.cast::<[u8; BLCKSZ]>());
        copy_opt(page, before.cast::<u8>(), headlen);
        pg_sys::CritSectionCount += 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_page_edit_begin(e: *mut SiftPageEdit, buf: i32, headlen: usize) {
    unsafe {
        let ed = &mut *e.cast::<PageEdit>();
        let head_ptr = ed.head.as_mut_ptr().cast::<c_char>();
        sift_f1_page_edit_begin_raw(e, buf, head_ptr, headlen);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_page_edit_extra(e: *mut SiftPageEdit, off: usize, len: usize) {
    unsafe {
        let ed = &mut *e.cast::<PageEdit>();
        if len > ed.extra.len() || off > BLCKSZ - len {
            sift_pg_base::pg::error::callback_result(Err::<(), _>(sift_host::SiftError::invariant(
                "sift: the registered WAL edit region exceeds its size or page bounds",
            )));
        }
        ed.extra_off = off;
        ed.extra_len = len;
        if let (Some(dst), Some(src)) = (ed.extra.get_mut(..len), opt_slice(ed.page, BLCKSZ).get(off..off + len)) {
            dst.copy_from_slice(src);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_page_edit_end(index: *mut HostRel, e: *mut SiftPageEdit, n: c_int) {
    unsafe {
        let n = n as usize;
        let eds = opt_slice_mut(e.cast::<PageEdit>(), n);
        let mut frag = [[[0u16; 2]; EDIT_FRAGS]; SIFT_EDIT_PAGES];
        let mut nf = [0usize; SIFT_EDIT_PAGES];
        for i in 0..n {
            let page_arr = &*eds[i].page.cast::<[u8; BLCKSZ]>();
            let why = if !page_layout_ok(page_arr) {
                Some("the page is not laid out as a page of the index")
            } else if page_opaque(page_arr) != eds[i].special {
                Some("a byte of the special space changed")
            } else {
                None
            };
            if let Some(why) = why {
                let rel = index.cast::<pg_sys::RelationData>();
                let relname = cstr_lossy((*(*rel).rd_rel).relname.data.as_ptr());
                let blk = pg_sys::BufferGetBlockNumber(eds[i].buf);
                sift_pg_base::pg::error::callback_result(Err::<(), _>(
                    sift_host::SiftError::invariant(format!(
                        "sift index \"{relname}\": a change of block {blk} was refused"
                    ))
                    .with_detail(format!("{why}.")),
                ));
            }
            let new_lower = (*eds[i].page.cast::<pg_sys::PageHeaderData>()).pd_lower;
            nf[i] = crate::lane::lane::sift_rs_f1_edit_regions(
                PgRef::from_raw(eds[i].page),
                PgRef::from_raw(eds[i].before.cast_mut()),
                eds[i].headlen,
                eds[i].lower,
                new_lower,
                eds[i].extra_off,
                eds[i].extra_len,
                PgRef::from_raw(eds[i].extra.as_mut_ptr()),
                PgRef::from_raw(frag[i].as_mut_ptr()),
            ) as usize;
            pg_sys::MarkBufferDirty(eds[i].buf);
        }
        let rel = index.cast::<pg_sys::RelationData>();
        if (*(*rel).rd_rel).relpersistence == pg_sys::RELPERSISTENCE_PERMANENT as c_char
            && (pg_sys::wal_level >= pg_sys::WAL_LEVEL_REPLICA
                || ((*rel).rd_createSubid == 0 && (*rel).rd_firstRelfilelocatorSubid == 0))
        {
            pg_sys::XLogBeginInsert();
            for i in 0..n {
                pg_sys::XLogRegisterBuffer(i as u8, eds[i].buf, pg_sys::REGBUF_STANDARD as u8);
                let page_arr = &*eds[i].page.cast::<[u8; BLCKSZ]>();
                for &pair in frag[i].iter().take(nf[i]) {
                    pg_sys::XLogRegisterBufData(i as u8, pair.as_ptr().cast(), size_of::<[u16; 2]>() as u32);
                    if let Some(sub) = page_arr.get(usize::from(pair[0])..) {
                        pg_sys::XLogRegisterBufData(i as u8, sub.as_ptr().cast(), u32::from(pair[1]));
                    }
                }
            }
            let lsn = pg_sys::XLogInsert(pg_sys::RM_GENERIC_ID as u8, 0);
            for i in 0..n {
                let hdr = &mut *eds[i].page.cast::<pg_sys::PageHeaderData>();
                hdr.pd_lsn.xlogid = (lsn >> 32) as u32;
                hdr.pd_lsn.xrecoff = lsn as u32;
            }
        }
        for _ in 0..n {
            pg_sys::CritSectionCount -= 1;
        }
    }
}

pub(crate) fn inspect_relation_rs(a: &mut InspectRelation) {
    unsafe {
        let rel = a.p0.cast::<pg_sys::RelationData>();
        if !a.p1.is_null() && a.u0 > 0 {
            let src = cstr_or_empty((*(*rel).rd_rel).relname.data.as_ptr()).as_bytes();
            let n = src.len().min((a.u0 as usize).saturating_sub(1));
            let dst = opt_slice_mut(a.p1.cast::<u8>(), a.u0 as usize);
            dst[..n].copy_from_slice(&src[..n]);
            dst[n] = 0;
        }
        a.n0 = (*rel).rd_id;
        a.n1 = (*rel).rd_locator.relNumber;
        a.n2 = (*rel).rd_locator.spcOid;
        a.n3 = (*rel).rd_locator.dbOid;
        let rrel = &*(*rel).rd_rel;
        a.b0 = rrel.relkind == pg_sys::RELKIND_INDEX as c_char;
        a.b1 = (*rel).rd_createSubid != 0 || (*rel).rd_firstRelfilelocatorSubid != 0;
        a.b2 = rrel.relkind == pg_sys::RELKIND_PARTITIONED_INDEX as c_char;
        a.b3 = rrel.relam == crate::host::sift_catalog().am;
        a.i0 = if !(*rel).rd_index.is_null() { i64::from((*(*rel).rd_index).indrelid) } else { 0 };
        a.i1 = i64::from(rrel.relpersistence == pg_sys::RELPERSISTENCE_TEMP as c_char)
            | if rrel.relkind == pg_sys::RELKIND_INDEX as c_char && !(*(*rel).rd_index).indisready { 2 } else { 0 };
    }
}

pub(crate) fn inspect_page_rs(a: &mut InspectPage) {
    unsafe {
        let buf = a.i0 as i32;
        let p = pg_sys::BufferGetPage(buf).cast::<u8>();
        let arr = &*p.cast::<[u8; BLCKSZ]>();
        let is_new = (*p.cast::<pg_sys::PageHeaderData>()).pd_upper == 0;
        a.p0 = p.cast();
        a.n0 = pg_sys::BufferGetBlockNumber(buf);
        a.n1 = if is_new { 0 } else { page_used(arr) as u32 };
        a.b0 = page_layout_ok(arr);
        a.b1 = is_new;
    }
}

pub(crate) fn inspect_limits_rs(a: &mut InspectLimits) {
    unsafe {
        a.u0 = pg_sys::work_mem as u64;
        a.i0 = crate::table::am::col_opts::opt_limit(c"max_segments", a.i0);
        a.i1 = i64::from(sift_maintenance_naptime) * 1000;
        a.i2 = i64::from(sift_col_unit_rows);
        a.i3 = crate::table::am::col_opts::opt_limit(c"unit_rows", SIFT_COL_UNIT_MAX_ROWS);
        a.n0 = sift_format_version as u32;
        a.n1 = pg_sys::MyProcNumber as u32;
        a.n2 = SIFT_SB_PAGES;
        a.b0 = sift_async_maintenance;
        let is_par = pg_sys::ParallelWorkerNumber >= 0;
        a.b1 = pg_sys::IsUnderPostmaster && !is_par && !pg_sys::RecoveryInProgress();
        a.b2 = pg_sys::MyBackendType == pg_sys::BackendType::B_BG_WORKER;
        a.b3 = is_par;
    }
}

pub(crate) fn inspect_cache_rs(a: &mut InspectCache) {
    unsafe {
        crate::host::sift_cache_register(if a.n0 == 0 { &DC_CACHE_KIND.0 } else { &DM_CACHE_KIND.0 });
    }
}

#[repr(C)]
struct HotLink {
    key: u64,
    pred: u64,
}

pub(crate) fn inspect_runtime_rs(a: &mut InspectRuntime) {
    unsafe {
        match a.n0 {
            0 => pg_sys::InterruptHoldoffCount += 1,
            1 => {
                pg_sys::InterruptHoldoffCount -= 1;
                if pg_sys::InterruptPending != 0 && pg_sys::InterruptHoldoffCount == 0 {
                    pg_sys::ProcessInterrupts();
                }
            }
            2 => fence(Ordering::Acquire),
            3 => a.p0 = pg_sys::CurrentMemoryContext.cast(),
            4 => {
                let prev = pg_sys::CurrentMemoryContext;
                pg_sys::CurrentMemoryContext = a.p1.cast();
                a.p0 = prev.cast();
            }
            5 => {
                let mut elevel = a.i0 as c_int;
                if elevel == pg_sys::DEBUG2 as c_int
                    && pg_sys::MyBackendType == pg_sys::BackendType::B_AUTOVAC_WORKER
                    && pg_sys::Log_autovacuum_min_duration >= 0
                {
                    elevel = pg_sys::LOG as c_int;
                } else if elevel == pg_sys::DEBUG2 as c_int && !pg_sys::ActivePortal.is_null() {
                    let stmts = (*pg_sys::ActivePortal).stmts;
                    if !stmts.is_null() {
                        for cell in opt_slice((*stmts).elements, (*stmts).length.max(0) as usize) {
                            let ps = cell.ptr_value.cast::<pg_sys::PlannedStmt>();
                            if !ps.is_null()
                                && (*ps).type_ == pg_sys::NodeTag::T_PlannedStmt
                                && !(*ps).utilityStmt.is_null()
                                && (*(*ps).utilityStmt).type_ == pg_sys::NodeTag::T_VacuumStmt
                            {
                                let opts = (*(*ps).utilityStmt.cast::<pg_sys::VacuumStmt>()).options;
                                if !opts.is_null() {
                                    for ocell in opt_slice((*opts).elements, (*opts).length.max(0) as usize) {
                                        let opt = ocell.ptr_value.cast::<pg_sys::DefElem>();
                                        if cstr_or_empty((*opt).defname) == "verbose" && pg_sys::defGetBoolean(opt) {
                                            elevel = pg_sys::INFO as c_int;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                a.i0 = i64::from(elevel);
            }
            6 => {
                #[cfg(feature = "testing")]
                crate::store::upd::sift_store_space_test_point(a.i0 as i32);
            }
            7 => {
                let r = a.p0.cast::<pg_sys::RelationData>();
                let tag = pg_sys::LOCKTAG {
                    locktag_field1: (*r).rd_lockInfo.lockRelId.dbId,
                    locktag_field2: (*r).rd_lockInfo.lockRelId.relId,
                    locktag_field3: 0,
                    locktag_field4: 0,
                    locktag_type: pg_sys::LOCKTAG_RELATION as u8,
                    locktag_lockmethodid: 1,
                };
                a.b0 = !pg_sys::RecoveryInProgress()
                    && crate::host::sift_inspect_lock_busy(
                        (&raw const tag).cast(),
                        pg_sys::ShareUpdateExclusiveLock as i32,
                    );
            }
            8 => {}
            9 => {
                let l = pg_sys::hash_search(
                    a.p0.cast(),
                    (&raw const a.u0).cast(),
                    pg_sys::HASHACTION::HASH_FIND,
                    ptr::null_mut(),
                )
                .cast::<HotLink>();
                a.b0 = !l.is_null();
                if !l.is_null() {
                    a.u1 = (*l).pred;
                }
            }
            10 => crate::host::sift_mem_delete_release(a.p0.cast()),
            11 => {
                let st = &mut *a.p0.cast::<pg_sys::IndexBulkDeleteResult>();
                st.num_index_tuples += a.i0 as f64;
                st.tuples_removed += a.i1 as f64;
            }
            12 => {
                #[cfg(feature = "testing")]
                {
                    a.b0 = sift_test_col_net;
                    a.b1 = sift_test_space_error;
                    a.b2 = pg_sys::XactLastRecEnd != 0;
                    a.u0 = pg_sys::XactLastRecEnd;
                }
                #[cfg(not(feature = "testing"))]
                {
                    a.b0 = true;
                    a.b1 = false;
                }
            }
            13 => a.b0 = crate::host::sift_in_backoff(a.p0.cast()),
            15 => {
                let seg = &*a.p0.cast::<crate::seg::SiftColSegmentC>();
                a.p1 = seg.schema.cast_mut().cast();
                a.p2 = seg.cut.as_ptr().cast_mut().cast();
                a.n1 = seg.nsb;
                a.n2 = seg.ncut as u32;
                a.n3 = (*seg.schema).ncols() as u32;
                a.i0 = if !seg.hdr.is_null() { i64::from((*seg.hdr).nextents) } else { 0 };
            }
            16 => {
                let seg = &*a.p0.cast::<crate::seg::SiftColSegmentC>();
                a.n1 = opt_slice(seg.sbdir, seg.nsb as usize)[a.n2 as usize].nrows;
            }
            17 => {
                let sc = &*a.p0.cast::<crate::table::col::api::SiftColSchema>();
                let col = &sc.cols()[a.n1 as usize];
                a.n2 = u32::from(col.store);
                a.i0 = sift_crun_key(col.store, a.i1);
            }
            18 => {
                let rel = &*a.p0.cast::<sift_pg_col::am::index_options::CSiftColRel>();
                let f1 = &*rel.f1.cast::<SiftColF1RelC>();
                let sc = &*rel.schema.cast::<crate::table::col::api::SiftColSchema>();
                a.p1 = f1.cut.as_ptr().cast_mut().cast();
                a.p2 = sc.cols().as_ptr().cast_mut().cast();
                a.i0 = i64::from(f1.ncut);
                a.i1 = size_of::<crate::table::col::api::SiftColDef>() as i64;
            }
            19 => {
                a.p1 = crate::dml::c_prims::rd_at::<*mut c_void>(a.p0.cast::<u8>(), crate::dml::c_prims::rel_off::DIR);
            }
            20 => {
                let idx = a.p0.cast::<HostRel>();
                a.b0 = sift_pg_col::am::index_api::sift_col_is_index(idx) && {
                    let r = &*sift_pg_col::am::index_api::sift_col_rel(idx)
                        .cast::<sift_pg_col::am::index_options::CSiftColRel>();
                    let f1 = &*r.f1.cast::<SiftColF1RelC>();
                    f1.ncut > 0 && sift_col_format_minor >= SIFT_COL_FORMAT_PRESENCE
                };
            }
            26 => {
                let idx = a.n1 as usize;
                sift_stat_v[idx] += a.i0;
                crate::host::sift_stats_share(a.n1 as i32, a.i0);
            }
            27 => a.b0 = sift_tbl_seg_unfrozen(&*a.p0.cast()),
            _ => {}
        }
    }
}

/* ---- F1 table cost hooks ---- */

static F1_PREV_PATHLIST_HOOK: PgBackendRaw<pg_sys::set_rel_pathlist_hook_type> = PgBackendRaw::new(None);
static F1_PREV_RELINFO_HOOK: PgBackendRaw<pg_sys::get_relation_info_hook_type> = PgBackendRaw::new(None);

unsafe fn f1_tbl_vector_price(root: *mut pg_sys::PlannerInfo, rel: *const pg_sys::RelOptInfo) -> (f64, f64) {
    unsafe {
        let rti = (*rel).relid as usize;
        let relid = (*opt_slice((*root).simple_rte_array, rti + 1)[rti]).relid;
        let mut used: *mut pg_sys::Bitmapset = ptr::null_mut();
        let (mut bu, mut fu) = (0.0f64, 0.0f64);
        pg_sys::pull_varattnos((*(*rel).reltarget).exprs.cast(), (*rel).relid, &raw mut used);
        let br = (*rel).baserestrictinfo;
        if !br.is_null() {
            for cell in opt_slice((*br).elements, (*br).length.max(0) as usize) {
                let ri = cell.ptr_value.cast::<pg_sys::RestrictInfo>();
                pg_sys::pull_varattnos((*ri).clause.cast(), (*rel).relid, &raw mut used);
            }
        }
        let first_low = pg_sys::FirstLowInvalidHeapAttributeNumber as i32;
        let last = if pg_sys::bms_is_member(-first_low, used) {
            i32::from((*rel).max_attr)
        } else {
            (pg_sys::bms_prev_member(used, -1) + first_low).max(0)
        };
        for a in 1..=last {
            let tp = pg_sys::SearchSysCache2(pg_sys::SysCacheIdentifier::ATTNUM, relid as usize, a as usize);
            if tp.is_null() {
                continue;
            }
            let att = pg_sys::GETSTRUCT::<pg_sys::FormData_pg_attribute>(tp);
            if !(*att).attisdropped {
                let k: u8 = if (*att).attlen > 0 {
                    0
                } else if pg_sys::TypeCategory((*att).atttypid) == pg_sys::TYPCATEGORY_STRING as c_char {
                    1
                } else {
                    2
                };
                let mut d = 0.0f64;
                if k == 1 {
                    let stp = pg_sys::SearchSysCache3(
                        pg_sys::SysCacheIdentifier::STATRELATTINH,
                        relid as usize,
                        a as usize,
                        0,
                    );
                    let valid = !stp.is_null();
                    let stad = if valid {
                        f64::from((*pg_sys::GETSTRUCT::<pg_sys::FormData_pg_statistic>(stp)).stadistinct)
                    } else {
                        0.0
                    };
                    d = crate::store::eng_tbl::sift_rs_f1_tbl_cost_cb(
                        0,
                        stad,
                        (*rel).tuples,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        valid,
                    );
                    if valid {
                        pg_sys::ReleaseSysCache(stp);
                    }
                }
                bu = crate::store::eng_tbl::sift_rs_f1_tbl_cost_cb(1, f64::from(k), d, bu, fu, 0.0, 0.0, false);
                fu = crate::store::eng_tbl::sift_rs_f1_tbl_cost_cb(2, f64::from(k), d, bu, fu, 0.0, 0.0, false);
            }
            pg_sys::ReleaseSysCache(tp);
        }
        (bu, fu)
    }
}

unsafe extern "C-unwind" fn f1_tbl_scan_price(
    root: *mut pg_sys::PlannerInfo,
    path: *const pg_sys::IndexPath,
    rows: f64,
    corr: f64,
) -> f64 {
    unsafe {
        let rel = (*(*path).indexinfo).rel;
        let is_ios = (*path).path.pathtype == pg_sys::NodeTag::T_IndexOnlyScan;
        let (bu, fu) = if !is_ios { f1_tbl_vector_price(root, rel) } else { (0.0, 0.0) };
        crate::store::eng_tbl::sift_rs_f1_tbl_cost_cb(
            3,
            f64::from((*rel).allvisfrac),
            (*rel).tuples,
            rows,
            corr,
            bu,
            fu,
            is_ios,
        )
    }
}

unsafe extern "C-unwind" fn f1_tbl_bm_price(
    root: *mut pg_sys::PlannerInfo,
    path: *const pg_sys::IndexPath,
    rows: f64,
    _corr: f64,
) -> f64 {
    unsafe {
        let rel = (*(*path).indexinfo).rel;
        let (bu, _) = f1_tbl_vector_price(root, rel);
        crate::store::eng_tbl::sift_rs_f1_tbl_cost_cb(4, (*rel).tuples, rows, bu, 0.0, 0.0, 0.0, false)
    }
}

unsafe extern "C-unwind" fn f1_tbl_icost(
    r: *mut pg_sys::PlannerInfo,
    p: *mut pg_sys::IndexPath,
    l: f64,
    s: *mut f64,
    t: *mut f64,
    sel: *mut f64,
    c: *mut f64,
    pg: *mut f64,
) {
    unsafe { sift_tbl_priced_index_cost(r, p, l, s, t, sel, c, pg, f1_tbl_scan_price) };
}

unsafe extern "C-unwind" fn f1_tbl_bcost(
    r: *mut pg_sys::PlannerInfo,
    p: *mut pg_sys::IndexPath,
    l: f64,
    s: *mut f64,
    t: *mut f64,
    sel: *mut f64,
    c: *mut f64,
    pg: *mut f64,
) {
    unsafe { sift_tbl_priced_index_cost(r, p, l, s, t, sel, c, pg, f1_tbl_bm_price) };
}

unsafe extern "C-unwind" fn f1_tbl_price_reads_hook(
    root: *mut pg_sys::PlannerInfo,
    relid: u32,
    inhparent: bool,
    rel: *mut pg_sys::RelOptInfo,
) {
    unsafe {
        if let Some(prev) = *F1_PREV_RELINFO_HOOK.as_ptr() {
            prev(root, relid, inhparent, rel);
        }
        if !crate::table::am::router::sift_tbl_is_f1_oid(relid) {
            return;
        }
        let mut halves: *mut pg_sys::List = ptr::null_mut();
        let ixlist = (*rel).indexlist;
        if !ixlist.is_null() {
            for cell in opt_slice((*ixlist).elements, (*ixlist).length.max(0) as usize) {
                let index = cell.ptr_value.cast::<pg_sys::IndexOptInfo>();
                if (*index).amhasgettuple && (*index).amhasgetbitmap {
                    let half = pg_sys::palloc0(size_of::<pg_sys::IndexOptInfo>()).cast::<pg_sys::IndexOptInfo>();
                    copy_opt(index, half, 1);
                    (*half).amhasgettuple = false;
                    (*half).amcostestimate = Some(f1_tbl_bcost);
                    (*index).amhasgetbitmap = false;
                    halves = pg_sys::lappend(halves, half.cast());
                }
                (*index).amcostestimate = Some(if (*index).amhasgettuple { f1_tbl_icost } else { f1_tbl_bcost });
            }
        }
        (*rel).indexlist = pg_sys::list_concat((*rel).indexlist, halves);
    }
}

unsafe fn f1_tbl_seq_scan(
    root: *mut pg_sys::PlannerInfo,
    rel: *mut pg_sys::RelOptInfo,
    outer: pg_sys::Relids,
    workers: c_int,
) -> *mut pg_sys::Path {
    unsafe {
        let path = pg_sys::create_seqscan_path(root, rel, outer, workers);
        (*path).total_cost += crate::store::eng_tbl::sift_rs_f1_tbl_cost_cb(
            5,
            (*rel).tuples,
            (*path).rows,
            (*rel).rows,
            0.0,
            0.0,
            0.0,
            false,
        );
        path
    }
}

unsafe extern "C-unwind" fn f1_set_rel_pathlist(
    root: *mut pg_sys::PlannerInfo,
    rel: *mut pg_sys::RelOptInfo,
    rti: u32,
    rte: *mut pg_sys::RangeTblEntry,
) {
    unsafe {
        if (*rte).rtekind == pg_sys::RTEKind::RTE_RELATION
            && !(*rte).inh
            && (*rte).tablesample.is_null()
            && !pg_sys::is_dummy_rel(rel)
            && crate::table::am::router::sift_tbl_is_f1_oid((*rte).relid)
        {
            let outer = (*rel).lateral_relids;
            let workers = pg_sys::compute_parallel_worker(
                rel,
                f64::from((*rel).pages),
                -1.0,
                pg_sys::max_parallel_workers_per_gather,
            );
            (*rel).pathlist = ptr::null_mut();
            (*rel).partial_pathlist = ptr::null_mut();
            if !pg_sys::create_tidscan_paths_compat(root, rel) {
                pg_sys::add_path(rel, f1_tbl_seq_scan(root, rel, outer, 0));
                if (*rel).consider_parallel && outer.is_null() && workers > 0 {
                    pg_sys::add_partial_path(rel, f1_tbl_seq_scan(root, rel, ptr::null_mut(), workers));
                }
                pg_sys::create_index_paths(root, rel);
            }
        }
        if let Some(prev) = *F1_PREV_PATHLIST_HOOK.as_ptr() {
            prev(root, rel, rti, rte);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_tbl_f1_cost_init() {
    unsafe {
        *F1_PREV_RELINFO_HOOK.as_ptr() = pg_sys::get_relation_info_hook;
        pg_sys::get_relation_info_hook = Some(f1_tbl_price_reads_hook);
        *F1_PREV_PATHLIST_HOOK.as_ptr() = pg_sys::set_rel_pathlist_hook;
        pg_sys::set_rel_pathlist_hook = Some(f1_set_rel_pathlist);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_f1_json_member(doc: usize, key: *const c_char) -> *mut pg_sys::Jsonb {
    unsafe {
        let jb = pg_sys::pg_detoast_datum(doc as *mut pg_sys::varlena).cast::<pg_sys::Jsonb>();
        if ((*jb).root.header & 0x4000_0000) == 0 {
            return ptr::null_mut();
        }
        let mut jv = core::mem::MaybeUninit::<pg_sys::JsonbValue>::zeroed();
        let len = cstr_or_empty(key).len() as c_int;
        if pg_sys::getKeyJsonValueFromContainer(&raw mut (*jb).root, key, len, jv.as_mut_ptr()).is_null() {
            return ptr::null_mut();
        }
        pg_sys::JsonbValueToJsonb(jv.as_mut_ptr())
    }
}

/* ---- F1 delta ops ---- */

#[repr(C)]
#[derive(Debug)]
pub struct SiftDeltaOps {
    pub open: Option<unsafe extern "C-unwind" fn(*mut crate::abi::src::SiftDeltaReaderC, *const u8)>,
    pub next: Option<unsafe extern "C-unwind" fn(*mut crate::abi::src::SiftDeltaReaderC) -> *const u8>,
    pub changes: Option<unsafe extern "C-unwind" fn(*const u8, u32) -> *const u8>,
    pub close: Option<unsafe extern "C-unwind" fn(*mut crate::abi::src::SiftDeltaReaderC)>,
    pub writer: *const u8,
}
unsafe impl Sync for SiftDeltaOps {}

unsafe extern "C-unwind" fn f1_delta_open(r: *mut crate::abi::src::SiftDeltaReaderC, b: *const u8) {
    unsafe {
        let s_ptr = (*r).source;
        let src = crate::leaf::reader_exports::sift_f1_open_reader(
            PgRef::from_raw(s_ptr.cast()),
            b.cast::<crate::abi::ws::SiftF1RangeC>().as_ref(),
        );
        (*s_ptr.cast::<crate::abi::src::SiftF1SrcC<'_>>()).set_src(src);
    }
}

unsafe extern "C-unwind" fn f1_delta_next(r: *mut crate::abi::src::SiftDeltaReaderC) -> *const u8 {
    unsafe {
        let s = &mut *(*r).source.cast::<crate::abi::src::SiftF1SrcC<'_>>();
        s.delta_next_unit().cast()
    }
}

unsafe extern "C-unwind" fn f1_delta_changes(source: *const u8, unit: u32) -> *const u8 {
    unsafe {
        let s = &*source.cast::<crate::abi::src::SiftF1SrcC<'_>>();
        s.delta_live_bits(unit).cast()
    }
}

unsafe extern "C-unwind" fn f1_delta_close(r: *mut crate::abi::src::SiftDeltaReaderC) {
    unsafe {
        let s = &mut *(*r).source.cast::<crate::abi::src::SiftF1SrcC<'_>>();
        s.delta_close_reader();
    }
}

#[unsafe(no_mangle)]
pub static sift_f1_delta_ops: SiftDeltaOps = SiftDeltaOps {
    open: Some(f1_delta_open),
    next: Some(f1_delta_next),
    changes: Some(f1_delta_changes),
    close: Some(f1_delta_close),
    writer: ptr::null(),
};
