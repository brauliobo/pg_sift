//! Maintenance, rollup, visibility, wbuf/lane, segment, and test leaf exports
//! formerly in `postgres/am/col/jitter.c`.

use super::{
    ACCESS_SHARE_LOCK, ARENA_FAILED_PG, ARENA_NAME, B3ArenaHead, B3RefFetchEnv, F1_STORE_OPS, HEAP_TABLE_AM_OID,
    HEAP_XMIN_FROZEN, INDEX_MAX_KEYS, R3_DEAD_KIND, R3_GKEPT_KIND, R3_UNIT_SPARE_KIND, RLS_ENABLED, ROLLUP_SHARED,
    SIFT_BUF_LOCK_SHARE, SIFT_COLO_NOACL, SIFT_PAGE_DATA_OFFSET, SIFT_PAGG_DEF_GROUPS, SIFT_PT_WBUFDATA,
    SIFT_WAIT_ARENA, SIZEOF_HEAP_TUPLE_HEADER, SiftColDictRaw, SiftDirSnapshotRaw, WBUF_LOOKUP_KIND, WBUF_SETS_KIND,
    WRITTEN_RING_COUNT, arena_exit_cb, arena_init_cb, f1_next_tramp, fill_piece_cb, has_rows_cb, or_ovf_cb,
    quarter_unit_cb, r3_dict_full, r3_dict_load, r3_hook_batch, r3_hook_end, r3_hook_scope_journals,
    r3_hook_scope_stamp, r3_hook_stamp, r3_lazy_get, r3_look_find, r3_look_match, r3_look_match_blocks, r3_look_str,
    r3_probe_close, r3_probe_key, r3_probe_ok, r3_probe_open, r3_unit_view_fill, raise_damage_index, raise_pg_err,
    rollup_init, seg_init_cb, seg_roots_now, set_ref_cb, sift_col_make_row, sift_col_wbuf_key_range, sift_gprobe_close,
    sift_gprobe_key, sift_gprobe_ok, sift_gprobe_open, vis_counters, vis_filter_page, vis_sb_mask, vis_stream,
    worker_exit_cb,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_plan::plan::pb::exports::sift_scope_specs;
use sift_pg_agg_plan::plan::scope::keymap::sift_keymap_transient;
use sift_pg_agg_plan_cold::plan::quarantine::pg::sift_quarantine_net;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{externs as pg_externs, pg_try_eb, server as pg_server};
use sift_pg_base::sys::{pg, pg_layout};
use sift_pg_bm25::planner_maintenance::hook_callbacks::sift_maint_worker_failed;
use sift_pg_col::am::index_api::{sift_col_rel, sift_col_rel_private};
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::host::types::{DictLookC, SiftCDictLookC, SiftCUnitViewC, SiftColFillC, SiftScopeFillHeadC};
use sift_pg_col::scope::tramps::{sift_scope_hop_index, sift_scope_relation_index};
use sift_pg_col::types::sift_cseg_dict_cached;
use sift_pg_f1::abi::src::{SiftAggSourceC, SiftF1SrcC};
use sift_pg_f1::build::pg::choices_par::sift_col_index_ref;
use sift_pg_f1::engine::pg::src_docs::sift_f1_src_raise;
use sift_pg_f1::lane::live::{sift_live_write, sift_seg_mark_dirty};
use sift_pg_f1::lane::write::{sift_lane_grow, sift_lane_read_locked};
use sift_pg_f1::leaf::pg_store::{SiftColF1RelC, sift_col_key_cut_rel};
use sift_pg_f1::leaf::reader_exports::sift_f1_src_fetch;
use sift_pg_f1::leaf::reader_vtables::{sift_b3_f1_close, sift_b3_f1_granules};
use sift_pg_f1::root::rollup_driver::sift_rs_rollup_tx_body;
use sift_pg_f1::scan::SiftColVisibilityC;
use sift_pg_f1::seg::SiftColSegmentC;
use sift_pg_f1::store::abi::sift_dir_update;
use sift_pg_f1::store::entry::sift_store_check_page;
use sift_pg_f1::store::ops::CSiftDirChange;
use sift_pg_f1::store::page_edit::{sift_page_edit_begin, sift_page_edit_end};
use sift_pg_f1::tomb::entry::{sift_lane_rotate, sift_lane_seal};
use sift_pg_f1::wbuf::core_wbuf::wbuf_put_piece;
use sift_pg_runtime::crt::cachebudget_evict::sift_cache_register;
use sift_pg_runtime::crt::cachebudget_ops::sift_cache_delete_context;
use sift_pg_runtime::crt::host::cache_prog::{sift_cache_create_context, sift_cache_create_context_in};
use sift_pg_runtime::crt::host::io_stream::sift_sw_begin;
use sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create;
use sift_pg_runtime::crt::host::shm_budget::sift_shm_register_before_exit;
use sift_pg_runtime::crt::host::store::sift_store_ops_register;
use sift_pg_runtime::crt::host::worker_par::sift_check_maintain;
use sift_pg_runtime::crt::memtrack::sift_mem_rebase;
use sift_pg_runtime::crt::small::sift_wait_event;
use sift_pg_runtime::csys::dsmreg_entry::{sift_dsm_join, sift_dsm_try};
use sift_pg_runtime::csys::shm_dsmreg::sift_dsm_why;
use sift_pg_runtime::csys::vis_entry::sift_vis_end;
use sift_pg_runtime::runtime::stream::{sift_sw_write_file, sift_wt_write_seghdr};

const ERRCODE_QUERY_CANCELED: c_int = 67_371_461;
const ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE: c_int = 325;
const PD_ALL_VISIBLE: u16 = 0x0004;
const LP_REDIRECT: u32 = 2;
const LP_DEAD: u32 = 3;
const DATABASEOID_SYSCACHE: c_int = 21;

#[repr(C)]
pub struct PgFinfoRecord {
    pub api_version: c_int,
}

#[inline]
unsafe fn page_lsn(page: *const u8) -> u64 {
    unsafe {
        let hdr = &*page.cast::<pg::PageHeaderData>();
        (u64::from(hdr.pd_lsn.xlogid) << 32) | u64::from(hdr.pd_lsn.xrecoff)
    }
}

#[inline]
unsafe fn page_all_visible(page: *const u8) -> bool {
    unsafe { ((*page.cast::<pg::PageHeaderData>()).pd_flags & PD_ALL_VISIBLE) != 0 }
}

#[inline]
unsafe fn page_is_new(page: *const u8) -> bool {
    unsafe { (*page.cast::<pg::PageHeaderData>()).pd_upper == 0 }
}

#[inline]
unsafe fn page_is_empty(page: *const u8) -> bool {
    unsafe { (*page.cast::<pg::PageHeaderData>()).pd_lower <= 24 }
}

#[inline]
fn item_id_flags(lp: &pg::ItemIdData) -> u32 {
    (lp._bitfield_1.get(15, 2)) as u32
}

#[inline]
fn item_id_redirect(lp: &pg::ItemIdData) -> u16 {
    (lp._bitfield_1.get(0, 15)) as u16
}

macro_rules! jitter_maint_exports {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[unsafe(no_mangle)]
            #[allow(unused_braces, unused_unsafe)]
            pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller upholds PostgreSQL FFI contract.
                unsafe { $body }
            }
        )*
    };
}

fn cmsg(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap_or_default()
}

fn log_msg(s: &str) {
    // SAFETY: emits a PostgreSQL LOG message.
    unsafe {
        if pg::errstart(pg::LOG, ptr::null()) {
            let m = cmsg(s);
            pg::errmsg_internal(c"%s".as_ptr(), m.as_ptr());
            pg::errfinish(ptr::null(), 0, ptr::null());
        }
    }
}

fn dir_layout_differs(snap: *const u8, hash: u32) -> bool {
    // SAFETY: `snap` is a live `SiftDirSnapshot` pointer (`meta.analyzer_hash` is a u32 at offset 48).
    unsafe {
        let s = &*snap.cast::<SiftDirSnapshotRaw>();
        let analyzer_hash = s.meta.as_ptr().add(48).cast::<u32>().read();
        if analyzer_hash == hash {
            return false;
        }
        let segs_ptr =
            snap.add(core::mem::size_of::<SiftDirSnapshotRaw>()).cast::<sift_pg_base::abi::engine::CSiftSegEntry>();
        for i in 0..s.nsegs.max(0) as usize {
            let e = &*segs_ptr.add(i);
            if e.flags != 0 || e.header_blk != 0 {
                return true;
            }
        }
        false
    }
}

#[cfg(feature = "testing")]
#[unsafe(export_name = "sift.export.pg_finfo_sift_test_col_rollup_worker")]
#[used]
static EXPORT_PG_FINFO_SIFT_TEST_COL_ROLLUP_WORKER: u8 = 0;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn pg_finfo_sift_test_col_rollup_worker() -> *const PgFinfoRecord {
    static INFO: PgFinfoRecord = PgFinfoRecord { api_version: 1 };
    &raw const INFO
}

#[cfg(feature = "testing")]
#[unsafe(export_name = "sift.export.sift_test_col_rollup_worker")]
#[used]
static EXPORT_SIFT_TEST_COL_ROLLUP_WORKER: u8 = 0;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_col_rollup_worker(_fcinfo: pg::FunctionCallInfo) -> pg::Datum {
    // SAFETY: invokes PG background worker registration for test rollup worker.
    unsafe {
        let ok = sift_pg_runtime::crt::host::worker_par::sift_worker_register(
            super::SIFT_WK_COL_ROLLUP,
            sift_pg_runtime::crt::host::worker_par::sift_worker_subject_db(),
            0,
        );
        usize::from(ok)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1b1_seg_corrupt_raise(rel: pg::Relation, seg_gen: u64, msg: *const c_char) -> ! {
    // SAFETY: raises a PostgreSQL DATA_CORRUPTED error; never returns.
    unsafe {
        let name = cstr_lossy((*(*rel).rd_rel).relname.data.as_ptr());
        let head = cmsg(&format!("sift index \"{name}\" segment {seg_gen} is corrupted"));
        let det = cmsg(&cstr_lossy(msg));
        raise_damage_index(rel, &head, Some(&det), None)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_probe_init() {
    sift_gprobe_ok.store((r3_probe_ok as *const ()).cast_mut().cast(), Ordering::Relaxed);
    sift_gprobe_open.store((r3_probe_open as *const ()).cast_mut().cast(), Ordering::Relaxed);
    sift_gprobe_close.store((r3_probe_close as *const ()).cast_mut().cast(), Ordering::Relaxed);
    sift_gprobe_key.store((r3_probe_key as *const ()).cast_mut().cast(), Ordering::Relaxed);
}

jitter_maint_exports! {
    sift_pg_f1_rollup_register(size_of: u64, out_result: *mut *mut u8, out_value: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let db = pg::MyDatabaseId;
            sift_shm_register_before_exit(worker_exit_cb, db as usize);
            *out_value = u64::from(db);
            let mut sh = ROLLUP_SHARED.load(Ordering::Relaxed);
            if sh.is_null() {
                sh = sift_dsm_try(c"pg_sift_col_rollup".as_ptr(), size_of as usize, rollup_init).cast();
                ROLLUP_SHARED.store(sh, Ordering::Relaxed);
            }
            if sh.is_null() {
                let why = cstr_lossy(sift_dsm_why());
                log_msg(&format!("sift: the rollup refresh worker has no queue to serve: {why}"));
            }
            *out_result = sh;
        })
    };
    sift_pg_f1_dsm_join(size_of: u64, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let mut sh = ROLLUP_SHARED.load(Ordering::Relaxed);
            if sh.is_null() {
                sh = sift_dsm_join(c"pg_sift_col_rollup".as_ptr(), size_of as usize, rollup_init).cast();
                ROLLUP_SHARED.store(sh, Ordering::Relaxed);
            }
            *out_result = sh;
        })
    };
    sift_pg_f1_rollup_transaction(value: u64, p: *const u8, out_result: *mut u64, out_flag: *mut bool, out_flag2: *mut bool, out_value2: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let cx = pg_externs::CurrentMemoryContext;
            let rcx = match sift_pg_base::pg::mcxt::mcxt_create_small(cx, c"sift rollup request") {
                Ok(c) => c,
                Err(e) => {
                    sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e));
                    return;
                }
            };
            let oid_s = cmsg(&format!("{}", value as u32));
            let mut name = pg::MemoryContextStrdup(rcx.cast(), oid_s.as_ptr()).cast_const();
            let (mut seg_gen, mut ok, mut failed) = (0u64, false, false);
            let run = sift_pg_base::pg::guard(|| {
                let mut eb = SiftErrBuf::uninit_header();
                let st = sift_rs_rollup_tx_body(
                    p.cast::<sift_pg_f1::root::c_logic_exports::RollupReqC>().as_ref(),
                    Some(&mut name),
                    rcx.as_ref(),
                    Some(&mut seg_gen),
                    Some(&mut ok),
                    Some(&mut eb),
                );
                if !st.is_ok() {
                    super::sift_pg_raise_status(ptr::null_mut(), st, &eb);
                }
            });
            if run.is_err() {
                sift_maint_worker_failed(c"sift_col".as_ptr(), value as u32, name, rcx);
                failed = true;
            }
            pg_externs::CurrentMemoryContext = cx;
            sift_pg_base::pg::mcxt::pg_mcxt_delete(rcx);
            *out_flag = ok;
            *out_flag2 = failed;
            *out_value2 = seg_gen;
            *out_result = 0;
        })
    };
    sift_pg_f1_cstring_to_text(p: *const c_char, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = pg::cstring_to_text(p).addr() as u64)
    };
    sift_pg_f1_check_maintain(relid: u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_check_maintain(relid as u32))
    };
    sift_pg_f1_sb_mask(vis: *const SiftColVisibilityC, sb: u64, mask: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let v = &*vis;
            if !v.sb_mask.is_null() {
                let f: unsafe extern "C" fn(*mut core::ffi::c_void, u32, *mut u64) = core::ptr::read((&raw const v.sb_mask).cast());
                f(v.arg, sb as u32, mask);
            }
        })
    };
    sift_pg_f1_filter_page(p: *const SiftColVisibilityC, blk: u64, om: *mut u64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let v = &*p;
            let r = if !v.filter_page.is_null() {
                let f: unsafe extern "C" fn(*mut core::ffi::c_void, u32, *mut u64) -> c_int = core::ptr::read((&raw const v.filter_page).cast());
                f(v.arg, blk as u32, om)
            } else {
                0
            };
            *out_result = i64::from(r) as u64;
        })
    };
    sift_pg_f1_stream(p: *const SiftColVisibilityC, next: *mut u8, nextarg: *mut u8, whole: bool, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let v = &*p;
            if !v.stream.is_null() {
                let f: unsafe extern "C" fn(*mut core::ffi::c_void, *mut u8, *mut u8, bool) = core::ptr::read((&raw const v.stream).cast());
                f(v.arg, next, nextarg, whole);
            }
            *out_result = 0;
        })
    };
    sift_pg_f1_counters(p: *const SiftColVisibilityC, hp: *mut i64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let v = &*p;
            if !v.counters.is_null() {
                let f: unsafe extern "C" fn(*mut core::ffi::c_void, *mut i64) = core::ptr::read((&raw const v.counters).cast());
                f(v.arg, hp);
            }
            *out_result = 0;
        })
    };
    sift_pg_f1_vis_end(vis: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_vis_end(vis.cast()))
    };
    sift_pg_f1_cache_create_context_in(parent: *mut HostMemCtx, name: *const c_char, out_result: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_cache_create_context_in(parent, name))
    };
    sift_pg_f1_pg_class_aclcheck(p: *mut HostRel, flags: u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let heap = p.cast::<pg::RelationData>();
            let relid = (*heap).rd_id;
            let rname = (*(*heap).rd_rel).relname.data.as_ptr();
            if ((flags as u32) & SIFT_COLO_NOACL) == 0 && pg::pg_class_aclcheck(relid, pg::GetUserId(), pg::ACL_SELECT as u64) != pg::AclResult::ACLCHECK_OK {
                pg::aclcheck_error(pg::AclResult(pg_layout().aclcheck_no_priv as u32), pg::ObjectType(pg_layout().object_table as u32), rname);
            }
            if pg::check_enable_rls(relid, 0, true) == RLS_ENABLED {
                let name = cstr_lossy(rname);
                let msg = cmsg(&format!("sift_col indexes cannot be used on table \"{name}\", which has row-level security"));
                raise_pg_err(
                    pg::ERRCODE_FEATURE_NOT_SUPPORTED,
                    &msg,
                    None,
                    Some(c"Run the statement as the table owner or as a role with BYPASSRLS; the normal plan applies the policies."),
                );
            }
        })
    };
    sift_pg_f1_test_read_fail(col: i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            #[cfg(feature = "testing")]
            {
                let cur = super::sift_test_col_read_fail.load(Ordering::Relaxed);
                if cur > 0 {
                    super::sift_test_col_read_fail.store(cur - 1, Ordering::Relaxed);
                    if cur - 1 == 0 {
                        let msg = cmsg(&format!("sift test: the read of leaf {} failed", col as c_int));
                        raise_pg_err(ERRCODE_QUERY_CANCELED, &msg, None, None);
                    }
                }
            }
            let _ = col;
        })
    };
    sift_pg_f1_test_order_fail(err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            #[cfg(feature = "testing")]
            if super::sift_test_col_gkept_fail.load(Ordering::Relaxed) {
                raise_pg_err(pg::ERRCODE_INTERNAL_ERROR, c"kept order of the write buffer: injected failure before the order takes its new arrays", None, None);
            }
        })
    };
    sift_pg_f1_open_gate(err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            #[cfg(feature = "testing")]
            super::sift_test_hold(i64::from(super::sift_test_col_open_gate.load(Ordering::Relaxed)));
        })
    };
    sift_pg_f1_paranoid_read(heap: *mut HostRel, snap_p: *mut pg::SnapshotData, unit: *const c_char, blk: u64, off: u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            #[cfg(feature = "testing")]
            {
                let buf = pg::ReadBuffer(heap.cast(), blk as u32);
                pg::LockBuffer(buf, pg::BufferLockMode(pg::BUFFER_LOCK_SHARE));
                let page = pg::BufferGetPage(buf);
                let maxoff = pg::PageGetMaxOffsetNumber(page);
                let lp = if (off as u16) <= maxoff { pg::PageGetItemId(page, off as u16) } else { ptr::null_mut() };
                let u_s = cstr_lossy(unit);
                let allvis = i32::from(page_all_visible(page.cast()));
                let (smin, smax) = ((*snap_p).xmin, (*snap_p).xmax);
                if !lp.is_null() && pg::ItemIdIsNormal(&*lp) {
                    let th = &*pg::PageGetItem(page, lp).cast::<pg::HeapTupleHeaderData>();
                    let ctid_blk = ((u32::from(th.t_ctid.ip_blkid.bi_hi)) << 16) | u32::from(th.t_ctid.ip_blkid.bi_lo);
                    log_msg(&format!(
                        "sift_col paranoid: ({},{}) {u_s}: tuple xmin {} xmax {} infomask {:x} ctid ({},{}); snapshot {smin}:{smax}; page all-visible flag {allvis}",
                        blk as u32, off as u32, th.t_choice.t_heap.t_xmin, th.t_choice.t_heap.t_xmax, th.t_infomask, ctid_blk, th.t_ctid.ip_posid
                    ));
                } else {
                    let kind = if lp.is_null() {
                        "past the page"
                    } else if item_id_flags(&*lp) == LP_DEAD {
                        "dead"
                    } else if item_id_flags(&*lp) == LP_REDIRECT {
                        "redirect"
                    } else {
                        "unused"
                    };
                    log_msg(&format!(
                        "sift_col paranoid: ({},{}) {u_s}: line pointer {kind}; snapshot {smin}:{smax}; page all-visible flag {allvis}",
                        blk as u32, off as u32
                    ));
                }
                pg::UnlockReleaseBuffer(buf);
            }
            let _ = (heap, snap_p, unit, blk, off);
        })
    };
    sift_pg_f1_lane_layout_error(flag: bool, src: *const u8, value: u64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            if flag {
                let rel = src.cast::<pg::RelationData>();
                let name = cstr_lossy((*(*rel).rd_rel).relname.data.as_ptr());
                let msg = cmsg(&format!("index \"{name}\" was built with other column definitions"));
                raise_pg_err(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, &msg, None, Some(c"Use REINDEX to apply the new options."));
            }
            *out_result = u64::from(dir_layout_differs(src, value as u32));
        })
    };
    sift_pg_f1_scope_relation_index(hop: i64, heap: *mut HostRel, idx: *mut HostRel, spec: *mut u8, out_result: *mut u64, out_ptr: *mut *mut HostRel, out_num: *mut i64, out_num2: *mut i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let (mut rel, mut a, mut b) = (ptr::null_mut(), 0i16, 0i16);
            let bt = if hop == 0 {
                sift_scope_relation_index(heap.as_ref(), idx.as_ref(), spec.cast::<sift_abi::handles::SiftScopeSpec>().as_ref(), Some(&mut rel), Some(&mut a), Some(&mut b))
            } else {
                sift_scope_hop_index(heap.as_ref(), idx.as_ref(), spec.cast::<sift_abi::handles::SiftScopeSpec>().as_ref(), hop as c_int, Some(&mut rel), Some(&mut a), Some(&mut b))
            };
            *out_ptr = rel;
            *out_num = i64::from(a);
            *out_num2 = i64::from(b);
            *out_result = u64::from(bt);
        })
    };
    sift_pg_f1_keymap_transient(ps: *const HostRel, num: i64, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_keymap_transient(ps.as_ref(), num as i16).cast())
    };
    sift_pg_f1_scope_specs(p: *const HostRel, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_scope_specs(&*p).cast())
    };
    sift_pg_f1_quarantine_net(p: *mut HostRel, meta_flags: u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_quarantine_net(p, meta_flags as u32))
    };
    sift_pg_f1_cache_create_context(name: *const c_char, out_result: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_cache_create_context(name))
    };
    sift_pg_f1_reader_search_sys_cache_exists1(db: u64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = u64::from(pg::SearchSysCacheExists(DATABASEOID_SYSCACHE, db as u32 as usize, 0, 0, 0));
        })
    };
    sift_pg_f1_invariant(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || raise_pg_err(pg::ERRCODE_INTERNAL_ERROR, &cmsg(&cstr_lossy(msg)), None, None))
    };
    sift_pg_f1_corrupt(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || raise_pg_err(pg::ERRCODE_DATA_CORRUPTED, &cmsg(&cstr_lossy(msg)), None, None))
    };
    sift_pg_f1_damage_data(msg: *const c_char, index: pg::Relation, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || raise_damage_index(index, &cmsg(&cstr_lossy(msg)), None, None))
    };
    sift_pg_f1_damage_relation(msg: *const c_char, index: pg::Relation, hint: *const c_char, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let h = if hint.is_null() { None } else { Some(cmsg(&cstr_lossy(hint))) };
            raise_damage_index(index, &cmsg(&cstr_lossy(msg)), None, h.as_deref());
        })
    };
    sift_pg_f1_buffer_relation(p: *mut HostRel, hint_out: *mut sift_pg_f1::wbuf::SiftCWbufHintC, out_result: *mut u64, out_ptr2: *mut *mut u8, out_hint_out: *mut *mut sift_pg_f1::wbuf::SiftCWbufHintC, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_hint_out = hint_out;
            let r = &*sift_col_rel(p).cast::<CSiftColRel>();
            *out_ptr2 = r.schema.cast();
            *hint_out = (*r.f1.cast::<SiftColF1RelC>()).hint;
            *out_result = 0;
        })
    };
    sift_pg_f1_cache_invalidate_relcache_by_relid(value: u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || pg::send_relcache_inval(pg::MyDatabaseId, value as u32))
    };
    sift_pg_f1_lane_update(p: *mut HostRel, p2: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let chg = CSiftDirChange { fn_cb: Some(or_ovf_cb), arg: ptr::NonNull::new(p2.cast()), ..CSiftDirChange::default() };
            sift_dir_update(p, &chg);
        })
    };
    sift_pg_f1_lane_publish(p: *mut HostRel, p2: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let chg = CSiftDirChange { fn_cb: Some(set_ref_cb), arg: ptr::NonNull::new(p2.cast()), ..CSiftDirChange::default() };
            sift_dir_update(p, &chg);
        })
    };
    sift_pg_f1_page_edit_begin(index: *mut HostRel, buf: i32, hs: usize, pieces: *const u8, count: usize, tail: *mut u32, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let mut ed = [0u8; 256];
            sift_page_edit_begin(ed.as_mut_ptr().cast(), buf, SIFT_PAGE_DATA_OFFSET + hs);
            let page = *ed.as_ptr().cast::<*mut u8>();
            wbuf_put_piece(page, pieces.cast(), count);
            sift_page_edit_end(index, ed.as_mut_ptr().cast(), 1);
            *tail = pg::BufferGetBlockNumber(buf);
            pg::UnlockReleaseBuffer(buf);
        })
    };
    sift_pg_f1_lane_grow(p: *mut HostRel, hr: u64, value: u64, lane: i64, cur_buf: i64, hs: u64, limit: u64, place: bool, pa: *const u8, out_result: *mut u64, out_flag: *mut bool, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let mut crossed = false;
            let fill = if place { PgRef::from_raw((fill_piece_cb as *const ()).cast_mut().cast()) } else { None };
            let cur = sift_lane_grow(
                &*p,
                hr,
                value as u32,
                lane as c_int,
                cur_buf as i32,
                hs as usize,
                limit as u32,
                fill,
                PgRef::from_raw(pa.cast_mut().cast()),
                &mut crossed,
            );
            #[cfg(feature = "testing")]
            {
                let fg = super::sift_cwbuf_fail_grow.load(Ordering::Relaxed);
                if fg > 0 {
                    super::sift_cwbuf_fail_grow.store(fg - 1, Ordering::Relaxed);
                    if fg - 1 == 0 {
                        raise_pg_err(pg::ERRCODE_INTERNAL_ERROR, c"sift_col write buffer: injected failure after a page link", None, None);
                    }
                }
            }
            *out_flag = crossed;
            *out_result = i64::from(cur) as u64;
        })
    };
    sift_pg_f1_lane_seal(p: *mut HostRel, force: bool, hs: u64, format: u64, limit: u64, quarter: bool, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = sift_lane_seal(
                &*p,
                force,
                hs as usize,
                format as u16,
                seg_roots_now(),
                limit as u32,
                if quarter { quarter_unit_cb } else { has_rows_cb },
            );
        })
    };
    sift_pg_f1_lane_rotate(p: *mut HostRel, hs: u64, format: u64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_lane_rotate(&*p, hs as usize, format as u16, seg_roots_now()))
    };
    sift_pg_f1_lane_read_locked(p: *mut HostRel, blk: u64, seg_gen: u64, page_copy: *mut u8, out_value: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let buf = sift_lane_read_locked(&*p, blk as u32, SIFT_BUF_LOCK_SHARE);
            sift_store_check_page(p.cast(), buf, SIFT_PT_WBUFDATA, seg_gen);
            let page = pg::BufferGetPage(buf);
            ptr::copy_nonoverlapping(page.cast::<u8>(), page_copy, 8192);
            *out_value = page_lsn(page.cast());
            pg::UnlockReleaseBuffer(buf);
        })
    };
    sift_pg_f1_fetch_begin(index: pg::Relation, env: *mut *mut B3RefFetchEnv, schema: *mut *const u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let tmp = sift_mem_allocset_create(pg_externs::CurrentMemoryContext, c"sift col write buffer refs".as_ptr());
            let e = pg_server::MemoryContextAllocZero(tmp, core::mem::size_of::<B3RefFetchEnv>()).cast::<B3RefFetchEnv>();
            (*e).tmp = tmp;
            (*e).old = pg_externs::CurrentMemoryContext;
            pg_externs::CurrentMemoryContext = tmp;
            *env = e;
            (*e).rowcxt = sift_mem_allocset_create(tmp, c"sift col write buffer ref row".as_ptr());
            (*e).heap = pg_server::table_open((*(*index).rd_index).indrelid, ACCESS_SHARE_LOCK).cast();
            (*e).rel = sift_col_rel_private(index.cast(), tmp).cast();
            (*e).info = pg::BuildIndexInfo(index);
            (*e).estate = pg::CreateExecutorState();
            (*e).ec = pg::GetPerTupleExprContext((*e).estate);
            (*e).slot = pg::table_slot_create((*e).heap, ptr::null_mut());
            (*e).fetch = pg::table_index_fetch_begin((*e).heap);
            (*e).nblocks = pg::RelationGetNumberOfBlocksInFork((*e).heap, pg::ForkNumber::MAIN_FORKNUM);
            *schema = (*(*e).rel).schema.cast();
        })
    };
    sift_pg_f1_fetch_tuple(env: *mut B3RefFetchEnv, p: *const pg::ItemPointerData, value: u64, row: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let e = &mut *env;
            let mut t = *p;
            let xmin = value as u32;
            let (mut again, mut dead) = (false, false);
            let mut what: c_int = 1;
            let blk = (u32::from(t.ip_blkid.bi_hi) << 16) | u32::from(t.ip_blkid.bi_lo);
            if blk < e.nblocks && pg::table_index_fetch_tuple(e.fetch, &mut t, &raw mut pg::SnapshotAnyData, e.slot, &mut again, &mut dead) {
                let root = t.ip_posid == (*p).ip_posid;
                let mut sf = false;
                let th = &*(*pg::ExecFetchSlotHeapTuple(e.slot, false, &mut sf)).t_data;
                what = if !root {
                    0
                } else if (th.t_infomask & HEAP_XMIN_FROZEN) == HEAP_XMIN_FROZEN {
                    if pg::GlobalVisCheckRemovableXid(e.heap, xmin) { 0 } else { 2 }
                } else if th.t_choice.t_heap.t_xmin == xmin {
                    0
                } else {
                    1
                };
            }
            if what == 0 {
                let mut values = [0usize; INDEX_MAX_KEYS];
                let mut isnull = [false; INDEX_MAX_KEYS];
                (*e.ec).ecxt_scantuple = e.slot;
                pg::FormIndexDatum(e.info, e.slot, e.estate, values.as_mut_ptr(), isnull.as_mut_ptr());
                sift_col_make_row(e.rel.cast(), p.cast(), values.as_ptr(), isnull.as_ptr(), row, e.rowcxt);
            }
            *out_result = i64::from(what) as u64;
        })
    };
    sift_pg_f1_fetch_reset(env: *mut B3RefFetchEnv, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let e = &*env;
            pg::MemoryContextReset((*pg::GetPerTupleExprContext(e.estate)).ecxt_per_tuple_memory);
            pg::MemoryContextReset(e.rowcxt.cast());
        })
    };
    sift_pg_f1_fetch_end(env: *mut B3RefFetchEnv, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let e = &*env;
            pg::table_index_fetch_end(e.fetch);
            pg::ExecDropSingleTupleTableSlot(e.slot);
            pg::FreeExecutorState(e.estate);
            pg_externs::table_close(e.heap.cast(), ACCESS_SHARE_LOCK);
            pg_externs::CurrentMemoryContext = e.old;
            sift_cache_delete_context(e.tmp);
        })
    };
    sift_pg_f1_arena_open(size_of: u64, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let failed = ARENA_FAILED_PG.load(Ordering::Relaxed);
            let a = if failed { ptr::null_mut() } else { sift_dsm_try(ARENA_NAME.as_ptr(), size_of as usize, arena_init_cb).cast::<u8>() };
            if !failed && a.is_null() {
                ARENA_FAILED_PG.store(true, Ordering::Relaxed);
                let why = cstr_lossy(sift_dsm_why());
                let cwhy = cmsg(&why);
                if pg_externs::sift_shm_first(ARENA_NAME.as_ptr(), cwhy.as_ptr()) {
                    log_msg(&format!("sift: the references of the write buffers are not shared with other backends: {why}"));
                }
            }
            *out_result = a;
        })
    };
    sift_pg_f1_arena_segment(idx: i64, value: u64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let name = cmsg(&format!("sift_col_wbuf_arena_4_seg{}", idx as c_int));
            *out_result = sift_dsm_try(name.as_ptr(), value as usize, seg_init_cb).addr() as u64;
        })
    };
    sift_pg_f1_arena_sleep(p: *mut B3ArenaHead, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || pg::ConditionVariableSleep(&raw mut (*p).rebuilt, sift_wait_event(SIFT_WAIT_ARENA)))
    };
    sift_pg_f1_a_dict_full_cb(out_result: *mut *mut u8) -> () => {
        *out_result = (r3_dict_full as *const ()).cast_mut().cast();
    };
    sift_pg_f1_base(p: *mut SiftF1SrcC<'_>) -> () => {
        (*p).base = SiftAggSourceC {
            next: (f1_next_tramp as *const ()).cast(),
            skip: ptr::null(),
            fetch: (sift_f1_src_fetch as *const ()).cast(),
            close: (sift_b3_f1_close as *const ()).cast(),
            raise: (sift_f1_src_raise as *const ()).cast(),
            granules: (sift_b3_f1_granules as *const ()).cast(),
        };
    };
    sift_pg_f1_store_ops_register() -> () => sift_store_ops_register(Some(&F1_STORE_OPS.0));
    sift_pg_f1_register_kept() -> () => sift_cache_register((&raw const R3_GKEPT_KIND.0).cast());
    sift_pg_f1_register_lookup() -> () => sift_cache_register((&raw const WBUF_LOOKUP_KIND.0).cast());
    sift_pg_f1_register_sets() -> () => sift_cache_register((&raw const WBUF_SETS_KIND.0).cast());
    sift_pg_f1_isolation_flags(out_result: *mut u64, out_no_heapfree: *mut bool, out_ignore_tombs: *mut bool, out_ignore_stamp: *mut bool, out_open_all: *mut bool) -> () => {
        #[cfg(feature = "testing")]
        {
            *out_no_heapfree = super::sift_test_no_heapfree.load(Ordering::Relaxed);
            *out_ignore_tombs = super::sift_test_hf_ignore_tombs.load(Ordering::Relaxed);
            *out_ignore_stamp = super::sift_test_hf_ignore_stamp.load(Ordering::Relaxed);
            *out_open_all = super::sift_test_col_open_all.load(Ordering::Relaxed);
        }
        let _ = (out_no_heapfree, out_ignore_tombs, out_ignore_stamp, out_open_all);
        *out_result = u64::from(pg::XactIsoLevel == pg::XACT_SERIALIZABLE);
    };
    sift_pg_f1_vis(vis: *mut u8, visibility: *mut SiftColVisibilityC) -> () => {
        *visibility = SiftColVisibilityC {
            sb_mask: (vis_sb_mask as *const ()).cast(),
            filter_page: (vis_filter_page as *const ()).cast(),
            counters: (vis_counters as *const ()).cast(),
            arg: vis.cast(),
            stream: (vis_stream as *const ()).cast(),
        };
    };
    sift_pg_f1_rollup_shared_ptr(out_result: *mut *mut u8) -> () => *out_result = ROLLUP_SHARED.load(Ordering::Relaxed);
    sift_pg_f1_rollup_test_flags(_p: *mut u8, out_result: *mut u64, out_panic_flag: *mut i64, out_sleep_ms: *mut i64) -> () => {
        #[cfg(feature = "testing")]
        {
            *out_panic_flag = i64::from(super::sift_test_col_rollup_panic.load(Ordering::Relaxed));
            *out_sleep_ms = i64::from(super::sift_test_col_refresh_sleep_ms.load(Ordering::Relaxed));
        }
        let _ = (out_panic_flag, out_sleep_ms);
        *out_result = 0;
    };
    sift_pg_f1_write_buffer_key(p: *mut HostRel, out_result: *mut u64) -> () => {
        #[cfg(feature = "testing")]
        {
            let kl = super::sift_test_wbuf_key_leaf.load(Ordering::Relaxed);
            if kl != -2 {
                *out_result = i64::from(kl) as u64;
                return;
            }
        }
        let r = sift_col_rel(p).cast::<CSiftColRel>();
        let leaf = if !sift_col_wbuf_key_range.load(Ordering::Relaxed) || (*r).nscope > 0 || !sift_col_key_cut_rel(r) {
            -1
        } else {
            let f1 = &*(*r).f1.cast::<SiftColF1RelC>();
            let c0 = f1.cut[0];
            let def = &(*(*r).schema).cols()[c0 as usize];
            if def.parent < 0 && def.kind == 0 && def.store == 0 { c0 } else { -1 }
        };
        *out_result = i64::from(leaf) as u64;
    };
    sift_pg_f1_reader_shm_register_before_exit() -> () => sift_shm_register_before_exit(arena_exit_cb, 0);
    sift_pg_f1_ring_slot(out_result: *mut u64) -> () => {
        let mut at = WRITTEN_RING_COUNT.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "testing")]
        {
            at = at.wrapping_add(sift_pg_runtime::test::core::sift_ring_test_start.load(Ordering::Relaxed));
            sift_pg_runtime::crt::test::root::sift_ring_test_note(c"written_ring".as_ptr(), at);
        }
        *out_result = u64::from(at & 3);
    };
    sift_pg_f1_table_relation_estimate_size(p: *mut HostRel, flag2: bool, out_result: *mut u64, out_flag: *mut bool, out_value: *mut f64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let heap = p.cast::<pg::RelationData>();
            let (mut pages, mut tuples, mut allvis) = (0u32, 0.0f64, 0.0f64);
            let rel = &*(*heap).rd_rel;
            *out_flag = rel.reltuples < 0.0 || rel.relpages == 0;
            if !*out_flag || flag2 {
                pg::table_relation_estimate_size(heap, &mut pages, &mut tuples, &mut allvis);
            }
            *out_value = tuples;
            *out_result = u64::from(pg::RelationGetNumberOfBlocksInFork(heap, pg::ForkNumber::MAIN_FORKNUM));
        })
    };
    sift_pg_f1_keycols_error(p: *mut HostRel, p2: *const c_char, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            if pg::errstart(pg::NOTICE, ptr::null()) {
                let rel = p.cast::<pg::RelationData>();
                let rname = cstr_lossy((*(*rel).rd_rel).relname.data.as_ptr());
                let why = cstr_lossy(p2);
                let iref = cstr_lossy(sift_col_index_ref(&*p));
                let m = cmsg(&format!("sift_col index \"{rname}\": the rewrite chooses again from the data: {why}"));
                let h = cmsg(&format!("ALTER INDEX {iref} SET (point_tid_columns = 'off') keeps a choice off; the other options do the same."));
                pg::errmsg_internal(c"%s".as_ptr(), m.as_ptr());
                pg::errdetail(c"Rows appended since the build change what the defaults choose; an option you wrote is never changed.".as_ptr());
                pg::errhint(c"%s".as_ptr(), h.as_ptr());
                pg::errfinish(ptr::null(), 0, ptr::null());
            }
        })
    };
    sift_pg_f1_cube_group_limit(out_result: *mut u64) -> () => *out_result = SIFT_PAGG_DEF_GROUPS;
    sift_pg_f1_mem_rebase(p: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => pg_try_eb(&mut *err, || sift_mem_rebase(p.cast()));
    sift_pg_f1_sw_begin(wt: *mut u8, seg_gen: u64, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_sw_begin(wt.cast(), seg_gen).cast())
    };
    sift_pg_f1_sw_write_file(sw: *mut u8, file: *mut u8, len: u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            sift_sw_write_file(
                sw.cast::<sift_pg_base::abi::engine::CStreamWriter>().as_mut(),
                file.cast::<sift_abi::HostBufFile>().as_mut(),
                len,
            )
        })
    };
    sift_pg_f1_live_write(wt: *mut u8, seg_gen: u64, nsb_span: u64, rows: u64, out_result: *mut u64, out_nsb_span: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let (mut f, mut np) = (0u32, 0u32);
            sift_live_write(wt.cast(), seg_gen, nsb_span as u32, rows, &mut f, &mut np);
            *out_nsb_span = u64::from(np);
            *out_result = u64::from(f);
        })
    };
    sift_pg_f1_wt_write_seghdr(wt: *mut u8, hdr: *const u8, ext: *const u8, value: u64, extra: *const u8, extralen: u64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = u64::from(sift_wt_write_seghdr(wt.cast(), hdr.cast(), ext.cast(), value as u32, extra.cast(), extralen as u32)))
    };
    sift_pg_f1_damage_index(p: *const SiftColSegmentC, detail: *const c_char, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let seg = &*p;
            let rel = seg.index.cast::<pg::RelationData>();
            let rname = cstr_lossy((*(*rel).rd_rel).relname.data.as_ptr());
            let head = cmsg(&format!("sift index \"{rname}\" segment {} is corrupted", seg.entry.seg_gen));
            let det = cmsg(&cstr_lossy(detail));
            let hint = cmsg(&format!(
                "A VACUUM of pg_sift 4.2.1 to 4.3.5 could damage the liveness pages of a segment of more than 65,152 superblocks: SELECT * FROM sift.col_repair('{rname}') restores them, REINDEX rebuilds the index."
            ));
            raise_damage_index(rel, &head, Some(&det), Some(&hint));
        })
    };
    sift_pg_f1_seg_mark_dirty(p: *mut SiftColSegmentC, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_seg_mark_dirty((*p).index, (&raw mut (*p).entry).cast()))
    };
    sift_pg_f1_unit_cache_create(out_result: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let cx = sift_cache_create_context(c"sift cache unit buffers".as_ptr());
            sift_cache_register((&raw const R3_UNIT_SPARE_KIND.0).cast());
            *out_result = cx;
        })
    };
    sift_pg_f1_dead_cache_create(out_result: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let cx = sift_cache_create_context(c"sift cache dead rows".as_ptr());
            sift_cache_register((&raw const R3_DEAD_KIND.0).cast());
            *out_result = cx;
        })
    };
    sift_pg_f1_cseg_dict_cached(seg: *mut u8, col: i64, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = sift_cseg_dict_cached(seg.cast::<core::ffi::c_void>().as_mut(), col as c_int, r3_dict_load).cast();
        })
    };
    sift_pg_f1_relation_get(hrel: u64, hatt: i64, out_result: *mut u64, out_ptr: *mut *mut u8, out_flag: *mut bool, out_num: *mut i64, out_flag2: *mut bool, out_value: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let relid = hrel as u32;
            let rel = pg::RelationIdGetRelation(relid);
            if rel.is_null() {
                let msg = cmsg(&format!("relation with OID {relid} does not exist"));
                raise_pg_err(pg::ERRCODE_UNDEFINED_TABLE, &msg, None, None);
            }
            *out_ptr = rel.cast();
            let rd = &*(*rel).rd_rel;
            *out_flag = rd.relkind == b'r' as c_char && rd.relam == HEAP_TABLE_AM_OID;
            let natts = (*(*rel).rd_att).natts;
            *out_num = i64::from(natts);
            if hatt >= 1 && hatt <= i64::from(natts) {
                let a = &*pg::TupleDescAttr((*rel).rd_att, (hatt - 1) as usize);
                *out_flag2 = !a.attisdropped;
                *out_value = u64::from(a.atttypid);
            }
            *out_result = u64::from(pg::RelationGetNumberOfBlocksInFork(rel, pg::ForkNumber::MAIN_FORKNUM));
        })
    };
    sift_pg_f1_read_buffer(p: *mut HostRel, value: u64, blk: u64, att: i64, wide: bool, two: bool, out_result: *mut u64, out_num: *mut i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let rel = p.cast::<pg::RelationData>();
            let mut off = value as u16;
            let b = pg::ReadBuffer(rel, blk as u32);
            let mut ok = false;
            pg::LockBuffer(b, pg::BufferLockMode(pg::BUFFER_LOCK_SHARE));
            let page = pg::BufferGetPage(b);
            if !page_is_new(page.cast()) && !page_is_empty(page.cast()) {
                let maxoff = pg::PageGetMaxOffsetNumber(page);
                for _ in 0..2 {
                    if off < 1 || off > maxoff {
                        break;
                    }
                    let lp = pg::PageGetItemId(page, off);
                    if item_id_flags(&*lp) == LP_REDIRECT {
                        off = item_id_redirect(&*lp);
                        continue;
                    }
                    if pg::ItemIdIsNormal(&*lp) && pg::ItemIdGetLength(&*lp) >= SIZEOF_HEAP_TUPLE_HEADER {
                        let mut tup: pg::HeapTupleData = sift_pg_base::zero::FromZeros::new_zeroed();
                        tup.t_data = pg::PageGetItem(page, lp).cast();
                        tup.t_len = pg::ItemIdGetLength(&*lp);
                        let mut isnull = false;
                        let v = pg::heap_getattr(&mut tup, i32::from(att as i16), (*rel).rd_att, &mut isnull);
                        if !isnull {
                            *out_num = if wide { v as i64 } else if two { i64::from(v as i16) } else { i64::from(v as i32) };
                            ok = true;
                        }
                    }
                    break;
                }
            }
            pg::UnlockReleaseBuffer(b);
            *out_result = u64::from(ok);
        })
    };
    sift_pg_f1_hook(head: *mut SiftScopeFillHeadC) -> () => {
        let (p0, p1, p2, p3, p4): (*const (), *const (), *const (), *const (), *const ()) = (
            r3_hook_batch as *const (),
            r3_hook_stamp as *const (),
            r3_hook_scope_journals as *const (),
            r3_hook_scope_stamp as *const (),
            r3_hook_end as *const (),
        );
        (*head).hook = SiftColFillC {
            batch: Some(core::ptr::read((&raw const p0).cast())),
            stamp: Some(core::ptr::read((&raw const p1).cast())),
            scope_journals: Some(core::ptr::read((&raw const p2).cast())),
            scope_stamp: Some(core::ptr::read((&raw const p3).cast())),
            end: Some(core::ptr::read((&raw const p4).cast())),
        };
    };
    sift_pg_f1_fill_u(p: *mut SiftCUnitViewC, seg: *mut u8, value: u64) -> () => {
        let pf = r3_unit_view_fill as *const ();
        (*p).fill = Some(core::ptr::read((&raw const pf).cast()));
        (*p).fill_seg = seg.cast();
        (*p).fill_u = value as u32;
    };
    sift_pg_f1_look(p: *mut DictLookC<'_>, kind: i64) -> () => {
        let (pf, pm, pmb, ps) = (
            r3_look_find as *const (),
            r3_look_match as *const (),
            r3_look_match_blocks as *const (),
            r3_look_str as *const (),
        );
        (*p).look = SiftCDictLookC {
            find: if kind <= 1 { Some(core::ptr::read((&raw const pf).cast())) } else { None },
            match_fn: if kind == 0 || kind == 2 {
                Some(core::ptr::read((&raw const pm).cast()))
            } else if kind == 1 {
                Some(core::ptr::read((&raw const pmb).cast()))
            } else {
                None
            },
            str_fn: core::ptr::read((&raw const ps).cast()),
        };
    };
    sift_pg_f1_dict_count(view: *mut SiftColDictRaw, p: *mut DictLookC<'_>, out_result: *mut u64, out_view: *mut *mut SiftColDictRaw) -> () => {
        *out_view = view;
        *view = SiftColDictRaw {
            id: 0,
            n: (*p).n,
            off: ptr::null(),
            bytes: ptr::null(),
            order: ptr::null(),
            octx: ptr::null_mut(),
            get: Some(r3_lazy_get),
            gctx: p.cast(),
        };
        *out_result = 0;
    };
    sift_pg_f1_set_buffer_hint(p: *mut HostRel, p2: *const sift_pg_f1::wbuf::SiftCWbufHintC) -> () => {
        let r = &*sift_col_rel(p).cast::<CSiftColRel>();
        (*r.f1.cast::<SiftColF1RelC>()).hint = *p2;
    };
    sift_pg_f1_col_rel(p: *mut HostRel, cut_out: *mut c_int, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let r = &*sift_col_rel(p).cast::<CSiftColRel>();
            let f1 = &*r.f1.cast::<SiftColF1RelC>();
            if f1.ncut > 0 && !cut_out.is_null() {
                for i in 0..f1.ncut as usize {
                    *cut_out.add(i) = f1.cut[i];
                }
            }
            *out_result = f1.ncut as u64;
        })
    };
}
