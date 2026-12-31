use crate::analyze::RsAnalyzer;
use crate::analyze::field_lengths;
use crate::analyze_doc::DocTerms;
use crate::dispatch::live::index_analyzer_config;
use crate::planner_maintenance::host;
use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg::{McxtOps, PgOwned};
use sift_pg_sys::pg::UnlockReleaseBuffer;

use sift_abi::HostRel;
#[cfg(feature = "testing")]
use sift_abi::SiftErrBuf;
use sift_host::SiftError;

#[cfg(feature = "testing")]
use crate::SiftTermInfo;
use crate::bm25::{
    sift_index_quarantined, sift_lane_init_page, sift_lane_link, sift_lane_lock_tail, sift_lane_refresh,
    sift_lane_seal_ex, sift_quarantine_stopped, sift_store_meta_has_flag, sift_xact_touch,
};
#[cfg(feature = "testing")]
use crate::chunk::sift_grp_count;
use crate::consts::SIFT_MAX_FIELDS;
#[cfg(feature = "testing")]
use crate::consts::SIFT_SIMD_ALIGN;
#[cfg(feature = "testing")]
use crate::consts::{SIFT_GRP_MAXTIDS, SIFT_KERN_PAD};
use crate::host::pg_mcxt_current;
#[cfg(feature = "testing")]
use crate::host::{check_interrupts_err, pg_alloc, pg_alloc_aligned};
use crate::index_access::document::KeyColumns;
#[cfg(feature = "testing")]
use crate::index_access::ranges_exec::check_st;
use crate::index_access::unique::{Prober, release_key};
use crate::inv_api::tid_to_key;
use crate::pg::server::sift_page_edit_end;
use crate::planner_maintenance::exports::{bm25_wbuf_fill_piece_cb, bm25_wbuf_fill_stage_cb, sift_wbuf_has_docs};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ConditionalLockPage, EXCLUSIVE_LOCK, GetCurrentSubTransactionId, ROW_EXCLUSIVE_LOCK,
    SIFT_MAINT_LOCK_BLKNO, UnlockPage, index_close, memory_context_alloc_zero, pg_try, relation_close,
    sift_maint_after_seal, sift_maint_make_room, sift_maint_self_promote, try_relation_open,
};
#[cfg(feature = "testing")]
use crate::posting_api::{sift_post_cursor, sift_post_open_blob};
#[cfg(feature = "testing")]
use crate::posting_tf_api::sift_post_group_tf;
use sift_bm25::planner_maintenance_write_buffer_records::RsWbufHint;
pub(super) use sift_bm25::planner_maintenance_write_buffer_records::{LinkLane, LockTail, OpenLane};
use sift_pg_base::abi::consts::{SIFT_LANES, SIFT_META_BM25_64BIT};
use sift_pg_base::abi::engine::{UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_NO};
use sift_pg_base::pg::McxtRef;
/// What the inserts of one statement share. PostgreSQL drops it with the information about the index.
pub(super) struct InsertState {
    analyzer: RsAnalyzer,
    keys: KeyColumns<'static>,
    prober: *mut Prober,
    layout: u32,
    stmt_docs: u32,
    pub deferred_seals: u8,
    fields: u8,
    pos_eligible: bool,
    lengths: [u16; SIFT_MAX_FIELDS],
}
static OOS_SENTINEL: u8 = 0;
pg_function!(unlock(buffer: i64) -> () => UnlockReleaseBuffer(buffer as i32));
pub(super) fn seal_lane(
    index: *mut HostRel,
    options: *mut c_void,
    size: u64,
    format: u64,
    fields: u64,
    force: bool,
) -> Result<u64, SiftError> {
    pg_try(|| unsafe {
        sift_lane_seal_ex(
            index,
            force,
            size as usize,
            format as u16,
            0,
            fields as u32,
            (sift_wbuf_has_docs as *const u8).cast(),
            options.cast(),
        )
    })
}
#[cfg(feature = "testing")]
pg_function!(rotate_lane(index: *mut HostRel, options: *mut c_void, size: u64, format: u64) -> u64 =>
    crate::bm25::sift_lane_rotate_ex(index, size as usize, format as u16, 0, options.cast()));
pub(super) fn open_lane(
    index: *mut HostRel,
    options: *mut c_void,
    block: u64,
    size: u64,
    format: u64,
) -> Result<OpenLane, SiftError> {
    pg_try(|| unsafe {
        let (mut g, mut h, mut rf) = (0u64, u32::MAX, 0u16);
        sift_lane_refresh(
            index,
            block as u32,
            c"analyzer options".as_ptr(),
            size as usize,
            format as u16,
            0,
            (sift_maint_make_room as *const u8).cast(),
            &mut g,
            &mut h,
            &mut rf,
            options.cast(),
        );
        OpenLane { generation: g, header: u64::from(h), format: u64::from(rf) }
    })
}
pub(super) fn lock_tail(index: *mut HostRel, entry: *mut c_void, generation: u64) -> Result<LockTail, SiftError> {
    pg_try(|| unsafe {
        let mut lane: c_int = 0;
        LockTail {
            buffer: i64::from(sift_lane_lock_tail(index, generation, entry.cast(), SIFT_LANES as c_int, &mut lane)),
            lane: i64::from(lane),
        }
    })
}
pg_function!(end_edit(index: *mut HostRel, edit: *mut c_void) -> () => sift_page_edit_end(index, edit.cast(), 1));
#[allow(clippy::too_many_arguments)]
pub(super) fn link_lane(
    index: *mut HostRel,
    arg: *mut c_void,
    generation: u64,
    header: u64,
    size: u64,
    block: u64,
    lane: i64,
    buffer: i64,
    staged: bool,
    mut crossed: bool,
) -> Result<LinkLane, SiftError> {
    pg_try(|| unsafe {
        LinkLane {
            buffer: i64::from(sift_lane_link(
                index,
                generation,
                header as u32,
                lane as c_int,
                buffer as i32,
                size as usize,
                block as u32,
                if staged {
                    (bm25_wbuf_fill_stage_cb as *const u8).cast()
                } else {
                    (bm25_wbuf_fill_piece_cb as *const u8).cast()
                },
                arg,
                &mut crossed,
            )),
            crossed,
        }
    })
}
pg_function!(init_page(page: *mut c_void, size: u64) -> () => sift_lane_init_page(page.cast(), size as usize));
pub(super) fn quarantined(index: *mut HostRel) -> Result<bool, SiftError> {
    let mut output_value: bool = Default::default();
    pg_try(|| unsafe {
        output_value = sift_index_quarantined(index);
        if output_value {
            sift_quarantine_stopped(index, 0 /* SIFT_SKIP_WRITE */);
        }
    })?;
    Ok(output_value)
}
pg_function!(after_seal(index: *mut HostRel, force: bool) -> () => sift_maint_after_seal(index, force));
pg_function!(open_relation(oid: u64) -> *mut HostRel => try_relation_open(oid as u32, ROW_EXCLUSIVE_LOCK));
pg_function!(close_relation(index: *mut HostRel) -> () => relation_close(index, sift_pg_base::pg::LockMode::NO_LOCK.as_raw()));
pub(super) fn touch() -> Result<(), SiftError> {
    pg_try(|| sift_xact_touch())
}
/// The arguments of `aminsert`.
#[derive(Clone, Copy)]
pub(super) struct InsertCall {
    pub index: *mut HostRel,
    pub heap: *mut HostRel,
    pub values: *const usize,
    pub nulls: *const bool,
    pub tid: *mut c_void,
    pub info: *mut c_void,
    pub check: c_int,
}
/// A row whose document goes to the write buffer.
pub(super) struct Insertion<'s> {
    pub document: DocTerms<'s>,
    pub lengths: &'s [u16],
    pub unique_key: Option<u64>,
    pub unique: bool,
    pub stage: bool,
    pub positions: bool,
    pub relid: u32,
    pub subid: u32,
    pub stmt_docs: u32,
    pub deferred_seals: u8,
}
pub(super) enum Prepared<'s> {
    Answer(bool),
    Write(Insertion<'s>),
}
/// Tells if an index that takes no writes may skip the row.
unsafe fn skip_insert(call: &InsertCall) -> Result<bool, SiftError> {
    // SAFETY: `call` holds the arguments of `aminsert`, whose index and values stay valid.
    let row = unsafe {
        KeyColumns::open(call.index, McxtRef::from_raw(pg_mcxt_current()))?.row(call.values.cast(), call.nulls)
    };
    if row.is_indexed() {
        // SAFETY: as above.
        pg_try(|| unsafe {
            host::set_insert_cache(call.info, crate::host::ffi_input(&raw const OOS_SENTINEL));
            sift_quarantine_stopped(call.index, 0 /* SIFT_SKIP_WRITE */);
        })?;
    }
    Ok(!row.is_indexed())
}
unsafe fn begin_inserts(call: &InsertCall, info: &host::InsertInfo) -> Result<*mut c_void, SiftError> {
    // SAFETY: `call` holds the arguments of `aminsert`, and `info` the contexts of its index.
    unsafe {
        let mut config = index_analyzer_config(call.index)?;
        let wide = pg_try(|| {
            let mut hint = info.amcache;
            if hint.is_null() {
                hint = memory_context_alloc_zero(info.index_context, size_of::<RsWbufHint>()).cast();
                host::set_index_cache(call.index, hint.cast());
            }
            let hint = &mut *hint.cast::<RsWbufHint>();
            if !hint.has_bm25_64bit {
                hint.bm25_64bit = sift_store_meta_has_flag(call.index, SIFT_META_BM25_64BIT);
                hint.has_bm25_64bit = true;
            }
            hint.bm25_64bit
        })?;
        let (layout, context) = (config.hash, McxtRef::from_raw(info.context));
        config.set_prefix_len(0);
        let state = context.own(InsertState {
            analyzer: RsAnalyzer::open(config)?,
            keys: KeyColumns::open(call.index, context)?,
            prober: ptr::null_mut(),
            layout,
            stmt_docs: 0,
            deferred_seals: 0,
            fields: config.nfields,
            pos_eligible: info.positions && !config.keyword && wide,
            lengths: [0; _],
        })?;
        host::set_insert_cache(call.info, state.as_opaque());
        Ok(state.as_opaque())
    }
}
/// The state of the inserts, or whether the row may be skipped.
///
/// # Safety
/// `call` must hold the arguments of `aminsert`, and the state is borrowed once at a time.
pub(super) unsafe fn insert_state<'a>(
    call: &InsertCall,
) -> Result<Result<(PgOwned<'a, InsertState>, host::InsertInfo), bool>, SiftError> {
    // SAFETY: the caller passes the arguments of `aminsert`.
    unsafe {
        let (info, stopped) = pg_try(|| {
            let info = host::insert_info(call.index, call.info);
            let stopped = info.cache == crate::host::ffi_input(&raw const OOS_SENTINEL);
            (info, stopped || sift_index_quarantined(call.index))
        })?;
        if stopped {
            return skip_insert(call).map(Err);
        }
        let state = if info.cache.is_null() { begin_inserts(call, &info)? } else { info.cache };
        Ok(Ok((PgOwned::from_opaque(state)?, info)))
    }
}
/// Analyzes the document of a row and checks its unique key.
///
/// # Safety
/// `call` must hold the arguments of `aminsert`, and `state` belong to its index.
pub(super) unsafe fn prepare_insert<'s>(
    state: &'s mut InsertState,
    info: &host::InsertInfo,
    call: &InsertCall,
) -> Result<Prepared<'s>, SiftError> {
    let InsertCall { index, heap, values, nulls, tid, check, .. } = *call;
    let InsertState { analyzer, prober, lengths, .. } = state;
    // SAFETY: the caller passes the arguments of `aminsert`.
    let row = unsafe { state.keys.row(values.cast(), nulls) };
    // SAFETY: the values live in the context of the statement.
    let Some(document) = row.document(unsafe { McxtRef::from_raw(pg_mcxt_current()) })? else {
        return Ok(Prepared::Answer(true));
    };
    let unique_key = row.unique_key()?;
    let layout = state.layout;
    let mut is_unique = |key| -> Result<bool, SiftError> {
        // SAFETY: the caller passes the arguments of `aminsert`, and the prober belongs to its statement.
        unsafe {
            if prober.is_null() {
                *prober = Prober::begin(heap, index, info.context)?;
            }
            (**prober).check(values.cast(), nulls, tid_to_key(tid.cast()), check, key, layout)
        }
    };
    let checked = unique_key.filter(|_| check != UNIQUE_CHECK_NO);
    if let Some(key) = checked.filter(|_| check == UNIQUE_CHECK_EXISTING) {
        return Ok(Prepared::Answer(is_unique(key)?));
    }
    let positions = state.pos_eligible && !info.narrow;
    analyzer.set_positions(positions);
    let Some(document) = analyzer.document(document.bytes(), unique_key)? else {
        return Err(SiftError::invariant("an insert has no memory budget"));
    };
    let lengths = &mut lengths[..usize::from(state.fields)];
    field_lengths(document.terms, lengths);
    let unique = checked.map_or(Ok(true), is_unique)?;
    // SAFETY: as above.
    let stage = !info.speculating || pg_try(|| host::heap_committed(heap, tid))?;
    state.stmt_docs += 1;
    Ok(Prepared::Write(Insertion {
        document,
        lengths,
        unique_key,
        unique,
        stage,
        positions,
        relid: info.relid as u32,
        // SAFETY: a read of the state of this backend.
        subid: unsafe { GetCurrentSubTransactionId() },
        stmt_docs: state.stmt_docs,
        deferred_seals: state.deferred_seals,
    }))
}
/// # Safety
/// `call` must hold the arguments of `aminsert`.
pub(super) unsafe fn finish_insert(
    state: &mut InsertState,
    call: &InsertCall,
    unique_key: Option<u64>,
) -> Result<(), SiftError> {
    state.analyzer.reset();
    match unique_key.filter(|_| call.check != UNIQUE_CHECK_NO) {
        // SAFETY: the caller holds the index open.
        Some(key) => unsafe { release_key(call.index, key) },
        None => Ok(()),
    }
}
pg_function!(promote(index: *mut HostRel) -> () => sift_maint_self_promote(index));
pub(super) fn close_index(index: *mut HostRel, exclusive: bool) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        index_close(index, if exclusive { ROW_EXCLUSIVE_LOCK } else { ACCESS_SHARE_LOCK });
    })
}
pub(super) fn maintenance_busy(index: *mut HostRel) -> Result<bool, SiftError> {
    let mut output_value: bool = Default::default();
    pg_try(|| unsafe {
        output_value = !ConditionalLockPage(index, SIFT_MAINT_LOCK_BLKNO, EXCLUSIVE_LOCK);
        if !output_value {
            UnlockPage(index, SIFT_MAINT_LOCK_BLKNO, EXCLUSIVE_LOCK);
        }
    })?;
    Ok(output_value)
}
#[cfg(feature = "testing")]
#[derive(Default)]
pub(super) struct BlobStats {
    pub posts: u64,
    pub total: u64,
}
#[cfg(feature = "testing")]
pub(super) fn blob_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<BlobStats, SiftError> {
    let mut result: BlobStats = Default::default();
    pg_try(|| {
        // SAFETY: walks posting blob in testing mode inside `SIFT_HOST_TRY`.
        unsafe {
            let args = host::walk_args(fcinfo);
            let raw_ptr = args.data.cast::<u8>();
            let len = args.len as usize;
            let mut info = SiftTermInfo::default();
            info.flags = args.a as u8;
            info.df = args.b as u32;
            info.codec_len = args.c as u64;
            info.nnib = args.d as u32;
            info.post_len = len as u64;
            let mcxt = pg_mcxt_current();
            let mut eb = SiftErrBuf::default();
            let (mut blob_raw, mut tf_raw) = (ptr::null_mut(), ptr::null_mut());
            check_st(pg_alloc_aligned(mcxt, len + SIFT_KERN_PAD, SIFT_SIMD_ALIGN, true, &mut blob_raw, &mut eb), &eb);
            check_st(pg_alloc(mcxt, SIFT_GRP_MAXTIDS + SIFT_KERN_PAD, false, false, &mut tf_raw, &mut eb), &eb);
            if len > 0 {
                sift_pg_base::guard::copy_opt(raw_ptr, blob_raw.cast::<u8>(), len);
            }
            let pc = sift_post_open_blob(&info, blob_raw.cast(), mcxt);
            let cur = sift_post_cursor(pc);
            let tf = tf_raw.cast::<u8>();
            let (mut posts, mut tfsum, mut grps) = (0u64, 0u64, 0u64);
            let limit = u64::from(info.df).min(1u64 << 24);
            while let Some(seek_fn) = (*cur).seek {
                let target = if (*cur).state != 0 { (*cur).g.gid + 1 } else { 0 };
                let g = seek_fn(cur, target);
                if g.is_null() {
                    break;
                }
                let cnt = sift_grp_count(g);
                grps += 1;
                if cnt > SIFT_GRP_MAXTIDS as u64 || grps > limit {
                    crate::dispatch::sift_codec_corrupt(c"cursor does not end".as_ptr());
                }
                crate::host::unwrap_or_raise(check_interrupts_err());
                sift_post_group_tf(pc, tf);
                for i in 0..(cnt as usize) {
                    tfsum += u64::from(*tf.add(i));
                }
                posts += cnt;
            }

            result.posts = posts;
            result.total = tfsum;
        }
    })?;
    Ok(result)
}
