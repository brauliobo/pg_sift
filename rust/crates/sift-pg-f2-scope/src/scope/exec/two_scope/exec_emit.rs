use super::exec_plan::{
    STWO_KEY_ATTR, STWO_KEY_CONST, STWO_KEY_MONTH, STWO_KEY_RDIM_PAY, STWO_KEY_SPINE, TwoScopePlan,
};
use super::{TwoEmitGroupC, ci128_to_i128, sift_rs_two_scope_replicate_key_row0};
use crate::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::f2::scope::common::{
    Datum, Oid, SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_NULL, SIFT_SDIM_DICT, check_interrupts_rs,
};
use crate::f2::scope::exec::run::core::int_key_datum;
use crate::f2::scope::exec::run::pg::{
    PV_TWO_EMIT, PV_TWO_TARGET, cstring_to_text, datum_copy, drop_tuple_slot, f2s_pg_phase_visit,
    fold_distinct_batch, fold_group_batch, free_expression_context, init_expr, list_nth,
    make_expression_context, make_tuple_slot, pg_alloc, pg_alloc_aligned, pg_mcxt_create,
    pg_mcxt_delete, pg_mcxt_reset, plan_arm_att_typid, reset_expression_context, scope_dict_text,
    spine_key_value, spine_next_group, two_base_type, two_const_unpack, two_slot_op,
    two_spine_next, type_ops,
};
use crate::host::agg_class_of_oid;
use crate::shared::{
    CSiftAggSpec, CSiftBatchSel, CSiftStarDim, CSiftStrView, CSiftStrViewTail, CSiftVec,
};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_VEC_LEN,
    SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, USECS_PER_DAY,
};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::{
    AggAccC, BuildOneGroupAccArgs, SIFT_SCOPE_LIST_ENUM_MAX, TwoScopeAccPlanC, build_one_group_acc,
};
use sift_f2_cube::shape::scope_month_first;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::SSC_STR;
use sift_pg_base::zero::FromZeros;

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
    pub unsafe fn write_bytes(&mut self, data: &[u8]) -> Result<(), SiftError> {
        if self.file.is_null() && self.mem.len() + data.len() <= self.budget {
            self.mem.extend_from_slice(data);
            self.total_len += data.len() as u64;
            return Ok(());
        }
        if self.file.is_null() {
            let mut f = ptr::null_mut();
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.owner.cast()) };
            let res = crate::call_host_ptr(|err| {
                let st = unsafe { crate::c::sift_host_buffile_create_temp(false, &mut f, err) };
                if st != SiftStatus::Ok {
                    st
                } else if f.is_null() {
                    SiftStatus::ErrHostPropagate
                } else {
                    SiftStatus::Ok
                }
            });
            drop(_mcxt);
            res?;
            self.file = f;
            if !self.mem.is_empty() {
                crate::call_host_ptr(|err| unsafe {
                    crate::c::sift_host_buffile_write(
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
        crate::call_host_ptr(|err| unsafe {
            crate::c::sift_host_buffile_write(self.file, data.as_ptr(), data.len(), err)
        })?;
        self.total_len += data.len() as u64;
        Ok(())
    }
    pub unsafe fn rewind(&mut self) -> Result<(), SiftError> {
        self.read_pos = 0;
        if !self.file.is_null() {
            crate::call_host_ptr(|err| unsafe {
                crate::c::sift_host_buffile_seek(self.file, 0, 0, 0, err)
            })?;
        }
        Ok(())
    }
    pub unsafe fn read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        if self.file.is_null() {
            dst.copy_from_slice(&self.mem[self.read_pos..self.read_pos + dst.len()]);
            self.read_pos += dst.len();
            return Ok(());
        }
        crate::call_host_ptr(|err| unsafe {
            crate::c::sift_host_buffile_read_exact(self.file, dst.as_mut_ptr(), dst.len(), err)
        })
    }
    pub unsafe fn close(&mut self) {
        if !self.file.is_null() {
            unsafe { crate::c::sift_host_buffile_close(self.file) };
            self.file = ptr::null_mut();
        }
        self.mem.clear();
    }
}

impl Drop for TwoSpoolBuf {
    fn drop(&mut self) {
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
    unsafe {
        match v.r#type {
            SVEC_I32 => v.data.cast::<i32>().write_unaligned(val as i32),
            SVEC_BOOL => *v.data.cast::<u8>() = u8::from(val != 0),
            _ => v.data.cast::<i64>().write_unaligned(val),
        }
        *v.valid |= 1;
    }
}

#[inline]
fn put_datum_vec(v: &mut CSiftVec, typid: Oid, d: Datum) {
    unsafe {
        match v.r#type {
            SVEC_I32 => {
                let x = if typid == INT2OID {
                    i32::from(d as i16)
                } else {
                    d as i32
                };
                v.data.cast::<i32>().write_unaligned(x);
            }
            SVEC_I64 => v.data.cast::<i64>().write_unaligned(d as i64),
            SVEC_F64 => {
                let f = if typid == FLOAT4OID {
                    f64::from(f32::from_bits(d as u32))
                } else {
                    f64::from_bits(d as u64)
                };
                v.data.cast::<f64>().write_unaligned(f);
            }
            SVEC_BOOL => *v.data.cast::<u8>() = u8::from(d != 0),
            SVEC_STRVIEW => {
                let mut len = 0u32;
                let p = crate::f2::scope::exec::run::pg::sift_f2e_pg_varlena_bytes(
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
) -> Result<(), SiftError> {
    unsafe {
        let sv = crate::scope::exec::views::ScopeViewBorrowed::from_scope(sc);
        let Some(meta) = sv.meta else {
            return Ok(());
        };
        let kind = meta.dim_desc[dim as usize].kind;
        if kind == SIFT_SDIM_DICT {
            if gkey == SIFT_SCOPE_DIM_DICT_NULL {
                return Ok(());
            }
            if let Some(td) = scope_dict_text(sv.meta_ptr(), gkey as u32)? {
                put_datum_vec(v, TEXTOID, td);
            }
        } else if gkey != SIFT_SCOPE_DIM_NULL {
            put_int_vec(v, gkey);
        }
        Ok(())
    }
}

enum StarPayVal {
    Null,
    Str(CSiftStrView),
    Bits(u64),
}

unsafe fn star_gather_one(rdim: *const CSiftStarDim, pay_idx: i32, dr: u32) -> StarPayVal {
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
    unsafe {
        match star_gather_one(rdim, pay_idx, dr) {
            StarPayVal::Null => {}
            StarPayVal::Str(sv) => {
                *v.data.cast::<CSiftStrView>() = sv;
                *v.valid |= 1;
            }
            StarPayVal::Bits(val) => {
                match v.r#type {
                    SVEC_I32 => v.data.cast::<i32>().write_unaligned(val as i32),
                    SVEC_BOOL => *v.data.cast::<u8>() = u8::from(val != 0),
                    SVEC_F64 => v.data.cast::<f64>().write_unaligned(f64::from_bits(val)),
                    _ => v.data.cast::<i64>().write_unaligned(val as i64),
                }
                *v.valid |= 1;
            }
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
) -> Result<(), SiftError> {
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let res = (|| -> Result<(), SiftError> {
        let ext = unsafe { &*tp.ext };
        // SAFETY: `sc` is a valid `HostScope` for the duration of `build_probe_slot`.
        let sv = unsafe { crate::scope::exec::views::ScopeViewBorrowed::from_scope(sc) };
        unsafe { two_slot_op(slot, -1, 0, 0)? };
        for s in 0..(ext.n_spine_keys.max(0) as usize) {
            let kp = &ext.spine_keys[s];
            let att = i32::from(kp.attno);
            if att < 1 {
                continue;
            }
            let typid = unsafe { plan_arm_att_typid(arm_desc.cast(), att)? };
            let mut set_val: Option<Datum> = None;
            if kp.kind == STWO_KEY_CONST {
                let (_, c_type, c_val, c_null) =
                    unsafe { two_const_unpack((ext.consts[kp.idx as usize]).cast())? };
                if !c_null {
                    let (_, _, len, byval, _) = unsafe { type_ops(c_type)? };
                    set_val = Some(unsafe { datum_copy(c_val, byval, len)?.0 });
                }
            } else if kp.kind == STWO_KEY_RDIM_PAY {
                match unsafe { star_gather_one(tp.rdim, kp.idx, g.period_row + 1) } {
                    StarPayVal::Null => {}
                    StarPayVal::Str(sv_str) => {
                        let bs = unsafe { sv_str.as_bytes() };
                        set_val =
                            Some(unsafe { cstring_to_text(bs.as_ptr().cast(), bs.len() as i32)? });
                    }
                    StarPayVal::Bits(val) => set_val = Some(int_key_datum(typid, val as i64)),
                }
            } else if kp.kind == STWO_KEY_MONTH {
                set_val = Some((month_first_day(g.month_bucket) as u32) as Datum);
            } else if kp.kind == STWO_KEY_ATTR {
                let gv = g.dim_keys[tp.skbind[s].dim as usize];
                if tp.skbind[s].is_str && gv != SIFT_SCOPE_DIM_DICT_NULL {
                    // SAFETY: `sv.meta_ptr()` is valid for this scope.
                    set_val = unsafe { scope_dict_text(sv.meta_ptr(), gv as u32)? };
                } else if !tp.skbind[s].is_str && gv != SIFT_SCOPE_DIM_NULL {
                    set_val = Some(int_key_datum(typid, gv));
                }
            }
            if let Some(d) = set_val {
                unsafe { two_slot_op(slot, att - 1, 0, d as i64)? };
            }
        }
        unsafe { two_slot_op(slot, 0, 1, 0) }
    })();
    drop(_mcxt);
    res
}

unsafe fn emit_one_target(
    tp: &TwoScopePlan,
    sc: *const sift_abi::HostScope,
    outer_group: *mut c_void,
    g: &TwoEmitGroupC,
    ids: &[i64],
    kv_buf: &mut [CSiftVec],
    keyvec: &mut [*mut CSiftVec],
    spine_expr: &[*mut c_void],
    sp: *mut sift_abi::handles::SiftAggSpec,
    spine_cx: *mut sift_abi::HostMemCtx,
    dv: &mut CSiftVec,
    argvec: &mut [*mut CSiftVec],
    acc: &[AggAccC],
    batch_cx: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_TARGET);
        let (outer, ext) = (&*tp.outer_spec, &*tp.ext);
        let nkeys = outer.nkeys.max(0) as usize;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(batch_cx);
        let fill_res = (|| -> Result<(), SiftError> {
            for i in 0..nkeys {
                let kp = &ext.keys[i];
                let ktype = (*outer.key.add(i)).typid;
                *kv_buf[i].valid = 0;
                kv_buf[i].len = 1;
                if kp.kind == STWO_KEY_SPINE && !sp.is_null() {
                    spine_key_value(
                        spine_cx.cast(),
                        sp.cast(),
                        spine_expr[i].cast(),
                        (&raw mut kv_buf[i]).cast(),
                        ktype as i32,
                    )?;
                } else if kp.kind == STWO_KEY_CONST {
                    let (_, _, c_val, c_null) =
                        two_const_unpack((ext.consts[kp.idx as usize]).cast())?;
                    if !c_null {
                        put_datum_vec(&mut kv_buf[i], ktype, c_val);
                    }
                } else if kp.kind == STWO_KEY_RDIM_PAY {
                    put_rdim_payload_vec(tp.rdim, g.period_row + 1, kp.idx, &mut kv_buf[i]);
                } else if kp.kind == STWO_KEY_MONTH {
                    kv_buf[i]
                        .data
                        .cast::<i32>()
                        .write_unaligned(month_first_day(g.month_bucket));
                    *kv_buf[i].valid = 1;
                } else if kp.kind == STWO_KEY_ATTR {
                    let d = tp.kbind[i].dim;
                    put_dim_val(sc, d, g.dim_keys[d as usize], &mut kv_buf[i])?;
                }
            }
            Ok(())
        })();
        drop(_mcxt);
        fill_res?;
        let mut bs: CSiftBatchSel = FromZeros::new_zeroed();
        bs.n_raw = 1;
        bs.n_active = 1;
        bs.all_active = true;
        bs.mask[0] = 1;
        let upd_res = if g.neids == 0 {
            fold_group_batch(
                outer_group.cast(),
                (&raw mut bs).cast(),
                keyvec.as_mut_ptr().cast(),
                acc.as_ptr().cast_mut().cast(),
                0,
            )
        } else {
            let mut r = Ok(());
            for j in 0..(outer.naggs.max(0) as usize) {
                if !tp.aplan[j].is_dist_ent {
                    continue;
                }
                let bn = g.neids as usize;
                let mut dbs: CSiftBatchSel = FromZeros::new_zeroed();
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
                        dv.data.cast::<i32>().add(idx).write_unaligned(id as i32);
                    } else {
                        dv.data.cast::<i64>().add(idx).write_unaligned(id);
                    }
                }
                let res = fold_distinct_batch(
                    outer_group.cast(),
                    (&raw mut dbs).cast(),
                    keyvec.as_mut_ptr().cast(),
                    argvec.as_mut_ptr().cast(),
                    j as i32,
                );
                argvec[j] = ptr::null_mut();
                if let Err(e) = res {
                    r = Err(e);
                    break;
                }
            }
            r
        };
        pg_mcxt_reset(batch_cx);
        if !spine_cx.is_null() {
            let mut eb = SiftErrBuf::uninit_header();
            let _ = reset_expression_context(spine_cx.cast(), eb.as_mut_ptr());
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
) -> Result<(), SiftError> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_EMIT);
        tp.stage.rewind()?;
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
        let mut kv_buf: Vec<CSiftVec> = vec![FromZeros::new_zeroed(); nkeys.max(1)];
        let mut spine_expr: Vec<*mut c_void> = vec![ptr::null_mut(); nkeys.max(1)];
        let elem_sz = size_of::<CSiftStrView>().max(size_of::<i64>());
        for i in 0..nkeys {
            let k_oid = (*outer.key.add(i)).typid;
            let typid = two_base_type(k_oid)?;
            let vt = if ext.keys[i].kind == STWO_KEY_MONTH {
                SVEC_I32
            } else if ext.keys[i].kind == STWO_KEY_RDIM_PAY {
                crate::host::sift_agg_preagg_star_vec_type(tp.rdim, ext.keys[i].idx)
            } else {
                vec_type_of(typid)
            };
            let (typlen, typbyval) = if vt == SVEC_DATUM {
                let (_, _, l, bv, _) = type_ops(typid)?;
                (l, bv)
            } else {
                (0, false)
            };
            kv_buf[i] = CSiftVec {
                data: pg_alloc_aligned(
                    SIFT_VEC_LEN * elem_sz + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    false,
                )?
                .cast(),
                valid: pg_alloc((SIFT_VEC_WORDS + 1) * size_of::<u64>(), true)?.cast(),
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
                spine_expr[i] = init_expr(ptr::null_mut(), ex_node.cast())?.0;
            }
        }
        let mut keyvec: Vec<*mut CSiftVec> =
            (0..nkeys.max(1)).map(|i| &raw mut kv_buf[i]).collect();
        let mut dv = CSiftVec::default();
        let mut argvec: Vec<*mut CSiftVec> = Vec::new();
        if tp.need_dist_ent {
            dv.data = pg_alloc_aligned(
                SIFT_VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            )?
            .cast();
            dv.all_valid = true;
            dv.dense = true;
            argvec.resize(spec_nvec(outer).max(1), ptr::null_mut());
        }
        let mut probe_slot = ptr::null_mut();
        let mut spine_cx = ptr::null_mut();
        if !spine_hash.is_null() {
            make_tuple_slot(arm_desc.cast(), &mut probe_slot)?;
            if let Err(e) = make_expression_context(&mut spine_cx) {
                let _ = drop_tuple_slot(probe_slot);
                return Err(e);
            }
        }
        let batch_cx = match pg_mcxt_create(ptr::null_mut(), c"sift two scope emit".as_ptr()) {
            Ok(cx) => cx,
            Err(e) => {
                if !probe_slot.is_null() {
                    let _ = drop_tuple_slot(probe_slot);
                }
                if !spine_cx.is_null() {
                    let mut eb = SiftErrBuf::uninit_header();
                    let _ = free_expression_context(spine_cx, eb.as_mut_ptr());
                }
                return Err(e);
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
        let loop_res = (|| -> Result<(), SiftError> {
            while left > 0 {
                check_interrupts_rs()?;
                let mut g: TwoEmitGroupC = FromZeros::new_zeroed();
                let g_bytes = crate::guard::opt_slice_mut((&raw mut g).cast::<u8>(), grp_sz);
                tp.stage.read_exact(&mut g_bytes[..keys_sz])?;
                left -= keys_sz as u64;
                if g.neids == 0 {
                    tp.stage.read_exact(&mut g_bytes[keys_sz..])?;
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
                            BuildOneGroupAccArgs {
                                min_bits: g.min_bits,
                                max_bits: g.max_bits,
                            },
                        );
                    }
                } else {
                    let nbytes = (g.neids as usize) * size_of::<i64>();
                    let id_bytes =
                        crate::guard::opt_slice_mut(ids.as_mut_ptr().cast::<u8>(), nbytes);
                    tp.stage.read_exact(id_bytes)?;
                    left -= nbytes as u64;
                }
                if !spine_hash.is_null() {
                    build_probe_slot(tp, sc, &g, probe_slot.cast(), arm_desc, batch_cx)?;
                    spine_next_group(spine_hash.cast(), probe_slot, 0, ptr::null_mut())?;
                    loop {
                        let sp = two_spine_next(spine_hash.cast())?;
                        if sp.is_null() {
                            break;
                        }
                        emit_one_target(
                            tp,
                            sc,
                            outer_group,
                            &g,
                            &ids,
                            &mut kv_buf,
                            &mut keyvec,
                            &spine_expr,
                            sp.cast(),
                            spine_cx.cast(),
                            &mut dv,
                            &mut argvec,
                            &acc,
                            batch_cx,
                        )?;
                    }
                } else {
                    emit_one_target(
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
                    )?;
                }
            }
            Ok(())
        })();
        if !probe_slot.is_null() {
            let _ = drop_tuple_slot(probe_slot);
        }
        if !spine_cx.is_null() {
            let mut eb = SiftErrBuf::uninit_header();
            let _ = free_expression_context(spine_cx, eb.as_mut_ptr());
        }
        pg_mcxt_delete(batch_cx);
        let _ = SAGG_COUNT_STAR;
        let _ = (SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I64, SAGG_C_TEXT);
        loop_res
    }
}
