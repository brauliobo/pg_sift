//! Full Rust implementation of star leaves, replacing
//! `agg_plan_star_leaves.c` (586 LOC) and backed by safe `sift_cost::star_leaves`.

use crate::hooks::pg_fields;
use core::ffi::c_void;
use core::mem::size_of;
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
use crate::plan::s1::host::{
    S1Io, pg_list_op, s1_ast_6, s1_bms, s1_exec_6, s1_exec_q, s1_special_vars,
};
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
    estate: u64,
    ps: u64,
    base_in: CSiftAggInput,
    cur_in: CSiftAggInput,
    att: [i16; SIFT_AGG_MAX_COLS],
    rel: u64,
    src: u64,
    batch: CStarAggBatch,
    done: bool,
    pushed: u64,
    all_quals: u64,
    scan: u64,
    out_slot: u64,
    econtext: u64,
    qual: u64,
    all_qual: u64,
    active_qual: u64,
    proj: u64,
    cx: u64,
    qualcx: u64,
    rowcx: u64,
    row: i32,
    reads: u64,
    emitted: u64,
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
    indextlist: u64,
    relid: u32,
    ok: bool,
}

fn ios_rw_step(n: u64, c: &mut IosRwCtx) -> Result<u64, SiftError> {
    if n == 0 || !c.ok {
        return Ok(0);
    }
    crate::plan::cte::tree::mutate_expr(n, &mut |x| {
        if !c.ok {
            return Ok(Some(0));
        }
        if pg_fields::tag(x as *const _) == TAG_VAR {
            let vp = pg_fields::var_info(x as *const _);
            let vno = (vp & 0xffff) as u32;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            let vls = ((vp >> 32) & 0xffff) as u32;
            let itl_len = pg_fields::length(c.indextlist as *const _) as i32;
            let (_, _, index_v) = s1_special_vars()?;
            match leaves_ios_var_action(vno, vatt, vls, index_v & 0xffff, c.relid, itl_len) {
                1 => return Ok(Some(native_ast::copy(x as *const _)?)),
                2 => {
                    let ite = pg_fields::nth(c.indextlist as *const _, i64::from(vatt - 1));
                    let te = pg_fields::target_expr(ite as *const _);
                    if pg_fields::tag(te as *const _) == TAG_VAR {
                        let tvp = pg_fields::var_info(te as *const _);
                        let tvno = (tvp & 0xffff) as u32;
                        let tvatt = ((tvp >> 16) & 0xffff) as i16;
                        let tvls = ((tvp >> 32) & 0xffff) as u32;
                        if leaves_ios_target_var_ok(tvno, tvls, tvatt, c.relid) {
                            return Ok(Some(native_ast::copy(te as *const _)?));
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

fn ios_rw_list(itl: u64, relid: u32, exprs: u64, ok: &mut bool) -> Result<u64, SiftError> {
    if exprs == 0 {
        return Ok(0);
    }
    let mut ctx = IosRwCtx {
        indextlist: itl,
        relid,
        ok: true,
    };
    let out = ios_rw_step(exprs, &mut ctx)?;
    *ok &= ctx.ok;
    Ok(out)
}

fn ix_pred(ix: u64, varno: u32) -> Result<u64, SiftError> {
    let pred = s1_exec_q(20, ix, 0, 0, 0, 7)?[0];
    if pred == 0 {
        return Ok(0);
    }
    let cp = native_ast::copy(pred as *const _)?;
    if varno != 1 {
        let _ = s1_ast_6(30, [cp, 1, u64::from(varno), 0, 0, 0], 18, 0)?;
    }
    Ok(cp)
}

fn bm_preds(bm: u64, varno: u32, preds: &mut u64) -> Result<bool, SiftError> {
    let info = s1_exec_q(20, bm, 0, 0, 0, 2)?;
    match info[0] {
        1 => {
            if info[1] == 0 {
                return Ok(false);
            }
            *preds = pg_list_op(6, [*preds, ix_pred(info[1], varno)?, 0, 0, 0, 0])?;
            Ok(true)
        }
        2 | 3 => {
            let is_or = info[0] == 3;
            let plans = info[1] as usize as *const u64;
            let n = info[2] as usize;
            for &ch in unsafe { opt_slice(plans, n) } {
                let mut sub = 0u64;
                if !bm_preds(ch, varno, if is_or { &mut sub } else { preds })?
                    || (is_or && sub != 0)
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
    desc: u64,
    atts: u64,
    first_low: i32,
    is_tbl: bool,
    is_f1: bool,
) -> Result<bool, SiftError> {
    let mut x = -1i64;
    loop {
        x = s1_bms(3, atts, 0, x)? as i64;
        if x < 0 {
            break;
        }
        let at = (x as i32 + first_low) as i16;
        let sl = s1_exec_6(
            20,
            [(&raw mut l.base_in) as usize as u64, desc, 0, 0, 0, 0],
            3,
            i64::from(at),
        )?[0] as i64 as i32;
        if sl < 0 || (is_tbl && !leaves_table_col_ok(is_f1, l.base_in.col[sl as usize].r#type)) {
            return Ok(false);
        }
        l.att[sl as usize] = at;
    }
    Ok(true)
}

struct S1LeavesHost<'a> {
    l: &'a mut RustDimLeaves,
    desc: u64,
    heap: u64,
    atts: u64,
    first_low: i32,
    quals: u64,
    try_list: u64,
    residual: u64,
}

impl LeavesHost for S1LeavesHost<'_> {
    type Err = SiftError;

    fn try_index(&mut self, oid: u32) -> Result<bool, SiftError> {
        if s1_exec_6(20, [u64::from(oid), 0, 0, 0, 0, 0], 4, 0)?[0] == 0 {
            return Ok(false);
        }
        let op = s1_exec_6(20, [u64::from(oid), 0, 0, 0, 0, 0], 4, 1)?;
        let ix = op[0];
        let mut holds = op[1] != 0;
        if holds {
            let _ = s1_exec_6(
                20,
                [0, 0, (&raw mut self.l.base_in) as usize as u64, ix, 0, 0],
                4,
                2,
            )?;
            holds = leaves_add_atts(self.l, self.desc, self.atts, self.first_low, false, false)?;
        }
        let _ = s1_exec_6(20, [0, 0, ix, 0, 0, 0], 4, 4)?;
        Ok(holds)
    }

    fn try_table(&mut self) -> Result<Option<u32>, SiftError> {
        let oid = s1_exec_q(20, self.heap, 0, 0, 0, 10)?[0] as u32;
        let chk = s1_exec_6(20, [u64::from(oid), 1, 0, 0, 0, 0], 4, 0)?;
        if chk[0] != 0 {
            let _ = s1_exec_6(
                20,
                [
                    0,
                    0,
                    (&raw mut self.l.base_in) as usize as u64,
                    self.heap,
                    0,
                    0,
                ],
                4,
                3,
            )?;
            if leaves_add_atts(
                self.l,
                self.desc,
                self.atts,
                self.first_low,
                true,
                chk[1] != 0,
            )? {
                return Ok(Some(oid));
            }
        }
        Ok(None)
    }

    fn qual_probe(&mut self, idx: usize, stop_push: bool) -> Result<(bool, bool, bool), SiftError> {
        let cl = pg_fields::nth(self.quals as *const _, idx as i64);
        let vr = !stop_push
            && ((native_ast::volatile(cl as *const _)? != 0)
                || (native_ast::raises(cl as *const _)? != 0));
        let (mut comp, mut mok) = (false, false);
        self.try_list = 0;
        if !stop_push && !vr {
            let mut pin = self.l.base_in;
            let cp = pg_list_op(7, [self.l.pushed, 0, 0, 0, 0, 0])?;
            self.try_list = pg_list_op(3, [cp, cl, 0, 0, 0, 0])?;
            let old = s1_exec_q(1, self.l.qualcx, 0, 0, 0, 7)?[0];
            comp = s1_ast_6(
                30,
                [
                    self.l.qualcx,
                    self.try_list,
                    (&raw mut pin) as usize as u64,
                    0,
                    u64::from(self.l.varno),
                    0,
                ],
                4,
                2,
            )?[0]
                != 0;
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            let _ = s1_exec_q(1, self.l.qualcx, 0, 0, 0, 2)?;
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
            if self.try_list != 0 {
                let _ = pg_list_op(9, [self.try_list, 0, 0, 0, 0, 0])?;
            }
            let cl = pg_fields::nth(self.quals as *const _, idx as i64);
            self.residual = pg_list_op(3, [self.residual, cl, 0, 0, 0, 0])?;
        }
        self.try_list = 0;
        Ok(())
    }

    fn next_batch_state(
        &mut self,
        mut cur_row: i32,
    ) -> Result<(bool, i32, u16, &[u64]), SiftError> {
        if self.l.src == 0 || cur_row >= i32::from(self.l.batch.n) {
            if self.l.done {
                return Ok((false, cur_row, 0, &[]));
            }
            if self.l.src == 0 {
                let _ = s1_exec_q(1, self.l.qualcx, 0, 0, 0, 2)?;
                self.l.cur_in = self.l.base_in;
                let _ = s1_exec_q(
                    20,
                    (&raw mut self.l.cur_in) as usize as u64,
                    self.l.estate,
                    0,
                    0,
                    11,
                )?;
                self.l.active_qual = self.l.qual;
                let mut vq_ptr = 0u64;
                if self.l.pushed != 0 {
                    let old = s1_exec_q(1, self.l.qualcx, 0, 0, 0, 7)?[0];
                    let params = s1_exec_q(20, self.l.estate, 0, 0, 0, 16)?[0];
                    // Allocate a `SiftAggSplitQuals`-sized block? No, `op 30, 4, 3` compiles into a `SiftAggSplitQuals` whose first field IS `SiftAggVexpr`!
                    let vq_buf = s1_exec_q(1, self.l.qualcx, 42000, 0, 0, 1)?[0];
                    let ok = s1_ast_6(
                        30,
                        [
                            self.l.qualcx,
                            self.l.pushed,
                            (&raw mut self.l.cur_in) as usize as u64,
                            params,
                            u64::from(self.l.varno),
                            vq_buf,
                        ],
                        4,
                        3,
                    )?[0]
                        != 0;
                    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                    if ok {
                        vq_ptr = vq_buf;
                    } else {
                        self.l.cur_in = self.l.base_in;
                        let _ = s1_exec_q(
                            20,
                            (&raw mut self.l.cur_in) as usize as u64,
                            self.l.estate,
                            0,
                            0,
                            11,
                        )?;
                        if self.l.all_qual == 0 && self.l.all_quals != 0 {
                            let qo = s1_exec_q(1, self.l.cx, 0, 0, 0, 7)?[0];
                            self.l.all_qual =
                                s1_exec_q(3, self.l.all_quals, self.l.ps, 0, 0, 5)?[0];
                            let _ = s1_exec_q(1, qo, 0, 0, 0, 7)?;
                        }
                        self.l.active_qual = self.l.all_qual;
                    }
                }
                let opened = s1_exec_6(
                    20,
                    [
                        u64::from(self.l.indexoid),
                        u64::from(self.l.cur_in.is_table),
                        self.l.estate,
                        (&raw mut self.l.cur_in) as usize as u64,
                        vq_ptr,
                        0,
                    ],
                    5,
                    0,
                )?;
                self.l.rel = opened[0];
                self.l.src = opened[1];
            }
            cur_row = 0;
            self.l.done = s1_exec_q(
                20,
                self.l.src,
                (&raw mut self.l.batch) as usize as u64,
                0,
                0,
                12,
            )?[0]
                == 0;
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
            let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
            let _ = s1_exec_q(1, self.l.rowcx, 0, 0, 0, 2)?;
            let _ = s1_exec_q(3, self.l.econtext, 0, 0, 0, 1)?;
            let old = s1_exec_q(1, self.l.rowcx, 0, 0, 0, 7)?[0];
            let _ = s1_exec_q(2, self.l.scan, 0, 0, 0, 6)?;
            let _ = s1_exec_q(2, self.l.scan, 0, 0, 0, 10)?;
            for c in 0..(self.l.cur_in.ncols as usize) {
                if !self.l.batch.raises.is_null() {
                    let rp = *self.l.batch.raises.add(c);
                    if !rp.is_null() {
                        let w = opt_slice(rp, nwords as usize);
                        if leaves_bit_set(w, row) {
                            let tag = *self.l.batch.tag.add(usize::from(row));
                            let _ = s1_exec_q(20, self.l.src, c as u64, tag, 0, 13)?;
                        }
                    }
                }
                let vec_p = self.l.batch.col.add(c) as usize as u64;
                let col = &self.l.cur_in.col[c];
                let dv = s1_exec_q(
                    5,
                    vec_p,
                    u64::from(row),
                    u64::from(col.typid),
                    i32::from(col.scale) as u32 as u64,
                    2,
                )?;
                let _ = s1_exec_q(2, self.l.scan, (self.l.att[c] - 1) as u64, dv[0], dv[1], 9)?;
            }
            let _ = s1_exec_q(2, self.l.scan, 0, 0, 0, 7)?;
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            if self.l.active_qual == 0
                || s1_exec_q(3, self.l.active_qual, self.l.econtext, 0, 0, 7)?[0] != 0
            {
                self.l.emitted = s1_exec_q(2, self.l.proj, 0, 0, 0, 15)?[0];
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }
}

pub fn dim_leaves_open(ps: u64, cx: u64) -> Result<u64, SiftError> {
    let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
    let hdr = s1_exec_q(20, ps, 0, 0, 0, 0)?;
    if hdr[0] == 0 {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(0);
    }
    let kind = (hdr[0] & 0xff) as i64;
    let varno = ((hdr[0] >> 8) & 0xff_ffff) as u32;
    let first_low = (hdr[0] >> 32) as i32;
    let (heap, desc, mut tlist) = (hdr[1], hdr[2], hdr[3]);
    let quals;
    let mut prefer_oid = 0u32;
    let is_seq = kind == 1;
    let sc = s1_exec_6(20, [ps, 0, 0, 0, 0, 0], 1, kind)?;
    if kind == 1 {
        quals = pg_list_op(7, [sc[0], 0, 0, 0, 0, 0])?;
    } else if kind == 2 || kind == 3 {
        let head = if kind == 2 {
            if sc[0] == 0 {
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                return Ok(0);
            }
            if s1_exec_6(20, [sc[3], 0, 0, 0, 0, 0], 4, 0)?[0] != 0 {
                prefer_oid = sc[3] as u32;
            }
            ix_pred(sc[0], varno)?
        } else {
            let mut preds = 0u64;
            if !bm_preds(sc[0], varno, &mut preds)? {
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                return Ok(0);
            }
            preds
        };
        let q1 = pg_list_op(
            6,
            [
                pg_list_op(7, [sc[1], 0, 0, 0, 0, 0])?,
                pg_list_op(7, [sc[2], 0, 0, 0, 0, 0])?,
                0,
                0,
                0,
                0,
            ],
        )?;
        quals = pg_list_op(6, [head, q1, 0, 0, 0, 0])?;
    } else {
        if sc[0] == 0 {
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            return Ok(0);
        }
        let pqual = s1_exec_6(20, [ps, 0, 0, 0, 0, 0], 1, 1)?[0];
        let mut ok = true;
        tlist = ios_rw_list(sc[1], varno, tlist, &mut ok)?;
        let iq = ios_rw_list(sc[1], varno, sc[2], &mut ok)?;
        let rq = ios_rw_list(sc[1], varno, sc[3], &mut ok)?;
        let pq = ios_rw_list(sc[1], varno, pqual, &mut ok)?;
        if !ok {
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            return Ok(0);
        }
        let q2 = pg_list_op(6, [rq, pq, 0, 0, 0, 0])?;
        let q1 = pg_list_op(6, [iq, q2, 0, 0, 0, 0])?;
        quals = pg_list_op(6, [ix_pred(sc[0], varno)?, q1, 0, 0, 0, 0])?;
        let i_oid = s1_exec_q(20, ps, 0, 0, 0, 17)?[0];
        if s1_exec_6(20, [i_oid, 0, 0, 0, 0, 0], 4, 0)?[0] != 0 {
            prefer_oid = i_oid as u32;
        }
    }
    if (native_ast::subplans(tlist as *const _)? != 0)
        || (native_ast::subplans(quals as *const _)? != 0)
    {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(0);
    }
    let atts0 = s1_exec_q(20, tlist, u64::from(varno), 0, 0, 6)?[0];
    let atts = s1_exec_q(20, quals, u64::from(varno), atts0, 0, 6)?[0];
    let min_member = if atts != 0 {
        s1_bms(3, atts, 0, -1)? as i32
    } else {
        -1
    };
    let ixl = s1_exec_q(20, heap, 0, 0, 0, 8)?[0];
    let nix = (pg_fields::length(ixl as *const _) as usize).min(127);
    let mut oids = [0u32; 128];
    for i in 0..nix {
        oids[i] = s1_exec_6(20, [ixl, 0, 0, 0, 0, 0], 9, i as i64)?[0] as u32;
    }
    let nquals = pg_fields::length(quals as *const _) as usize;
    let estate = s1_exec_q(20, ps, 0, 0, 0, 15)?[0];
    // SAFETY: zero-init C structs inside `RustDimLeaves`.
    let mut rl = Box::new(RustDimLeaves {
        indexoid: 0,
        varno,
        estate,
        ps,
        base_in: unsafe { core::mem::zeroed() },
        cur_in: unsafe { core::mem::zeroed() },
        att: [0; SIFT_AGG_MAX_COLS],
        rel: 0,
        src: 0,
        batch: unsafe { core::mem::zeroed() },
        done: false,
        pushed: 0,
        all_quals: quals,
        scan: 0,
        out_slot: 0,
        econtext: 0,
        qual: 0,
        all_qual: 0,
        active_qual: 0,
        proj: 0,
        cx,
        qualcx: 0,
        rowcx: 0,
        row: 0,
        reads: 0,
        emitted: 0,
    });
    let mut host = S1LeavesHost {
        l: &mut rl,
        desc,
        heap,
        atts,
        first_low,
        quals,
        try_list: 0,
        residual: 0,
    };
    let Some(picked) = leaves_pick_index_drive(
        &mut host,
        atts != 0,
        min_member,
        first_low,
        prefer_oid,
        &mut oids[..nix],
        is_seq,
    )?
    else {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(0);
    };
    host.l.indexoid = picked;
    host.l.qualcx = s1_exec_q(
        1,
        cx,
        c"sift agg star leaf quals".as_ptr() as usize as u64,
        0,
        0,
        4,
    )?[0];
    host.l.rowcx = s1_exec_q(
        1,
        cx,
        c"sift agg star leaf row".as_ptr() as usize as u64,
        0,
        0,
        4,
    )?[0];
    leaves_split_quals_drive(&mut host, nquals)?;
    let residual = host.residual;
    let l = host.l;
    l.qual = s1_exec_q(3, residual, ps, 0, 0, 5)?[0];
    l.active_qual = l.qual;
    l.cur_in = l.base_in;
    let _ = s1_exec_q(20, (&raw mut l.cur_in) as usize as u64, estate, 0, 0, 11)?;
    let dcopy = s1_exec_q(2, desc, 0, 0, 0, 12)?[0];
    l.scan = s1_exec_q(2, dcopy, 0, 0, 0, 4)?[0];
    let odesc = s1_exec_q(2, tlist, 0, 0, 0, 13)?[0];
    l.out_slot = s1_exec_q(2, odesc, 0, 0, 0, 4)?[0];
    l.econtext = s1_exec_q(3, ps, 0, 0, 0, 0)?[0];
    let _ = s1_exec_q(3, l.econtext, l.scan, 1, 0, 11)?;
    l.proj = s1_exec_6(2, [tlist, l.econtext, l.out_slot, ps, l.scan, 0], 14, 0)?[0];
    let raw = Box::into_raw(rl) as usize as u64;
    let _ = s1_exec_q(
        6,
        cx,
        raw,
        drop_dim_leaves as *const () as usize as u64,
        0,
        10,
    )?;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    let _ = size_of::<CStarAggBatch>();
    Ok(raw)
}

pub fn dim_leaves_next(l_u64: u64) -> Result<u64, SiftError> {
    // SAFETY: valid `RustDimLeaves*`.
    let l = unsafe { &mut *(l_u64 as usize as *mut RustDimLeaves) };
    let cur_row = l.row;
    l.emitted = 0;
    let mut host = S1LeavesHost {
        l,
        desc: 0,
        heap: 0,
        atts: 0,
        first_low: 0,
        quals: 0,
        try_list: 0,
        residual: 0,
    };
    let (emitted, next_row) = leaves_next_row_drive(&mut host, cur_row)?;
    host.l.row = next_row;
    Ok(if emitted { host.l.emitted } else { 0 })
}

pub fn dim_leaves_close(l_u64: u64) -> Result<(), SiftError> {
    if l_u64 == 0 {
        return Ok(());
    }
    // SAFETY: valid `RustDimLeaves*`.
    let l = unsafe { &mut *(l_u64 as usize as *mut RustDimLeaves) };
    if l.src != 0 {
        let _ = s1_exec_q(20, l.src, 0, 0, 0, 14)?;
        let _ = s1_exec_6(
            20,
            [0, 0, l.rel, 0, 0, 0],
            4,
            if l.cur_in.is_table { 5 } else { 4 },
        )?;
    }
    l.src = 0;
    l.rel = 0;
    l.done = false;
    l.batch.n = 0;
    l.row = 0;
    Ok(())
}

pub fn dim_leaves_reads(l_u64: u64) -> u64 {
    if l_u64 == 0 {
        return 0;
    }
    // SAFETY: valid `RustDimLeaves*`.
    unsafe { (*(l_u64 as usize as *const RustDimLeaves)).reads }
}

pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        150 => r.out[0] = dim_leaves_open(r.a[0], r.a[1])?,
        151 => r.out[0] = dim_leaves_next(r.a[0])?,
        152 => {
            // SAFETY: `r.a[1]` points to live `IosRwCtx` on our Rust stack.
            r.out[0] = ios_rw_step(r.a[0], unsafe { &mut *(r.a[1] as usize as *mut IosRwCtx) })?;
        }
        153 => dim_leaves_close(r.a[0])?,
        _ => {
            return Err(SiftError::invalid(format!(
                "star_leaves: unknown entry {entry}"
            )));
        }
    }
    Ok(())
}
