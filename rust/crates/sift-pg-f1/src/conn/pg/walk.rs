use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::ParallelBuild;
use crate::bm25::SiftSegEntry;
use crate::build::pg::ops::{pg_mem_assert_within, pg_mem_init_sub};
use crate::conn::driver::{
    insert_horizon, sift_rs_conn_auto, sift_rs_conn_enable, sift_rs_conn_fill_srf, sift_rs_conn_find,
    sift_rs_conn_inserted_rows, sift_rs_conn_leaves,
};
use crate::conn::fill_found::found_proof;
use crate::conn::pg::io::{SIFT_TOMB_KEYS_KEY, SIFT_TOMB_KEYS_TAGATT_SHIFT, conn_rel_info};
use crate::conn::{
    CONN_TAGS_MAX_KEYS, ConnJournalInfo, SIFT_CONN_NO_JOURNAL, SIFT_CONN_OK, SiftConnGenC, SiftConnKeysC,
    SiftConnStampC, SiftConnTagsC, conn_changed_impl, conn_vouch_impl, sift_conn_tags_add, sift_rs_conn_take,
};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::dml::open_table::in_context;
use crate::host::sift_keymap_member_hash;
use crate::root::pg_callbacks::{rel_meta_info, xid_op};
use crate::root::rowkey::sift_col_track_on;
use crate::root::supersede::tombs_flush_impl;
use crate::root::tomblog::col_log_impl;
use crate::table::col::api::SiftColDef;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::entry::sift_xid_state;
use crate::tomb::iter::TombKeyWalk;
use crate::tomb::journal::JournalWalk;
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
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg_leaf;
enum JournalSource<'a> {
    Key(TombKeyWalk<'a>),
    Pages(JournalWalk<'a>),
}
pub(crate) struct ConnWalkHandle<'a> {
    index: &'a HostRel,
    walk: JournalSource<'a>,
    mt: Box<SiftMemTrackerC>,
    i: u64,
}
pub(in crate::conn) fn read_conn_journal_info<'a>(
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
            let log_p = if sift_col_track_on(index.as_ptr()) { col_log_impl(index, false)? } else { None };
            let Some(log_p) = log_p else {
                info.why = SIFT_CONN_NO_JOURNAL;
                return Ok(info);
            };
            let log = &*log_p.as_ptr().cast::<CSiftTombLog>();
            if !log.keys_cover || log.keys.lineage == 0 {
                info.why = SIFT_CONN_NO_JOURNAL;
                return Ok(info);
            }
            let ok_log = sift_rs_col_track_ok_log(index, heap, snap, Some(log_p))?;
            if !ok_log {
                info.why = ConnWhy::NotComplete as c_int;
            } else {
                info.lineage = log.keys.lineage;
                info.trim = log.keys.trim;
                info.tagatt = (log.keys.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i16;
                info.log = PgRef::from_raw(log_p.as_ptr().cast());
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
    pub(crate) fn open(
        index: &'a HostRel,
        log: Option<&'a mut CSiftTombLog>,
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
                Ok(JournalSource::Pages(JournalWalk::begin(index, log, xmin, page_tags, walk_cx)?))
            } else {
                let full_log = col_log_impl(index, true)?;
                Ok(JournalSource::Key(TombKeyWalk::new(
                    full_log.map(|p| &*p.as_ptr().cast::<CSiftTombLog>()),
                    SIFT_TOMB_KEYS_KEY,
                )?))
            }
        })?;
        Ok(Self { index, walk, mt, i: 0 })
    }
    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, SiftError> {
        let next = in_context(self.index, || match &mut self.walk {
            JournalSource::Key(walk) => walk.next_entry(),
            JournalSource::Pages(pages) => pages.next_entry(),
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
pub(crate) fn sift_r3_conn_tags_fill_cb(tags: &mut SiftConnTagsC) -> Result<(), SiftError> {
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
    unsafe {
        sift_pg_base::pg::frame::global::result_out(None, |out| {
            let r = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 3, p0: st, u32s_0: horizon).try_run()?;
            *out = r.b0.then_some(r.u64s_0);
            Ok(())
        })
    }
}
/* ---- Public C connection entrypoints ---- */
pub extern "C" fn sift_conn_inserted_rows(_heap: Option<&HostRel>, index: &HostRel, stamp: &SiftConnStampC) -> u64 {
    crate::common::rel_result_out(Some(index), 0u64, |out| {
        *out = sift_rs_conn_inserted_rows(index, stamp)?;
        Ok(())
    })
}
pub extern "C" fn sift_conn_leaves(
    index: &HostRel,
    defs: Option<PgRef<'_, SiftColDef>>,
    n: c_int,
    max: c_int,
    found: Option<PgRef<'_, c_int>>,
    nconn: &mut c_int,
) -> c_int {
    unsafe {
        pg_result_out(index.as_ptr(), n, |out| {
            *nconn = 0;
            let defs = sift_pg_base::guard::opt_slice_mut(
                defs.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
                max.max(0) as usize,
            );
            let found = sift_pg_base::guard::opt_slice_mut(
                found.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
                crate::consts::SIFT_CONN_MAX_CONNECTIONS,
            );
            (*out, *nconn) = sift_rs_conn_leaves(index, defs, n, found)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_conn_auto(heap: Option<&HostRel>, index: Option<&HostRel>) {
    let (Some(heap), Some(index)) = (heap, index) else { return };
    crate::common::rel_result(Some(index), || sift_rs_conn_auto(heap, index));
}
pub extern "C" fn sift_conn_enable(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    read_after: bool,
    tag_att: i16,
) -> u64 {
    let (Some(heap), Some(index)) = (heap, index) else { return 0 };
    crate::common::rel_result_out(Some(index), 0u64, |out| {
        *out = sift_rs_conn_enable(heap, index, read_after, tag_att)?;
        Ok(())
    })
}
pub extern "C" fn sift_conn_horizon(index: Option<&HostRel>) -> u32 {
    let Some(index) = index else { return 0 };
    crate::common::rel_result_out(Some(index), 0u32, |out| {
        *out = insert_horizon(index)?;
        Ok(())
    })
}
pub fn conn_tags(att: i16, keys: &[i64], km: Option<&SiftKeyMap>) -> Result<Option<SiftConnTagsC>, SiftError> {
    if keys.len() > CONN_TAGS_MAX_KEYS as usize {
        return Ok(None);
    }
    let mut tags = SiftConnTagsC {
        att,
        all: false,
        saw_untagged: false,
        n: 0,
        fill: None,
        arg: ptr::null_mut(),
        page_tags: [0; crate::conn::SIFT_PJ_TAG_WORDS],
        map: [0; (crate::conn::SIFT_TOMB_TAG_MAX as usize + 8) / 8],
    };
    if let Some(map) = km.filter(|_| !keys.is_empty()) {
        let raw = map.as_ptr().cast::<sift_pg_base::abi::engine::CSiftKeyMap>();
        unsafe {
            crate::conn::pg::probe::with_keymap(PgRef::from_raw(raw), || {
                let map = &*raw;
                let words: Vec<_> = keys.iter().map(|&key| sift_keymap_member_hash(map, key) as i64).collect();
                sift_conn_tags_add(&mut tags, &words);
                Ok(())
            })?;
        }
    } else {
        sift_conn_tags_add(&mut tags, keys);
    }
    Ok(Some(tags))
}
pub extern "C" fn sift_conn_take(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    resolve: Option<&sift_abi::HostSnap>,
    stamp: Option<&mut SiftConnStampC>,
) -> c_int {
    let (Some(heap), Some(index), Some(stamp)) = (heap, index, stamp) else { return 0 };
    unsafe {
        pg_result_out(index.as_ptr(), 0, |out| {
            let mut taken = SiftConnStampC::default();
            *out = sift_rs_conn_take(heap, index, resolve, &mut taken)?;
            if *out == SIFT_CONN_OK {
                *stamp = taken;
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_conn_vouches(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    stamp: Option<&SiftConnStampC>,
    snap: Option<&sift_abi::HostSnap>,
) -> c_int {
    let (Some(heap), Some(index), Some(stamp)) = (heap, index, stamp) else { return 0 };
    crate::common::rel_result_out(Some(index), 0, |out| {
        *out = conn_vouch_impl(heap, index, stamp, snap)?.why;
        Ok(())
    })
}
pub extern "C" fn sift_conn_changed_by(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    stamp: Option<&SiftConnStampC>,
    snap: Option<&sift_abi::HostSnap>,
    cap: u32,
    adds: bool,
    tags: Option<&mut SiftConnTagsC>,
    out: Option<&mut SiftConnKeysC>,
) -> c_int {
    let (Some(heap), Some(index), Some(stamp), Some(out)) = (heap, index, stamp, out) else { return 0 };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), 0, |res| {
            let mut keys = SiftConnKeysC::default();
            *res = conn_changed_impl(heap, index, stamp, snap, cap, adds, 0, tags, &mut keys)?;
            *out = keys;
            Ok(())
        })
    }
}
pub extern "C" fn sift_conn_changed(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    stamp: Option<&SiftConnStampC>,
    snap: Option<&sift_abi::HostSnap>,
    cap: u32,
    heap_rows: bool,
    out: Option<&mut SiftConnKeysC>,
) -> c_int {
    let (Some(heap), Some(index), Some(stamp), Some(out)) = (heap, index, stamp, out) else { return 0 };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), 0, |res| {
            let mut keys = SiftConnKeysC::default();
            *res = conn_changed_impl(heap, index, stamp, snap, cap, false, i32::from(heap_rows), None, &mut keys)?;
            *out = keys;
            Ok(())
        })
    }
}
/* ---- Vtable entrypoints wired into `f1_pg_parallel_build.c` ops tables ---- */
pub extern "C" fn sift_rs_f1_jops_state(
    index: Option<&HostRel>,
    lineage: Option<&mut u64>,
    records: Option<&mut u64>,
) -> bool {
    let (Some(index), Some(lineage), Some(records)) = (index, lineage, records) else { return false };
    unsafe {
        pg_result_out(index.as_ptr(), false, |out| {
            let (generation, valid) = connection_generation(index)?;
            if valid {
                *lineage = generation.lineage;
                *records = generation.records;
            }
            *out = valid;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_f1_jops_alter(_heap: Option<&HostRel>, index: Option<&HostRel>) {
    let Some(index) = index else { return };
    crate::common::rel_result(Some(index), || crate::conn::driver::alter_connections(index));
}
pub extern "C" fn sift_rs_f1_jops_fill(index: Option<&HostRel>, fcinfo: Option<&sift_abi::HostCallInfo>) -> usize {
    if let (Some(index), Some(fcinfo)) = (index, fcinfo) {
        crate::common::rel_result(Some(index), || sift_rs_conn_fill_srf(index, fcinfo));
    }
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_cops_conn(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    fk: i16,
    parent: u32,
    key: i16,
    parent_index: Option<&mut u32>,
) -> c_int {
    let (Some(heap), Some(index), Some(parent_index)) = (heap, index, parent_index) else { return -1 };
    unsafe {
        pg_result_out(index.as_ptr(), -1, |out| {
            if let Some(pair) = sift_rs_conn_find(heap, index, fk, parent, key)? {
                (*out, *parent_index) = pair
            }
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_cops_proof(
    index: Option<&HostRel>,
    c: c_int,
    oldest: Option<&mut SiftConnStampC>,
    clean: Option<&mut bool>,
) -> *const c_char {
    let (Some(index), Some(oldest), Some(clean)) = (index, oldest, clean) else { return ptr::null() };
    unsafe {
        pg_result_out(index.as_ptr(), ptr::null(), |out| {
            let proof = found_proof(index, c)?;
            (*oldest, *clean) = (proof.oldest, proof.clean);
            *out = proof.refused.map_or(ptr::null(), core::ffi::CStr::as_ptr);
            Ok(())
        })
    }
}
pub(crate) fn sift_f1_found_leaf<'a>(
    index: Option<&HostRel>,
    lay: &'a SiftSrcLayoutC,
    attno: c_int,
) -> Result<&'a SiftSrcLeafC, SiftError> {
    unsafe {
        let c = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 5, i32s_3: attno).try_run()?.i32s_3;
        let cr = conn_rel_info(index)?;
        if c < 0 || c >= cr.i32s_4 {
            let oid = match index {
                Some(index) => rel_meta_info(index)?.oid,
                None => 0,
            };
            return Err(SiftError::invariant(format!("index {oid} has no connection {c} to read the found flag of")));
        }
        let idx = *cr.p1.cast::<c_int>().add(c as usize);
        sift_pg_base::guard::opt_slice(lay.leaf, lay.nleaves.max(0) as usize)
            .get(idx as usize)
            .ok_or_else(|| SiftError::invariant("invalid connection leaf"))
    }
}
