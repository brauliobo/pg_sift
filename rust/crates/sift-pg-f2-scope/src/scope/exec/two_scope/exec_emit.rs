//! Pure Rust staging spool and group emission for two-level scope summary
//! execution (replaces `src/col/f2/agg/two_scope/pg_emit.c`).

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_VEC_LEN,
    SIFT_VEC_WORDS,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, USECS_PER_DAY,
};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::{
    AggAccC, SIFT_SCOPE_LIST_ENUM_MAX, TwoScopeAccPlanC, build_one_group_acc,
};
use sift_f2_cube::shape::scope_month_first;

use crate::f2::scope::common::{Datum, Oid, check_interrupts};
use crate::f2::scope::exec::run::core_bridge::{int_key_datum, switch_cx};
use crate::f2::scope::exec::run::pg_leaf::{
    PV_TWO_EMIT, PV_TWO_TARGET, cstring_to_text, datum_copy, f2s_pg_phase_visit, f2s_pg_two_op,
    init_expr, list_nth, pg_alloc, pg_alloc_aligned, pg_mcxt_create, pg_mcxt_delete, pg_mcxt_reset,
    plan_arm_att_typid, scope_dict_text, scope_view, two_base_type, two_const_unpack, two_ecxt_op,
    two_slot_op, two_spine_next, type_ops,
};
use crate::host::agg_class_of_oid;
use crate::shared::CSiftAggSpec;
use crate::shared::CSiftBatchSel;
use crate::shared::CSiftStarDim;
use crate::shared::CSiftStrView;
use crate::shared::CSiftStrViewTail;
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_BOOL;
use sift_abi::agg::SVEC_DATUM;
use sift_abi::agg::SVEC_F64;
use sift_abi::agg::SVEC_I32;
use sift_abi::agg::SVEC_I64;
use sift_abi::agg::SVEC_STRVIEW;
use sift_pg_base::abi::consts_shared::SSC_STR;

use super::exec_plan::{
    STWO_KEY_ATTR, STWO_KEY_CONST, STWO_KEY_MONTH, STWO_KEY_RDIM_PAY, STWO_KEY_SPINE, TwoScopePlan,
};
use super::{TwoEmitGroupC, ci128_to_i128, sift_rs_two_scope_replicate_key_row0};

use crate::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::f2::scope::common::{SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_NULL, SIFT_SDIM_DICT};

#[inline]
unsafe fn strview_from_bytes(p: *const u8, len: u32) -> CSiftStrView {
    let mut sv = CSiftStrView::empty();
    sv.len = len;
    let n = len as usize;
    let sl = unsafe { crate::guard::opt_slice(p, n) };
    let np = n.min(4);
    sv.prefix[..np].copy_from_slice(&sl[..np]);
    if n <= 12 {
        let mut tail = [0u8; 8];
        if n > 4 {
            tail[..n - 4].copy_from_slice(&sl[4..n]);
        }
        sv.u = CSiftStrViewTail { tail };
    } else {
        sv.u = CSiftStrViewTail { ptr: p.cast() };
    }
    sv
}

/// Spillable byte spool backed by `Vec<u8>` up to `budget` and PG `BufFile` beyond.
#[derive(Debug)]
pub struct TwoSpoolBuf {
    mem: Vec<u8>,
    file: *mut HostBufFile,
    owner: *mut c_void,
    budget: usize,
    total_len: u64,
    read_pos: usize,
}

impl TwoSpoolBuf {
    pub fn new(budget: usize, owner: *mut c_void) -> Self {
        Self {
            mem: Vec::new(),
            file: ptr::null_mut(),
            owner,
            budget: budget.max(4096),
            total_len: 0,
            read_pos: 0,
        }
    }

    #[inline]
    pub const fn len(&self) -> u64 {
        self.total_len
    }

    pub unsafe fn write_bytes(
        &mut self,
        data: &[u8],
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        if self.file.is_null() && self.mem.len() + data.len() <= self.budget {
            self.mem.extend_from_slice(data);
            self.total_len += data.len() as u64;
            return Ok(());
        }
        if self.file.is_null() {
            let mut f = ptr::null_mut();
            let old = unsafe { switch_cx(self.owner.cast()) };
            let st = unsafe { crate::c_host::sift_host_buffile_create_temp(false, &mut f, err) };
            unsafe { switch_cx(old.cast()) };
            if st != SiftStatus::Ok || f.is_null() {
                return Err(if st != SiftStatus::Ok {
                    st
                } else {
                    SiftStatus::ErrHostPropagate
                });
            }
            self.file = f;
            if !self.mem.is_empty() {
                crate::check_status(unsafe {
                    crate::c_host::sift_host_buffile_write(
                        self.file,
                        self.mem.as_ptr(),
                        self.mem.len(),
                        err,
                    )
                })?;
                self.mem.clear();
                self.mem.shrink_to_fit();
            }
        }
        crate::check_status(unsafe {
            crate::c_host::sift_host_buffile_write(self.file, data.as_ptr(), data.len(), err)
        })?;
        self.total_len += data.len() as u64;
        Ok(())
    }

    pub unsafe fn rewind(&mut self, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
        self.read_pos = 0;
        if !self.file.is_null() {
            crate::check_status(unsafe {
                crate::c_host::sift_host_buffile_seek(self.file, 0, 0, 0, err)
            })?;
        }
        Ok(())
    }

    pub unsafe fn read_exact(
        &mut self,
        dst: &mut [u8],
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        if self.file.is_null() {
            dst.copy_from_slice(&self.mem[self.read_pos..self.read_pos + dst.len()]);
            self.read_pos += dst.len();
            return Ok(());
        }
        let st = unsafe {
            crate::c_host::sift_host_buffile_read_exact(self.file, dst.as_mut_ptr(), dst.len(), err)
        };
        if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(())
        }
    }

    pub unsafe fn close(&mut self) {
        if !self.file.is_null() {
            unsafe { crate::c_host::sift_host_buffile_close(self.file) };
            self.file = ptr::null_mut();
        }
        self.mem.clear();
    }
}

impl Drop for TwoSpoolBuf {
    fn drop(&mut self) {
        // SAFETY: closes PG BufFile if still open.
        unsafe { self.close() };
    }
}

#[inline]
const fn month_first_day(m: i32) -> i32 {
    (scope_month_first(m) / USECS_PER_DAY) as i32
}

#[inline]
fn vec_type_of(typid: Oid) -> u32 {
    match typid {
        INT2OID | INT4OID | DATEOID => SVEC_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => SVEC_I64,
        FLOAT4OID | FLOAT8OID => SVEC_F64,
        BOOLOID => SVEC_BOOL,
        TEXTOID | sift_abi::pg::VARCHAROID => SVEC_STRVIEW,
        _ => SVEC_DATUM,
    }
}

#[inline]
fn spec_nvec(s: &CSiftAggSpec) -> usize {
    let mut n = s.naggs.max(0) as usize;
    for j in 0..n {
        n += unsafe { (*s.agg.add(j)).nxcols.max(0) as usize };
    }
    n + s.nfcols.max(0) as usize
}

#[inline]
fn put_int_vec(v: &mut CSiftVec, val: i64) {
    match v.r#type {
        SVEC_I32 => unsafe { *v.data.cast::<i32>() = val as i32 },
        SVEC_BOOL => unsafe { *v.data.cast::<u8>() = u8::from(val != 0) },
        _ => unsafe { *v.data.cast::<i64>() = val },
    }
    unsafe { *v.valid |= 1 };
}

#[inline]
fn put_datum_vec(v: &mut CSiftVec, typid: Oid, d: Datum) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        match v.r#type {
            SVEC_I32 => {
                let x = if typid == INT2OID {
                    i32::from(d as i16)
                } else {
                    d as i32
                };
                *v.data.cast::<i32>() = x;
            }
            SVEC_I64 => *v.data.cast::<i64>() = d as i64,
            SVEC_F64 => {
                let f = if typid == FLOAT4OID {
                    f64::from(f32::from_bits(d as u32))
                } else {
                    f64::from_bits(d as u64)
                };
                *v.data.cast::<f64>() = f;
            }
            SVEC_BOOL => *v.data.cast::<u8>() = u8::from(d != 0),
            SVEC_STRVIEW => {
                let mut len = 0u32;
                let p = crate::f2::scope::exec::run::pg_leaf::sift_f2e_pg_varlena_bytes(
                    d as *const core::ffi::c_char,
                    &mut len,
                );

                *v.data.cast::<CSiftStrView>() = strview_from_bytes(p.cast(), len);
            }
            _ => *v.data.cast::<Datum>() = d,
        }
        *v.valid |= 1;
    }
}

unsafe fn put_dim_val(
    sc: *const sift_abi::HostScope,
    dim: i32,
    gkey: i64,
    v: &mut CSiftVec,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let sv = unsafe { scope_view(sc) };
    let kind = unsafe { (*sv.meta).dim_desc[dim as usize].kind };
    if kind == SIFT_SDIM_DICT {
        if gkey == SIFT_SCOPE_DIM_DICT_NULL {
            return Ok(());
        }
        if let Some(td) = unsafe { scope_dict_text(sv.meta, gkey as u32, err)? } {
            put_datum_vec(v, TEXTOID, td);
        }
    } else if gkey != SIFT_SCOPE_DIM_NULL {
        put_int_vec(v, gkey);
    }
    Ok(())
}

enum StarPayVal {
    Null,
    Str(CSiftStrView),
    Bits(u64),
}

unsafe fn star_gather_one(rdim: *const CSiftStarDim, pay_idx: i32, dr: u32) -> StarPayVal {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut nn = [0u64; SIFT_VEC_WORDS];
        let is_str = (*rdim).shape.pcls[pay_idx as usize] == SSC_STR;
        let mut sv = CSiftStrView::empty();
        let mut val = 0u64;
        if is_str {
            crate::host::sift_star_gather_str(rdim, pay_idx, &dr, 1, &raw mut sv, nn.as_mut_ptr());
        } else {
            crate::host::sift_star_gather_bits(
                rdim,
                pay_idx,
                &dr,
                1,
                &raw mut val,
                nn.as_mut_ptr(),
            );
        }
        if (nn[0] & 1) == 0 {
            StarPayVal::Null
        } else if is_str {
            StarPayVal::Str(sv)
        } else {
            StarPayVal::Bits(val)
        }
    }
}

unsafe fn put_rdim_payload_vec(rdim: *const CSiftStarDim, dr: u32, pay_idx: i32, v: &mut CSiftVec) {
    match unsafe { star_gather_one(rdim, pay_idx, dr) } {
        StarPayVal::Null => {}
        StarPayVal::Str(sv) => unsafe {
            *v.data.cast::<CSiftStrView>() = sv;
            *v.valid |= 1;
        },
        StarPayVal::Bits(val) => {
            match v.r#type {
                SVEC_I32 => unsafe { *v.data.cast::<i32>() = val as i32 },
                SVEC_BOOL => unsafe { *v.data.cast::<u8>() = u8::from(val != 0) },
                SVEC_F64 => unsafe { *v.data.cast::<f64>() = f64::from_bits(val) },
                _ => unsafe { *v.data.cast::<i64>() = val as i64 },
            }
            unsafe { *v.valid |= 1 };
        }
    }
}

unsafe fn build_probe_slot(
    tp: &TwoScopePlan,
    sc: *const sift_abi::HostScope,
    g: &TwoEmitGroupC,
    slot: *mut sift_abi::HostSlot,
    arm_desc: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let old = unsafe { switch_cx(cx) };
    let res = (|| -> Result<(), SiftStatus> {
        let ext = unsafe { &*tp.ext };
        let sv = unsafe { scope_view(sc) };
        unsafe { two_slot_op(slot, -1, 0, 0, err)? };
        for s in 0..(ext.n_spine_keys.max(0) as usize) {
            let kp = &ext.spine_keys[s];
            let att = i32::from(kp.attno);
            if att < 1 {
                continue;
            }
            let typid = unsafe { plan_arm_att_typid(arm_desc, att, err)? };
            let mut set_val: Option<Datum> = None;
            if kp.kind == STWO_KEY_CONST {
                let (_, c_type, c_val, c_null) =
                    unsafe { two_const_unpack(ext.consts[kp.idx as usize], err)? };
                if !c_null {
                    let (_, _, len, byval, _) = unsafe { type_ops(c_type, err)? };
                    set_val = Some(unsafe { datum_copy(c_val, byval, len, err)?.0 });
                }
            } else if kp.kind == STWO_KEY_RDIM_PAY {
                match unsafe { star_gather_one(tp.rdim, kp.idx, g.period_row + 1) } {
                    StarPayVal::Null => {}
                    StarPayVal::Str(sv_str) => {
                        let bs = unsafe { sv_str.as_bytes() };
                        set_val = Some(unsafe {
                            cstring_to_text(bs.as_ptr().cast(), bs.len() as i32, err)?
                        });
                    }
                    StarPayVal::Bits(val) => set_val = Some(int_key_datum(typid, val as i64)),
                }
            } else if kp.kind == STWO_KEY_MONTH {
                set_val = Some((month_first_day(g.month_bucket) as u32) as Datum);
            } else if kp.kind == STWO_KEY_ATTR {
                let gv = g.dim_keys[tp.skbind[s].dim as usize];
                if tp.skbind[s].is_str && gv != SIFT_SCOPE_DIM_DICT_NULL {
                    set_val = unsafe { scope_dict_text(sv.meta, gv as u32, err)? };
                } else if !tp.skbind[s].is_str && gv != SIFT_SCOPE_DIM_NULL {
                    set_val = Some(int_key_datum(typid, gv));
                }
            }
            if let Some(d) = set_val {
                unsafe { two_slot_op(slot, att - 1, 0, d as i64, err)? };
            }
        }
        unsafe { two_slot_op(slot, 0, 1, 0, err) }
    })();
    unsafe { switch_cx(old.cast()) };
    res
}

#[allow(clippy::too_many_arguments)]
unsafe fn emit_one_target(
    tp: &TwoScopePlan,
    sc: *const sift_abi::HostScope,
    outer_group: *mut c_void,
    g: &TwoEmitGroupC,
    ids: &[i64],
    kv_buf: &mut [CSiftVec],
    keyvec: &mut [*mut CSiftVec],
    spine_expr: &[*mut c_void],
    sp: *mut c_void,
    spine_cx: *mut sift_abi::HostMemCtx,
    dv: &mut CSiftVec,
    argvec: &mut [*mut CSiftVec],
    acc: &[AggAccC],
    batch_cx: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        f2s_pg_phase_visit(PV_TWO_TARGET);
        let (outer, ext) = (&*tp.outer_spec, &*tp.ext);
        let nkeys = outer.nkeys.max(0) as usize;
        let old = switch_cx(batch_cx);
        let fill_res = (|| -> Result<(), SiftStatus> {
            for i in 0..nkeys {
                let kp = &ext.keys[i];
                let ktype = (*outer.key.add(i)).typid;
                *kv_buf[i].valid = 0;
                kv_buf[i].len = 1;
                if kp.kind == STWO_KEY_SPINE && !sp.is_null() {
                    crate::check_status(f2s_pg_two_op(
                        19,
                        spine_cx.cast(),
                        sp,
                        spine_expr[i],
                        (&raw mut kv_buf[i]).cast(),
                        ktype as i32,
                        0,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    ))?;
                } else if kp.kind == STWO_KEY_CONST {
                    let (_, _, c_val, c_null) = two_const_unpack(ext.consts[kp.idx as usize], err)?;
                    if !c_null {
                        put_datum_vec(&mut kv_buf[i], ktype, c_val);
                    }
                } else if kp.kind == STWO_KEY_RDIM_PAY {
                    put_rdim_payload_vec(tp.rdim, g.period_row + 1, kp.idx, &mut kv_buf[i]);
                } else if kp.kind == STWO_KEY_MONTH {
                    *kv_buf[i].data.cast::<i32>() = month_first_day(g.month_bucket);
                    *kv_buf[i].valid = 1;
                } else if kp.kind == STWO_KEY_ATTR {
                    let d = tp.kbind[i].dim;
                    put_dim_val(sc, d, g.dim_keys[d as usize], &mut kv_buf[i], err)?;
                }
            }
            Ok(())
        })();
        switch_cx(old.cast());
        fill_res?;

        let mut bs: CSiftBatchSel = core::mem::zeroed();
        bs.n_raw = 1;
        bs.n_active = 1;
        bs.all_active = true;
        bs.mask[0] = 1;
        let upd_res = if g.neids == 0 {
            let st = f2s_pg_two_op(
                17,
                outer_group,
                (&raw mut bs).cast(),
                keyvec.as_mut_ptr().cast(),
                acc.as_ptr().cast_mut().cast(),
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if st != SiftStatus::Ok {
                Err(st)
            } else {
                Ok(())
            }
        } else {
            let mut r = Ok(());
            for j in 0..(outer.naggs.max(0) as usize) {
                if !tp.aplan[j].is_dist_ent {
                    continue;
                }
                let bn = g.neids as usize;
                let mut dbs: CSiftBatchSel = core::mem::zeroed();
                dbs.n_raw = bn as u16;
                dbs.n_active = bn as u16;
                dbs.all_active = true;
                let nwords = bn.div_ceil(64);
                for w in 0..nwords {
                    dbs.mask[w] = if w + 1 < nwords || (bn & 63) == 0 {
                        !0u64
                    } else {
                        (1u64 << (bn & 63)) - 1
                    };
                }
                let arg_typid = (*outer.agg.add(j)).arg.typid;
                dv.r#type = if agg_class_of_oid(arg_typid) == SAGG_C_I32 {
                    SVEC_I32
                } else {
                    SVEC_I64
                };
                argvec[j] = dv as *mut CSiftVec;
                for i in 0..nkeys {
                    kv_buf[i].len = bn as u16;
                    sift_rs_two_scope_replicate_key_row0(&mut kv_buf[i], bn as u32);
                }
                dv.len = bn as u16;
                for (idx, &id) in ids.iter().enumerate().take(bn) {
                    if dv.r#type == SVEC_I32 {
                        *dv.data.cast::<i32>().add(idx) = id as i32;
                    } else {
                        *dv.data.cast::<i64>().add(idx) = id;
                    }
                }
                let st = f2s_pg_two_op(
                    18,
                    outer_group,
                    (&raw mut dbs).cast(),
                    keyvec.as_mut_ptr().cast(),
                    argvec.as_mut_ptr().cast(),
                    j as i32,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                );
                argvec[j] = ptr::null_mut();
                if st != SiftStatus::Ok {
                    r = Err(st);
                    break;
                }
            }
            r
        };
        pg_mcxt_reset(batch_cx);
        if !spine_cx.is_null() {
            let _ = two_ecxt_op(spine_cx.cast(), 4, err);
        }
        upd_res
    }
}

pub unsafe fn two_scope_emit_groups(
    tp: &mut TwoScopePlan,
    sc: *const sift_abi::HostScope,
    outer_group: *mut c_void,
    spine_hash: *mut c_void,
    arm_desc: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        f2s_pg_phase_visit(PV_TWO_EMIT);
        tp.stage.rewind(err)?;
        let (outer, ext) = (&*tp.outer_spec, &*tp.ext);
        let nkeys = outer.nkeys.max(0) as usize;
        let naggs = outer.naggs.max(0) as usize;
        let mut acc_plans = Vec::with_capacity(naggs);
        for j in 0..naggs {
            acc_plans.push(TwoScopeAccPlanC {
                agg_src: ext.base.agg[j].src,
                agg_kind: (*outer.agg.add(j)).kind,
                bin_mask: tp.aplan[j].bin_mask,
                enum_idx: tp.aplan[j].enum_idx,
            });
        }
        let mut acc = vec![AggAccC::default(); naggs.max(1)];
        let mut kv_buf: Vec<CSiftVec> = vec![core::mem::zeroed(); nkeys.max(1)];
        let mut spine_expr: Vec<*mut c_void> = vec![ptr::null_mut(); nkeys.max(1)];
        let elem_sz = size_of::<CSiftStrView>().max(size_of::<i64>());
        for i in 0..nkeys {
            let k_oid = (*outer.key.add(i)).typid;
            let typid = two_base_type(k_oid, err)?;
            let vt = if ext.keys[i].kind == STWO_KEY_MONTH {
                SVEC_I32
            } else if ext.keys[i].kind == STWO_KEY_RDIM_PAY {
                crate::host::sift_agg_preagg_star_vec_type(tp.rdim, ext.keys[i].idx)
            } else {
                vec_type_of(typid)
            };
            let (typlen, typbyval) = if vt == SVEC_DATUM {
                let (_, _, l, bv, _) = type_ops(typid, err)?;
                (l, bv)
            } else {
                (0, false)
            };
            kv_buf[i] = CSiftVec {
                data: pg_alloc_aligned(
                    SIFT_VEC_LEN * elem_sz + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    false,
                    err,
                )?
                .cast(),
                valid: pg_alloc((SIFT_VEC_WORDS + 1) * size_of::<u64>(), true, err)?.cast(),
                sel: ptr::null_mut(),
                len: 0,
                all_valid: false,
                dense: true,
                r#type: vt,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: if vt == SVEC_DATUM { typid } else { 0 },
                typlen,
                typbyval: vt == SVEC_DATUM && typbyval,
            };
            if ext.keys[i].kind == STWO_KEY_SPINE && !spine_hash.is_null() {
                let ex_node = list_nth(ext.outer_inputs, ext.keys[i].idx);
                spine_expr[i] = init_expr(ptr::null_mut(), ex_node, err)?.0;
            }
        }
        let mut keyvec: Vec<*mut CSiftVec> =
            (0..nkeys.max(1)).map(|i| (&raw mut kv_buf[i])).collect();
        let mut dv: CSiftVec = core::mem::zeroed();
        let mut argvec: Vec<*mut CSiftVec> = Vec::new();
        if tp.need_dist_ent {
            dv.data = pg_alloc_aligned(
                SIFT_VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
                err,
            )?
            .cast();
            dv.all_valid = true;
            dv.dense = true;
            argvec.resize(spec_nvec(outer).max(1), ptr::null_mut());
        }
        let mut probe_slot = ptr::null_mut();
        let mut spine_cx = ptr::null_mut();
        if !spine_hash.is_null() {
            probe_slot = two_ecxt_op(arm_desc, 0, err)?;
            spine_cx = match two_ecxt_op(ptr::null_mut(), 1, err) {
                Ok(c) => c,
                Err(st) => {
                    let _ = two_ecxt_op(probe_slot, 2, err);
                    return Err(st);
                }
            };
        }
        let batch_cx = match pg_mcxt_create(ptr::null_mut(), c"sift two scope emit".as_ptr(), err) {
            Ok(cx) => cx,
            Err(st) => {
                if !probe_slot.is_null() {
                    let _ = two_ecxt_op(probe_slot, 2, err);
                }
                if !spine_cx.is_null() {
                    let _ = two_ecxt_op(spine_cx, 3, err);
                }
                return Err(st);
            }
        };

        let keys_sz = offset_of!(TwoEmitGroupC, cnt);
        let grp_sz = size_of::<TwoEmitGroupC>();
        let mut left = tp.stage.len();
        let mut ids = if tp.need_dist_ent {
            vec![0i64; SIFT_VEC_LEN]
        } else {
            Vec::new()
        };
        let mut ret_st = SiftStatus::Ok;
        while left > 0 {
            if let Err(s) = check_interrupts(err) {
                ret_st = s;
                break;
            }
            let mut g: TwoEmitGroupC = core::mem::zeroed();
            let g_bytes = core::slice::from_raw_parts_mut((&raw mut g).cast::<u8>(), grp_sz);
            if let Err(s) = tp.stage.read_exact(&mut g_bytes[..keys_sz], err) {
                ret_st = s;
                break;
            }
            left -= keys_sz as u64;
            if g.neids == 0 {
                if let Err(s) = tp.stage.read_exact(&mut g_bytes[keys_sz..], err) {
                    ret_st = s;
                    break;
                }
                left -= (grp_sz - keys_sz) as u64;
                let mut enum_sums = [0i128; SIFT_SCOPE_LIST_ENUM_MAX];
                for (e, dst) in enum_sums.iter_mut().enumerate() {
                    *dst = ci128_to_i128(g.enum_leaf[e].sum);
                }
                for j in 0..naggs {
                    acc[j] = build_one_group_acc(
                        acc_plans[j],
                        g.cnt,
                        g.avg_leaf.sum_f,
                        ci128_to_i128(g.cnt_leaf.sum),
                        &enum_sums,
                        &g.avg_bins.bin_n,
                        g.min_bits,
                        g.max_bits,
                    );
                }
            } else {
                let nbytes = (g.neids as usize) * size_of::<i64>();
                let id_bytes =
                    core::slice::from_raw_parts_mut(ids.as_mut_ptr().cast::<u8>(), nbytes);
                if let Err(s) = tp.stage.read_exact(id_bytes, err) {
                    ret_st = s;
                    break;
                }
                left -= nbytes as u64;
            }
            if !spine_hash.is_null() {
                if let Err(s) =
                    build_probe_slot(tp, sc, &g, probe_slot.cast(), arm_desc, batch_cx, err)
                {
                    ret_st = s;
                    break;
                }
                let st = f2s_pg_two_op(
                    16,
                    spine_hash,
                    probe_slot,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                );
                if st != SiftStatus::Ok {
                    ret_st = st;
                    break;
                }
                loop {
                    let sp = match two_spine_next(spine_hash, err) {
                        Ok(p) => p,
                        Err(st) => {
                            ret_st = st;
                            break;
                        }
                    };
                    if sp.is_null() {
                        break;
                    }
                    if let Err(s) = emit_one_target(
                        tp,
                        sc,
                        outer_group,
                        &g,
                        &ids,
                        &mut kv_buf,
                        &mut keyvec,
                        &spine_expr,
                        sp,
                        spine_cx.cast(),
                        &mut dv,
                        &mut argvec,
                        &acc,
                        batch_cx,
                        err,
                    ) {
                        ret_st = s;
                        break;
                    }
                }
                if ret_st != SiftStatus::Ok {
                    break;
                }
            } else if let Err(s) = emit_one_target(
                tp,
                sc,
                outer_group,
                &g,
                &ids,
                &mut kv_buf,
                &mut keyvec,
                &spine_expr,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dv,
                &mut argvec,
                &acc,
                batch_cx,
                err,
            ) {
                ret_st = s;
                break;
            }
        }
        if !probe_slot.is_null() {
            let _ = two_ecxt_op(probe_slot, 2, err);
        }
        if !spine_cx.is_null() {
            let _ = two_ecxt_op(spine_cx, 3, err);
        }
        pg_mcxt_delete(batch_cx);
        let _ = SAGG_COUNT_STAR;
        let _ = (SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I64, SAGG_C_TEXT);
        if ret_st != SiftStatus::Ok {
            Err(ret_st)
        } else {
            Ok(())
        }
    }
}
