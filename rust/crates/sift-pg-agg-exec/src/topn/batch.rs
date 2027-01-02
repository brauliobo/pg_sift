use super::rows::{sift_rs_agg_rows_finish, sift_rs_agg_rows_new, sift_rs_agg_rows_next};
use crate::abi::par::SIFT_TOURN_MAX_KEYS;
use crate::abi::pg_leaves::{
    ChangeVarNodes, CreateExprContext, FreeExprContext, c_try, check_interrupts, copyObjectImpl, exprType,
    get_commutator, getBaseType, lappend, list_len, mcxt_cur, node_fields, palloc0, pwt_pg_entry, sift_plan_array,
    sift_plan_nulltest, sift_plan_operator, table_open,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::{
    CSiftAggSkipStats, CSiftAggTopNSource, CSiftAggTopNSpec, CSiftStoreOps, CSiftStoreSchema, CSiftTopNWinRow,
    CSiftTournOps,
};
use crate::common::agg_class_of_oid;
use crate::consts::SAGG_C_TEXT;
use crate::group::topk::CSiftAggTopKItem;
use crate::host::{
    sift_agg_bind_params, sift_agg_input_holds, sift_agg_pgexpr_exec, sift_agg_rel_open, sift_agg_vec_type,
    sift_mem_allocset_create, sift_store_ops_for_oid,
};
use crate::pg::externs::{get_op_opfamily_strategy, pfree, table_close};
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::abi_unnest::CSiftAggInCol;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::topn::rows::sift_agg_rows_end;
use crate::topn::tourn::{CSiftTournament, sift_tourn_offer};
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::PgList;
use sift_abi::pg::NUMERICOID;
use sift_agg_exec::topn_scan::datum_order_i64;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::executor::Executor;
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{Const, Node, NullTest, Param, ParamKind, RelabelType, ScalarArrayOpExpr, Var};
const BT_LESS_STRAT: i32 = 1;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER as BT_EQUAL_STRAT;
const BT_GREATER_STRAT: i32 = 5;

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
    clauses: *mut PgList,
    key_slot: [c_int; SIFT_TOURN_MAX_KEYS],
    skips: CSiftAggSkipStats,
    fetches: u64,
}
fn strip_domain_relabel(n: PgRef<'_, Node>) -> Result<PgRef<'_, Node>, SiftError> {
    if let Some(rel) = n.cast::<RelabelType>()
        && let Some(arg) = rel.arg().filter(|arg| arg.cast::<Var>().is_some())
        && unsafe { c_try(|| getBaseType(exprType(arg.as_ptr().cast()))) }? == rel.resulttype()
    {
        return Ok(arg);
    }
    Ok(n)
}
fn index_operand_ok(n: PgRef<'_, Node>) -> bool {
    n.cast::<Const>().is_some_and(|c| !c.constisnull())
        || n.cast::<Param>().is_some_and(|p| p.paramkind() == ParamKind::PARAM_EXTERN)
}
fn index_var_ok(
    v: PgRef<'_, Var>,
    rti: u32,
    schema: &CSiftStoreSchema,
    need_opfamily: bool,
) -> Result<bool, SiftError> {
    let vno = v.varno() as u32;
    let vatt = i32::from(v.varattno());
    let vtype = v.vartype();
    if vno != rti || vatt < 1 || vatt > schema.natts || schema.att_first.is_null() {
        return Ok(false);
    }
    let natts = (schema.natts + 1) as usize;
    unsafe {
        if opt_slice(schema.att_first, natts)[vatt as usize] < 0 {
            return Ok(false);
        }
        if !need_opfamily {
            return Ok(true);
        }
        Ok(opt_slice(schema.att_opfamily, natts).get(vatt as usize).is_some_and(|&f| f != 0)
            && agg_class_of_oid(vtype) != SAGG_C_TEXT
            && vtype != NUMERICOID)
    }
}
fn clause_to_indexqual<'a>(
    clause: PgRef<'a, Node>,
    rti: u32,
    schema: &CSiftStoreSchema,
) -> Result<Option<PgRef<'a, Node>>, SiftError> {
    unsafe {
        let raw = clause.as_ptr();
        if let Some(test) = clause.cast::<NullTest>() {
            if node_fields::nulltest(test)[0] != 0 {
                return Ok(None);
            }
            let Some(arg) = test.arg() else { return Ok(None) };
            let Some(var) = strip_domain_relabel(arg)?.cast::<Var>() else { return Ok(None) };
            if !index_var_ok(var, rti, schema, false)? {
                return Ok(None);
            }
            return Ok(PgRef::from_raw(c_try(|| sift_plan_nulltest(test.as_ptr(), var.as_ptr().cast()))?.cast()));
        }
        let (mut opno, args, array) = if let Some((OperatorKind::Call, op)) = clause.operator() {
            (op.opno(), op.args(), false)
        } else if let Some(op) = clause.cast::<ScalarArrayOpExpr>().filter(|op| op.use_or()) {
            (op.opno(), op.args(), true)
        } else {
            return Ok(None);
        };
        let (2, Some(left), Some(right)) = (args.len(), args.get(0), args.get(1)) else { return Ok(None) };
        let mut l = strip_domain_relabel(left)?;
        let mut r = if array { right } else { strip_domain_relabel(right)? };
        if !array && r.cast::<Var>().is_some() && index_operand_ok(l) {
            opno = c_try(|| get_commutator(opno))?;
            if opno == 0 {
                return Ok(None);
            }
            core::mem::swap(&mut l, &mut r);
        }
        let Some(var) = l.cast::<Var>() else { return Ok(None) };
        let operand_ok = if array { r.cast::<Const>().is_some_and(|c| !c.constisnull()) } else { index_operand_ok(r) };
        if !operand_ok || !index_var_ok(var, rti, schema, true)? {
            return Ok(None);
        }
        let opfam = opt_slice(schema.att_opfamily, (schema.natts + 1) as usize)[var.varattno() as usize];
        let strat = c_try(|| get_op_opfamily_strategy(opno, opfam))?;
        let l = var.as_ptr();
        let r = r.as_ptr().cast();
        let qual = if array && strat == BT_EQUAL_STRAT {
            c_try(|| sift_plan_array(raw.cast(), l, r))?
        } else if !array && (BT_LESS_STRAT..=BT_GREATER_STRAT).contains(&strat) {
            c_try(|| sift_plan_operator(raw.cast(), l, opno, r))?
        } else {
            return Ok(None);
        };
        Ok(PgRef::from_raw(qual.cast()))
    }
}
unsafe extern "C" fn tbl_scan_cb(vsrc: *mut c_void, t: *mut c_void, _tok: *const c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let s = &mut *vsrc.cast::<TblTopSrc>();
            let t = &*t.cast::<CSiftTournament>();
            if !s.ops.is_null() {
                return tbl_scan_pruned_exec(s, t);
            }
            let spec = &s.spec;
            let allow_tie = spec.nkeys > 1 || spec.with_ties;
            let nkeys = spec.nkeys.max(0) as usize;
            let mut ktyps = [0u32; SIFT_TOURN_MAX_KEYS];
            for k in 0..nkeys {
                ktyps[k] = spec.key[k].typid;
            }
            let ncols = s.key_slot[..nkeys].iter().copied().max().map_or(0, |m| (m + 1).max(0) as usize);
            let mut b: CSiftAggBatch = FromZeros::new_zeroed();
            let next_fn = sift_pg_base::guard::require_cb((*s.src).next, "next")?;
            while c_try(|| next_fn(s.src, &raw mut b))? {
                check_interrupts()?;
                let cols = opt_slice(b.col, ncols);
                super::scan::scan_batch(
                    u32::from(b.n),
                    (!b.mask.is_null()).then(|| opt_slice(b.mask, (b.n as usize).div_ceil(64))),
                    opt_slice(b.tag, b.n as usize),
                    |k| &cols[s.key_slot[k] as usize],
                    &ktyps[..nkeys],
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
fn tbl_scan_pruned_exec(s: &mut TblTopSrc, t: &CSiftTournament) -> Result<(), SiftError> {
    unsafe {
        let spec = &s.spec;
        let ops = &*s.ops;
        let scx = c_try(|| sift_mem_allocset_create(s.cx, c"sift topn tbl scan".as_ptr()))?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx.cast());
        let res = (|| -> Result<(), SiftError> {
            let mut schema = CSiftStoreSchema::default();
            let schema_fn = sift_pg_base::guard::require_cb(ops.schema, "schema")?;
            let _ = c_try(|| schema_fn(spec.indexoid, true, &raw mut schema))?;
            let mut indexqual: *mut c_void = ptr::null_mut();
            let mut vqual: *mut c_void = ptr::null_mut();
            for clause in PgListRef::<Node>::from_raw(s.clauses.cast()).iter().flatten() {
                if let Some(iq) = clause_to_indexqual(clause, spec.rti, &schema)? {
                    indexqual = c_try(|| lappend(indexqual.cast(), iq.as_ptr().cast()))?.cast();
                } else {
                    let q = c_try(|| copyObjectImpl(clause.as_ptr().cast()))?;
                    let rti = spec.rti as i32;
                    c_try(|| ChangeVarNodes(q.cast(), rti, crate::abi::par::SIFT_AGG_BQ_RELID as i32, 0))?;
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
            agg_spec.keys =
                sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(&keys[..spec.nkeys as usize])?.into_raw();
            agg_spec.ntopk = spec.nkeys;
            agg_spec.topk = spec.rows as u32;
            agg_spec.topk_ties = spec.with_ties;
            agg_spec.vqual = vqual;
            agg_spec.vqual_prune_n = list_len(vqual.cast::<PgList>().as_ref());
            let estate = &*s.estate;
            let snap = estate.snapshot().map_or(ptr::null_mut(), |sn| sn.as_ptr());
            let params = estate.parameters();
            c_try(|| sift_agg_bind_params(&raw mut agg_spec, params.cast()))?;
            let zone = &*ops.zone;
            let comp_fn = sift_pg_base::guard::require_cb(zone.compile_quals, "compile_quals")?;
            let bind_fn = sift_pg_base::guard::require_cb(zone.bind_quals, "bind_quals")?;
            let sq = c_try(|| comp_fn(s.rel.cast(), indexqual, ptr::null_mut(), scx.cast()))?;
            let ec = c_try(|| CreateExprContext(s.estate))?;
            c_try(|| {
                bind_fn(s.rel.cast(), sq, ec.cast());
                FreeExprContext(ec, false);
            })?;
            let rows = sift_rs_agg_rows_new(&*scx.cast(), &agg_spec)?.as_ptr();
            let mut stats: CSiftAggScanStats = FromZeros::new_zeroed();
            let scan_fn = sift_pg_base::guard::require_cb((*ops.order).scan_rows, "scan_rows")?;
            c_try(|| {
                scan_fn(
                    &raw const agg_spec,
                    rows.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    s.rel.cast(),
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
            })?;
            sift_rs_agg_rows_finish(&mut *rows)?;
            while let Some((_, tid)) = sift_rs_agg_rows_next(&mut *rows)? {
                let mut row = CSiftTopNWinRow { tid, ..Default::default() };
                for k in 0..(spec.nkeys as usize) {
                    let (d, isnull) = (*rows).key(k as i32);
                    if isnull {
                        row.nulls |= 1u8 << k;
                    } else {
                        row.key[k] = datum_order_i64(d, spec.key[k].typid);
                    }
                }
                let _ = c_try(|| sift_tourn_offer(t, &*(&raw const row).cast()))?;
            }
            sift_agg_rows_end(&mut *rows);
            s.skips.granules = stats.grans_pruned_zone + stats.grans_pruned_skip + stats.grans_pruned_dict;
            Ok(())
        })();
        drop(_old_mcxt);
        let del_res = c_try(|| MemoryContextDelete(scx.cast()));
        res.and(del_res)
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
    sift_pg_base::ffi_catch_keep!(false, unsafe {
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
            let (src, rel) = ((*s).src, (*s).rel);
            if !src.is_null() {
                let close_fn = sift_pg_base::guard::require_cb((*src).close, "close")?;
                c_try(|| close_fn(src))?;
            }
            if !rel.is_null() {
                c_try(|| table_close(rel, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()))?;
            }
            c_try(|| pfree(s.cast()))
        });
    }
}
pub(super) fn sift_agg_topn_table_open(
    estate: &sift_abi::PgExecutorState,
    sp: &CSiftAggTopNSpec,
    inp: &CSiftAggInput,
    quals: Option<&sift_abi::handles::SiftAggVexpr>,
    clauses: PgListRef<'_, Node>,
    dst: &mut CSiftAggTopNSource,
) -> Result<bool, SiftError> {
    unsafe {
        let ops = sift_store_ops_for_oid(sp.indexoid, true).cast::<crate::abi::win_topn::CSiftStoreOps>();
        let mut use_pruned = ops.as_ref().is_some_and(|o| {
            o.schema.is_some()
                && o.zone.as_ref().is_some_and(|z| z.compile_quals.is_some() && z.bind_quals.is_some())
                && o.order.as_ref().is_some_and(|ord| ord.scan_rows.is_some())
        });
        if use_pruned {
            for cl in clauses.iter().flatten() {
                if c_try(|| sift_agg_pgexpr_exec(cl.as_ptr().cast()))? {
                    use_pruned = false;
                    break;
                }
            }
        }
        let mut kin = *inp;
        let mut slots = [0i32; SIFT_TOURN_MAX_KEYS];
        for k in 0..(sp.nkeys as usize) {
            let mut col: CSiftAggInCol = FromZeros::new_zeroed();
            if !sift_agg_vec_type(sp.key[k].typid, -1, &raw mut col) {
                return Ok(false);
            }
            col.attno = sp.key[k].attno as i16;
            let mut found =
                kin.col[..kin.ncols as usize].iter().position(|c| c.attno == col.attno).map_or(-1i32, |c| c as i32);
            if found < 0 {
                if (kin.ncols as usize) >= SIFT_AGG_MAX_COLS
                    || !c_try(|| {
                        sift_agg_input_holds((&raw const kin).cast(), i32::from(col.attno), agg_class_of_oid(col.typid))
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
        let s = &mut *palloc0(size_of::<TblTopSrc>())?.cast::<TblTopSrc>();
        s.spec = *sp;
        s.estate = estate.as_ptr();
        s.cx = mcxt_cur();
        s.clauses = clauses.as_ptr().cast();
        s.key_slot[..sp.nkeys as usize].copy_from_slice(&slots[..sp.nkeys as usize]);
        if use_pruned {
            s.ops = ops;
            s.rel = c_try(|| table_open(sp.indexoid, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()))?;
        }
        let qptr = if use_pruned { ptr::null() } else { quals.map_or(ptr::null(), ptr::from_ref) };
        s.src = c_try(|| sift_agg_rel_open(estate.as_ptr(), (&raw const kin).cast(), qptr.cast(), false))?.cast();
        *dst = CSiftAggTopNSource {
            ops: CSiftTournOps { expand: None, frontier_next: None, scan: Some(tbl_scan_cb) },
            src: ptr::from_mut(s).cast(),
            device: None,
            seed: None,
            fetch: Some(tbl_fetch_cb),
            close: Some(tbl_close_cb),
            fetches: Some(tbl_fetches_cb),
            skips: if use_pruned { &raw const s.skips } else { ptr::null() },
            skipped: 0,
            unsorted_f2: false,
            global_order: false,
            _pad: [0; 6],
        };
        Ok(true)
    }
}
pub use crate::topn::row_batch::*;
