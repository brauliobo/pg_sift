use crate::common::{MemoryContextReset, pfree};
use crate::consts::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use crate::leaf::pg_context::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_main, f2_cur_mcxt, f2_ext1, f2_mcxt_create, f2_mcxt_switch, f2_op_err,
    f2_op_strat, f2_palloc_in, f2_rel_fields, sift_f2as_bounds_wanted, sift_f2as_col_preds,
    sift_f2as_copy_datum, sift_f2as_eval_expr, sift_f2as_init_expr, sift_f2as_json_keys,
    sift_f2as_node_info, sift_f2as_op_properties, sift_f2as_pg_phase, sift_f2as_private_strategy,
    sift_f2as_reset_context, sift_f2as_type_layout, sift_f2as_type_oid,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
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
struct F2asExclAddPartUnitsArgs<'a0, 'a1> {
    s: *mut c_void,
    u: &'a0 mut F2AsUnitList,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    tv: *const CSiftPartTailView,
    version: u64,
    cd_view_off: u32,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn f2as_excl_add_part_units(
    F2asExclAddPartUnitsArgs {
        s,
        u,
        e,
        d,
        tv,
        version,
        cd_view_off,
        err,
    }: F2asExclAddPartUnitsArgs<'_, '_>,
) {
    unsafe {
        let mut p_ref: CSiftParPartRef = FromZeros::new_zeroed();
        let rp = &raw mut p_ref;
        let scan = s.cast::<CSiftStoreScan>();
        {
            ptr::copy_nonoverlapping(d, (&raw mut (*rp).desc).cast(), 1);
            (*rp).cd_view_off = cd_view_off;
            sift_f2as_pg_phase(12);
        }
        let mut ser = SiftF2AsPgReq::sub(13)
            .ptrs((rp, e.cast_mut(), tv.cast_mut()))
            .u64v(0, version);
        if f2_op_err(8, &mut ser, err) != SiftStatus::Ok {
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
            let mut pr = SiftF2AsPgReq::sub(4)
                .b(0, false)
                .b(1, true)
                .u(0, (*e).part_id as u32)
                .ptrs(((*o).rel, d.cast_mut(), (*scan).store));
            if f2_op_err(5, &mut pr, err) != SiftStatus::Ok {
                return;
            }
            let pin = pr.p[3].cast::<CSiftF2PartPin>();
            let mut gsr = SiftF2AsPgReq::sub(10).ptrs((
                (*o).rel,
                (*pin).part,
                &raw mut (*scan).f,
                &raw mut (*scan).ks,
                &raw mut (*scan).plan,
                &raw mut spans,
                f2_cur_mcxt(),
            ));
            let st = f2_op_err(8, &mut gsr, err);
            let mut ur = SiftF2AsPgReq::sub(5).p(0, pin);
            let _ = f2_op_err(5, &mut ur, err);
            if st != SiftStatus::Ok {
                return;
            }
            gsr.i32s[1]
        };
        if u.stream.is_null() {
            let nrefs: u32 = (*u.out).nrefs;
            let need = nrefs + nspans.max(0) as u32;
            if need > u.cap {
                u.cap = (u.cap * 2).max(need);
                let mut rr = SiftF2AsPgReq::sub(4)
                    .p(0, (*u.out).refs)
                    .u64v(0, u64::from(u.cap) * size_of::<CSiftParPartRef>() as u64);
                if f2_op_err(0, &mut rr, err) != SiftStatus::Ok {
                    return;
                }
                (*u.out).refs = rr.p[1];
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
                let mut sr = SiftF2AsPgReq::sub(12).ptrs((u.stream, rp));
                if f2_op_err(8, &mut sr, err) != SiftStatus::Ok {
                    break;
                }
            } else {
                let refs = (*u.out).refs.cast::<CSiftParPartRef>();
                let nrefs: u32 = (*u.out).nrefs;
                {
                    ptr::copy_nonoverlapping(rp, refs.add(nrefs as usize), 1);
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
        let mut slab: CSiftPartDesc = FromZeros::new_zeroed();
        let d_use = if d.is_null() {
            let mut lbr = SiftF2AsPgReq::default()
                .p(0, tv)
                .p(1, &raw mut (*scan).ks)
                .p(2, &raw mut (*scan).tw);
            let store = (*scan).store;
            lbr.p[3] = (&raw mut (*store).spec).cast();
            pg_global::call(|eb| sift_f2as_bounds_wanted(&mut lbr, eb));
            if !lbr.b[0] {
                return;
            }
            let o = (*scan).o;
            let mut sdr = SiftF2AsPgReq::sub(19)
                .ptrs(((*o).rel, store, e))
                .u(0, (*part_tail_view).l0_head)
                .p(3, &raw mut slab);
            pg_global::call(|eb| f2_op_err(5, &mut sdr, eb));
            if !sdr.b[0] {
                return;
            }
            &raw const slab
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
                    f2as_excl_add_part_units(F2asExclAddPartUnitsArgs {
                        s: arg,
                        u: &mut u,
                        e: e.cast(),
                        d: d_use,
                        tv: tv.cast(),
                        version: 0,
                        cd_view_off: cd_off,
                        err: eb,
                    });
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
        {
            ptr::write_bytes(out, 0, 1);
            (*out).refs = refs;
            (*out).ref_bytes = size_of::<CSiftParPartRef>();
        }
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
                let mut pvr = SiftF2AsPgReq::sub(10)
                    .b(0, false)
                    .ptrs((rel, (*scan).store, scx));
                if f2_op_err(4, &mut pvr, err) != SiftStatus::Ok {
                    return;
                }
                view = pvr.p[3].cast();
            }
            (*scan).view = view;
        }
        let mut ehr = SiftF2AsPgReq::sub(6).ptrs((rel, &raw mut (*scan).view, scx));
        if f2_op_err(4, &mut ehr, err) != SiftStatus::Ok {
            return;
        }
        view = (*scan).view;
        let cdview: *mut c_void = (*scan).delta;
        let mut cdr = SiftF2AsPgReq::sub(7).ptrs((cdview, view.cast_mut()));
        if f2_op_err(6, &mut cdr, err) != SiftStatus::Ok {
            return;
        }
        let mut dr = SiftF2AsPgReq::sub(1).p(0, rel).p(2, snap);
        if f2_op_err(4, &mut dr, err) != SiftStatus::Ok {
            return;
        }
        let (nstaged, staged) = (dr.i32s[1], dr.p[1]);
        let count = nstaged as u64;
        let mut shared: StringInfoDataC = FromZeros::new_zeroed();
        let mut sr = SiftF2AsPgReq::sub(15).b(0, true).p(0, &raw mut shared);
        if f2_op_err(8, &mut sr, err) != SiftStatus::Ok {
            return;
        }
        sr.b[0] = false;
        sr.p[1] = (&raw const count).cast_mut().cast();
        sr.i32s[1] = 8;
        let _ = f2_op_err(8, &mut sr, err);
        if nstaged > 0 {
            sr.p[1] = staged;
            sr.i32s[1] = nstaged * 8;
            let _ = f2_op_err(8, &mut sr, err);
        }
        if !staged.is_null() {
            pfree(staged);
        }
        let possible: bool = (*scan).possible;
        if possible {
            let npart: c_int = (*view).npartitions;
            let parts_arr: *const CSiftPartitionEntry = (*view).partitions;
            let plists = (*view).partlists;
            let tails: *const CSiftPartTailView = (*view).tails;
            let mver: u64 = (*view).manifest_version;
            for i in 0..npart.max(0) as usize {
                let (e, tv) = (parts_arr.add(i), tails.add(i));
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
                let plist = plists.add(i);
                let np: c_int = (*plist).nparts;
                let lparts: *const CSiftPartDesc = (*plist).parts;
                let hcd = (*tv).has_col_delta;
                let ncd: c_int = (*tv).ncd_entries;
                for j in 0..np.max(0) as usize {
                    let lp = lparts.add(j);
                    if sift_store_part_wanted(s.cast(), hcd, lp, dirty.as_ptr()) {
                        if cd_view_off == 0 && ncd > 0 {
                            let mut cr =
                                SiftF2AsPgReq::sub(14).ptrs((&raw mut shared, tv.cast_mut()));
                            if f2_op_err(8, &mut cr, err) != SiftStatus::Ok {
                                return;
                            }
                            cd_view_off = cr.u32s[0];
                        }
                        {
                            f2as_excl_add_part_units(F2asExclAddPartUnitsArgs {
                                s,
                                u: &mut u,
                                e,
                                d: lp,
                                tv,
                                version: mver,
                                cd_view_off,
                                err,
                            });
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
        let mut r = SiftF2AsPgReq::sub(11).u64v(0, bytes as u64).ptrs((
            (*o).rel,
            (*o).snap,
            emit.cast_mut(),
            arg,
            cbs[6],
            s,
        ));
        if f2_op_err(8, &mut r, err) != SiftStatus::Ok {
            return 0;
        }
        r.u64s[1] as usize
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
        let mut rr = SiftF2AsPgReq::sub(3).p(0, rel);
        if f2_op_err(2, &mut rr, err) != SiftStatus::Ok {
            return;
        }
        let schema: *const CSiftColSchema = (*store).schema;
        let mut ck = CColKeys {
            defs: (*schema).cols.cast(),
            ndefs: (*schema).ncols,
            first: (*store).att_first,
            idesc: rr.p[1],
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
        let mut kp = SiftF2AsPgReq::default()
            .i(1, nkeys)
            .p(0, q.keys)
            .p(1, preds)
            .p(2, (&raw mut ck));
        if sift_f2as_col_preds(&mut kp, err) != SiftStatus::Ok {
            return;
        }
        q.preds = preds.cast();
        q.possible = kp.b[0];
        q.recheck = kp.b[1];
        q.npreds = kp.i32s[2];
    }
}
struct F2asExclKeyOfOpArgs {
    store: *const sift_pg_table::types::CSiftF2Store,
    opno: u32,
    collid: u32,
    flags: c_int,
    var_n: *const c_void,
    operand: *const c_void,
    out_sk: *mut CScanKeyData,
    err: *mut SiftErrBuf,
}
unsafe fn f2as_excl_key_of_op(
    F2asExclKeyOfOpArgs {
        store,
        opno,
        collid,
        flags,
        var_n,
        operand,
        out_sk,
        err,
    }: F2asExclKeyOfOpArgs,
) {
    unsafe {
        let (_, vr) = f2_ext1(sift_f2as_node_info, var_n.cast_mut(), err);
        let attno = vr.i32s[2] as i16;
        {
            ptr::write_bytes(out_sk, 0, 1);
            (*out_sk).sk_flags = flags;
            (*out_sk).sk_attno = attno;
            (*out_sk).sk_collation = collid;
        }
        let (_, or) = f2_ext1(sift_f2as_node_info, operand.cast_mut(), err);
        if or.i32s[1] == 4 {
            (*out_sk).sk_argument = or.u64s[0] as usize;
            if or.b[0] {
                (*out_sk).sk_flags = flags | SK_ISNULL;
            }
        }
        let opf_arr: *const u32 = (*store).opfamily;
        let opf = *opf_arr.add(attno as usize);
        let sr_st = f2_op_strat(opno, opf, err);
        let mut sr = SiftF2AsPgReq::default();
        sr.i32s[1] = sr_st;
        let (strat, rt) = if sr.i32s[1] == 0 {
            let mut pr = SiftF2AsPgReq::default().u(0, opno).u(1, opf);
            let _ = sift_f2as_private_strategy(&mut pr, err);
            let mut er = SiftF2AsPgReq::default().i(1, 1).p(0, operand.cast_mut());
            let _ = sift_f2as_type_oid(&mut er, err);
            (pr.i32s[1], er.u32s[1])
        } else {
            let mut pr = SiftF2AsPgReq::default().u(0, opno).u(1, opf);
            let _ = sift_f2as_op_properties(&mut pr, err);
            (pr.i32s[1], pr.u32s[3])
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
        let old = f2_mcxt_switch(cx);
        {
            ptr::write_bytes(out, 0, 1);
            (*out).keys = keys.cast_mut();
            (*out).nkeys = nkeys;
            (*out).cx = cx.cast();
            f2as_excl_fill_preds(rel, store, &mut *out, err);
            let _ = f2_mcxt_switch(old);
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
        for i in 0..nq {
            let (cl, sk) = (sift_r3_pg_list_nth(quals, i), keys.add(i as usize));
            let mut nr = SiftF2AsPgReq::default().p(0, cl);
            if sift_f2as_node_info(&mut nr, err) != SiftStatus::Ok {
                return;
            }
            let opnd = if nr.i32s[1] == 7 {
                let (_, vr) = f2_ext1(sift_f2as_node_info, nr.p[1], err);
                {
                    ptr::write_bytes(sk, 0, 1);
                    (*sk).sk_attno = vr.i32s[2] as i16;
                    (*sk).sk_flags = SK_ISNULL
                        | if nr.b[0] {
                            SK_SEARCHNULL
                        } else {
                            SK_SEARCHNOTNULL
                        };
                }
                ptr::null_mut()
            } else if nr.i32s[1] == 8 {
                let a0 = sift_r3_pg_list_nth(nr.p[1].cast(), 0);
                let a1 = sift_r3_pg_list_nth(nr.p[1].cast(), 1);
                {
                    f2as_excl_key_of_op(F2asExclKeyOfOpArgs {
                        store,
                        opno: nr.u32s[0],
                        collid: nr.u32s[1],
                        flags: SK_SEARCHARRAY,
                        var_n: a0,
                        operand: a1,
                        out_sk: sk,
                        err,
                    });
                }
                a1
            } else {
                let a0 = sift_r3_pg_list_nth(nr.p[1].cast(), 0);
                let a1 = sift_r3_pg_list_nth(nr.p[1].cast(), 1);
                f2as_excl_key_of_op(F2asExclKeyOfOpArgs {
                    store,
                    opno: nr.u32s[0],
                    collid: nr.u32s[1],
                    flags: 0,
                    var_n: a0,
                    operand: a1,
                    out_sk: sk,
                    err,
                });
                a1
            };
            if crate::common::err_failed(err) {
                return;
            }
            if !opnd.is_null() {
                let (_, or) = f2_ext1(sift_f2as_node_info, opnd, err);
                if or.i32s[1] != 4 {
                    rt_indices.push(i);
                }
            }
        }
        let (_, rfr) = f2_rel_fields(rel, false, err);
        let mut nkeys = nq;
        let mut jr = SiftF2AsPgReq::default()
            .u(0, rfr.u32s[0])
            .i(1, nkeys)
            .p(0, jsonqual)
            .p(1, keys);
        if sift_f2as_json_keys(&mut jr, err) != SiftStatus::Ok {
            return;
        }
        nkeys = jr.i32s[1];
        if rt_indices.is_empty() {
            sift_r3_pg_store_key_preds(rel, store, keys.cast(), nkeys, cx, out, err);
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
            {
                ptr::write_bytes(out, 0, 1);
                (*out).keys = keys.cast();
                (*out).nkeys = nkeys;
                (*out).cx = qcx.cast();
                (*out).nrt = rt_indices.len() as i32;
                (*out).rt = rt_arr;
            }
            for (i, &k) in rt_indices.iter().enumerate() {
                let cl = sift_r3_pg_list_nth(quals, k);
                let (_, nr) = f2_ext1(sift_f2as_node_info, cl, err);
                let opnd = sift_r3_pg_list_nth(nr.p[1].cast(), 1);
                let mut ir = SiftF2AsPgReq::default().p(0, opnd);
                let mut tr = SiftF2AsPgReq::default().i(1, 1).p(0, opnd);
                if sift_f2as_init_expr(&mut ir, err) != SiftStatus::Ok
                    || sift_f2as_type_oid(&mut tr, err) != SiftStatus::Ok
                {
                    return;
                }
                let key = StoreRuntimeKey {
                    index: k,
                    expr: ir.p[1].cast(),
                    typ: tr.u32s[1],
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
        let mut ecr = SiftF2AsPgReq::default().b(0, false).p(0, econtext);
        if sift_f2as_reset_context(&mut ecr, err) != SiftStatus::Ok {
            return;
        }
        let old = f2_mcxt_switch(qcx);
        let runtime = sift_pg_base::guard::opt_slice(
            (*q).rt.cast::<StoreRuntimeKey>(),
            (*q).nrt.max(0) as usize,
        );
        let keys = (*q).keys.cast::<CScanKeyData>();
        for &StoreRuntimeKey {
            index: kidx,
            expr,
            typ,
        } in runtime
        {
            let mut ev = SiftF2AsPgReq::default()
                .b(1, true)
                .p(0, expr)
                .p(1, econtext);
            let mut ty = SiftF2AsPgReq::default().u(0, typ);
            if sift_f2as_eval_expr(&mut ev, err) != SiftStatus::Ok
                || sift_f2as_type_layout(&mut ty, err) != SiftStatus::Ok
            {
                let _ = f2_mcxt_switch(old);
                return;
            }
            let sk = keys.add(kidx as usize);
            let cur_fl: c_int = (*sk).sk_flags;
            if ev.b[0] {
                (*sk).sk_argument = 0;
                (*sk).sk_flags = cur_fl | SK_ISNULL;
            } else {
                let mut dc = SiftF2AsPgReq::default()
                    .u64v(0, ev.u64s[0])
                    .b(0, ty.b[0])
                    .i(1, ty.i32s[1]);
                if sift_f2as_copy_datum(&mut dc, err) != SiftStatus::Ok {
                    let _ = f2_mcxt_switch(old);
                    return;
                }
                (*sk).sk_argument = dc.u64s[1] as usize;
                (*sk).sk_flags = cur_fl & !SK_ISNULL;
            }
        }
        {
            f2as_excl_fill_preds(rel, store, &mut *q, err);
            let _ = f2_mcxt_switch(old);
        }
    }
}
