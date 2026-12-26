//! Rust interception for BM25 wbuf/lane/insert/SQL/test leaf ops (`op 2..=6, 30, 32`),
//! calling Rust `sift-ffi` and verified PostgreSQL symbols directly under `SIFT_HOST_TRY`.
//!
//! Replaces ~550 C LOC formerly in `src/host_pg/bm25_pg_b_ext.c`.

use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use core::mem::MaybeUninit;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::bm25::host::r3_host_mcxt_current;
#[cfg(feature = "testing")]
use crate::bm25::host::{check_interrupts, r3_host_alloc, r3_host_alloc_aligned};
use crate::bm25::host_ops::live_ops::r3_host_analyzer_cfg_from_index;
use crate::bm25::host_ops::r3_pos_text_slice;
use crate::bm25::pg_a::doc::{
    sift_bm25_assemble_doc, sift_bm25_doc_keys, sift_bm25_keys_doc, sift_bm25_keys_unique,
};
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_a::unique::{
    sift_bm25_unique_check, sift_bm25_unique_probe, sift_bm25_unique_release,
};
use crate::bm25::pg_b::exports::{
    bm25_wbuf_fill_piece_cb, bm25_wbuf_fill_stage_cb, bm25_wbuf_verify_page_cb, sift_wbuf_has_docs,
};
use crate::bm25::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, ConditionalLockPage, EXCLUSIVE_LOCK, GetCurrentSubTransactionId,
    MemoryContextAllocZero, ROW_EXCLUSIVE_LOCK, SIFT_MAINT_LOCK_BLKNO, UnlockPage,
    UnlockReleaseBuffer, index_close, pg_try, relation_close, sift_maint_after_seal,
    sift_maint_make_room, sift_maint_self_promote, try_relation_open,
};
use crate::bm25::pg_b::{Bm25PgCall, sift_bm25_pg_op};
use crate::bm25::pg_doc_api::sift_bm25_unique_terms;
use crate::bm25_engine::analyze::{
    sift_analyzer_nfields, sift_analyzer_reset, sift_analyzer_set_positions,
};
use crate::bm25_engine::analyze_api::{sift_analyze_doc, sift_analyzer_create, sift_field_dl};
use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq};
#[cfg(feature = "testing")]
use crate::flip1_bm25::SiftTermInfo;
#[cfg(feature = "testing")]
use crate::flip1_bm25::chunk::sift_grp_count;
#[cfg(feature = "testing")]
use crate::flip1_bm25::posting_api::{sift_post_cursor, sift_post_open_blob};
#[cfg(feature = "testing")]
use crate::flip1_bm25::posting_tf_api::sift_post_group_tf;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::{sift_index_quarantined, sift_quarantine_stopped};
use crate::r3_core_ffi::dispatch::sift_xact_touch;
use crate::r3_f1_ct_ffi::core_f1_lane_write::{sift_lane_link, sift_lane_lock_tail};
use crate::r3_f1_ct_ffi::core_f1_store_abi2::sift_store_meta_has_flag;
use crate::r3_f1_ct_ffi::core_lane::sift_lane_init_page;
use crate::r3_f1_ct_ffi::f1_host::sift_page_edit_end;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::{
    sift_lane_refresh, sift_lane_rotate_ex, sift_lane_seal_ex, sift_lane_verify,
};

use crate::abi::consts::{SIFT_LANES, SIFT_META_BM25_64BIT};
use crate::bm25::consts::SIFT_MAX_FIELDS;
#[cfg(feature = "testing")]
use crate::bm25::consts::{SIFT_GRP_MAXTIDS, SIFT_KERN_PAD, SIFT_SIMD_ALIGN};
use crate::r3_f2_gp_ffi::uniq_ffi::{UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_NO};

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

#[inline]
unsafe fn c_op(op: i32, sub: i64, fill: impl FnOnce(&mut Bm25PgCall)) -> Bm25PgCall {
    let mut x = Bm25PgCall::zeroed();
    x.i[0] = sub;
    fill(&mut x);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_bm25_pg_op` wraps PG calls in `SIFT_HOST_TRY`.
    let st = unsafe { sift_bm25_pg_op(op, &raw mut x, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    x
}

unsafe fn insert_prep_rs(c: &mut Bm25PgCall) {
    // SAFETY: executes BM25 aminsert preparation inside `SIFT_HOST_TRY` with zero `Drop` locals.
    unsafe {
        let index = c.p[0];
        let values = c.p[1];
        let isnull = c.p[2];
        let htid = c.p[3];
        let heap = c.p[4];
        let ii = c.p[5];
        let cu = c.i[1] as c_int;
        let info = c_op(6, 9, |x| {
            x.p[0] = index;
            x.p[1] = ii;
            x.i[1] = 0;
        });
        let amcache = info.p[2];
        let ii_cxt = info.p[3];
        let mut rd_amcache = info.p[4];
        let rd_idxcxt = info.p[5];
        let relid = info.u[0];
        let indisunique = info.b[0];
        let opts_pos = info.b[1];
        let narrow_or_no_pos = info.b[2];
        let speculating = info.b[3];
        let oos_ptr = (&raw const OOS_SENTINEL).cast_mut().cast::<c_void>();
        if amcache == oos_ptr || sift_index_quarantined(index) {
            c.b[0] = true;
            c.b[1] = !indisunique
                && sift_bm25_assemble_doc(
                    index,
                    values.cast(),
                    isnull.cast(),
                    r3_host_mcxt_current(),
                )
                .is_null();
            if !c.b[1] {
                let _ = c_op(6, 9, |x| {
                    x.p[0] = ii;
                    x.p[1] = oos_ptr;
                    x.i[1] = 1;
                });
                sift_quarantine_stopped(index, 0 /* SIFT_SKIP_WRITE */);
            }
            return;
        }
        let st_ptr: *mut RsInsertState = if amcache.is_null() {
            if rd_amcache.is_null() {
                rd_amcache = MemoryContextAllocZero(rd_idxcxt, size_of::<RsWbufHint>());
                let _ = c_op(6, 9, |x| {
                    x.p[0] = index;
                    x.p[1] = rd_amcache;
                    x.i[1] = 2;
                });
            }
            let hint = &mut *rd_amcache.cast::<RsWbufHint>();
            let mut cfg = SiftAnalyzerConfig::zeroed();
            let mut eb = SiftErrBuf::zeroed();
            check_st(
                r3_host_analyzer_cfg_from_index(index, &mut cfg, &mut eb),
                &eb,
            );
            let st_raw = MemoryContextAllocZero(ii_cxt, size_of::<RsInsertState>());
            let _ = c_op(6, 9, |x| {
                x.p[0] = ii;
                x.p[1] = st_raw;
                x.i[1] = 1;
            });
            let st = &mut *st_raw.cast::<RsInsertState>();
            st.layout = cfg.hash;
            cfg.prefix_len = 0;
            st.analyzer = sift_analyzer_create(&cfg, ii_cxt).cast();
            if !hint.has_bm25_64bit {
                hint.bm25_64bit = sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT);
                hint.has_bm25_64bit = true;
            }
            st.pos_eligible = opts_pos && !cfg.keyword && hint.bm25_64bit;
            st.keys = c_op(6, 9, |x| {
                x.p[0] = ii_cxt;
                x.i[1] = 4;
            })
            .p[1];
            sift_bm25_doc_keys(index, st.keys, ii_cxt);
            st_raw.cast()
        } else {
            amcache.cast()
        };
        let st = &mut *st_ptr;
        let t = sift_bm25_keys_doc(
            st.keys,
            values.cast(),
            isnull.cast(),
            r3_host_mcxt_current(),
        );
        if t.is_null() {
            *c = Bm25PgCall::zeroed();
            c.b[0] = true;
            c.b[1] = true;
            return;
        }
        let use_pos = st.pos_eligible && !narrow_or_no_pos;
        sift_analyzer_set_positions(st.analyzer.cast(), use_pos);
        let mut key = 0u64;
        let keyed =
            indisunique && sift_bm25_keys_unique(st.keys, values.cast(), isnull.cast(), &mut key);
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
            *c = Bm25PgCall::zeroed();
            c.b[0] = true;
            c.b[1] = ok;
            return;
        }
        let mut tp = ptr::null();
        let mut tlen: c_int = 0;
        r3_pos_text_slice(t, &mut tp, &mut tlen);
        let mut terms: *mut SiftTermFreq = ptr::null_mut();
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
            c_op(6, 9, |x| {
                x.p[0] = heap;
                x.p[1] = htid;
                x.i[1] = 3;
            })
            .b[0]
        } else {
            true
        };
        st.stmt_docs += 1;
        *c = Bm25PgCall::zeroed();
        c.p[0] = terms.cast();
        c.p[1] = st.fdl.as_mut_ptr().cast();
        c.p[2] = st.analyzer;
        c.i[1] = i64::from(n);
        c.i[2] = i64::from(nf);
        c.i[3] = i64::from(unique);
        c.u[0] = u64::from(dl);
        c.u[1] = relid;
        c.u[2] = u64::from(GetCurrentSubTransactionId());
        c.u[3] = u64::from(st.stmt_docs);
        c.u[4] = u64::from(st.deferred_seals);
        c.u[5] = key;
        c.b[0] = false;
        c.b[1] = keyed;
        c.b[2] = stage_ok;
        c.b[3] = use_pos;
    }
}

#[cfg(feature = "testing")]
unsafe fn test_blob_walk_rs(c: &mut Bm25PgCall) {
    // SAFETY: walks posting blob in testing mode inside `SIFT_HOST_TRY`.
    unsafe {
        let args = c_op(32, 0, |x| {
            x.p[0] = c.p[0];
            x.i[1] = 8;
        });
        let raw_ptr = args.p[1].cast::<u8>();
        let len = args.u[0] as usize;
        let mut info = MaybeUninit::<SiftTermInfo>::zeroed().assume_init();
        info.flags = args.i[2] as u8;
        info.df = args.i[3] as u32;
        info.codec_len = args.i[4] as u64;
        info.nnib = args.i[5] as u32;
        info.post_len = len as u64;
        let mcxt = r3_host_mcxt_current();
        let mut eb = SiftErrBuf::zeroed();
        let (mut blob_raw, mut tf_raw) = (ptr::null_mut(), ptr::null_mut());
        check_st(
            r3_host_alloc_aligned(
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
            r3_host_alloc(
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
                crate::bm25::host_ops::sift_codec_corrupt(c"cursor does not end".as_ptr());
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
        *c = Bm25PgCall::zeroed();
        c.u[0] = posts;
        c.u[1] = tfsum;
    }
}

pub(crate) fn try_wbuf_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    let sub = c.i[0];
    match (op, sub) {
        (2, 1) => Some(pg_try(|| unsafe { UnlockReleaseBuffer(c.i[1] as i32) })),
        (3, 3) => Some(pg_try(|| unsafe {
            let mut va = Bm25PgCall::zeroed();
            va.p[0] = c.p[2];
            sift_lane_verify(
                c.p[0],
                c.p[1].cast(),
                c.u[0] as usize,
                bm25_wbuf_verify_page_cb as *const c_void,
                (&raw mut va).cast(),
            );
            c.u[1] = va.u[0];
        })),
        (4, 3 | 4 | 6 | 7) => Some(pg_try(|| unsafe {
            match sub {
                3 => {
                    c.u[3] = sift_lane_seal_ex(
                        c.p[0],
                        c.b[0],
                        c.u[0] as usize,
                        c.u[1] as u16,
                        0,
                        c.u[2] as u32,
                        sift_wbuf_has_docs as *const c_void,
                        c.p[1].cast(),
                    )
                }
                4 => {
                    c.u[3] = sift_lane_rotate_ex(
                        c.p[0],
                        c.u[0] as usize,
                        c.u[1] as u16,
                        0,
                        c.p[1].cast(),
                    )
                }
                6 => {
                    let (mut g, mut h, mut rf) = (0u64, u32::MAX, 0u16);
                    sift_lane_refresh(
                        c.p[0],
                        c.u[0] as u32,
                        c"analyzer options".as_ptr(),
                        c.u[1] as usize,
                        c.u[2] as u16,
                        0,
                        sift_maint_make_room as *const c_void,
                        &mut g,
                        &mut h,
                        &mut rf,
                        c.p[1].cast(),
                    );
                    *c = Bm25PgCall::zeroed();
                    c.u[3] = g;
                    c.u[4] = u64::from(h);
                    c.u[5] = u64::from(rf);
                }
                7 => {
                    let mut lane: c_int = 0;
                    c.i[1] = i64::from(sift_lane_lock_tail(
                        c.p[0],
                        c.u[0],
                        c.p[1].cast(),
                        SIFT_LANES as c_int,
                        &mut lane,
                    ));
                    c.i[2] = i64::from(lane);
                }
                _ => {}
            }
        })),
        (5, 3 | 4 | 7) => Some(pg_try(|| unsafe {
            match sub {
                3 => sift_page_edit_end(c.p[0], c.p[1].cast(), 1),
                4 => {
                    let mut crossed = c.b[1];
                    c.i[3] = i64::from(sift_lane_link(
                        c.p[0],
                        c.u[0],
                        c.u[1] as u32,
                        c.i[1] as c_int,
                        c.i[2] as i32,
                        c.u[2] as usize,
                        c.u[3] as u32,
                        if c.b[0] {
                            bm25_wbuf_fill_stage_cb as *const c_void
                        } else {
                            bm25_wbuf_fill_piece_cb as *const c_void
                        },
                        c.p[1],
                        &mut crossed,
                    ));
                    c.b[1] = crossed;
                }
                7 => sift_lane_init_page(c.p[0].cast(), c.u[0] as usize),
                _ => {}
            }
        })),
        (6, 0..=8) => Some(pg_try(|| unsafe {
            match sub {
                0 => {
                    c.b[0] = sift_index_quarantined(c.p[0]);
                    if c.b[0] {
                        sift_quarantine_stopped(c.p[0], 0 /* SIFT_SKIP_WRITE */);
                    }
                }
                1 => sift_maint_after_seal(c.p[0], c.b[0]),
                2 => c.p[0] = try_relation_open(c.u[0] as u32, ROW_EXCLUSIVE_LOCK),
                3 => relation_close(c.p[0], 0),
                4 => sift_xact_touch(),
                5 => insert_prep_rs(c),
                6 => {
                    sift_analyzer_reset(c.p[1].cast());
                    if c.b[0] && (c.i[1] as c_int) != UNIQUE_CHECK_NO {
                        sift_bm25_unique_release(c.p[0], c.u[0]);
                    }
                }
                7 => sift_maint_self_promote(c.p[0]),
                8 => {
                    let amcache = c_op(6, 9, |x| {
                        x.p[0] = ptr::null_mut();
                        x.p[1] = c.p[0];
                        x.i[1] = 5;
                    })
                    .p[2];
                    if !amcache.is_null() {
                        (*amcache.cast::<RsInsertState>()).deferred_seals = c.u[0] as u8;
                    }
                }
                _ => {}
            }
        })),
        (30, 3 | 4) => Some(pg_try(|| unsafe {
            if sub == 3 {
                index_close(
                    c.p[0],
                    if c.b[0] {
                        ROW_EXCLUSIVE_LOCK
                    } else {
                        ACCESS_SHARE_LOCK
                    },
                );
            } else {
                c.b[0] = !ConditionalLockPage(c.p[0], SIFT_MAINT_LOCK_BLKNO, EXCLUSIVE_LOCK);
                if !c.b[0] {
                    UnlockPage(c.p[0], SIFT_MAINT_LOCK_BLKNO, EXCLUSIVE_LOCK);
                }
            }
        })),
        #[cfg(feature = "testing")]
        (32, 1) => Some(pg_try(|| unsafe { test_blob_walk_rs(c) })),
        _ => None,
    }
}
