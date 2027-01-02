use crate::abi::src::SiftColSourceC;
use crate::col::pg_prim::{sift_cpg_mem_budget, sift_cpg_xid_state};
use crate::core::misc_state::SiftKeyRangeC;

use crate::core::SiftColBatchC;
use crate::host::vis_begin;
use crate::leaf::pg;
use crate::leaf::rollup_callbacks::sift_col_segments_opened;
use crate::leaf::scan_visibility::*;
use crate::leaf::segment_callbacks::{pg_mem_assert_within, pg_mem_init_sub};
use crate::scan::SiftColVisibilityC;
use crate::scan::source::ops::sift_rs_col_check_access;
use crate::scan::view_mem::{ColViewHdrC, scan_view_load_impl, sift_rs_col_dv_open};
use crate::scan::{COLO_TABLE, ColCursor};
use sift_pg_base::pg::{McxtOps, context};

use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::segment::Segment;
use crate::store::ops::CSiftDirSnapshot;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftCDictC, SiftColValueC};
use crate::tomb::iter::TombKeyWalk;
use crate::tomb::verdict::tomb_verdict;
use crate::track::transaction_hooks::sift_r3_trk_xid_is_current;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;

use std::ffi::CString;
pub(crate) unsafe fn cdict_match_try(
    d: sift_pg_base::pg::borrow::PgRef<'_, SiftCDictC>,
    op: c_int,
    c_val: &SiftColValueC,
    lut: &mut [u64],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            let value = ptr::from_ref(c_val).cast();
            sift_pg_table::col::dict_order::sift_cdict_match(d.as_ptr().cast(), op, value, 1, lut.as_mut_ptr());
        })
    }
}
pub(crate) unsafe fn cseg_decode_unit_leaves_try(
    seg: Segment<'_>,
    u: u32,
    want: &[bool],
    b: &mut SiftColBatchC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            crate::leaf::segment_exports::sift_cseg_decode_unit_leaves(
                core::ptr::from_ref(seg.record()).cast_mut().cast(),
                u,
                want.as_ptr(),
                ptr::from_mut(b).cast(),
            )
        })
    }
}
pub(crate) fn gkept_fail_hook_try(err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::test_order_fail(err) }.0
}
pub(crate) fn check_access_try(heap: &HostRel, flags: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::pg_class_aclcheck(heap, u64::from(flags), err) }.0
}
pub(crate) fn apply_deletions(seg: Segment<'_>, u: u32, live: Option<&mut [u64]>) -> bool {
    unsafe {
        let Some(o) = seg.dv.get().cast::<ColDvOvC<'_>>().as_mut() else { return false };
        let n = seg.units()[u as usize].nrows;
        let nw = n.div_ceil(64) as usize;
        if o.cur_gen != seg.entry.seg_gen || o.cur_unit != u {
            let log = o.log.as_ptr();
            let bits = &mut o.scratch[..nw];
            bits.fill(0);
            let log_gen = (*log.cast::<crate::tomb::abi::CSiftTombLog>()).generation;
            if log_gen != o.generation {
                o.stale = true;
            } else {
                sift_pg_base::pg::frame::pg_result(seg.index, || {
                    let mut walk = TombKeyWalk::new(
                        log.cast::<crate::tomb::abi::CSiftTombLog>().as_ref(),
                        dv_key(seg.entry.seg_gen, u),
                    )?;
                    while walk.next_deletion(o.rec)? {
                        let r = &*o.rec;
                        if r.generation != seg.entry.seg_gen || r.desc.part != u {
                            continue;
                        }
                        let dels = if r.xid == o.memo_xid && !sift_r3_trk_xid_is_current(r.xid) {
                            o.memo_deletes
                        } else {
                            let head = sift_abi::ffi::CSiftTomb {
                                key: 0,
                                xid: r.xid,
                                cid: r.cid,
                                succ: 0,
                                kind: SIFT_TOMB_DELETE as u16,
                                flags: 0,
                                seq: 0,
                            };
                            let v = tomb_verdict(o.snap, &head)?;
                            if v == SIFT_TOMB_UNKNOWN {
                                let q = pg::index_state(o.index.as_ptr().cast());
                                let nm = sift_pg_base::cstr::cstr_lossy(q.3.cast());
                                let msg = CString::new(format!(
                                        "a deletion record of index \"{nm}\" names a transaction that the commit log no longer holds"
                                    ))
                                    .unwrap_or_default();
                                return pg::run(|eb| {
                                    pg::raw::damage_relation(
                                        msg.as_ptr(),
                                        o.index,
                                        c"VACUUM the table to fold it, or REINDEX.".as_ptr(),
                                        eb,
                                    )
                                });
                            }
                            o.memo_xid = r.xid;
                            o.memo_deletes = v == B3_TOMB_DELETES;
                            o.memo_deletes
                        };
                        if !dels {
                            continue;
                        }
                        if r.desc.row_lo + r.desc.span > n {
                            let q = pg::index_state(seg.index.cast());
                            let nm = sift_pg_base::cstr::cstr_lossy(q.3.cast());
                            let msg = CString::new(format!(
                                "sift_col: a deletion record of index \"{nm}\" names rows past unit {u} of segment {}",
                                seg.entry.seg_gen
                            ))
                            .unwrap_or_default();
                            return pg::run(|eb| pg::raw::damage_data(msg.as_ptr(), seg.index, eb));
                        }
                        sift_dv_or_bits(r, bits)?;
                    }
                    Ok(())
                });
            }
            let ndead: u32 = bits.iter().map(|w| w.count_ones()).sum();
            o.cur_gen = seg.entry.seg_gen;
            o.cur_unit = u;
            o.has_deletions = ndead > 0;
            if ndead > 0 {
                sift_col_marks_note(
                    o.index,
                    log_gen,
                    (COL_DV_UNIT_PRICE as u64) + u64::from(ndead) * (COL_DV_ROW_PRICE as u64),
                );
            }
            pg_global::result(|| pg_mem_assert_within(&mut o.mt));
        }
        if o.has_deletions
            && let Some(live) = live
        {
            for (word, deleted) in live.iter_mut().zip(&o.scratch[..nw]) {
                *word &= !deleted;
            }
        }
        o.has_deletions
    }
}
pub(crate) fn dvec_open_try(src: &mut SiftColSourceC, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let Some(log_raw) = src.hf_log().map(sift_pg_base::pg::borrow::PgRef::as_ptr) else { return Ok(()) };
            let log = sift_pg_base::pg::borrow::PgRef::from_raw(log_raw).unwrap_unchecked();
            if !(*log_raw.cast::<crate::tomb::abi::CSiftTombLog>()).has_deletions() || hf_ignore_tombs() {
                return Ok(());
            }
            let dv_oldest = pg::dv_oldest(log_raw);
            if xid_is_normal(dv_oldest) && sift_cpg_xid_state(dv_oldest) == SIFT_XID_UNKNOWN {
                src.hf = -1;
                return Ok(());
            }
            let cx =
                context(crate::common::allocset_create(src.mcxt.as_ref(), c"sift_col deletion records")?.into_raw());
            let o = context(src.mcxt).alloc(ColDvOvC {
                log,
                generation: src.hfgen,
                index: src.storage(),
                snap: &*src.snap,
                stale: false,
                mt: Default::default(),
                rec: cx.zeroed::<crate::dml::tomb_dv::CSiftDvRec>()?.leak(),
                scratch: cx.alloc_zeroed_slice(SIFT_COL_NWORDS_MAX)?,
                cur_gen: 0,
                cur_unit: 0,
                has_deletions: false,
                memo_xid: 0,
                memo_deletes: false,
            })?;
            pg_mem_init_sub(&mut o.mt, c"col_dv_overlay", cx, sift_cpg_mem_budget(1, 1, 1))?;
            let raw = ptr::from_mut(o).cast::<c_void>();
            for cur in &src.cursors {
                cur.segment().dv.set(raw);
            }
            if let Some(dv) = sift_pg_base::pg::borrow::PgRef::from_raw(raw) {
                src.set_dvov(dv);
            }
            Ok(())
        })
    }
}
pub(crate) fn vis_filter_page_try(
    v: &SiftColVisibilityC,
    blk: u32,
    offsets: &mut [u64; sift_abi::format::SIFT_OFFMASK_WORDS],
) -> Result<(), sift_host::SiftError> {
    let v = ptr::from_ref(v).cast();
    unsafe { pg::filter_page(v, u64::from(blk), offsets.as_mut_ptr().cast()) }.map(|_| ())
}
/// The heap pages a scan reads, named one by one for read-ahead.
pub(crate) trait BlockStream {
    /// The next page, or `u32::MAX` after the last.
    fn next_block(&mut self) -> u32;
}
unsafe extern "C" fn next_block<T: BlockStream>(stream: *mut c_void) -> u32 {
    // SAFETY: the reader was started with this stream.
    unsafe { &mut *stream.cast::<T>() }.next_block()
}
/// Starts reading ahead the pages that `ahead` names, or stops when there is none.
///
/// # Safety
/// `ahead` must stay where it is until the read-ahead is stopped.
pub(crate) unsafe fn vis_stream_try<T: BlockStream>(
    v: &SiftColVisibilityC,
    ahead: Option<&mut T>,
    whole: bool,
) -> Result<(), sift_host::SiftError> {
    let (next, arg) = ahead.map_or((ptr::null_mut(), ptr::null_mut()), |ahead| {
        ((next_block::<T> as *mut u8).cast(), ptr::from_mut(ahead).cast())
    });
    unsafe { pg::stream(ptr::from_ref(v).cast(), next, arg, whole) }.map(|_| ())
}
pub(crate) fn vis_counters_call(v: &SiftColVisibilityC) -> i64 {
    let mut eb = SiftErrBuf::default();
    let mut pages = 0i64;
    let v = ptr::from_ref(v).cast();
    let _ = unsafe { pg::raw::counters(v, (&raw mut pages).cast(), &mut eb).0 };
    pages
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn open_table_pg_try(
    rel: &HostRel,
    schema: &SiftColSchema,
    dir: &crate::store::ops::CSiftDirSnapshot,
    layouts: &[Option<&SiftColSchema>],
    vis: &SiftColVisibilityC,
    heap_sbs: u32,
    mcxt: &HostMemCtx,
    out: &mut Option<NonNull<sift_abi::HostColSource>>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let src =
                SiftColSourceC::allocate(rel, rel, schema, mcxt, SIFT_COLO_NOWBUF | SIFT_COLO_NOCHECKS | COLO_TABLE)?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt.as_ptr());
            let segs_sl = crate::store::ops::column_entries(dir);
            let nsegs_u = segs_sl.len();

            let lay_sl = &layouts[..nsegs_u];
            let shash = schema.hash;
            let mut nseg = 0usize;
            for (e, &lay) in segs_sl.iter().zip(lay_sl) {
                if e.kind == SIFT_SEG_IMMUTABLE
                    && (e.flags & SIFT_SEG_SCOPE) == 0
                    && lay.is_some_and(|lay| lay.hash == shash)
                {
                    nseg += 1;
                }
            }
            src.dir = ptr::from_ref(dir).cast_mut().cast();
            src.cursors.reserve(nseg);
            for (e, &lay) in segs_sl.iter().zip(lay_sl) {
                if e.kind == SIFT_SEG_IMMUTABLE
                    && (e.flags & SIFT_SEG_SCOPE) == 0
                    && lay.is_some_and(|lay| lay.hash == shash)
                {
                    let seg = cseg_open_impl(rel, e, mcxt)?;
                    if seg.schema().hash != shash {
                        return sift_pg_base::guard::call_host(|eb| {
                            invariant_fail_try(
                                c"sift_table: a segment holds another layout than its directory entry names",
                                eb,
                            )
                        });
                    }
                    src.cursors.push(ColCursor::new(seg));
                }
            }
            sift_col_segments_opened += src.cursors.len() as i64;
            src.visibility = *vis;
            src.heap_sbs = heap_sbs;
            src.cnt.segments = src.cursors.len() as u64;
            *out = NonNull::new(ptr::from_mut(src).cast());
            Ok(())
        })
    }
}
pub fn sift_rs_col_open<'cx>(
    heap: &HostRel,
    index: &HostRel,
    snapshot: &sift_abi::HostSnap,
    mcxt: &'cx HostMemCtx,
    flags: u32,
    view: Option<sift_pg_base::pg::borrow::PgRef<'_, ColViewHdrC>>,
    mut keys: Option<&SiftKeyRangeC>,
) -> Result<&'cx mut SiftColSourceC, sift_host::SiftError> {
    unsafe {
        let schema: *mut SiftColSchema = pg::run(|eb| pg::raw::buffer_schema(index, eb))?.cast();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt.as_ptr());
        let src = SiftColSourceC::allocate(heap, index, &*schema, mcxt, flags)?;
        let tq = pg::isolation_flags();
        let is_ser = tq.0 != 0;
        if tq.4 {
            keys = None;
        }
        if (flags & SIFT_COLO_NOCHECKS) == 0 {
            sift_pg_base::host_result!(sift_rs_col_check_access(heap, flags))?;
        }
        if is_ser {
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::server::PredicateLockRelation(heap.as_ptr(), snapshot.as_ptr())
            })?;
        }
        src.snap = if (flags & SIFT_COLO_SNAP_HELD) != 0 {
            snapshot.as_ptr()
        } else {
            sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::abi::pg_sys::RegisterSnapshot(snapshot.as_ptr()))?
        };
        let leader_end = scan_view_load_impl(src, heap, view, keys)?;
        src.dir_checked = src.directory().version;
        src.dir_current = true;
        src.dirbuf = if flags & COLO_TABLE == 0 { crate::store::directory_exports::dir_pin_rs(index)? } else { 0 };
        let dir_ref = &*src.dir.cast::<CSiftDirSnapshot>();
        let meta_flags = u32::from_ne_bytes([dir_ref.meta[20], dir_ref.meta[21], dir_ref.meta[22], dir_ref.meta[23]]);
        pg::run(|eb| pg::raw::quarantine_net(index, u64::from(meta_flags), eb))?;
        hf_open_pg_try(src)?;
        #[cfg(feature = "testing")]
        pg::open_gate()?;
        let dc = pg::run(|eb| pg::raw::lane_layout_error(false, src.dir.cast(), u64::from((&*src.schema).hash), eb))?;
        if (meta_flags & SIFT_COL_META_FLAG) == 0 || dc != 0 {
            pg::run(|eb| pg::raw::lane_layout_error(true, index.as_ptr().cast(), 0, eb))?;
        }
        let segs = crate::store::ops::column_entries(&*src.dir.cast());
        src.cursors.reserve(segs.len());
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = cseg_open_impl(index, e, mcxt)?;
                src.cursors.push(ColCursor::new(seg));
            }
        }
        sift_col_segments_opened += src.cursors.len() as i64;
        sift_rs_col_dv_open(src)?;
        vis_begin(&mut src.vis, heap, Some(snapshot), None, 0)?;
        jitter();
        pg::vis(&raw mut src.vis, &raw mut src.visibility);
        if !leader_end {
            for cur in &src.cursors {
                let seg = cur.segment().record();
                if cseg_keyed(seg) && seg.nsb > 0 {
                    let last_id = opt_slice(seg.sbdir, seg.nsb as usize)[(seg.nsb - 1) as usize].id;
                    src.heap_sbs = src.heap_sbs.max(last_id + 1);
                }
            }
        }
        src.cnt.segments = src.cursors.len() as u64;
        Ok(src)
    }
}
pub(crate) unsafe fn close_pg_try(src: &mut SiftColSourceC, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            for cur in &src.cursors {
                cseg_close_impl(cur.segment())?;
            }
            if (src.flags & COLO_TABLE) == 0 {
                pg::maint_release_buffer(i64::from(src.dirbuf))?;
                pg::run(|eb| pg::raw::vis_end(&raw mut src.vis, eb))?;
                if (src.flags & SIFT_COLO_SNAP_HELD) == 0 {
                    pg::run(|eb| pg::raw::unregister_snapshot(src.snap, eb))?;
                }
            }
            Ok(())
        })
    }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn paranoid_report(src: &mut SiftColSourceC, cu: &crate::scan::ColUnit<'_>, blk: u32, off: u16) {
    let mut eb = SiftErrBuf::default();
    // SAFETY: the source and its unit are open.
    unsafe {
        let generation = cu.seg.as_ref().map_or(0, |seg| seg.entry.seg_gen);
        let kind = if cu.lane { "lane" } else { "stored" };
        let unit = CString::new(format!("{kind} unit sb {} gen {generation}", cu.sb)).unwrap_or_default();
        let _ = pg::raw::paranoid_read(src.heap(), src.snap, unit.as_ptr(), blk.into(), off.into(), &mut eb).0;
    }
}
