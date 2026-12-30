use crate::common::{MemoryContextReset, pfree};
use crate::consts::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use crate::leaf::pg_context::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    cbs_main, expr, f2_cur_mcxt, f2_mcxt_create, f2_op_strat, f2_palloc_in, f2_rel_fields, scan,
    sift_f2as_bounds_wanted, sift_f2as_col_preds, sift_f2as_copy_datum, sift_f2as_eval_expr,
    sift_f2as_init_expr, sift_f2as_json_keys, sift_f2as_node_info, sift_f2as_op_properties,
    sift_f2as_pg_phase, sift_f2as_private_strategy, sift_f2as_reset_context, sift_f2as_type_layout,
    sift_f2as_type_oid,
};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_col::host::types::StringInfoDataC;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::part::prune::CF2Spans;
use sift_pg_f2_storage::storage::root::scan::par_host::{
    CPlanStream, CSiftParPartRef, CSiftParPlan,
};
use sift_pg_f2_storage::storage::store::scan::sift_store_part_wanted;
use sift_pg_f2_storage::storage::store::scan_rows::{
    sift_store_partition_dirty, sift_store_partition_in_window,
};
use sift_pg_f2_storage::storage::store::types_scan::CSiftStoreScan;
use sift_pg_table::col_am::preds_core::CColKeys;
const _: () = {
    assert!(core::mem::offset_of!(CSiftParPartRef, g_base) == 392);
    assert!(core::mem::offset_of!(CSiftParPartRef, cd_view_off) == 452);
    assert!(core::mem::offset_of!(CSiftStoreScan, delta) == 4192);
    assert!(core::mem::offset_of!(CSiftPartTailView, ncd_entries) == 232);
    assert!(size_of::<CSiftParPlan>() == 56);
};
struct F2AsUnitList {
    stream: *mut c_void,
    out: *mut CSiftParPlan,
    cap: u32,
}
#[inline]
fn par_part_est_work(d: &CSiftPartDesc, ngran: u32) -> u64 {
    let ng = u64::from(ngran);
    let denom = if d.ngranules > 0 {
        u64::from(d.ngranules)
    } else {
        ng.max(1)
    };
    let rows = (d.nrows / denom) * ng + (d.nrows % denom) * ng / denom;
    let bytes = (d.nbytes / denom) * ng + (d.nbytes % denom) * ng / denom;
    ng.max(rows + bytes / 64)
}
unsafe fn f2as_excl_add_part_units(
    s: *mut c_void,
    u: &mut F2AsUnitList,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    tv: *const CSiftPartTailView,
    version: u64,
    cd_view_off: u32,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut p_ref = MaybeUninit::<CSiftParPartRef>::zeroed();
        let rp = p_ref.as_mut_ptr();
        let scan = s.cast::<CSiftStoreScan>();
        {
            sift_pg_base::guard::copy_opt(d, (&raw mut (*rp).desc).cast(), 1);
            (*rp).cd_view_off = cd_view_off;
            sift_f2as_pg_phase(12);
        }
        if scan::sift_pg_f2scan_par_part_ref_set_entry(
            rp.cast(),
            e.cast_mut().cast(),
            tv.cast_mut().cast(),
            version,
            err,
        ) != SiftStatus::Ok
        {
            return;
        }
        let o = (*scan).o;
        let npreds: c_int = (*o).npreds;
        let ngran = (*d).ngranules;
        let mut spans = CF2Spans {
            items: ptr::null_mut(),
            local: Default::default(),
        };
        let local_p = spans.local.as_mut_ptr();
        let nspans = if npreds == 0 && ngran > 0 {
            spans.items = local_p;
            spans.local[0] = [0, ngran];
            1
        } else {
            let mut pr_ptr3: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_f2_scan_pin(
                (*o).rel.cast(),
                d.cast_mut().cast(),
                (*scan).store.cast(),
                (&raw mut pr_ptr3).cast(),
                false,
                true,
                (*e).part_id as u32,
                err,
            ) != SiftStatus::Ok
            {
                return;
            }
            let pin = pr_ptr3.cast::<CSiftF2PartPin>();
            let mut gsr_index1: i32 = Default::default();
            let st = scan::sift_pg_f2scan_f2_granule_spans(
                (*o).rel.cast(),
                (*pin).part.cast(),
                (&raw mut (*scan).f).cast(),
                (&raw mut (*scan).ks).cast(),
                (&raw mut (*scan).plan).cast(),
                (&raw mut spans).cast(),
                f2_cur_mcxt().cast(),
                &raw mut gsr_index1,
                err,
            );
            let _ = scan::sift_pg_f2scan_f2_pin_unhold(pin.cast(), err);
            if st != SiftStatus::Ok {
                return;
            }
            gsr_index1
        };
        if u.stream.is_null() {
            let nrefs: u32 = (*u.out).nrefs;
            let need = nrefs + nspans.max(0) as u32;
            if need > u.cap {
                u.cap = (u.cap * 2).max(need);
                let new_ptr = sift_pg_base::c::sift_host_realloc(
                    (*u.out).refs.cast(),
                    ptr::null_mut(),
                    u.cap as usize * size_of::<CSiftParPartRef>(),
                    err,
                );
                if new_ptr.is_null() {
                    return;
                }
                (*u.out).refs = new_ptr.cast();
            }
        }
        let items = spans.items;
        let desc_ref = &*d;
        for &pair in sift_pg_base::guard::opt_slice(items, nspans.max(0) as usize) {
            let ng = pair[1] - pair[0];
            {
                (*rp).g_base = pair[0];
                (*rp).hdr.ngranules = ng;
                (*rp).hdr.est_work = par_part_est_work(desc_ref, ng);
            }
            if !u.stream.is_null() {
                if { scan::sift_pg_f2scan_f2_stream_ref(u.stream.cast(), rp.cast(), err) }
                    != SiftStatus::Ok
                {
                    break;
                }
            } else {
                let refs = (*u.out).refs.cast::<CSiftParPartRef>();
                let nrefs: u32 = (*u.out).nrefs;
                {
                    sift_pg_base::guard::copy_opt(rp, refs.add(nrefs as usize), 1);
                    (*u.out).nrefs = nrefs + 1;
                }
            }
        }
        if items != local_p {
            pfree(items.cast());
        }
    }
}
pub(crate) unsafe fn f2as_excl_store_unit_rs(
    arg: *mut c_void,
    stream: *mut c_void,
    e: *mut c_void,
    tv: *mut c_void,
    d: *const c_void,
) {
    let part_tail_view = tv.cast::<CSiftPartTailView>();
    unsafe {
        let scan = arg.cast::<CSiftStoreScan>();
        let mut dirty = [false; 2];
        sift_store_partition_dirty(tv.cast(), dirty.as_mut_ptr());
        if !sift_store_partition_in_window(
            &*arg.cast::<CSiftStoreScan>(),
            tv.cast(),
            e.cast(),
            dirty.as_ptr(),
        ) {
            return;
        }
        let mut slab = MaybeUninit::<CSiftPartDesc>::zeroed();
        let d_use = if d.is_null() {
            let mut lbr = expr::F2AsBoundsWanted {
                bounds: tv.cast(),
                keys: (&raw mut (*scan).ks).cast(),
                window: (&raw mut (*scan).tw).cast(),
                ..Default::default()
            };
            let store = (*scan).store;
            lbr.spec = (&raw mut (*store).spec).cast();
            pg_global::call(|eb| sift_f2as_bounds_wanted(&mut lbr, eb));
            if !lbr.wanted {
                return;
            }
            let o = (*scan).o;
            let mut sdr_flag0: bool = Default::default();
            pg_global::call(|eb| {
                scan::sift_pg_f2scan_f2_slab_desc_read(
                    (*o).rel.cast(),
                    store.cast(),
                    e.cast(),
                    slab.as_mut_ptr().cast(),
                    &raw mut sdr_flag0,
                    (*part_tail_view).l0_head,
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
        let hcd = (*part_tail_view).has_col_delta;
        if sift_store_part_wanted(arg.cast(), hcd, d_use, dirty.as_ptr()) {
            let mut u = F2AsUnitList {
                stream,
                out: ptr::null_mut(),
                cap: 0,
            };
            let cd_off = (*stream.cast::<CPlanStream>()).cd_view_off;
            {
                pg_global::call(|eb| {
                    f2as_excl_add_part_units(
                        arg,
                        &mut u,
                        e.cast(),
                        d_use,
                        tv.cast(),
                        0,
                        cd_off,
                        eb,
                    );
                    crate::common::err_status(eb)
                });
            }
        }
    }
}
pub unsafe fn sift_r3_pg_store_par_plan(s: *mut c_void, out: *mut c_void, err: &mut SiftErrBuf) {
    unsafe {
        let scan = s.cast::<CSiftStoreScan>();
        let out = out.cast::<CSiftParPlan>();
        sift_f2as_pg_phase(13);
        let mut u = F2AsUnitList {
            stream: ptr::null_mut(),
            out,
            cap: 16,
        };
        let refs = {
            f2_palloc_in(
                ptr::null_mut(),
                16 * size_of::<CSiftParPartRef>(),
                false,
                err,
            )
        };
        if crate::common::err_failed(err) {
            return;
        }
        sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), size_of::<CSiftParPlan>()).fill(0);
        (*out).refs = refs;
        (*out).ref_bytes = size_of::<CSiftParPartRef>();
        let o = (*scan).o;
        let rel: *mut HostRel = (*o).rel;
        let snap: *mut sift_abi::HostSnap = (*o).snap;
        let scx = (*scan).cx;
        let mut view = (*scan).view;
        if view.is_null() {
            let oplan = (*o).plan;
            if !oplan.is_null() {
                view = oplan;
            } else {
                let mut pvr_ptr3: *mut u8 = core::ptr::null_mut();
                if scan::sift_pg_f2scan_f2_slab_view(
                    rel.cast(),
                    (*scan).store.cast(),
                    scx.cast(),
                    (&raw mut pvr_ptr3).cast(),
                    Default::default(),
                    false,
                    err,
                ) != SiftStatus::Ok
                {
                    return;
                }
                view = pvr_ptr3.cast();
            }
            (*scan).view = view;
        }
        if scan::sift_pg_f2scan_plan_ensure_hydrated(
            rel.cast(),
            (&raw mut (*scan).view).cast(),
            scx.cast(),
            err,
        ) != SiftStatus::Ok
        {
            return;
        }
        view = (*scan).view;
        let cdview = (*scan).delta;
        if scan::sift_pg_f2scan_col_delta_scan_set_view(cdview.cast(), view.cast_mut().cast(), err)
            != SiftStatus::Ok
        {
            return;
        }
        let Some((nstaged, staged)) =
            crate::leaf::pg_req::staged_deletions(rel.cast(), snap.cast(), err)
        else {
            return;
        };
        let count = nstaged as u64;
        let mut shared: StringInfoDataC = sift_pg_base::zero::FromZeros::new_zeroed();
        let buffer = (&raw mut shared).cast();
        if crate::leaf::pg_req::try_pg_err(err, || {
            sift_pg_base::pg::externs::initStringInfo(buffer);
            sift_pg_base::pg::externs::appendBinaryStringInfo(buffer, (&raw const count).cast(), 8);
            if nstaged > 0 {
                sift_pg_base::pg::externs::appendBinaryStringInfo(
                    buffer,
                    staged.cast(),
                    nstaged * 8,
                );
            }
        })
        .0 != SiftStatus::Ok
        {
            return;
        }
        if !staged.is_null() {
            {
                pfree(staged.cast())
            };
        }
        let possible: bool = (*scan).possible;
        if possible
            && let Some(plan) = crate::views::PlanView::from_raw(view.cast())
            && !plan.partitions().is_empty()
            && !plan.partlists().is_empty()
            && plan.has_tails()
        {
            let mver = plan.manifest_version();
            for (i, (e_ref, tv_ref)) in plan
                .partitions()
                .iter()
                .zip(plan.tails().iter())
                .enumerate()
            {
                let (e, tv) = (ptr::from_ref(e_ref), ptr::from_ref(tv_ref));
                let mut dirty = [false; 2];
                sift_store_partition_dirty(tv, dirty.as_mut_ptr());
                if !sift_store_partition_in_window(
                    &*s.cast::<CSiftStoreScan>(),
                    tv,
                    e,
                    dirty.as_ptr(),
                ) {
                    continue;
                }
                let mut cd_view_off = 0u32;
                let hcd = tv_ref.has_col_delta;
                let ncd: c_int = tv_ref.ncd_entries;
                for lp_ref in plan.part_descs(i) {
                    let lp = ptr::from_ref(lp_ref);
                    if sift_store_part_wanted(s.cast(), hcd, lp, dirty.as_ptr()) {
                        if cd_view_off == 0 && ncd > 0 {
                            let mut cr_oid0: u32 = Default::default();
                            if {
                                scan::sift_pg_f2scan_par_cdview_append(
                                    (&raw mut shared).cast(),
                                    (tv.cast_mut()).cast(),
                                    &raw mut cr_oid0,
                                    err,
                                )
                            } != SiftStatus::Ok
                            {
                                return;
                            }
                            cd_view_off = cr_oid0;
                        }
                        {
                            f2as_excl_add_part_units(s, &mut u, e, lp, tv, mver, cd_view_off, err);
                        }
                        if crate::common::err_failed(err) {
                            return;
                        }
                    }
                }
            }
        }
        {
            (*out).staged_dead = shared.data.cast();
            (*out).nstaged = shared.len.max(0) as u32 / 8;
        }
    }
}
pub unsafe fn sift_r3_pg_store_par_stream(
    s: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> usize {
    unsafe {
        let scan = s.cast::<CSiftStoreScan>();
        let o = (*scan).o;
        let cbs = cbs_main();
        let mut r_value1 = 0u64;
        if scan::sift_pg_f2scan_f2_stream_parts(
            (*o).rel.cast(),
            (*o).snap.cast(),
            emit.cast_mut().cast(),
            arg.cast(),
            cbs[6].cast(),
            s.cast(),
            bytes as u64,
            &raw mut r_value1,
            err,
        ) != SiftStatus::Ok
        {
            return 0;
        }
        r_value1 as usize
    }
}
use sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData;
use sift_pg_f2_scope::shared::CSiftStoreQuals;
#[repr(C)]
struct StoreRuntimeKey {
    index: c_int,
    expr: *mut sift_abi::PgNode,
    typ: u32,
}
const _: () = {
    assert!(size_of::<StoreRuntimeKey>() == 24);
    assert!(core::mem::offset_of!(StoreRuntimeKey, expr) == 8);
    assert!(core::mem::offset_of!(StoreRuntimeKey, typ) == 16);
    assert!(core::mem::offset_of!(sift_pg_table::types::CSiftF2Store, opfamily) == 392);
    assert!(core::mem::offset_of!(sift_pg_table::types::CSiftF2Store, headerless) == 275);
};
unsafe fn f2as_excl_fill_preds(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    q: &mut CSiftStoreQuals,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let (status, rr_fields) = crate::leaf::pg_req::f2_rel_fields(rel.cast(), false, err);
        if status != SiftStatus::Ok {
            return;
        }
        let schema: *const CSiftColSchema = (*store).schema;
        let mut ck = CColKeys {
            defs: (*schema).cols.cast(),
            ndefs: (*schema).ncols,
            first: (*store).att_first,
            idesc: rr_fields.descriptor.cast(),
            bare_bytea: (*store).headerless,
            whole_jsonb: true,
            infix: false,
            key_leaf: None,
            key_leaf_arg: ptr::null(),
            recheck: false,
        };
        let nkeys: c_int = q.nkeys;
        let preds = f2_palloc_in(
            ptr::null_mut(),
            (nkeys.max(0) as usize * 5).max(1) * 32,
            false,
            err,
        );
        if crate::common::err_failed(err) {
            return;
        }
        let mut kp = expr::F2AsColPreds {
            count: nkeys,
            spec: q.keys.cast(),
            predicates: preds.cast(),
            keys: (&raw mut ck).cast(),
            ..Default::default()
        };
        if sift_f2as_col_preds(&mut kp, err) != SiftStatus::Ok {
            return;
        }
        q.preds = preds.cast();
        q.possible = kp.valid;
        q.recheck = kp.recheck;
        q.npreds = kp.lanes;
    }
}
unsafe fn f2as_excl_key_of_op(
    store: *const sift_pg_table::types::CSiftF2Store,
    opno: u32,
    collid: u32,
    flags: c_int,
    var_n: *const c_void,
    operand: *const c_void,
    out_sk: *mut CScanKeyData,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let (_, vr) = expr::read_node_info(var_n.cast_mut().cast(), err);
        let attno = vr.attribute as i16;
        {
            sift_pg_base::guard::opt_slice_mut(out_sk.cast::<u8>(), size_of::<CScanKeyData>())
                .fill(0);
            (*out_sk).sk_flags = flags;
            (*out_sk).sk_attno = attno;
            (*out_sk).sk_collation = collid;
        }
        let (_, or) = expr::read_node_info(operand.cast_mut().cast(), err);
        if or.kind == 4 {
            (*out_sk).sk_argument = or.datum as usize;
            if or.is_null {
                (*out_sk).sk_flags = flags | SK_ISNULL;
            }
        }
        let opf_arr: *const u32 = (*store).opfamily;
        let opf = *opf_arr.add(attno as usize);
        let sr_st = f2_op_strat(opno, opf, err);
        let (strat, rt) = if sr_st == 0 {
            let mut pr = expr::F2AsPrivateStrategy {
                operator: opno,
                type_id: opf,
                ..Default::default()
            };
            let _ = sift_f2as_private_strategy(&mut pr, err);
            let mut er = expr::F2AsTypeOid {
                kind: 1,
                node: operand.cast_mut().cast(),
                ..Default::default()
            };
            let _ = sift_f2as_type_oid(&mut er, err);
            (pr.strategy, er.result)
        } else {
            let mut pr = expr::F2AsOpProperties {
                operator: opno,
                family: opf,
                ..Default::default()
            };
            let _ = sift_f2as_op_properties(&mut pr, err);
            (pr.strategy, pr.right_type)
        };
        {
            (*out_sk).sk_strategy = strat as i16;
            (*out_sk).sk_subtype = rt;
        }
    }
}
pub unsafe fn sift_r3_pg_store_key_preds(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    keys: *const c_void,
    nkeys: c_int,
    cx: *mut HostMemCtx,
    out: *mut CSiftStoreQuals,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mut _old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx));
        {
            sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), size_of::<CSiftStoreQuals>())
                .fill(0);
            (*out).keys = keys.cast_mut().cast();
            (*out).nkeys = nkeys;
            (*out).cx = cx.cast();
            f2as_excl_fill_preds(rel, store, &mut *out, err);
            drop(_old_mcxt.take());
        }
    }
}
pub unsafe fn sift_r3_pg_store_compile_quals(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    quals: *const sift_abi::PgList,
    jsonqual: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut CSiftStoreQuals,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let nq = sift_r3_pg_list_len(quals);
        let njq = sift_r3_pg_list_len(jsonqual.cast());
        let keys = {
            f2_palloc_in(
                cx,
                ((nq + njq).max(1) as usize) * size_of::<CScanKeyData>(),
                false,
                err,
            )
        }
        .cast::<CScanKeyData>();
        if crate::common::err_failed(err) {
            return;
        }
        let mut rt_indices = Vec::<c_int>::new();
        for (i, cl) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()).enumerate() {
            let sk = keys.add(i);
            let mut nr = expr::F2AsNodeInfo {
                node: cl.cast(),
                ..Default::default()
            };
            if sift_f2as_node_info(&mut nr, err) != SiftStatus::Ok {
                return;
            }
            let opnd = if nr.kind == 7 {
                let (_, vr) = expr::read_node_info(nr.arguments.cast(), err);
                {
                    sift_pg_base::guard::opt_slice_mut(sk.cast::<u8>(), size_of::<CScanKeyData>())
                        .fill(0);
                    (*sk).sk_attno = vr.attribute as i16;
                    (*sk).sk_flags = SK_ISNULL
                        | if nr.is_null {
                            SK_SEARCHNULL
                        } else {
                            SK_SEARCHNOTNULL
                        };
                }
                ptr::null_mut()
            } else if nr.kind == 8 {
                let a0 = sift_r3_pg_list_nth(nr.arguments.cast(), 0);
                let a1 = sift_r3_pg_list_nth(nr.arguments.cast(), 1);
                {
                    f2as_excl_key_of_op(
                        store,
                        nr.identifier,
                        nr.metadata,
                        SK_SEARCHARRAY,
                        a0,
                        a1,
                        sk,
                        err,
                    );
                }
                a1
            } else {
                let a0 = sift_r3_pg_list_nth(nr.arguments.cast(), 0);
                let a1 = sift_r3_pg_list_nth(nr.arguments.cast(), 1);
                {
                    f2as_excl_key_of_op(store, nr.identifier, nr.metadata, 0, a0, a1, sk, err)
                };
                a1
            };
            if crate::common::err_failed(err) {
                return;
            }
            if !opnd.is_null() {
                let (_, or) = expr::read_node_info(opnd.cast(), err);
                if or.kind != 4 {
                    rt_indices.push(i as c_int);
                }
            }
        }
        let (_, rfr) = f2_rel_fields(rel, false, err);
        let mut nkeys = nq;
        let mut jr = expr::F2AsJsonKeys {
            count: rfr.oid,
            index: nkeys,
            spec: (jsonqual).cast(),
            keys: (keys).cast(),
        };
        if { sift_f2as_json_keys(&mut jr, err) } != SiftStatus::Ok {
            return;
        }
        nkeys = jr.index;
        if rt_indices.is_empty() {
            {
                sift_r3_pg_store_key_preds(rel, store, keys.cast(), nkeys, cx, out, err)
            };
        } else {
            let qcx = f2_mcxt_create(2, cx, c"sift store quals", err);
            let rt_arr = {
                f2_palloc_in(
                    cx,
                    core::mem::size_of::<StoreRuntimeKey>() * rt_indices.len(),
                    false,
                    err,
                )
            };
            if crate::common::err_failed(err) {
                return;
            }
            sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), size_of::<CSiftStoreQuals>())
                .fill(0);
            let q = &mut *out;
            (q.keys, q.nkeys, q.cx, q.nrt, q.rt) = (
                keys.cast(),
                nkeys,
                qcx.cast(),
                rt_indices.len() as c_int,
                rt_arr,
            );
            for (i, &k) in rt_indices.iter().enumerate() {
                let cl = sift_r3_pg_list_nth(quals, k);
                let (_, nr) = expr::read_node_info(cl.cast(), err);
                let opnd = sift_r3_pg_list_nth(nr.arguments.cast(), 1);
                let mut ir = expr::F2AsInitExpr {
                    expression: opnd.cast(),
                    ..Default::default()
                };
                let mut tr = expr::F2AsTypeOid {
                    kind: 1,
                    node: opnd.cast(),
                    ..Default::default()
                };
                if sift_f2as_init_expr(&mut ir, err) != SiftStatus::Ok
                    || sift_f2as_type_oid(&mut tr, err) != SiftStatus::Ok
                {
                    return;
                }
                let key = StoreRuntimeKey {
                    index: k,
                    expr: ir.state.cast(),
                    typ: tr.result,
                };
                rt_arr.cast::<StoreRuntimeKey>().add(i).write(key);
            }
        }
    }
}
pub unsafe fn sift_r3_pg_store_bind_quals(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    q: *mut CSiftStoreQuals,
    econtext: *mut sift_abi::PgExprContext,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let qcx: *mut HostMemCtx = (*q).cx.cast();
        MemoryContextReset(qcx);
        let mut ecr = expr::F2AsResetContext {
            free_context: false,
            context: econtext.cast(),
        };
        if sift_f2as_reset_context(&mut ecr, err) != SiftStatus::Ok {
            return;
        }
        let mut _old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(qcx));
        let runtime = {
            let ptr: *const StoreRuntimeKey = (*q).rt.cast();
            sift_pg_base::guard::opt_slice(ptr, (*q).nrt.max(0) as usize)
        };
        let keys = (*q).keys.cast::<CScanKeyData>();
        for &StoreRuntimeKey {
            index: kidx,
            expr,
            typ,
        } in runtime
        {
            let mut ev = expr::F2AsEvalExpr {
                use_context: true,
                state: expr.cast(),
                context: econtext.cast(),
                ..Default::default()
            };
            let mut ty = expr::F2AsTypeLayout {
                type_id: typ,
                ..Default::default()
            };
            if sift_f2as_eval_expr(&mut ev, err) != SiftStatus::Ok
                || sift_f2as_type_layout(&mut ty, err) != SiftStatus::Ok
            {
                drop(_old_mcxt.take());
                return;
            }
            let sk = keys.add(kidx as usize);
            let cur_fl: c_int = (*sk).sk_flags;
            if ev.is_null {
                (*sk).sk_argument = 0;
                (*sk).sk_flags = cur_fl | SK_ISNULL;
            } else {
                let mut dc = expr::F2AsCopyDatum {
                    datum: ev.datum,
                    by_value: ty.by_value,
                    length: ty.length,
                    ..Default::default()
                };
                if { sift_f2as_copy_datum(&mut dc, err) } != SiftStatus::Ok {
                    drop(_old_mcxt.take());
                    return;
                }
                (*sk).sk_argument = dc.copy as usize;
                (*sk).sk_flags = cur_fl & !SK_ISNULL;
            }
        }
        {
            f2as_excl_fill_preds(rel, store, &mut *q, err);
            drop(_old_mcxt.take());
        }
    }
}
