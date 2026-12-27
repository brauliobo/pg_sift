#[cfg(feature = "host-pg")]
pub use crate::am::orchestration::{
    sift_rs_col_att_arr_mode, sift_rs_col_bpchar_pad_spaces, sift_rs_col_bpchar_trimmed_len,
    sift_rs_col_chain_root_hit, sift_rs_col_conn_cand_wants_major, sift_rs_col_conn_parent_err,
    sift_rs_col_conn_rk_auto_or_off, sift_rs_col_eval_att_leaves, sift_rs_col_is_scope_journal,
    sift_rs_col_key_cut_auto, sift_rs_col_key_order_auto, sift_rs_col_key_order_auto_pending,
    sift_rs_col_paths_unresolved, sift_rs_col_rekey_matches_any, sift_rs_col_sql_resolve_major,
    sift_rs_col_track_ctid,
};
#[cfg(feature = "host-pg")]
pub use crate::scope::journal_guard::{sift_rs_scope_hop_attrs, sift_rs_scope_journal_rank};
pub use crate::scope_options::{
    sift_rs_scope_parse, sift_rs_scope_parsed_col, sift_rs_scope_parsed_drop,
    sift_rs_scope_parsed_get, sift_rs_scope_parsed_len,
};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
pub use sift_scope_plan::agg2_keys::{
    keymap_same_kind as sift_keymap_same_kind, keymap_type as sift_keymap_type,
    scope_word_type as sift_scope_word_type,
};

host_group! { agg: AggHost {
    #[cfg(feature = "host-pg")]
    raw_c sift_pf_batch(
        plan: *mut crate::host::types::agg::CSiftPfPlan,
        max: u32,
        pages: *mut u64
    ) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_pf_free(plan: *mut crate::host::types::agg::CSiftPfPlan);
    #[cfg(feature = "host-pg")]
    raw_c sift_pf_plan(
        range: unsafe extern "C" fn(*mut c_void, u32, *mut u64, *mut u32) -> bool,
        ctx: *mut c_void,
        section_off: u64,
        page_payload: u32,
        spans: *const [u32; 2],
        nspans: i32
    ) -> *mut crate::host::types::agg::CSiftPfPlan;
    raw_c sift_gpu_dead_count(mask: *const u64) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_gpu_blob_unwrap(
        blob: *const u8,
        blen: u32,
        out: *mut c_void,
        why: *mut *const c_char
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_index_quarantined(index: *mut sift_abi::HostRel) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_quarantine_skips(index: *mut sift_abi::HostRel, kind: u32) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_member_hash(typid: u32, d: usize) -> u64;
} }
