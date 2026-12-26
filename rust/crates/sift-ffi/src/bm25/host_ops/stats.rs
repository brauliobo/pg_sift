//! Thread-local BM25 testing stat counters (migrated from C globals in
//! `bm25_host.c`, `bm25_host_spool.c`, `bm25_host_eval.c`, `bm25_step.c`).

use core::ffi::c_int;
#[cfg(feature = "testing")]
use std::cell::RefCell;

/// Snapshot of BM25 dictionary, posting, prefix, and rank testing counters.
#[cfg(feature = "testing")]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25ReadStats {
    pub dict_probes: u64,
    pub dict_scan_blocks: u64,
    pub dict_fst_queries: u64,
    pub dict_fst_bytes_seen: u64,
    pub cursors: u64,
    pub curbuf_bytes: u64,
    pub blob_hits: u64,
    pub blobs: u64,
    pub blob_bytes: u64,
    pub metadata_bytes: u64,
    pub metadata_groups: u64,
    pub metadata_windows: u64,
    pub resident_groups: u64,
    pub stream_groups: u64,
    pub stream_cursor_bytes: u64,
    pub block_tf: u64,
    pub group_tf: u64,
    pub tf_decoded_postings: u64,
    pub pos_ckpt_bytes: u64,
    pub stream_docs: u64,
    pub rank_streams: u64,
    pub prefix_passes: u64,
    pub prefix_dict_scans: u64,
    pub prefix_windows: u64,
    pub prefix_direct: u64,
    pub prefix_peak: u64,
    pub inverted_segs: u64,
    pub bridge_docmap_skips: u64,
    pub tail_settled: u64,
    pub tail_widened: u64,
    pub tail_direct: u64,
    pub tail_unioned: u64,
    pub tail_trimmed: u64,
    pub zone_drops: u64,
    pub floor_searches: u64,
    pub bmw_window_skips: u64,
    pub bmw_unit_skips: u64,
    pub bmw_kid_skips: u64,
}

/// Snapshot of BM25 merge-work testing counters (`bm25_step.c:sift_merge_work`).
#[cfg(feature = "testing")]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25MergeWorkStats {
    pub loads: i64,
    pub visits: i64,
    pub orderings: i64,
    pub comparisons: i64,
    pub additions: i64,
    pub removals: i64,
    pub rechecks: i64,
    pub publications: i64,
    pub recycles: i64,
    pub max_inputs: i64,
    pub workspace: i64,
}

#[cfg(feature = "testing")]
#[derive(Copy, Clone, Debug, Default)]
struct StatsStore {
    cur: Bm25ReadStats,
    saved_post: Bm25ReadStats,
    merge: Bm25MergeWorkStats,
}

#[cfg(feature = "testing")]
thread_local! {
    static STATS: RefCell<StatsStore> = RefCell::new(StatsStore::default());
}

#[cfg(feature = "testing")]
#[allow(dead_code)]
pub(crate) fn snapshot_read_stats(reset: bool) -> Bm25ReadStats {
    STATS.with(|s| {
        let mut st = s.borrow_mut();
        let out = st.cur;
        if reset {
            st.cur = Bm25ReadStats::default();
        }
        out
    })
}

#[cfg(feature = "testing")]
#[allow(dead_code)]
pub(crate) fn snapshot_merge_work(reset: bool) -> Bm25MergeWorkStats {
    STATS.with(|s| {
        let mut st = s.borrow_mut();
        let out = st.merge;
        if reset {
            st.merge = Bm25MergeWorkStats::default();
        }
        out
    })
}

#[cfg(feature = "testing")]
#[allow(dead_code)]
pub(crate) fn update_merge_work(f: impl FnOnce(&mut Bm25MergeWorkStats)) {
    STATS.with(|s| f(&mut s.borrow_mut().merge));
}

#[inline]
pub(crate) unsafe fn r3_host_dict_stat(kind: c_int, val: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| {
        let st = &mut s.borrow_mut().cur;
        match kind {
            0 => st.dict_probes += val,
            1 => st.dict_scan_blocks += val,
            2 => st.dict_fst_bytes_seen = st.dict_fst_bytes_seen.max(val),
            3 => st.dict_fst_queries += val,
            _ => {}
        }
    });
    #[cfg(not(feature = "testing"))]
    let _ = (kind, val);
}

#[inline]
pub(crate) unsafe fn r3_host_post_stat(kind: c_int, val: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| {
        let st = &mut s.borrow_mut().cur;
        match kind {
            0 => st.cursors += val,
            1 => st.curbuf_bytes += val,
            2 => st.blob_hits += val,
            3 => st.blobs += val,
            4 => st.blob_bytes += val,
            5 => st.metadata_bytes += val,
            6 => {
                st.metadata_groups += val;
                st.metadata_windows += 1;
            }
            7 => st.resident_groups = st.resident_groups.max(val),
            8 => st.stream_groups += val,
            9 => st.stream_cursor_bytes = st.stream_cursor_bytes.max(val),
            10 => st.block_tf += val,
            11 => st.group_tf += val,
            12 => st.tf_decoded_postings += val,
            _ => {}
        }
    });
    #[cfg(not(feature = "testing"))]
    let _ = (kind, val);
}

#[inline]
pub(crate) unsafe fn r3_host_post_stats_push() {
    #[cfg(feature = "testing")]
    STATS.with(|s| {
        let mut st = s.borrow_mut();
        st.saved_post = st.cur;
    });
}

#[inline]
pub(crate) unsafe fn r3_host_post_stats_pop() {
    #[cfg(feature = "testing")]
    STATS.with(|s| {
        let mut st = s.borrow_mut();
        let sv = st.saved_post;
        st.cur.cursors = sv.cursors;
        st.cur.curbuf_bytes = sv.curbuf_bytes;
        st.cur.blob_hits = sv.blob_hits;
        st.cur.blobs = sv.blobs;
        st.cur.blob_bytes = sv.blob_bytes;
        st.cur.metadata_bytes = sv.metadata_bytes;
        st.cur.metadata_groups = sv.metadata_groups;
        st.cur.metadata_windows = sv.metadata_windows;
        st.cur.resident_groups = sv.resident_groups;
        st.cur.stream_groups = sv.stream_groups;
        st.cur.stream_cursor_bytes = sv.stream_cursor_bytes;
        st.cur.block_tf = sv.block_tf;
        st.cur.group_tf = sv.group_tf;
        st.cur.tf_decoded_postings = sv.tf_decoded_postings;
        st.cur.pos_ckpt_bytes = sv.pos_ckpt_bytes;
        st.cur.stream_docs = sv.stream_docs;
        st.cur.rank_streams = sv.rank_streams;
    });
}

#[inline]
pub(crate) unsafe extern "C" fn r3_pos_on_ckpt_bytes(n: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().cur.pos_ckpt_bytes += n);
    #[cfg(not(feature = "testing"))]
    let _ = n;
}

#[inline]
pub(crate) unsafe fn r3_seg_note_stream_docs(ndocs: u32) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().cur.stream_docs += u64::from(ndocs));
    #[cfg(not(feature = "testing"))]
    let _ = ndocs;
}

#[inline]
pub(crate) unsafe fn r3_eval_prefix_stat(kind: c_int, val: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| {
        let st = &mut s.borrow_mut().cur;
        match kind {
            0 => st.prefix_passes += val,
            1 => st.prefix_dict_scans += val,
            2 => st.prefix_windows += val,
            3 => st.prefix_direct += val,
            4 => st.prefix_peak = st.prefix_peak.max(val),
            _ => {}
        }
    });
    #[cfg(not(feature = "testing"))]
    let _ = (kind, val);
}

#[inline]
pub(crate) unsafe fn r3_eval_tail_stat(kind: c_int) {
    #[cfg(feature = "testing")]
    STATS.with(|s| {
        let st = &mut s.borrow_mut().cur;
        match kind {
            0 => st.tail_direct += 1,
            1 => st.tail_unioned += 1,
            2 => st.tail_trimmed += 1,
            _ => {}
        }
    });
    #[cfg(not(feature = "testing"))]
    let _ = kind;
}

#[inline]
pub(crate) unsafe fn r3_rank_stat_inc(kind: c_int, delta: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| {
        let st = &mut s.borrow_mut().cur;
        let slot: Option<&mut u64> = match kind {
            0 => Some(&mut st.inverted_segs),
            1 => Some(&mut st.bridge_docmap_skips),
            2 => Some(&mut st.tail_settled),
            3 => Some(&mut st.tail_widened),
            7 => Some(&mut st.zone_drops),
            8 => Some(&mut st.floor_searches),
            9 => Some(&mut st.bmw_window_skips),
            10 => Some(&mut st.bmw_unit_skips),
            11 => Some(&mut st.bmw_kid_skips),
            _ => None,
        };
        if let Some(p) = slot {
            *p += delta;
        }
    });
    #[cfg(not(feature = "testing"))]
    let _ = (kind, delta);
}

#[inline]
pub(crate) unsafe fn r3_rank_note_stream() {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().cur.rank_streams += 1);
}

#[inline]
pub(crate) unsafe fn r3_host_merge_work(kind: c_int, delta: i64) {
    #[cfg(feature = "testing")]
    update_merge_work(|m| match kind {
        0 => m.visits += delta,
        1 => m.additions += delta,
        2 => m.orderings += delta,
        3 => m.comparisons += delta,
        4 => m.removals += delta,
        _ => {}
    });
    #[cfg(not(feature = "testing"))]
    let _ = (kind, delta);
}
