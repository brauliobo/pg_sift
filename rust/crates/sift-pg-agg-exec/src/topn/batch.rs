use crate::abi::entry::{sift_agg_rows_finish, sift_agg_rows_new, sift_agg_rows_next};
use crate::abi::par::{
    PG_PARAM_EXTERN, PWT_TAG_CONST, PWT_TAG_NULLTEST, PWT_TAG_OPEXPR, PWT_TAG_PARAM,
    PWT_TAG_RELABEL, PWT_TAG_SCALARARRAYOP, PWT_TAG_VAR, SIFT_TOURN_MAX_KEYS,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    ChangeVarNodes, CreateExprContext, FreeExprContext, c_try, check_interrupts, copyObjectImpl,
    exprType, fast_estate, get_commutator, getBaseType, lappend, list_len, list_nth_ptr, mcxt_cur,
    node_fields, node_tag, palloc0, pwt_pg_entry, sift_plan_array, sift_plan_nulltest,
    sift_plan_operator, table_open, u64_p,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::{
    CSiftAggSkipStats, CSiftAggTopNSource, CSiftAggTopNSpec, CSiftStoreOps, CSiftStoreSchema,
    CSiftTopNWinRow, CSiftTournOps,
};
use crate::common::agg_class_of_oid;
use crate::consts::SAGG_C_TEXT;
use crate::group::topk::CSiftAggTopKItem;
use crate::host::{
    sift_agg_bind_params, sift_agg_input_holds, sift_agg_pgexpr_exec, sift_agg_rel_open,
    sift_agg_vec_type, sift_mem_allocset_create, sift_store_ops_for_oid,
};
use crate::pg::externs::{get_op_opfamily_strategy, pfree, table_close};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::abi_unnest::CSiftAggInCol;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::topn::rows::{sift_agg_rows_end, sift_agg_rows_key};
use crate::topn::tourn::{sift_tourn_offer, sift_tourn_push};
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::NUMERICOID;
use sift_agg_exec::topn_scan::datum_order_i64;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
const BT_LESS_STRAT: i32 = 1;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER as BT_EQUAL_STRAT;
const BT_GREATER_STRAT: i32 = 5;
const STOK_L0_SLAB: u32 = 0;
pub use sift_pg_base::abi::consts::SIFT_AGG_MAX_COLS;
/* ---- 1. TblTopSrc (`sift_agg_topn_table_open`) ---- */
#[repr(C)]
struct TblTopSrc {
    src: *mut CSiftAggSource,
    rel: *mut sift_abi::HostRel,
    ops: *const CSiftStoreOps,
    estate: *mut sift_abi::PgExecutorState,
    cx: *mut HostMemCtx,
    spec: CSiftAggTopNSpec,
    clauses: *mut sift_abi::PgList,
    key_slot: [c_int; SIFT_TOURN_MAX_KEYS],
    skips: CSiftAggSkipStats,
    fetches: u64,
}
unsafe fn strip_domain_relabel(n: *mut sift_abi::PgNode) -> Result<*mut c_void, SiftError> {
    if node_tag(n.cast()) != PWT_TAG_RELABEL {
        return Ok(n.cast());
    }
    let rf = node_fields(22, n.cast())?;
    let arg: *mut u8 = u64_p(rf[0]);
    if node_tag(arg.cast()) == PWT_TAG_VAR {
        let bt = unsafe { c_try(|| getBaseType(exprType(arg.cast())))? };
        if bt == (rf[1] as u32) {
            return Ok(arg.cast());
        }
    }
    Ok(n.cast())
}
unsafe fn index_operand_ok(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let tag = node_tag(n.cast());
    if tag == PWT_TAG_CONST {
        return Ok(node_fields(1, n.cast())?[1] == 0);
    }
    Ok(tag == PWT_TAG_PARAM && node_fields(2, n.cast())?[0] == PG_PARAM_EXTERN)
}
unsafe fn index_var_ok(
    v: *const sift_abi::handles::Var,
    rti: u32,
    schema: &CSiftStoreSchema,
    need_opfamily: bool,
) -> Result<bool, SiftError> {
    let vf = node_fields(0, v.cast())?;
    let vno = vf[0] as u32;
    let vatt = vf[1] as i64 as i32;
    let vtype = vf[3] as u32;
    if vno != rti || vatt < 1 || vatt > schema.natts || schema.att_first.is_null() {
        return Ok(false);
    }
    unsafe {
        if *schema.att_first.add(vatt as usize) < 0 {
            return Ok(false);
        }
        if !need_opfamily {
            return Ok(true);
        }
        Ok(!schema.att_opfamily.is_null()
            && *schema.att_opfamily.add(vatt as usize) != 0
            && agg_class_of_oid(vtype) != SAGG_C_TEXT
            && vtype != NUMERICOID)
    }
}
unsafe fn clause_to_indexqual(
    clause: *mut sift_abi::PgNode,
    rti: u32,
    schema: &CSiftStoreSchema,
) -> Result<*mut c_void, SiftError> {
    let tag = node_tag(clause.cast());
    unsafe {
        if tag == PWT_TAG_NULLTEST {
            let nf = node_fields(5, clause.cast())?;
            if nf[0] != 0 {
                return Ok(ptr::null_mut());
            }
            let arg = strip_domain_relabel(u64_p(nf[1]))?;
            if node_tag(arg.cast()) == PWT_TAG_VAR && index_var_ok(arg.cast(), rti, schema, false)?
            {
                return Ok(c_try(|| sift_plan_nulltest(clause.cast(), arg.cast()))?.cast());
            }
            return Ok(ptr::null_mut());
        }
        if tag == PWT_TAG_OPEXPR {
            let of = node_fields(3, clause.cast())?;
            let mut opno = of[0] as u32;
            let args: *mut sift_abi::PgList = u64_p(of[1]);
            if list_len(args) != 2 {
                return Ok(ptr::null_mut());
            }
            let mut l = strip_domain_relabel(list_nth_ptr(args, 0).cast())?;
            let mut r = strip_domain_relabel(list_nth_ptr(args, 1).cast())?;
            if node_tag(r.cast()) == PWT_TAG_VAR && index_operand_ok(l.cast())? {
                opno = c_try(|| get_commutator(opno))?;
                if opno == 0 {
                    return Ok(ptr::null_mut());
                }
                core::mem::swap(&mut l, &mut r);
            }
            if node_tag(l.cast()) != PWT_TAG_VAR
                || !index_operand_ok(r.cast())?
                || !index_var_ok(l.cast(), rti, schema, true)?
            {
                return Ok(ptr::null_mut());
            }
            let vatt = node_fields(0, l.cast_const().cast())?[1] as i64 as usize;
            let opfam = *schema.att_opfamily.add(vatt);
            let strat = c_try(|| get_op_opfamily_strategy(opno, opfam))?;
            if !(BT_LESS_STRAT..=BT_GREATER_STRAT).contains(&strat) {
                return Ok(ptr::null_mut());
            }
            return Ok(
                c_try(|| sift_plan_operator(clause.cast(), l.cast(), opno, r.cast()))?.cast(),
            );
        }
        if tag == PWT_TAG_SCALARARRAYOP {
            let sf = node_fields(6, clause.cast())?;
            let opno = sf[0] as u32;
            let args: *mut sift_abi::PgList = u64_p(sf[2]);
            if sf[1] == 0 || list_len(args) != 2 {
                return Ok(ptr::null_mut());
            }
            let l = strip_domain_relabel(list_nth_ptr(args, 0).cast())?;
            let r = list_nth_ptr(args, 1);
            if node_tag(l.cast()) != PWT_TAG_VAR
                || node_tag(r.cast()) != PWT_TAG_CONST
                || node_fields(1, r)?[1] != 0
                || !index_var_ok(l.cast(), rti, schema, true)?
            {
                return Ok(ptr::null_mut());
            }
            let vatt = node_fields(0, l.cast_const().cast())?[1] as i64 as usize;
            let opfam = *schema.att_opfamily.add(vatt);
            if c_try(|| get_op_opfamily_strategy(opno, opfam))? != BT_EQUAL_STRAT {
                return Ok(ptr::null_mut());
            }
            return Ok(c_try(|| sift_plan_array(clause.cast(), l.cast(), r.cast()))?.cast());
        }
    }
    Ok(ptr::null_mut())
}
unsafe extern "C" fn tbl_seed_cb(_vsrc: *mut c_void, t: *mut c_void) {
    unsafe {
        let _ = sift_tourn_push(t.cast(), STOK_L0_SLAB, 0, 0, 0, ptr::null(), ptr::null());
    }
}
unsafe extern "C" fn tbl_expand_cb(_vsrc: *mut c_void, _t: *mut c_void, _tok: *const c_void) {}
unsafe extern "C" fn tbl_scan_cb(vsrc: *mut c_void, t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let s = vsrc.cast::<TblTopSrc>();
            let spec = &(*s).spec;
            if !(*s).ops.is_null() {
                return tbl_scan_pruned_exec(s, t);
            }
            let allow_tie = spec.nkeys > 1 || spec.with_ties;
            let mut ktyps = [0u32; SIFT_TOURN_MAX_KEYS];
            for k in 0..(spec.nkeys as usize) {
                ktyps[k] = spec.key[k].typid;
            }
            let mut b: CSiftAggBatch = FromZeros::new_zeroed();
            let src = (*s).src;
            let next_fn = sift_pg_base::guard::require_cb((*src).next, "next")?;
            while c_try(|| next_fn(src, &raw mut b))? {
                check_interrupts()?;
                let mut kvecs = [ptr::null::<CSiftVec>(); SIFT_TOURN_MAX_KEYS];
                for k in 0..(spec.nkeys as usize) {
                    kvecs[k] = b.col.add((*s).key_slot[k] as usize);
                }
                super::scan::scan_batch(
                    u32::from(b.n),
                    b.mask,
                    opt_slice(b.tag, u32::from(b.n) as usize),
                    spec.nkeys,
                    opt_slice(kvecs.as_ptr(), spec.nkeys.max(0) as usize),
                    opt_slice(ktyps.as_ptr(), spec.nkeys.max(0) as usize),
                    spec.order[0].desc,
                    spec.order[0].nulls_first,
                    allow_tie,
                    t,
                )?;
            }
            Ok(())
        });
    }
}
unsafe fn tbl_scan_pruned_exec(s: *mut TblTopSrc, t: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let spec = &(*s).spec;
        let scx = c_try(|| sift_mem_allocset_create((*s).cx, c"sift topn tbl scan".as_ptr()))?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx.cast());
        let res = (|| -> Result<(), SiftError> {
            let mut schema = CSiftStoreSchema::default();
            let schema_fn = sift_pg_base::guard::require_cb((*(*s).ops).schema, "schema")?;
            let _ = c_try(|| schema_fn(spec.indexoid, true, &raw mut schema))?;
            let mut indexqual: *mut c_void = ptr::null_mut();
            let mut vqual: *mut c_void = ptr::null_mut();
            let ncl = list_len((*s).clauses);
            for i in 0..ncl {
                let clause = list_nth_ptr((*s).clauses, i);
                let iq = clause_to_indexqual(clause.cast(), spec.rti, &schema)?;
                if !iq.is_null() {
                    indexqual = c_try(|| lappend(indexqual.cast(), iq))?.cast();
                } else {
                    let q = c_try(|| copyObjectImpl(clause.cast()))?;
                    let rti = spec.rti as i32;
                    c_try(|| {
                        ChangeVarNodes(q.cast(), rti, crate::abi::par::SIFT_AGG_BQ_RELID as i32, 0)
                    })?;
                    vqual = c_try(|| lappend(vqual.cast(), q.cast()))?.cast();
                }
            }
            let mut keys: [CSiftAggCol; SIFT_TOURN_MAX_KEYS] = FromZeros::new_zeroed();
            let mut agg_spec: CSiftAggSpec = FromZeros::new_zeroed();
            for k in 0..(spec.nkeys as usize) {
                keys[k] = spec.key[k];
                agg_spec.topk_item[k] = CSiftAggTopKItem {
                    pos: k as i32,
                    sortop: spec.sortop[k],
                    collid: spec.collation[k],
                    nulls_first: spec.order[k].nulls_first,
                };
            }
            agg_spec.relid = spec.indexoid;
            agg_spec.is_table = true;
            agg_spec.rows = true;
            agg_spec.nkeys = spec.nkeys;
            agg_spec.key = keys.as_mut_ptr();
            agg_spec.ntopk = spec.nkeys;
            agg_spec.topk = spec.rows as u32;
            agg_spec.topk_ties = spec.with_ties;
            agg_spec.vqual = vqual;
            agg_spec.vqual_prune_n = list_len(vqual.cast());
            let mut ef = [0u64; 4];
            fast_estate(opaque((*s).estate), opaque(ef.as_mut_ptr()));
            let snap: *mut sift_abi::HostSnap = u64_p(ef[0]);
            let params: *mut u8 = u64_p(ef[1]);
            c_try(|| sift_agg_bind_params(&raw mut agg_spec, params.cast()))?;
            let zone = &*(*(*s).ops).zone;
            let comp_fn = sift_pg_base::guard::require_cb(zone.compile_quals, "compile_quals")?;
            let bind_fn = sift_pg_base::guard::require_cb(zone.bind_quals, "bind_quals")?;
            let rel = (*s).rel;
            let sq = c_try(|| comp_fn(rel.cast(), indexqual, ptr::null_mut(), scx.cast()))?;
            let est = (*s).estate;
            let ec = c_try(|| CreateExprContext(est))?;
            c_try(|| {
                bind_fn(rel.cast(), sq, ec.cast());
                FreeExprContext(ec, false);
            })?;
            let rows = c_try(|| sift_agg_rows_new(scx.cast(), &raw const agg_spec))?;
            let mut stats: CSiftAggScanStats = FromZeros::new_zeroed();
            let scan_fn =
                sift_pg_base::guard::require_cb((*(*(*s).ops).order).scan_rows, "scan_rows")?;
            c_try(|| {
                scan_fn(
                    &raw const agg_spec,
                    rows.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    rel.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    sq,
                    snap.cast(),
                    ptr::null(),
                    &raw mut stats,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                sift_agg_rows_finish(rows);
            })?;
            let (mut source, mut tid) = (0u32, 0u64);
            while c_try(|| sift_agg_rows_next(rows, &raw mut source, &raw mut tid))? {
                let mut row = sift_pg_base::req!(CSiftTopNWinRow; tid);
                for k in 0..(spec.nkeys as usize) {
                    let mut isnull = false;
                    let d = sift_agg_rows_key(rows, k as i32, &raw mut isnull);
                    if isnull {
                        row.nulls |= 1u8 << k;
                    } else {
                        row.key[k] = datum_order_i64(d, spec.key[k].typid);
                    }
                }
                let _ = c_try(|| sift_tourn_offer(t.cast(), (&raw const row).cast()))?;
            }
            sift_agg_rows_end(rows);
            (*s).skips.granules =
                stats.grans_pruned_zone + stats.grans_pruned_skip + stats.grans_pruned_dict;
            Ok(())
        })();
        drop(_old_mcxt);
        let _ = c_try(|| MemoryContextDelete(scx.cast()));
        res
    }
}
unsafe extern "C" fn tbl_fetch_cb(
    vsrc: *mut c_void,
    w: *const CSiftTopNWinRow,
    attnos: *const i16,
    n: c_int,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, unsafe {
        let s = &mut *vsrc.cast::<TblTopSrc>();
        s.fetches += 1;
        let Some(fetch) = (*s.src).fetch else {
            return false;
        };
        fetch(s.src, (*w).tid, attnos, n, values, isnull)
    })
}
unsafe extern "C" fn tbl_fetches_cb(vsrc: *mut c_void) -> u64 {
    unsafe { (*vsrc.cast::<TblTopSrc>()).fetches }
}
unsafe extern "C" fn tbl_close_cb(vsrc: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let s = vsrc.cast::<TblTopSrc>();
            if !(*s).src.is_null() {
                let src = (*s).src;
                let close_fn = sift_pg_base::guard::require_cb((*src).close, "close")?;
                c_try(|| close_fn(src))?;
            }
            if !(*s).rel.is_null() {
                let rel = (*s).rel;
                c_try(|| table_close(rel, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()))?;
            }
            c_try(|| pfree(s.cast()))
        });
    }
}
pub unsafe extern "C" fn sift_agg_topn_table_open(
    estate: *mut sift_abi::PgExecutorState,
    spec: *const CSiftAggTopNSpec,
    inp: *const CSiftAggInput,
    quals: *const c_void,
    clauses: *mut sift_abi::PgList,
    dst: *mut CSiftAggTopNSource,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let ops = sift_store_ops_for_oid((*spec).indexoid, true)
                .cast::<crate::abi::win_topn::CSiftStoreOps>();
            let mut use_pruned = !ops.is_null()
                && (*ops).schema.is_some()
                && !(*ops).zone.is_null()
                && (*(*ops).zone).compile_quals.is_some()
                && (*(*ops).zone).bind_quals.is_some()
                && !(*ops).order.is_null()
                && (*(*ops).order).scan_rows.is_some();
            if use_pruned {
                let ncl = list_len(clauses);
                for i in 0..ncl {
                    let cl = list_nth_ptr(clauses, i);
                    if c_try(|| sift_agg_pgexpr_exec(cl.cast()))? {
                        use_pruned = false;
                        break;
                    }
                }
            }
            let mut kin = *inp;
            let mut slots = [0i32; SIFT_TOURN_MAX_KEYS];
            for k in 0..((*spec).nkeys as usize) {
                let mut col: CSiftAggInCol = FromZeros::new_zeroed();
                if !sift_agg_vec_type((*spec).key[k].typid, -1, &raw mut col) {
                    return Ok(false);
                }
                col.attno = (*spec).key[k].attno as i16;
                let mut found = -1i32;
                for c in 0..(kin.ncols as usize) {
                    if kin.col[c].attno == col.attno {
                        found = c as i32;
                        break;
                    }
                }
                if found < 0 {
                    if (kin.ncols as usize) >= SIFT_AGG_MAX_COLS
                        || !c_try(|| {
                            sift_agg_input_holds(
                                (&raw const kin).cast(),
                                i32::from(col.attno),
                                agg_class_of_oid(col.typid),
                            )
                        })?
                    {
                        return Ok(false);
                    }
                    found = kin.ncols;
                    kin.ncols += 1;
                    kin.col[found as usize] = col;
                }
                slots[k] = found;
            }
            let s = palloc0(size_of::<TblTopSrc>())?.cast::<TblTopSrc>();
            (*s).spec = *spec;
            (*s).estate = estate;
            (*s).cx = mcxt_cur();
            (*s).clauses = clauses;
            for k in 0..((*spec).nkeys as usize) {
                (*s).key_slot[k] = slots[k];
            }
            if use_pruned {
                (*s).ops = ops;
                (*s).rel = c_try(|| {
                    table_open(
                        (*spec).indexoid,
                        sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw(),
                    )
                })?;
            }
            let qptr = if use_pruned { ptr::null() } else { quals };
            (*s).src =
                c_try(|| sift_agg_rel_open(estate, (&raw const kin).cast(), qptr.cast(), false))?
                    .cast();
            *dst = CSiftAggTopNSource {
                ops: CSiftTournOps {
                    expand: Some(tbl_expand_cb),
                    frontier_next: None,
                    scan: Some(tbl_scan_cb),
                },
                src: s.cast(),
                device: None,
                seed: Some(tbl_seed_cb),
                fetch: Some(tbl_fetch_cb),
                close: Some(tbl_close_cb),
                fetches: Some(tbl_fetches_cb),
                skips: if use_pruned {
                    &raw const (*s).skips
                } else {
                    ptr::null()
                },
                skipped: 0,
                unsorted_f2: false,
                global_order: false,
                _pad: [0; 6],
            };
            Ok(true)
        })
    }
}
pub use crate::topn::row_batch::*;
