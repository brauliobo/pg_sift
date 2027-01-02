use crate::common::host_arg;
use crate::common::pfree;
use crate::common::{call_eb, closed};
use crate::consts::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use crate::leaf::pg_context::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    cbs_main, expr, f2_cur_mcxt, f2_mcxt_create, f2_op_strat, f2_palloc_in, scan, sift_f2as_bounds_wanted,
    sift_f2as_col_preds, sift_f2as_copy_datum, sift_f2as_eval_expr, sift_f2as_init_expr, sift_f2as_json_keys,
    sift_f2as_node_info, sift_f2as_op_properties, sift_f2as_pg_phase, sift_f2as_private_strategy,
    sift_f2as_reset_context, sift_f2as_type_layout, sift_f2as_type_oid,
};
use crate::preagg::core::views::{StoreView, ValidMut};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::StringInfoDataC;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2PartPin, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::part::prune::CF2Spans;
use sift_pg_f2_storage::storage::root::scan::par_host::{CPlanStream, CSiftParPartRef, CSiftParPlan};
use sift_pg_f2_storage::storage::store::scan::sift_store_part_wanted;
use sift_pg_f2_storage::storage::store::scan_rows::{sift_store_partition_dirty, sift_store_partition_in_window};
use sift_pg_f2_storage::storage::store::types_scan::CSiftStoreScan;
use sift_pg_table::col_am::preds_core::CColKeys;
const _: () = {
    assert!(core::mem::offset_of!(CSiftParPartRef, g_base) == 392);
    assert!(core::mem::offset_of!(CSiftParPartRef, cd_view_off) == 452);
    assert!(core::mem::offset_of!(CSiftStoreScan, delta) == 4192);
    assert!(core::mem::offset_of!(CSiftPartTailView, ncd_entries) == 232);
    assert!(size_of::<CSiftParPlan>() == 56);
};
enum PlanUnits<'a> {
    Stream(&'a mut CPlanStream),
    Buffered { out: &'a mut CSiftParPlan, cap: u32 },
}
#[inline]
fn par_part_est_work(d: &CSiftPartDesc, ngran: u32) -> u64 {
    let ng = u64::from(ngran);
    let denom = if d.ngranules > 0 { u64::from(d.ngranules) } else { ng.max(1) };
    let rows = (d.nrows / denom) * ng + (d.nrows % denom) * ng / denom;
    let bytes = (d.nbytes / denom) * ng + (d.nbytes % denom) * ng / denom;
    ng.max(rows + bytes / 64)
}
fn f2as_excl_add_part_units(
    s: &mut CSiftStoreScan,
    units: &mut PlanUnits<'_>,
    e: &CSiftPartitionEntry,
    desc_ref: &CSiftPartDesc,
    tv: &CSiftPartTailView,
    version: u64,
    cd_view_off: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut rpr: CSiftParPartRef = FromZeros::new_zeroed();
        let scan = &mut *s;
        sift_pg_base::guard::copy_opt(ptr::from_ref(desc_ref), (&raw mut rpr.desc).cast(), 1);
        rpr.cd_view_off = cd_view_off;
        sift_f2as_pg_phase(12);
        pg_try(|eb| {
            scan::sift_pg_f2scan_par_part_ref_set_entry(
                ptr::from_mut(&mut rpr).cast(),
                host_arg(e),
                host_arg(tv),
                version,
                eb,
            )
        })?;
        let o = &*scan.o;
        let npreds: c_int = o.npreds;
        let ngran = desc_ref.ngranules;
        let mut spans = CF2Spans { items: ptr::null_mut(), local: Default::default() };
        let local_p = spans.local.as_mut_ptr();
        let nspans = if npreds == 0 && ngran > 0 {
            spans.items = local_p;
            spans.local[0] = [0, ngran];
            1
        } else {
            let mut pr_ptr3: *mut u8 = core::ptr::null_mut();
            pg_try(|eb| {
                scan::sift_pg_f2scan_f2_scan_pin(
                    o.rel.cast(),
                    ptr::from_ref(desc_ref).cast_mut(),
                    scan.store.cast(),
                    (&raw mut pr_ptr3).cast(),
                    false,
                    true,
                    e.part_id as u32,
                    eb,
                )
            })?;
            let pin = pr_ptr3.cast::<CSiftF2PartPin>();
            let mut gsr_index1: i32 = Default::default();
            let spans_result = pg_try(|eb| {
                scan::sift_pg_f2scan_f2_granule_spans(
                    o.rel.cast(),
                    (*pin).part_ptr().cast(),
                    (&raw mut scan.f).cast(),
                    (&raw mut scan.ks).cast(),
                    (&raw mut scan.plan).cast(),
                    (&raw mut spans).cast(),
                    f2_cur_mcxt().cast(),
                    &raw mut gsr_index1,
                    eb,
                )
            });
            closed(spans_result, pg_try(|eb| scan::sift_pg_f2scan_f2_pin_unhold(pin.cast(), eb)))?;
            gsr_index1
        };
        let items = spans.items;
        let result = (|| -> Result<(), SiftError> {
            if let PlanUnits::Buffered { out, cap } = units {
                let need = out.nrefs + nspans.max(0) as u32;
                if need > *cap {
                    *cap = (*cap * 2).max(need);
                    let new_ptr = sift_pg_base::pg::gateway::repalloc_checked(
                        out.refs.cast(),
                        *cap as usize * size_of::<CSiftParPartRef>(),
                    )?;
                    out.refs = new_ptr.cast();
                }
            }

            for &pair in sift_pg_base::guard::opt_slice(items, nspans.max(0) as usize) {
                let ng = pair[1] - pair[0];
                rpr.g_base = pair[0];
                rpr.hdr.ngranules = ng;
                rpr.hdr.est_work = par_part_est_work(desc_ref, ng);
                match units {
                    PlanUnits::Stream(stream) => {
                        pg_try(|eb| {
                            scan::sift_pg_f2scan_f2_stream_ref(
                                ptr::from_mut(*stream).cast(),
                                ptr::from_mut(&mut rpr).cast(),
                                eb,
                            )
                        })?;
                    }
                    PlanUnits::Buffered { out, .. } => {
                        let refs = out.refs.cast::<CSiftParPartRef>();
                        sift_pg_base::guard::opt_slice_mut(refs, out.nrefs as usize + 1)[out.nrefs as usize] = rpr;
                        out.nrefs += 1;
                    }
                }
            }
            Ok(())
        })();
        if items != local_p {
            pfree(items.cast());
        }
        result?;
    }
    Ok(())
}
pub(crate) unsafe fn f2as_excl_store_unit_rs(
    arg: *mut c_void,
    stream: *mut c_void,
    e: *mut c_void,
    tv: *mut c_void,
    d: *const c_void,
) {
    unsafe {
        let part_tail_view = &*tv.cast::<CSiftPartTailView>();
        let scan = &mut *arg.cast::<CSiftStoreScan>();
        let mut dirty = [false; 2];
        sift_store_partition_dirty(part_tail_view, &mut dirty);
        if !sift_store_partition_in_window(scan, part_tail_view, &*e.cast(), &dirty) {
            return;
        }
        let mut slab = MaybeUninit::<CSiftPartDesc>::zeroed();
        let d_use = if d.is_null() {
            let store = &mut *scan.store;
            let mut lbr = expr::F2AsBoundsWanted {
                bounds: tv.cast(),
                keys: (&raw mut scan.ks).cast(),
                window: (&raw mut scan.tw).cast(),
                spec: (&raw mut store.spec).cast(),
                ..Default::default()
            };
            pg_global::call(|eb| sift_f2as_bounds_wanted(&mut lbr, eb));
            if !lbr.wanted {
                return;
            }
            let o = &*scan.o;
            let mut sdr_flag0: bool = Default::default();
            pg_global::call(|eb| {
                scan::sift_pg_f2scan_f2_slab_desc_read(
                    o.rel.cast(),
                    ptr::from_mut(store).cast(),
                    e.cast(),
                    slab.as_mut_ptr().cast(),
                    &raw mut sdr_flag0,
                    part_tail_view.l0_head,
                    eb,
                )
            });
            if !sdr_flag0 {
                return;
            }
            slab.as_ptr()
        } else {
            d.cast::<CSiftPartDesc>()
        };
        let hcd = part_tail_view.has_col_delta;
        if sift_store_part_wanted(scan, hcd, &*d_use, &dirty) {
            let stream_ref = &mut *stream.cast::<CPlanStream>();
            let cd_off = stream_ref.cd_view_off;
            let mut units = PlanUnits::Stream(stream_ref);
            pg_global::result(|| {
                f2as_excl_add_part_units(&mut *arg.cast(), &mut units, &*e.cast(), &*d_use, &*tv.cast(), 0, cd_off)
            });
        }
    }
}
pub unsafe fn sift_r3_pg_store_par_plan(s: &mut CSiftStoreScan, out: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let scan = &mut *s;
        let out = out.cast::<CSiftParPlan>();
        sift_f2as_pg_phase(13);
        let refs = call_eb(|eb| f2_palloc_in(ptr::null_mut(), 16 * size_of::<CSiftParPartRef>(), false, eb))?;
        opt_slice_mut(out.cast::<u8>(), size_of::<CSiftParPlan>()).fill(0);
        let out_r = &mut *out;
        out_r.refs = refs;
        out_r.ref_bytes = size_of::<CSiftParPartRef>();
        let mut units = PlanUnits::Buffered { out: out_r, cap: 16 };
        let o = &*scan.o;
        let rel: *mut HostRel = o.rel;
        let snap: *mut sift_abi::HostSnap = o.snap;
        let scx = scan.cx;
        let mut view = scan.view;
        if view.is_null() {
            let oplan = o.plan;
            if !oplan.is_null() {
                view = oplan;
            } else {
                let mut pvr_ptr3: *mut u8 = core::ptr::null_mut();
                pg_try(|eb| {
                    scan::sift_pg_f2scan_f2_slab_view(
                        rel.cast(),
                        scan.store.cast(),
                        scx.cast(),
                        (&raw mut pvr_ptr3).cast(),
                        Default::default(),
                        false,
                        eb,
                    )
                })?;
                view = pvr_ptr3.cast();
            }
            scan.view = view;
        }
        pg_try(|eb| {
            scan::sift_pg_f2scan_plan_ensure_hydrated(rel.cast(), (&raw mut scan.view).cast(), scx.cast(), eb)
        })?;
        view = scan.view;
        let cdview = scan.delta;
        pg_try(|eb| scan::sift_pg_f2scan_col_delta_scan_set_view(cdview.cast(), host_arg(view), eb))?;
        let mut staged = ptr::null_mut();
        let mut nstaged = 0;
        pg_try(|eb| scan::sift_pg_f2scan_stage_dead(rel, &mut staged, snap, &mut nstaged, eb))?;
        let count = nstaged as u64;
        let mut shared: StringInfoDataC = FromZeros::new_zeroed();
        let buffer = (&raw mut shared).cast();
        let initialized = sift_pg_base::pg::try_call::pg_try_call(|| {
            sift_pg_base::pg::externs::initStringInfo(buffer);
            sift_pg_base::pg::externs::appendBinaryStringInfo(buffer, (&raw const count).cast(), 8);
            if nstaged > 0 {
                sift_pg_base::pg::externs::appendBinaryStringInfo(buffer, staged.cast(), nstaged * 8);
            }
        });
        if !staged.is_null() {
            pfree(staged.cast());
        }
        initialized?;
        let possible: bool = scan.possible;
        if possible
            && let Some(plan) = crate::views::PlanView::from_optional(
                view.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
            )
            && !plan.partitions().is_empty()
            && plan.has_tails()
        {
            let mver = plan.manifest_version();
            for (i, (e_ref, tv_ref)) in plan.partitions().iter().zip(plan.tails().iter()).enumerate() {
                let mut dirty = [false; 2];
                sift_store_partition_dirty(tv_ref, &mut dirty);
                if !sift_store_partition_in_window(s, tv_ref, e_ref, &dirty) {
                    continue;
                }
                let mut cd_view_off = 0u32;
                let hcd = tv_ref.has_col_delta;
                let ncd: c_int = tv_ref.ncd_entries;
                let parts_vec = plan.parts_vec(&*rel, i)?;

                for lp_ref in &parts_vec {
                    if sift_store_part_wanted(s, hcd, lp_ref, &dirty) {
                        if cd_view_off == 0 && ncd > 0 {
                            let mut cr_oid0: u32 = Default::default();
                            pg_try(|eb| {
                                sift_pg_table::cd::api::sift_rs_cdview_append(
                                    (&raw mut shared).cast(),
                                    ptr::from_ref(tv_ref).cast(),
                                    &raw mut cr_oid0,
                                    eb,
                                )
                            })?;
                            cd_view_off = cr_oid0;
                        }
                        f2as_excl_add_part_units(s, &mut units, e_ref, lp_ref, tv_ref, mver, cd_view_off)?;
                    }
                }
            }
        }
        (*out).staged_dead = shared.data.cast();
        (*out).nstaged = shared.len.max(0) as u32 / 8;
    }
    Ok(())
}
pub unsafe fn sift_r3_pg_store_par_stream(
    s: &mut CSiftStoreScan,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> Result<usize, SiftError> {
    unsafe {
        if !s.possible {
            return Ok(0);
        }
        let o = &*s.o;
        let cbs = cbs_main();
        let mut r_value1 = 0u64;
        pg_try(|eb| {
            scan::sift_pg_f2scan_f2_stream_parts(
                o.rel.cast(),
                o.snap.cast(),
                emit.cast_mut(),
                arg.cast(),
                cbs[5].cast(),
                core::ptr::from_mut(s).cast(),
                bytes as u64,
                &raw mut r_value1,
                eb,
            )
        })?;
        Ok(r_value1 as usize)
    }
}
use sift_pg_f2_scope::shared::CSiftStoreQuals;
use sift_pg_sys::pg::ScanKeyData;
#[repr(C)]
struct StoreRuntimeKey {
    index: c_int,
    expr: *mut PgNode,
    typ: u32,
}
const _: () = {
    assert!(size_of::<StoreRuntimeKey>() == 24);
    assert!(core::mem::offset_of!(StoreRuntimeKey, expr) == 8);
    assert!(core::mem::offset_of!(StoreRuntimeKey, typ) == 16);
    assert!(core::mem::offset_of!(sift_pg_table::types::CSiftF2Store, opfamily) == 392);
    assert!(core::mem::offset_of!(sift_pg_table::types::CSiftF2Store, headerless) == 275);
};
type StoreQualsMut<'a> = ValidMut<'a, CSiftStoreQuals>;
fn f2as_excl_fill_preds(rel: &HostRel, store: StoreView<'_>, q: StoreQualsMut<'_>) -> Result<(), SiftError> {
    let q = q.0;
    unsafe {
        let rr_fields = crate::common::relation_fields(rel)?;
        let st = store;
        let schema = &*st.schema;
        let mut ck = CColKeys {
            defs: schema.cols_ptr().cast(),
            ndefs: schema.ncols_raw(),
            first: st.att_first,
            idesc: rr_fields.descriptor.cast(),
            bare_bytea: st.headerless,
            whole_jsonb: true,
            infix: false,
            key_leaf: None,
            key_leaf_arg: ptr::null(),
            recheck: false,
        };
        let nkeys: c_int = q.nkeys;
        let preds = call_eb(|eb| f2_palloc_in(ptr::null_mut(), (nkeys.max(0) as usize * 5).max(1) * 32, false, eb))?;

        let mut kp = expr::F2AsColPreds {
            count: nkeys,
            spec: q.keys.cast(),
            predicates: preds.cast(),
            keys: (&raw mut ck).cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_col_preds(&mut kp, eb))?;
        q.preds = preds.cast();
        q.possible = kp.valid;
        q.recheck = kp.recheck;
        q.npreds = kp.lanes;
    }
    Ok(())
}
fn f2as_excl_key_of_op(
    store: StoreView<'_>,
    opno: u32,
    collid: u32,
    flags: c_int,
    var_n: Option<&PgNode>,
    operand: Option<&PgNode>,
    sk: &mut ScanKeyData,
) -> Result<(), SiftError> {
    unsafe {
        let vr = crate::scan::zones_dyn::read_node(var_n)?;
        let attno = vr.attribute as i16;
        opt_slice_mut(ptr::from_mut(sk).cast::<u8>(), size_of::<ScanKeyData>()).fill(0);
        sk.sk_flags = flags;
        sk.sk_attno = attno;
        sk.sk_collation = collid;
        let or = crate::scan::zones_dyn::read_node(operand)?;
        if or.kind == 4 {
            sk.sk_argument = or.datum as usize;
            if or.is_null {
                sk.sk_flags = flags | SK_ISNULL;
            }
        }
        let opf_arr: *const u32 = store.opfamily;
        let opf = sift_pg_base::guard::opt_slice(opf_arr, attno as usize + 1)[attno as usize];
        let sr_st = call_eb(|eb| f2_op_strat(opno, opf, eb))?;
        let (strat, rt) = if sr_st == 0 {
            let mut pr = expr::F2AsPrivateStrategy { operator: opno, type_id: opf, ..Default::default() };
            pg_try(|eb| sift_f2as_private_strategy(&mut pr, eb))?;
            let mut er = expr::F2AsTypeOid {
                kind: 1,
                node: operand.map_or(ptr::null_mut(), |n| ptr::from_ref(n).cast_mut().cast()),
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_type_oid(&mut er, eb))?;
            (pr.strategy, er.result)
        } else {
            let mut pr = expr::F2AsOpProperties { operator: opno, family: opf, ..Default::default() };
            pg_try(|eb| sift_f2as_op_properties(&mut pr, eb))?;
            (pr.strategy, pr.right_type)
        };
        sk.sk_strategy = strat as u16;
        sk.sk_subtype = rt;
    }
    Ok(())
}
pub unsafe fn sift_r3_pg_store_key_preds(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    keys: *const c_void,
    nkeys: c_int,
    cx: Option<&HostMemCtx>,
    out: *mut CSiftStoreQuals,
) -> Result<(), SiftError> {
    let context = sift_pg_base::pg::mem::context_ptr(cx);
    unsafe {
        let mut _old_mcxt = Some(PgMcxtGuard::switch(context));
        opt_slice_mut(out.cast::<u8>(), size_of::<CSiftStoreQuals>()).fill(0);
        let out_r = &mut *out;
        out_r.keys = host_arg(keys);
        out_r.nkeys = nkeys;
        out_r.cx = context.cast();
        f2as_excl_fill_preds(rel, StoreView::new(store), StoreQualsMut::new(out_r))?;
    }
    Ok(())
}
pub unsafe fn sift_r3_pg_store_compile_quals(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    quals: *const PgList,
    jsonqual: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut CSiftStoreQuals,
) -> Result<(), SiftError> {
    unsafe {
        let nq = sift_r3_pg_list_len(quals.as_ref());
        let njq = sift_r3_pg_list_len(jsonqual.cast::<PgList>().as_ref());
        let keys =
            { call_eb(|eb| f2_palloc_in(cx, ((nq + njq).max(1) as usize) * size_of::<ScanKeyData>(), false, eb))? }
                .cast::<ScanKeyData>();

        let mut rt_indices = Vec::<c_int>::new();
        for (i, cl) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()).enumerate() {
            let sk = core::ptr::from_mut(&mut sift_pg_base::guard::opt_slice_mut(keys, i + 1)[i]);
            let mut nr = expr::F2AsNodeInfo { node: cl.cast(), ..Default::default() };
            pg_try(|eb| sift_f2as_node_info(&mut nr, eb))?;
            let opnd = if nr.kind == 7 {
                let vr = crate::scan::zones_dyn::read_node(nr.arguments.cast::<PgNode>().as_ref())?;
                opt_slice_mut(sk.cast::<u8>(), size_of::<ScanKeyData>()).fill(0);
                let skr = &mut *sk;
                skr.sk_attno = vr.attribute as i16;
                skr.sk_flags = SK_ISNULL | if nr.is_null { SK_SEARCHNULL } else { SK_SEARCHNOTNULL };
                ptr::null_mut()
            } else {
                let a0 = sift_r3_pg_list_nth(nr.arguments.cast::<PgList>().as_ref(), 0).as_ptr();
                let a1 = sift_r3_pg_list_nth(nr.arguments.cast::<PgList>().as_ref(), 1).as_ptr();
                let flags = if nr.kind == 8 { SK_SEARCHARRAY } else { 0 };
                f2as_excl_key_of_op(
                    StoreView::new(&*store),
                    nr.identifier,
                    nr.metadata,
                    flags,
                    a0.cast::<PgNode>().as_ref(),
                    a1.cast::<PgNode>().as_ref(),
                    &mut *sk,
                )?;
                a1
            };
            if !opnd.is_null() {
                let or = crate::scan::zones_dyn::read_node(opnd.cast::<PgNode>().as_ref())?;
                if or.kind != 4 {
                    rt_indices.push(i as c_int);
                }
            }
        }
        let rfr = crate::common::relation_fields(&*rel)?;
        let mut nkeys = nq;
        let mut jr = expr::F2AsJsonKeys { count: rfr.oid, index: nkeys, spec: (jsonqual).cast(), keys: (keys).cast() };
        pg_try(|eb| sift_f2as_json_keys(&mut jr, eb))?;
        nkeys = jr.index;
        if rt_indices.is_empty() {
            {
                sift_r3_pg_store_key_preds(&*rel, &*store, keys.cast(), nkeys, cx.as_ref(), out)?
            };
        } else {
            let qcx = call_eb(|eb| f2_mcxt_create(2, cx, c"sift store quals", eb))?;
            let rt_arr = {
                call_eb(|eb| f2_palloc_in(cx, core::mem::size_of::<StoreRuntimeKey>() * rt_indices.len(), false, eb))?
            };

            opt_slice_mut(out.cast::<u8>(), size_of::<CSiftStoreQuals>()).fill(0);
            let q = &mut *out;
            (q.keys, q.nkeys, q.cx, q.nrt, q.rt) = (keys.cast(), nkeys, qcx.cast(), rt_indices.len() as c_int, rt_arr);
            for (i, &k) in rt_indices.iter().enumerate() {
                let cl = sift_r3_pg_list_nth(quals.as_ref(), k).as_ptr();
                let nr = crate::scan::zones_dyn::read_node(cl.cast::<PgNode>().as_ref())?;
                let opnd = sift_r3_pg_list_nth(nr.arguments.cast::<PgList>().as_ref(), 1).as_ptr();
                let mut ir = expr::F2AsInitExpr { expression: opnd.cast(), ..Default::default() };
                let mut tr = expr::F2AsTypeOid { kind: 1, node: opnd.cast(), ..Default::default() };
                pg_try(|eb| sift_f2as_init_expr(&mut ir, eb))?;
                pg_try(|eb| sift_f2as_type_oid(&mut tr, eb))?;
                let key = StoreRuntimeKey { index: k, expr: ir.state.cast(), typ: tr.result };
                sift_pg_base::guard::opt_slice_mut(rt_arr.cast::<StoreRuntimeKey>(), i + 1)[i] = key;
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_r3_pg_store_bind_quals(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    q: *mut CSiftStoreQuals,
    econtext: *mut sift_abi::PgExprContext,
) -> Result<(), SiftError> {
    unsafe {
        let qr = &mut *q;
        if qr.nrt == 0 {
            return Ok(());
        }
        let econtext = &*econtext;
        let qcx: *mut HostMemCtx = qr.cx.cast();
        sift_pg_base::pg::mcxt::host_mcxt_reset(qcx)?;
        let mut ecr = expr::F2AsResetContext { free_context: false, context: econtext.as_ptr().cast() };
        pg_try(|eb| sift_f2as_reset_context(&mut ecr, eb))?;
        let _old_mcxt = PgMcxtGuard::switch(qcx);
        let runtime = {
            let ptr: *const StoreRuntimeKey = qr.rt.cast();
            sift_pg_base::guard::opt_slice(ptr, qr.nrt.max(0) as usize)
        };
        let keys = qr.keys.cast::<ScanKeyData>();
        for &StoreRuntimeKey { index: kidx, expr, typ } in runtime {
            let mut ev = expr::F2AsEvalExpr {
                use_context: true,
                state: expr.cast(),
                context: econtext.as_ptr().cast(),
                ..Default::default()
            };
            let mut ty = expr::F2AsTypeLayout { type_id: typ, ..Default::default() };
            pg_try(|eb| sift_f2as_eval_expr(&mut ev, eb))?;
            pg_try(|eb| sift_f2as_type_layout(&mut ty, eb))?;
            let sk = &mut sift_pg_base::guard::opt_slice_mut(keys, kidx as usize + 1)[kidx as usize];
            let cur_fl: c_int = sk.sk_flags;
            if ev.is_null {
                sk.sk_argument = 0;
                sk.sk_flags = cur_fl | SK_ISNULL;
            } else {
                let mut dc = expr::F2AsCopyDatum {
                    datum: ev.datum,
                    by_value: ty.by_value,
                    length: ty.length,
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_copy_datum(&mut dc, eb))?;
                sk.sk_argument = dc.copy as usize;
                sk.sk_flags = cur_fl & !SK_ISNULL;
            }
        }
        f2as_excl_fill_preds(&*rel, StoreView::new(&*store), StoreQualsMut::new(qr))?;
    }
    Ok(())
}
