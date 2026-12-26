//! Complete Rust cutover of `src/col/f2/agg/preagg_cost.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;
use std::sync::Mutex;

use sift_abi::SiftErrBuf;

use super::abi::{
    CPgNodeView, CSiftColMetaPageData, CSiftDerivedBase, CSiftF2StoreView, CSiftPreaggCubeStats,
    CSiftPreaggIndexSpec, CSiftPreaggStored, CSiftStoreQuals, SIFT_DERIVED_READY,
    SIFT_F24_CUBE_FAMILY_META, SIFT_F24_SOA_PAG2, SIFT_PREAGG_GLOBAL, SIFT_PREAGG_GRANULE,
};
use super::host::{
    has_err, pg_alloc_cur, pg_bms_free, pg_bms_next, pg_env, pg_list_append_ptr, pg_list_len,
    pg_list_nth, pg_mcxt_switch, pg_node_view, pg_plan_cache_get, pg_rel_info, rel_base_ok,
    run_pg_ret, sift_f2e_pg_bms_is_member, sift_host_current_mcxt, sift_pg_pp_call_c,
    sift_pg_pp_derived_op, sift_pg_pp_expr_leaf, sift_pg_pp_note_stat, store_open_inner,
};
use super::preagg_matches_inner;
use super::source::stored_residual_inner;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedLinkHeader;
use crate::f2c_preagg_derived_ffi::derived_demand_ffi::sift_derived_same_base;
use crate::f2c_preagg_derived_ffi::derived_v4_api::sift_derived_quarantine_guard;
use crate::f2c_preagg_derived_ffi::preagg_meta::SiftPreaggFamilyMeta;
use crate::f2e_f2agg_ffi::preagg_cost_hdr::{
    CPreaggCubeStatsCache, sift_rs_agg_preagg_cached_family_meta, sift_rs_agg_preagg_cached_header,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_core_ffi::horizon::{sift_horizon_read_unguard, sift_rs_r3_horizon_read_guard};
use crate::r3_f2as_ffi::agg_qual_dim::sift_r3_rs_preagg_stored_implied_preds;
use crate::r3_f2as_ffi::proj_host_store::sift_r3_rs_f2_store_compile_quals;
use crate::r3_f2as_ffi::scan_ord_stream::sift_r3_rs_f2_scan_col_keys;
use crate::r3_tbl2_ffi::col_am_preds::{sift_col_preds_keep, sift_rs_col_key_preds};
use crate::r3_tbl2_ffi::col_am_rel::sift_rs_col_plan_memo;

pub(super) use crate::abi::SAGG_J_INNER_EQUI;
pub(super) use crate::abi::SAGG_SRC_ATTR;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SAGG_J_RANGE_SMALL;
use crate::f2::agg::consts::FIRST_LOW_INVALID_HEAP_ATT;
pub(super) use crate::f2::agg::consts::SAGG_J_SEMI_EQUI;
pub(super) use crate::f2::agg::consts::SIFT_COL_SHAPE_PREDS;

#[derive(Clone)]
pub(crate) struct PreaggCostMemo {
    pub index: u32,
    pub base: u32,
    pub inval: u64,
    pub cid: u32,
    pub facts_loaded: bool,
    pub soa_pag2: bool,
    pub linked_rows: u64,
    pub base_rows: u64,
    pub base_bytes: u64,
    pub base_granules: u32,
    pub manifest_lag: u64,
    pub bytes: u64,
    pub ready: bool,
    pub cube_stats: CPreaggCubeStatsCache,
    pub definition: usize, // *const CSiftPreaggIndexSpec
    pub has_family_meta: bool,
    pub family_meta: SiftPreaggFamilyMeta,
}

impl Default for PreaggCostMemo {
    fn default() -> Self {
        Self {
            index: 0,
            base: 0,
            inval: 0,
            cid: 0,
            facts_loaded: false,
            soa_pag2: false,
            linked_rows: 0,
            base_rows: 0,
            base_bytes: 0,
            base_granules: 0,
            manifest_lag: 0,
            bytes: 0,
            ready: false,
            cube_stats: CPreaggCubeStatsCache::default(),
            definition: 0,
            has_family_meta: false,
            // SAFETY: all-zero `SiftPreaggFamilyMeta` is valid POD.
            family_meta: unsafe { core::mem::zeroed() },
        }
    }
}

struct CostMemoStore {
    epoch: u64,
    map: HashMap<u32, PreaggCostMemo>,
}

static COST_MEMO: Mutex<Option<CostMemoStore>> = Mutex::new(None);

fn memo_load_or_init(
    index_oid: u32,
    base_oid: u32,
    inval: u64,
    cid: u32,
    cx: *mut c_void,
    plan_epoch: u64,
    local: &mut PreaggCostMemo,
) -> PreaggCostMemo {
    let mut entry = if !cx.is_null() {
        let mut g = COST_MEMO.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.get_or_insert_with(|| CostMemoStore {
            epoch: plan_epoch,
            map: HashMap::new(),
        });
        if st.epoch != plan_epoch {
            st.map.clear();
            st.epoch = plan_epoch;
        }
        st.map.get(&index_oid).cloned().unwrap_or_default()
    } else if local.index == index_oid {
        local.clone()
    } else {
        PreaggCostMemo::default()
    };
    if entry.index != index_oid
        || entry.base != base_oid
        || entry.inval != inval
        || entry.cid != cid
    {
        entry = PreaggCostMemo {
            index: index_oid,
            base: base_oid,
            inval,
            cid,
            ..PreaggCostMemo::default()
        };
    }
    entry
}

fn memo_store(
    cx: *mut c_void,
    plan_epoch: u64,
    entry: &PreaggCostMemo,
    local: &mut PreaggCostMemo,
) {
    if !cx.is_null() {
        let mut g = COST_MEMO.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = g.as_mut() {
            if st.epoch == plan_epoch {
                st.map.insert(entry.index, entry.clone());
            }
        }
    } else {
        *local = entry.clone();
    }
}

#[inline]
fn nv(n: *const c_void, strip: bool) -> CPgNodeView {
    pg_node_view(n, strip)
}

#[inline]
unsafe fn derived_hdr_op(
    op: c_int,
    index: *mut c_void,
    binding: &mut CSiftDerivedBase,
    hdr: &mut SiftDerivedLinkHeader,
    err: *mut SiftErrBuf,
) {
    // SAFETY: guarded derived op 3 or 6.
    unsafe {
        sift_pg_pp_derived_op(
            op,
            ptr::null_mut(),
            index,
            ptr::null_mut(),
            ptr::null_mut(),
            binding,
            ptr::null_mut(),
            hdr,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
    }
}

unsafe fn plan_scan_quals(
    quals: *const c_void,
    bound_out: &mut *mut c_void,
    param_atts_out: &mut Vec<c_int>,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: iterates PG List of quals.
    unsafe {
        let n = pg_list_len(quals);
        let mut has_param = false;
        for i in 0..n {
            let q = pg_list_nth(quals, i);
            let qv = nv(q, false);
            if qv.kind == 3 {
                continue;
            }
            if qv.kind != 1 && qv.kind != 2 {
                return false;
            }
            let rhs = pg_list_nth(qv.args, 1);
            if nv(rhs, false).kind == 6 {
                continue;
            }
            if nv(rhs, true).kind == 7 {
                has_param = true;
                continue;
            }
            return false;
        }
        if !has_param {
            *bound_out = quals.cast_mut();
            return true;
        }
        let mut bound: *mut c_void = ptr::null_mut();
        for i in 0..n {
            let q = pg_list_nth(quals, i);
            let qv = nv(q, false);
            if (qv.kind == 1 || qv.kind == 2) && nv(pg_list_nth(qv.args, 1), false).kind != 6 {
                let mut copy: *mut c_void = ptr::null_mut();
                let ok =
                    sift_pg_pp_expr_leaf(8, 0, 0, 0, 0, q, ptr::addr_of_mut!(copy).cast(), err);
                if !ok || has_err(err) {
                    return false;
                }
                let lhs = nv(pg_list_nth(qv.args, 0), true);
                if lhs.kind == 5 && lhs.subkind > 0 {
                    param_atts_out.push(lhs.subkind);
                }
                bound = pg_list_append_ptr(bound, copy, err);
            } else {
                bound = pg_list_append_ptr(bound, q, err);
            }
            if has_err(err) {
                return false;
            }
        }
        *bound_out = bound;
        true
    }
}

pub(crate) unsafe fn scan_preds_inner(
    base: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    err: *mut SiftErrBuf,
) -> CSiftStoreQuals {
    // SAFETY: guarded C/Rust scan key predicate compilation.
    unsafe {
        let mut cols = [0u8; 256]; // ColKeys (actual size verified by sift_r3_rs_f2_scan_col_keys)
        sift_r3_rs_f2_scan_col_keys(base, cols.as_mut_ptr().cast(), err);
        let mut quals: CSiftStoreQuals = core::mem::zeroed();
        quals.possible = true;
        if has_err(err) {
            quals.possible = false;
            return quals;
        }
        let cap = (nkeys.max(0) as usize) * (1 + SIFT_COL_SHAPE_PREDS);
        quals.preds = pg_alloc_cur(cap.max(1) * size_of::<SiftColPred>(), false).cast();
        let mut poss = false;
        sift_rs_col_key_preds(
            keys,
            nkeys,
            cols.as_mut_ptr().cast(),
            quals.preds.cast(),
            &mut poss,
            err,
        );
        if has_err(err) {
            quals.possible = false;
            return quals;
        }
        quals.possible = poss;
        // ColKeys.recheck: let's read from the actual CColKeys struct in r3_tbl2_ffi::col_am_preds!
        let ck = &*cols
            .as_ptr()
            .cast::<crate::r3_tbl2_ffi::col_am_preds_core::CColKeys>();
        quals.recheck = ck.recheck;
        quals.npreds = if quals.possible {
            sift_col_preds_keep(quals.preds.cast(), nkeys)
        } else {
            0
        };
        quals
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn bindable_quals(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    store: *const c_void,
    spec_in: *const CSiftAggSpec,
    definition: *const CSiftPreaggIndexSpec,
    cube_stats: *const CSiftPreaggCubeStats,
    family_meta: *const SiftPreaggFamilyMeta,
    hybrid_used: *mut bool,
    matched_cube: *mut c_int,
    residual_frac: *mut f64,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        let mut spec = spec_in;
        let mut opt_spec: CSiftAggSpec;
        let mut opt_iq: *mut c_void = ptr::null_mut();
        let mut opt_vq: *mut c_void = ptr::null_mut();
        let mut opt_prune = 0;
        if !(*spec).is_table
            && !(*spec).derived_quals_implied
            && sift_pg_pp_call_c(
                24,
                spec.cast_mut().cast(),
                base,
                ptr::addr_of_mut!(opt_iq).cast(),
                ptr::addr_of_mut!(opt_vq).cast(),
                ptr::addr_of_mut!(opt_prune) as usize as u64,
                0,
                err,
            )
        {
            opt_spec = *spec;
            opt_spec.indexqual = opt_iq;
            opt_spec.vqual = opt_vq;
            opt_spec.vqual_prune_n = opt_prune;
            spec = &opt_spec;
        }
        if has_err(err) {
            return false;
        }
        let mut match_spec = spec;
        let mut quals: CSiftStoreQuals = core::mem::zeroed();
        quals.possible = true;
        let mut param_atts = Vec::new();
        if !(*spec).derived_quals_implied
            && (!(*spec).indexqual.is_null() || !(*spec).jsonqual.is_null())
        {
            let mut plan_quals: *mut c_void = ptr::null_mut();
            if !plan_scan_quals((*spec).indexqual, &mut plan_quals, &mut param_atts, err)
                || has_err(err)
            {
                return false;
            }
            if (*spec).is_table {
                sift_r3_rs_f2_store_compile_quals(
                    base,
                    store,
                    plan_quals,
                    (*spec).jsonqual,
                    sift_host_current_mcxt(),
                    ptr::addr_of_mut!(quals).cast(),
                    err,
                );
            } else {
                let mut keys: *mut c_void = ptr::null_mut();
                let mut nkeys: c_int = 0;
                sift_pg_pp_call_c(
                    36,
                    base,
                    plan_quals,
                    (*spec).jsonqual,
                    ptr::addr_of_mut!(keys).cast(),
                    ptr::addr_of_mut!(nkeys) as usize as u64,
                    0,
                    err,
                );
                if !has_err(err) {
                    quals = scan_preds_inner(base, keys, nkeys, err);
                }
            }
            if has_err(err) {
                return false;
            }
        }
        if !quals.possible || quals.recheck {
            return false;
        }
        let mut preds = quals.preds;
        let mut npreds = quals.npreds;
        let schema = (*store.cast::<CSiftF2StoreView>()).schema;
        if !(*spec).derived_quals_implied && pg_rel_info(index, false, err).has_pred {
            if has_err(err) {
                return false;
            }
            let mut tmp: CSiftPreaggStored = core::mem::zeroed();
            tmp.index = index;
            if !(*spec).vqual.is_null() {
                match_spec = stored_residual_inner(&tmp, spec, err);
                if has_err(err) {
                    return false;
                }
            }
            if npreds > 0 {
                let mut implied: *mut c_void = ptr::null_mut();
                sift_r3_rs_preagg_stored_implied_preds(
                    ptr::addr_of!(tmp).cast(),
                    base,
                    schema.cast(),
                    preds.cast(),
                    npreds,
                    &mut implied,
                    err,
                );
                if has_err(err) {
                    return false;
                }
                if !implied.is_null() {
                    let np = npreds as usize;
                    let kept =
                        pg_alloc_cur(np * size_of::<SiftColPred>(), false).cast::<SiftColPred>();
                    let mut nkept = 0usize;
                    let cols = (*schema)
                        .cols
                        .cast::<crate::f2_part_l0_ffi::zone_verdict::SiftColDef>();
                    for k in 0..np {
                        let p = *preds.add(k);
                        let att = c_int::from((*cols.add(p.col as usize)).attno);
                        if !sift_f2e_pg_bms_is_member(k as c_int, implied)
                            || (att > 0 && param_atts.contains(&att))
                        {
                            *kept.add(nkept) = p;
                            nkept += 1;
                        }
                    }
                    preds = kept;
                    npreds = nkept as c_int;
                    pg_bms_free(implied);
                }
            }
        }
        preagg_matches_inner(
            match_spec,
            heap,
            base,
            store,
            definition,
            cube_stats,
            family_meta,
            preds,
            npreds,
            (*definition).granularity == SIFT_PREAGG_GRANULE,
            hybrid_used,
            matched_cube,
            residual_frac,
            err,
        )
    }
}

struct ReadCostFactsCtx {
    facts: *mut PreaggCostMemo,
    cached_def: *const CSiftPreaggIndexSpec,
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
}

unsafe extern "C" fn read_cost_facts_cb(arg: *mut c_void) {
    // SAFETY: runs inside `sift_derived_quarantine_guard`.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            let ctx = &*arg.cast::<ReadCostFactsCtx>();
            let facts = &mut *ctx.facts;
            let mut guarded = false;
            sift_rs_r3_horizon_read_guard(ctx.index, &mut guarded, err);
            if has_err(err) {
                return;
            }
            let mut syn = [0u8; 3176];
            let mut has_syn = false;
            let mut meta: CSiftColMetaPageData = core::mem::zeroed();
            sift_pg_pp_call_c(
                28,
                ctx.index,
                syn.as_mut_ptr().cast(),
                ptr::addr_of_mut!(has_syn).cast(),
                ptr::addr_of_mut!(meta).cast(),
                0,
                0,
                err,
            );
            if has_err(err) {
                sift_horizon_read_unguard(ctx.index, guarded);
                return;
            }
            sift_pg_pp_note_stat(0);
            let mut header = SiftDerivedLinkHeader::default();
            let mut stats = CPreaggCubeStatsCache::default();
            let mut hit = false;
            sift_rs_agg_preagg_cached_header(
                ctx.index,
                ptr::addr_of!(meta).cast(),
                if has_syn {
                    syn.as_ptr().cast()
                } else {
                    ptr::null()
                },
                ptr::addr_of_mut!(header).cast(),
                &mut stats,
                &mut hit,
                err,
            );
            sift_horizon_read_unguard(ctx.index, guarded);
            if has_err(err) {
                return;
            }
            let mut binding = CSiftDerivedBase::default();
            sift_pg_pp_derived_op(
                1,
                ctx.heap,
                ctx.index,
                ctx.base,
                ptr::null_mut(),
                &mut binding,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            let mut identity = SiftDerivedLinkHeader::default();
            if !has_err(err) {
                derived_hdr_op(3, ctx.index, &mut binding, &mut identity, err);
            }
            if has_err(err) {
                return;
            }
            facts.ready = !binding.rel.is_null()
                && header.derived_state == SIFT_DERIVED_READY
                && header.total_linked_rows != 0
                && sift_derived_same_base(&header, &identity);
            facts.soa_pag2 = (meta.compat_flags & SIFT_F24_SOA_PAG2) != 0;
            facts.definition = 0;
            facts.base_rows = 0;
            facts.base_bytes = 0;
            facts.base_granules = 0;
            facts.manifest_lag = 0;
            facts.cube_stats = stats;
            if facts.ready {
                let mut base_meta: CSiftColMetaPageData = core::mem::zeroed();
                sift_pg_pp_call_c(
                    19,
                    ctx.base,
                    ptr::addr_of_mut!(base_meta).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    err,
                );
                let bp = if !has_err(err) {
                    pg_plan_cache_get(ctx.base, ptr::null_mut(), true, false, err)
                } else {
                    ptr::null()
                };
                if has_err(err) {
                    return;
                }
                let mut bg = 0u32;
                if !bp.is_null() {
                    let bpr = &*bp;
                    for p in 0..(bpr.npartitions.max(0) as usize) {
                        let pl = &*bpr.partlists.add(p);
                        for j in 0..(pl.nparts.max(0) as usize) {
                            bg = bg.wrapping_add((*pl.parts.add(j)).ngranules);
                        }
                    }
                }
                let mut gdb = 0u64;
                for (i, &b) in header.global_derived_bytes.iter().enumerate() {
                    gdb |= u64::from(b) << (8 * i);
                }
                facts.linked_rows = header.total_linked_rows;
                facts.base_rows = base_meta.total_rows;
                facts.base_bytes = base_meta.total_bytes;
                facts.base_granules = bg;
                facts.manifest_lag = base_meta
                    .manifest_version
                    .saturating_sub(header.synced_base_manifest_version);
                facts.bytes = if gdb > 0 {
                    gdb
                } else {
                    header.total_derived_bytes
                };
                let def_p = if !ctx.cached_def.is_null() {
                    ctx.cached_def
                } else {
                    let mut sp: *const c_void = ptr::null();
                    sift_pg_pp_derived_op(
                        2,
                        ctx.heap,
                        ctx.index,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut binding,
                        &mut sp,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    );
                    if has_err(err) {
                        return;
                    }
                    sp.cast::<CSiftPreaggIndexSpec>()
                };
                facts.definition = def_p as usize;
                facts.has_family_meta = false;
                facts.family_meta = core::mem::zeroed();
                if !def_p.is_null() && (meta.compat_flags & SIFT_F24_CUBE_FAMILY_META) != 0 {
                    let mut ok_fm = false;
                    sift_rs_agg_preagg_cached_family_meta(
                        ctx.index,
                        ptr::addr_of!(meta).cast(),
                        (*def_p).granularity == SIFT_PREAGG_GLOBAL,
                        ptr::addr_of_mut!(facts.family_meta).cast(),
                        &mut ok_fm,
                        err,
                    );
                    if !has_err(err) {
                        facts.has_family_meta = ok_fm;
                    }
                }
            } else {
                derived_hdr_op(6, ctx.index, &mut binding, &mut header, err);
            }
        });
    }
}

unsafe fn read_cost_facts(
    facts: &mut PreaggCostMemo,
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
) {
    let mut ctx = ReadCostFactsCtx {
        facts,
        cached_def: facts.definition as *const CSiftPreaggIndexSpec,
        heap,
        index,
        base,
    };
    let reset_facts = |f: &mut PreaggCostMemo| {
        f.ready = false;
        f.soa_pag2 = false;
        f.has_family_meta = false;
        f.definition = 0;
        f.base_rows = 0;
        f.base_bytes = 0;
        f.manifest_lag = 0;
        f.cube_stats = CPreaggCubeStatsCache::default();
    };
    reset_facts(facts);
    // SAFETY: guarded by `sift_derived_quarantine_guard`.
    let ok = unsafe {
        sift_derived_quarantine_guard(
            index,
            read_cost_facts_cb,
            ptr::addr_of_mut!(ctx).cast(),
            sift_host_current_mcxt(),
            c"could not be inspected during planning".as_ptr(),
        )
    };
    if !ok {
        reset_facts(facts);
    }
}

unsafe fn plan_memo_ctx() -> (*mut c_void, u64) {
    let mut plan = 0u64;
    let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads planning memo context.
    unsafe { sift_rs_col_plan_memo(&mut plan, &mut cx, &mut eb) };
    (cx.cast(), plan)
}

pub(super) unsafe fn catalog_definition(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    store: *mut c_void,
    local: &mut PreaggCostMemo,
    covered_out: &mut bool,
    err: *mut SiftErrBuf,
) -> *const CSiftPreaggIndexSpec {
    *covered_out = false;
    // SAFETY: guarded PG calls.
    unsafe {
        let env = pg_env();
        let (cx, plan) = plan_memo_ctx();
        let ix_oid = pg_rel_info(index, false, err).oid;
        let base_oid = pg_rel_info(base, false, err).oid;
        if has_err(err) {
            return ptr::null();
        }
        let mut entry = memo_load_or_init(ix_oid, base_oid, env.inval, env.cid, cx, plan, local);
        if entry.definition != 0 {
            *covered_out = true;
            return entry.definition as *const CSiftPreaggIndexSpec;
        }
        if entry.facts_loaded {
            return ptr::null();
        }
        if !rel_base_ok(heap, base, err) {
            return ptr::null();
        }
        let target_cx = if !cx.is_null() {
            cx
        } else {
            sift_host_current_mcxt()
        };
        let old = pg_mcxt_switch(target_cx);
        let mut binding = CSiftDerivedBase::default();
        sift_pg_pp_derived_op(
            0,
            heap,
            index,
            base,
            store,
            &mut binding,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        if has_err(err) {
            pg_mcxt_switch(old);
            return ptr::null();
        }
        let mut bit = -1;
        loop {
            bit = pg_bms_next(binding.required, bit);
            if bit < 0 {
                break;
            }
            let att = bit + FIRST_LOW_INVALID_HEAP_ATT;
            if att <= 0 || binding.leaf.is_null() || *binding.leaf.add(att as usize) < 0 {
                pg_mcxt_switch(old);
                return ptr::null();
            }
        }
        let mut def_p: *const c_void = ptr::null();
        sift_pg_pp_derived_op(
            2,
            heap,
            index,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut binding,
            &mut def_p,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        pg_mcxt_switch(old);
        if has_err(err) {
            return ptr::null();
        }
        entry.definition = def_p as usize;
        memo_store(cx, plan, &entry, local);
        *covered_out = true;
        def_p.cast()
    }
}

pub(crate) unsafe fn cost_facts(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    local: &mut PreaggCostMemo,
    err: *mut SiftErrBuf,
) -> PreaggCostMemo {
    // SAFETY: guarded PG calls.
    unsafe {
        let env = pg_env();
        let (cx, plan) = plan_memo_ctx();
        let ix_oid = pg_rel_info(index, false, err).oid;
        let base_oid = pg_rel_info(base, false, err).oid;
        if has_err(err) {
            return PreaggCostMemo::default();
        }
        let mut entry = memo_load_or_init(ix_oid, base_oid, env.inval, env.cid, cx, plan, local);
        if !entry.facts_loaded {
            let target_cx = if !cx.is_null() {
                cx
            } else {
                sift_host_current_mcxt()
            };
            let old = pg_mcxt_switch(target_cx);
            read_cost_facts(&mut entry, heap, index, base);
            entry.facts_loaded = true;
            pg_mcxt_switch(old);
            memo_store(cx, plan, &entry, local);
        }
        entry
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derived_preagg_share(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
) -> f64 {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), 0.0, |err| {
            let mut local = PreaggCostMemo::default();
            let facts = cost_facts(heap, index, base, &mut local, err);
            if has_err(err) || !facts.ready || facts.base_rows == 0 {
                return 0.0;
            }
            ((facts.linked_rows as f64) / (facts.base_rows as f64)).min(1.0)
        })
    }
}

pub(crate) unsafe fn catalog_def_inner(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    err: *mut SiftErrBuf,
) -> *const CSiftPreaggIndexSpec {
    // SAFETY: guarded PG calls.
    unsafe {
        let mut local = PreaggCostMemo::default();
        let mut covered = false;
        let store = store_open_inner(base, err);
        if has_err(err) {
            return ptr::null();
        }
        catalog_definition(heap, index, base, store, &mut local, &mut covered, err)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derived_preagg_catalog_def(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
) -> *const CSiftPreaggIndexSpec {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null(), |eb| {
            catalog_def_inner(heap, index, base, eb)
        })
    }
}

pub(crate) unsafe fn lookup_ready_inner(
    heap: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    def_out: *mut *const CSiftPreaggIndexSpec,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: guarded PG calls.
    unsafe {
        let mut local = PreaggCostMemo::default();
        let facts = cost_facts(heap, index, base, &mut local, err);
        if has_err(err) {
            return false;
        }
        if !def_out.is_null() {
            *def_out = facts.definition as *const CSiftPreaggIndexSpec;
        }
        facts.ready && facts.definition != 0
    }
}
