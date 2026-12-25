//! BM25 SIFT_TESTING SQL harnesses and build memory/phase-gate test hooks
//! (migrated from `src/host_pg/bm25_seg_test.c` and `src/host_pg/bm25_test.c`).

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_host::SiftError;

use super::maint::open_buffer_due;
use super::seg_sql::{kind_name_cstr, meta_ref_from_snap, open_seg_rs, seg_walk_op, with_srf_segs};
use super::wbuf::{wbuf_rotate, wbuf_seal};
use super::wbuf_open::wbuf_summary;
use super::{
    COL_BOOL, COL_CSTR, COL_F32, COL_I32, COL_I64, COL_RAW, pg_emit_row, pg_op, pg_result_row,
};
use crate::bm25_engine::posblk::{sift_posblk_get, sift_posblk_open};
use crate::bm25_engine::posblk_api::{sift_posblk_leb, sift_posblk_put};
use crate::bm25_engine::{SIFT_POS_EVERY, SiftPosBlk, SiftPosBytes};
use crate::flip1_bm25::blob::sift_blob_check;
use crate::flip1_bm25::walk_api::CSiftSegStats;
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};
use crate::flip7_core_root::tidbridge::{sift_tidbridge_add_tid, sift_tidbridge_create};
use crate::flip7_core_root::tidbridge_probe::sift_tidbridge_finalize;
use crate::guard::{host_try, opt_slice};
use crate::r3_bm25_ffi::eval::{
    sift_plan_set_tidbridge, sift_rs_r3_plan_bind, sift_rs_r3_state_open_dir,
    sift_rs_r3_state_query, sift_state_close,
};
use crate::r3_bm25_ffi::host_ops::io_ops::r3_host_dir_segs;
use crate::r3_bm25_ffi::host_ops::seg_ops::r3_seg_sr_read;
use crate::r3_bm25_ffi::host_ops::{
    r3_host_check_interrupts, r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete,
    r3_host_mcxt_reset, r3_host_mcxt_switch, r3_host_pfree,
};
use crate::r3_bm25_ffi::liveness::sift_rs_r3_seg_lookup;
use crate::r3_bm25_ffi::rank_bounds::sift_rs_r3_rank_begin;
use crate::r3_bm25_ffi::rank_core::sift_rs_r3_rank_end;
use crate::r3_bm25_ffi::rank_search::sift_rs_r3_rank_next;
use crate::r3_bm25_ffi::seg_abi::{CSiftAttrBlock, CSiftDocChunk, SIFT_BLK_PAGES, SIFT_SB_PAGES};
use crate::r3_bm25_ffi::segment::{
    attr_block_get, sift_rs_r3_seg_attr_ncols, sift_rs_r3_seg_block_attr, sift_rs_r3_seg_docs_next,
    sift_rs_r3_seg_page, sift_seg_close,
};

const PG_BLCKSZ_U64: u64 = sift_abi::pg::BLCKSZ as u64;
const SIFT_SEG_WBUF_OPEN: u8 = 2;
const SIFT_MAX_OFFSET: usize = 291;
const SIFT_TERM_INLINE: u8 = 0x02;
const SIFT_TERM_POS: u8 = 0x08;
const SIFT_TERM_POS2: u8 = 0x10;
const SIFT_BIND_SCORE: c_int = 1;
const SIFT_TBR_EXACT: u32 = 3;

/* ---- Segment test SQL functions (`bm25_seg_test.c`) ---- */

struct PostEmitArg {
    fcinfo: *mut c_void,
    seg_gen: u64,
    err: Option<SiftError>,
}

unsafe extern "C" fn test_emit_post_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    _info: *const SiftTermInfo,
    keys: *const u64,
    tfs: *const u8,
    dls: *const u16,
    n: c_int,
) {
    let po = unsafe { &mut *arg.cast::<PostEmitArg>() };
    if po.err.is_some() {
        return;
    }
    let mut tbuf = [0u8; 256];
    let tl = (len.max(0) as usize).min(255);
    unsafe { ptr::copy_nonoverlapping(term.cast::<u8>(), tbuf.as_mut_ptr(), tl) };
    tbuf[tl] = 0;
    let ks = unsafe { opt_slice(keys, n.max(0) as usize) };
    let ts = unsafe { opt_slice(tfs, n.max(0) as usize) };
    let ds = unsafe { opt_slice(dls, n.max(0) as usize) };
    const KINDS: [u8; 5] = [COL_I64, COL_CSTR, COL_RAW, COL_I32, COL_I32];
    let nulls = [false; 5];
    for i in 0..ks.len() {
        let blk = (ks[i] >> 16) as u32;
        let tid = CItemPointerData {
            bi_hi: (blk >> 16) as u16,
            bi_lo: blk as u16,
            ip_posid: (ks[i] & 0xFFFF) as u16,
        };
        let vals = [
            po.seg_gen,
            tbuf.as_ptr() as usize as u64,
            (&raw const tid) as usize as u64,
            u64::from(ts[i]),
            u64::from(ds[i]),
        ];
        if let Err(e) = pg_emit_row(po.fcinfo, &KINDS, &vals, &nulls) {
            po.err = Some(e);
            return;
        }
    }
}

pub(crate) fn sql_test_postings(fcinfo: *mut c_void) -> Result<(), SiftError> {
    with_srf_segs(fcinfo, None, |index, snap, cxt, _fm, segs| {
        let score_ref = meta_ref_from_snap(snap);
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let seg = open_seg_rs(index, e, cxt, false)?;
            let mut st = unsafe { MaybeUninit::<CSiftSegStats>::zeroed().assume_init() };
            let mut po = PostEmitArg {
                fcinfo,
                seg_gen: e.seg_gen,
                err: None,
            };
            let wr = seg_walk_op(
                seg,
                &score_ref,
                false,
                &mut st,
                test_emit_post_cb as *mut c_void,
                (&raw mut po).cast(),
            );
            unsafe { sift_seg_close(seg) };
            wr?;
            if let Some(err) = po.err {
                return Err(err);
            }
            unsafe { r3_host_mcxt_reset(cxt) };
        }
        Ok(())
    })
}

pub(crate) fn sql_test_segment_parts(fcinfo: *mut c_void) -> Result<(), SiftError> {
    const KINDS: [u8; 4] = [COL_I64, COL_CSTR, COL_I64, COL_I64];
    with_srf_segs(fcinfo, None, |index, snap, cxt, _fm, segs| {
        let score_ref = meta_ref_from_snap(snap);
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let old = unsafe { r3_host_mcxt_switch(cxt) };
            let mut st = unsafe { MaybeUninit::<CSiftSegStats>::zeroed().assume_init() };
            let mut live_npages = 0u32;
            let wr = open_seg_rs(index, e, cxt, false).and_then(|seg| {
                live_npages = unsafe { (*(*seg).hdr).live_npages };
                let r = seg_walk_op(
                    seg,
                    &score_ref,
                    false,
                    &mut st,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                unsafe { sift_seg_close(seg) };
                r
            });
            unsafe { r3_host_mcxt_switch(old) };
            wr?;
            let p = st.parts;
            let live = u64::from(live_npages) * PG_BLCKSZ_U64;
            let rows: [(&CStr, u64, u64); 21] = [
                (c"docmap: dl rows", p.docmap_dl, e.ndocs),
                (c"docmap: present docs", p.docmap_presence, e.ndocs),
                (c"docmap: INCLUDE values", p.docmap_attr, 0),
                (c"docmap: SB directory", p.docmap_dir, 0),
                (c"postings: LIST codec", p.list_codec, 0),
                (c"postings: GROUPED directory", p.grouped_dir, 0),
                (c"postings: GROUPED containers", p.grouped_payload, 0),
                (c"postings: group scores", p.gscore, 0),
                (c"postings: block bounds", p.blkbound, 0),
                (c"postings: tf L1 bits", p.tf_l1, 0),
                (c"postings: tf nibbles", p.tf_nib, 0),
                (c"postings: tf escapes", p.tf_esc, 0),
                (c"postings: alignment", p.align_pad, 0),
                (c"postings: position checkpoints", p.pos_ckpt, 0),
                (c"postings: position records", p.pos_records, 0),
                (c"dict: term suffixes", p.dict_terms, st.nterms),
                (c"dict: entries", p.dict_entries, st.nterms),
                (
                    c"dict: inline keys and tf",
                    p.dict_inline_keys,
                    p.inline_terms,
                ),
                (c"dict: inline positions", p.dict_inline_pos, 0),
                (c"dict: block headers", p.dict_blocks, 0),
                (c"dict: index and root", p.dictidx, 0),
            ];
            let mut known = live;
            for (name, bytes, items) in rows {
                known += bytes;
                let vals = [e.seg_gen, name.as_ptr() as usize as u64, bytes, items];
                pg_emit_row(fcinfo, &KINDS, &vals, &[false, false, false, items == 0])?;
            }
            for (name, bytes) in [
                (c"live pages", live),
                (
                    c"other (page headers, segment header, unused end)",
                    e.bytes.wrapping_sub(known),
                ),
                (c"segment total", e.bytes),
            ] {
                let vals = [e.seg_gen, name.as_ptr() as usize as u64, bytes, 0];
                pg_emit_row(fcinfo, &KINDS, &vals, &[false, false, false, true])?;
            }
            unsafe { r3_host_mcxt_reset(cxt) };
        }
        Ok(())
    })
}

pub(crate) fn sql_test_attr_dump(fcinfo: *mut c_void) -> Result<(), SiftError> {
    const KINDS: [u8; 6] = [COL_I64, COL_I64, COL_I32, COL_I32, COL_CSTR, COL_I64];
    const NAMES: [&CStr; 3] = [c"value", c"null", c"unknown"];
    with_srf_segs(fcinfo, None, |index, _snap, cxt, _fm, segs| {
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let old = unsafe { r3_host_mcxt_switch(cxt) };
            let sr = open_seg_rs(index, e, cxt, false).and_then(|seg| {
                let mut nc = 0i32;
                let r = (|| -> Result<(), SiftError> {
                    host_try(|eb| unsafe { sift_rs_r3_seg_attr_ncols(seg, &raw mut nc, eb) })?;
                    if nc <= 0 {
                        return Ok(());
                    }
                    let mut sb = unsafe { (*(*seg).hdr).sb_lo };
                    let mut dc = unsafe { MaybeUninit::<CSiftDocChunk>::zeroed().assume_init() };
                    let mut ab = unsafe { MaybeUninit::<CSiftAttrBlock>::zeroed().assume_init() };
                    loop {
                        let mut ok = false;
                        host_try(|eb| unsafe {
                            sift_rs_r3_seg_docs_next(seg, sb, &raw mut dc, &raw mut ok, eb)
                        })?;
                        if !ok {
                            break;
                        }
                        for pg in 0..SIFT_SB_PAGES {
                            if ((dc.pagemask[pg / 64] >> (pg % 64)) & 1) == 0 {
                                continue;
                            }
                            let mut pres = [0u64; SIFT_OFFMASK_WORDS];
                            let mut pok = false;
                            host_try(|eb| unsafe {
                                sift_rs_r3_seg_page(
                                    seg,
                                    &raw const dc,
                                    pg as c_int,
                                    pres.as_mut_ptr(),
                                    ptr::null_mut(),
                                    &raw mut pok,
                                    eb,
                                )
                            })?;
                            if !pok {
                                continue;
                            }
                            for col in 0..nc {
                                host_try(|eb| unsafe {
                                    sift_rs_r3_seg_block_attr(
                                        seg,
                                        &raw const dc,
                                        (pg / SIFT_BLK_PAGES) as c_int,
                                        1u32 << (pg % SIFT_BLK_PAGES),
                                        col,
                                        &raw mut ab,
                                        eb,
                                    )
                                })?;
                                for off in 1..=SIFT_MAX_OFFSET {
                                    if ((pres[(off - 1) / 64] >> ((off - 1) % 64)) & 1) == 0 {
                                        continue;
                                    }
                                    let (st, val) = unsafe {
                                        attr_block_get(&ab, pg % SIFT_BLK_PAGES, (off - 1) as c_int)
                                    };
                                    let name = NAMES[(st as usize).min(2)];
                                    let vals = [
                                        e.seg_gen,
                                        u64::from(dc.sb) * (SIFT_SB_PAGES as u64) + (pg as u64),
                                        off as u64,
                                        col as u64,
                                        name.as_ptr() as usize as u64,
                                        val as u64,
                                    ];
                                    let nulls = [false, false, false, false, false, st != 0];
                                    unsafe { r3_host_mcxt_switch(old) };
                                    let er = pg_emit_row(fcinfo, &KINDS, &vals, &nulls);
                                    unsafe { r3_host_mcxt_switch(cxt) };
                                    er?;
                                }
                            }
                        }
                        sb = dc.sb + 1;
                    }
                    Ok(())
                })();
                unsafe { sift_seg_close(seg) };
                r
            });
            unsafe { r3_host_mcxt_switch(old) };
            sr?;
            unsafe { r3_host_mcxt_reset(cxt) };
        }
        Ok(())
    })
}

pub(crate) fn sql_test_segment_formats(fcinfo: *mut c_void) -> Result<(), SiftError> {
    const KINDS: [u8; 3] = [COL_I64, COL_CSTR, COL_I32];
    let nulls = [false; 3];
    with_srf_segs(fcinfo, None, |_index, _snap, _cxt, format_minor, segs| {
        for e in segs {
            let vals = [
                e.seg_gen,
                kind_name_cstr(e.kind).as_ptr() as usize as u64,
                u64::from(e.format),
            ];
            pg_emit_row(fcinfo, &KINDS, &vals, &nulls)?;
        }
        let vals = [0, c"metapage minor".as_ptr() as usize as u64, format_minor];
        pg_emit_row(fcinfo, &KINDS, &vals, &nulls)?;
        Ok(())
    })
}

pub(crate) fn sql_test_bm25_upgrade_format(
    fcinfo: *mut c_void,
    out: *mut u64,
) -> Result<(), SiftError> {
    let r = pg_op(32, 0, |c| {
        c.p[0] = fcinfo;
        c.i[1] = 1;
    })?;
    let index = r.p[1];
    let upgraded = r.b[0];
    let res = if upgraded {
        wbuf_rotate(index).map(|_| ())
    } else {
        Ok(())
    };
    let _ = pg_op(30, 3, |c| {
        c.p[0] = index;
        c.b[0] = true;
    });
    res?;
    unsafe { *out = u64::from(upgraded) };
    Ok(())
}

pub(crate) fn sql_test_blob_op(
    id: i32,
    fcinfo: *mut c_void,
    out: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    if id == 0 {
        let a = pg_op(32, 0, |c| {
            c.p[0] = fcinfo;
            c.i[1] = 2;
        })?;
        let src = unsafe { opt_slice(a.p[1].cast::<u8>(), a.u[0] as usize) };
        let mut buf = vec![0u8; src.len() + 64];
        buf[..src.len()].copy_from_slice(src);
        let det = unsafe { sift_blob_check(buf.as_ptr(), src.len()) };
        if det.is_null() {
            unsafe { *isnull = true };
        } else {
            let d = pg_op(32, 0, |c| {
                c.i[1] = 6;
                c.p[0] = det.cast_mut().cast();
            })?
            .u[0];
            unsafe {
                *out = d;
                *isnull = false;
            }
        }
        return Ok(());
    }
    if id == 1 {
        let beg = pg_op(30, 0, |c| c.p[0] = fcinfo)?;
        let index = beg.p[1];
        let snap = beg.p[2];
        let cxt = beg.p[3];
        let arg = pg_op(32, 0, |c| {
            c.p[0] = fcinfo;
            c.i[1] = 3;
        })?;
        let term = unsafe { opt_slice(arg.p[1].cast::<u8>(), arg.u[0] as usize) }.to_vec();
        let mut nsegs: c_int = 0;
        let segs = unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) }
            .to_vec();
        let res = (|| -> Result<Option<u64>, SiftError> {
            for e in &segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let seg = open_seg_rs(index, e, cxt, false)?;
                let mut info = unsafe { MaybeUninit::<SiftTermInfo>::zeroed().assume_init() };
                let mut found = false;
                let lr = host_try(|eb| unsafe {
                    sift_rs_r3_seg_lookup(
                        seg,
                        term.as_ptr(),
                        term.len() as c_int,
                        &raw mut info,
                        &raw mut found,
                        eb,
                    )
                });
                if lr.is_err() || !found || (info.flags & SIFT_TERM_INLINE) != 0 {
                    unsafe { sift_seg_close(seg) };
                    lr?;
                    continue;
                }
                let pos_sub = if (info.flags & SIFT_TERM_POS) != 0 {
                    info.pos_len
                } else {
                    0
                };
                let len = (info.post_len - pos_sub) as usize;
                let mut raw = vec![0u8; len.max(1)];
                let gr = host_try(|eb| unsafe {
                    r3_seg_sr_read(
                        &raw mut (*seg).sr,
                        info.post_off,
                        len,
                        raw.as_mut_ptr().cast(),
                        eb,
                    )
                });
                unsafe { sift_seg_close(seg) };
                gr?;
                let bdatum = pg_op(32, 0, |c| {
                    c.i[1] = 7;
                    c.p[0] = raw.as_ptr().cast_mut().cast();
                    c.u[0] = len as u64;
                })?
                .u[0];
                const KINDS: [u8; 5] = [COL_RAW, COL_I32, COL_I32, COL_I32, COL_I32];
                let vals = [
                    bdatum,
                    u64::from(info.flags & !(SIFT_TERM_POS | SIFT_TERM_POS2)),
                    u64::from(info.df),
                    u64::from(info.codec_len),
                    u64::from(info.nnib),
                ];
                return Ok(Some(pg_result_row(fcinfo, &KINDS, &vals, &[false; 5])?));
            }
            Ok(None)
        })();
        let _ = pg_op(30, 3, |c| c.p[0] = index);
        match res? {
            Some(d) => {
                unsafe {
                    *out = d;
                    *isnull = false;
                }
                return Ok(());
            }
            None => {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "no segment has a blob for term \"{}\"",
                        String::from_utf8_lossy(&term)
                    ),
                });
            }
        }
    }
    let r = pg_op(32, 1, |c| c.p[0] = fcinfo)?;
    const KINDS: [u8; 2] = [COL_I64, COL_I64];
    let d = pg_result_row(fcinfo, &KINDS, &[r.u[0], r.u[1]], &[false; 2])?;
    unsafe {
        *out = d;
        *isnull = false;
    }
    Ok(())
}

#[cfg(feature = "testing")]
pub(crate) use super::seg_test_misc::{
    mem_clear_rs, mem_sample_rs, mem_track_rs, mem_watch_gone_rs, mem_watch_rs, test_merge_term_rs,
};
pub(crate) use super::seg_test_misc::{
    sql_test_bm25_wbuf_seal, sql_test_bridge_search, sql_test_posblk, sql_test_read_stats,
    sql_test_wbuf_reads,
};
