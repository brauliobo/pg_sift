#[cfg(feature = "host-pg")]
use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};

host_group! { f2: F2Host {
    #[cfg(feature = "host-pg")]
    raw_c sift_f2_str_verdict(
        p: *const crate::host::types::SiftColPred,
        s: *const c_char,
        len: u32
    ) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_f2_icontains_utf8(
        collid: u32,
        nd: *const crate::host::types::CSiftLikeNeedle,
        s: *const c_char,
        len: u32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_f2_str_pred(
        p: *const crate::host::types::SiftColPred,
        s: *const c_char,
        len: u32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_preagg_buckets_parse(
        opt: *const c_char,
        schema: *const crate::host::types::SiftColSchema,
        strict: bool,
        decl: *mut crate::host::types::SiftPreaggDecl
    ) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw_c sift_preagg_decl_parse(
        opt: *const c_char,
        schema: *const crate::host::types::SiftColSchema,
        strict: bool,
        decl: *mut crate::host::types::SiftPreaggDecl,
        off: *mut bool
    ) -> *const c_char;
    #[cfg(feature = "host-pg")]
    safe_c sift_rs_f2b_btree_memo_get(index_oid: u32, rel_oid: u32, member: i16, key: i16) -> u32;
    #[cfg(feature = "host-pg")]
    safe sift_rs_f2b_btree_memo_put(
        slot: u32,
        index_oid: u32,
        index_hash: u32,
        btree_hash: u32,
        rel_oid: u32,
        member: i16,
        key: i16,
        btree_oid: u32
    );
    #[cfg(feature = "host-pg")]
    safe_c sift_rs_f2b_find_dup_hop(
        r0: u32,
        a0: i16,
        b0: i16,
        r1: u32,
        a1: i16,
        b1: i16,
        r2: u32,
        a2: i16,
        b2: i16
    ) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_rs_f2b_select_pair_btree(
        cands: *const crate::host::types::CPairBtreeCand,
        n: u32,
        want_named: bool,
        oid_out: *mut u32
    ) -> i32;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_f2b_group_journals_by_heap(
        joids: *const u32,
        heaps: *const u32,
        n: u32,
        sorted_joids_out: *mut u32,
        group_heaps_out: *mut u32,
        group_starts_out: *mut u32
    ) -> u32;
    #[cfg(feature = "host-pg")]
    raw sift_rs_f2b_journal_floor_changed(
        stored: *const u64,
        nstored: u32,
        live: *const u64,
        nlive: u32
    ) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_f2b_journal_merge_two_path(
        k0_keys: *const i64,
        k0_kept: *const bool,
        k0_added: *const bool,
        k0_n: u32,
        k2_keys: *const i64,
        k2_kept: *const bool,
        k2_added: *const bool,
        k2_n: u32,
        grouped: *const i64,
        ngrouped: u32,
        cap: u32,
        via_added: bool,
        overflow_out: *mut bool,
        keys_out: *mut *mut i64,
        kept_out: *mut *mut bool,
        added_out: *mut *mut bool,
        n_out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_f2b_journal_order_start(
        rel_oids: *const u32,
        jidx_oids: *const u32,
        n: u32,
        out_idx: *mut u32,
        out_n: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_f2b_managed_journal_comment(comment: *const c_char) -> bool;
    #[cfg(feature = "host-pg")]
    safe_c sift_rs_f2b_pending_journal_clear();
    #[cfg(feature = "host-pg")]
    safe_c sift_rs_f2b_pending_journal_has(index_oid: u32) -> bool;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_f2b_pending_journal_list(
        oids_out: *mut *mut u32,
        n_out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
} }
