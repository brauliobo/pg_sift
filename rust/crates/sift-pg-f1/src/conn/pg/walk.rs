use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::ParallelBuild;
use crate::bm25::SiftSegEntry;
use crate::build::pg::ops::{pg_mem_assert_within, pg_mem_init_sub};
use crate::common::check_host_st;
use crate::conn::driver::{
    insert_horizon, sift_rs_conn_auto, sift_rs_conn_enable, sift_rs_conn_fill_srf, sift_rs_conn_find,
    sift_rs_conn_inserted_rows, sift_rs_conn_leaves, sift_rs_conn_lifecycle,
};
use crate::conn::fill_found::found_proof;
use crate::conn::pg::io::{SIFT_TOMB_KEYS_KEY, SIFT_TOMB_KEYS_TAGATT_SHIFT, conn_rel_info};
use crate::conn::{
    ConnJournalInfo, SIFT_CONN_NO_JOURNAL, SIFT_CONN_OK, SiftConnGenC, SiftConnKeysC, SiftConnStampC, SiftConnTagsC,
    SiftRsConnChangedArgs, sift_rs_conn_changed, sift_rs_conn_gen, sift_rs_conn_tags, sift_rs_conn_take,
    sift_rs_conn_vouches,
};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::dml::open_table::in_context;
use crate::host::{sift_keymap_hold, sift_keymap_member_hash, sift_keymap_release};
use crate::root::pg_callbacks::{cur_mcxt, mcxt_create, mcxt_delete, rel_meta_info, xid_op};
use crate::root::rowkey::sift_col_track_on;
use crate::root::supersede::tombs_flush_impl;
use crate::root::tomblog::col_log_impl;
use crate::table::col::api::SiftColDef;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::entry::sift_xid_state;
use crate::tomb::iter::TombKeyWalk;
use crate::tomb::journal::{CSiftJournalWalk, sift_rs_f1_journal_begin, sift_rs_f1_journal_next};
use crate::tomb::tomb::CSiftTomb;
use crate::track::SIFT_XID_ABORTED;
use crate::track::track::sift_rs_col_track_ok_log;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftKeyMap;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_col_api::ConnWhy;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out, pg_rs_call_out};
use sift_pg_base::pg_leaf;
pub(crate) struct ConnWalkHandle<'a> {
    cx: *mut HostMemCtx,
    index: &'a HostRel,
    walk: Option<TombKeyWalk>,
    pages: *mut CSiftJournalWalk,
    mt: SiftMemTrackerC,
    i: u64,
}
pub(in crate::conn) unsafe fn read_conn_journal_info(
    heap: &HostRel,
    index: &HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<ConnJournalInfo, SiftError> {
    unsafe {
        in_context(index, || {
            let rsi = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: snap).try_run()?;
            let (snap_xmin, is_mvcc, is_ser) = (rsi.u32s_0, rsi.b0, rsi.b1);
            let next_xid = xid_op(3)?;
            let mut info = ConnJournalInfo { why: SIFT_CONN_OK, snap_xmin, next_xid, ..Default::default() };
            if !is_mvcc || is_ser || snap_xmin < 3 {
                info.why = ConnWhy::Snapshot as c_int;
                return Ok(info);
            }
            let log_p =
                if sift_col_track_on(index.as_ptr()) { col_log_impl(index.as_ptr(), false)? } else { ptr::null_mut() };
            if log_p.is_null() {
                info.why = SIFT_CONN_NO_JOURNAL;
                return Ok(info);
            }
            let log = &*log_p.cast::<CSiftTombLog>();
            if !log.keys_cover || log.keys.lineage == 0 {
                info.why = SIFT_CONN_NO_JOURNAL;
                return Ok(info);
            }
            let mut ok_log = false;
            sift_rs_col_track_ok_log(index.as_ptr(), heap.as_ptr(), snap, log_p.cast(), &mut ok_log)?;
            if !ok_log {
                info.why = ConnWhy::NotComplete as c_int;
            } else {
                info.lineage = log.keys.lineage;
                info.trim = log.keys.trim;
                info.tagatt = (log.keys.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i16;
                info.log = log_p;
            }
            Ok(info)
        })
    }
}
pub(crate) fn connection_generation(index: &HostRel) -> Result<(SiftConnGenC, bool), SiftError> {
    in_context(index, || {
        tombs_flush_impl()?;
        let (k, n, cov) = crate::conn::pg::io::peek_keys(index)?;
        Ok((SiftConnGenC { lineage: k.lineage, records: n, trim: k.trim, _pad: 0 }, cov && k.lineage != 0))
    })
}
impl Drop for ConnWalkHandle<'_> {
    fn drop(&mut self) {
        unsafe { mcxt_delete(self.cx) };
    }
}
impl<'a> ConnWalkHandle<'a> {
    pub(crate) unsafe fn open(
        index: &'a HostRel,
        log: *mut c_void,
        xmin: u32,
        adds: bool,
        tags: *const SiftConnTagsC,
        tagatt: i16,
    ) -> Result<Box<Self>, SiftError> {
        unsafe {
            let walkcx = mcxt_create(cur_mcxt(), c"sift key journal walk", true)?;
            let mut h = Box::new(ConnWalkHandle {
                cx: walkcx,
                index,
                walk: None,
                pages: ptr::null_mut(),
                mt: SiftMemTrackerC::default(),
                i: 0,
            });
            in_context(index, || {
                let walk_cx = {
                    use sift_pg_base::pg::McxtOps as _;
                    sift_pg_base::pg::McxtRef::from_raw(walkcx)
                };
                pg_mem_init_sub(&mut h.mt, c"col_conn_changed", walk_cx, 32 * 1024)?;
                if !tags.is_null() || adds {
                    let page_tags =
                        tags.as_ref().filter(|t| t.fill.is_none() && !t.all && t.att == tagatt).map(|t| &t.page_tags);
                    let log = log
                        .cast::<CSiftTombLog>()
                        .as_mut()
                        .ok_or_else(|| crate::common::invariant_err("null tomb log"))?;
                    h.pages = sift_rs_f1_journal_begin(index, log, xmin, page_tags, walkcx.cast())?;
                } else {
                    let full_log = col_log_impl(index.as_ptr(), true)?;
                    h.walk = Some(TombKeyWalk::new(full_log.cast(), SIFT_TOMB_KEYS_KEY)?);
                }
                Ok(())
            })?;
            Ok(h)
        }
    }
    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, SiftError> {
        let next = in_context(self.index, || match &mut self.walk {
            Some(walk) => walk.next_entry(),
            None => {
                let (mut rec, mut damage) = (ptr::null(), SiftErrBuf::default());
                // SAFETY: as above; the record stays valid until the next one is read.
                unsafe {
                    check_host_st(sift_rs_f1_journal_next(self.pages, &mut rec, &mut damage), &damage)?;
                    Ok(rec.as_ref().copied())
                }
            }
        })?;
        if next.is_some() {
            if self.i & 1023 == 0 {
                pg_mem_assert_within(&mut self.mt)?;
            }
            self.i += 1;
        }
        Ok(next)
    }
}
pub(crate) fn sift_r3_conn_xid_aborted(xid: u32, out: &mut bool) {
    unsafe { *out = sift_xid_state(xid) == SIFT_XID_ABORTED };
}
pub(crate) unsafe fn sift_r3_conn_tags_fill_cb(tags: &mut SiftConnTagsC) -> Result<(), SiftError> {
    let mut r = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 7, p0: ptr::from_mut(tags));
    unsafe { r.try_call() }
}
pub(crate) unsafe fn sift_r3_conn_keymap_hashes(km: *mut c_void, keys: *const i64, nkeys: u32, words_out: *mut i64) {
    unsafe {
        sift_keymap_hold(km.cast());
        for i in 0..nkeys as usize {
            *words_out.add(i) = sift_keymap_member_hash(km.cast(), *keys.add(i)) as i64;
        }
        sift_keymap_release(km.cast());
    }
}
/// The rows of a write buffer, or none for another segment.
pub(crate) fn sift_r3_conn_wbuf_rows(index: &HostRel, e: &SiftSegEntry) -> Result<Option<u64>, SiftError> {
    if e.kind != crate::wbuf::SIFT_SEG_WBUF_OPEN && e.kind != crate::wbuf::SIFT_SEG_WBUF_SEALED {
        return Ok(None);
    }
    let (mut rows, mut pages) = (0u64, 0u64);
    unsafe { sift_rs_cwbuf_summary(index.as_ptr(), ptr::from_ref(e).cast(), &mut rows, &mut pages)? };
    Ok(Some(rows))
}
/// The rows inserted since `st`, or none when the stamp does not say.
pub(crate) fn sift_r3_conn_stamp_inserted_since(st: &SiftConnStampC, horizon: u32) -> Option<u64> {
    let st = ptr::from_ref(st).cast_mut();
    let mut r = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 3, p0: st, u32s_0: horizon);
    unsafe { r.try_call() }.ok()?;
    r.b0.then_some(r.u64s_0)
}
/* ---- Public C connection entrypoints ---- */
pub unsafe extern "C" fn sift_conn_inserted_rows(
    _heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
) -> u64 {
    unsafe { sift_pg_base::pg::frame::pg_result_out(index, 0u64, |out| sift_rs_conn_inserted_rows(index, stamp, out)) }
}
pub unsafe extern "C" fn sift_conn_resolve(heap: *mut HostRel, index: *mut HostRel) {
    unsafe { pg_result(index, || sift_rs_conn_lifecycle(&*heap, &*index, false)) };
}
pub unsafe fn sift_conn_alter(index: *mut HostRel) {
    unsafe { pg_result(index, || crate::conn::driver::alter_connections(&*index)) };
}
pub unsafe extern "C" fn sift_conn_leaves(
    index: *mut HostRel,
    defs: *mut SiftColDef,
    n: c_int,
    max: c_int,
    found: *mut c_int,
    nconn: *mut c_int,
) -> c_int {
    unsafe { pg_result_out(index, n, |out| sift_rs_conn_leaves(&*index, defs, n, max, found, nconn, out)) }
}
pub unsafe fn sift_conn_find(
    heap: *mut HostRel,
    index: *mut HostRel,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
    found: &mut c_int,
    parent_index: *mut u32,
) -> c_int {
    unsafe {
        pg_result_out(index, -1, |out| {
            sift_rs_conn_find(&*heap, &*index, fk, parent_relid, parent_key, found, parent_index, out)
        })
    }
}
pub unsafe extern "C" fn sift_conn_auto(heap: *mut HostRel, index: *mut HostRel) {
    unsafe { pg_result(index, || sift_rs_conn_auto(&*heap, &*index)) };
}
pub unsafe extern "C" fn sift_conn_enable(
    heap: *mut HostRel,
    index: *mut HostRel,
    read_after: bool,
    tag_att: i16,
) -> u64 {
    unsafe {
        pg_rs_call_out(index, 0u64, |out, eb| {
            crate::guard::run_ffi(eb, || sift_rs_conn_enable(heap, index, read_after, tag_att, out))
        })
    }
}
pub unsafe extern "C" fn sift_conn_horizon(index: *mut HostRel) -> u32 {
    unsafe {
        pg_result_out(index, 0u32, |out| {
            *out = insert_horizon(&*index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_tags(
    att: i16,
    keys: *const i64,
    nkeys: u32,
    km: *mut SiftKeyMap,
) -> *mut SiftConnTagsC {
    unsafe { pg_global::result_out(ptr::null_mut(), |out| sift_rs_conn_tags(att, keys, nkeys, km.cast(), out)) }
}
pub unsafe extern "C" fn sift_conn_take(
    heap: *mut HostRel,
    index: *mut HostRel,
    resolve: *mut sift_abi::HostSnap,
    stamp: *mut SiftConnStampC,
    gen_out: *mut SiftConnGenC,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |out| {
            sift_rs_conn_take(heap, index, resolve, stamp, gen_out, out)
        })
    }
}
pub unsafe fn sift_conn_gen(index: *mut HostRel, gen_out: &mut SiftConnGenC) -> bool {
    unsafe { sift_pg_base::pg::frame::pg_result_out(index, false, |out| sift_rs_conn_gen(index, gen_out, out)) }
}
pub unsafe extern "C" fn sift_conn_vouches(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    snap: *mut sift_abi::HostSnap,
) -> c_int {
    unsafe { pg_result_out(index, 0, |out| sift_rs_conn_vouches(&*heap, &*index, &*stamp, snap, out)) }
}
pub unsafe extern "C" fn sift_conn_changed_by(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    snap: *mut sift_abi::HostSnap,
    cap: u32,
    adds: bool,
    tags: *mut SiftConnTagsC,
    out: *mut SiftConnKeysC,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |res| {
            sift_rs_conn_changed(SiftRsConnChangedArgs {
                heap,
                index,
                stamp,
                snap,
                cap,
                adds,
                mode: 0,
                tags,
                keys_out: out,
                out: res,
            })
        })
    }
}
pub unsafe extern "C" fn sift_conn_changed(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    snap: *mut sift_abi::HostSnap,
    cap: u32,
    heap_rows: bool,
    out: *mut SiftConnKeysC,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |res| {
            sift_rs_conn_changed(SiftRsConnChangedArgs {
                heap,
                index,
                stamp,
                snap,
                cap,
                adds: false,
                mode: i32::from(heap_rows),
                tags: ptr::null_mut(),
                keys_out: out,
                out: res,
            })
        })
    }
}
/* ---- Vtable entrypoints wired into `f1_pg_parallel_build.c` ops tables ---- */
pub unsafe extern "C" fn sift_rs_f1_jops_take(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    stamp: *mut SiftConnStampC,
) -> c_int {
    unsafe { sift_conn_take(heap, index, snap, stamp, ptr::null_mut()) }
}
pub unsafe extern "C" fn sift_rs_f1_jops_state(index: *mut HostRel, lineage: *mut u64, records: *mut u64) -> bool {
    unsafe {
        let mut g = SiftConnGenC { lineage: 0, records: 0, trim: 0, _pad: 0 };
        if !(sift_conn_gen(index, &mut g)) {
            return false;
        }
        *lineage = g.lineage;
        *records = g.records;
        true
    }
}
pub unsafe extern "C" fn sift_rs_f1_jops_alter(_heap: *mut HostRel, index: *mut HostRel) {
    unsafe { sift_conn_alter(index) };
}
pub unsafe extern "C" fn sift_rs_f1_jops_fill(index: *mut HostRel, fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { pg_result(index, || sift_rs_conn_fill_srf(&*index, &*fcinfo)) };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_cops_conn(
    heap: *mut HostRel,
    index: *mut HostRel,
    fk: i16,
    parent: u32,
    key: i16,
    parent_index: *mut u32,
) -> c_int {
    let mut leaf = 0;
    unsafe { sift_conn_find(heap, index, fk, parent, key, &mut leaf, parent_index) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_cops_proof(
    index: *mut HostRel,
    c: c_int,
    oldest: *mut SiftConnStampC,
    clean: *mut bool,
) -> *const c_char {
    unsafe {
        pg_result_out(index, ptr::null(), |out| {
            let proof = found_proof(&*index, c)?;
            (*oldest, *clean) = (proof.oldest, proof.clean);
            *out = proof.refused.map_or(ptr::null(), core::ffi::CStr::as_ptr);
            Ok(())
        })
    }
}
pub unsafe fn sift_f1_found_leaf(index: *mut HostRel, lay: *const SiftSrcLayoutC, attno: c_int) -> *const SiftSrcLeafC {
    let mut out = ptr::null();
    unsafe {
        pg_result(index, || {
            let ra = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 5, i32s_3: attno).try_run()?;
            let c = ra.i32s_3;
            let cr = conn_rel_info(index.as_ref())?;
            if c < 0 || c >= cr.i32s_4 {
                let im = rel_meta_info(index)?;
                return Err(SiftError::invariant(format!(
                    "index {} has no connection {c} to read the found flag of",
                    im.oid
                )));
            }
            let idx = *cr.p1.cast::<c_int>().add(c as usize);
            out = (*lay).leaf.add(idx as usize);
            Ok(())
        });
    }
    out
}
