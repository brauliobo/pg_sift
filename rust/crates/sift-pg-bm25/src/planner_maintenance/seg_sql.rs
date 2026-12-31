use super::directory::IndexDirectory;
use super::host;
use super::open_segment::TextSegment;
use super::sql_open::{in_recovery, maintenance_busy, open_maintained, with_index};
use super::sql_row::{ResultSet, Value, result};
use super::wbuf_open::wbuf_summary;
use crate::SiftSegEntry;
use crate::bm25::{sift_job_name, sift_store_free_stats};
use crate::consts::{SIFT_DF_CLASSES, SIFT_SEC_DICTIDX, SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use crate::index_access::in_context;
use crate::seg_abi::{SIFT_SEC_DICT, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS};
use crate::text_index::TextIndex;
use core::ffi::{CStr, c_int};
use sift_abi::HostCallInfo;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_DIR_POLICY_MAX, SIFT_SEG_TOMB, SIFT_SEG_VALRUN};
use sift_pg_base::abi::shared_types::CSiftIndexStats;
use sift_pg_base::guard::opt_cstr_bytes;
use sift_pg_base::pg::{SqlState, guard};
use sift_pg_sys::pg;
use std::ffi::CString;

const DF_CLASS_NAMES: [&CStr; SIFT_DF_CLASSES] =
    [c"1", c"2", c"3-15", c"16-127", c"128-1K", c"1K-8K", c"8K-64K", c"64K-512K", c"512K+"];

pub(super) const fn kind_name(kind: u8) -> &'static CStr {
    match kind {
        SIFT_SEG_IMMUTABLE => c"immutable",
        SIFT_SEG_WBUF_OPEN => c"buffer",
        SIFT_SEG_WBUF_SEALED => c"sealed buffer",
        SIFT_SEG_TOMB => c"tombstones",
        SIFT_SEG_VALRUN => c"value run",
        _ => c"unknown",
    }
}

/// Runs `report` on the text index of the call, and returns the rows that it puts.
pub(super) fn report_rows(
    call: &HostCallInfo,
    instead: Option<&str>,
    report: impl FnOnce(&TextIndex, &IndexDirectory, &ResultSet<'_>) -> Result<(), SiftError>,
) -> Result<Option<u64>, SiftError> {
    let rows = ResultSet::begin(call)?;
    with_index(call, instead, |index, dir| report(index, dir, &rows))?;
    Ok(Some(0))
}

/// Runs `read` on each segment, in a memory context for that segment.
pub(super) fn each_segment(
    index: &TextIndex,
    dir: &IndexDirectory,
    mut read: impl FnMut(&SiftSegEntry, &mut TextSegment<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    dir.immutable().try_for_each(|entry| {
        in_context(c"sift sql", true, |cx| read(entry, &mut TextSegment::open(index, entry, cx, false)?))
    })
}

fn segment_columns(entry: &SiftSegEntry, index: &TextIndex) -> Result<[Value<'static>; 8], SiftError> {
    in_context(c"sift sql", true, |cx| {
        let mut seg = TextSegment::open(index, entry, cx, false)?;
        let live = seg.live_docs()?;
        let (header, part) = (seg.header(), &seg.header().sections);
        let dictionary = part[SIFT_SEC_DICT].len + part[SIFT_SEC_DICTIDX].len + u64::from(header.dictroot_n) * 8;
        Ok([
            Value::count(header.nterms),
            Value::Float8(f64::from(header.avgdl_ref)),
            Value::count(part[SIFT_SEC_DOCMAP].len),
            Value::count(part[SIFT_SEC_POSTINGS].len),
            Value::count(dictionary),
            Value::count(u64::from(header.live_npages) * BLCKSZ as u64),
            Value::Int4(header.nextents as i32),
            Value::count(entry.ndocs.saturating_sub(live)),
        ])
    })
}

pub(super) fn segments(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    report_rows(call, Some("col_segments"), |index, dir, rows| {
        for entry in &dir.segs {
            let immutable = entry.kind == SIFT_SEG_IMMUTABLE;
            let (docs, length, bytes) = if immutable {
                (entry.ndocs, entry.sum_dl, entry.bytes)
            } else {
                let (docs, length, pages) = wbuf_summary(index, entry)?;
                (docs, length, pages * BLCKSZ as u64)
            };
            let parts = if immutable { segment_columns(entry, index)? } else { [Value::Null; 8] };
            let [terms, avgdl_ref, docmap, postings, dictionary, live, extents, dead] = parts;
            rows.put([
                Value::count(entry.seg_gen),
                Value::Text(kind_name(entry.kind)),
                Value::count(docs),
                Value::count(length),
                Value::Float8(if docs == 0 { 0.0 } else { length as f64 / docs as f64 }),
                Value::count(bytes),
                Value::Int4(entry.sb_lo as i32),
                Value::Int4(entry.sb_hi as i32),
                Value::Bool((entry.flags & SIFT_SEG_DIRTY) != 0),
                terms,
                avgdl_ref,
                docmap,
                postings,
                dictionary,
                live,
                extents,
                dead,
            ])?;
        }
        Ok(())
    })
}

/// How many segments and documents an index has.
pub(super) fn stats(index: &TextIndex, dir: &IndexDirectory) -> Result<CSiftIndexStats, SiftError> {
    let mut stats = CSiftIndexStats::default();
    for entry in &dir.segs {
        match entry.kind {
            SIFT_SEG_IMMUTABLE => {
                stats.segments += 1;
                stats.rows += entry.ndocs as i64;
                if (entry.flags & SIFT_SEG_DIRTY) != 0 {
                    stats.dead_rows += TextSegment::dead_docs(index, entry)? as i64;
                }
            }
            SIFT_SEG_WBUF_OPEN | SIFT_SEG_WBUF_SEALED => stats.buffered_rows += wbuf_summary(index, entry)?.0 as i64,
            _ => {}
        }
    }
    Ok(stats)
}

pub(super) fn index_info(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    with_index(call, Some("col_index_info"), |index, dir| {
        // SAFETY: the index is open.
        let (free, blocks) = guard(|| unsafe {
            let free = sift_store_free_stats(index.as_ptr());
            (free, pg::RelationGetNumberOfBlocksInFork(index.as_ptr().cast(), pg::ForkNumber::MAIN_FORKNUM))
        })?;
        let busy = if in_recovery() { Value::Null } else { Value::Bool(maintenance_busy(index)?) };
        result(
            call,
            [
                Value::count(u64::from(blocks)),
                Value::count(u64::from(dir.meta.high_water)),
                Value::count(free.blocks as u64),
                Value::count(free.reusable as u64),
                Value::count(free.records as u64),
                Value::Int4(dir.segs.len() as i32),
                Value::Int4(SIFT_DIR_POLICY_MAX as i32),
                Value::count(dir.meta.ndocs),
                Value::count(dir.meta.sum_dl),
                busy,
            ],
        )
    })
}

pub(super) fn worker_state(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let Some((rel, _)) = open_maintained(host::arg(call, 0) as u32)? else { return Ok(None) };
    let busy = if in_recovery() { Value::Null } else { Value::Bool(maintenance_busy(&rel)?) };
    let dir = IndexDirectory::read(&rel)?;
    let (meta, failures) = (&dir.meta, dir.failures());
    let message = dir.failure_message();
    // SAFETY: the function reads the message, and does not raise an error.
    let readable = guard(|| unsafe { pg::pg_verifymbstr(message.as_ptr().cast(), message.len() as c_int, true) })?;
    let message = if readable { message } else { b"(unreadable)" };
    let message = CString::new(message).unwrap_or_default();
    let state = CString::new(SqlState(meta.maint_errcode as c_int).to_string()).unwrap_or_default();
    let failed = meta.maint_failed_at != 0;
    result(
        call,
        [
            Value::Int4(dir.segs.len() as i32),
            Value::Int4(dir.sealed() as i32),
            busy,
            Value::Int4(failures as i32),
            Value::Time(meta.maint_failed_at).or_null(failed),
            Value::Time(dir.retry_at()).or_null(failures != 0),
            Value::Text(&state).or_null(failed),
            Value::Text(&message).or_null(failed),
        ],
    )
}

pub(super) fn worker_history(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let Some((rel, is_index)) = open_maintained(host::arg(call, 0) as u32)? else { return Ok(None) };
    if !is_index {
        return result(call, [Value::Null; 4]);
    }
    let meta = IndexDirectory::read(&rel)?.meta;
    let known = meta.maint_ok_at != 0;
    // SAFETY: the name is null or a constant.
    let job = CString::new(unsafe { opt_cstr_bytes(sift_job_name(i32::from(meta.maint_ok_job))) }).unwrap_or_default();
    result(
        call,
        [
            Value::Time(meta.maint_ok_at).or_null(known),
            Value::Text(&job).or_null(known),
            Value::Int8(i64::from(meta.maint_ok_ms)).or_null(known),
            Value::Int8(i64::from(meta.failures_total)),
        ],
    )
}

pub(super) fn segment_postings(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    report_rows(call, None, |index, dir, rows| {
        let score = dir.score_ref();
        each_segment(index, dir, |entry, seg| {
            let stats = seg.measure(&score, false)?;
            for (name, class) in DF_CLASS_NAMES.iter().zip(&stats.cls).filter(|(_, class)| class.terms != 0) {
                let bytes = class.codec_bytes + class.sidecar_bytes;
                rows.put([
                    Value::count(entry.seg_gen),
                    Value::Text(name),
                    Value::count(class.terms),
                    Value::count(class.postings),
                    Value::count(class.inline_terms),
                    Value::count(class.list_terms),
                    Value::count(class.grouped_terms),
                    Value::count(class.codec_bytes),
                    Value::count(class.sidecar_bytes),
                    Value::Float8(8.0 * bytes as f64 / class.postings as f64),
                ])?;
            }
            Ok(())
        })
    })
}
