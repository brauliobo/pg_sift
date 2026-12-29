use sift_pg_agg_exec::host::F2Hooks;
pub const F2: F2Hooks = F2Hooks {
    #[cfg(feature = "host-pg")]
    sift_agg_pgexpr_item: crate::f2::agg::map::kmap::sift_agg_pgexpr_item,
    #[cfg(feature = "host-pg")]
    sift_pg_map_single_key_bridge_spec:
        crate::f2::agg::map::contract::sift_pg_map_single_key_bridge_spec,
    #[cfg(feature = "host-pg")]
    two_plan_sift_agg_genkeys_is: crate::f2::scope::unnest::two_plan::sift_agg_genkeys_is,
    #[cfg(feature = "host-pg")]
    sift_two_stream_explain: crate::f2::scope::unnest::two::stream_cb::sift_two_stream_explain,
    #[cfg(feature = "host-pg")]
    sift_pin_slot_filter_a: crate::f2::storage::root::scan::pin_slot::sift_pin_slot_filter_a,
    #[cfg(feature = "host-pg")]
    sift_pin_slot_view_a: |sl, a, err, memo, leaf, codes, rows, nrows, out| unsafe {
        crate::f2::storage::root::scan::pin_slot::sift_pin_slot_view_a(
            crate::f2::storage::root::scan::pin_slot::SiftPinSlotViewAArgs {
                sl,
                a,
                err,
                memo,
                leaf,
                codes,
                rows,
                nrows,
                out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_pin_win_end: |a0| unsafe {
        crate::f2::storage::root::scan::pin_slot::sift_pin_win_end(a0.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_pin_win_replay: |a0, a1| unsafe {
        crate::f2::storage::root::scan::pin_slot::sift_pin_win_replay(a0.cast(), a1)
    },
    #[cfg(feature = "host-pg")]
    sift_pin_win_tid: crate::f2::storage::root::scan::pin_slot::sift_pin_win_tid,
    #[cfg(feature = "host-pg")]
    sift_pin_memo_new: crate::f2::storage::root::scan::pin_win::sift_pin_memo_new,
    #[cfg(feature = "host-pg")]
    sift_pin_slot_job: crate::f2::storage::root::scan::pin_win::sift_pin_slot_job,
    #[cfg(feature = "host-pg")]
    sift_pin_slot_nrows: crate::f2::storage::root::scan::pin_win::sift_pin_slot_nrows,
    #[cfg(feature = "host-pg")]
    sift_pin_win_feed: |a0, a1, a2| unsafe {
        crate::f2::storage::root::scan::pin_win::sift_pin_win_feed(a0.cast(), a1, a2)
    },
    #[cfg(feature = "host-pg")]
    sift_pin_win_items: crate::f2::storage::root::scan::pin_win::sift_pin_win_items,
    #[cfg(feature = "host-pg")]
    sift_pin_win_job_zone: crate::f2::storage::root::scan::pin_win::sift_pin_win_job_zone,
    #[cfg(feature = "host-pg")]
    sift_pin_win_new: |a0, a1, a2, a3, a4, a5, a6| unsafe {
        crate::f2::storage::root::scan::pin_win::sift_pin_win_new(a0, a1, a2, a3, a4, a5, a6).cast()
    },
    #[cfg(feature = "host-pg")]
    sift_pin_win_refused: crate::f2::storage::root::scan::pin_win::sift_pin_win_refused,
    #[cfg(feature = "host-pg")]
    sift_pin_win_release: |a0, a1| unsafe {
        crate::f2::storage::root::scan::pin_win::sift_pin_win_release(a0.cast(), a1)
    },
    #[cfg(feature = "host-pg")]
    sift_pin_win_rows: crate::f2::storage::root::scan::pin_win::sift_pin_win_rows,
    #[cfg(feature = "host-pg")]
    sift_pin_win_serial_head: crate::f2::storage::root::scan::pin_win::sift_pin_win_serial_head,
    #[cfg(feature = "host-pg")]
    sift_pin_win_slot: crate::f2::storage::root::scan::pin_win::sift_pin_win_slot,
    #[cfg(feature = "host-pg")]
    sift_pin_win_track_zone: crate::f2::storage::root::scan::pin_win::sift_pin_win_track_zone,
    #[cfg(feature = "host-pg")]
    sift_pin_win_zone_range: crate::f2::storage::root::scan::pin_win::sift_pin_win_zone_range,
};
