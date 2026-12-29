#[cfg(feature = "host-pg")]
use sift_abi::handles::{SiftArena, SiftErr, SiftPinSlot, SiftPinWin, SiftStrMemo};
crate::agg_exec_hooks! {
    f2: F2Hooks;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_pgexpr_item(s: *const crate::abi::spec::CSiftAggSpec, d: *const crate::vexpr::expr_str::CSiftAggDerive, out: *mut crate::shared::f2::preagg::CSiftAggPgItem);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_pg_map_single_key_bridge_spec(spec: *const crate::abi::spec::CSiftAggSpec, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel) -> *const crate::abi::spec::CSiftAggSpec;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn two_plan_sift_agg_genkeys_is(codes: *const sift_abi::handles::SiftAggGenKeys, k: core::ffi::c_int) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_two_stream_explain(arms: i32, batches: u64, es: *mut sift_abi::PgExplainState);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_slot_view_a(sl: *const core::ffi::c_void, a: *mut core::ffi::c_void, err: *mut core::ffi::c_void, memo: *const core::ffi::c_void, leaf: core::ffi::c_int, codes: bool, rows: *const u16, nrows: core::ffi::c_int, out: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_pin_slot_filter_a(sl: *const SiftPinSlot, a: *mut SiftArena, err: *mut SiftErr, memo: *mut SiftStrMemo, active: *mut u64, nactive: *mut u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_pin_win_end(w: *mut SiftPinWin);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_pin_win_replay(w: *mut core::ffi::c_void, jobno: u32);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_win_tid(w: *mut core::ffi::c_void, jobno: u32, row: u32) -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_pin_memo_new(a: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_slot_job(sl: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_slot_nrows(sl: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_pin_win_items(w: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_win_job_zone(w: *const core::ffi::c_void, job: u32, min: *mut i64, max: *mut i64, has_null: *mut bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_pin_win_refused(w: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_win_rows(w: *const core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_win_serial_head(w: *mut core::ffi::c_void, n: u32);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_pin_win_feed(w: *mut SiftPinWin, item: u32, jobno: u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_pin_win_new(rel: *mut sift_abi::HostRel, snap: *mut sift_abi::HostSnap, leaves: *const core::ffi::c_int, nleaves: core::ffi::c_int, nslots: u32, part_ok: *const core::ffi::c_void, part_arg: *mut core::ffi::c_void) -> *mut SiftPinWin;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_pin_win_release(_w: *mut SiftPinWin, _item: u32);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_pin_win_slot(w: *const core::ffi::c_void, item: u32) -> *const core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_win_track_zone(w: *mut core::ffi::c_void, leaf: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_pin_win_zone_range(w: *const core::ffi::c_void, min: *mut i64, max: *mut i64) -> bool;
}
