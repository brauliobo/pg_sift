use crate::abi::vec::{CSiftBatchSel, CSiftStrView};
use crate::common::{make_strview, set_err};
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_int, c_void};
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest::emit::{
    ArithErr, ChunkStep, EvalArithPairsArgs, UNNEST_GATHER_NONE, UNNEST_VEC_DATUM,
    UNNEST_VEC_STRVIEW, UnnestPairBuf, drive_unnest_chunk, eval_arith_pairs,
    unnest_count_keep_bits, unnest_derive_clear, unnest_prep_cells_sel, unnest_propagate_derive_on,
    unnest_slot_holds, unnest_slot_raising,
};
use sift_vec::VEC_WORDS;
#[derive(Debug)]
pub struct SiftRsUnEmitArithPairsArgs<'a0, 'a1, 'a2, 'a3> {
    pub m: u32,
    pub obs_mask: *const u64,
    pub cval: &'a0 [i64],
    pub kconst: f64,
    pub nin: c_int,
    pub in_vecs: &'a1 [*const CSiftVec],
    pub in_f64: &'a2 [bool],
    pub out_data: *mut f64,
    pub out_valid: *mut u64,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_emit_arith_pairs(
    SiftRsUnEmitArithPairsArgs {
        m,
        obs_mask,
        cval,
        kconst,
        nin,
        in_vecs,
        in_f64,
        out_data,
        out_valid,
        err,
    }: SiftRsUnEmitArithPairsArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    let m_u = m as usize;
    let nin_u = nin.max(0) as usize;
    let (obs_s, cval_s, f64_s, all_v, valid_s, f64_d, i64_d, out_d, out_v) = unsafe {
        let words = m_u.div_ceil(64);
        let obs_s = slice::from_raw_parts(obs_mask, words);
        let cval_s = cval;
        let f64_s = in_f64;
        let vecs = in_vecs;
        let mut all_v = [false; 16];
        let mut valid_s: [Option<&[u64]>; 16] = [None; 16];
        let mut f64_d: [Option<&[f64]>; 16] = [None; 16];
        let mut i64_d: [Option<&[i64]>; 16] = [None; 16];
        for c in 0..nin_u {
            let v = &*vecs[c];
            all_v[c] = v.all_valid;
            if !v.all_valid && !v.valid.is_null() {
                valid_s[c] = Some(slice::from_raw_parts(v.valid, words));
            }
            if f64_s[c] {
                f64_d[c] = Some(slice::from_raw_parts(v.data.cast::<f64>(), m_u));
            } else {
                i64_d[c] = Some(slice::from_raw_parts(v.data.cast::<i64>(), m_u));
            }
        }
        (
            obs_s,
            cval_s,
            f64_s,
            all_v,
            valid_s,
            f64_d,
            i64_d,
            slice::from_raw_parts_mut(out_data, m_u),
            slice::from_raw_parts_mut(out_valid, VEC_WORDS),
        )
    };
    match eval_arith_pairs(EvalArithPairsArgs {
        m: m_u,
        obs_mask: obs_s,
        cval: cval_s,
        kconst,
        in_f64: f64_s,
        in_all_valid: &all_v[..nin_u],
        in_valid: &valid_s[..nin_u],
        in_f64_data: &f64_d[..nin_u],
        in_i64_data: &i64_d[..nin_u],
        out_data: out_d,
        out_valid: out_v,
    }) {
        Ok(()) => SiftStatus::Ok,
        Err(ArithErr::Overflow) => {
            set_err(err, SiftStatus::ErrRange, "value out of range: overflow");
            SiftStatus::ErrRange
        }
        Err(ArithErr::Underflow) => {
            set_err(err, SiftStatus::ErrRange, "value out of range: underflow");
            SiftStatus::ErrRange
        }
    }
}
#[derive(Debug)]
pub struct SiftRsUnSlotRaisingArgs {
    pub ncols: c_int,
    pub nel: c_int,
    pub nderive: c_int,
    pub late_elem_mask: u64,
    pub has_late_elem: bool,
    pub nin: *const c_int,
    pub ins: *const *const c_int,
    pub read_ptrs: *const *const c_void,
    pub slot: c_int,
}
pub unsafe fn sift_rs_un_slot_raising(
    SiftRsUnSlotRaisingArgs {
        ncols,
        nel,
        nderive,
        late_elem_mask,
        has_late_elem,
        nin,
        ins,
        read_ptrs,
        slot,
    }: SiftRsUnSlotRaisingArgs,
) -> c_int {
    let nc = ncols.max(0) as usize;
    let nd = nderive.max(0) as usize;
    let mut read_err = [false; 129];
    let mut d_ins: [&[i32]; 64] = [&[]; 64];
    unsafe {
        if !read_ptrs.is_null() {
            let rps = slice::from_raw_parts(read_ptrs, (nc + 1).min(read_err.len()));
            for (dst, &p) in read_err.iter_mut().zip(rps.iter()) {
                *dst = !p.is_null();
            }
        }
        if nd > 0 && !nin.is_null() && !ins.is_null() {
            let nins = slice::from_raw_parts(nin, nd);
            let inps = slice::from_raw_parts(ins, nd);
            for k in 0..nd {
                let len = nins[k].max(0) as usize;
                if len > 0 && !inps[k].is_null() {
                    d_ins[k] = slice::from_raw_parts(inps[k], len);
                }
            }
        }
    }
    unnest_slot_raising(
        nc,
        nel.max(0) as usize,
        late_elem_mask,
        has_late_elem,
        &d_ins[..nd],
        &read_err[..nc + 1],
        slot,
    )
}
pub fn sift_rs_un_slot_holds(
    ncols: c_int,
    nel: c_int,
    late_elem_mask: u64,
    on: &[bool],
    slot: c_int,
    below: c_int,
) -> bool {
    let on_s = on;
    unnest_slot_holds(
        ncols.max(0) as usize,
        nel.max(0) as usize,
        late_elem_mask,
        on_s,
        slot,
        below,
    )
}
#[derive(Debug)]
pub struct SiftRsUnDeriveClearArgs<'a0, 'a1, 'a2> {
    pub ncols: c_int,
    pub nel: c_int,
    pub nderive: c_int,
    pub late_elem_mask: u64,
    pub has_late_elem: bool,
    pub nin: &'a0 [c_int],
    pub ins: &'a1 [*const c_int],
    pub read_ptrs: *const *const c_void,
    pub on: &'a2 mut [bool],
}
pub unsafe fn sift_rs_un_derive_clear(
    SiftRsUnDeriveClearArgs {
        ncols,
        nel,
        nderive,
        late_elem_mask,
        has_late_elem,
        nin,
        ins,
        read_ptrs,
        on,
    }: SiftRsUnDeriveClearArgs<'_, '_, '_>,
) {
    let nc = ncols.max(0) as usize;
    let nd = nderive.max(0) as usize;
    if nd == 0 || on.is_empty() {
        return;
    }
    let mut read_err = [false; 129];
    let mut d_ins: [&[i32]; 64] = [&[]; 64];
    let on_s = unsafe {
        if !read_ptrs.is_null() {
            let rps = slice::from_raw_parts(read_ptrs, (nc + 1).min(read_err.len()));
            for (dst, &p) in read_err.iter_mut().zip(rps.iter()) {
                *dst = !p.is_null();
            }
        }
        derive_inputs(&nin[..nd], ins, &mut d_ins);
        on
    };
    unnest_derive_clear(
        nc,
        nel.max(0) as usize,
        late_elem_mask,
        has_late_elem,
        &d_ins[..nd],
        &read_err[..nc + 1],
        on_s,
    );
}
unsafe fn derive_inputs(nin: &[c_int], ins: &[*const c_int], out: &mut [&[i32]; 64]) {
    for ((dst, &len), &cols) in out.iter_mut().zip(nin).zip(ins) {
        *dst = unsafe { sift_pg_base::guard::opt_slice(cols, len.max(0) as usize) };
    }
}
pub unsafe fn sift_rs_un_propagate_derive_on(
    ncols: c_int,
    nel: c_int,
    nderive: c_int,
    nin: &[c_int],
    ins: &[*const c_int],
    on: &mut [bool],
) {
    let nd = nderive.max(0) as usize;
    if nd == 0 || on.is_empty() {
        return;
    }
    let mut d_ins: [&[i32]; 64] = [&[]; 64];
    let on_s = unsafe {
        derive_inputs(&nin[..nd], ins, &mut d_ins);
        on
    };
    unnest_propagate_derive_on(
        ncols.max(0) as usize,
        nel.max(0) as usize,
        &d_ins[..nd],
        on_s,
    );
}
pub unsafe fn sift_rs_un_prep_cells_sel(
    m: u32,
    keep: *const u64,
    eidx: *mut u32,
    bs: *mut CSiftBatchSel,
) {
    let m_u = m as usize;
    let words = m_u.div_ceil(64);
    let (keep_s, eidx_s, bs_ref) = unsafe {
        (
            if words == 0 {
                &[]
            } else {
                slice::from_raw_parts(keep, words)
            },
            if m_u == 0 {
                &mut []
            } else {
                slice::from_raw_parts_mut(eidx, m_u)
            },
            &mut *bs,
        )
    };
    let n_active = unnest_prep_cells_sel(m_u, keep_s, eidx_s, &mut bs_ref.mask);
    bs_ref.n_raw = m as u16;
    bs_ref.n_active = n_active;
    bs_ref.all_active = usize::from(n_active) == m_u;
    bs_ref.has_sel = false;
}
type FlushPairsFn = unsafe fn(*mut c_void, u32, *mut SiftErrBuf) -> SiftStatus;
type LatePairFn = unsafe fn(*mut c_void, u32, *mut SiftErrBuf) -> SiftStatus;
#[derive(Debug)]
pub struct SiftRsUnEmitChunkArgs<'a0, 'a1> {
    pub nel: u32,
    pub row: u32,
    pub batch_cap: u32,
    pub keep: *const u64,
    pub late: *const *const c_void,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub ctx: *mut c_void,
    pub flush_fn: FlushPairsFn,
    pub late_fn: LatePairFn,
    pub count_out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_emit_chunk(
    SiftRsUnEmitChunkArgs {
        nel,
        row,
        batch_cap,
        keep,
        late,
        pidx,
        eidx,
        ctx,
        flush_fn,
        late_fn,
        count_out,
        err,
    }: SiftRsUnEmitChunkArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (nel_u, cap_u) = (nel as usize, batch_cap as usize);
        let words = nel_u.div_ceil(64);
        let (keep_s, late_flags, pidx_s, eidx_s) = {
            let keep_s = (!keep.is_null() && words > 0).then(|| slice::from_raw_parts(keep, words));
            let late_flags: Option<Vec<bool>> = if !late.is_null() && nel_u > 0 {
                Some(
                    slice::from_raw_parts(late, nel_u)
                        .iter()
                        .map(|p| !p.is_null())
                        .collect(),
                )
            } else {
                None
            };
            (
                keep_s,
                late_flags,
                slice::from_raw_parts_mut(pidx, cap_u),
                slice::from_raw_parts_mut(eidx, cap_u),
            )
        };
        let mut err_st = SiftStatus::Ok;
        let cnt = drive_unnest_chunk(
            nel_u,
            row,
            cap_u,
            keep_s,
            late_flags.as_deref(),
            pidx_s,
            eidx_s,
            |step| {
                if !err_st.is_ok() {
                    return;
                }
                err_st = match step {
                    ChunkStep::FlushPairs(m) => flush_fn(ctx, m, err),
                    ChunkStep::LatePair(k) => late_fn(ctx, k, err),
                };
            },
        );
        sift_pg_base::try_status!(err_st);
        *count_out = cnt;
        SiftStatus::Ok
    }
}
type PairDatumCopyFn = unsafe fn(*mut c_void, c_int, u64, *mut u64, *mut SiftErrBuf) -> SiftStatus;
type PairFlushFn = unsafe fn(
    *mut c_void,
    *const u32,
    *const u32,
    *const CSiftVec,
    u32,
    *mut SiftErrBuf,
) -> SiftStatus;
type PairLateFn = unsafe fn(*mut c_void, u32, *mut SiftErrBuf) -> SiftStatus;
pub fn sift_rs_un_pair_buf_new(
    nel: c_int,
    types: &[u32],
    widths: &[usize],
    typids: &[u32],
    typlen: &[i16],
    typbyval: &[bool],
) -> *mut c_void {
    let _n = nel.max(0) as usize;
    let (ts, ws, tids, tl, tbv) = (types, widths, typids, typlen, typbyval);
    Box::into_raw(Box::new(UnnestPairBuf::new(ts, ws, tids, tl, tbv))).cast()
}
pub unsafe extern "C" fn sift_rs_un_pair_buf_drop(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<UnnestPairBuf>()) });
    }
}
unsafe fn flush_pair_buf_inner(
    buf: &mut UnnestPairBuf,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if buf.n == 0 {
            return SiftStatus::Ok;
        }
        let (m, nel) = (buf.n, buf.nel);
        let mut vecs = [CSiftVec {
            data: core::ptr::null_mut(),
            valid: core::ptr::null_mut(),
            sel: core::ptr::null_mut(),
            len: 0,
            all_valid: false,
            dense: true,
            r#type: 0,
            scale: 0,
            dict: core::ptr::null(),
            nan: core::ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        }; 16];
        for (c, vec) in vecs.iter_mut().enumerate().take(nel) {
            if buf.types[c] == UNNEST_VEC_STRVIEW {
                let dst =
                    slice::from_raw_parts_mut(buf.data[c].as_mut_ptr().cast::<CSiftStrView>(), m);
                for (r, slot) in dst.iter_mut().enumerate() {
                    if ((buf.valid[c][r >> 6] >> (r & 63)) & 1) != 0 {
                        *slot = make_strview(buf.str_bytes(c, r));
                    }
                }
            }
            *vec = CSiftVec {
                data: buf.data[c].as_mut_ptr().cast(),
                valid: buf.valid[c].as_mut_ptr(),
                sel: core::ptr::null_mut(),
                len: m as u16,
                all_valid: false,
                dense: true,
                r#type: buf.types[c],
                scale: 0,
                dict: core::ptr::null(),
                nan: core::ptr::null(),
                typid: if buf.types[c] == UNNEST_VEC_DATUM {
                    buf.typids[c]
                } else {
                    0
                },
                typlen: buf.typlen[c],
                typbyval: buf.typbyval[c],
            };
        }
        let st = flush_fn(
            cb_ctx,
            buf.pidx.as_ptr(),
            buf.eidx.as_ptr(),
            vecs.as_ptr(),
            m as u32,
            err,
        );
        buf.clear();
        st
    }
}
struct PushPairBufInnerArgs<'a0, 'a1> {
    buf: &'a0 mut UnnestPairBuf,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    copy_fn: PairDatumCopyFn,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn push_pair_buf_inner(
    PushPairBufInnerArgs {
        buf,
        ev,
        row,
        k,
        cb_ctx,
        flush_fn,
        copy_fn,
        err,
    }: PushPairBufInnerArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        if buf.is_full() {
            crate::try_status!(flush_pair_buf_inner(buf, cb_ctx, flush_fn, err));
        }
        if k == UNNEST_GATHER_NONE {
            buf.push_none(row);
            return SiftStatus::Ok;
        }
        let (nel, ku) = (buf.nel, k as usize);
        let evs = slice::from_raw_parts(ev, nel);
        let mut col_valid = [false; 16];
        let mut copied_datums = [[0u8; 8]; 16];
        let mut copied_mask = 0u32;
        let mut raw_cells = [&[][..]; 16];
        let mut str_slices = [&[][..]; 16];
        for c in 0..nel {
            let src = &evs[c];
            let v = src.all_valid
                || (!src.valid.is_null() && (((*src.valid.add(ku >> 6)) >> (ku & 63)) & 1) != 0);
            if !v {
                continue;
            }
            col_valid[c] = true;
            if buf.types[c] == UNNEST_VEC_STRVIEW {
                let sv = &*src.data.cast::<CSiftStrView>().add(ku);
                str_slices[c] = sv.as_bytes();
            } else if buf.types[c] == UNNEST_VEC_DATUM && !buf.typbyval[c] {
                let orig = *src.data.cast::<u64>().add(ku);
                let mut cp = 0u64;
                crate::try_status!(copy_fn(cb_ctx, c as c_int, orig, &mut cp, err));
                copied_datums[c] = cp.to_ne_bytes();
                copied_mask |= 1u32 << c;
            } else {
                let w = buf.widths[c];
                raw_cells[c] = slice::from_raw_parts(src.data.cast::<u8>().add(ku * w), w);
            }
        }
        for c in 0..nel {
            if ((copied_mask >> c) & 1) != 0 {
                raw_cells[c] = &copied_datums[c];
            }
        }
        buf.push_row(
            row,
            &col_valid[..nel],
            &raw_cells[..nel],
            &str_slices[..nel],
        );
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_un_pair_buf_flush(
    p: *mut UnnestPairBuf,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if p.is_null() {
        return SiftStatus::Ok;
    }
    unsafe { flush_pair_buf_inner(&mut *p.cast::<UnnestPairBuf>(), cb_ctx, flush_fn, err) }
}
#[derive(Debug)]
pub struct SiftRsUnPairBufPushArgs<'a0> {
    pub p: *mut UnnestPairBuf,
    pub ev: *const CSiftVec,
    pub row: u32,
    pub k: u32,
    pub cb_ctx: *mut c_void,
    pub flush_fn: PairFlushFn,
    pub copy_fn: PairDatumCopyFn,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_pair_buf_push(
    SiftRsUnPairBufPushArgs {
        p,
        ev,
        row,
        k,
        cb_ctx,
        flush_fn,
        copy_fn,
        err,
    }: SiftRsUnPairBufPushArgs<'_>,
) -> SiftStatus {
    unsafe {
        push_pair_buf_inner(PushPairBufInnerArgs {
            buf: &mut *p.cast::<UnnestPairBuf>(),
            ev,
            row,
            k,
            cb_ctx,
            flush_fn,
            copy_fn,
            err,
        })
    }
}
#[derive(Debug)]
pub struct SiftRsUnEmitChunkBatchedArgs<'a0, 'a1> {
    pub p: *mut UnnestPairBuf,
    pub ev: *const CSiftVec,
    pub keep: *const u64,
    pub nel: u32,
    pub row: u32,
    pub late: *const *const c_void,
    pub cb_ctx: *mut c_void,
    pub flush_fn: PairFlushFn,
    pub copy_fn: PairDatumCopyFn,
    pub late_fn: PairLateFn,
    pub count_out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_emit_chunk_batched(
    SiftRsUnEmitChunkBatchedArgs {
        p,
        ev,
        keep,
        nel,
        row,
        late,
        cb_ctx,
        flush_fn,
        copy_fn,
        late_fn,
        count_out,
        err,
    }: SiftRsUnEmitChunkBatchedArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let nel_u = nel as usize;
        let words = nel_u.div_ceil(64);
        let (buf, keep_s, late_s) = (
            &mut *p.cast::<UnnestPairBuf>(),
            (!keep.is_null() && words > 0).then(|| slice::from_raw_parts(keep, words)),
            (!late.is_null() && nel_u > 0).then(|| slice::from_raw_parts(late, nel_u)),
        );
        for k in 0..nel_u {
            if late_s.is_some_and(|l| !l[k].is_null()) {
                crate::try_status!(flush_pair_buf_inner(buf, cb_ctx, flush_fn, err));
                crate::try_status!(late_fn(cb_ctx, k as u32, err));
            } else if keep_s.is_none_or(|b| ((b[k >> 6] >> (k & 63)) & 1) != 0) {
                crate::try_status!(push_pair_buf_inner(PushPairBufInnerArgs {
                    buf,
                    ev,
                    row,
                    k: k as u32,
                    cb_ctx,
                    flush_fn,
                    copy_fn,
                    err
                }));
            }
        }
        *count_out = unnest_count_keep_bits(keep_s, nel_u);
        SiftStatus::Ok
    }
}
