use sift_bm25::dispatch_stats::Bm25StatsStore;
use sift_bm25::wbuf_open_table::{
    WBUF_OPEN_SLOTS, WbufOpenSlot, decode_wbuf_summary, init_open_slots, wbuf_open_add_with,
    wbuf_open_clear_with, wbuf_open_tag, wbuf_open_totals_with,
};

#[test]
fn dispatch_stats_push_pop_and_reset() {
    let mut st = Bm25StatsStore::default();
    st.record_dict_stat(0, 3);
    st.record_post_stat(6, 5);
    st.push_post_stats();
    st.record_post_stat(6, 10);
    assert_eq!(st.cur.metadata_groups, 15);
    st.pop_post_stats();
    assert_eq!(st.cur.metadata_groups, 5);
    let snap = st.snapshot_read(true);
    assert_eq!(snap.dict_probes, 3);
    assert_eq!(st.cur.dict_probes, 0);
}

#[test]
fn wbuf_open_table_lifecycle() {
    let slots: Vec<WbufOpenSlot> = (0..WBUF_OPEN_SLOTS)
        .map(|_| WbufOpenSlot::default())
        .collect();
    init_open_slots(|i| &slots[i]);
    let tag = wbuf_open_tag(1, 2, 3, 42);
    assert_eq!(tag & 1, 0);
    wbuf_open_add_with(tag, 5, 100, |i| &slots[i & (WBUF_OPEN_SLOTS - 1)]);
    wbuf_open_add_with(tag, 3, 60, |i| &slots[i & (WBUF_OPEN_SLOTS - 1)]);
    assert_eq!(
        wbuf_open_totals_with(tag, |i| &slots[i & (WBUF_OPEN_SLOTS - 1)]),
        Some((8, 160))
    );
    wbuf_open_clear_with(tag, |i| &slots[i & (WBUF_OPEN_SLOTS - 1)]);
    assert_eq!(
        wbuf_open_totals_with(tag, |i| &slots[i & (WBUF_OPEN_SLOTS - 1)]),
        None
    );

    let mut page = vec![0u8; 160];
    page[104..108].copy_from_slice(&0x5742_534Du32.to_le_bytes());
    page[108..112].copy_from_slice(&1u32.to_le_bytes());
    page[112..120].copy_from_slice(&9u64.to_le_bytes());
    page[120..128].copy_from_slice(&200u64.to_le_bytes());
    let sum = decode_wbuf_summary(&page, 104, 0x5742_534D);
    assert!(sum.is_some_and(|s| s.ndocs == 9 && s.sum_dl == 200 && s.flags == 1));
}
