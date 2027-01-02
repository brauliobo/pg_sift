use crate::common::{bms_is_subset, sift_agg_arms_noted, sift_derived_proj_orderable};
use crate::consts::{
    FIRST_LOW_INVALID_HEAP_ATTNO, RELKIND_INDEX, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_PROJLINK_HAS_WHERE_EXC,
};
use crate::leaf::pg_context::{sift_r3_pg_bms_add, sift_r3_pg_list_len};
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_cat_name, f2_op_strat, f2_rel_close, f2_rel_fields, f2_type_oid, scan, sift_f2as_advice,
    sift_f2as_derived_base, sift_f2as_derived_spec, sift_f2as_explain, sift_f2as_horizon_guard,
    sift_f2as_note_unusable, sift_f2as_or_consts, sift_f2as_path_key, sift_f2as_planner_keys,
    sift_f2as_quarantine_guard, sift_f2as_quarantine_planned, sift_f2as_quarantined, sift_f2as_refuse_candidate,
    sift_f2as_restriction, sift_f2as_varattnos,
};
use crate::leaf::scan_callbacks::sift_col_v2_ops;
use crate::leaf::trampolines::sift_agg_proj_plan_rest_rows;
use crate::preagg::core::abi::CSiftAggProjHost;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgBitmapset, SiftStatus};
use sift_pg_agg_exec::f2_proj::CSiftProjLink;
use sift_pg_agg_exec::misc::sift_enable_agg;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_scope::shared::CSiftDerivedBase;
use sift_pg_f2_storage::host::SiftDerivedLedger;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::derived::core::sift_proj_spec_uses;
use sift_pg_sys::pg::get_rel_relam;
use std::ffi::CString;
unsafe extern "C" {
    static sift_enable_scan: bool;
}
#[inline]
fn sift_cd_att_bit(att: i16) -> u64 {
    1u64 << ((att as u32) & 63)
}
/* ---- proj/plan_am.c & preagg_probe_first_granule ---- */
#[repr(C)]
pub(crate) struct F2AsProjPickCtx {
    index: *mut HostRel,
    base: *const u8,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    matched: bool,
}
#[repr(C)]
pub(crate) struct F2AsProjSrcCtx {
    index: *mut HostRel,
    base: *const u8,
    ledger: *mut SiftDerivedLedger,
    ready: bool,
}
pub(crate) unsafe fn f2as_proj_pick_cb_rs(arg: *mut F2AsProjPickCtx) {
    unsafe {
        let ctx = &mut *arg;
        let base_ref = &*ctx.base.cast::<CSiftDerivedBase>();
        let base_rel: *mut c_void = base_ref.rel.cast();
        let mut h: CSiftAggProjHost = sift_pg_base::zero::FromZeros::new_zeroed();
        h.rel = base_rel.cast();
        h.store = base_ref.store.cast();
        h.derived = ctx.index.cast();
        pg_global::call(|eb| {
            let (status, rfr_fields) = f2_rel_fields(base_rel.cast(), false, eb);
            if status != SiftStatus::Ok {
                return sift_abi::SiftStatus::from_u32(eb.status);
            }
            if rfr_fields.kind as core::ffi::c_char == RELKIND_INDEX as core::ffi::c_char {
                let heap = crate::leaf::pg_req::f2_rel_open(2, rfr_fields.heap_oid, 0, eb);
                if heap.is_null() {
                    return sift_abi::SiftStatus::from_u32(eb.status);
                }
                h.heap = heap.cast();
            }
            let mut gr1 = expr::F2AsHorizonGuard { release: false, relation: base_rel.cast(), ..Default::default() };
            let _ = sift_f2as_horizon_guard(&mut gr1, eb);
            let bg = gr1.guarded;
            let mut gr2 = expr::F2AsHorizonGuard { release: false, relation: ctx.index.cast(), ..Default::default() };
            let _ = sift_f2as_horizon_guard(&mut gr2, eb);
            let dg = gr2.guarded;
            let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
            let ready = (sift_pg_f2_storage::host::bindings().preagg.read_ready_ledger)(
                &*ctx.index,
                ctx.base.cast(),
                &mut ledger,
                true,
            );
            if let Err(error) = &ready {
                sift_pg_base::guard::write_error(eb, error);
            }
            if let Ok(ready) = ready {
                ctx.matched = ready;
                if ctx.matched {
                    let (_, ir) = f2_rel_fields(ctx.index, false, eb);
                    *ctx.rest = sift_agg_proj_plan_rest_rows(h, ir.name.cast(), ctx.all);
                } else {
                    let mut ur = expr::F2AsNoteUnusable {
                        relation: ctx.index.cast(),
                        base: ctx.base.cast_mut(),
                        reason: (&raw mut ledger).cast(),
                    };
                    let _ = sift_f2as_note_unusable(&mut ur, eb);
                }
            }
            let mut ugr = expr::F2AsHorizonGuard { release: true, guarded: dg, relation: ctx.index.cast() };
            let _ = sift_f2as_horizon_guard(&mut ugr, eb);
            ugr.guarded = bg;
            ugr.relation = base_rel.cast();
            let _ = sift_f2as_horizon_guard(&mut ugr, eb);
            if !h.heap.is_null() {
                let _ = f2_rel_close(2, h.heap, 0, eb);
            }
            sift_abi::SiftStatus::from_u32(eb.status)
        });
    }
}
pub(crate) unsafe fn f2as_proj_src_cb_rs(arg: *mut F2AsProjSrcCtx) {
    unsafe {
        let c = &mut *arg;
        let ledger = &mut *c.ledger;
        c.ready = pg_global::result_out(false, |ready| {
            *ready = (sift_pg_f2_storage::host::bindings().preagg.read_ready_ledger)(
                &*c.index,
                c.base.cast(),
                ledger,
                false,
            )?;
            Ok(())
        });
    }
}
use crate::common::call_eb;
use sift_host::SiftError;
use sift_pg_base::pg::{error::pg_try, mem::alloc_typed, try_call::pg_try_call};
crate::scan::pg_safe_fns! {
    planner_relation(rel: &HostRel) -> Result<expr::F2AsRelInfo, SiftError> => {
    let mut info = expr::F2AsRelInfo { relation: rel.as_ptr(), ..Default::default() };
    pg_try(|eb| { crate::leaf::pg_req::sift_f2as_rel_info(&mut info, eb) })?;
    Ok(info)
    };
}
crate::scan::pg_safe_fns! {
    planner_index(index: &HostRel) -> Result<expr::F2AsIndexInfo, SiftError> => {
    let mut info = expr::F2AsIndexInfo { index: index.as_ptr(), ..Default::default() };
    pg_try(|eb| { crate::leaf::pg_req::sift_f2as_index_info(&mut info, eb) })?;
    Ok(info)
    };
}
pub fn sift_r3_pg_proj_am_indexes(rel: &sift_abi::HostRel) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut idxs = ptr::null_mut();
        let am = (*(crate::host().sift_catalog)()).proj_am;
        if !(sift_enable_agg.load(core::sync::atomic::Ordering::Relaxed) && sift_enable_scan && am != 0) {
            return Ok(idxs);
        }
        let list = planner_relation(rel)?.indexes;
        for ix in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(list.cast()) {
            let ir = planner_index(&*ix.cast())?;
            if ir.access_method != am || ir.hypothetical {
                continue;
            }
            if ir.predicate_ok {
                let next_idxs = pg_try_call(|| sift_pg_base::pg::server::lappend(idxs.cast(), ix.cast()))?;
                idxs = next_idxs.cast();
            } else if sift_agg_arms_noted() {
                let mut cand = crate::preagg::core::abi::CSiftRefusalCandidate {
                    indexoid: ir.oid,
                    amoid: ir.access_method,
                    cube_ordinal: -1,
                    _pad0: 0,
                    coverage: -1.0,
                    linked_ratio: -1.0,
                };
                let name = call_eb(|eb| f2_cat_name(0, ir.oid, 0, ptr::null_mut(), eb))?;
                let mut rf = expr::F2AsRefuseCandidate { context: (&raw mut cand).cast(), candidate: name.cast() };
                pg_try(|eb| sift_f2as_refuse_candidate(&mut rf, eb))?;
            }
        }
        Ok(idxs)
    }
}
crate::scan::pg_safe_fns! {
    pub sift_r3_pg_proj_am_base_index(rel: &sift_abi::HostRel, base: &sift_abi::HostRel,) -> Result<*mut c_void, SiftError> => {
    {
        let br_fields = crate::common::relation_fields(base)?;
        let rr = planner_relation(rel)?;
        let want_oid = br_fields.oid;
        let list = rr.indexes;
        for ix in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(list.cast()) {
            let ir = planner_index(&*ix.cast())?;
            if ir.oid == want_oid && ir.predicate_ok {
                return Ok(ix);
            }
        }
        Ok(ptr::null_mut())
    }
    };
}
enum QuarWork<'a> {
    Pick(&'a mut F2AsProjPickCtx),
    Src(&'a mut F2AsProjSrcCtx),
}
crate::scan::pg_safe_fns! {
    proj_quar_guard(idx: &HostRel, work: QuarWork<'_>, why: &'static core::ffi::CStr) -> Result<bool, SiftError> => {
    let (callback, state): (*mut c_void, *mut c_void) = match work {
        QuarWork::Pick(ctx) => (cbs_ext().pick_projection.cast(), ptr::from_mut(ctx).cast()),
        QuarWork::Src(ctx) => (cbs_ext().projection_source.cast(), ptr::from_mut(ctx).cast()),
    };
    let mut gr = expr::F2AsQuarantineGuard {
        relation: idx.as_ptr().cast(),
        callback: callback.cast(),
        state: state.cast(),
        message: why.as_ptr().cast_mut(),
        ..Default::default()
    };
    pg_try(|eb| { sift_f2as_quarantine_guard(&mut gr, eb) })?;
    Ok(gr.allowed)
    };
}
crate::scan::pg_safe_fns! {
    pub sift_r3_pg_proj_am_pick(idx: &HostRel, base: &crate::preagg::core::abi::CSiftDerivedBase, cols: &sift_pg_agg_exec::f2_proj::CSiftProjColumns, spec: &mut sift_pg_agg_exec::f2_proj::CSiftProjSpec, all: f64, rest: &mut f64,) -> Result<bool, SiftError> => {
    let base = ptr::from_ref(base).cast::<u8>();
    let cols = ptr::from_ref(cols).cast::<c_void>();
    let spec = ptr::from_mut(spec).cast::<sift_abi::handles::SiftAggSpec>();
    let rest = ptr::from_mut(rest);
    {
        let mut qr = expr::F2AsQuarantined { relation: idx.as_ptr().cast(), ..Default::default() };
        pg_try(|eb| sift_f2as_quarantined(&mut qr, eb))?;
        if qr.quarantined {
            let mut pr = expr::F2AsQuarantinePlanned { relation: idx.as_ptr().cast() };
            pg_try(|eb| sift_f2as_quarantine_planned(&mut pr, eb))?;
            return Ok(false);
        }
        let mut psr = expr::F2AsDerivedSpec {
            relation: idx.as_ptr().cast(),
            base: base.cast_mut(),
            spec: crate::common::host_arg(cols),
            options: spec.cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_derived_spec(&mut psr, eb))?;
        if !psr.valid {
            return Ok(false);
        }
        let mut ctx = F2AsProjPickCtx { index: idx.as_ptr(), base, cols, spec: spec.cast(), all, rest, matched: false };

        Ok(proj_quar_guard(idx, QuarWork::Pick(&mut ctx), c"could not be inspected during planning")? && ctx.matched)
    }
    };
}
pub(crate) fn open_projection_source(proj_ctx: &mut crate::proj::ctx_key::CSiftAggProjCtx) -> Result<bool, SiftError> {
    unsafe {
        let h = &*proj_ctx.h;
        let idx = h.derived;
        let heap = if !h.heap.is_null() { h.heap } else { h.rel };
        let mut base = CSiftDerivedBase::default();
        let mut br = expr::F2AsDerivedBase {
            base: (&raw mut base).cast(),
            relation: heap.cast(),
            spec: idx.cast(),
            ledger: h.rel.cast(),
            context: h.store.cast(),
        };
        pg_try(|eb| sift_f2as_derived_base(&mut br, eb))?;
        let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut sc =
            F2AsProjSrcCtx { index: idx.cast(), base: (&raw const base).cast(), ledger: &raw mut ledger, ready: false };
        if !proj_quar_guard(&*idx.cast(), QuarWork::Src(&mut sc), c"could not be opened during execution")? || !sc.ready
        {
            return Ok(false);
        }
        let ln = ledger.records.count();
        let parts_arr = alloc_typed::<CSiftPartDesc>(ln.max(1) as usize, false)?;
        let links_arr = alloc_typed::<CSiftProjLink>(ln.max(1) as usize, false)?;
        let src_ref = &mut *proj_ctx.src;
        src_ref.rel = idx.cast();
        src_ref.parts.parts = parts_arr;
        src_ref.parts.links = links_arr;
        let mut psr = expr::F2AsDerivedSpec {
            relation: idx.cast(),
            base: (&raw mut base).cast(),
            spec: (&raw mut proj_ctx.cols).cast(),
            options: (&raw mut src_ref.spec).cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_derived_spec(&mut psr, eb))?;
        if !psr.valid {
            return Ok(false);
        }
        let rfr = crate::common::relation_fields(&*idx.cast())?;
        let name_bytes = sift_pg_base::cstr::cstr_bytes(rfr.name.cast::<c_char>());
        let copy_n = name_bytes.len().min(63);
        sift_pg_base::guard::copy_opt(name_bytes.as_ptr(), src_ref.name.as_mut_ptr().cast(), copy_n);
        src_ref.name[copy_n] = 0;
        let links_sl = sift_pg_base::guard::opt_slice_mut(links_arr, ledger.records.len());
        let parts_sl = sift_pg_base::guard::opt_slice_mut(parts_arr, ledger.records.len());
        let mut nparts = 0usize;
        for (dst_link, r) in links_sl.iter_mut().zip(ledger.records.iter()) {
            let link = r.link;
            *dst_link = CSiftProjLink {
                src_gen: link.src_gen,
                proj_gen: link.derived_gen,
                src_dv_gen: link.src_dv_gen,
                src_ndead: link.src_ndead,
                flags: if link.flags & SIFT_DERIVED_HAS_WHERE_EXC != 0 { SIFT_PROJLINK_HAS_WHERE_EXC } else { 0 },
            };
            if link.derived_gen != 0 {
                parts_sl[nparts] = (&raw const r.part).cast::<CSiftPartDesc>().read();
                nparts += 1;
            }
        }
        src_ref.parts.nparts = nparts as c_int;
        src_ref.parts.nlinks = ln.max(0);
        if nparts > 1 {
            sift_host::sort::sort_by_key(&mut parts_sl[..nparts], |d| d.part_gen);
        }
        let mut pr = ptr::null_mut::<PgBitmapset>();
        let mut pv = expr::F2AsVarattnos { expression: rfr.predicate.cast(), attributes: (&raw mut pr).cast() };
        pg_try(|eb| sift_f2as_varattnos(&mut pv, eb))?;
        let store_ref = &*base.store.cast::<sift_pg_table::types::CSiftF2Store>();
        let base_leaf = sift_pg_base::guard::opt_slice(base.leaf, store_ref.natts.max(0) as usize + 1);
        let leaf_attno = sift_pg_base::guard::opt_slice(store_ref.leaf_attno, store_ref.ncols.max(0) as usize);
        let mut pbl = 0u64;
        for bit in sift_pg_base::pg::ast::bms_iter(pr.cast()) {
            let lf = base_leaf[(bit + FIRST_LOW_INVALID_HEAP_ATTNO) as usize] as usize;
            pbl |= sift_cd_att_bit(leaf_attno[lf]);
        }
        let mut abl = pbl;
        for (i, used) in sift_proj_spec_uses(&src_ref.spec, &proj_ctx.cols).into_iter().enumerate() {
            if used {
                abl |= sift_cd_att_bit(leaf_attno[i]);
            }
        }
        let mut kbl = pbl;
        for k in 0..src_ref.spec.nkeys.max(0) as usize {
            kbl |= sift_cd_att_bit(leaf_attno[src_ref.spec.key[k].leaf as usize]);
        }
        src_ref.att_bloom = abl;
        src_ref.key_bloom = kbl;
        Ok(true)
    }
}
pub fn sift_agg_proj_am_explain(idx: &HostRel, es: &sift_abi::PgExplainState, mut used: c_int) {
    unsafe {
        pg_global::call(|eb| {
            if used < 0 {
                let mut qr = expr::F2AsQuarantined { relation: idx.as_ptr().cast(), ..Default::default() };
                let _ = sift_f2as_quarantined(&mut qr, eb);
                if qr.quarantined {
                    used = 0;
                }
            }
            if used < 0 {
                match (sift_pg_f2_storage::host::bindings().preagg.count_derived_payloads)(&*idx) {
                    Ok(count) => used = count,
                    Err(error) => return sift_pg_base::guard::write_error(eb, &error),
                }
            }
            let (_, rfr) = f2_rel_fields(idx.as_ptr(), false, eb);
            let mut er = expr::F2AsExplain { parts: used, name: rfr.name.cast(), state: es.as_ptr().cast() };
            sift_f2as_explain(&mut er, eb)
        });
    }
}
crate::scan::pg_safe_fns! {
    f2as_cov_proj_base(rel: &HostRel, req: Option<&mut PgBitmapset>) -> Result<*const c_char, SiftError> => {
    let req = req.map_or(ptr::null_mut(), ptr::from_mut);
    {
        let col_am = (*(crate::host().sift_catalog)()).col_am;
        let v2_major = sift_col_v2_ops.major;
        let list = planner_relation(rel)?.indexes;
        for ix in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(list.cast()) {
            let ir = planner_index(&*ix.cast())?;
            if ir.access_method != col_am || !ir.no_predicate || ir.hypothetical {
                continue;
            }
            let mut er_index1: i32 = Default::default();
            pg_try(|eb| scan::sift_pg_f2scan_col_index_oid_engine(ir.oid, &raw mut er_index1, eb))?;
            if er_index1 != i32::from(v2_major) {
                continue;
            }
            let mut at = ptr::null_mut();
            for &kv in sift_pg_base::guard::opt_slice(ir.keys.cast::<i16>(), ir.columns.max(0) as usize) {
                if kv > 0 {
                    at = call_eb(|eb| sift_r3_pg_bms_add(ptr::null_mut(), at, i32::from(kv), eb))?;
                }
            }
            if bms_is_subset(req, at) {
                return Ok(call_eb(|eb| f2_cat_name(0, ir.oid, 0, ptr::null_mut(), eb))?.cast());
            }
        }
        Ok(ptr::null())
    }
    };
}
pub fn sift_r3_pg_proj_index_advice(
    root: &mut sift_abi::HostPlannerInfo,
    rel: &HostRel,
    table: u32,
) -> Result<(), SiftError> {
    let root = ptr::from_mut(root);
    unsafe {
        let mut rtr = expr::F2AsPlannerKeys { root: root.cast(), ..Default::default() };
        let relr = planner_relation(rel)?;
        pg_try(|eb| sift_f2as_planner_keys(&mut rtr, eb))?;
        let qpk = rtr.pathkeys;
        let qpk_iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(qpk.cast());
        if qpk_iter.len() as c_int > cbs_ext().max_keys {
            return Ok(());
        }
        let mut keys = String::new();
        let mut req: *mut PgBitmapset = ptr::null_mut();
        for pk in qpk_iter {
            let mut pkr = expr::F2AsPathKey { key: pk.cast(), ..Default::default() };
            pg_try(|eb| sift_f2as_path_key(&mut pkr, eb))?;
            if sift_r3_pg_list_len(pkr.members.cast::<sift_abi::PgList>().as_ref()) != 1 || pkr.expression.is_null() {
                return Ok(());
            }
            let vr = crate::scan::zones_dyn::read_node(pkr.expression.cast::<sift_abi::PgNode>().as_ref())?;
            if vr.kind != 3
                || vr.identifier != relr.relid
                || vr.attribute <= 0
                || !sift_derived_proj_orderable(vr.type_id, pkr.collation)
            {
                return Ok(());
            }
            let fr_oid = call_eb(|eb| f2_type_oid(9, vr.type_id, ptr::null_mut(), eb))?;
            if pkr.family != fr_oid {
                return Ok(());
            }
            let anr_p = call_eb(|eb| f2_cat_name(1, table, vr.attribute, ptr::null_mut(), eb))?;
            let qir_p = call_eb(|eb| f2_cat_name(2, 0, 0, anr_p.cast(), eb))?;
            let qn = sift_pg_base::cstr::cstr_lossy(qir_p.cast::<c_char>());
            if !keys.is_empty() {
                keys.push_str(", ");
            }
            keys.push_str(&qn);
            if pkr.descending {
                keys.push_str(" DESC");
            }
            keys.push_str(if pkr.nulls_first { " NULLS FIRST" } else { " NULLS LAST" });
            req = call_eb(|eb| sift_r3_pg_bms_add(ptr::null_mut(), req, vr.attribute, eb))?;
        }
        if qpk.is_null() && !rtr.limit.is_null() {
            let bri = relr.restrictions;
            for ri in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(bri.cast()) {
                let mut cr = expr::F2AsRestriction { restriction: ri.cast(), ..Default::default() };
                pg_try(|eb| sift_f2as_restriction(&mut cr, eb))?;
                let mut ocr = expr::F2AsOrConsts { expression: cr.clause.cast(), ..Default::default() };
                pg_try(|eb| sift_f2as_or_consts(&mut ocr, eb))?;
                if ocr.column.is_null() {
                    continue;
                }
                let vr = crate::scan::zones_dyn::read_node(ocr.column.cast::<sift_abi::PgNode>().as_ref())?;
                if vr.identifier != relr.relid
                    || vr.attribute <= 0
                    || !sift_derived_proj_orderable(vr.type_id, vr.collation)
                {
                    continue;
                }
                let fr_oid = call_eb(|eb| f2_type_oid(9, vr.type_id, ptr::null_mut(), eb))?;
                if call_eb(|eb| f2_op_strat(ocr.type_id, fr_oid, eb))? == 0 {
                    continue;
                }
                let sgl_ptr0 = pg_try_call(|| sift_pg_base::pg::externs::bms_make_singleton(vr.attribute))?;
                if !f2as_cov_proj_base(rel, sgl_ptr0.cast::<PgBitmapset>().as_mut())?.is_null()
                    || get_rel_relam(table) == (*(crate::host().sift_catalog)()).tbl_am
                {
                    let anr_p = call_eb(|eb| f2_cat_name(1, table, vr.attribute, ptr::null_mut(), eb))?;
                    let qir_p = call_eb(|eb| f2_cat_name(2, 0, 0, anr_p.cast(), eb))?;
                    keys.push_str(&sift_pg_base::cstr::cstr_lossy(qir_p.cast::<c_char>()));
                    req = call_eb(|eb| sift_r3_pg_bms_add(ptr::null_mut(), req, vr.attribute, eb))?;
                    break;
                }
            }
        }
        if keys.is_empty() {
            return Ok(());
        }
        let is_tbl = get_rel_relam(table) == (*(crate::host().sift_catalog)()).tbl_am;
        let base = if is_tbl { ptr::null() } else { f2as_cov_proj_base(rel, req.as_mut())? };
        if !is_tbl && base.is_null() {
            return Ok(());
        }
        let qr_p = call_eb(|eb| f2_cat_name(3, table, 0, ptr::null_mut(), eb))?;
        let tq = sift_pg_base::cstr::cstr_lossy(qr_p.cast::<c_char>());
        let base_clause = if !base.is_null() {
            let ql_p = call_eb(|eb| f2_cat_name(4, 0, 0, crate::common::host_arg(base), eb))?;
            format!(", base = {}", sift_pg_base::cstr::cstr_lossy(ql_p.cast::<c_char>()))
        } else {
            String::new()
        };
        let ddl = CString::new(format!(
            "CREATE INDEX ON {tq} USING sift_proj ({keys}) WITH (include = 'explicit'{base_clause})"
        ))
        .unwrap_or_default();
        let mut adv =
            expr::F2AsAdvice { relid: table, rows: relr.rows as i64, reason: crate::common::host_arg(ddl.as_ptr()) };
        pg_try(|eb| sift_f2as_advice(&mut adv, eb))?;
    }
    Ok(())
}
