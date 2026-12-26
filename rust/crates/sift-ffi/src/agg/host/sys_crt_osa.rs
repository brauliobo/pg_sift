//! `sift-ffi` targets of the aggregate planner's host table: sys crt osa.

use sift_pg_agg_plan::hooks::SysCrtOsaHooks;

pub const SYS_CRT_OSA: SysCrtOsaHooks = SysCrtOsaHooks {
    osa_mode_canonical_f8: crate::sys::crt::osa_order::osa_mode_canonical_f8,
    osa_mode_count_run: crate::sys::crt::osa_order::osa_mode_count_run,
    osa_mode_countable: crate::sys::crt::osa_order::osa_mode_countable,
    osa_mode_drop_inner: crate::sys::crt::osa_order::osa_mode_drop_inner,
    osa_mode_finish_run: crate::sys::crt::osa_order::osa_mode_finish_run,
    osa_mode_new_inner: crate::sys::crt::osa_order::osa_mode_new_inner,
    osa_mode_spill_run: crate::sys::crt::osa_order::osa_mode_spill_run,
    osa_ship_drop_inner: crate::sys::crt::osa_order::osa_ship_drop_inner,
    osa_ship_new_inner: crate::sys::crt::osa_order::osa_ship_new_inner,
    osa_ship_note_pair_inner: crate::sys::crt::osa_order::osa_ship_note_pair_inner,
    osa_ship_pos_get_inner: crate::sys::crt::osa_order::osa_ship_pos_get_inner,
    osa_ship_pos_set_inner: crate::sys::crt::osa_order::osa_ship_pos_set_inner,
    osa_ship_take_hdr_inner: crate::sys::crt::osa_order::osa_ship_take_hdr_inner,
};
