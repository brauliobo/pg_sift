use super::abi::{
    CPgNodeView, CSiftColMetaPageData, CSiftDerivedBase, CSiftPreaggCubeStats, CSiftPreaggIndexSpec, CSiftPreaggStored,
    CSiftStoreQuals, SIFT_DERIVED_READY, SIFT_F24_CUBE_FAMILY_META, SIFT_F24_SOA_PAG2, SIFT_PREAGG_GLOBAL,
};
use super::host::{
    bms_iter, derived_base_of_store, pg_alloc_cur, pg_bms_free, pg_env, pg_lappend, pg_list_nth, pg_node_view,
    plan_cache_get, pp_agg_qual_plan_optional, pp_agg_qual_scankeys, pp_derived_bound, pp_derived_identity,
    pp_derived_note_unusable, pp_expr_replace_rhs_placeholder, pp_preagg_cost_synopsis_read_meta,
    pp_preagg_cost_synopsis_read_meta_2, pp_preagg_index_prepare, rel_base_ok_rs, rel_info, run_pg_res,
    sift_f2e_pg_bms_is_member, sift_host_current_mcxt, sift_pg_pp_note_stat, store_open,
};
use super::preagg_matches_inner;
use super::source::stored_residual_inner;
use crate::common::call_eb;
use crate::consts::FIRST_LOW_INVALID_HEAP_ATT;
pub(super) use crate::consts::{SAGG_J_SEMI_EQUI, SIFT_COL_SHAPE_PREDS};
use crate::map::dpred::sift_r3_pg_preagg_stored_implied_preds;
use crate::preagg::cost_hdr::{
    CPreaggCubeStatsCache, sift_rs_agg_preagg_cached_family_meta, sift_rs_agg_preagg_cached_header,
};
use crate::proj::ord::sift_r3_pg_scan_col_keys;
use crate::source::store_plan::sift_r3_pg_store_compile_quals;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
pub(super) use sift_pg_base::abi::consts::SAGG_J_RANGE_SMALL;
pub(super) use sift_pg_base::abi::{SAGG_J_INNER_EQUI, SAGG_SRC_ATTR};
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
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
    shared: bool,
    plan_epoch: u64,
    local: &mut PreaggCostMemo,
) -> PreaggCostMemo {
    let mut entry = if shared {
        let mut g = COST_MEMO.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.get_or_insert_with(|| CostMemoStore { epoch: plan_epoch, map: HashMap::new() });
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
    if entry.index != index_oid || entry.base != base_oid || entry.inval != inval || entry.cid != cid {
        entry = PreaggCostMemo { index: index_oid, base: base_oid, inval, cid, ..PreaggCostMemo::default() };
    }
    entry
}
fn memo_store(shared: bool, plan_epoch: u64, entry: &PreaggCostMemo, local: &mut PreaggCostMemo) {
    if shared {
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
pub(crate) fn nv(n: Option<&sift_abi::PgNode>, strip: bool) -> CPgNodeView {
    pg_node_view(n, strip)
}
#[inline]
unsafe fn derived_hdr_op(
    op: c_int,
    index: &HostRel,
    binding: &mut CSiftDerivedBase,
    hdr: &mut SiftDerivedLinkHeader,
) -> Result<(), SiftError> {
    unsafe {
        if op == 3 {
            pp_derived_identity(ptr::from_mut(binding).cast(), index.as_ptr().cast(), ptr::from_mut(hdr).cast())
        } else {
            pp_derived_note_unusable(index.as_ptr().cast(), ptr::from_mut(binding).cast(), ptr::from_mut(hdr).cast())
        }
    }
}
struct ScanQuals {
    clauses: Option<ptr::NonNull<sift_abi::PgList>>,
    param_atts: Vec<c_int>,
}
unsafe fn plan_scan_quals(quals: Option<&sift_abi::PgList>) -> Result<Option<ScanQuals>, SiftError> {
    unsafe {
        let quals = quals.map_or(ptr::null(), ptr::from_ref);
        let mut has_param = false;
        for q in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()) {
            let qv = nv(q.cast::<sift_abi::PgNode>().as_ref(), false);
            if qv.kind == 3 {
                continue;
            }
            if qv.kind != 1 && qv.kind != 2 {
                return Ok(None);
            }
            let rhs = pg_list_nth(qv.args.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr();
            if nv(rhs.cast::<sift_abi::PgNode>().as_ref(), false).kind == 6 {
                continue;
            }
            if nv(rhs.cast::<sift_abi::PgNode>().as_ref(), true).kind == 7 {
                has_param = true;
                continue;
            }
            return Ok(None);
        }
        if !has_param {
            return Ok(Some(ScanQuals { clauses: ptr::NonNull::new(quals.cast_mut()), param_atts: Vec::new() }));
        }
        let mut param_atts = Vec::new();
        let mut bound: *mut c_void = ptr::null_mut();
        for q in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()) {
            let qv = nv(q.cast::<sift_abi::PgNode>().as_ref(), false);
            if (qv.kind == 1 || qv.kind == 2)
                && nv(
                    pg_list_nth(qv.args.cast::<sift_abi::PgList>().as_ref(), 1)
                        .as_ptr()
                        .cast::<sift_abi::PgNode>()
                        .as_ref(),
                    false,
                )
                .kind
                    != 6
            {
                let Some(copy) = pp_expr_replace_rhs_placeholder(q)? else {
                    return Ok(None);
                };
                let lhs = nv(
                    pg_list_nth(qv.args.cast::<sift_abi::PgList>().as_ref(), 0)
                        .as_ptr()
                        .cast::<sift_abi::PgNode>()
                        .as_ref(),
                    true,
                );
                if lhs.kind == 5 && lhs.subkind > 0 {
                    param_atts.push(lhs.subkind);
                }
                bound = pg_lappend(bound.cast(), copy.cast())?.cast();
            } else {
                bound = pg_lappend(bound.cast(), q.cast())?.cast();
            }
        }
        Ok(Some(ScanQuals { clauses: ptr::NonNull::new(bound.cast()), param_atts }))
    }
}
pub(crate) unsafe fn scan_preds_inner(
    base: &sift_abi::HostRel,
    keys: &[sift_pg_sys::pg::ScanKeyData],
) -> Result<CSiftStoreQuals, SiftError> {
    unsafe {
        let nkeys = keys.len() as c_int;
        let mut cols = sift_r3_pg_scan_col_keys(base)?;
        let mut quals = CSiftStoreQuals { possible: true, ..Default::default() };
        let cap = (nkeys.max(0) as usize) * (1 + SIFT_COL_SHAPE_PREDS);
        quals.preds = pg_alloc_cur(cap.max(1) * size_of::<SiftColPred>(), false)?.cast();
        let mut poss = false;
        call_eb(|eb| {
            sift_rs_col_key_preds(keys.as_ptr().cast(), nkeys, (&raw mut cols).cast(), quals.preds, &mut poss, eb)
        })?;
        quals.possible = poss;
        quals.recheck = cols.recheck;
        quals.npreds = if quals.possible { sift_col_preds_keep(quals.preds, nkeys) } else { 0 };
        Ok(quals)
    }
}
pub(super) unsafe fn bindable_quals(
    heap: &HostRel,
    index: &HostRel,
    base: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    spec_in: &CSiftAggSpec,
    definition: &CSiftPreaggIndexSpec,
    cube_stats: &[CSiftPreaggCubeStats],
    family_meta: Option<&SiftPreaggFamilyMeta>,
    matched: &mut super::cost::CubeMatch,
) -> Result<bool, SiftError> {
    unsafe {
        let mut spec = spec_in;
        let mut opt_spec: CSiftAggSpec;
        let (mut opt_iq, mut opt_vq): (*mut c_void, *mut c_void) = (ptr::null_mut(), ptr::null_mut());
        let sr0 = &*spec;
        if !sr0.is_table && !sr0.derived_quals_implied {
            let (matched, opt_prune) = pp_agg_qual_plan_optional(
                ptr::from_ref(spec).cast(),
                base.as_ptr().cast(),
                ptr::addr_of_mut!(opt_iq).cast(),
                ptr::addr_of_mut!(opt_vq).cast(),
            )?;
            if matched {
                opt_spec = *sr0;
                opt_spec.indexqual = opt_iq;
                opt_spec.vqual = opt_vq;
                opt_spec.vqual_prune_n = opt_prune;
                spec = &opt_spec;
            }
        }
        let sr = &*spec;
        let mut match_spec = spec;
        let mut quals = CSiftStoreQuals { possible: true, ..Default::default() };
        let mut param_atts = Vec::new();
        if !sr.derived_quals_implied && (!sr.indexqual.is_null() || !sr.jsonqual.is_null()) {
            let Some(bound) = plan_scan_quals(sr.indexqual.cast::<sift_abi::PgList>().as_ref())? else {
                return Ok(false);
            };
            param_atts = bound.param_atts;
            let plan_quals = bound.clauses.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
            if sr.is_table {
                sift_r3_pg_store_compile_quals(
                    base.as_ptr().cast(),
                    ptr::from_ref(store),
                    plan_quals.cast(),
                    sr.jsonqual,
                    sift_host_current_mcxt(),
                    ptr::addr_of_mut!(quals),
                )?;
            } else {
                let mut keys: *mut c_void = ptr::null_mut();
                let nkeys = pp_agg_qual_scankeys(
                    base.as_ptr().cast(),
                    plan_quals.cast(),
                    sr.jsonqual.cast(),
                    ptr::addr_of_mut!(keys).cast(),
                )?;
                quals = scan_preds_inner(base, sift_pg_base::guard::opt_slice(keys.cast(), nkeys.max(0) as usize))?;
            }
        }
        if !quals.possible || quals.recheck {
            return Ok(false);
        }
        let mut preds = quals.preds;
        let mut npreds = quals.npreds;
        let schema = store.schema.cast::<sift_pg_table::col::api::SiftColSchema>();
        if !sr.derived_quals_implied && rel_info(Some(index), false)?.has_pred {
            let mut tmp: CSiftPreaggStored = sift_pg_base::zero::FromZeros::new_zeroed();
            tmp.index = index.as_ptr();
            if !sr.vqual.is_null() {
                match_spec = stored_residual_inner(&tmp, &*spec)?;
            }
            if npreds > 0 {
                let implied = sift_r3_pg_preagg_stored_implied_preds(
                    ptr::addr_of!(tmp).cast(),
                    base.as_ptr().cast(),
                    (*schema).cols(),
                    sift_pg_base::guard::opt_slice(preds, npreds as usize),
                )?;
                if !implied.is_null() {
                    let np = npreds as usize;
                    let kept = pg_alloc_cur(np * size_of::<SiftColPred>(), false)?.cast::<SiftColPred>();
                    let mut nkept = 0usize;
                    let cols = (*schema).cols_ptr();
                    for (k, &p) in sift_pg_base::guard::opt_slice(preds, np).iter().enumerate() {
                        let att = c_int::from((*cols.add(p.col as usize)).attno);
                        if !sift_f2e_pg_bms_is_member(k as c_int, implied) || (att > 0 && param_atts.contains(&att)) {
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
            base,
            store,
            definition,
            cube_stats,
            family_meta,
            sift_pg_base::guard::opt_slice(preds, npreds.max(0) as usize),
            sift_f2_agg::preagg::is_per_granule(def_ref.granularity, !def_ref.lookup_decl.is_null()),
            matched,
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
                (crate::host().sift_rs_r3_horizon_read_guard)(&*ctx.index, &mut guarded, eb);
            })?;
            let mut syn: sift_pg_f2_scope::preagg::corr::SiftPreaggCostSynopsisC =
                sift_pg_base::zero::FromZeros::new_zeroed();
            let mut has_syn = false;
            let mut meta: CSiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut header = SiftDerivedLinkHeader::default();
            let mut stats = CPreaggCubeStatsCache::default();
            let read_res = (|| -> Result<(), SiftError> {
                has_syn = pp_preagg_cost_synopsis_read_meta(
                    ctx.index.cast(),
                    ptr::from_mut(&mut syn).cast(),
                    ptr::addr_of_mut!(meta).cast(),
                )?;
                sift_pg_pp_note_stat(0);
                sift_rs_agg_preagg_cached_header(&*ctx.index, &meta, has_syn.then_some(&syn), &mut header, &mut stats)
            })();
            (crate::host().sift_horizon_read_unguard)(ctx.index, guarded);
            read_res?;
            let mut binding = CSiftDerivedBase::default();
            pp_derived_bound(ctx.heap.cast(), ctx.index.cast(), ctx.base.cast(), ptr::from_mut(&mut binding).cast())?;
            let mut identity = SiftDerivedLinkHeader::default();
            derived_hdr_op(3, &*ctx.index, &mut binding, &mut identity)?;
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
                let mut base_meta: CSiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
                pp_preagg_cost_synopsis_read_meta_2(ctx.base.cast(), ptr::addr_of_mut!(base_meta).cast())?;
                let bp = plan_cache_get(&*ctx.base.cast(), None, true, false)?;
                let mut bg = 0u32;
                if let Some(plan_view) = crate::views::PlanView::from_optional(bp.map(|p| p.as_ref())) {
                    for p in 0..plan_view.npartitions() {
                        let _ = plan_view.visit_parts(&*ctx.base.cast::<sift_abi::HostRel>(), p, |pd| {
                            bg = bg.wrapping_add(pd.ngranules);
                            core::ops::ControlFlow::Continue::<()>(())
                        })?;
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
                facts.manifest_lag = base_meta.manifest_version.saturating_sub(header.synced_base_manifest_version);
                facts.bytes = if gdb > 0 { gdb } else { header.total_derived_bytes };
                let def_p: *const CSiftPreaggIndexSpec = if !ctx.cached_def.is_null() {
                    ctx.cached_def
                } else {
                    pp_preagg_index_prepare(ctx.heap.cast(), ctx.index.cast(), ptr::from_mut(&mut binding).cast())?
                        .cast()
                };
                facts.definition = def_p as usize;
                facts.has_family_meta = false;
                facts.family_meta = sift_pg_base::zero::FromZeros::new_zeroed();
                if let Some(def_r) = def_p.as_ref()
                    && (meta.compat_flags & SIFT_F24_CUBE_FAMILY_META) != 0
                {
                    facts.has_family_meta = sift_rs_agg_preagg_cached_family_meta(
                        &*ctx.index,
                        &meta,
                        def_r.granularity == SIFT_PREAGG_GLOBAL as u32,
                        &mut facts.family_meta,
                    )?;
                }
            } else {
                derived_hdr_op(6, &*ctx.index, &mut binding, &mut header)?;
            }
            Ok(())
        });
    }
}
unsafe fn read_cost_facts(facts: &mut PreaggCostMemo, heap: &HostRel, index: &HostRel, base: &HostRel) {
    let mut ctx = ReadCostFactsCtx {
        facts,
        cached_def: facts.definition as *const CSiftPreaggIndexSpec,
        heap: heap.as_ptr(),
        index: index.as_ptr(),
        base: base.as_ptr().cast(),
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
            index.as_ptr(),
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
fn plan_memo_ctx() -> Result<(Option<ptr::NonNull<sift_abi::HostMemCtx>>, u64), SiftError> {
    let (mut plan, mut cx) = (0u64, ptr::null_mut());
    pg_try(|eb| unsafe { sift_rs_col_plan_cache_memo(&mut plan, &mut cx, eb) })?;
    Ok((ptr::NonNull::new(cx.cast()), plan))
}
pub(super) unsafe fn catalog_definition(
    heap: &HostRel,
    index: &HostRel,
    base: &HostRel,
    store: Option<ptr::NonNull<sift_pg_table::types::CSiftF2Store>>,
    local: &mut PreaggCostMemo,
) -> Result<(Option<ptr::NonNull<CSiftPreaggIndexSpec>>, bool), SiftError> {
    unsafe {
        let env = pg_env();
        let (cx, plan) = plan_memo_ctx()?;
        let ix_oid = index.oid();
        let base_oid = base.oid();
        let mut entry = memo_load_or_init(ix_oid, base_oid, env.inval, env.cid, cx.is_some(), plan, local);
        if entry.definition != 0 {
            return Ok((ptr::NonNull::new(entry.definition as *mut CSiftPreaggIndexSpec), true));
        }
        if entry.facts_loaded || !rel_base_ok_rs(heap, base)? {
            return Ok((None, false));
        }
        let target_cx = cx.map_or_else(|| sift_host_current_mcxt(), ptr::NonNull::as_ptr);
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(target_cx.cast());
        let prep_res = (|| -> Result<Option<*const CSiftPreaggIndexSpec>, SiftError> {
            let mut binding = derived_base_of_store(heap, index, base, store)?;

            for bit in bms_iter(binding.required.cast()) {
                let att = bit + FIRST_LOW_INVALID_HEAP_ATT;
                if att <= 0 || binding.leaf.is_null() || *binding.leaf.add(att as usize) < 0 {
                    return Ok(None);
                }
            }
            let def_p: *const CSiftPreaggIndexSpec = pp_preagg_index_prepare(
                heap.as_ptr().cast(),
                index.as_ptr().cast(),
                ptr::from_mut(&mut binding).cast(),
            )?
            .cast();
            Ok(Some(def_p))
        })();
        drop(old_mcxt);
        let Some(def_p) = prep_res? else {
            return Ok((None, false));
        };
        entry.definition = def_p as usize;
        memo_store(cx.is_some(), plan, &entry, local);
        Ok((ptr::NonNull::new(def_p.cast_mut()), true))
    }
}
pub(crate) unsafe fn cost_facts(
    heap: &HostRel,
    index: &HostRel,
    base: &sift_abi::HostRel,
    local: &mut PreaggCostMemo,
) -> Result<PreaggCostMemo, SiftError> {
    unsafe {
        let env = pg_env();
        let (cx, plan) = plan_memo_ctx()?;
        let ix_oid = index.oid();
        let base_oid = base.oid();
        let mut entry = memo_load_or_init(ix_oid, base_oid, env.inval, env.cid, cx.is_some(), plan, local);
        if !entry.facts_loaded {
            let target_cx = cx.map_or_else(|| sift_host_current_mcxt(), ptr::NonNull::as_ptr);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(target_cx.cast());
            read_cost_facts(&mut entry, heap, index, base);
            entry.facts_loaded = true;
            drop(_old_mcxt);
            memo_store(cx.is_some(), plan, &entry, local);
        }
        Ok(entry)
    }
}
pub fn sift_agg_derived_preagg_share(heap: &HostRel, index: &HostRel, base: &HostRel) -> Result<f64, SiftError> {
    let mut local = PreaggCostMemo::default();
    let facts = unsafe { cost_facts(heap, index, base, &mut local) }?;
    if !facts.ready || facts.base_rows == 0 {
        return Ok(0.0);
    }
    Ok(((facts.linked_rows as f64) / (facts.base_rows as f64)).min(1.0))
}
pub(crate) unsafe fn catalog_def_inner(
    heap: &HostRel,
    index: &HostRel,
    base: &sift_abi::HostRel,
) -> Result<Option<ptr::NonNull<CSiftPreaggIndexSpec>>, SiftError> {
    unsafe {
        let mut local = PreaggCostMemo::default();
        let store = store_open(base)?;
        Ok(catalog_definition(heap, index, base, store, &mut local)?.0)
    }
}
pub unsafe extern "C" fn sift_agg_derived_preagg_catalog_def(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
) -> *const CSiftPreaggIndexSpec {
    unsafe {
        run_pg_res(ptr::null(), || {
            Ok(catalog_def_inner(&*heap, &*index, &*base)?.map_or(ptr::null(), |d| d.as_ptr().cast_const()))
        })
    }
}
pub(crate) unsafe fn lookup_ready_inner(
    heap: &HostRel,
    index: &HostRel,
    base: &sift_abi::HostRel,
) -> Result<Option<ptr::NonNull<CSiftPreaggIndexSpec>>, SiftError> {
    unsafe {
        let mut local = PreaggCostMemo::default();
        let facts = cost_facts(heap, index, base, &mut local)?;
        Ok(ptr::NonNull::new(facts.definition as *mut CSiftPreaggIndexSpec).filter(|_| facts.ready))
    }
}
