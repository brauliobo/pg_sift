use core::ffi::c_int;
#[cfg(feature = "testing")]
use std::cell::RefCell;

#[cfg(feature = "testing")]
use sift_bm25::dispatch_stats::Bm25StatsStore;
#[cfg(all(feature = "testing", feature = "host-pg"))]
pub(crate) use sift_bm25::dispatch_stats::{Bm25MergeWorkStats, Bm25ReadStats};

#[cfg(feature = "testing")]
thread_local! {
    static STATS: RefCell<Bm25StatsStore> = RefCell::new(Bm25StatsStore::default());
}

#[cfg(all(feature = "testing", feature = "host-pg"))]
pub(crate) fn snapshot_read_stats(reset: bool) -> Bm25ReadStats {
    STATS.with(|s| s.borrow_mut().snapshot_read(reset))
}

#[cfg(all(feature = "testing", feature = "host-pg"))]
pub(crate) fn snapshot_merge_work(reset: bool) -> Bm25MergeWorkStats {
    STATS.with(|s| s.borrow_mut().snapshot_merge(reset))
}

#[cfg(all(feature = "testing", feature = "host-pg"))]
pub(crate) fn update_merge_work(f: impl FnOnce(&mut Bm25MergeWorkStats)) {
    STATS.with(|s| f(&mut s.borrow_mut().merge));
}

#[inline]
pub(crate) fn pg_dict_stat(kind: c_int, val: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().record_dict_stat(kind, val));
    #[cfg(not(feature = "testing"))]
    let _ = (kind, val);
}

#[inline]
pub(crate) fn pg_post_stat(kind: c_int, val: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().record_post_stat(kind, val));
    #[cfg(not(feature = "testing"))]
    let _ = (kind, val);
}

#[inline]
pub(crate) fn pg_post_stats_push() {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().push_post_stats());
}

#[inline]
pub(crate) fn pg_post_stats_pop() {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().pop_post_stats());
}

#[inline]
pub(crate) fn pos_on_ckpt_bytes(n: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().cur.pos_ckpt_bytes += n);
    #[cfg(not(feature = "testing"))]
    let _ = n;
}

#[inline]
pub(crate) fn seg_note_stream_docs(ndocs: u32) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().cur.stream_docs += u64::from(ndocs));
    #[cfg(not(feature = "testing"))]
    let _ = ndocs;
}

#[inline]
pub(crate) fn eval_prefix_stat(kind: c_int, val: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().record_prefix_stat(kind, val));
    #[cfg(not(feature = "testing"))]
    let _ = (kind, val);
}

#[inline]
pub(crate) fn eval_tail_stat(kind: c_int) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().record_tail_stat(kind));
    #[cfg(not(feature = "testing"))]
    let _ = kind;
}

#[inline]
pub(crate) fn rank_stat_inc(kind: c_int, delta: u64) {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().record_rank_stat(kind, delta));
    #[cfg(not(feature = "testing"))]
    let _ = (kind, delta);
}

#[inline]
pub(crate) fn rank_note_stream() {
    #[cfg(feature = "testing")]
    STATS.with(|s| s.borrow_mut().cur.rank_streams += 1);
}
