use crate::common::{
    bms_is_subset, bms_next_member, get_rel_relam, sift_agg_arms_noted, sift_derived_proj_orderable,
};
use crate::consts::{
    FIRST_LOW_INVALID_HEAP_ATTNO, RELKIND_INDEX, SIFT_DERIVED_HAS_WHERE_EXC,
    SIFT_PROJLINK_HAS_WHERE_EXC,
};
use crate::leaf::pg_context::{sift_r3_pg_bms_add, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_ext, f2_cat_name, f2_ext1, f2_op_err, f2_op_strat, f2_palloc_in,
    f2_rel_close, f2_rel_fields, f2_type_oid, sift_f2as_advice, sift_f2as_catalog_name,
    sift_f2as_derived_base, sift_f2as_derived_ready, sift_f2as_derived_spec, sift_f2as_explain,
    sift_f2as_horizon_guard, sift_f2as_index_info, sift_f2as_node_info, sift_f2as_note_unusable,
    sift_f2as_or_consts, sift_f2as_path_key, sift_f2as_planner_keys, sift_f2as_quarantine_guard,
    sift_f2as_quarantine_planned, sift_f2as_quarantined, sift_f2as_refuse_candidate,
    sift_f2as_rel_info, sift_f2as_restriction, sift_f2as_type_oid, sift_f2as_varattnos,
};
use crate::leaf::trampolines::sift_agg_proj_plan_rest_rows;
use crate::preagg::core::abi::CSiftAggProjHost;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, PgBitmapset, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::CSiftProjLink;
use sift_pg_agg_exec::misc::sift_enable_agg;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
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
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    matched: bool,
}
#[repr(C)]
struct F2AsProjSrcCtx {
    index: *mut HostRel,
    base: *const c_void,
    ledger: *mut c_void,
    ready: bool,
}
pub(crate) unsafe fn f2as_proj_pick_cb_rs(arg: *mut c_void) {
    unsafe {
        let ctx = &mut *arg.cast::<F2AsProjPickCtx>();
        let base_rel: *mut c_void = (*ctx.base.cast::<CSiftDerivedBase>()).rel.cast();
        let base_store: *mut sift_pg_table::types::CSiftF2Store =
            (*ctx.base.cast::<CSiftDerivedBase>()).store.cast();
        let mut h = CSiftAggProjHost::default();
        let hp = &raw mut h;
        (*hp).rel = base_rel.cast();
        (*hp).store = base_store;
        (*hp).derived = ctx.index.cast();
        pg_global::call(|eb| {
            let mut rfr = SiftF2AsPgReq::sub(3).p(0, base_rel);
            if f2_op_err(2, &mut rfr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            if rfr.i32s[1] as core::ffi::c_char == RELKIND_INDEX as core::ffi::c_char {
                let mut hor = SiftF2AsPgReq::sub(0).i(1, 0).i(2, 2).u(0, rfr.u32s[1]);
                if f2_op_err(2, &mut hor, eb) != SiftStatus::Ok {
                    return crate::common::err_status(eb);
                }
                (*hp).heap = hor.p[0].cast();
            }
            let mut gr1 = SiftF2AsPgReq::default().b(1, false).p(0, base_rel);
            let _ = sift_f2as_horizon_guard(&mut gr1, eb);
            let bg = gr1.b[0];
            let mut gr2 = SiftF2AsPgReq::default().b(1, false).p(0, ctx.index);
            let _ = sift_f2as_horizon_guard(&mut gr2, eb);
            let dg = gr2.b[0];
            let mut ledger: CDerivedLedger = FromZeros::new_zeroed();
            let mut lr = SiftF2AsPgReq::default()
                .b(1, true)
                .b(2, false)
                .p(0, ctx.index)
                .p(1, ctx.base.cast_mut())
                .p(2, &raw mut ledger);
            if sift_f2as_derived_ready(&mut lr, eb) == SiftStatus::Ok {
                ctx.matched = lr.b[0];
                if ctx.matched {
                    let (_, ir) = f2_rel_fields(ctx.index, false, eb);
                    *ctx.rest = sift_agg_proj_plan_rest_rows(*hp, ir.p[3].cast(), ctx.all);
                } else {
                    let mut ur = SiftF2AsPgReq::default()
                        .p(0, ctx.index)
                        .p(1, ctx.base.cast_mut())
                        .p(2, &raw mut ledger);
                    let _ = sift_f2as_note_unusable(&mut ur, eb);
                }
            }
            let mut ugr = SiftF2AsPgReq::default().b(1, true).b(0, dg).p(0, ctx.index);
            let _ = sift_f2as_horizon_guard(&mut ugr, eb);
            ugr.b[0] = bg;
            ugr.p[0] = base_rel;
            let _ = sift_f2as_horizon_guard(&mut ugr, eb);
            if !(*hp).heap.is_null() {
                let _ = f2_rel_close(2, (*hp).heap, 0, eb);
            }
            crate::common::err_status(eb)
        });
    }
}
pub(crate) unsafe fn f2as_proj_src_cb_rs(arg: *mut c_void) {
    unsafe {
        let c = &mut *arg.cast::<F2AsProjSrcCtx>();
        let mut lr = SiftF2AsPgReq::default()
            .b(1, false)
            .b(2, false)
            .p(0, c.index)
            .p(1, c.base.cast_mut())
            .p(2, c.ledger);
        pg_global::call(|eb| sift_f2as_derived_ready(&mut lr, eb));
        c.ready = lr.b[0];
    }
}
unsafe fn f2_rel_index_list(rel: *const c_void, err: &mut SiftErrBuf) -> *mut sift_abi::PgList {
    let (st, rr) = unsafe { f2_ext1(sift_f2as_rel_info, rel.cast_mut(), err) };
    if st == SiftStatus::Ok {
        rr.p[1].cast()
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_r3_pg_proj_am_indexes(rel: *const c_void, err: &mut SiftErrBuf) -> *mut c_void {
    unsafe {
        let mut idxs = ptr::null_mut();
        let am = (*(crate::host().sift_catalog)()).proj_am;
        if !(sift_enable_agg.load(core::sync::atomic::Ordering::Relaxed)
            && sift_enable_scan
            && am != 0)
        {
            return idxs;
        }
        let list = f2_rel_index_list(rel, err);
        for i in 0..sift_r3_pg_list_len(list) {
            let ix = sift_r3_pg_list_nth(list, i);
            let (st, ir) = f2_ext1(sift_f2as_index_info, ix, err);
            if st != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if ir.u32s[1] != am || ir.b[0] {
                continue;
            }
            if ir.b[1] {
                let mut ar = SiftF2AsPgReq::sub(0).ptrs((idxs, ix));
                if f2_op_err(1, &mut ar, err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                idxs = ar.p[0];
            } else if sift_agg_arms_noted() {
                let mut cand = crate::preagg::core::abi::CSiftRefusalCandidate {
                    indexoid: ir.u32s[0],
                    amoid: ir.u32s[1],
                    cube_ordinal: -1,
                    _pad0: 0,
                    coverage: -1.0,
                    linked_ratio: -1.0,
                };
                let mut nr = SiftF2AsPgReq::default().i(1, 0).u(0, ir.u32s[0]);
                let _ = sift_f2as_catalog_name(&mut nr, err);
                let mut rf = SiftF2AsPgReq::default().p(0, &raw mut cand).p(1, nr.p[1]);
                let _ = sift_f2as_refuse_candidate(&mut rf, err);
            }
        }
        idxs
    }
}
pub unsafe fn sift_r3_pg_proj_am_base_index(
    rel: *const c_void,
    heap: *mut HostRel,
    base: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        if base.is_null() || base == heap.cast() {
            return ptr::null_mut();
        }
        let mut br = SiftF2AsPgReq::sub(3).p(0, base);
        let mut rr = SiftF2AsPgReq::default().p(0, rel.cast_mut());
        if f2_op_err(2, &mut br, err) != SiftStatus::Ok || { sift_f2as_rel_info(&mut rr, err) }
            != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let want_oid = br.u32s[0];
        let list = rr.p[1];
        let n = sift_r3_pg_list_len(list.cast());
        for i in 0..n {
            let ix = sift_r3_pg_list_nth(list.cast(), i);
            let mut ir = SiftF2AsPgReq::default().p(0, ix);
            if sift_f2as_index_info(&mut ir, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if ir.u32s[0] == want_oid && ir.b[1] {
                return ix;
            }
        }
        ptr::null_mut()
    }
}
unsafe fn proj_quar_guard(
    idx: *mut HostRel,
    cb_slot: usize,
    ctx: *mut c_void,
    why: &'static core::ffi::CStr,
    err: &mut SiftErrBuf,
) -> bool {
    let mut gr =
        SiftF2AsPgReq::default().ptrs((idx, cbs_ext().p[cb_slot], ctx, why.as_ptr().cast_mut()));
    unsafe { sift_f2as_quarantine_guard(&mut gr, err) == SiftStatus::Ok && gr.b[0] }
}
pub unsafe fn sift_r3_pg_proj_am_pick(
    idx: *mut HostRel,
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut qr = SiftF2AsPgReq::default().p(0, idx);
        if sift_f2as_quarantined(&mut qr, err) != SiftStatus::Ok {
            return false;
        }
        if qr.b[0] {
            let mut pr = SiftF2AsPgReq::default().p(0, idx);
            let _ = sift_f2as_quarantine_planned(&mut pr, err);
            return false;
        }
        let mut psr = SiftF2AsPgReq::default()
            .p(0, idx)
            .p(1, base.cast_mut())
            .p(2, cols.cast_mut())
            .p(3, spec);
        if sift_f2as_derived_spec(&mut psr, err) != SiftStatus::Ok || !psr.b[0] {
            return false;
        }
        let mut ctx = F2AsProjPickCtx {
            index: idx,
            base,
            cols,
            spec,
            all,
            rest,
            matched: false,
        };
        proj_quar_guard(
            idx,
            2,
            (&raw mut ctx).cast(),
            c"could not be inspected during planning",
            err,
        ) && ctx.matched
    }
}
pub(crate) unsafe fn f2_proj_am_source_err(
    ctx: *mut c_void,
    src: *mut c_void,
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
        let mut br = SiftF2AsPgReq::default()
            .p(0, heap)
            .p(1, idx)
            .p(2, (*h).rel)
            .p(3, (*h).store)
            .p(4, &raw mut base);
        if sift_f2as_derived_base(&mut br, err) != SiftStatus::Ok {
            return false;
        }
        let mut ledger: CDerivedLedger = FromZeros::new_zeroed();
        let mut sc = F2AsProjSrcCtx {
            index: idx.cast(),
            base: (&raw const base).cast(),
            ledger: (&raw mut ledger).cast(),
            ready: false,
        };
        if !proj_quar_guard(
            idx.cast(),
            3,
            (&raw mut sc).cast(),
            c"could not be opened during execution",
            err,
        ) || !sc.ready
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
        let mut psr = SiftF2AsPgReq::default()
            .p(0, idx)
            .p(1, &raw mut base)
            .p(2, (&raw mut (*proj_ctx).cols))
            .p(3, (&raw mut (*src).spec));
        if sift_f2as_derived_spec(&mut psr, err) != SiftStatus::Ok || !psr.b[0] {
            return false;
        }
        let (_, rfr) = f2_rel_fields(idx.cast(), false, err);
        let name_bytes = CStr::from_ptr(rfr.p[3].cast::<c_char>()).to_bytes();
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
        let mut pv = SiftF2AsPgReq::default().p(0, rfr.p[2]).p(1, &raw mut pr);
        let _ = sift_f2as_varattnos(&mut pv, err);
        let base_store: *const c_void = base.store;
        let base_leaf: *const i16 = base.leaf;
        let leaf_attno: *const i16 =
            (*base_store.cast::<sift_pg_table::types::CSiftF2Store>()).leaf_attno;
        let (mut pbl, mut bit) = (0u64, -1);
        loop {
            bit = bms_next_member(pr, bit);
            if bit < 0 {
                break;
            }
            let att_idx = (bit + FIRST_LOW_INVALID_HEAP_ATTNO) as usize;
            let lf = (*base_leaf.add(att_idx)) as usize;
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
                let mut qr = SiftF2AsPgReq::default().p(0, idx);
                let _ = sift_f2as_quarantined(&mut qr, eb);
                if qr.b[0] {
                    used = 0;
                }
            }
            if used < 0 {
                let mut gr = SiftF2AsPgReq::default().b(1, false).p(0, idx);
                let _ = sift_f2as_horizon_guard(&mut gr, eb);
                let g = gr.b[0];
                let mut ledger: CDerivedLedger = FromZeros::new_zeroed();
                let mut lr = SiftF2AsPgReq::default()
                    .b(1, false)
                    .b(2, true)
                    .p(0, idx)
                    .p(2, &raw mut ledger);
                let _ = sift_f2as_derived_ready(&mut lr, eb);
                gr.b[1] = true;
                gr.b[0] = g;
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
            let mut er = SiftF2AsPgReq::default().i(1, used).p(0, rfr.p[3]).p(1, es);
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
        let col_am = (*(crate::host().sift_catalog)()).col_am;
        let v2_major = sift_col_v2_ops.major;
        let list = f2_rel_index_list(rel.cast(), err);
        for i in 0..sift_r3_pg_list_len(list) {
            let ix = sift_r3_pg_list_nth(list, i);
            let (st, ir) = f2_ext1(sift_f2as_index_info, ix, err);
            if st != SiftStatus::Ok {
                return ptr::null();
            }
            if ir.u32s[1] != col_am || !ir.b[2] || ir.b[0] {
                continue;
            }
            let mut er = SiftF2AsPgReq::sub(8).u(0, ir.u32s[0]);
            if f2_op_err(3, &mut er, err) != SiftStatus::Ok || er.i32s[1] != i32::from(v2_major) {
                continue;
            }
            let mut at = ptr::null_mut();
            let keys = ir.p[1].cast::<i16>();
            for k in 0..ir.i32s[1].max(0) as usize {
                let kv = i32::from(*keys.add(k));
                if kv > 0 {
                    at = sift_r3_pg_bms_add(ptr::null_mut(), at, kv, err);
                }
            }
            if bms_is_subset(req, at) {
                let mut nr = SiftF2AsPgReq::default().i(1, 0).u(0, ir.u32s[0]);
                let _ = sift_f2as_catalog_name(&mut nr, err);
                return nr.p[1].cast();
            }
        }
        ptr::null()
    }
}
pub unsafe fn sift_r3_pg_proj_index_advice(
    root: *mut c_void,
    rel: *mut HostRel,
    table: u32,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut rtr = SiftF2AsPgReq::default().p(0, root);
        let mut relr = SiftF2AsPgReq::default().p(0, rel);
        if sift_f2as_planner_keys(&mut rtr, err) != SiftStatus::Ok
            || sift_f2as_rel_info(&mut relr, err) != SiftStatus::Ok
        {
            return;
        }
        let qpk = rtr.p[1];
        let npk = sift_r3_pg_list_len(qpk.cast());
        let max_k = cbs_ext().i32s[2];
        if npk > max_k {
            return;
        }
        let mut keys = String::new();
        let mut req: *mut PgBitmapset = ptr::null_mut();
        for i in 0..npk {
            let pk = sift_r3_pg_list_nth(qpk.cast(), i);
            let mut pkr = SiftF2AsPgReq::default().p(0, pk);
            if sift_f2as_path_key(&mut pkr, err) != SiftStatus::Ok {
                return;
            }
            if sift_r3_pg_list_len(pkr.p[1].cast()) != 1 || pkr.p[2].is_null() {
                return;
            }
            let mut vr = SiftF2AsPgReq::default().p(0, pkr.p[2]);
            if sift_f2as_node_info(&mut vr, err) != SiftStatus::Ok
                || vr.i32s[1] != 3
                || vr.u32s[0] != relr.u32s[0]
                || vr.i32s[2] <= 0
                || !sift_derived_proj_orderable(vr.u32s[2], pkr.u32s[0])
            {
                return;
            }
            let mut fr = SiftF2AsPgReq::default().i(1, 9).u(0, vr.u32s[2]);
            if sift_f2as_type_oid(&mut fr, err) != SiftStatus::Ok || pkr.u32s[1] != fr.u32s[1] {
                return;
            }
            let anr_p = f2_cat_name(1, table, vr.i32s[2], ptr::null_mut(), err);
            let mut anr = SiftF2AsPgReq::default();
            anr.p[1] = anr_p;
            let mut qir = SiftF2AsPgReq::default().i(1, 2).p(0, anr.p[1]);
            let _ = sift_f2as_catalog_name(&mut qir, err);
            let qn = CStr::from_ptr(qir.p[1].cast::<c_char>()).to_string_lossy();
            if !keys.is_empty() {
                keys.push_str(", ");
            }
            keys.push_str(&qn);
            if pkr.b[0] {
                keys.push_str(" DESC");
            }
            keys.push_str(if pkr.b[1] {
                " NULLS FIRST"
            } else {
                " NULLS LAST"
            });
            req = sift_r3_pg_bms_add(ptr::null_mut(), req, vr.i32s[2], err);
        }
        if qpk.is_null() && !rtr.p[2].is_null() {
            let bri = relr.p[3];
            let nb = sift_r3_pg_list_len(bri.cast());
            for i in 0..nb {
                let ri = sift_r3_pg_list_nth(bri.cast(), i);
                let mut cr = SiftF2AsPgReq::default().p(0, ri);
                let _ = sift_f2as_restriction(&mut cr, err);
                let mut ocr = SiftF2AsPgReq::default().p(0, cr.p[1]);
                if sift_f2as_or_consts(&mut ocr, err) != SiftStatus::Ok || ocr.p[1].is_null() {
                    continue;
                }
                let (_, vr) = f2_ext1(sift_f2as_node_info, ocr.p[1], err);
                if vr.u32s[0] != relr.u32s[0]
                    || vr.i32s[2] <= 0
                    || !sift_derived_proj_orderable(vr.u32s[2], vr.u32s[3])
                {
                    continue;
                }
                let fr_oid = f2_type_oid(9, vr.u32s[2], ptr::null_mut(), err);
                let mut fr = SiftF2AsPgReq::default();
                fr.u32s[1] = fr_oid;
                let sr_st = f2_op_strat(ocr.u32s[0], fr.u32s[1], err);
                let mut sr = SiftF2AsPgReq::default();
                sr.i32s[1] = sr_st;
                if sr.i32s[1] == 0 {
                    continue;
                }
                let mut sgl = SiftF2AsPgReq::sub(4).i(1, vr.i32s[2]);
                let _ = f2_op_err(1, &mut sgl, err);
                if !f2as_cov_proj_base(rel, sgl.p[0].cast(), err).is_null()
                    || get_rel_relam(table) == (*(crate::host().sift_catalog)()).tbl_am
                {
                    let anr_p = f2_cat_name(1, table, vr.i32s[2], ptr::null_mut(), err);
                    let mut anr = SiftF2AsPgReq::default();
                    anr.p[1] = anr_p;
                    let mut qir = SiftF2AsPgReq::default().i(1, 2).p(0, anr.p[1]);
                    let _ = sift_f2as_catalog_name(&mut qir, err);
                    keys.push_str(&CStr::from_ptr(qir.p[1].cast::<c_char>()).to_string_lossy());
                    req = sift_r3_pg_bms_add(ptr::null_mut(), req, vr.i32s[2], err);
                    break;
                }
            }
        }
        if keys.is_empty() {
            return;
        }
        let is_tbl = get_rel_relam(table) == (*(crate::host().sift_catalog)()).tbl_am;
        let base = if is_tbl {
            ptr::null()
        } else {
            f2as_cov_proj_base(rel, req, err)
        };
        if !is_tbl && base.is_null() {
            return;
        }
        let mut qr = SiftF2AsPgReq::default().i(1, 3).u(0, table);
        let _ = sift_f2as_catalog_name(&mut qr, err);
        let tq = CStr::from_ptr(qr.p[1].cast::<c_char>()).to_string_lossy();
        let base_clause = if !base.is_null() {
            let mut ql = SiftF2AsPgReq::default().i(1, 4).p(0, base.cast_mut());
            let _ = sift_f2as_catalog_name(&mut ql, err);
            format!(
                ", base = {}",
                CStr::from_ptr(ql.p[1].cast::<c_char>()).to_string_lossy()
            )
        } else {
            String::new()
        };
        let ddl = CString::new(format!(
            "CREATE INDEX ON {tq} USING sift_proj ({keys}) WITH (include = 'explicit'{base_clause})"
        ))
        .unwrap_or_default();
        let mut adv = SiftF2AsPgReq::default()
            .u(0, table)
            .i64v(0, relr.f64s[0] as i64)
            .p(0, ddl.as_ptr().cast_mut());
        let _ = sift_f2as_advice(&mut adv, err);
    }
}
