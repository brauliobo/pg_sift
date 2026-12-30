use super::seg_sql::{kind_name_cstr, meta_ref_from_snap, open_seg_rs, seg_walk_op, with_srf_segs};
use super::wbuf::wbuf_rotate;
use super::{COL_CSTR, COL_I32, COL_I64, COL_RAW, pg_emit_row, pg_result_row};
use super::{hook_dispatch, host, sql_workers};
use crate::SiftTermInfo;
use crate::blob::sift_blob_check;
use crate::consts::{PG_BLCKSZ_U64, SIFT_MAX_OFFSET, SIFT_TERM_INLINE, SIFT_TERM_POS};
use crate::dispatch::io::pg_dir_segs;
use crate::dispatch::pg_mcxt_reset;
use crate::dispatch::seg::seg_sr_read;
use crate::guard::opt_slice;
use crate::liveness::seg_lookup_rs;
use crate::planner_maintenance::write_buffer;
use crate::seg_abi::{CSiftAttrBlock, CSiftDocChunk, SIFT_BLK_PAGES, SIFT_SB_PAGES};
use crate::segment::{
    attr_block_get, seg_docs_next_rs, seg_page_rs, sift_rs_r3_seg_attr_ncols,
    sift_rs_r3_seg_block_attr, sift_seg_close,
};
use crate::walk_api::CSiftSegStats;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
const SIFT_TERM_POS2: u8 = 0x10;
/* ---- Segment test SQL functions (`bm25_seg_test.c`) ---- */
struct PostEmitArg {
    fcinfo: *mut sift_abi::HostCallInfo,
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
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let po = &mut *arg.cast::<PostEmitArg>();
            if po.err.is_some() {
                return;
            }
            let mut tbuf = [0u8; 256];
            let tl = (len.max(0) as usize).min(255);
            sift_pg_base::guard::copy_opt(term.cast::<u8>(), tbuf.as_mut_ptr(), tl);
            tbuf[tl] = 0;
            let (ks, ts, ds) = (
                opt_slice(keys, n.max(0) as usize),
                opt_slice(tfs, n.max(0) as usize),
                opt_slice(dls, n.max(0) as usize),
            );
            const TEST_EMIT_POST_CB_KINDS: [u8; 5] = [COL_I64, COL_CSTR, COL_RAW, COL_I32, COL_I32];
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
                if let Err(e) = pg_emit_row(po.fcinfo, &TEST_EMIT_POST_CB_KINDS, &vals, &nulls) {
                    po.err = Some(e);
                    return;
                }
            }
        }
    })
}
pub(crate) fn sql_test_postings(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        with_srf_segs(fcinfo, None, |index, snap, cxt, _fm, segs| {
            let score_ref = meta_ref_from_snap(snap.cast());
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let seg = open_seg_rs(index.cast(), e, cxt.cast(), false)?;
                let mut st = <CSiftSegStats as FromZeros>::new_zeroed();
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
                    Some(test_emit_post_cb),
                    (&raw mut po).cast(),
                );
                sift_seg_close(seg);
                wr?;
                if let Some(err) = po.err {
                    return Err(err);
                }
                pg_mcxt_reset(cxt.cast());
            }
            Ok(())
        })
    }
}
pub(crate) fn sql_test_segment_parts(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        const SQL_TEST_SEGMENT_PARTS_KINDS: [u8; 4] = [COL_I64, COL_CSTR, COL_I64, COL_I64];
        with_srf_segs(fcinfo, None, |index, snap, cxt, _fm, segs| {
            let score_ref = meta_ref_from_snap(snap.cast());
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt.cast());
                let mut st = <CSiftSegStats as FromZeros>::new_zeroed();
                let mut live_npages = 0u32;
                let wr = open_seg_rs(index.cast(), e, cxt.cast(), false).and_then(|seg| {
                    live_npages = (*(*seg).hdr).live_npages;
                    let r = seg_walk_op(seg, &score_ref, false, &mut st, None, ptr::null_mut());
                    sift_seg_close(seg);
                    r
                });
                drop(_old_mcxt);
                wr?;
                let (p, live) = (st.parts, u64::from(live_npages) * PG_BLCKSZ_U64);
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
                    pg_emit_row(
                        fcinfo,
                        &SQL_TEST_SEGMENT_PARTS_KINDS,
                        &vals,
                        &[false, false, false, items == 0],
                    )?;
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
                    pg_emit_row(
                        fcinfo,
                        &SQL_TEST_SEGMENT_PARTS_KINDS,
                        &vals,
                        &[false, false, false, true],
                    )?;
                }
                pg_mcxt_reset(cxt.cast());
            }
            Ok(())
        })
    }
}
pub(crate) fn sql_test_attr_dump(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        const SQL_TEST_ATTR_DUMP_KINDS: [u8; 6] =
            [COL_I64, COL_I64, COL_I32, COL_I32, COL_CSTR, COL_I64];
        const SEGMENT_COLUMN_NAMES: [&CStr; 3] = [c"value", c"null", c"unknown"];
        with_srf_segs(fcinfo, None, |index, _snap, cxt, _fm, segs| {
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let outer = crate::dispatch::pg_mcxt_current();
                let _mcxt = crate::dispatch::PgMcxtGuard::switch(cxt.cast());
                let sr = open_seg_rs(index.cast(), e, cxt.cast(), false).and_then(|seg| {
                    let mut nc = 0i32;
                    let r = (|| -> Result<(), SiftError> {
                        host_status!(sift_rs_r3_seg_attr_ncols, seg, &raw mut nc)?;
                        if nc <= 0 {
                            return Ok(());
                        }
                        let mut sb = (*(*seg).hdr).sb_lo;
                        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
                        let mut ab = <CSiftAttrBlock as FromZeros>::new_zeroed();
                        loop {
                            let mut eb = SiftErrBuf::default();
                            let ok = seg_docs_next_rs(&mut *seg, sb, &mut dc, &mut eb)
                                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
                            if !ok {
                                break;
                            }
                            for pg in 0..SIFT_SB_PAGES {
                                if ((dc.pagemask[pg / 64] >> (pg % 64)) & 1) == 0 {
                                    continue;
                                }
                                let mut pres = [0u64; SIFT_OFFMASK_WORDS];
                                let mut eb = SiftErrBuf::default();
                                let pok = seg_page_rs(
                                    &mut *seg,
                                    &dc,
                                    pg,
                                    pres.as_mut_ptr(),
                                    ptr::null_mut(),
                                    &mut eb,
                                )
                                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
                                if !pok {
                                    continue;
                                }
                                for col in 0..nc {
                                    host_status!(
                                        sift_rs_r3_seg_block_attr,
                                        seg,
                                        &raw const dc,
                                        (pg / SIFT_BLK_PAGES) as i32,
                                        1u32 << (pg % SIFT_BLK_PAGES),
                                        col,
                                        &raw mut ab
                                    )?;
                                    for off in 1..=SIFT_MAX_OFFSET {
                                        if ((pres[(off - 1) / 64] >> ((off - 1) % 64)) & 1) == 0 {
                                            continue;
                                        }
                                        let (st, val) = attr_block_get(
                                            &ab,
                                            pg % SIFT_BLK_PAGES,
                                            (off - 1) as i32,
                                        );
                                        let name = SEGMENT_COLUMN_NAMES[(st as usize).min(2)];
                                        let vals = [
                                            e.seg_gen,
                                            u64::from(dc.sb) * (SIFT_SB_PAGES as u64) + (pg as u64),
                                            off as u64,
                                            col as u64,
                                            name.as_ptr() as usize as u64,
                                            val as u64,
                                        ];
                                        let nulls = [false, false, false, false, false, st != 0];
                                        let er = {
                                            let _outer =
                                                crate::dispatch::PgMcxtGuard::switch(outer);
                                            pg_emit_row(
                                                fcinfo,
                                                &SQL_TEST_ATTR_DUMP_KINDS,
                                                &vals,
                                                &nulls,
                                            )
                                        };
                                        er?;
                                    }
                                }
                            }
                            sb = dc.sb + 1;
                        }
                        Ok(())
                    })();
                    sift_seg_close(seg);
                    r
                });
                drop(_mcxt);
                sr?;
                pg_mcxt_reset(cxt.cast());
            }
            Ok(())
        })
    }
}
pub(crate) fn sql_test_segment_formats(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), SiftError> {
    const SQL_TEST_SEGMENT_FORMATS_KINDS: [u8; 3] = [COL_I64, COL_CSTR, COL_I32];
    let nulls = [false; 3];
    with_srf_segs(fcinfo, None, |_index, _snap, _cxt, format_minor, segs| {
        for e in segs {
            let vals = [
                e.seg_gen,
                kind_name_cstr(e.kind).as_ptr() as usize as u64,
                u64::from(e.format),
            ];
            pg_emit_row(fcinfo, &SQL_TEST_SEGMENT_FORMATS_KINDS, &vals, &nulls)?;
        }
        let vals = [0, c"metapage minor".as_ptr() as usize as u64, format_minor];
        pg_emit_row(fcinfo, &SQL_TEST_SEGMENT_FORMATS_KINDS, &vals, &nulls)?;
        Ok(())
    })
}
pub(crate) fn sql_test_bm25_upgrade_format(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    let r = sql_workers::test_upgrade(fcinfo)?;
    let index = r.index;
    let upgraded = r.upgraded;
    let res = if upgraded {
        wbuf_rotate(index).map(|_| ())
    } else {
        Ok(())
    };
    let _ = write_buffer::close_index(index, true);
    res?;
    unsafe { *out = u64::from(upgraded) };
    Ok(())
}
pub(crate) fn sql_test_blob_op(
    id: i32,
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if id == 0 {
            let a = host::blob_arg(fcinfo)?;
            let src = opt_slice(a.data.cast::<u8>(), a.len as usize);
            let mut buf = vec![0u8; src.len() + 64];
            buf[..src.len()].copy_from_slice(src);
            let det = sift_blob_check(buf.as_ptr(), src.len());
            if det.is_null() {
                *isnull = true;
            } else {
                let d = hook_dispatch::text_datum(det.cast_mut().cast())?;
                *out = d;
                *isnull = false;
            }
            return Ok(());
        }
        if id == 1 {
            let beg = sql_workers::sql_open(fcinfo, core::ptr::null_mut(), false, false)?;
            let index = beg.index;
            let snap = beg.snap;
            let cxt = beg.context;
            let arg = host::text_arg(fcinfo)?;
            let term = opt_slice(arg.data.cast::<u8>(), arg.len as usize).to_vec();
            let mut nsegs: c_int = 0;
            let segs = opt_slice(pg_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize).to_vec();
            let res = (|| -> Result<Option<u64>, SiftError> {
                for e in &segs {
                    if e.kind != SIFT_SEG_IMMUTABLE {
                        continue;
                    }
                    let seg = open_seg_rs(index, e, cxt, false)?;
                    let mut info = SiftTermInfo::default();
                    let mut eb = SiftErrBuf::default();
                    let lr = seg_lookup_rs(
                        &mut *seg,
                        term.as_ptr(),
                        term.len() as i32,
                        &raw mut info,
                        &mut eb,
                    )
                    .map_err(|st| SiftError::from_err_buf(st, &eb));
                    if !matches!(lr, Ok(true)) || (info.flags & SIFT_TERM_INLINE) != 0 {
                        sift_seg_close(seg);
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
                    let gr = seg_sr_read(
                        &raw mut (*seg).sr,
                        info.post_off,
                        len,
                        raw.as_mut_ptr().cast(),
                    );
                    sift_seg_close(seg);
                    gr?;
                    let bdatum = host::bytea(raw.as_ptr().cast_mut().cast(), len as u64)?;
                    const SQL_TEST_BLOB_KINDS: [u8; 5] =
                        [COL_RAW, COL_I32, COL_I32, COL_I32, COL_I32];
                    let vals = [
                        bdatum,
                        u64::from(info.flags & !(SIFT_TERM_POS | SIFT_TERM_POS2)),
                        u64::from(info.df),
                        u64::from(info.codec_len),
                        u64::from(info.nnib),
                    ];
                    return Ok(Some(pg_result_row(
                        fcinfo,
                        &SQL_TEST_BLOB_KINDS,
                        &vals,
                        &[false; 5],
                    )?));
                }
                Ok(None)
            })();
            let _ = write_buffer::close_index(index, false);
            match res? {
                Some(d) => {
                    *out = d;
                    *isnull = false;
                    return Ok(());
                }
                None => {
                    return Err(SiftError::invalid(format!(
                        "no segment has a blob for term \"{}\"",
                        String::from_utf8_lossy(&term)
                    )));
                }
            }
        }
        let r = write_buffer::blob_stats(fcinfo)?;
        const BLOB_STATS_KINDS: [u8; 2] = [COL_I64, COL_I64];
        let d = pg_result_row(fcinfo, &BLOB_STATS_KINDS, &[r.posts, r.total], &[false; 2])?;
        *out = d;
        *isnull = false;
        Ok(())
    }
}
#[cfg(feature = "testing")]
pub(crate) use super::segment_diagnostics::{
    mem_clear_rs, mem_sample_rs, mem_track_rs, mem_watch_gone_rs, mem_watch_rs, test_merge_term_rs,
};
pub(crate) use super::segment_diagnostics::{
    sql_test_bm25_wbuf_seal, sql_test_bridge_search, sql_test_posblk, sql_test_read_stats,
    sql_test_wbuf_reads,
};
