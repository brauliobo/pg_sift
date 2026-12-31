use super::host;
use super::open_segment::TextSegment;
use super::pg_syms::pg_try;
use super::seg_sql::{each_segment, kind_name, report_rows};
use super::sql_open::{with_index, wrong_object};
use super::sql_row::{ResultSet, Value, result};
use super::wbuf::wbuf_rotate;
use crate::SiftTermInfo;
use crate::bm25::sift_store_meta_upgrade_bm25_f21;
use crate::consts::{PG_BLCKSZ_U64, SIFT_MAX_OFFSET, SIFT_TERM_INLINE, SIFT_TERM_POS};
use crate::guard::opt_slice;
use crate::index_access::unpack_tid;
use crate::seg_abi::{SIFT_BLK_PAGES, SIFT_SB_PAGES};
use crate::text_index::{self, TextIndex};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostCallInfo;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::pg::LockMode;
use std::ffi::CString;

const SIFT_TERM_POS2: u8 = 0x10;

pub(super) fn heap_tid(key: u64) -> CItemPointerData {
    let (block, offset) = unpack_tid(key);
    CItemPointerData { bi_hi: (block >> 16) as u16, bi_lo: block as u16, ip_posid: offset }
}

/// Puts a row for each posting of a segment.
struct PutPostings<'a> {
    rows: &'a ResultSet<'a>,
    seg_gen: u64,
    result: Result<(), SiftError>,
}

unsafe extern "C" fn put_postings(
    state: *mut c_void,
    term: *const c_char,
    len: c_int,
    _info: *const SiftTermInfo,
    keys: *const u64,
    tfs: *const u8,
    lengths: *const u16,
    n: c_int,
) {
    // SAFETY: `postings` passes the state, and the walk `n` postings of a term of `len` bytes.
    let (put, term, keys, tfs, lengths) = unsafe {
        let n = n.max(0) as usize;
        let term = opt_slice(term.cast::<u8>(), len.max(0) as usize);
        (&mut *state.cast::<PutPostings<'_>>(), term, opt_slice(keys, n), opt_slice(tfs, n), opt_slice(lengths, n))
    };
    if put.result.is_err() {
        return;
    }
    let term = CString::new(term.split(|&byte| byte == 0).next().unwrap_or_default()).unwrap_or_default();
    let mut postings = keys.iter().zip(tfs).zip(lengths);
    put.result = postings.try_for_each(|((&key, &tf), &length)| {
        put.rows.put([
            Value::count(put.seg_gen),
            Value::Text(&term),
            Value::Tid(&heap_tid(key)),
            Value::Int4(tf.into()),
            Value::Int4(length.into()),
        ])
    });
}

pub(super) fn postings(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    report_rows(call, None, |index, dir, rows| {
        let score = dir.score_ref();
        each_segment(index, dir, |entry, seg| {
            let mut put = PutPostings { rows, seg_gen: entry.seg_gen, result: Ok(()) };
            // SAFETY: the function takes this state.
            unsafe { seg.walk(&score, false, Some(put_postings), (&raw mut put).cast()) }?;
            put.result
        })
    })
}

pub(super) fn segment_parts(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    report_rows(call, None, |index, dir, rows| {
        let score = dir.score_ref();
        each_segment(index, dir, |entry, seg| {
            let live = u64::from(seg.header().live_npages) * PG_BLCKSZ_U64;
            let stats = seg.measure(&score, false)?;
            let p = stats.parts;
            let parts: [(&CStr, u64, u64); 22] = [
                (c"docmap: dl rows", p.docmap_dl, entry.ndocs),
                (c"docmap: present docs", p.docmap_presence, entry.ndocs),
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
                (c"dict: term suffixes", p.dict_terms, stats.nterms),
                (c"dict: entries", p.dict_entries, stats.nterms),
                (c"dict: inline keys and tf", p.dict_inline_keys, p.inline_terms),
                (c"dict: inline positions", p.dict_inline_pos, 0),
                (c"dict: block headers", p.dict_blocks, 0),
                (c"dict: index and root", p.dictidx, 0),
                (c"live pages", live, 0),
            ];
            let known = parts.iter().map(|&(_, bytes, _)| bytes).sum();
            let rest = [
                (c"other (page headers, segment header, unused end)", entry.bytes.wrapping_sub(known), 0),
                (c"segment total", entry.bytes, 0),
            ];
            parts.into_iter().chain(rest).try_for_each(|(name, bytes, items)| {
                let items = Value::count(items).or_null(items != 0);
                rows.put([Value::count(entry.seg_gen), Value::Text(name), Value::count(bytes), items])
            })
        })
    })
}

pub(super) fn attributes(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    report_rows(call, None, |index, dir, rows| {
        each_segment(index, dir, |entry, seg| {
            let columns = seg.attributes()?;
            let mut from = if columns > 0 { Some(seg.header().sb_lo) } else { None };
            while let Some(docs) = from.map(|sb| seg.docs_from(sb)).transpose()?.flatten() {
                for page in 0..SIFT_SB_PAGES {
                    let Some(present) = seg.present_rows(&docs, page)? else { continue };
                    for column in 0..columns {
                        put_page_values(rows, entry.seg_gen, seg, &docs, page, column, &present)?;
                    }
                }
                from = Some(docs.sb + 1);
            }
            Ok(())
        })
    })
}

fn put_page_values(
    rows: &ResultSet<'_>,
    seg_gen: u64,
    seg: &mut TextSegment<'_>,
    docs: &crate::seg_abi::CSiftDocChunk,
    page: usize,
    column: c_int,
    present: &[u64; SIFT_OFFMASK_WORDS],
) -> Result<(), SiftError> {
    const STATES: [&CStr; 3] = [c"value", c"null", c"unknown"];
    let block = seg.page_values(docs, page, column)?;
    let is_present = |row: &usize| (present[row / 64] >> (row % 64)) & 1 != 0;
    (0..SIFT_MAX_OFFSET).filter(is_present).try_for_each(|row| {
        let (state, value) = crate::segment::attr_block_get(&block, page % SIFT_BLK_PAGES, row as i32);
        rows.put([
            Value::count(seg_gen),
            Value::Int8(i64::from(docs.sb) * SIFT_SB_PAGES as i64 + page as i64),
            Value::Int4(row as i32 + 1),
            Value::Int4(column),
            Value::Text(STATES[(state as usize).min(2)]),
            Value::Int8(value).or_null(state == 0),
        ])
    })
}

pub(super) fn segment_formats(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    report_rows(call, None, |_, dir, rows| {
        for entry in &dir.segs {
            let format = Value::Int4(entry.format.into());
            rows.put([Value::count(entry.seg_gen), Value::Text(kind_name(entry.kind)), format])?;
        }
        rows.put([Value::Int8(0), Value::Text(c"metapage minor"), Value::Int4(dir.meta.format_minor as i32)])
    })
}

pub(super) fn upgrade_format(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let index = text_index::open_named(host::arg(call, 0) as u32, LockMode::ROW_EXCLUSIVE)?;
    let text = TextIndex::of(&index)?.ok_or_else(|| wrong_object(&index, "is not a sift BM25 index", None))?;
    // SAFETY: the index is open.
    let upgraded = pg_try(|| unsafe { sift_store_meta_upgrade_bm25_f21(text.as_ptr()) })?;
    if upgraded {
        wbuf_rotate(text)?;
    }
    Ok(Some(u64::from(upgraded)))
}

/// Tells what is wrong with a blob; null when nothing is.
pub(super) fn check_blob(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let blob = host::blob_arg(call)?;
    // SAFETY: the argument has `len` bytes, and stays until the call ends.
    let source = unsafe { opt_slice(blob.data.cast::<u8>(), blob.len as usize) };
    let mut padded = vec![0; source.len() + 64];
    padded[..source.len()].copy_from_slice(source);
    // SAFETY: the bytes have the padding that the function may read.
    let detail = unsafe { crate::blob::sift_blob_check(padded.as_ptr(), source.len()) };
    // SAFETY: the detail is null or a constant text.
    ptr::NonNull::new(detail.cast_mut()).map(|text| super::hook_dispatch::text_datum(text.as_ptr().cast())).transpose()
}

pub(super) fn term_blob(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    with_index(call, None, |index, dir| {
        let term = host::text_arg(call)?;
        // SAFETY: as in `check_blob`.
        let term = unsafe { opt_slice(term.data.cast::<u8>(), term.len as usize) };
        let mut row = None;
        for entry in dir.immutable() {
            row = crate::index_access::in_context(c"sift sql", true, |cx| {
                let mut seg = TextSegment::open(index, entry, cx, false)?;
                let Some(info) = seg.lookup(term)?.filter(|info| (info.flags & SIFT_TERM_INLINE) == 0) else {
                    return Ok(None);
                };
                let positions = if (info.flags & SIFT_TERM_POS) != 0 { info.pos_len } else { 0 };
                Ok(Some((seg.read(info.post_off, (info.post_len - positions) as usize)?, info)))
            })?;
            if row.is_some() {
                break;
            }
        }
        let (bytes, info) = row.ok_or_else(|| {
            SiftError::invalid(format!("no segment has a blob for term \"{}\"", String::from_utf8_lossy(term)))
        })?;
        let columns = [
            Value::Bytea(&bytes),
            Value::Int4((info.flags & !(SIFT_TERM_POS | SIFT_TERM_POS2)).into()),
            Value::Int4(info.df as i32),
            Value::Int4(info.codec_len as i32),
            Value::Int4(info.nnib as i32),
        ];
        result(call, columns)
    })
}

pub(super) fn walk_blob(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let stats = super::write_buffer::blob_stats(call)?;
    result(call, [Value::count(stats.posts), Value::count(stats.total)])
}
