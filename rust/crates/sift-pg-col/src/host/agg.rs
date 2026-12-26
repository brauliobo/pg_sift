use core::ffi::c_char;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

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
    safe sift_rs_col_att_arr_mode(array_lengths_opt: i32, kshred: i32, keeps_image: bool) -> i32;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_bpchar_pad_spaces(typmod: i32, mb_len: i32) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_bpchar_trimmed_len(s: *const c_char, len: i32) -> i32;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_chain_root_hit(
        roots_read: bool,
        memo_rel: u32,
        rel: u32,
        memo_relnum: u32,
        relnum: u32,
        memo_blk: u32,
        blk: u32,
        memo_cid: u32,
        cid: u32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_conn_cand_wants_major(
        auto_or_off: bool,
        f2_uninspected_ok: bool,
        rk: *const c_char,
        covers_key_col: bool,
        tracks_key: bool
    ) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_conn_parent_err(
        fk_found_and_indexed: bool,
        fk_is_int: bool,
        is_self_ref: bool,
        parent_is_plain_heap: bool,
        parent_key_found: bool
    ) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_conn_rk_auto_or_off(rk: *const c_char) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_eval_att_leaves(
        is_json: bool,
        k: i32,
        infer_paths: bool,
        paths_unresolved: bool,
        cur_n: i32,
        max_leaves: i32,
        has_droppable_present: bool,
        final_k_out: *mut i32,
        paths_pending_out: *mut bool,
        dropped_out: *mut bool
    ) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_is_scope_journal(rk: *const c_char, conn: *const c_char) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_key_cut_auto(
        key_cut_off: i32,
        ko_key_off: i32,
        key_cut_str: *const c_char
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_key_order_auto(opt: *const c_char) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_key_order_auto_pending(opt: *const c_char) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_paths_unresolved(opt: *const c_char) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_rekey_matches_any(h0: u32, h1: u32, h2: u32, stored: u32) -> bool;
    #[cfg(feature = "host-pg")]
    safe sift_rs_col_sql_resolve_major(
        is_derived: bool,
        index_major: u16,
        table_major: u16,
        f1_major: u16,
        f2_major: u16
    ) -> u16;
    #[cfg(feature = "host-pg")]
    raw sift_rs_col_track_ctid(tracks_addresses: bool, rk: *const c_char) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_index_quarantined(index: *mut c_void) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_quarantine_skips(index: *mut c_void, kind: u32) -> bool;
    #[cfg(feature = "host-pg")]
    safe_c sift_keymap_same_kind(a: u32, b: u32) -> bool;
    #[cfg(feature = "host-pg")]
    safe_c sift_keymap_type(typid: u32) -> bool;
    #[cfg(feature = "host-pg")]
    safe_c sift_scope_word_type(typid: u32) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_scope_hop_attrs(
        hop: i32,
        a: i16,
        b: i16,
        member_out: *mut i16,
        scope_key_out: *mut i16
    );
    #[cfg(feature = "host-pg")]
    safe sift_rs_scope_journal_rank(tag_att: i16, scope_key_att: i16) -> i32;
    #[cfg(feature = "host-pg")]
    raw_c sift_member_hash(typid: u32, d: usize) -> u64;
    raw_c sift_rs_scope_parse(
        text: *const c_char,
        out: *mut *mut crate::host::types::agg::SiftRsScopeParsed,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    raw_c sift_rs_scope_parsed_col(
        p: *const crate::host::types::agg::SiftRsScopeParsed,
        spec_idx: i32,
        col_idx: u32
    ) -> *const c_char;
    raw_c sift_rs_scope_parsed_drop(p: *mut c_void);
    raw_c sift_rs_scope_parsed_get(
        p: *const crate::host::types::agg::SiftRsScopeParsed,
        idx: i32,
        out: *mut crate::host::types::agg::SiftRsScopeSpecView
    ) -> bool;
    raw_c sift_rs_scope_parsed_len(p: *const crate::host::types::agg::SiftRsScopeParsed) -> i32;
} }
