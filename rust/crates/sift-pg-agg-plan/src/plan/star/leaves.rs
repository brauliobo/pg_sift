//! Full Rust implementation of star leaves, replacing
//! `agg_plan_star_leaves.c` (586 LOC) and backed by safe `sift_cost::star_leaves`.

use crate::hooks::pg_fields;
use crate::plan::cte::tree;
use crate::plan::host::pg;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::exec::star_leaves;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_cost::star::leaves::LeavesHost;
use sift_cost::star::leaves::leaves_bit_set;
use sift_cost::star::leaves::leaves_ios_target_var_ok;
use sift_cost::star::leaves::leaves_ios_var_action;
use sift_cost::star::leaves::leaves_next_row_drive;
use sift_cost::star::leaves::leaves_pick_index_drive;
use sift_cost::star::leaves::leaves_split_quals_drive;
use sift_cost::star::leaves::leaves_table_col_ok;
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::s1::host::s1_special_vars;
use sift_pg_agg_abi::vector::CSiftVec;

use crate::plan::consts::SIFT_AGG_MAX_COLS;
use crate::plan::consts::TAG_VAR;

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
struct RustDimLeaves {
    indexoid: u32,
    varno: u32,
    estate: *mut sift_abi::PgNode,
    ps: *mut sift_abi::PgNode,
    base_in: CSiftAggInput,
    cur_in: CSiftAggInput,
    att: [i16; SIFT_AGG_MAX_COLS],
    rel: *mut sift_abi::PgNode,
    src: *mut sift_abi::PgNode,
    batch: CStarAggBatch,
    done: bool,
    pushed: *mut sift_abi::PgNode,
    all_quals: *mut sift_abi::PgNode,
    scan: *mut sift_abi::PgNode,
    out_slot: *mut sift_abi::PgNode,
    econtext: *mut sift_abi::PgNode,
    qual: *mut sift_abi::PgNode,
    all_qual: *mut sift_abi::PgNode,
    active_qual: *mut sift_abi::PgNode,
    proj: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
    qualcx: *mut sift_abi::PgNode,
    rowcx: *mut sift_abi::PgNode,
    row: i32,
    reads: u64,
    emitted: *mut sift_abi::PgNode,
}

/// # Safety
/// `p` must be null or from `Box::into_raw(Box::new(RustDimLeaves))`.
unsafe extern "C" fn drop_dim_leaves(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: created by `Box::into_raw` in `dim_leaves_open`.
        let _ = unsafe { Box::from_raw(p.cast::<RustDimLeaves>()) };
    }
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
    tree::mutate_expr(n as usize as *mut sift_abi::PgNode, &mut |x| {
        if !c.ok {
            return Ok(Some(0));
        }
        if pg_fields::tag(x as *const _) == TAG_VAR {
            let vp = pg_fields::var_info(x as *const _);
            let vno = (vp & 0xffff) as u32;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            let vls = ((vp >> 32) & 0xffff) as u32;
            let itl_len = pg_fields::length(c.indextlist.cast_const()) as i32;
            let (_, _, index_v) = s1_special_vars()?;
            match leaves_ios_var_action(vno, vatt, vls, index_v & 0xffff, c.relid, itl_len) {
                1 => return Ok(Some(native_ast::copy(x as *const _)?)),
                2 => {
                    let ite = pg_fields::nth(c.indextlist.cast_const(), i64::from(vatt - 1))
                        .cast::<PgNode>();
                    let te = pg_fields::target_expr(ite.cast_const());
                    if pg_fields::tag(te.cast_const()) == TAG_VAR {
                        let tvp = pg_fields::var_info(te.cast_const());
                        let tvno = (tvp & 0xffff) as u32;
                        let tvatt = ((tvp >> 16) & 0xffff) as i16;
                        let tvls = ((tvp >> 32) & 0xffff) as u32;
                        if leaves_ios_target_var_ok(tvno, tvls, tvatt, c.relid) {
                            return Ok(Some(native_ast::copy(te.cast_const())?));
                        }
                    }
                }
                _ => {}
            }
            c.ok = false;
            return Ok(Some(0));
        }
        Ok(None)
    })
}

fn ios_rw_list(
    itl: u64,
    relid: u32,
    exprs: u64,
    ok: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if exprs == 0 {
        return Ok(ptr::null_mut());
    }
    let mut ctx = IosRwCtx {
        indextlist: itl as usize as *mut PgList,
        relid,
        ok: true,
    };
    let out = ios_rw_step(exprs, &mut ctx)? as usize as *mut sift_abi::PgNode;
    *ok &= ctx.ok;
    Ok(out)
}

fn ix_pred(ix: u64, varno: u32) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pred = star_leaves::index_predicate(ix as usize as *mut sift_abi::PgNode)?.cast::<PgNode>();
    if pred.is_null() {
        return Ok(ptr::null_mut());
    }
    let cp = native_ast::copy(pred.cast_const())? as usize as *mut sift_abi::PgNode;
    if varno != 1 {
        let _ = crate::plan::s1::qual::change_vars(cp, 1, u64::from(varno))?;
    }
    Ok(cp)
}

fn bm_preds(bm: u64, varno: u32, preds: &mut *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let info = star_leaves::bitmap_node_info(bm as usize as *mut sift_abi::PgNode)?;
    match info.0 {
        1 => {
            if info.1 == 0 {
                return Ok(false);
            }
            *preds = ast::concat(*preds, ix_pred(info.1, varno)?)?;
            Ok(true)
        }
        2 | 3 => {
            let is_or = info.0 == 3;
            let plans = info.1 as usize as *const u64;
            let n = info.2 as usize;
            for &ch in unsafe { opt_slice(plans, n) } {
                let mut sub = ptr::null_mut::<sift_abi::PgNode>();
                if !bm_preds(
                    ch,
                    varno,
                    if is_or {
                        unsafe { &mut *(&raw mut sub).cast() }
                    } else {
                        preds
                    },
                )? || (is_or && !sub.is_null())
                {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn leaves_add_atts(
    l: &mut RustDimLeaves,
    desc: *mut sift_abi::PgNode,
    atts: *mut sift_abi::PgNode,
    first_low: i32,
    is_tbl: bool,
    is_f1: bool,
) -> Result<bool, SiftError> {
    let mut x = -1i64;
    loop {
        x = ast::next(atts, x)? as i64;
        if x < 0 {
            break;
        }
        let at = (x as i32 + first_low) as i16;
        let sl = star_leaves::tuple_attr((&raw mut l.base_in).cast(), desc, i64::from(at))? as i64
            as i32;
        if sl < 0 || (is_tbl && !leaves_table_col_ok(is_f1, l.base_in.col[sl as usize].r#type)) {
            return Ok(false);
        }
        l.att[sl as usize] = at;
    }
    Ok(true)
}

struct S1LeavesHost<'a> {
    l: &'a mut RustDimLeaves,
    desc: *mut sift_abi::PgNode,
    heap: *mut sift_abi::PgNode,
    atts: *mut sift_abi::PgNode,
    first_low: i32,
    quals: *mut PgList,
    try_list: *mut sift_abi::PgNode,
    residual: *mut sift_abi::PgNode,
}

impl LeavesHost for S1LeavesHost<'_> {
    type Err = SiftError;

    fn try_index(&mut self, oid: u32) -> Result<bool, SiftError> {
        if star_leaves::store_ops_for_oid(u64::from(oid), 0)?.0 == 0 {
            return Ok(false);
        }
        let op = star_leaves::index_open(u64::from(oid))?;
        let ix = op.0;
        let mut holds = !op.1.is_null();
        if holds {
            let _ = star_leaves::input_init_rel((&raw mut self.l.base_in).cast(), ix)?;
            holds = leaves_add_atts(self.l, self.desc, self.atts, self.first_low, false, false)?;
        }
        let _ = star_leaves::index_close(ix)?;
        Ok(holds)
    }

    fn try_table(&mut self) -> Result<Option<u32>, SiftError> {
        let oid = star_leaves::relation_info(self.heap)? as u32;
        let chk = star_leaves::store_ops_for_oid(u64::from(oid), 1)?;
        if chk.0 != 0 {
            let _ = star_leaves::input_init_table((&raw mut self.l.base_in).cast(), self.heap)?;
            if leaves_add_atts(
                self.l,
                self.desc,
                self.atts,
                self.first_low,
                true,
                chk.1 != 0,
            )? {
                return Ok(Some(oid));
            }
        }
        Ok(None)
    }

    fn qual_probe(&mut self, idx: usize, stop_push: bool) -> Result<(bool, bool, bool), SiftError> {
        let cl = pg_fields::nth(self.quals.cast_const(), idx as i64).cast::<PgNode>();
        let vr = !stop_push
            && ((native_ast::volatile(cl.cast_const())? != 0)
                || (native_ast::raises(cl.cast_const())? != 0));
        let (mut comp, mut mok) = (false, false);
        self.try_list = ptr::null_mut();
        if !stop_push && !vr {
            let mut pin = self.l.base_in;
            let cp = ast::copy_list(self.l.pushed)?;
            self.try_list = ast::append(cp, cl.cast())?;
            let old = pg::switch(self.l.qualcx);
            comp = crate::plan::s1::qual::split_machine_clause(
                self.l.qualcx,
                self.try_list,
                (&raw mut pin).cast(),
                ptr::null_mut(),
                u64::from(self.l.varno),
            )? != 0;
            let _ = pg::switch(old);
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
                let _ = ast::free_list(self.try_list)?;
            }
            let cl = pg_fields::nth(self.quals.cast_const(), idx as i64);
            self.residual = ast::append(self.residual, cl)?;
        }
        self.try_list = ptr::null_mut();
        Ok(())
    }

    fn next_batch_state(
        &mut self,
        mut cur_row: i32,
    ) -> Result<(bool, i32, u16, &[u64]), SiftError> {
        if self.l.src.is_null() || cur_row >= i32::from(self.l.batch.n) {
            if self.l.done {
                return Ok((false, cur_row, 0, &[]));
            }
            if self.l.src.is_null() {
                let _ = pg::reset_context(self.l.qualcx)?;
                self.l.cur_in = self.l.base_in;
                let _ = star_leaves::input_bind((&raw mut self.l.cur_in).cast(), self.l.estate)?;
                self.l.active_qual = self.l.qual;
                let mut vq_ptr = ptr::null_mut::<sift_abi::PgNode>();
                if !self.l.pushed.is_null() {
                    let old = pg::switch(self.l.qualcx);
                    let params = star_leaves::estate_es_param_list_info(self.l.estate)?;
                    // Allocate a `SiftAggSplitQuals`-sized block? No, `op 30, 4, 3` compiles into a `SiftAggSplitQuals` whose first field IS `SiftAggVexpr`!
                    let vq_buf = pg::context_zero(self.l.qualcx, 42000)?;
                    let ok = crate::plan::s1::qual::compile_split_quals(
                        self.l.qualcx,
                        self.l.pushed,
                        (&raw mut self.l.cur_in).cast::<c_void>().cast(),
                        params,
                        u64::from(self.l.varno),
                        vq_buf,
                    )? != 0;
                    let _ = pg::switch(old);
                    if ok {
                        vq_ptr = vq_buf.cast();
                    } else {
                        self.l.cur_in = self.l.base_in;
                        let _ = star_leaves::input_bind(
                            (&raw mut self.l.cur_in).cast(),
                            self.l.estate,
                        )?;
                        if self.l.all_qual.is_null() && !self.l.all_quals.is_null() {
                            let qo = pg::switch(self.l.cx);
                            self.l.all_qual = pg::init_qual(self.l.all_quals, self.l.ps)?;
                            let _ = pg::switch(qo);
                        }
                        self.l.active_qual = self.l.all_qual;
                    }
                }
                let opened = star_leaves::table_open(
                    u64::from(self.l.indexoid),
                    u64::from(self.l.cur_in.is_table),
                    self.l.estate,
                    (&raw mut self.l.cur_in).cast(),
                    vq_ptr.cast(),
                )?;
                self.l.rel = opened.0;
                self.l.src = opened.1;
            }
            cur_row = 0;
            self.l.done = star_leaves::join_exec(self.l.src, (&raw mut self.l.batch).cast())? == 0;
            if !self.l.done {
                self.l.reads += 1;
            } else {
                return Ok((false, 0, 0, &[]));
            }
        }
        let n = self.l.batch.n;
        let nw = if self.l.batch.mask.is_null() {
            0
        } else {
            usize::from(n).div_ceil(64)
        };
        // SAFETY: `self.l.batch.mask` covers `nw` u64 words when non-null.
        let mask = unsafe { opt_slice(self.l.batch.mask, nw) };
        Ok((true, cur_row, n, mask))
    }

    fn emit_row(&mut self, row: u16, nwords: u32) -> Result<bool, SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let _ = pg::ast_check_stack()?;
            let _ = pg::reset_context(self.l.rowcx)?;
            let _ = executor::reset_expression_context(self.l.econtext)?;
            let old = pg::switch(self.l.rowcx);
            let _ = pg::clear_tuple(self.l.scan)?;
            let _ = executor::set_slot_nulls(self.l.scan)?;
            for c in 0..(self.l.cur_in.ncols as usize) {
                if !self.l.batch.raises.is_null() {
                    let rp = *self.l.batch.raises.add(c);
                    if !rp.is_null() {
                        let w = opt_slice(rp, nwords as usize);
                        if leaves_bit_set(w, row) {
                            let tag = *self.l.batch.tag.add(usize::from(row));
                            let _ = star_leaves::star_leaves_join_exec(self.l.src, c as u64, tag)?;
                        }
                    }
                }
                let vec_p = self.l.batch.col.add(c).cast_mut().cast::<c_void>();
                let col = &self.l.cur_in.col[c];
                let dv = executor::vector_datum(
                    vec_p.cast(),
                    u64::from(row),
                    u64::from(col.typid),
                    i32::from(col.scale) as u32 as u64,
                )?;
                let _ = executor::set_slot_value(
                    self.l.scan,
                    (self.l.att[c] - 1) as u64,
                    dv.0,
                    dv.1 != 0,
                )?;
            }
            let _ = pg::store_virtual(self.l.scan)?;
            let _ = pg::switch(old);
            if self.l.active_qual.is_null()
                || pg::exec_qual(self.l.active_qual, self.l.econtext, ptr::null_mut())? != 0
            {
                self.l.emitted = pg::project(self.l.proj)?;
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }
}

pub fn dim_leaves_open(
    ps: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let old = pg::switch(cx);
    let hdr = star_leaves::heap_scan_parts(ps)?;
    if hdr.0.is_null() {
        let _ = pg::switch(old);
        return Ok(ptr::null_mut());
    }
    let kind = ((hdr.0 as usize as u64) & 0xff) as i64;
    let varno = (((hdr.0 as usize as u64) >> 8) & 0xff_ffff) as u32;
    let first_low = ((hdr.0 as usize as u64) >> 32) as i32;
    let (heap, desc, mut tlist) = (hdr.1.cast::<c_void>(), hdr.2.cast::<c_void>(), hdr.3);
    let quals;
    let mut prefer_oid = 0u32;
    let is_seq = kind == 1;
    let sc = star_leaves::star_leaves_planstate_plan_fields(ps, kind)?;
    if kind == 1 {
        quals = ast::copy_list(sc.0 as usize as *mut sift_abi::PgNode)?;
    } else if kind == 2 || kind == 3 {
        let head = if kind == 2 {
            if sc.0 == 0 {
                let _ = pg::switch(old);
                return Ok(ptr::null_mut());
            }
            if star_leaves::store_ops_for_oid(sc.3, 0)?.0 != 0 {
                prefer_oid = sc.3 as u32;
            }
            ix_pred(sc.0, varno)?
        } else {
            let mut preds = ptr::null_mut::<sift_abi::PgNode>();
            if !bm_preds(sc.0, varno, unsafe { &mut *(&raw mut preds).cast() })? {
                let _ = pg::switch(old);
                return Ok(ptr::null_mut());
            }
            preds.cast()
        };
        let q1 = ast::concat(
            ast::copy_list(sc.1 as usize as *mut sift_abi::PgNode)?,
            ast::copy_list(sc.2 as usize as *mut sift_abi::PgNode)?,
        )?;
        quals = ast::concat(head, q1)?;
    } else {
        if sc.0 == 0 {
            let _ = pg::switch(old);
            return Ok(ptr::null_mut());
        }
        let pqual = star_leaves::planstate_plan_fields(ps)?;
        let mut ok = true;
        tlist = ios_rw_list(sc.1, varno, (tlist) as usize as u64, &mut ok)?.cast();
        let iq = ios_rw_list(sc.1, varno, sc.2, &mut ok)?;
        let rq = ios_rw_list(sc.1, varno, sc.3, &mut ok)?;
        let pq = ios_rw_list(sc.1, varno, pqual, &mut ok)?;
        if !ok {
            let _ = pg::switch(old);
            return Ok(ptr::null_mut());
        }
        let q2 = ast::concat(rq, pq)?;
        let q1 = ast::concat(iq, q2)?;
        quals = ast::concat(ix_pred(sc.0, varno)?, q1)?;
        let i_oid = star_leaves::star_leaves_planstate_plan_fields_17(ps)?;
        if star_leaves::store_ops_for_oid(i_oid, 0)?.0 != 0 {
            prefer_oid = i_oid as u32;
        }
    }
    if (native_ast::subplans(tlist.cast_const())? != 0)
        || (native_ast::subplans(quals.cast())? != 0)
    {
        let _ = pg::switch(old);
        return Ok(ptr::null_mut());
    }
    let atts0 = star_leaves::varattnos(tlist.cast(), u64::from(varno))?;
    let atts = star_leaves::star_leaves_varattnos(quals, u64::from(varno), atts0)?;
    let min_member = if !atts.is_null() {
        ast::next(atts, -1)? as i32
    } else {
        -1
    };
    let ixl = star_leaves::relation_indexes(heap.cast())?.cast::<PgList>();
    let nix = (pg_fields::length(ixl.cast_const()) as usize).min(127);
    let mut oids = [0u32; 128];
    for i in 0..nix {
        oids[i] = star_leaves::index_oid_at(ixl.cast(), i as i64)? as u32;
    }
    let nquals = pg_fields::length(quals.cast()) as usize;
    let estate = star_leaves::planstate_state(ps)?;
    // SAFETY: zero-init C structs inside `RustDimLeaves`.
    let mut rl = Box::new(RustDimLeaves {
        indexoid: 0,
        varno,
        estate,
        ps,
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
        cx,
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
        atts,
        first_low,
        quals: quals.cast(),
        try_list: ptr::null_mut(),
        residual: ptr::null_mut(),
    };
    let Some(picked) = leaves_pick_index_drive(
        &mut host,
        !atts.is_null(),
        min_member,
        first_low,
        prefer_oid,
        &mut oids[..nix],
        is_seq,
    )?
    else {
        let _ = pg::switch(old);
        return Ok(ptr::null_mut());
    };
    host.l.indexoid = picked;
    host.l.qualcx = pg::create_context(cx, c"sift agg star leaf quals".as_ptr().cast_mut().cast())?;
    host.l.rowcx = pg::create_context(cx, c"sift agg star leaf row".as_ptr().cast_mut().cast())?;
    leaves_split_quals_drive(&mut host, nquals)?;
    let residual = host.residual;
    let l = host.l;
    l.qual = pg::init_qual(residual, ps)?;
    l.active_qual = l.qual;
    l.cur_in = l.base_in;
    let _ = star_leaves::input_bind((&raw mut l.cur_in).cast(), estate)?;
    let dcopy = executor::copy_tuple_desc(desc.cast())?;
    l.scan = pg::single_slot(dcopy, 0)?;
    let odesc = executor::tuple_desc_from_targets(tlist.cast())?;
    l.out_slot = pg::single_slot(odesc, 0)?;
    l.econtext = executor::expression_context(ps)?;
    let _ = executor::set_scan_tuple(l.econtext, l.scan);
    l.proj = executor::build_projection(tlist.cast(), l.econtext, l.out_slot, ps, l.scan)?;
    let raw = Box::into_raw(rl).cast::<c_void>();
    let _ = pg::own(
        cx,
        raw.cast(),
        (drop_dim_leaves as *const ()).cast_mut().cast(),
    )?;
    let _ = pg::switch(old);
    let _ = size_of::<CStarAggBatch>();
    Ok(raw.cast())
}

pub fn dim_leaves_next(l_u64: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    // SAFETY: valid `RustDimLeaves*`.
    let l = unsafe { &mut *l_u64.cast::<RustDimLeaves>() };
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
    Ok(if emitted {
        host.l.emitted
    } else {
        ptr::null_mut::<sift_abi::PgNode>().cast()
    })
}

pub fn dim_leaves_close(l_u64: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if l_u64.is_null() {
        return Ok(());
    }
    // SAFETY: valid `RustDimLeaves*`.
    let l = unsafe { &mut *l_u64.cast::<RustDimLeaves>() };
    if !l.src.is_null() {
        star_leaves::close_scan(l.src)?;
        star_leaves::close_source(l.rel, l.cur_in.is_table)?;
    }
    l.src = ptr::null_mut();
    l.rel = ptr::null_mut();
    l.done = false;
    l.batch.n = 0;
    l.row = 0;
    Ok(())
}

pub fn dim_leaves_reads(l_u64: *mut sift_abi::PgNode) -> u64 {
    if l_u64.is_null() {
        return 0;
    }
    // SAFETY: valid `RustDimLeaves*`.
    unsafe { (*l_u64.cast::<RustDimLeaves>()).reads }
}

sift_pg_base::from_zeros!(CStarAggBatch);
