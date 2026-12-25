//! External C `sift_*` / `group_*` / `agg_*` `extern "C"` declarations.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::HostMemCtx;

use super::abi::{
    CSiftAggParDsmHdr, CSiftAggParShape, CSiftAggRelSource, CSiftAggScanSrc, CSiftAggTopNSpec,
    CSiftMorselQueue, CSiftSpoolArena, CSiftSpoolRef, CSiftStoreOps, CSiftTopNWinRow,
    CSiftTournOps, CSiftTournSpec,
};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::agg1_exec_ffi::group_fast::CSiftInlineKey16;
use crate::agg1_exec_ffi::group_rec::{CSiftAggAccIn, CSiftAggStrIn};
use crate::agg1_exec_ffi::{CAggAcc, CSiftHugeBytes};
use crate::flip5_agg_exec::par_group_key::CSiftParGroupRow;
use crate::flip5_agg_exec::par_tseries::{CSiftErr, CSiftParGroupBatch};
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggSpec};
use crate::r3_aex_ffi::group_abi::{CAggSet, CSiftAggGroup, CSiftBytes, CSiftRadixShape};
use crate::r3_aex_ffi::win_partsort::CSiftAggSource;
use crate::r3_aex_ffi::window_abi::{CSiftWinVal, CSiftWindowSpec};

pub(crate) use crate::core_runtime::spool_ffi::{
    sift_spool_arena_size, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_seek,
    sift_spool_write,
};

#[inline]
pub(crate) unsafe fn sift_spool_arena_init(ar: *mut CSiftSpoolArena, budget: usize) {
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_arena_init`.
    unsafe { crate::core_runtime::spool_ffi::sift_spool_arena_init(ar.cast(), budget) };
}

#[inline]
pub(crate) unsafe fn sift_spool_shared(
    ar: *mut CSiftSpoolArena,
    fs: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_shared`.
    unsafe { crate::core_runtime::spool_ffi::sift_spool_shared(ar.cast(), fs, name) }
}

#[inline]
pub(crate) unsafe fn sift_spool_open(
    ar: *mut CSiftSpoolArena,
    fs: *mut c_void,
    name: *const c_char,
    r: CSiftSpoolRef,
) -> *mut c_void {
    let rf = crate::core_runtime::spool_ffi::CSiftSpoolRef {
        len: r.len,
        mem: r.mem,
        first: r.first,
    };
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_open`.
    unsafe { crate::core_runtime::spool_ffi::sift_spool_open(ar.cast(), fs, name, rf) }
}

#[inline]
pub(crate) unsafe fn sift_spool_export(sp: *mut c_void) -> CSiftSpoolRef {
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_export`.
    let rf = unsafe { crate::core_runtime::spool_ffi::sift_spool_export(sp) };
    CSiftSpoolRef {
        len: rf.len,
        mem: rf.mem,
        first: rf.first,
    }
}

#[inline]
pub(crate) unsafe fn sift_spool_delete(
    ar: *mut CSiftSpoolArena,
    fs: *mut c_void,
    name: *const c_char,
    r: CSiftSpoolRef,
) {
    let rf = crate::core_runtime::spool_ffi::CSiftSpoolRef {
        len: r.len,
        mem: r.mem,
        first: r.first,
    };
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_delete`.
    unsafe { crate::core_runtime::spool_ffi::sift_spool_delete(ar.cast(), fs, name, rf) };
}

unsafe extern "C" {
    /* ---- External C sift_* / group_* / agg_* functions (NOT in sift-ffi) ---- */
    pub(crate) fn sift_mem_allocset_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
    ) -> *mut HostMemCtx;
    pub(crate) fn sift_mem_allocset_exact_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
    ) -> *mut HostMemCtx;
    pub(crate) fn sift_mem_commit(grant: *mut c_void, cx: *mut HostMemCtx, bytes: usize);
    pub(crate) fn sift_struct_epoch_hold(rel: *mut c_void, cx: *mut HostMemCtx) -> bool;
    pub(crate) fn sift_parallel_check_build();
    pub(crate) fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const CSiftStoreOps;
    pub(crate) fn sift_store_ops_require(relid: u32, is_table: bool) -> *const CSiftStoreOps;
    pub(crate) fn sift_store_order_ops(
        relid: u32,
        is_table: bool,
    ) -> *const super::abi::CSiftOrderOps;
    pub(crate) fn sift_agg_group_methods() -> *const c_void;
    pub(crate) fn sift_explain_resource(es: *mut c_void, id: c_int);
    pub(crate) fn sift_progress_explain(es: *mut c_void, phase: c_int, row: *const c_void);
    #[cfg(feature = "testing")]
    pub(crate) fn sift_agg_test_checkpoint(r: *const super::abi::CSiftAggParRun, handoff: bool);
    #[cfg(feature = "testing")]
    pub(crate) fn sift_agg_test_item_gate();
    #[cfg(feature = "testing")]
    pub(crate) fn sift_agg_test_wait();
    pub(crate) fn sift_morsel_init(
        q: *mut CSiftMorselQueue,
        n_parts: u32,
        granules: *const u32,
        n_participants: u32,
    );
    pub(crate) fn sift_par_run(
        cfg: *const super::abi::CSiftParCfg,
        ops: *const crate::agg1_exec_ffi::par_rows::CSiftParOps,
        ctx: *mut c_void,
        ar: *mut crate::agg1_exec_ffi::abi::CSiftParArenas,
        index: *mut c_void,
    ) -> bool;
    pub(crate) fn sift_par_arenas_create(
        cx: *mut HostMemCtx,
        nt: u32,
        scratch: usize,
        state: usize,
        work: usize,
    ) -> *mut crate::agg1_exec_ffi::abi::CSiftParArenas;
    pub(crate) fn sift_pin_win_new(
        idx: *mut c_void,
        snap: *mut c_void,
        leaves: *const c_int,
        nleaves: c_int,
        slots: u32,
        ok: *const c_void,
        parg: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_pin_win_items(w: *const c_void) -> u32;
    pub(crate) fn sift_pin_win_rows(w: *const c_void) -> u64;
    pub(crate) fn sift_pin_win_refused(w: *const c_void) -> u32;
    pub(crate) fn sift_pin_win_slot(w: *const c_void, i: u32) -> *const c_void;
    pub(crate) fn sift_pin_win_feed(w: *mut c_void, slot: u32, job: u32) -> bool;
    pub(crate) fn sift_pin_win_release(w: *mut c_void, slot: u32);
    pub(crate) fn sift_pin_win_replay(w: *mut c_void, job: u32);
    pub(crate) fn sift_pin_win_end(w: *mut c_void);
    pub(crate) fn sift_pin_slot_nrows(sl: *const c_void) -> u32;
    pub(crate) fn sift_par_words_new(
        cx: *mut HostMemCtx,
        sh: *const crate::agg1_exec_ffi::par_wordsink::CSiftParWordShape,
        cap: u32,
    ) -> *mut c_void;
    pub(crate) fn sift_par_words_reset(w: *mut c_void);
    pub(crate) fn sift_par_words_refused(w: *const c_void, err: *mut CSiftErr) -> bool;
    pub(crate) fn sift_par_words_out(w: *const c_void, out: *mut CSiftParGroupBatch);
    pub(crate) fn sift_par_words_sink(
        arg: *mut c_void,
        bs: *const CSiftBatchSel,
        kv: *const *mut CSiftVec,
        av: *const *mut CSiftVec,
    );
    pub(crate) fn sift_agg_pipe_clone(
        cx: *mut HostMemCtx,
        pipe: *const c_void,
        sink: unsafe extern "C" fn(
            *mut c_void,
            *const CSiftBatchSel,
            *const *mut CSiftVec,
            *const *mut CSiftVec,
        ),
        arg: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_pipe_run(
        pipe: *mut c_void,
        fact: *const *mut CSiftVec,
        bs: *const CSiftBatchSel,
    );
    pub(crate) fn sift_un_pairs_new(
        cx: *mut HostMemCtx,
        pipe: *mut c_void,
        ncols: c_int,
        nel: c_int,
        eused: u32,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_gsink_new(
        cx: *mut HostMemCtx,
        gs: *const crate::flip5_agg_exec::par_group_key::CSiftParGroupSpec,
        nt: c_int,
        bytes: usize,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_gsink_emit(sink: *mut c_void, w: c_int, row: *const CSiftParGroupRow);
    pub(crate) fn sift_agg_gsink_full(sink: *const c_void) -> bool;
    pub(crate) fn sift_agg_gsink_records(sink: *const c_void) -> u64;
    pub(crate) fn sift_agg_gsink_drain(
        sink: *mut c_void,
        fold: Option<unsafe extern "C" fn(*mut c_void, *const CSiftParGroupRow)>,
        arg: *mut c_void,
    );
    pub(crate) fn sift_text_qual_of(
        cl: *const c_void,
        relid: u32,
        out: *mut c_void,
        v_out: *mut *const c_void,
    ) -> bool;
    pub(crate) fn sift_text_qual_holds(q: *const c_void, p: *const u8, len: u32) -> bool;
    pub(crate) fn sift_dkey_i64(b: *mut CSiftBytes, v: i64);
    pub(crate) fn sift_du64_create(cx: *mut HostMemCtx, budget: u64) -> *mut c_void;
    pub(crate) fn sift_du64_add(s: *mut c_void, vals: *const u64, n: u32) -> u32;
    pub(crate) fn sift_du64_each(
        s: *const c_void,
        fn_cb: unsafe extern "C" fn(*mut c_void, u64),
        arg: *mut c_void,
    );
    pub(crate) fn sift_du64_free(s: *mut c_void);
    pub(crate) fn sift_du64_count(s: *const c_void) -> u64;
    pub(crate) fn sift_du64_bytes_after(s: *const c_void, n: u32) -> u64;
    pub(crate) fn sift_du64g_create(cx: *mut HostMemCtx, budget: u64) -> *mut c_void;
    pub(crate) fn sift_du64g_add_batch(
        s: *mut c_void,
        gid: *const u32,
        val: *const u64,
        n: u32,
    ) -> u32;
    pub(crate) fn sift_dist_new() -> *mut c_void;
    pub(crate) fn sift_dist_add(s: *mut c_void, v: u64) -> bool;
    pub(crate) fn sift_rec_flush_ht(
        ht: *mut CSiftSaltedHT,
        sh: *const CSiftRadixShape,
        rb: *mut super::abi::CSiftRecBuf,
        put: unsafe extern "C" fn(*mut c_void, u64, *const u8, u32),
        arg: *mut c_void,
    );
    pub(crate) fn sift_ht_upsert(
        ht: *mut CSiftSaltedHT,
        h: u64,
        k: *const CSiftInlineKey16,
        f: *mut bool,
    ) -> *mut CSiftAggSlot64;
    pub(crate) fn sift_ht_upsert_wide(
        ht: *mut CSiftSaltedHT,
        h: u64,
        k: *const c_void,
        len: u32,
        nl: u64,
        f: *mut bool,
    ) -> *mut CSiftAggSlot64;
    pub(crate) fn sift_ht_upsert_batch(
        ht: *mut CSiftSaltedHT,
        h: *const u64,
        k: *const CSiftInlineKey16,
        n: u32,
        out: *mut *mut CSiftAggSlot64,
    ) -> u32;
    pub(crate) fn sift_ht_presize(ht: *mut CSiftSaltedHT, cap: u32);
    pub(crate) fn sift_ht_shrink_to(ht: *mut CSiftSaltedHT, min_slots: u32);
    pub(crate) fn sift_agg_group_new_within(
        sp: *const CSiftAggSpec,
        cx: *mut HostMemCtx,
        desc: *mut c_void,
        bgt: u64,
    ) -> *mut CSiftAggGroup;
    pub(crate) fn sift_agg_group_free(g: *mut CSiftAggGroup);
    pub(crate) fn sift_agg_group_update(
        g: *mut CSiftAggGroup,
        bs: *const CSiftBatchSel,
        kv: *const *mut CSiftVec,
        av: *const *mut CSiftVec,
    );
    pub(crate) fn sift_agg_group_finish(g: *mut CSiftAggGroup);
    pub(crate) fn sift_agg_group_next(g: *mut CSiftAggGroup, v: *mut u64, nl: *mut bool) -> bool;
    pub(crate) fn sift_agg_group_fold_rec(
        g: *mut CSiftAggGroup,
        key: *const i64,
        str_in: *const CSiftAggStrIn,
        nl: u64,
        acc: *const CSiftAggAccIn,
    );
    pub(crate) fn sift_agg_group_scan_sink(
        g: *mut CSiftAggGroup,
        put: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32),
        arg: *mut c_void,
    );
    pub(crate) fn sift_agg_group_may_overflow(g: *const CSiftAggGroup) -> bool;
    pub(crate) fn group_sets_settle(g: *mut CSiftAggGroup);
    pub(crate) fn group_sets_unfold(g: *mut CSiftAggGroup);
    pub(crate) fn group_compact_flush(g: *mut CSiftAggGroup, set: *mut CAggSet);
    pub(crate) fn group_reset_state(g: *mut CSiftAggGroup, mode: u32);
    pub(crate) fn group_spill_if_over(g: *mut CSiftAggGroup);
    pub(crate) fn group_table_only(g: *mut CSiftAggGroup, set: *mut CAggSet);
    pub(crate) fn group_ext_merge(
        g: *mut CSiftAggGroup,
        a: *const CSiftAggCall,
        d: *mut CAggAcc,
        s: *const CAggAcc,
    );
    pub(crate) fn group_ext_merge_text(
        g: *mut CSiftAggGroup,
        a: *const CSiftAggCall,
        d: *mut CAggAcc,
        s: *const CAggAcc,
        bytes: *const c_char,
    );
    pub(crate) fn group_keys_put(
        g: *mut CSiftAggGroup,
        set: *const CAggSet,
        ky: *const i64,
        st: *const CSiftAggStrIn,
        nl: u64,
        out: *mut CSiftHugeBytes,
    ) -> u64;
    pub(crate) fn group_keys_take(
        g: *mut CSiftAggGroup,
        set: *mut CAggSet,
        ht: *mut CSiftSaltedHT,
        nl: u64,
        tail: *mut *const c_char,
    ) -> *mut CSiftAggSlot64;
    pub(crate) fn group_dist_flush_set(g: *mut CSiftAggGroup, set: *mut CAggSet);
    pub(crate) fn group_dist_dict_drain(
        g: *mut CSiftAggGroup,
        put: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32),
        arg: *mut c_void,
    );
    pub(crate) fn group_dist_add(
        g: *mut CSiftAggGroup,
        set: *mut CAggSet,
        slot: u32,
        bytes: *const u8,
        len: u32,
    );
    pub(crate) fn group_dist_add_dkey(
        g: *mut CSiftAggGroup,
        set: *mut CAggSet,
        slot: u32,
        key: *const CSiftBytes,
    );
    pub(crate) fn group_dist_count(g: *const CSiftAggGroup, slot: u32) -> u64;
    pub(crate) fn group_dist_put_slot_prefix(
        g: *mut CSiftAggGroup,
        set: *const CAggSet,
        out: *mut CSiftBytes,
        s: *const CSiftAggSlot64,
    );
    pub(crate) fn group_dist_gflat_flush(g: *mut CSiftAggGroup, set: *mut CAggSet);
    pub(crate) fn group_dist_fused_merge_batch(
        g: *mut CSiftAggGroup,
        set: *mut CAggSet,
        f: c_int,
        gid: *const u32,
        val: *const u64,
        mask: *const u64,
        prefix: *const u8,
        off: *const u32,
        plen: *const u32,
        n: u32,
    );
    pub(crate) fn group_dist_tiered_finish(g: *mut CSiftAggGroup, set: *mut CAggSet);
    pub(crate) fn agg_gen_bytes(g_gen: *const c_void) -> u64;
    pub(crate) fn agg_gen_hold(g_gen: *mut c_void);
    pub(crate) fn agg_gen_state_stream(
        g_gen: *mut c_void,
        j: c_int,
        acc: *const CAggAcc,
        out: *mut CAggAcc,
        buf: *mut CSiftHugeBytes,
        reset: bool,
    ) -> bool;
    pub(crate) fn agg_gen_state_put(
        g_gen: *mut c_void,
        j: c_int,
        acc: *const CAggAcc,
        buf: *mut CSiftHugeBytes,
    );
    pub(crate) fn agg_gen_state_take(
        g_gen: *mut c_void,
        j: c_int,
        dst: *mut CAggAcc,
        src: *const CAggAcc,
        tail: *const c_char,
    ) -> *const c_char;
    pub(crate) fn sift_agg_genkeys_bytes(gk: *const c_void) -> u64;
    pub(crate) fn sift_agg_has_float_sum_avg(sp: *const CSiftAggSpec) -> bool;
    pub(crate) fn sift_agg_key_generic(sp: *const CSiftAggSpec, c: *const CSiftAggCol) -> bool;
    pub(crate) fn sift_agg_pgexpr_exec(n: *const c_void) -> bool;
    pub(crate) fn sift_agg_spec_pack(sp: *const CSiftAggSpec) -> *mut c_void;
    pub(crate) fn sift_agg_spec_unpack(l: *const c_void, cx: *mut HostMemCtx) -> *mut CSiftAggSpec;
    pub(crate) fn sift_agg_qual_scankeys(
        root: *mut c_void,
        jqual: *mut c_void,
        idx: *mut c_void,
        iqual: *mut c_void,
        extra: c_int,
        keys: *mut *mut c_void,
        nkeys: *mut c_int,
        rtkeys: *mut *mut c_void,
        nrt: *mut c_int,
    );
    pub(crate) fn sift_agg_topk_run_new(
        cx: *mut HostMemCtx,
        sp: *const CSiftAggSpec,
        desc: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_topk_run_finish(r: *mut c_void);
    pub(crate) fn sift_agg_topk_run_next(r: *mut c_void, v: *mut u64, nl: *mut bool) -> bool;
    pub(crate) fn sift_agg_topk_run_offer_groups(
        tk: *mut c_void,
        g: *mut CSiftAggGroup,
        a: *mut c_void,
        b: *mut c_void,
        c: *mut c_void,
    );
    pub(crate) fn sift_agg_star_open(st: *mut c_void, pass: u32, nsrc: u32) -> c_int;
    pub(crate) fn sift_agg_star_one_pass(st: *const c_void) -> bool;
    pub(crate) fn sift_agg_star_immutable(st: *const c_void) -> bool;
    pub(crate) fn sift_agg_star_reusable(st: *const c_void) -> bool;
    pub(crate) fn sift_agg_star_map(st: *mut c_void, lk: *const c_char);
    pub(crate) fn sift_agg_star_close(st: *mut c_void);
    pub(crate) fn sift_agg_star_scan_keys(
        st: *mut c_void,
        idx: *mut c_void,
        keys: *mut c_void,
        nkeys: c_int,
        max_in: u32,
        n_out: *mut c_int,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_star_reads(
        ext: *const c_void,
        d: c_int,
        rows: f64,
        width: f64,
        pt: *mut f64,
    ) -> f64;
    pub(crate) fn sift_agg_scope_route_clear_star(
        sp: *mut CSiftAggSpec,
        srcs: *mut CSiftAggScanSrc,
        ns: c_int,
    );
    pub(crate) fn sift_agg_scope_route_bind_star(
        sp: *mut CSiftAggSpec,
        srcs: *mut CSiftAggScanSrc,
        ns: c_int,
        st: *mut c_void,
        snap: *mut c_void,
        cx: *mut HostMemCtx,
    );
    pub(crate) fn sift_agg_par_dsm_init(
        raw: *mut c_void,
        seg: *mut c_void,
        sh: *const CSiftAggParShape,
        granules: *const u32,
    ) -> *mut CSiftAggParDsmHdr;
    pub(crate) fn sift_agg_par_dsm_reinit(hdr: *mut CSiftAggParDsmHdr, granules: *const u32);
    pub(crate) fn sift_agg_par_admit(sh: *mut CSiftAggParShape, plan_window: usize) -> usize;
    pub(crate) fn sift_agg_table_lead(relid: u32) -> i16;
    pub(crate) fn sift_agg_table_prune(
        root: *mut c_void,
        relid: u32,
        ri: *mut c_void,
        lead: i16,
    ) -> f64;
    pub(crate) fn sift_agg_clause_prune(root: *mut c_void, ri: *mut c_void, lead: i16) -> f64;
    pub(crate) fn sift_agg_rel_card_view(
        relid: u32,
        is_table: bool,
    ) -> *const super::abi::CSiftCardStatsView;
    pub(crate) fn agg_query_has_rls(root: *const c_void) -> bool;
    pub(crate) fn agg_node_has_exec_param(n: *const c_void) -> bool;
    pub(crate) fn agg_node_has_param(n: *const c_void) -> bool;
    pub(crate) fn agg_node_alone(n: *const c_void) -> bool;
    pub(crate) fn agg_planned_expr_may_raise(root: *mut c_void, n: *mut c_void) -> bool;
    pub(crate) fn agg_planned_rinfos_may_raise(root: *mut c_void, ri: *mut c_void) -> bool;
    pub(crate) fn sift_agg_spec_expr_serial_why(
        root: *mut c_void,
        sp: *const CSiftAggSpec,
    ) -> *const c_char;
    pub(crate) fn sift_agg_spec_serial_why(
        root: *mut c_void,
        sp: *const CSiftAggSpec,
    ) -> *const c_char;
    pub(crate) fn sift_agg_gen_serial_why(root: *mut c_void, a: *const c_void) -> *const c_char;
    pub(crate) fn sift_agg_topk_of(parse: *const c_void) -> u32;
    pub(crate) fn sift_agg_topk_items(
        parse: *const c_void,
        tlist: *mut c_void,
        sp: *mut CSiftAggSpec,
    ) -> bool;
    pub(crate) fn sift_agg_rows_count_of(parse: *const c_void) -> *mut c_void;
    pub(crate) fn sift_agg_quals_sel(root: *mut c_void, hv: *mut c_void, relid: c_int) -> f64;
    pub(crate) fn sift_agg_postgres_serial_path(
        root: *mut c_void,
        rel: *mut c_void,
        out: *mut c_void,
        target: *mut c_void,
        hv: *mut c_void,
        groups: f64,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_make_parallel_path(
        out: *mut c_void,
        mth: *const c_void,
        st: f64,
        tot: f64,
        rows: f64,
        nw: c_int,
        pk: *mut c_void,
        priv_: *mut c_void,
        cpaths: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_add_path(
        out: *mut c_void,
        mth: *const c_void,
        st: f64,
        tot: f64,
        rows: f64,
        pk: *mut c_void,
        priv_: *mut c_void,
        cpaths: *mut c_void,
    );
    pub(crate) fn sift_agg_force_price(path: *mut c_void);
    pub(crate) fn sift_agg_plan_scan(
        root: *mut c_void,
        best: *mut c_void,
        tlist: *mut c_void,
        mth: *const c_void,
        oid: u32,
        exprs: *const c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_scan_tlist(
        exprs: *mut c_void,
        relid: u32,
        extra_tag: c_int,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_base_rel_ok(root: *mut c_void, rel: *mut c_void) -> bool;
    pub(crate) fn sift_agg_stage_target(root: *mut c_void, stage: c_int, out: *mut c_void);
    pub(crate) fn sift_agg_rel_sources_alloc(
        root: *mut c_void,
        rel: *mut c_void,
        n: *mut c_int,
    ) -> *mut CSiftAggRelSource;
    pub(crate) fn sift_agg_source_usable(s: *const CSiftAggRelSource) -> bool;
    pub(crate) fn sift_agg_source_scan_price(
        root: *mut c_void,
        rel: *mut c_void,
        s: *const CSiftAggRelSource,
        key: i16,
        open: *mut f64,
        total: *mut f64,
    );
    pub(crate) fn sift_agg_source_open(
        reloid: u32,
        is_table: bool,
        lock: c_int,
        in_out: *mut super::abi::CSiftAggInput,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_source_close(rel: *mut c_void, is_table: bool, lock: c_int);
    pub(crate) fn sift_agg_source_enter(rel: *mut c_void, is_table: bool, snap: *mut c_void);
    pub(crate) fn sift_agg_rel_open(
        estate: *mut c_void,
        in_: *const super::abi::CSiftAggInput,
        quals: *const c_void,
        sorted: bool,
    ) -> *mut CSiftAggSource;
    pub(crate) fn sift_agg_rel_ordered(relid: u32, is_table: bool) -> bool;
    pub(crate) fn sift_agg_rel_sorted_by(
        relid: u32,
        is_table: bool,
        atts: *const c_int,
        n: c_int,
    ) -> bool;
    pub(crate) fn sift_agg_input_holds(
        in_: *const super::abi::CSiftAggInput,
        att: c_int,
        cls: u32,
    ) -> bool;
    pub(crate) fn sift_agg_input_add_var(
        in_: *mut super::abi::CSiftAggInput,
        v: *const c_void,
    ) -> c_int;
    pub(crate) fn sift_agg_input_add_text(
        in_: *mut super::abi::CSiftAggInput,
        v: *const c_void,
    ) -> c_int;
    pub(crate) fn sift_agg_input_add_value(
        in_: *mut super::abi::CSiftAggInput,
        v: *const c_void,
    ) -> c_int;
    pub(crate) fn sift_agg_col_order_ok(typid: u32, collid: u32, exact: bool) -> bool;
    pub(crate) fn sift_agg_split_quals(
        cx: *mut HostMemCtx,
        root: *mut c_void,
        quals: *const c_void,
        relid: u32,
        params: *mut c_void,
        in_: *mut super::abi::CSiftAggInput,
        out: *mut super::abi::CSiftAggSplitQuals,
    ) -> bool;
    pub(crate) fn sift_agg_split_quals_columns(
        in_: *mut super::abi::CSiftAggInput,
        sq: *const super::abi::CSiftAggSplitQuals,
    );
    pub(crate) fn sift_agg_source_over_quals(
        cx: *mut HostMemCtx,
        inner: *mut CSiftAggSource,
        in_: *const super::abi::CSiftAggInput,
        sq: *const super::abi::CSiftAggSplitQuals,
    ) -> *mut CSiftAggSource;
    pub(crate) fn sift_agg_vexpr_quals(
        cx: *mut HostMemCtx,
        quals: *const c_void,
        rti: u32,
        params: *mut c_void,
        in_: *mut super::abi::CSiftAggInput,
        out: *mut c_void,
    ) -> bool;
    pub(crate) fn sift_agg_vexpr_filter(
        vctx: *mut c_void,
        ve: *const c_void,
        b: *const c_void,
        bits: *mut u64,
    ) -> u16;
    pub(crate) fn sift_vexpr_ctx_new(cx: *mut HostMemCtx) -> *mut c_void;
    pub(crate) fn sift_vexpr_ctx_free(vctx: *mut c_void);
    pub(crate) fn sift_agg_window_alloc(
        spec: *mut crate::r3_aex_ffi::unnest_leaf_ffi::CSiftAggWindowSpec,
        np: c_int,
        no: c_int,
        nf: c_int,
    );
    pub(crate) fn sift_agg_window_datum(
        spec: *const crate::r3_aex_ffi::unnest_leaf_ffi::CSiftAggWindowSpec,
        f: c_int,
        v: *const CSiftWinVal,
    ) -> u64;
    pub(crate) fn sift_agg_window_open(
        cx: *mut HostMemCtx,
        spec: *const crate::r3_aex_ffi::unnest_leaf_ffi::CSiftAggWindowSpec,
        src: *mut CSiftAggSource,
        carry: *mut c_void,
        emit: unsafe extern "C" fn(*mut c_void, *const u8),
        arg: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_agg_window_step(r: *mut c_void) -> bool;
    pub(crate) fn sift_window_create(
        cx: *mut HostMemCtx,
        spec: *const CSiftWindowSpec,
        max_bytes: u64,
        next: unsafe extern "C" fn(
            *mut c_void,
            *mut crate::r3_aex_ffi::window_abi::CSiftWinBatch,
        ) -> bool,
        skip: *const c_void,
        src: *mut c_void,
        emit: unsafe extern "C" fn(*mut c_void, *const u8),
        arg: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_window_step(w: *mut c_void) -> bool;
    pub(crate) fn sift_win_partsort_open(
        cx: *mut HostMemCtx,
        in_: *mut CSiftAggSource,
        ps: *const crate::r3_aex_ffi::win_partsort::CSiftWinPsSpec,
    ) -> *mut CSiftAggSource;
    pub(crate) fn sift_win_carry_open(
        cx: *mut HostMemCtx,
        in_: *const super::abi::CSiftAggInput,
        attvar: *const *const c_void,
        nattrs: c_int,
        budget: u64,
    ) -> *mut c_void;
    pub(crate) fn sift_win_carry_put(c: *mut c_void, b: *const c_void);
    pub(crate) fn sift_win_carry_take(
        c: *mut c_void,
        tag: u64,
        vals: *mut u64,
        nulls: *mut bool,
    ) -> bool;
    pub(crate) fn sift_win_carry_free(c: *mut c_void);
    pub(crate) fn sift_winx_create(
        cx: *mut HostMemCtx,
        spec: *const crate::agg1_exec_ffi::win_datebin::CSiftWinxSpec,
        next: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
        arg: *mut c_void,
        emit: unsafe extern "C" fn(*mut c_void, u64, *const c_void),
        emit_arg: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_winx_step(w: *mut c_void) -> bool;
    pub(crate) fn sift_winx_stats(w: *const c_void) -> *const c_void;
    pub(crate) fn sift_winx_free(w: *mut c_void);
    pub(crate) fn sift_agg_win_frame(
        wc: *const c_void,
        range: *mut c_int,
        has_frame: *mut bool,
        fr: *mut crate::r3_aex_ffi::window_abi::CSiftWinFrame,
    ) -> bool;
    pub(crate) fn sift_agg_win_rolling_frame(
        wc: *const c_void,
        out: *mut super::abi::CSiftWinFrameSpec,
    ) -> bool;
    pub(crate) fn sift_agg_win_compatible_order(
        wcs: *const c_void,
        exprs: *const c_void,
        best: *mut *const c_void,
    ) -> bool;
    pub(crate) fn sift_genkey_supported(typid: u32) -> bool;
    pub(crate) fn sift_genkey_new(cx: *mut HostMemCtx, typid: u32, collid: u32) -> *mut c_void;
    pub(crate) fn sift_genkey_intern(gk: *mut c_void, d: u64) -> u32;
    pub(crate) fn sift_genkey_free(gk: *mut c_void);
    pub(crate) fn sift_agg_native_datum(
        v: *const CSiftVec,
        r: u16,
        typid: u32,
        scale: c_int,
    ) -> u64;
    pub(crate) fn sift_agg_numeric_nan() -> u64;
    pub(crate) fn sift_agg_scaled_numeric(
        w: crate::r3_aex_ffi::window_abi::CWinI128,
        scale: c_int,
    ) -> u64;
    pub(crate) fn sift_agg_numeric_from_words(
        w: *const u64,
        nw: c_int,
        neg: bool,
        scale: i32,
    ) -> u64;
    pub(crate) fn sift_numavg_datum(avg: *const c_void) -> u64;
    pub(crate) fn sift_bsort_begin_raw(
        cx: *mut HostMemCtx,
        bytes: u64,
        bound: i64,
        a: bool,
        b: bool,
        cmp: unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> c_int,
        arg: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn sift_bsort_begin_tuple(
        cx: *mut HostMemCtx,
        td: *mut c_void,
        nkeys: c_int,
        att: *const i16,
        op: *const u32,
        coll: *const u32,
        nf: *const bool,
        bytes: u64,
        bound: i64,
        rand: bool,
    ) -> *mut c_void;
    pub(crate) fn sift_bsort_put_raw(ts: *mut c_void, k0: u64, row: *const c_void, len: u32);
    pub(crate) fn sift_bsort_put_slot(ts: *mut c_void, sl: *mut c_void);
    pub(crate) fn sift_bsort_finish(ts: *mut c_void);
    pub(crate) fn sift_bsort_next_raw(ts: *mut c_void, row: *mut *const u8, len: *mut u32) -> bool;
    pub(crate) fn sift_bsort_get_slot(ts: *mut c_void, fwd: bool, sl: *mut c_void) -> bool;
    pub(crate) fn sift_bsort_skip(ts: *mut c_void, n: i64) -> bool;
    pub(crate) fn sift_bsort_rescan(ts: *mut c_void);
    pub(crate) fn sift_tourn_create(
        cx: *mut HostMemCtx,
        spec: *const CSiftTournSpec,
        max_bytes: u64,
        q: *mut CSiftMorselQueue,
    ) -> *mut c_void;
    pub(crate) fn sift_tourn_free(t: *mut c_void);
    pub(crate) fn sift_tourn_push(
        t: *mut c_void,
        kind: u32,
        ps: u32,
        lg: u32,
        pi: u32,
        k0: *const c_void,
        k1: *const c_void,
    ) -> bool;
    pub(crate) fn sift_tourn_offer(t: *mut c_void, row: *const CSiftTopNWinRow) -> bool;
    pub(crate) fn sift_tourn_theta(t: *const c_void, val: *mut i64, nl: *mut bool) -> bool;
    pub(crate) fn sift_tourn_run(t: *mut c_void, ops: *const CSiftTournOps, src: *mut c_void);
    pub(crate) fn sift_tourn_finish(t: *mut c_void);
    pub(crate) fn sift_tourn_rewind(t: *mut c_void, skip: u64);
    pub(crate) fn sift_tourn_next(t: *mut c_void, row: *mut CSiftTopNWinRow) -> bool;
    pub(crate) fn sift_tourn_stats(t: *mut c_void) -> *mut super::abi::CSiftTournStats;
    pub(crate) fn sift_agg_rows_new(cx: *mut HostMemCtx, sp: *const CSiftAggSpec) -> *mut c_void;
    pub(crate) fn sift_agg_rows_finish(r: *mut c_void);
    pub(crate) fn sift_agg_rows_next(r: *mut c_void, src: *mut u32, tid: *mut u64) -> bool;
    pub(crate) fn sift_agg_bind_params(sp: *mut CSiftAggSpec, params: *mut c_void);
    pub(crate) fn sift_agg_offset_value(es: *mut c_void, ec: *mut c_void) -> i64;
    pub(crate) fn sift_agg_gpu_topn(
        spec: *const CSiftAggTopNSpec,
        in_: *mut super::abi::CSiftAggInput,
        quals: *mut c_void,
        heap: *mut c_void,
        idx: *mut c_void,
        snap: *mut c_void,
        ordered: bool,
        cx: *mut HostMemCtx,
        gpu: *mut super::abi::CSiftAggGpu,
        dev: *mut super::abi::CSiftAggTopNDevice,
    ) -> bool;
    pub(crate) fn sift_agg_gpu_end(gpu: *mut super::abi::CSiftAggGpu);
    pub(crate) fn sift_agg_gpu_explain(gpu: *const super::abi::CSiftAggGpu, es: *mut c_void);
    pub(crate) fn sift_agg_gpu_topn_forced(spec: *const CSiftAggTopNSpec) -> bool;
    pub(crate) fn sift_agg_explain_index(es: *mut c_void, oid: u32, is_table: bool);
    pub(crate) fn sift_agg_explain_count(es: *mut c_void, label: *const c_char, val: i64);
    pub(crate) fn sift_agg_deparse_planning(
        root: *mut c_void,
        e: *mut c_void,
        prefix: bool,
    ) -> *mut c_char;
    pub(crate) fn sift_agg_doc_chain(e: *mut c_void, path_out: *mut *mut c_void) -> *const c_void;
    pub(crate) fn sift_agg_var_nonnull(root: *mut c_void, rel: *mut c_void, v: *mut c_void)
    -> bool;
    pub(crate) fn sift_agg_var_clustered(root: *mut c_void, v: *mut c_void, att: i16) -> f64;
    pub(crate) fn sift_agg_base_lead_att(oid: u32, is_table: bool, ix: *mut c_void) -> i16;
    pub(crate) fn sift_agg_fetch_cost(is_table: bool) -> f64;
    pub(crate) fn sift_agg_topk_offset_cost(rows: f64, k: f64, page: f64) -> f64;
    pub(crate) fn sift_agg_normal_cost(out: *mut c_void, k: f64) -> f64;
    pub(crate) fn sift_agg_arm_priced(arm: *const c_char, cost: f64, normal: f64);
    pub(crate) fn sift_agg_arm_refused_by(arm: *const c_char, code: u32, why: *const c_char);
    pub(crate) fn sift_agg_refuse(
        arm: *const c_char,
        code: i32,
        why: *const c_char,
        a: f64,
        b: f64,
    );
    pub(crate) fn sift_agg_arm_used(qlevel: c_int, arm: *const c_char);
    pub(crate) fn sift_agg_gen_fits(sp: *const CSiftAggSpec, groups: f64) -> bool;
    pub(crate) fn sift_two_arm_read(
        path: *const c_void,
        has_id: bool,
        group: *mut *const c_void,
        ispec: *mut *mut CSiftAggSpec,
    ) -> u32;
    pub(crate) fn sift_rs_own(
        cx: *mut HostMemCtx,
        p: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    ) -> *mut c_void;
    pub(crate) fn sift_rs_owned_drop(slot: *mut c_void);
    pub(crate) fn sift_ht_init_ex(
        ht: *mut CSiftSaltedHT,
        min_slots: u32,
        wide_key: bool,
        ext_stride: u32,
        ext_dist_off: u32,
    );
    pub(crate) fn sift_agg_wide_overflow() -> !;
}
