//! Top-N table source, tournament winner heap-fetch batching, and row-batch heap fetching
//! (replaces `src/host_pg/agg_exec_topn_batch.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::NUMERICOID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::abi::vec::CSiftVec;
use crate::agg::exec::group::topk::CSiftAggTopKItem;
use crate::agg::exec::topn::rows::{sift_agg_rows_end, sift_agg_rows_key};
use crate::agg::exec::topn::scan::{sift_rs_topn_datum_order_i64, sift_rs_topn_tbl_scan_batch};
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg::exec::win::partsort::{CSiftAggBatch, CSiftAggSource};
use crate::agg::exec::{common::agg_class_of_oid, consts::SAGG_C_TEXT};
use crate::guard::host_try;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_vec_type;

use crate::agg::exec::abi::{
    par::{
        PG_PARAM_EXTERN, PWT_TAG_CONST, PWT_TAG_NULLTEST, PWT_TAG_OPEXPR, PWT_TAG_PARAM,
        PWT_TAG_RELABEL, PWT_TAG_SCALARARRAYOP, PWT_TAG_VAR, SIFT_TOURN_MAX_KEYS,
    },
    win_topn::{
        CSiftAggInCol, CSiftAggInput, CSiftAggSkipStats, CSiftAggTopNSource, CSiftAggTopNSpec,
        CSiftStoreOps, CSiftStoreSchema, CSiftTopNWinRow, CSiftTournOps,
    },
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::{
        abi::{
            entry::{sift_agg_rows_finish, sift_agg_rows_new, sift_agg_rows_next},
            pg_leaves::{
                ChangeVarNodes, CreateExprContext, FreeExprContext, c_try, check_interrupts,
                copyObjectImpl, exprType, fast, get_commutator, getBaseType, lappend, list_len,
                list_nth_ptr, mcxt_cur, mcxt_switch, node_fields, node_tag, p_u64, palloc0,
                plan_op, pwt_pg_entry, table_open, u64_p,
            },
        },
        topn::tourn::{sift_tourn_offer, sift_tourn_push, sift_tourn_theta},
    },
    agg::plan::qual::granule_bounds::sift_agg_bind_params,
    ile::util::{sift_agg_input_holds, sift_agg_rel_open},
    pg::externs::{get_op_opfamily_strategy, pfree, table_close},
    r3_apv_ffi::s1_exports::sift_agg_pgexpr_exec,
    sys::crt::host::{runtime_ext::sift_mem_allocset_create, store_host::sift_store_ops_for_oid},
};

const BT_LESS_STRAT: i32 = 1;
const BT_EQUAL_STRAT: i32 = 3;
const BT_GREATER_STRAT: i32 = 5;
const STOK_L0_SLAB: u32 = 0;
pub(crate) use crate::abi::consts::SIFT_AGG_MAX_COLS;

/* ---- 1. TblTopSrc (`sift_agg_topn_table_open`) ---- */

#[repr(C)]
struct TblTopSrc {
    src: *mut CSiftAggSource,
    rel: *mut c_void,
    ops: *const CSiftStoreOps,
    estate: *mut c_void,
    cx: *mut HostMemCtx,
    spec: CSiftAggTopNSpec,
    clauses: *mut c_void,
    key_slot: [c_int; SIFT_TOURN_MAX_KEYS],
    skips: CSiftAggSkipStats,
    fetches: u64,
}

unsafe fn strip_domain_relabel(n: *mut c_void) -> Result<*mut c_void, SiftError> {
    if node_tag(n) != PWT_TAG_RELABEL {
        return Ok(n);
    }
    let rf = node_fields(22, n)?;
    let arg: *mut c_void = u64_p(rf[0]);
    if node_tag(arg) == PWT_TAG_VAR {
        // SAFETY: `getBaseType(exprType(arg))` runs under `c_try`.
        let bt = unsafe { c_try(|| getBaseType(exprType(arg)))? };
        if bt == (rf[1] as u32) {
            return Ok(arg);
        }
    }
    Ok(n)
}

unsafe fn index_operand_ok(n: *const c_void) -> Result<bool, SiftError> {
    let tag = node_tag(n);
    if tag == PWT_TAG_CONST {
        return Ok(node_fields(1, n)?[1] == 0);
    }
    Ok(tag == PWT_TAG_PARAM && node_fields(2, n)?[0] == PG_PARAM_EXTERN)
}

unsafe fn index_var_ok(
    v: *const c_void,
    rti: u32,
    schema: &CSiftStoreSchema,
    need_opfamily: bool,
) -> Result<bool, SiftError> {
    let vf = node_fields(0, v)?;
    let vno = vf[0] as u32;
    let vatt = vf[1] as i64 as i32;
    let vtype = vf[3] as u32;
    if vno != rti || vatt < 1 || vatt > schema.natts || schema.att_first.is_null() {
        return Ok(false);
    }
    // SAFETY: `vatt` is in `1..=schema.natts`.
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
    clause: *mut c_void,
    rti: u32,
    schema: &CSiftStoreSchema,
) -> Result<*mut c_void, SiftError> {
    let tag = node_tag(clause);
    // SAFETY: inspects NullTest/OpExpr/ScalarArrayOpExpr and builds INDEX_VAR copy via `plan_op(9, ...)`.
    unsafe {
        if tag == PWT_TAG_NULLTEST {
            let nf = node_fields(5, clause)?;
            if nf[0] != 0 {
                return Ok(ptr::null_mut());
            }
            let arg = strip_domain_relabel(u64_p(nf[1]))?;
            if node_tag(arg) == PWT_TAG_VAR && index_var_ok(arg, rti, schema, false)? {
                return Ok(u64_p(plan_op(9, &[0, p_u64(clause), p_u64(arg)])?[0]));
            }
            return Ok(ptr::null_mut());
        }
        if tag == PWT_TAG_OPEXPR {
            let of = node_fields(3, clause)?;
            let mut opno = of[0] as u32;
            let args: *mut c_void = u64_p(of[1]);
            if list_len(args) != 2 {
                return Ok(ptr::null_mut());
            }
            let mut l = strip_domain_relabel(list_nth_ptr(args, 0))?;
            let mut r = strip_domain_relabel(list_nth_ptr(args, 1))?;
            if node_tag(r) == PWT_TAG_VAR && index_operand_ok(l)? {
                opno = c_try(|| get_commutator(opno))?;
                if opno == 0 {
                    return Ok(ptr::null_mut());
                }
                core::mem::swap(&mut l, &mut r);
            }
            if node_tag(l) != PWT_TAG_VAR
                || !index_operand_ok(r)?
                || !index_var_ok(l, rti, schema, true)?
            {
                return Ok(ptr::null_mut());
            }
            let vatt = node_fields(0, l)?[1] as i64 as usize;
            let opfam = *schema.att_opfamily.add(vatt);
            let strat = c_try(|| get_op_opfamily_strategy(opno, opfam))?;
            if !(BT_LESS_STRAT..=BT_GREATER_STRAT).contains(&strat) {
                return Ok(ptr::null_mut());
            }
            return Ok(u64_p(
                plan_op(9, &[1, p_u64(clause), p_u64(l), u64::from(opno), p_u64(r)])?[0],
            ));
        }
        if tag == PWT_TAG_SCALARARRAYOP {
            let sf = node_fields(6, clause)?;
            let opno = sf[0] as u32;
            let args: *mut c_void = u64_p(sf[2]);
            if sf[1] == 0 || list_len(args) != 2 {
                return Ok(ptr::null_mut());
            }
            let l = strip_domain_relabel(list_nth_ptr(args, 0))?;
            let r = list_nth_ptr(args, 1);
            if node_tag(l) != PWT_TAG_VAR
                || node_tag(r) != PWT_TAG_CONST
                || node_fields(1, r)?[1] != 0
                || !index_var_ok(l, rti, schema, true)?
            {
                return Ok(ptr::null_mut());
            }
            let vatt = node_fields(0, l)?[1] as i64 as usize;
            let opfam = *schema.att_opfamily.add(vatt);
            if c_try(|| get_op_opfamily_strategy(opno, opfam))? != BT_EQUAL_STRAT {
                return Ok(ptr::null_mut());
            }
            return Ok(u64_p(
                plan_op(9, &[2, p_u64(clause), p_u64(l), 0, p_u64(r)])?[0],
            ));
        }
    }
    Ok(ptr::null_mut())
}

unsafe extern "C" fn tbl_seed_cb(_vsrc: *mut c_void, t: *mut c_void) {
    // SAFETY: pushes single L0 slab token into tournament.
    unsafe {
        let _ = sift_tourn_push(t.cast(), STOK_L0_SLAB, 0, 0, 0, ptr::null(), ptr::null());
    }
}

unsafe extern "C" fn tbl_expand_cb(_vsrc: *mut c_void, _t: *mut c_void, _tok: *const c_void) {}

#[repr(C)]
struct TblScanCbCtx {
    t: *mut c_void,
    nkeys: c_int,
}

unsafe extern "C" fn tbl_offer_cb(
    arg: *mut c_void,
    tid: u64,
    keys: *const i64,
    nulls: u8,
    acc_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        crate::guard::run_ffi(err, || {
            let c = &*arg.cast::<TblScanCbCtx>();
            let mut row = CSiftTopNWinRow {
                tid,
                nulls,
                ..Default::default()
            };
            ptr::copy_nonoverlapping(keys, row.key.as_mut_ptr(), c.nkeys as usize);
            *acc_out = c_try(|| sift_tourn_offer(c.t.cast(), (&raw const row).cast()))?;
            Ok(())
        })
    }
}

unsafe extern "C" fn tbl_theta_cb(arg: *mut c_void, th_val: *mut i64, th_null: *mut bool) -> bool {
    // SAFETY: reads tournament theta.
    unsafe { sift_tourn_theta(((*arg.cast::<TblScanCbCtx>()).t).cast(), th_val, th_null) }
}

unsafe extern "C" fn tbl_scan_cb(vsrc: *mut c_void, t: *mut c_void, _tok: *const c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let s = vsrc.cast::<TblTopSrc>();
            let spec = &(*s).spec;
            if !(*s).ops.is_null() {
                return tbl_scan_pruned_exec(s, t);
            }
            let allow_tie = spec.nkeys > 1 || spec.with_ties;
            let mut cb = TblScanCbCtx {
                t,
                nkeys: spec.nkeys,
            };
            let mut ktyps = [0u32; SIFT_TOURN_MAX_KEYS];
            for k in 0..(spec.nkeys as usize) {
                ktyps[k] = spec.key[k].typid;
            }
            let mut b: CSiftAggBatch = core::mem::zeroed();
            let src = (*s).src;
            let next_fn = (*src).next.unwrap_or_else(|| unreachable!());
            while c_try(|| next_fn(src, &raw mut b))? {
                check_interrupts()?;
                let mut kvecs = [ptr::null::<CSiftVec>(); SIFT_TOURN_MAX_KEYS];
                for k in 0..(spec.nkeys as usize) {
                    kvecs[k] = b.col.add((*s).key_slot[k] as usize);
                }
                host_try(|eb| {
                    sift_rs_topn_tbl_scan_batch(
                        u32::from(b.n),
                        b.mask,
                        b.tag,
                        spec.nkeys,
                        kvecs.as_ptr(),
                        ktyps.as_ptr(),
                        spec.order[0].desc,
                        spec.order[0].nulls_first,
                        allow_tie,
                        (&raw mut cb).cast(),
                        tbl_offer_cb,
                        tbl_theta_cb,
                        eb,
                    )
                })?;
            }
            Ok(())
        });
    }
}

unsafe fn tbl_scan_pruned_exec(s: *mut TblTopSrc, t: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: runs zone- and bound-pruned scan through `SiftStoreOps::order::scan_rows`.
    unsafe {
        let spec = &(*s).spec;
        let scx =
            c_try(|| sift_mem_allocset_create(((*s).cx).cast(), c"sift topn tbl scan".as_ptr()))?;
        let old = mcxt_switch(scx.cast());
        let res = (|| -> Result<(), SiftError> {
            let mut schema: CSiftStoreSchema = core::mem::zeroed();
            let schema_fn = (*(*s).ops).schema.unwrap_or_else(|| unreachable!());
            let _ = c_try(|| schema_fn(spec.indexoid, true, &raw mut schema))?;
            let mut indexqual: *mut c_void = ptr::null_mut();
            let mut vqual: *mut c_void = ptr::null_mut();
            let ncl = list_len((*s).clauses);
            for i in 0..ncl {
                let clause = list_nth_ptr((*s).clauses, i);
                let iq = clause_to_indexqual(clause, spec.rti, &schema)?;
                if !iq.is_null() {
                    indexqual = c_try(|| lappend(indexqual, iq))?;
                } else {
                    let q = c_try(|| copyObjectImpl(clause))?;
                    let rti = spec.rti as i32;
                    c_try(|| {
                        ChangeVarNodes(q, rti, crate::agg::exec::abi::par::SIFT_AGG_BQ_RELID, 0)
                    })?;
                    vqual = c_try(|| lappend(vqual, q))?;
                }
            }
            let mut keys: [CSiftAggCol; SIFT_TOURN_MAX_KEYS] = core::mem::zeroed();
            let mut agg_spec: CSiftAggSpec = core::mem::zeroed();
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
            agg_spec.vqual_prune_n = list_len(vqual);
            let mut ef = [0u64; 4];
            fast(24, p_u64((*s).estate), p_u64(ef.as_mut_ptr()), 0);
            let snap: *mut c_void = u64_p(ef[0]);
            let params: *mut c_void = u64_p(ef[1]);
            c_try(|| sift_agg_bind_params(&raw mut agg_spec, params))?;
            let zone = &*(*(*s).ops).zone;
            let comp_fn = zone.compile_quals.unwrap_or_else(|| unreachable!());
            let bind_fn = zone.bind_quals.unwrap_or_else(|| unreachable!());
            let rel = (*s).rel;
            let sq = c_try(|| comp_fn(rel, indexqual, ptr::null_mut(), scx.cast()))?;
            let est = (*s).estate;
            let ec = c_try(|| CreateExprContext(est))?;
            c_try(|| {
                bind_fn(rel, sq, ec);
                FreeExprContext(ec, false);
            })?;
            let rows = c_try(|| sift_agg_rows_new(scx.cast(), &raw const agg_spec))?;
            let mut stats: CSiftAggScanStats = core::mem::zeroed();
            let scan_fn = (*(*(*s).ops).order)
                .scan_rows
                .unwrap_or_else(|| unreachable!());
            c_try(|| {
                scan_fn(
                    &raw const agg_spec,
                    rows.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    rel,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    sq,
                    snap,
                    ptr::null(),
                    &raw mut stats,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                sift_agg_rows_finish(rows);
            })?;
            let mut source = 0u32;
            let mut tid = 0u64;
            while c_try(|| sift_agg_rows_next(rows, &raw mut source, &raw mut tid))? {
                let mut row = CSiftTopNWinRow {
                    tid,
                    ..Default::default()
                };
                for k in 0..(spec.nkeys as usize) {
                    let mut isnull = false;
                    let d = sift_agg_rows_key(rows.cast(), k as i32, &raw mut isnull);
                    if isnull {
                        row.nulls |= 1u8 << k;
                    } else {
                        row.key[k] = sift_rs_topn_datum_order_i64(d, spec.key[k].typid);
                    }
                }
                let _ = c_try(|| sift_tourn_offer(t.cast(), (&raw const row).cast()))?;
            }
            sift_agg_rows_end(rows.cast());
            (*s).skips.granules =
                stats.grans_pruned_zone + stats.grans_pruned_skip + stats.grans_pruned_dict;
            Ok(())
        })();
        mcxt_switch(old);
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
    // SAFETY: increments fetch count and delegates to `s->src->fetch`.
    unsafe {
        let s = &mut *vsrc.cast::<TblTopSrc>();
        s.fetches += 1;
        ((*s.src).fetch.unwrap_or_else(|| unreachable!()))(
            s.src,
            (*w).tid,
            attnos,
            n,
            values,
            isnull,
        )
    }
}

unsafe extern "C" fn tbl_fetches_cb(vsrc: *mut c_void) -> u64 {
    // SAFETY: `vsrc` is valid `TblTopSrc`.
    unsafe { (*vsrc.cast::<TblTopSrc>()).fetches }
}

unsafe extern "C" fn tbl_close_cb(vsrc: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let s = vsrc.cast::<TblTopSrc>();
            if !(*s).src.is_null() {
                let src = (*s).src;
                let close_fn = (*src).close.unwrap_or_else(|| unreachable!());
                c_try(|| close_fn(src))?;
            }
            if !(*s).rel.is_null() {
                let rel = (*s).rel;
                c_try(|| table_close(rel, 1))?;
            }
            c_try(|| pfree(s.cast()))
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_table_open(
    estate: *mut c_void,
    spec: *const CSiftAggTopNSpec,
    inp: *const CSiftAggInput,
    quals: *const c_void,
    clauses: *mut c_void,
    dst: *mut CSiftAggTopNSource,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let ops = sift_store_ops_for_oid((*spec).indexoid, true)
                .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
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
                    if c_try(|| sift_agg_pgexpr_exec(cl))? {
                        use_pruned = false;
                        break;
                    }
                }
            }
            let mut kin = *inp;
            let mut slots = [0i32; SIFT_TOURN_MAX_KEYS];
            for k in 0..((*spec).nkeys as usize) {
                let mut col: CSiftAggInCol = core::mem::zeroed();
                if !sift_agg_vec_type((*spec).key[k].typid, -1, (&raw mut col).cast()) {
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
                (*s).ops = ops.cast();
                (*s).rel = c_try(|| table_open((*spec).indexoid, 1))?;
            }
            let qptr = if use_pruned { ptr::null() } else { quals };
            (*s).src =
                c_try(|| sift_agg_rel_open(estate, (&raw const kin).cast(), qptr, false))?.cast();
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

pub(crate) use crate::agg::exec::topn::row_batch::*;
