//! Full Rust implementation of star leaves, replacing
//! `agg_plan_star_leaves.c` (586 LOC) and backed by safe `sift_cost::star_leaves`.
use crate::pg::planner_list;

use crate::hooks::pg_fields;
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_node, planner_oids};
use crate::plan::cte::tree;
use crate::plan::host::join::ext::{source_close, source_next, source_raise};
use crate::plan::host::pg;
use crate::plan::join::pg::{switch_mcxt, u64_node, u64_p};
use crate::plan::s1::ast;
use crate::plan::s1::exec::{executor, star_leaves};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_cost::star::leaves::{
    LeavesHost, leaves_bit_set, leaves_ios_target_var_ok, leaves_ios_var_action, leaves_next_row_drive,
    leaves_pick_index_drive, leaves_split_quals_drive, leaves_table_col_ok,
};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::s1::host::s1_special_vars;
use sift_pg_agg_abi::vector::CSiftVec;

use crate::plan::consts::{SIFT_AGG_MAX_COLS, TAG_VAR};

#[repr(C)]
#[derive(Copy, Clone)]
struct CStarAggBatch {
    n: u16,
    col: *const CSiftVec,
    masks: *const c_void,
    mask: *const u64,
    tag: *const u64,
    raises: *const *const u64,
}

/// Full Rust state for opaque `SiftAggDimLeaves`.
pub(crate) struct RustDimLeaves {
    indexoid: u32,
    varno: u32,
    estate: *mut PgNode,
    ps: *mut PgNode,
    base_in: CSiftAggInput,
    cur_in: CSiftAggInput,
    att: [i16; SIFT_AGG_MAX_COLS],
    rel: *mut PgNode,
    src: *mut PgNode,
    batch: CStarAggBatch,
    done: bool,
    pushed: *mut PgNode,
    all_quals: *mut PgNode,
    scan: *mut PgNode,
    out_slot: *mut PgNode,
    econtext: *mut PgNode,
    qual: *mut PgNode,
    all_qual: *mut PgNode,
    active_qual: *mut PgNode,
    proj: *mut PgNode,
    cx: *mut PgNode,
    qualcx: *mut PgNode,
    rowcx: *mut PgNode,
    row: i32,
    reads: u64,
    emitted: *mut PgNode,
}

struct IosRwCtx {
    indextlist: *mut PgList,
    relid: u32,
    ok: bool,
}

fn ios_rw_step(n: u64, c: &mut IosRwCtx) -> Result<u64, SiftError> {
    if n == 0 || !c.ok {
        return Ok(0);
    }
    tree::mutate(u64_node(n), None, |x| {
        if !c.ok {
            return Ok(Some(None));
        }
        if pg_fields::tag(crate::pg::tagged(x)) == TAG_VAR {
            let vp = pg_fields::var_info(crate::plan::fields::typed(x));
            let vno = (vp & 0xffff) as u32;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            let vls = ((vp >> 32) & 0xffff) as u32;
            let itl_len = planner_list(&c.indextlist.cast()).len() as i32;
            let (_, _, index_v) = s1_special_vars()?;
            match leaves_ios_var_action(vno, vatt, vls, index_v & 0xffff, c.relid, itl_len) {
                1 => {
                    return Ok(Some(u64_node(native_ast::copy(x.as_ptr().cast_const())?)));
                }
                2 => {
                    let ite = opt_abi(planner_list(&c.indextlist.cast()).get((i64::from(vatt - 1)) as usize))
                        .as_ptr()
                        .cast::<PgNode>();
                    let te = pg_fields::target_expr(planner_node(&ite.cast())).as_ptr();
                    if pg_fields::tag(planner_node(&te.cast())) == TAG_VAR {
                        let tvp = pg_fields::var_info(planner_node(&te.cast()));
                        let tvno = (tvp & 0xffff) as u32;
                        let tvatt = ((tvp >> 16) & 0xffff) as i16;
                        let tvls = ((tvp >> 32) & 0xffff) as u32;
                        if leaves_ios_target_var_ok(tvno, tvls, tvatt, c.relid) {
                            return Ok(Some(u64_node(native_ast::copy(te.cast_const())?)));
                        }
                    }
                }
                _ => {}
            }
            c.ok = false;
            return Ok(Some(None));
        }
        Ok(None)
    })
    .map(|p| crate::plan::join::pg::u64_p(p.as_ptr()))
}

fn ios_rw_list<'pg>(itl: u64, relid: u32, exprs: u64, ok: &mut bool) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    if exprs == 0 {
        return Ok(None);
    }
    let mut ctx = IosRwCtx { indextlist: crate::pg::u64_ptr::<PgList>(itl), relid, ok: true };
    let out = ios_rw_step(exprs, &mut ctx)?;
    *ok &= ctx.ok;
    Ok(u64_node(out))
}

fn ix_pred<'pg>(ix: u64, varno: u32) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    let pred = star_leaves::index_predicate(node_ptr(ix))?.cast::<PgNode>();
    if pred.is_null() {
        return Ok(None);
    }
    let cp_r = u64_node(native_ast::copy(pred.cast_const())?);
    if varno != 1 {
        let _ = crate::plan::s1::qual::change_vars(cp_r, 1, u64::from(varno))?;
    }
    Ok(cp_r)
}

fn bm_preds(bm: u64, varno: u32, preds: &mut Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    let info = star_leaves::bitmap_node_info(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(bm))))?;
    match info.0 {
        1 => {
            if info.1 == 0 {
                return Ok(false);
            }
            *preds = u64_node(u64_p(ast::concat(preds.as_ptr(), ix_pred(info.1, varno)?.as_ptr())?));
            Ok(true)
        }
        2 | 3 => {
            let is_or = info.0 == 3;
            let plans = crate::pg::u64_const::<u64>(info.1);
            let n = info.2 as usize;
            for &ch in unsafe { opt_slice(plans, n) } {
                let mut sub = None;
                if !bm_preds(ch, varno, if is_or { &mut sub } else { preds })? || (is_or && sub.is_some()) {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

impl S1LeavesHost<'_> {
    fn add_atts(&mut self, is_tbl: bool, is_f1: bool) -> Result<bool, SiftError> {
        let (atts, desc) = unsafe { (PgRef::from_raw(self.atts), PgRef::from_raw(self.desc)) };
        let mut x = -1i64;
        loop {
            x = ast::next(atts, x)? as i64;
            if x < 0 {
                break;
            }
            let at = (x as i32 + self.first_low) as i16;
            let sl = star_leaves::tuple_attr(&mut self.l.base_in, desc, i64::from(at))? as i64 as i32;
            if sl < 0 || (is_tbl && !leaves_table_col_ok(is_f1, self.l.base_in.col[sl as usize].r#type)) {
                return Ok(false);
            }
            self.l.att[sl as usize] = at;
        }
        Ok(true)
    }
}
struct S1LeavesHost<'a> {
    l: &'a mut RustDimLeaves,
    desc: *mut PgNode,
    heap: *mut PgNode,
    atts: *mut PgNode,
    first_low: i32,
    quals: *mut PgList,
    try_list: *mut PgNode,
    residual: *mut PgNode,
}

impl LeavesHost for S1LeavesHost<'_> {
    type Err = SiftError;

    fn try_index(&mut self, oid: u32) -> Result<bool, SiftError> {
        if star_leaves::store_ops_for_oid(u64::from(oid), 0)?.0 == 0 {
            return Ok(false);
        }
        let op = star_leaves::index_open(u64::from(oid))?;
        let ix = op.0;
        let mut holds = op.1;
        if holds {
            let _ = star_leaves::input_init_rel((&raw mut self.l.base_in).cast(), ix.node().as_ptr())?;
            holds = self.add_atts(false, false)?;
        }
        let _ = star_leaves::index_close(ix.node())?;
        Ok(holds)
    }

    fn try_table(&mut self) -> Result<Option<u32>, SiftError> {
        let oid = star_leaves::relation_info(unsafe { PgRef::from_raw(self.heap) })? as u32;
        let chk = star_leaves::store_ops_for_oid(u64::from(oid), 1)?;
        if chk.0 != 0 {
            let _ = star_leaves::input_init_table((&raw mut self.l.base_in).cast(), self.heap)?;
            if self.add_atts(true, chk.1 != 0)? {
                return Ok(Some(oid));
            }
        }
        Ok(None)
    }

    fn qual_probe(&mut self, idx: usize, stop_push: bool) -> Result<(bool, bool, bool), SiftError> {
        let cl = opt_abi(planner_list(&self.quals.cast()).get((idx as i64) as usize)).as_ptr().cast::<PgNode>();
        let vr = !stop_push
            && ((native_ast::volatile(cl.cast_const())? != 0)
                || crate::ile::safety::node_raises_addr(cl.addr() as u64)?);
        let (mut comp, mut mok) = (false, false);
        self.try_list = ptr::null_mut();
        if !stop_push && !vr {
            let mut pin = self.l.base_in;
            let cp = ast::copy_list(self.l.pushed)?;
            self.try_list = ast::append(cp, cl.cast())?;
            unsafe {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.l.qualcx.cast());
                comp = crate::plan::s1::qual::split_machine_clause(
                    PgRef::from_raw(self.l.qualcx),
                    PgRef::from_raw(self.try_list),
                    PgRef::from_raw((&raw mut pin).cast()),
                    None,
                    u64::from(self.l.varno),
                )? != 0;
            }
            let _ = pg::reset_context(self.l.qualcx)?;
            mok = comp;
            for m in 0..(pin.nmasks.max(0) as usize) {
                if !pin.mask[m].key.is_null() {
                    mok = false;
                }
            }
        }
        Ok((vr, comp, mok))
    }

    fn qual_commit(&mut self, idx: usize, push: bool) -> Result<(), SiftError> {
        if push {
            self.l.pushed = self.try_list;
        } else {
            if !self.try_list.is_null() {
                let _ = ast::free_list(unsafe { PgRef::from_raw(self.try_list) })?;
            }
            let cl = opt_abi(planner_list(&self.quals.cast()).get((idx as i64) as usize)).as_ptr();
            self.residual = ast::append(self.residual, cl)?;
        }
        self.try_list = ptr::null_mut();
        Ok(())
    }

    fn next_batch_state(&mut self, mut cur_row: i32) -> Result<(bool, i32, u16, &[u64]), SiftError> {
        unsafe {
            if self.l.src.is_null() || cur_row >= i32::from(self.l.batch.n) {
                if self.l.done {
                    return Ok((false, cur_row, 0, &[]));
                }
                if self.l.src.is_null() {
                    let _ = pg::reset_context(self.l.qualcx)?;
                    self.l.cur_in = self.l.base_in;
                    self.l.cur_in.estate = self.l.estate.cast();
                    self.l.active_qual = self.l.qual;
                    let mut vq_ptr = ptr::null_mut::<PgNode>();
                    {
                        if !self.l.pushed.is_null() {
                            let (vq_buf, ok) = {
                                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.l.qualcx.cast());
                                let params = star_leaves::estate_es_param_list_info(PgRef::from_raw(self.l.estate))?;
                                let vq_buf = pg::context_zero(self.l.qualcx, 42000)?;
                                let ok = crate::plan::s1::qual::compile_split_quals(
                                    PgRef::from_raw(self.l.qualcx),
                                    PgRef::from_raw(self.l.pushed),
                                    PgRef::from_raw((&raw mut self.l.cur_in).cast()),
                                    params,
                                    u64::from(self.l.varno),
                                    PgRef::from_raw(vq_buf),
                                )? != 0;
                                (vq_buf, ok)
                            };
                            if ok {
                                vq_ptr = vq_buf.cast();
                            } else {
                                self.l.cur_in = self.l.base_in;
                                self.l.cur_in.estate = self.l.estate.cast();
                                if self.l.all_qual.is_null() && !self.l.all_quals.is_null() {
                                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.l.cx.cast());
                                    self.l.all_qual = pg::init_qual(self.l.all_quals, self.l.ps)?;
                                }
                                self.l.active_qual = self.l.all_qual;
                            }
                        }
                        let opened = star_leaves::table_open(
                            u64::from(self.l.indexoid),
                            u64::from(self.l.cur_in.is_table),
                            PgRef::from_raw(self.l.estate),
                            PgRef::from_raw((&raw mut self.l.cur_in).cast()),
                            PgRef::from_raw(vq_ptr.cast()),
                        )?;
                        self.l.rel = opened.0.node().as_ptr();
                        self.l.src = opened.1.as_ptr();
                    }
                }
                cur_row = 0;
                self.l.done =
                    !source_next(PgRef::from_raw(self.l.src.cast()), PgRef::from_raw((&raw mut self.l.batch).cast()))?;
                if !self.l.done {
                    self.l.reads += 1;
                } else {
                    return Ok((false, 0, 0, &[]));
                }
            }
            let n = self.l.batch.n;
            let nw = if self.l.batch.mask.is_null() { 0 } else { usize::from(n).div_ceil(64) };
            let mask = opt_slice(self.l.batch.mask, nw);
            Ok((true, cur_row, n, mask))
        }
    }

    fn emit_row(&mut self, row: u16, nwords: u32) -> Result<bool, SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let _ = pg::ast_check_stack()?;
            let _ = pg::reset_context(self.l.rowcx)?;
            let _ = executor::reset_expression_context(self.l.econtext)?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.l.rowcx.cast());
            let _ = pg::clear_tuple(self.l.scan)?;
            let _ = executor::set_slot_nulls(PgRef::from_raw(self.l.scan))?;
            let ncols = self.l.cur_in.ncols as usize;
            let raises_s = opt_slice(self.l.batch.raises, ncols);
            let cols_s = opt_slice(self.l.batch.col, ncols);
            for c in 0..ncols {
                if let Some(&rp) = raises_s.get(c)
                    && !rp.is_null()
                    && leaves_bit_set(opt_slice(rp, nwords as usize), row)
                {
                    let tag = opt_slice(self.l.batch.tag, usize::from(row) + 1)[usize::from(row)];
                    source_raise({ PgRef::from_raw(self.l.src.cast()) }, c as u64, tag)?;
                }
                let vec_p = core::ptr::from_ref(&cols_s[c]);
                let col = &self.l.cur_in.col[c];
                let dv = executor::vector_datum(
                    PgRef::from_raw(vec_p as *mut _),
                    u64::from(row),
                    u64::from(col.typid),
                    i32::from(col.scale) as u32 as u64,
                )?;
                let _ = executor::set_slot_value(
                    PgRef::from_raw(self.l.scan),
                    (self.l.att[c] - 1) as u64,
                    dv.0,
                    dv.1 != 0,
                )?;
            }
            let _ = pg::store_virtual(self.l.scan)?;
            drop(_mcxt);
            if self.l.active_qual.is_null() || pg::exec_qual(self.l.active_qual, self.l.econtext, ptr::null_mut())? != 0
            {
                self.l.emitted = pg::project(PgRef::from_raw(self.l.proj))?;
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }
}

pub(crate) fn dim_leaves_open<'pg>(
    ps: NodeOpt<'pg>,
    cx: NodeOpt<'pg>,
) -> Result<Option<PgRef<'pg, RustDimLeaves>>, SiftError> {
    unsafe {
        let _mcxt = switch_mcxt(cx);
        let hdr = star_leaves::heap_scan_parts(ps)?;
        if hdr.0 == 0 {
            return Ok(None);
        }
        let kind = (hdr.0 & 0xff) as i64;
        let varno = ((hdr.0 >> 8) & 0xff_ffff) as u32;
        let first_low = (hdr.0 >> 32) as i32;
        let (heap, desc, mut tlist) =
            (hdr.1.as_ptr().cast::<c_void>(), hdr.2.as_ptr().cast::<c_void>(), hdr.3.as_ptr());
        let quals;
        let mut prefer_oid = 0u32;
        let is_seq = kind == 1;
        let sc = star_leaves::star_leaves_planstate_plan_fields(ps, kind)?;
        if kind == 1 {
            quals = ast::copy_list(node_ptr(sc.0))?;
        } else if kind == 2 || kind == 3 {
            let head = if kind == 2 {
                if sc.0 == 0 {
                    return Ok(None);
                }
                if star_leaves::store_ops_for_oid(sc.3, 0)?.0 != 0 {
                    prefer_oid = sc.3 as u32;
                }
                ix_pred(sc.0, varno)?
            } else {
                let mut preds = None;
                if !bm_preds(sc.0, varno, &mut preds)? {
                    return Ok(None);
                }
                preds
            };
            let q1 = ast::concat(ast::copy_list(node_ptr(sc.1))?, ast::copy_list(node_ptr(sc.2))?)?;
            quals = ast::concat(head.as_ptr(), q1)?;
        } else {
            if sc.0 == 0 {
                return Ok(None);
            }
            let pqual = star_leaves::planstate_plan_fields(ps)?;
            let mut ok = true;
            tlist = ios_rw_list(sc.1, varno, tlist as usize as u64, &mut ok)?.as_ptr().cast();
            let iq = ios_rw_list(sc.1, varno, sc.2, &mut ok)?.as_ptr();
            let rq = ios_rw_list(sc.1, varno, sc.3, &mut ok)?.as_ptr();
            let pq = ios_rw_list(sc.1, varno, pqual, &mut ok)?.as_ptr();
            if !ok {
                return Ok(None);
            }
            let q2 = ast::concat(rq, pq)?;
            let q1 = ast::concat(iq, q2)?;
            quals = ast::concat(ix_pred(sc.0, varno)?.as_ptr(), q1)?;
            let i_oid = star_leaves::star_leaves_planstate_plan_fields_17(ps)?;
            if star_leaves::store_ops_for_oid(i_oid, 0)?.0 != 0 {
                prefer_oid = i_oid as u32;
            }
        }
        if (native_ast::subplans(tlist.cast_const())? != 0) || (native_ast::subplans(quals.cast())? != 0) {
            return Ok(None);
        }
        let atts0 = star_leaves::varattnos(tlist.cast(), u64::from(varno))?;
        let atts =
            star_leaves::star_leaves_varattnos(PgRef::from_raw(quals), u64::from(varno), PgRef::from_raw(atts0))?;
        let min_member = if !atts.is_none() { ast::next(atts, -1)? as i32 } else { -1 };
        let ixl = star_leaves::relation_indexes(heap.cast())?.cast::<PgList>();
        let mut oids = [0u32; 128];
        let mut nix = 0usize;
        for oid in planner_oids(&(ixl as *mut PgNode)).iter().take(127) {
            oids[nix] = oid;
            nix += 1;
        }
        let nquals = planner_list(&quals.cast()).len();
        let estate = star_leaves::planstate_state(ps)?;
        let mut rl = Box::new(RustDimLeaves {
            indexoid: 0,
            varno,
            estate: estate.as_ptr(),
            ps: ps.as_ptr(),
            base_in: FromZeros::new_zeroed(),
            cur_in: FromZeros::new_zeroed(),
            att: [0; SIFT_AGG_MAX_COLS],
            rel: ptr::null_mut(),
            src: ptr::null_mut(),
            batch: FromZeros::new_zeroed(),
            done: false,
            pushed: ptr::null_mut(),
            all_quals: quals,
            scan: ptr::null_mut(),
            out_slot: ptr::null_mut(),
            econtext: ptr::null_mut(),
            qual: ptr::null_mut(),
            all_qual: ptr::null_mut(),
            active_qual: ptr::null_mut(),
            proj: ptr::null_mut(),
            cx: cx.as_ptr(),
            qualcx: ptr::null_mut(),
            rowcx: ptr::null_mut(),
            row: 0,
            reads: 0,
            emitted: ptr::null_mut(),
        });
        let mut host = S1LeavesHost {
            l: &mut rl,
            desc: desc.cast(),
            heap: heap.cast(),
            atts: atts.as_ptr(),
            first_low,
            quals: quals.cast(),
            try_list: ptr::null_mut(),
            residual: ptr::null_mut(),
        };
        let Some(picked) = leaves_pick_index_drive(
            &mut host,
            !atts.is_none(),
            min_member,
            first_low,
            prefer_oid,
            &mut oids[..nix],
            is_seq,
        )?
        else {
            return Ok(None);
        };
        host.l.indexoid = picked;
        host.l.qualcx = pg::create_context(cx.as_ptr(), c"sift agg star leaf quals".as_ptr().cast())?;
        host.l.rowcx = pg::create_context(cx.as_ptr(), c"sift agg star leaf row".as_ptr().cast())?;
        leaves_split_quals_drive(&mut host, nquals)?;
        let residual = host.residual;
        let l = host.l;
        l.qual = pg::init_qual(residual, ps.as_ptr())?;
        l.active_qual = l.qual;
        l.cur_in = l.base_in;
        l.cur_in.estate = estate.as_ptr().cast();
        let dcopy =
            sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::CreateTupleDescCopy(desc.cast()))?.cast::<PgNode>();
        l.scan = pg::single_slot(dcopy, 0)?;
        let odesc = sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::ExecTypeFromTL(tlist.cast()))?.cast::<PgNode>();
        l.out_slot = pg::single_slot(odesc, 0)?;
        l.econtext = executor::expression_context(ps)?.node().as_ptr();
        let _ = executor::set_scan_tuple(PgRef::from_raw(l.econtext), PgRef::from_raw(l.scan));
        let input = planner_node::<pg_type::TupleTableSlot>(&l.scan)
            .map_or(core::ptr::null_mut(), |v| v.tts_tuple_descriptor());
        l.proj = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_sys::pg::ExecBuildProjectionInfo(
                tlist.cast(),
                l.econtext.cast(),
                l.out_slot.cast(),
                ps.as_ptr().cast(),
                input.cast(),
            )
        })?
        .cast();

        let _ = size_of::<CStarAggBatch>();
        let (raw, _) = sift_pg_base::pg::mcxt::pg_own_box(cx.as_ptr().cast(), *rl)?;
        Ok(PgRef::from_raw(raw))
    }
}

pub(crate) fn dim_leaves_next(l: &mut RustDimLeaves) -> Result<NodeOpt<'_>, SiftError> {
    let cur_row = l.row;
    l.emitted = ptr::null_mut();
    let mut host = S1LeavesHost {
        l,
        desc: ptr::null_mut(),
        heap: ptr::null_mut(),
        atts: ptr::null_mut(),
        first_low: 0,
        quals: ptr::null_mut(),
        try_list: ptr::null_mut(),
        residual: ptr::null_mut(),
    };
    let (emitted, next_row) = leaves_next_row_drive(&mut host, cur_row)?;
    host.l.row = next_row;
    Ok(if emitted { unsafe { PgRef::from_raw(host.l.emitted) } } else { None })
}

pub(crate) fn dim_leaves_close(l: &mut RustDimLeaves) -> Result<(), SiftError> {
    if !l.src.is_null() {
        unsafe {
            source_close(PgRef::from_raw(l.src.cast()))?;
            star_leaves::close_source(PgRef::from_raw(l.rel), l.cur_in.is_table)?;
        }
    }
    l.src = ptr::null_mut();
    l.rel = ptr::null_mut();
    l.done = false;
    l.batch.n = 0;
    l.row = 0;
    Ok(())
}

pub(crate) fn dim_leaves_reads(l: &RustDimLeaves) -> u64 {
    l.reads
}

sift_pg_base::from_zeros!(CStarAggBatch);

use sift_pg_sys::pg as pg_type;
