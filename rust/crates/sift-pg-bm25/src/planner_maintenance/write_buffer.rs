use crate::planner_maintenance::host;
use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::SiftAnalyzerConfig;
#[cfg(feature = "testing")]
use crate::SiftTermInfo;
use crate::analyze::{sift_analyzer_nfields, sift_analyzer_reset, sift_analyzer_set_positions};
use crate::analyze_api::{sift_analyze_doc, sift_analyzer_create, sift_field_dl};
use crate::bm25::sift_index_quarantined;
use crate::bm25::sift_lane_init_page;
use crate::bm25::sift_lane_link;
use crate::bm25::sift_lane_lock_tail;
use crate::bm25::sift_lane_refresh;
use crate::bm25::sift_lane_seal_ex;
use crate::bm25::sift_lane_verify;
use crate::bm25::sift_quarantine_stopped;
use crate::bm25::sift_store_meta_has_flag;
use crate::bm25::sift_xact_touch;
#[cfg(feature = "testing")]
use crate::chunk::sift_grp_count;
use crate::dispatch::live::pg_analyzer_cfg_from_index;
use crate::dispatch::pos_text_slice;
use crate::entry::doc_api::sift_bm25_unique_terms;
use crate::host::pg_mcxt_current;
#[cfg(feature = "testing")]
use crate::host::{check_interrupts, pg_alloc, pg_alloc_aligned};
use crate::index_access::doc::{
    sift_bm25_assemble_doc, sift_bm25_doc_keys, sift_bm25_keys_doc, sift_bm25_keys_unique,
};
use crate::index_access::ranges_exec::check_st;
use crate::index_access::unique::{
    sift_bm25_unique_check, sift_bm25_unique_probe, sift_bm25_unique_release,
};
use crate::pg::server::sift_page_edit_end;
use crate::planner_maintenance::exports::{
    bm25_wbuf_fill_piece_cb, bm25_wbuf_fill_stage_cb, bm25_wbuf_verify_page_cb, sift_wbuf_has_docs,
};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ConditionalLockPage, EXCLUSIVE_LOCK, GetCurrentSubTransactionId,
    ROW_EXCLUSIVE_LOCK, SIFT_MAINT_LOCK_BLKNO, UnlockPage, UnlockReleaseBuffer, index_close,
    memory_context_alloc_zero, pg_try, relation_close, sift_maint_after_seal, sift_maint_make_room,
    sift_maint_self_promote, try_relation_open,
};
#[cfg(feature = "testing")]
use crate::posting_api::{sift_post_cursor, sift_post_open_blob};
#[cfg(feature = "testing")]
use crate::posting_tf_api::sift_post_group_tf;

use crate::consts::SIFT_MAX_FIELDS;
#[cfg(feature = "testing")]
use crate::consts::{SIFT_GRP_MAXTIDS, SIFT_KERN_PAD, SIFT_SIMD_ALIGN};
use sift_pg_base::abi::consts::{SIFT_LANES, SIFT_META_BM25_64BIT};
use sift_pg_base::abi::engine::{UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_NO};

#[repr(C)]
struct RsWbufHint {
    seg_gen: u64,
    format: u16,
    hdr: u32,
    tail: [u32; 8],
    has_bm25_64bit: bool,
    bm25_64bit: bool,
}

#[repr(C)]
struct RsInsertState {
    analyzer: *mut c_void,
    prober: *mut c_void,
    keys: *mut c_void,
    layout: u32,
    stmt_docs: u32,
    deferred_seals: u8,
    pos_eligible: bool,
    fdl: [u16; SIFT_MAX_FIELDS],
}

static OOS_SENTINEL: u8 = 0;
pg_function!(unlock(buffer: i64) -> () => UnlockReleaseBuffer(buffer as i32));

pub(super) fn verify_lane(
    index: *mut HostRel,
    entry: *mut c_void,
    reader: *mut c_void,
    size: u64,
) -> Result<u64, SiftError> {
    pg_try(|| unsafe {
        let mut va = crate::planner_maintenance::exports::VerifyLane { reader, live: 0 };
        sift_lane_verify(
            index,
            entry.cast(),
            size as usize,
            bm25_wbuf_verify_page_cb as *const c_void,
            (&raw mut va).cast(),
        );
        va.live
    })
}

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
            sift_wbuf_has_docs as *const c_void,
            options.cast(),
        )
    })
}

#[cfg(feature = "testing")]
pg_function!(rotate_lane(index: *mut HostRel, options: *mut c_void, size: u64, format: u64) -> u64 =>
    crate::bm25::sift_lane_rotate_ex(index, size as usize, format as u16, 0, options.cast()));

pub(super) struct OpenLane {
    pub generation: u64,
    pub header: u64,
    pub format: u64,
}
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
            sift_maint_make_room as *const c_void,
            &mut g,
            &mut h,
            &mut rf,
            options.cast(),
        );
        OpenLane {
            generation: g,
            header: u64::from(h),
            format: u64::from(rf),
        }
    })
}

pub(super) struct LockTail {
    pub buffer: i64,
    pub lane: i64,
}
pub(super) fn lock_tail(
    index: *mut HostRel,
    entry: *mut c_void,
    generation: u64,
) -> Result<LockTail, SiftError> {
    pg_try(|| unsafe {
        let mut lane: c_int = 0;
        LockTail {
            buffer: i64::from(sift_lane_lock_tail(
                index,
                generation,
                entry.cast(),
                SIFT_LANES as i32,
                &mut lane,
            )),
            lane: i64::from(lane),
        }
    })
}
pg_function!(end_edit(index: *mut HostRel, edit: *mut c_void) -> () => sift_page_edit_end(index, edit, 1));

pub(super) struct LinkLane {
    pub crossed: bool,
    pub buffer: i64,
}
pub(super) struct LinkLaneArgs {
    pub(super) index: *mut HostRel,
    pub(super) arg: *mut c_void,
    pub(super) generation: u64,
    pub(super) header: u64,
    pub(super) size: u64,
    pub(super) block: u64,
    pub(super) lane: i64,
    pub(super) buffer: i64,
    pub(super) staged: bool,
    pub(super) crossed: bool,
}
pub(super) fn link_lane(
    LinkLaneArgs {
        index,
        arg,
        generation,
        header,
        size,
        block,
        lane,
        buffer,
        staged,
        mut crossed,
    }: LinkLaneArgs,
) -> Result<LinkLane, SiftError> {
    pg_try(|| unsafe {
        LinkLane {
            buffer: i64::from(sift_lane_link(
                index,
                generation,
                header as u32,
                lane as i32,
                buffer as i32,
                size as usize,
                block as u32,
                if staged {
                    bm25_wbuf_fill_stage_cb as *const c_void
                } else {
                    bm25_wbuf_fill_piece_cb as *const c_void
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
pg_function!(close_relation(index: *mut HostRel) -> () => relation_close(index, 0));

pub(super) fn touch() -> Result<(), SiftError> {
    pg_try(|| sift_xact_touch())
}

#[derive(Default)]
pub(super) struct PrepareInsert {
    pub done: bool,
    pub keyed: bool,
    pub stage: bool,
    pub positions: bool,
    pub terms_count: i64,
    pub fields: i64,
    pub unique: i64,
    pub terms: *mut c_void,
    pub lengths: *mut c_void,
    pub analyzer: *mut c_void,
    pub length: u64,
    pub relid: u64,
    pub subid: u64,
    pub docs: u64,
    pub seals: u64,
    pub key: u64,
}
pub(super) fn prepare_insert(
    index: *mut HostRel,
    values: *mut c_void,
    isnull: *mut c_void,
    htid: *mut c_void,
    heap: *mut HostRel,
    ii: *mut c_void,
    check: i64,
) -> Result<PrepareInsert, SiftError> {
    let mut result: PrepareInsert = Default::default();
    pg_try(|| unsafe {
        // SAFETY: executes BM25 aminsert preparation inside `SIFT_HOST_TRY` with zero `Drop` locals.
        {
            let cu = check as i32;
            let info = host::insert_info(index, ii);
            let amcache = info.cache;
            let ii_cxt = info.context;
            let mut rd_amcache = info.amcache;
            let rd_idxcxt = info.index_context;
            let relid = info.relid;
            let indisunique = info.unique;
            let opts_pos = info.positions;
            let narrow_or_no_pos = info.narrow;
            let speculating = info.speculating;
            let oos_ptr = (&raw const OOS_SENTINEL).cast_mut().cast::<c_void>();
            if amcache == oos_ptr || sift_index_quarantined(index) {
                result.done = true;
                result.keyed = !indisunique
                    && sift_bm25_assemble_doc(
                        index,
                        values.cast(),
                        isnull.cast(),
                        pg_mcxt_current(),
                    )
                    .is_null();
                if !result.keyed {
                    host::set_insert_cache(ii, oos_ptr);
                    sift_quarantine_stopped(index, 0 /* SIFT_SKIP_WRITE */);
                }
                return;
            }
            let st_ptr: *mut RsInsertState = if amcache.is_null() {
                if rd_amcache.is_null() {
                    rd_amcache =
                        memory_context_alloc_zero(rd_idxcxt, size_of::<RsWbufHint>()).cast();
                    host::set_index_cache(index, rd_amcache.cast());
                }
                let hint = &mut *rd_amcache.cast::<RsWbufHint>();
                let mut cfg = SiftAnalyzerConfig::default();
                let mut eb = SiftErrBuf::default();
                check_st(pg_analyzer_cfg_from_index(index, &mut cfg, &mut eb), &eb);
                let st_raw = memory_context_alloc_zero(ii_cxt, size_of::<RsInsertState>());
                host::set_insert_cache(ii, st_raw);
                let st = &mut *st_raw.cast::<RsInsertState>();
                st.layout = cfg.hash;
                cfg.prefix_len = 0;
                st.analyzer = sift_analyzer_create(&cfg, ii_cxt).cast();
                if !hint.has_bm25_64bit {
                    hint.bm25_64bit = sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT);
                    hint.has_bm25_64bit = true;
                }
                st.pos_eligible = opts_pos && !cfg.keyword && hint.bm25_64bit;
                st.keys = host::alloc_doc_keys(ii_cxt);
                sift_bm25_doc_keys(index, st.keys, ii_cxt);
                st_raw.cast()
            } else {
                amcache.cast()
            };
            let st = &mut *st_ptr;
            let t = sift_bm25_keys_doc(st.keys, values.cast(), isnull.cast(), pg_mcxt_current());
            if t.is_null() {
                result.done = true;
                result.keyed = true;
                return;
            }
            let use_pos = st.pos_eligible && !narrow_or_no_pos;
            sift_analyzer_set_positions(st.analyzer.cast(), use_pos);
            let mut key = 0u64;
            let keyed = indisunique
                && sift_bm25_keys_unique(st.keys, values.cast(), isnull.cast(), &mut key);
            if keyed && cu != UNIQUE_CHECK_NO && st.prober.is_null() {
                st.prober = sift_bm25_unique_probe(heap, index, ii_cxt);
            }
            if keyed && cu == UNIQUE_CHECK_EXISTING {
                let ok = sift_bm25_unique_check(
                    st.prober,
                    values.cast(),
                    isnull.cast(),
                    htid,
                    cu,
                    key,
                    st.layout,
                );

                result.done = true;
                result.keyed = ok;
                return;
            }
            let mut tp = ptr::null();
            let mut tlen: c_int = 0;
            pos_text_slice(t, &mut tp, &mut tlen);
            let mut terms = ptr::null_mut();
            let mut dl = 0u32;
            let mut n = sift_analyze_doc(st.analyzer.cast(), tp, tlen, &mut terms, &mut dl);
            if keyed {
                n = sift_bm25_unique_terms(st.analyzer.cast(), terms, n, key, &mut dl, &mut terms);
            }
            let nf = sift_analyzer_nfields(st.analyzer.cast());
            sift_field_dl(terms, n, nf, st.fdl.as_mut_ptr());
            let unique = if keyed && cu != UNIQUE_CHECK_NO {
                sift_bm25_unique_check(
                    st.prober,
                    values.cast(),
                    isnull.cast(),
                    htid,
                    cu,
                    key,
                    st.layout,
                )
            } else {
                true
            };
            let stage_ok = if speculating {
                host::heap_committed(heap, htid)
            } else {
                true
            };
            st.stmt_docs += 1;

            result.terms = terms.cast();
            result.lengths = st.fdl.as_mut_ptr().cast();
            result.analyzer = st.analyzer;
            result.terms_count = i64::from(n);
            result.fields = i64::from(nf);
            result.unique = i64::from(unique);
            result.length = u64::from(dl);
            result.relid = relid;
            result.subid = u64::from(GetCurrentSubTransactionId());
            result.docs = u64::from(st.stmt_docs);
            result.seals = u64::from(st.deferred_seals);
            result.key = key;
            result.done = false;
            result.keyed = keyed;
            result.stage = stage_ok;
            result.positions = use_pos;
        }
    })?;
    Ok(result)
}

pub(super) fn finish_insert(
    index: *mut HostRel,
    analyzer: *mut c_void,
    key: u64,
    unique: i64,
    keyed: bool,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        sift_analyzer_reset(analyzer.cast());
        if keyed && (unique as i32) != UNIQUE_CHECK_NO {
            sift_bm25_unique_release(index, key);
        }
    })
}
pg_function!(promote(index: *mut HostRel) -> () => sift_maint_self_promote(index));

pub(super) fn set_deferred(info: *mut c_void, count: u64) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let amcache = host::insert_cache(info);
        if !amcache.is_null() {
            (*amcache.cast::<RsInsertState>()).deferred_seals = count as u8;
        }
    })
}

pub(super) fn close_index(index: *mut HostRel, exclusive: bool) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        index_close(
            index,
            if exclusive {
                ROW_EXCLUSIVE_LOCK
            } else {
                ACCESS_SHARE_LOCK
            },
        );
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
            check_st(
                pg_alloc_aligned(
                    mcxt,
                    len + SIFT_KERN_PAD,
                    SIFT_SIMD_ALIGN,
                    true,
                    &mut blob_raw,
                    &mut eb,
                ),
                &eb,
            );
            check_st(
                pg_alloc(
                    mcxt,
                    SIFT_GRP_MAXTIDS + SIFT_KERN_PAD,
                    false,
                    false,
                    &mut tf_raw,
                    &mut eb,
                ),
                &eb,
            );
            if len > 0 {
                ptr::copy_nonoverlapping(raw_ptr, blob_raw.cast::<u8>(), len);
            }
            let pc = sift_post_open_blob(&info, blob_raw.cast(), mcxt);
            let cur = sift_post_cursor(pc);
            let tf = tf_raw.cast::<u8>();
            let (mut posts, mut tfsum, mut grps) = (0u64, 0u64, 0u64);
            let limit = u64::from(info.df).min(1u64 << 24);
            while let Some(seek_fn) = (*cur).seek {
                let target = if (*cur).state != 0 {
                    (*cur).g.gid + 1
                } else {
                    0
                };
                let g = seek_fn(cur, target);
                if g.is_null() {
                    break;
                }
                let cnt = sift_grp_count(g);
                grps += 1;
                if cnt > SIFT_GRP_MAXTIDS as u64 || grps > limit {
                    crate::dispatch::sift_codec_corrupt(c"cursor does not end".as_ptr());
                }
                if let Err(ist) = check_interrupts(&mut eb) {
                    check_st(ist, &eb);
                }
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
