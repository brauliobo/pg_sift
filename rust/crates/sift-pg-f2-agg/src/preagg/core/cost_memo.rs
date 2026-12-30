use super::abi::{
    CPgNodeView, CSiftColMetaPageData, CSiftDerivedBase, CSiftF2StoreView, CSiftPreaggCubeStats,
    CSiftPreaggIndexSpec, CSiftPreaggStored, CSiftStoreQuals, SIFT_DERIVED_READY,
    SIFT_F24_CUBE_FAMILY_META, SIFT_F24_SOA_PAG2, SIFT_PREAGG_GLOBAL,
};
use super::host::{
    derived_base_of_store, pg_alloc_cur, pg_bms_free, pg_bms_next, pg_env, pg_list_append_ptr,
    pg_list_len, pg_list_nth, pg_node_view, plan_cache_get, pp_agg_qual_plan_optional,
    pp_agg_qual_scankeys, pp_derived_bound, pp_derived_identity, pp_derived_note_unusable,
    pp_expr_replace_rhs_placeholder, pp_preagg_cost_synopsis_read_meta,
    pp_preagg_cost_synopsis_read_meta_2, pp_preagg_index_prepare, rel_base_ok_rs, rel_info,
    run_pg_res, sift_f2e_pg_bms_is_member, sift_host_current_mcxt, sift_pg_pp_note_stat,
    store_open,
};
use super::preagg_matches_inner;
use super::source::stored_residual_inner;
use crate::common::call_eb;
use crate::consts::FIRST_LOW_INVALID_HEAP_ATT;
pub(super) use crate::consts::{SAGG_J_SEMI_EQUI, SIFT_COL_SHAPE_PREDS};
use crate::preagg::cost_hdr::{
    CPreaggCubeStatsCache, sift_rs_agg_preagg_cached_family_meta, sift_rs_agg_preagg_cached_header,
};
use crate::proj::host_store::sift_r3_rs_f2_store_compile_quals;
use crate::scan::ord_stream::sift_r3_rs_f2_scan_col_keys;
use crate::source::qual_dim::sift_r3_rs_preagg_stored_implied_preds;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
pub(super) use sift_pg_base::abi::consts::SAGG_J_RANGE_SMALL;
pub(super) use sift_pg_base::abi::{SAGG_J_INNER_EQUI, SAGG_SRC_ATTR};
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedLinkHeader;
use sift_pg_f2_scope::preagg::derived::demand::sift_derived_same_base;
use sift_pg_f2_scope::preagg::derived::v4_api::sift_derived_quarantine_guard;
use sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_table::col_am::preds::{sift_col_preds_keep, sift_rs_col_key_preds};
use sift_pg_table::col_am::rel::sift_rs_col_plan_cache_memo;
use std::collections::HashMap;
use std::sync::Mutex;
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
            family_meta: sift_pg_base::zero::FromZeros::new_zeroed(),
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
    cx: *mut HostMemCtx,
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
    cx: *mut HostMemCtx,
    plan_epoch: u64,
    entry: &PreaggCostMemo,
    local: &mut PreaggCostMemo,
) {
    if !cx.is_null() {
        let mut g = COST_MEMO.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = g.as_mut()
            && st.epoch == plan_epoch
        {
            st.map.insert(entry.index, entry.clone());
        }
    } else {
        *local = entry.clone();
    }
}
#[inline]
pub(crate) fn nv(n: *const c_void, strip: bool) -> CPgNodeView {
    pg_node_view(n, strip)
}
#[inline]
unsafe fn derived_hdr_op(
    op: c_int,
    index: *mut HostRel,
    binding: &mut CSiftDerivedBase,
    hdr: &mut SiftDerivedLinkHeader,
) -> Result<(), SiftError> {
    call_eb(|eb| unsafe {
        if op == 3 {
            pp_derived_identity(
                ptr::from_mut(binding).cast(),
                index.cast(),
                ptr::from_mut(hdr).cast(),
                eb,
            );
        } else {
            pp_derived_note_unusable(
                index.cast(),
                ptr::from_mut(binding).cast(),
                ptr::from_mut(hdr).cast(),
                eb,
            );
        }
    })
}
unsafe fn plan_scan_quals(
    quals: *const sift_abi::PgList,
    param_atts_out: &mut Vec<c_int>,
) -> Result<Option<*mut c_void>, SiftError> {
    unsafe {
        let n = pg_list_len(quals.cast());
        let mut has_param = false;
        for i in 0..n {
            let q = pg_list_nth(quals.cast(), i);
            let qv = nv(q, false);
            if qv.kind == 3 {
                continue;
            }
            if qv.kind != 1 && qv.kind != 2 {
                return Ok(None);
            }
            let rhs = pg_list_nth(qv.args.cast(), 1);
            if nv(rhs, false).kind == 6 {
                continue;
            }
            if nv(rhs, true).kind == 7 {
                has_param = true;
                continue;
            }
            return Ok(None);
        }
        if !has_param {
            return Ok(Some(quals.cast_mut().cast()));
        }
        let mut bound: *mut c_void = ptr::null_mut();
        for i in 0..n {
            let q = pg_list_nth(quals.cast(), i);
            let qv = nv(q, false);
            if (qv.kind == 1 || qv.kind == 2) && nv(pg_list_nth(qv.args.cast(), 1), false).kind != 6
            {
                let Some(copy) = call_eb(|eb| pp_expr_replace_rhs_placeholder(q, eb))? else {
                    return Ok(None);
                };
                let lhs = nv(pg_list_nth(qv.args.cast(), 0), true);
                if lhs.kind == 5 && lhs.subkind > 0 {
                    param_atts_out.push(lhs.subkind);
                }
                bound = pg_list_append_ptr(bound.cast(), copy).cast();
            } else {
                bound = pg_list_append_ptr(bound.cast(), q).cast();
            }
        }
        Ok(Some(bound))
    }
}
pub(crate) unsafe fn scan_preds_inner(
    base: *mut sift_abi::HostRel,
    keys: *const c_void,
    nkeys: c_int,
) -> Result<CSiftStoreQuals, SiftError> {
    unsafe {
        let mut cols = [0u8; 256]; // ColKeys (actual size verified by sift_r3_rs_f2_scan_col_keys)
        call_eb(|eb| sift_r3_rs_f2_scan_col_keys(base.cast(), cols.as_mut_ptr().cast(), &mut *eb))?;
        let mut quals = CSiftStoreQuals {
            possible: true,
            ..Default::default()
        };
        let cap = (nkeys.max(0) as usize) * (1 + SIFT_COL_SHAPE_PREDS);
        quals.preds = pg_alloc_cur(cap.max(1) * size_of::<SiftColPred>(), false).cast();
        let mut poss = false;
        call_eb(|eb| {
            sift_rs_col_key_preds(
                keys.cast(),
                nkeys,
                cols.as_mut_ptr().cast(),
                quals.preds,
                &mut poss,
                eb,
            )
        })?;
        quals.possible = poss;
        let ck = &*cols
            .as_ptr()
            .cast::<sift_pg_table::col_am::preds_core::CColKeys>();
        quals.recheck = ck.recheck;
        quals.npreds = if quals.possible {
            sift_col_preds_keep(quals.preds, nkeys)
        } else {
            0
        };
        Ok(quals)
    }
}
pub(super) unsafe fn bindable_quals(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut u8,
    store: *const sift_pg_table::types::CSiftF2Store,
    spec_in: *const CSiftAggSpec,
    definition: *const CSiftPreaggIndexSpec,
    cube_stats: *const CSiftPreaggCubeStats,
    family_meta: *const SiftPreaggFamilyMeta,
    hybrid_used: *mut bool,
    matched_cube: *mut c_int,
    residual_frac: *mut f64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut spec = spec_in;
        let mut opt_spec: CSiftAggSpec;
        let (mut opt_iq, mut opt_vq, mut opt_prune): (*mut c_void, *mut c_void, c_int) =
            (ptr::null_mut(), ptr::null_mut(), 0);
        let sr0 = &*spec;
        if !sr0.is_table
            && !sr0.derived_quals_implied
            && call_eb(|eb| {
                pp_agg_qual_plan_optional(
                    spec.cast_mut().cast(),
                    base.cast(),
                    ptr::addr_of_mut!(opt_iq).cast(),
                    ptr::addr_of_mut!(opt_vq).cast(),
                    &mut opt_prune,
                    eb,
                )
            })?
        {
            opt_spec = *sr0;
            opt_spec.indexqual = opt_iq;
            opt_spec.vqual = opt_vq;
            opt_spec.vqual_prune_n = opt_prune;
            spec = &opt_spec;
        }
        let sr = &*spec;
        let mut match_spec = spec;
        let mut quals = CSiftStoreQuals {
            possible: true,
            ..Default::default()
        };
        let mut param_atts = Vec::new();
        if !sr.derived_quals_implied && (!sr.indexqual.is_null() || !sr.jsonqual.is_null()) {
            let Some(plan_quals) = plan_scan_quals(sr.indexqual.cast(), &mut param_atts)? else {
                return Ok(false);
            };
            if sr.is_table {
                call_eb(|eb| {
                    let _ = sift_r3_rs_f2_store_compile_quals(
                        base.cast(),
                        store,
                        plan_quals.cast(),
                        sr.jsonqual,
                        sift_host_current_mcxt(),
                        ptr::addr_of_mut!(quals),
                        eb,
                    );
                })?;
            } else {
                let mut keys: *mut c_void = ptr::null_mut();
                let mut nkeys: c_int = 0;
                call_eb(|eb| {
                    pp_agg_qual_scankeys(
                        base.cast(),
                        plan_quals.cast(),
                        sr.jsonqual.cast(),
                        ptr::addr_of_mut!(keys).cast(),
                        &mut nkeys,
                        eb,
                    )
                })?;
                quals = scan_preds_inner(base.cast(), keys, nkeys)?;
            }
        }
        if !quals.possible || quals.recheck {
            return Ok(false);
        }
        let mut preds = quals.preds;
        let mut npreds = quals.npreds;
        let schema = (*store.cast::<CSiftF2StoreView>()).schema;
        if !sr.derived_quals_implied && rel_info(index, false)?.has_pred {
            let mut tmp: CSiftPreaggStored = sift_pg_base::zero::FromZeros::new_zeroed();
            tmp.index = index;
            if !sr.vqual.is_null() {
                match_spec = stored_residual_inner(&tmp, spec)?;
            }
            if npreds > 0 {
                let mut implied = ptr::null_mut();
                call_eb(|eb| {
                    sift_r3_rs_preagg_stored_implied_preds(
                        ptr::addr_of!(tmp).cast(),
                        base.cast(),
                        schema.cast(),
                        preds.cast(),
                        npreds,
                        &mut implied,
                        &mut *eb,
                    )
                })?;
                if !implied.is_null() {
                    let np = npreds as usize;
                    let kept =
                        pg_alloc_cur(np * size_of::<SiftColPred>(), false).cast::<SiftColPred>();
                    let mut nkept = 0usize;
                    let cols = (*schema).cols;
                    for (k, &p) in sift_pg_base::guard::opt_slice(preds, np).iter().enumerate() {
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
        let def_ref = &*definition;
        preagg_matches_inner(
            match_spec,
            heap,
            base.cast(),
            store,
            definition,
            cube_stats,
            family_meta,
            preds,
            npreds,
            sift_f2_agg::preagg::is_per_granule(
                def_ref.granularity,
                !def_ref.lookup_decl.is_null(),
            ),
            hybrid_used,
            matched_cube,
            residual_frac,
        )
    }
}
struct ReadCostFactsCtx {
    facts: *mut PreaggCostMemo,
    cached_def: *const CSiftPreaggIndexSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut u8,
}
unsafe extern "C" fn read_cost_facts_cb(arg: *mut c_void) {
    unsafe {
        run_pg_res((), || {
            let ctx = &*arg.cast::<ReadCostFactsCtx>();
            let facts = &mut *ctx.facts;
            let mut guarded = false;
            call_eb(|eb| {
                (crate::host().sift_rs_r3_horizon_read_guard)(ctx.index, &mut guarded, eb);
            })?;
            let mut syn = [0u8; 3176];
            let mut has_syn = false;
            let mut meta: CSiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut header = SiftDerivedLinkHeader::default();
            let mut stats = CPreaggCubeStatsCache::default();
            let read_res = (|| -> Result<(), SiftError> {
                call_eb(|eb| {
                    pp_preagg_cost_synopsis_read_meta(
                        ctx.index.cast(),
                        syn.as_mut_ptr().cast(),
                        ptr::addr_of_mut!(meta).cast(),
                        &mut has_syn,
                        eb,
                    )
                })?;
                sift_pg_pp_note_stat(0);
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
                )
            })();
            (crate::host().sift_horizon_read_unguard)(ctx.index, guarded);
            read_res?;
            let mut binding = CSiftDerivedBase::default();
            call_eb(|eb| {
                pp_derived_bound(
                    ctx.heap.cast(),
                    ctx.index.cast(),
                    ctx.base.cast(),
                    ptr::from_mut(&mut binding).cast(),
                    eb,
                )
            })?;
            let mut identity = SiftDerivedLinkHeader::default();
            derived_hdr_op(3, ctx.index, &mut binding, &mut identity)?;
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
                let mut base_meta: CSiftColMetaPageData =
                    sift_pg_base::zero::FromZeros::new_zeroed();
                call_eb(|eb| {
                    pp_preagg_cost_synopsis_read_meta_2(
                        ctx.base.cast(),
                        ptr::addr_of_mut!(base_meta).cast(),
                        eb,
                    )
                })?;
                let bp = plan_cache_get(ctx.base.cast(), ptr::null_mut(), true, false)?;
                let mut bg = 0u32;
                if let Some(plan_view) = crate::views::PlanView::from_raw(bp) {
                    for p in 0..plan_view.npartitions() {
                        for pd in plan_view.part_descs(p) {
                            bg = bg.wrapping_add(pd.ngranules);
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
                let def_p: *const CSiftPreaggIndexSpec = if !ctx.cached_def.is_null() {
                    ctx.cached_def
                } else {
                    call_eb(|eb| {
                        pp_preagg_index_prepare(
                            ctx.heap.cast(),
                            ctx.index.cast(),
                            ptr::from_mut(&mut binding).cast(),
                            eb,
                        )
                    })?
                    .map_or(ptr::null(), |p| p.cast())
                };
                facts.definition = def_p as usize;
                facts.has_family_meta = false;
                facts.family_meta = sift_pg_base::zero::FromZeros::new_zeroed();
                if let Some(def_r) = def_p.as_ref()
                    && (meta.compat_flags & SIFT_F24_CUBE_FAMILY_META) != 0
                {
                    let mut ok_fm = false;
                    sift_rs_agg_preagg_cached_family_meta(
                        ctx.index,
                        ptr::addr_of!(meta).cast(),
                        def_r.granularity == SIFT_PREAGG_GLOBAL as u32,
                        ptr::addr_of_mut!(facts.family_meta).cast(),
                        &mut ok_fm,
                    )?;
                    facts.has_family_meta = ok_fm;
                }
            } else {
                derived_hdr_op(6, ctx.index, &mut binding, &mut header)?;
            }
            Ok(())
        });
    }
}
unsafe fn read_cost_facts(
    facts: &mut PreaggCostMemo,
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut u8,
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
fn plan_memo_ctx() -> (*mut c_void, u64) {
    let (mut plan, mut cx) = (0u64, ptr::null_mut());
    let _ = call_eb(|eb| unsafe { sift_rs_col_plan_cache_memo(&mut plan, &mut cx, eb) });
    (cx.cast(), plan)
}
pub(super) unsafe fn catalog_definition(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut u8,
    store: *mut sift_pg_table::types::CSiftF2Store,
    local: &mut PreaggCostMemo,
) -> Result<(*const CSiftPreaggIndexSpec, bool), SiftError> {
    unsafe {
        let env = pg_env();
        let (cx, plan) = plan_memo_ctx();
        let ix_oid = rel_info(index, false)?.oid;
        let base_oid = rel_info(base.cast(), false)?.oid;
        let mut entry =
            memo_load_or_init(ix_oid, base_oid, env.inval, env.cid, cx.cast(), plan, local);
        if entry.definition != 0 {
            return Ok((entry.definition as *const CSiftPreaggIndexSpec, true));
        }
        if entry.facts_loaded || !rel_base_ok_rs(heap, base.cast())? {
            return Ok((ptr::null(), false));
        }
        let target_cx = if !cx.is_null() {
            cx
        } else {
            sift_host_current_mcxt().cast()
        };
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(target_cx.cast());
        let prep_res = (|| -> Result<Option<*const CSiftPreaggIndexSpec>, SiftError> {
            let mut binding = derived_base_of_store(heap, index, base.cast(), store)?;
            let mut bit = -1;
            loop {
                bit = pg_bms_next(binding.required.cast(), bit);
                if bit < 0 {
                    break;
                }
                let att = bit + FIRST_LOW_INVALID_HEAP_ATT;
                if att <= 0 || binding.leaf.is_null() || *binding.leaf.add(att as usize) < 0 {
                    return Ok(None);
                }
            }
            let def_p: *const CSiftPreaggIndexSpec = call_eb(|eb| {
                pp_preagg_index_prepare(
                    heap.cast(),
                    index.cast(),
                    ptr::from_mut(&mut binding).cast(),
                    eb,
                )
            })?
            .map_or(ptr::null(), |p| p.cast());
            Ok(Some(def_p))
        })();
        drop(old_mcxt);
        let Some(def_p) = prep_res? else {
            return Ok((ptr::null(), false));
        };
        entry.definition = def_p as usize;
        memo_store(cx.cast(), plan, &entry, local);
        Ok((def_p, true))
    }
}
pub(crate) unsafe fn cost_facts(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
    local: &mut PreaggCostMemo,
) -> Result<PreaggCostMemo, SiftError> {
    unsafe {
        let env = pg_env();
        let (cx, plan) = plan_memo_ctx();
        let ix_oid = rel_info(index, false)?.oid;
        let base_oid = rel_info(base, false)?.oid;
        let mut entry =
            memo_load_or_init(ix_oid, base_oid, env.inval, env.cid, cx.cast(), plan, local);
        if !entry.facts_loaded {
            let target_cx = if !cx.is_null() {
                cx
            } else {
                sift_host_current_mcxt().cast()
            };
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(target_cx.cast());
            read_cost_facts(&mut entry, heap, index, base.cast());
            entry.facts_loaded = true;
            drop(_old_mcxt);
            memo_store(cx.cast(), plan, &entry, local);
        }
        Ok(entry)
    }
}
pub unsafe fn sift_agg_derived_preagg_share(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
) -> f64 {
    unsafe {
        run_pg_res(0.0, || {
            let mut local = PreaggCostMemo::default();
            let facts = cost_facts(heap, index, base, &mut local)?;
            if !facts.ready || facts.base_rows == 0 {
                return Ok(0.0);
            }
            Ok(((facts.linked_rows as f64) / (facts.base_rows as f64)).min(1.0))
        })
    }
}
pub(crate) unsafe fn catalog_def_inner(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
) -> Result<*const CSiftPreaggIndexSpec, SiftError> {
    unsafe {
        let mut local = PreaggCostMemo::default();
        let store = store_open(base.cast())?;
        Ok(catalog_definition(heap, index, base.cast(), store, &mut local)?.0)
    }
}
pub unsafe extern "C" fn sift_agg_derived_preagg_catalog_def(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
) -> *const CSiftPreaggIndexSpec {
    unsafe { run_pg_res(ptr::null(), || catalog_def_inner(heap, index, base)) }
}
pub(crate) unsafe fn lookup_ready_inner(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
) -> Result<Option<*const CSiftPreaggIndexSpec>, SiftError> {
    unsafe {
        let mut local = PreaggCostMemo::default();
        let facts = cost_facts(heap, index, base, &mut local)?;
        Ok((facts.ready && facts.definition != 0)
            .then_some(facts.definition as *const CSiftPreaggIndexSpec))
    }
}
