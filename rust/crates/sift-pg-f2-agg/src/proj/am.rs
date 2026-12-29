use crate::common::{
    bms_is_subset, bms_next_member, get_rel_relam, sift_agg_arms_noted, sift_derived_proj_orderable,
};
use crate::consts::{
    FIRST_LOW_INVALID_HEAP_ATTNO, RELKIND_INDEX, SIFT_DERIVED_HAS_WHERE_EXC,
    SIFT_PROJLINK_HAS_WHERE_EXC,
};
use crate::leaf::pg_context::{sift_r3_pg_bms_add, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_cat_name, f2_op_strat, f2_palloc_in, f2_rel_close, f2_rel_fields,
    f2_type_oid, scan, sift_f2as_advice, sift_f2as_catalog_name, sift_f2as_derived_base,
    sift_f2as_derived_ready, sift_f2as_derived_spec, sift_f2as_explain, sift_f2as_horizon_guard,
    sift_f2as_index_info, sift_f2as_node_info, sift_f2as_note_unusable, sift_f2as_or_consts,
    sift_f2as_path_key, sift_f2as_planner_keys, sift_f2as_quarantine_guard,
    sift_f2as_quarantine_planned, sift_f2as_quarantined, sift_f2as_refuse_candidate,
    sift_f2as_rel_info, sift_f2as_restriction, sift_f2as_type_oid, sift_f2as_varattnos,
};
use crate::leaf::trampolines::sift_agg_proj_plan_rest_rows;
use crate::preagg::core::abi::CSiftAggProjHost;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, PgBitmapset, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::CSiftProjLink;
use sift_pg_agg_exec::misc::sift_enable_agg;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_scope::{scope::store::abi::CDerivedLedger, shared::CSiftDerivedBase};
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::derived::core::sift_proj_spec_uses;
use sift_pg_f2_storage::storage::root::ops::sift_col_v2_ops;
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
struct F2AsProjPickCtx {
    index: *mut HostRel,
    base: *const u8,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    matched: bool,
}
#[repr(C)]
struct F2AsProjSrcCtx {
    index: *mut HostRel,
    base: *const u8,
    ledger: *mut c_void,
    ready: bool,
}
pub(crate) unsafe fn f2as_proj_pick_cb_rs(arg: *mut c_void) {
    unsafe {
        let ctx = &mut *arg.cast::<F2AsProjPickCtx>();
        let base_rel: *mut c_void = (*ctx.base.cast::<CSiftDerivedBase>()).rel.cast();
        let base_store: *mut sift_pg_table::types::CSiftF2Store =
            (*ctx.base.cast::<CSiftDerivedBase>()).store.cast();
        let mut h = MaybeUninit::<CSiftAggProjHost>::zeroed();
        let hp = h.as_mut_ptr();
        {
            (*hp).rel = base_rel.cast();
            (*hp).store = base_store;
            (*hp).derived = ctx.index.cast();
            pg_global::call(|eb| {
                let (status, rfr_fields) =
                    crate::leaf::pg_req::f2_rel_fields(base_rel.cast(), false, eb);
                if status != SiftStatus::Ok {
                    return crate::common::err_status(eb);
                }
                if rfr_fields.kind as core::ffi::c_char == RELKIND_INDEX as core::ffi::c_char {
                    let mut hor_ptr0: *mut u8 = core::ptr::null_mut();
                    if scan::sift_pg_f2scan_relation_open(
                        (&raw mut hor_ptr0).cast(),
                        rfr_fields.heap_oid,
                        0,
                        2,
                        eb,
                    ) != SiftStatus::Ok
                    {
                        return crate::common::err_status(eb);
                    }
                    (*hp).heap = hor_ptr0.cast();
                }
                let mut gr1 = sift_pg_base::req!(expr::F2AsHorizonGuard; release: false, relation: (base_rel).cast());
                let _ = sift_f2as_horizon_guard(&mut gr1, eb);
                let bg = gr1.guarded;
                let mut gr2 = sift_pg_base::req!(expr::F2AsHorizonGuard; release: false, relation: (ctx.index).cast());
                let _ = sift_f2as_horizon_guard(&mut gr2, eb);
                let dg = gr2.guarded;
                let mut ledger: CDerivedLedger = core::mem::zeroed();
                let mut lr = sift_pg_base::req!(expr::F2AsDerivedReady; strict: true, force: false, relation: (ctx.index).cast(), base: (ctx.base.cast_mut()).cast(), ledger: (&raw mut ledger).cast());
                if sift_f2as_derived_ready(&mut lr, eb) == SiftStatus::Ok {
                    ctx.matched = lr.ready;
                    if ctx.matched {
                        let (_, ir) = f2_rel_fields(ctx.index, false, eb);
                        *ctx.rest = sift_agg_proj_plan_rest_rows(*hp, ir.name.cast(), ctx.all);
                    } else {
                        let mut ur = expr::F2AsNoteUnusable {
                            relation: (ctx.index).cast(),
                            base: (ctx.base.cast_mut()).cast(),
                            reason: (&raw mut ledger).cast(),
                        };
                        let _ = sift_f2as_note_unusable(&mut ur, eb);
                    }
                }
                let mut ugr = expr::F2AsHorizonGuard {
                    release: true,
                    guarded: dg,
                    relation: (ctx.index).cast(),
                };
                let _ = sift_f2as_horizon_guard(&mut ugr, eb);
                ugr.guarded = bg;
                ugr.relation = base_rel.cast();
                let _ = sift_f2as_horizon_guard(&mut ugr, eb);
                if !(*hp).heap.is_null() {
                    let _ = f2_rel_close(2, (*hp).heap, 0, eb);
                }
                crate::common::err_status(eb)
            });
        }
    }
}
pub(crate) unsafe fn f2as_proj_src_cb_rs(arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<F2AsProjSrcCtx>() };
    let mut lr = sift_pg_base::req!(expr::F2AsDerivedReady; strict: false, force: false, relation: (c.index).cast(), base: (c.base.cast_mut()).cast(), ledger: (c.ledger).cast());
    unsafe { pg_global::call(|eb| sift_f2as_derived_ready(&mut lr, eb)) };
    c.ready = lr.ready;
}
unsafe fn f2_rel_index_list(
    rel: *const sift_abi::HostRel,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::PgList {
    let (st, rr) = unsafe { expr::read_rel_info(rel.cast_mut().cast(), err) };
    if st == SiftStatus::Ok {
        rr.indexes.cast()
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_r3_pg_proj_am_indexes(
    rel: *const sift_abi::HostRel,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let mut idxs = ptr::null_mut();
        let am = { (*(crate::host().sift_catalog)()).proj_am };
        if !(sift_enable_agg.load(core::sync::atomic::Ordering::Relaxed)
            && { sift_enable_scan }
            && am != 0)
        {
            return idxs;
        }
        let list = { f2_rel_index_list(rel, err) };
        for i in 0..sift_r3_pg_list_len(list) {
            let ix = { sift_r3_pg_list_nth(list, i) };
            let (st, ir) = { expr::read_index_info(ix.cast(), err) };
            if st != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if ir.access_method != am || ir.hypothetical {
                continue;
            }
            if ir.predicate_ok {
                let mut ar_ptr0: *mut core::ffi::c_void = (idxs).cast();
                if {
                    scan::sift_pg_f2scan_memory_context_switch_to_1_0(
                        (&raw mut ar_ptr0).cast(),
                        ix.cast(),
                        Default::default(),
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return ptr::null_mut();
                }
                idxs = ar_ptr0;
            } else if sift_agg_arms_noted() {
                let mut cand = crate::preagg::core::abi::CSiftRefusalCandidate {
                    indexoid: ir.oid,
                    amoid: ir.access_method,
                    cube_ordinal: -1,
                    _pad0: 0,
                    coverage: -1.0,
                    linked_ratio: -1.0,
                };
                let mut nr = sift_pg_base::req!(expr::F2AsCatalogName; kind: 0, oid: ir.oid);
                let _ = sift_f2as_catalog_name(&mut nr, err);
                let mut rf = expr::F2AsRefuseCandidate {
                    context: (&raw mut cand).cast(),
                    candidate: nr.result.cast(),
                };
                let _ = sift_f2as_refuse_candidate(&mut rf, err);
            }
        }
        idxs
    }
}
pub unsafe fn sift_r3_pg_proj_am_base_index(
    rel: *const sift_abi::HostRel,
    heap: *mut HostRel,
    base: *mut u8,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        if base.is_null() || base == heap.cast() {
            return ptr::null_mut();
        }
        let mut rr = sift_pg_base::req!(expr::F2AsRelInfo; relation: (rel.cast_mut()).cast());
        let (status, br_fields) = { crate::leaf::pg_req::f2_rel_fields(base.cast(), false, err) };
        if status != SiftStatus::Ok || { sift_f2as_rel_info(&mut rr, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let want_oid = br_fields.oid;
        let list = rr.indexes;
        let n = { sift_r3_pg_list_len(list.cast()) };
        for i in 0..n {
            let ix = { sift_r3_pg_list_nth(list.cast(), i) };
            let mut ir = sift_pg_base::req!(expr::F2AsIndexInfo; index: (ix).cast());
            if { sift_f2as_index_info(&mut ir, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if ir.oid == want_oid && ir.predicate_ok {
                return ix;
            }
        }
        ptr::null_mut()
    }
}
unsafe fn proj_quar_guard(
    idx: *mut HostRel,
    callback: *mut c_void,
    ctx: *mut c_void,
    why: &'static core::ffi::CStr,
    err: &mut SiftErrBuf,
) -> bool {
    let mut gr = sift_pg_base::req!(expr::F2AsQuarantineGuard; relation: (idx).cast(), callback: callback.cast(), state: (ctx).cast(), message: (why.as_ptr().cast_mut()).cast());
    unsafe { sift_f2as_quarantine_guard(&mut gr, err) == SiftStatus::Ok && gr.allowed }
}
pub unsafe fn sift_r3_pg_proj_am_pick(
    idx: *mut HostRel,
    base: *const u8,
    cols: *const c_void,
    spec: *mut sift_abi::handles::SiftAggSpec,
    all: f64,
    rest: *mut f64,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut qr = sift_pg_base::req!(expr::F2AsQuarantined; relation: (idx).cast());
        if { sift_f2as_quarantined(&mut qr, err) } != SiftStatus::Ok {
            return false;
        }
        if qr.quarantined {
            let mut pr = expr::F2AsQuarantinePlanned {
                relation: (idx).cast(),
            };
            let _ = { sift_f2as_quarantine_planned(&mut pr, err) };
            return false;
        }
        let mut psr = sift_pg_base::req!(expr::F2AsDerivedSpec; relation: (idx).cast(), base: (base.cast_mut()).cast(), spec: (cols.cast_mut()).cast(), options: (spec).cast());
        if { sift_f2as_derived_spec(&mut psr, err) } != SiftStatus::Ok || !psr.valid {
            return false;
        }
        let mut ctx = F2AsProjPickCtx {
            index: idx,
            base,
            cols,
            spec: spec.cast(),
            all,
            rest,
            matched: false,
        };
        {
            proj_quar_guard(
                idx,
                cbs_ext().pick_projection.cast(),
                (&raw mut ctx).cast(),
                c"could not be inspected during planning",
                err,
            ) && ctx.matched
        }
    }
}
pub(crate) unsafe fn f2_proj_am_source_err(
    ctx: *mut c_void,
    src: *mut u8,
    err: &mut SiftErrBuf,
) -> bool {
    let proj_ctx = ctx.cast::<crate::proj::ctx_key::CSiftAggProjCtx>();

    unsafe {
        let h: *const CSiftAggProjHost = (*proj_ctx).h.cast();
        let idx = (*h).derived;
        let heap = if !(*h).heap.is_null() {
            (*h).heap
        } else {
            (*h).rel
        };
        let mut base = CSiftDerivedBase::default();
        let mut br = expr::F2AsDerivedBase {
            base: (&raw mut base).cast(),
            relation: heap.cast(),
            spec: idx.cast(),
            ledger: (*h).rel.cast(),
            context: (*h).store.cast(),
        };
        if sift_f2as_derived_base(&mut br, err) != SiftStatus::Ok {
            return false;
        }
        let mut ledger: CDerivedLedger = core::mem::zeroed();
        let mut sc = F2AsProjSrcCtx {
            index: idx.cast(),
            base: (&raw const base).cast(),
            ledger: (&raw mut ledger).cast(),
            ready: false,
        };
        if !{
            proj_quar_guard(
                idx.cast(),
                cbs_ext().projection_source.cast(),
                (&raw mut sc).cast(),
                c"could not be opened during execution",
                err,
            )
        } || !sc.ready
        {
            return false;
        }
        let ln: c_int = ledger.n;
        let parts_arr = f2_palloc_in(
            ptr::null_mut(),
            ln.max(1) as usize * size_of::<CSiftPartDesc>(),
            false,
            err,
        )
        .cast::<CSiftPartDesc>();
        let links_arr = f2_palloc_in(
            ptr::null_mut(),
            ln.max(1) as usize * size_of::<CSiftProjLink>(),
            false,
            err,
        )
        .cast::<CSiftProjLink>();
        if crate::common::err_failed(err) {
            return false;
        }
        let src = src.cast::<crate::proj::ctx_key::CSiftAggProjSource>();
        ptr::write_bytes(src, 0, 1);
        (*src).rel = idx.cast();
        (*src).parts.parts = parts_arr;
        (*src).parts.links = links_arr;
        let mut psr = expr::F2AsDerivedSpec {
            relation: idx.cast(),
            base: (&raw mut base).cast(),
            spec: (&raw mut (*proj_ctx).cols).cast(),
            options: (&raw mut (*src).spec).cast(),
            ..Default::default()
        };
        if sift_f2as_derived_spec(&mut psr, err) != SiftStatus::Ok || !psr.valid {
            return false;
        }
        let (_, rfr) = { f2_rel_fields(idx.cast(), false, err) };
        let name_bytes = { CStr::from_ptr(rfr.name.cast::<c_char>()).to_bytes() };
        let copy_n = name_bytes.len().min(63);
        ptr::copy_nonoverlapping(name_bytes.as_ptr(), (*src).name.as_mut_ptr().cast(), copy_n);
        (*src).name[copy_n] = 0;
        let recs = ledger.records;
        let mut nparts = 0;
        for i in 0..ln.max(0) as usize {
            let r = recs.add(i);
            let link = (*r).link;
            links_arr.add(i).write(CSiftProjLink {
                src_gen: link.src_gen,
                proj_gen: link.derived_gen,
                src_dv_gen: link.src_dv_gen,
                src_ndead: link.src_ndead,
                flags: if link.link_flags & SIFT_DERIVED_HAS_WHERE_EXC != 0 {
                    SIFT_PROJLINK_HAS_WHERE_EXC
                } else {
                    0
                },
            });
            if link.derived_gen != 0 {
                parts_arr
                    .add(nparts as usize)
                    .write((&raw const (*r).part).cast::<CSiftPartDesc>().read());
                nparts += 1;
            }
        }
        (*src).parts.nparts = nparts;
        (*src).parts.nlinks = ln.max(0);
        if nparts > 1 {
            sift_host::sort::sort_by_key(
                core::slice::from_raw_parts_mut(parts_arr, nparts as usize),
                |d| d.part_gen,
            );
        }
        let cols_n: c_int = (*proj_ctx).cols.n;
        let used = f2_palloc_in(ptr::null_mut(), cols_n.max(1) as usize, false, err).cast::<bool>();
        if crate::common::err_failed(err) {
            return false;
        }
        let mut pr = ptr::null_mut::<PgBitmapset>();
        let mut pv = expr::F2AsVarattnos {
            expression: rfr.predicate.cast(),
            attributes: (&raw mut pr).cast(),
        };
        let _ = sift_f2as_varattnos(&mut pv, err);
        let base_store = base.store;
        let base_leaf: *const i16 = base.leaf;
        let leaf_attno: *const i16 =
            (*base_store.cast::<sift_pg_table::types::CSiftF2Store>()).leaf_attno;
        let (mut pbl, mut bit) = (0u64, -1);
        loop {
            bit = bms_next_member(pr.cast(), bit);
            if bit < 0 {
                break;
            }
            let att_idx = (bit + FIRST_LOW_INVALID_HEAP_ATTNO) as usize;
            let lf = { *base_leaf.add(att_idx) } as usize;
            pbl |= sift_cd_att_bit(*leaf_attno.add(lf));
        }
        let mut abl = pbl;
        sift_proj_spec_uses(
            (&raw mut (*src).spec).cast(),
            (&raw mut (*proj_ctx).cols).cast(),
            used,
        );
        for i in 0..cols_n.max(0) as usize {
            if *used.add(i) {
                abl |= sift_cd_att_bit(*leaf_attno.add(i));
            }
        }
        let mut kbl = pbl;
        let snkeys: c_int = (*src).spec.nkeys;
        for k in 0..snkeys.max(0) as usize {
            let kl: i16 = (*src).spec.key[k].leaf;
            kbl |= sift_cd_att_bit(*leaf_attno.add(kl as usize));
        }
        (*src).att_bloom = abl;
        (*src).key_bloom = kbl;
        true
    }
}
pub unsafe extern "C" fn sift_agg_proj_am_explain(
    idx: *mut HostRel,
    es: *mut sift_abi::PgExplainState,
    mut used: c_int,
) {
    unsafe {
        pg_global::call(|eb| {
            if used < 0 {
                let mut qr = sift_pg_base::req!(expr::F2AsQuarantined; relation: (idx).cast());
                let _ = sift_f2as_quarantined(&mut qr, eb);
                if qr.quarantined {
                    used = 0;
                }
            }
            if used < 0 {
                let mut gr = sift_pg_base::req!(expr::F2AsHorizonGuard; release: false, relation: (idx).cast());
                let _ = sift_f2as_horizon_guard(&mut gr, eb);
                let g = gr.guarded;
                let mut ledger: CDerivedLedger = core::mem::zeroed();
                let mut lr = sift_pg_base::req!(expr::F2AsDerivedReady; strict: false, force: true, relation: (idx).cast(), ledger: (&raw mut ledger).cast());
                let _ = sift_f2as_derived_ready(&mut lr, eb);
                gr.release = true;
                gr.guarded = g;
                let _ = sift_f2as_horizon_guard(&mut gr, eb);
                let ln: c_int = ledger.n;
                let recs = ledger.records;
                used = 0;
                for i in 0..ln.max(0) as usize {
                    let dg: u64 = (*recs.add(i)).link.derived_gen;
                    if dg != 0 {
                        used += 1;
                    }
                }
            }
            let (_, rfr) = f2_rel_fields(idx, false, eb);
            let mut er = expr::F2AsExplain {
                parts: used,
                name: (rfr.name).cast(),
                state: (es).cast(),
            };
            sift_f2as_explain(&mut er, eb)
        });
    }
}
unsafe fn f2as_cov_proj_base(
    rel: *mut HostRel,
    req: *mut PgBitmapset,
    err: &mut SiftErrBuf,
) -> *const c_char {
    unsafe {
        let col_am = { (*(crate::host().sift_catalog)()).col_am };
        let v2_major = sift_col_v2_ops.major;
        let list = { f2_rel_index_list(rel.cast(), err) };
        for i in 0..sift_r3_pg_list_len(list) {
            let ix = { sift_r3_pg_list_nth(list, i) };
            let (st, ir) = { expr::read_index_info(ix.cast(), err) };
            if st != SiftStatus::Ok {
                return ptr::null();
            }
            if ir.access_method != col_am || !ir.no_predicate || ir.hypothetical {
                continue;
            }
            let mut er_index1: i32 = Default::default();
            if { scan::sift_pg_f2scan_col_index_oid_engine(ir.oid, &raw mut er_index1, err) }
                != SiftStatus::Ok
                || er_index1 != i32::from(v2_major)
            {
                continue;
            }
            let mut at = ptr::null_mut();
            let keys = ir.keys.cast::<i16>();
            for k in 0..ir.columns.max(0) as usize {
                let kv = i32::from(*keys.add(k));
                if kv > 0 {
                    at = sift_r3_pg_bms_add(ptr::null_mut(), at, kv, err);
                }
            }
            if bms_is_subset(req, at) {
                let mut nr = sift_pg_base::req!(expr::F2AsCatalogName; kind: 0, oid: ir.oid);
                let _ = { sift_f2as_catalog_name(&mut nr, err) };
                return nr.result.cast();
            }
        }
        ptr::null()
    }
}
pub unsafe fn sift_r3_pg_proj_index_advice(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
    table: u32,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut rtr = sift_pg_base::req!(expr::F2AsPlannerKeys; root: (root).cast());
        let mut relr = sift_pg_base::req!(expr::F2AsRelInfo; relation: (rel).cast());
        if { sift_f2as_planner_keys(&mut rtr, err) } != SiftStatus::Ok || {
            sift_f2as_rel_info(&mut relr, err)
        } != SiftStatus::Ok
        {
            return;
        }
        let qpk = rtr.pathkeys;
        let npk = { sift_r3_pg_list_len(qpk.cast()) };
        let max_k = { cbs_ext().max_keys };
        if npk > max_k {
            return;
        }
        let mut keys = String::new();
        let mut req: *mut PgBitmapset = ptr::null_mut();
        for i in 0..npk {
            let pk = { sift_r3_pg_list_nth(qpk.cast(), i) };
            let mut pkr = sift_pg_base::req!(expr::F2AsPathKey; key: (pk).cast());
            if { sift_f2as_path_key(&mut pkr, err) } != SiftStatus::Ok {
                return;
            }
            if { sift_r3_pg_list_len(pkr.members.cast()) } != 1 || pkr.expression.is_null() {
                return;
            }
            let mut vr = sift_pg_base::req!(expr::F2AsNodeInfo; node: (pkr.expression).cast());
            if { sift_f2as_node_info(&mut vr, err) } != SiftStatus::Ok
                || vr.kind != 3
                || vr.identifier != relr.relid
                || vr.attribute <= 0
                || !{ sift_derived_proj_orderable(vr.type_id, pkr.collation) }
            {
                return;
            }
            let mut fr = sift_pg_base::req!(expr::F2AsTypeOid; kind: 9, oid: vr.type_id);
            if { sift_f2as_type_oid(&mut fr, err) } != SiftStatus::Ok || pkr.family != fr.result {
                return;
            }
            let anr_p = { f2_cat_name(1, table, vr.attribute, ptr::null_mut(), err) };
            let mut qir = sift_pg_base::req!(expr::F2AsCatalogName; kind: 2, input: (anr_p).cast());
            let _ = { sift_f2as_catalog_name(&mut qir, err) };
            let qn = { CStr::from_ptr(qir.result.cast::<c_char>()).to_string_lossy() };
            if !keys.is_empty() {
                keys.push_str(", ");
            }
            keys.push_str(&qn);
            if pkr.descending {
                keys.push_str(" DESC");
            }
            keys.push_str(if pkr.nulls_first {
                " NULLS FIRST"
            } else {
                " NULLS LAST"
            });
            req = sift_r3_pg_bms_add(ptr::null_mut(), req, vr.attribute, err);
        }
        if qpk.is_null() && !rtr.limit.is_null() {
            let bri = relr.restrictions;
            let nb = { sift_r3_pg_list_len(bri.cast()) };
            for i in 0..nb {
                let ri = { sift_r3_pg_list_nth(bri.cast(), i) };
                let mut cr = sift_pg_base::req!(expr::F2AsRestriction; restriction: (ri).cast());
                let _ = { sift_f2as_restriction(&mut cr, err) };
                let mut ocr =
                    sift_pg_base::req!(expr::F2AsOrConsts; expression: (cr.clause).cast());
                if { sift_f2as_or_consts(&mut ocr, err) } != SiftStatus::Ok || ocr.column.is_null()
                {
                    continue;
                }
                let (_, vr) = { expr::read_node_info(ocr.column.cast(), err) };
                if vr.identifier != relr.relid
                    || vr.attribute <= 0
                    || !{ sift_derived_proj_orderable(vr.type_id, vr.collation) }
                {
                    continue;
                }
                let fr_oid = { f2_type_oid(9, vr.type_id, ptr::null_mut(), err) };
                let sr_st = { f2_op_strat(ocr.type_id, fr_oid, err) };
                if sr_st == 0 {
                    continue;
                }
                let mut sgl_ptr0: *mut u8 = core::ptr::null_mut();
                let _ = {
                    scan::sift_pg_f2scan_memory_context_switch_to_1_4(
                        (&raw mut sgl_ptr0).cast(),
                        Default::default(),
                        vr.attribute,
                        err,
                    )
                };
                if !{ f2as_cov_proj_base(rel, sgl_ptr0.cast(), err) }.is_null() || {
                    get_rel_relam(table) == (*(crate::host().sift_catalog)()).tbl_am
                } {
                    let anr_p = { f2_cat_name(1, table, vr.attribute, ptr::null_mut(), err) };
                    let mut qir =
                        sift_pg_base::req!(expr::F2AsCatalogName; kind: 2, input: (anr_p).cast());
                    let _ = { sift_f2as_catalog_name(&mut qir, err) };
                    keys.push_str(&{
                        CStr::from_ptr(qir.result.cast::<c_char>()).to_string_lossy()
                    });
                    req = sift_r3_pg_bms_add(ptr::null_mut(), req, vr.attribute, err);
                    break;
                }
            }
        }
        if keys.is_empty() {
            return;
        }
        let is_tbl = { get_rel_relam(table) == (*(crate::host().sift_catalog)()).tbl_am };
        let base = if is_tbl {
            ptr::null()
        } else {
            f2as_cov_proj_base(rel, req, err)
        };
        if !is_tbl && base.is_null() {
            return;
        }
        let mut qr = sift_pg_base::req!(expr::F2AsCatalogName; kind: 3, oid: table);
        let _ = { sift_f2as_catalog_name(&mut qr, err) };
        let tq = { CStr::from_ptr(qr.result.cast::<c_char>()).to_string_lossy() };
        let base_clause = if !base.is_null() {
            let mut ql =
                sift_pg_base::req!(expr::F2AsCatalogName; kind: 4, input: (base.cast_mut()).cast());
            let _ = { sift_f2as_catalog_name(&mut ql, err) };
            format!(
                ", base = {}",
                CStr::from_ptr(ql.result.cast::<c_char>()).to_string_lossy()
            )
        } else {
            String::new()
        };
        let ddl = CString::new(format!(
            "CREATE INDEX ON {tq} USING sift_proj ({keys}) WITH (include = 'explicit'{base_clause})"
        ))
        .unwrap_or_default();
        let mut adv = expr::F2AsAdvice {
            relid: table,
            rows: relr.rows as i64,
            reason: (ddl.as_ptr().cast_mut()).cast(),
        };
        let _ = { sift_f2as_advice(&mut adv, err) };
    }
}
