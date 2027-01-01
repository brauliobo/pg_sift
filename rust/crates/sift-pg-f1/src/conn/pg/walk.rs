use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::ParallelBuild;
use crate::bm25::SiftSegEntry;
use crate::build::pg::ops::{pg_mem_assert_within, pg_mem_init_sub};
use crate::conn::driver::{
    insert_horizon, sift_rs_conn_auto, sift_rs_conn_enable, sift_rs_conn_fill_srf, sift_rs_conn_find,
    sift_rs_conn_inserted_rows, sift_rs_conn_leaves, sift_rs_conn_lifecycle,
};
use crate::conn::fill_found::found_proof;
use crate::conn::pg::io::{SIFT_TOMB_KEYS_KEY, SIFT_TOMB_KEYS_TAGATT_SHIFT, conn_rel_info};
use crate::conn::{
    CONN_TAGS_MAX_KEYS, ConnJournalInfo, SIFT_CONN_NO_JOURNAL, SIFT_CONN_OK, SiftConnGenC, SiftConnKeysC,
    SiftConnStampC, SiftConnTagsC, conn_changed_impl, conn_vouch_impl, sift_conn_tags_add, sift_conn_tags_lazy,
    sift_rs_conn_take,
};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::dml::open_table::in_context;
use crate::host::{sift_keymap_hold, sift_keymap_member_hash, sift_keymap_release};
use crate::root::pg_callbacks::{rel_meta_info, xid_op};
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
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::SiftKeyMap;
use sift_col_api::ConnWhy;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg_leaf;
enum JournalSource<'a> {
    Key(TombKeyWalk<'a>),
    Pages(&'a mut CSiftJournalWalk),
}
pub(crate) struct ConnWalkHandle<'a> {
    index: &'a HostRel,
    walk: JournalSource<'a>,
    mt: Box<SiftMemTrackerC>,
    i: u64,
}
pub(in crate::conn) unsafe fn read_conn_journal_info<'a>(
    heap: &HostRel,
    index: &'a HostRel,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<ConnJournalInfo<'a>, SiftError> {
    unsafe {
        in_context(index, || {
            let rsi = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr())).try_run()?;
            let (snap_xmin, is_mvcc, is_ser) = (rsi.u32s_0, rsi.b0, rsi.b1);
            let next_xid = xid_op(3)?;
            let mut info = ConnJournalInfo { why: SIFT_CONN_OK, snap_xmin, next_xid, ..Default::default() };
            if !is_mvcc || is_ser || snap_xmin < 3 {
                info.why = ConnWhy::Snapshot as c_int;
                return Ok(info);
            }
            let log_p = if sift_col_track_on(index.as_ptr()) { col_log_impl(index, false)? } else { ptr::null_mut() };
            if log_p.is_null() {
                info.why = SIFT_CONN_NO_JOURNAL;
                return Ok(info);
            }
            let log = &*log_p.cast::<CSiftTombLog>();
            if !log.keys_cover || log.keys.lineage == 0 {
                info.why = SIFT_CONN_NO_JOURNAL;
                return Ok(info);
            }
            let ok_log = sift_rs_col_track_ok_log(index, heap, snap, log_p.cast::<sift_abi::HostF1Log>().as_ref())?;
            if !ok_log {
                info.why = ConnWhy::NotComplete as c_int;
            } else {
                info.lineage = log.keys.lineage;
                info.trim = log.keys.trim;
                info.tagatt = (log.keys.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i16;
                info.log = sift_pg_base::pg::borrow::PgRef::from_raw(log_p.cast());
            }
            Ok(info)
        })
    }
}
pub fn connection_generation(index: &HostRel) -> Result<(SiftConnGenC, bool), SiftError> {
    in_context(index, || {
        tombs_flush_impl()?;
        let (k, n, cov) = crate::conn::pg::io::peek_keys(index)?;
        Ok((SiftConnGenC { lineage: k.lineage, records: n, trim: k.trim, _pad: 0 }, cov && k.lineage != 0))
    })
}
impl<'a> ConnWalkHandle<'a> {
    pub(crate) unsafe fn open(
        index: &'a HostRel,
        log: Option<&mut CSiftTombLog>,
        xmin: u32,
        adds: bool,
        tags: Option<&SiftConnTagsC>,
        tagatt: i16,
        walk_cx: McxtRef<'a>,
    ) -> Result<Self, SiftError> {
        let mut mt = Box::<SiftMemTrackerC>::default();
        let walk = in_context(index, || unsafe {
            pg_mem_init_sub(&mut mt, c"col_conn_changed", walk_cx, 32 * 1024)?;
            if tags.is_some() || adds {
                let page_tags = tags.filter(|t| t.fill.is_none() && !t.all && t.att == tagatt).map(|t| &t.page_tags);
                let log = log.ok_or_else(|| crate::common::invariant_err("null tomb log"))?;
                Ok(JournalSource::Pages(sift_rs_f1_journal_begin(index, log, xmin, page_tags, walk_cx)?))
            } else {
                let full_log = col_log_impl(index, true)?;
                Ok(JournalSource::Key(TombKeyWalk::new(full_log.cast::<CSiftTombLog>().as_ref(), SIFT_TOMB_KEYS_KEY)?))
            }
        })?;
        Ok(Self { index, walk, mt, i: 0 })
    }
    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, SiftError> {
        let next = in_context(self.index, || match &mut self.walk {
            JournalSource::Key(walk) => walk.next_entry(),
            JournalSource::Pages(pages) => unsafe { sift_rs_f1_journal_next(pages) },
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
/// The rows of a write buffer, or none for another segment.
pub(crate) fn sift_r3_conn_wbuf_rows(index: &HostRel, e: &SiftSegEntry) -> Result<Option<u64>, SiftError> {
    if e.kind != crate::wbuf::SIFT_SEG_WBUF_OPEN && e.kind != crate::wbuf::SIFT_SEG_WBUF_SEALED {
        return Ok(None);
    }
    let (rows, _) = unsafe { sift_rs_cwbuf_summary(index, &*ptr::from_ref(e).cast())? };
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
    unsafe {
        pg_result_out(index, 0u64, |out| {
            *out = sift_rs_conn_inserted_rows(&*index, &*stamp)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_resolve(heap: *mut HostRel, index: *mut HostRel) {
    unsafe { pg_result(index, || sift_rs_conn_lifecycle(&*heap, &*index, false)) };
}
pub unsafe extern "C" fn sift_conn_leaves(
    index: *mut HostRel,
    defs: *mut SiftColDef,
    n: c_int,
    max: c_int,
    found: *mut c_int,
    nconn: *mut c_int,
) -> c_int {
    unsafe {
        pg_result_out(index, n, |out| {
            *nconn = 0;
            let defs = sift_pg_base::guard::opt_slice_mut(defs.cast(), max.max(0) as usize);
            let found = sift_pg_base::guard::opt_slice_mut(found.cast(), crate::consts::SIFT_CONN_MAX_CONNECTIONS);
            (*out, *nconn) = sift_rs_conn_leaves(&*index, defs, n, found)?;
            Ok(())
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
        pg_result_out(index, 0u64, |out| {
            *out = sift_rs_conn_enable(&*heap, &*index, read_after, tag_att)?;
            Ok(())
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
    if nkeys > CONN_TAGS_MAX_KEYS {
        return ptr::null_mut();
    }
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let keys = sift_pg_base::guard::opt_slice(keys, nkeys as usize);
            let tags = sift_conn_tags_lazy(att, None, ptr::null_mut());
            if km.is_null() || keys.is_empty() {
                sift_conn_tags_add(&mut *tags, keys)
            } else {
                let km = &mut *km.cast();
                sift_keymap_hold(km);
                let words: Vec<_> = keys.iter().map(|&key| sift_keymap_member_hash(km, key) as i64).collect();
                sift_keymap_release(km);
                sift_conn_tags_add(&mut *tags, &words)
            }
            *out = tags;
            Ok(())
        })
    }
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
            let mut st = SiftConnStampC::default();
            *out = sift_rs_conn_take(&*heap, &*index, resolve.as_ref(), &mut st)?;
            if *out == SIFT_CONN_OK {
                *stamp = st;
                if !gen_out.is_null() {
                    *gen_out = connection_generation(&*index)?.0
                }
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_vouches(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    snap: *mut sift_abi::HostSnap,
) -> c_int {
    unsafe {
        pg_result_out(index, 0, |out| {
            *out = conn_vouch_impl(&*heap, &*index, &*stamp, snap.as_ref())?.why;
            Ok(())
        })
    }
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
            let mut keys = SiftConnKeysC::default();
            *res = conn_changed_impl(&*heap, &*index, &*stamp, snap.as_ref(), cap, adds, 0, tags.as_mut(), &mut keys)?;
            out.write(keys);
            Ok(())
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
            let mut keys = SiftConnKeysC::default();
            *res = conn_changed_impl(
                &*heap,
                &*index,
                &*stamp,
                snap.as_ref(),
                cap,
                false,
                i32::from(heap_rows),
                None,
                &mut keys,
            )?;
            out.write(keys);
            Ok(())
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
        pg_result_out(index, false, |out| {
            let (generation, valid) = connection_generation(&*index)?;
            if valid {
                *lineage = generation.lineage;
                *records = generation.records;
            }
            *out = valid;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_f1_jops_alter(_heap: *mut HostRel, index: *mut HostRel) {
    unsafe { pg_result(index, || crate::conn::driver::alter_connections(&*index)) };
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
    unsafe {
        pg_result_out(index, -1, |out| {
            if let Some(pair) = sift_rs_conn_find(&*heap, &*index, fk, parent, key)? {
                (*out, *parent_index) = pair
            }
            Ok(())
        })
    }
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
pub(crate) unsafe fn sift_f1_found_leaf<'a>(
    index: Option<&HostRel>,
    lay: &'a SiftSrcLayoutC,
    attno: c_int,
) -> Result<&'a SiftSrcLeafC, SiftError> {
    let ra = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 5, i32s_3: attno).try_run()? };
    let c = ra.i32s_3;
    let cr = conn_rel_info(index)?;
    if c < 0 || c >= cr.i32s_4 {
        let oid = match index {
            Some(index) => unsafe { rel_meta_info(index)? }.oid,
            None => 0,
        };
        return Err(SiftError::invariant(format!("index {oid} has no connection {c} to read the found flag of")));
    }
    let idx = unsafe { *cr.p1.cast::<c_int>().add(c as usize) };
    unsafe { sift_pg_base::guard::opt_slice(lay.leaf, lay.nleaves.max(0) as usize) }
        .get(idx as usize)
        .ok_or_else(|| SiftError::invariant("invalid connection leaf"))
}
