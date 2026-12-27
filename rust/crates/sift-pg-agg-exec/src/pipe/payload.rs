use crate::abi::handles::sift_agg_pipe_level_of;
use crate::abi::spec::{CSiftAggPipe, CSiftAggPipeBatch};
use crate::abi::vec::allocate;
use crate::abi::vec::{SVEC_DATUM, SVEC_STRVIEW};
use crate::host::{sift_star_gather_bits, sift_star_gather_datum, sift_star_gather_str};
use crate::scan::gather::{sift_gather_width, sift_vec_gather, sift_vec_gather_nan};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::abi_star::CSiftStarDim;
use crate::spill::rows_abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SSC_STR;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) unsafe fn batch_new(
    p: *mut CSiftAggPipe,
    own_from: i32,
) -> Result<*mut CSiftAggPipeBatch, SiftError> {
    unsafe {
        let p = &*p;
        let (cx, n) = (p.cx, p.nslots as usize);
        let zero = |bytes: usize| allocate(cx, bytes.max(1), 8, true);
        let b = allocate(
            cx,
            size_of::<CSiftAggPipeBatch>(),
            align_of::<CSiftAggPipeBatch>(),
            true,
        )?
        .cast::<CSiftAggPipeBatch>();
        (*b).vec = zero(n * size_of::<CSiftVec>())?.cast();
        let bitmap = n * VEC_WORDS * size_of::<u64>();
        (*b).valid = zero(bitmap)?.cast();
        (*b).nan = zero(bitmap)?.cast();
        (*b).data = zero(n * size_of::<*mut u8>())?.cast();
        for slot in own_from.max(0) as usize..n {
            let width = sift_gather_width(*p.r#type.add(slot));
            *(*b).data.add(slot) =
                allocate(cx, VEC_LEN * width + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?.cast();
        }
        (*b).bs = &raw mut (*b).own;
        Ok(b)
    }
}
pub(crate) unsafe fn level_of(
    p: *mut CSiftAggPipe,
    l: i32,
) -> Result<*mut CSiftAggPipeBatch, SiftError> {
    unsafe {
        let idx = l as usize;
        if (*p).lvl[idx].is_null() {
            (*p).lvl[idx] = batch_new(p, if l == 0 { (*p).nfact } else { 0 })?;
        }
        Ok((*p).lvl[idx])
    }
}
pub unsafe fn sift_rs_agg_pipe_level_of(
    p: *mut CSiftAggPipe,
    l: i32,
    out: *mut *mut CSiftAggPipeBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(level_of(p, l).map(|batch| *out = batch), err) }
}
pub unsafe extern "C" fn sift_agg_pipe_gather_payload(
    p: *mut CSiftAggPipe,
    d: i32,
    dim: *const CSiftStarDim,
    b: *mut CSiftAggPipeBatch,
    dim_row: *const u32,
    n: u32,
) {
    unsafe {
        let (p, dim_ref) = (&*p, &*dim);
        let b = &mut *b;
        let xdim = &(*(*p.spec).ext).dim[d as usize];
        let npay = xdim.npay;
        let pay_base = p.pay_slot[d as usize];
        for c in 0..npay {
            let s = (pay_base + c) as usize;
            let valid = b.valid.add(s * VEC_WORDS);
            let slot_type = *p.r#type.add(s);
            let slot_data = *b.data.add(s);
            let mut vec: CSiftVec = core::mem::zeroed();
            vec.data = slot_data.cast();
            vec.valid = valid;
            vec.len = n as u16;
            vec.all_valid = false;
            vec.dense = true;
            vec.r#type = slot_type;
            if slot_type == SVEC_STRVIEW {
                sift_star_gather_str(dim, c, dim_row, n as u16, slot_data.cast(), valid);
            } else if slot_type == SVEC_DATUM && dim_ref.shape.pcls[c as usize] == SSC_STR {
                sift_star_gather_datum(dim, c, dim_row, n as u16, slot_data.cast(), valid);
            } else {
                sift_star_gather_bits(dim, c, dim_row, n as u16, slot_data.cast(), valid);
            }
            if slot_type == SVEC_DATUM {
                vec.typid = xdim.ptype[c as usize];
                vec.typlen = *p.typlen.add(s);
                vec.typbyval = *p.typbyval.add(s);
            }
            *b.vec.add(s) = vec;
        }
    }
}
pub unsafe extern "C" fn sift_agg_pipe_null_payload(
    p: *mut CSiftAggPipe,
    d: i32,
    dim: *const CSiftStarDim,
    b: *mut CSiftAggPipeBatch,
    n: u32,
) {
    unsafe {
        let xdim = &(*(*(*p).spec).ext).dim[d as usize];
        if xdim.npay == 0 {
            return;
        }
        let dim_row = (*p).dim_row;
        ptr::write_bytes(dim_row, 0, n as usize);
        sift_agg_pipe_gather_payload(p, d, dim, b, dim_row, n);
    }
}
pub unsafe fn sift_agg_pipe_pairs_of(
    p: *const CSiftAggPipe,
    nb: *mut CSiftAggPipeBatch,
    b: *const CSiftAggPipeBatch,
    own: i32,
    idx: *const u32,
    m: u32,
) {
    unsafe {
        let (p, b_ref) = (&*p, &*b);
        let nb_ref = &mut *nb;
        for s in 0..(own.max(0) as usize) {
            let src = b_ref.vec.add(s);
            if !(*src).data.is_null() {
                sift_vec_gather(
                    nb_ref.vec.add(s),
                    nb_ref.valid.add(s * VEC_WORDS),
                    (*nb_ref.data.add(s)).cast(),
                    src,
                    idx,
                    m,
                );
                sift_vec_gather_nan(
                    nb_ref.vec.add(s),
                    nb_ref.nan.add(s * VEC_WORDS),
                    src,
                    idx,
                    m,
                );
            }
        }
        let own_sel = &mut nb_ref.own;
        own_sel.mask = [0u64; VEC_WORDS];
        let pre_mask = p.pre_mask;
        let lvl0 = p.lvl[0].cast_const();
        for i in 0..(m as usize) {
            own_sel.mask[i >> 6] |= 1u64 << (i & 63);
            if pre_mask != 0 {
                let r = *idx.add(i) as usize;
                nb_ref.root_idx[i] = if ptr::eq(b, lvl0) {
                    r as u16
                } else {
                    b_ref.root_idx[r]
                };
            }
        }
        own_sel.n_raw = m as u16;
        own_sel.n_active = m as u16;
        own_sel.all_active = true;
        own_sel.has_sel = false;
    }
}
pub unsafe extern "C" fn sift_agg_pipe_pairs_batch(
    p: *mut CSiftAggPipe,
    d: i32,
    b: *const CSiftAggPipeBatch,
    idx: *const u32,
    dim_row: *const u32,
    m: u32,
) -> *mut CSiftAggPipeBatch {
    unsafe {
        let mut nb = (*p).lvl[(d + 1) as usize];
        if nb.is_null() {
            nb = sift_agg_pipe_level_of(p, d + 1);
        }
        let own = (*p).pay_slot[d as usize];
        let dim = (*p).dim[d as usize];
        sift_agg_pipe_pairs_of(p, nb, b, own, idx, m);
        sift_agg_pipe_gather_payload(p, d, dim, nb, dim_row, m);
        nb
    }
}
