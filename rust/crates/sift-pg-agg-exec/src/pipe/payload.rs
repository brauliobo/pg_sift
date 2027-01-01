use crate::abi::handles::sift_agg_pipe_level_of;
use crate::abi::spec::{CSiftAggPipe, CSiftAggPipeBatch};
use crate::abi::vec::{SVEC_DATUM, SVEC_STRVIEW, allocate};
use crate::host::{sift_star_gather_bits, sift_star_gather_datum, sift_star_gather_str};
use crate::scan::gather::{sift_gather_width, sift_vec_gather, sift_vec_gather_nan};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::shared::plan::abi_star::CSiftStarDim;
use crate::views::PipeView;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SSC_STR;
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) unsafe fn batch_new(p: *mut CSiftAggPipe, own_from: i32) -> Result<*mut CSiftAggPipeBatch, SiftError> {
    unsafe {
        let pv = PipeView::new(&*p);
        let (cx, n) = (pv.raw().cx, pv.nslots());
        let slot_types = pv.slot_types();
        let zero = |bytes: usize| allocate(cx, bytes.max(1), 8, true);
        let b = allocate(cx, size_of::<CSiftAggPipeBatch>(), align_of::<CSiftAggPipeBatch>(), true)?
            .cast::<CSiftAggPipeBatch>();
        let b = &mut *b;
        b.vec = zero(n * size_of::<CSiftVec>())?.cast();
        let bitmap = n * VEC_WORDS * size_of::<u64>();
        b.valid = zero(bitmap)?.cast();
        b.nan = zero(bitmap)?.cast();
        b.data = zero(n * size_of::<*mut u8>())?.cast();
        let data_s = opt_slice_mut(b.data, n);
        for slot in own_from.max(0) as usize..n {
            let width = sift_gather_width(slot_types[slot]);
            data_s[slot] = allocate(cx, VEC_LEN * width + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?.cast();
        }
        b.bs = &raw mut b.own;
        Ok(b)
    }
}
pub(crate) unsafe fn level_of(p: *mut CSiftAggPipe, l: i32) -> Result<*mut CSiftAggPipeBatch, SiftError> {
    unsafe {
        let idx = l as usize;
        let p = &mut *p;
        if p.lvl[idx].is_null() {
            p.lvl[idx] = batch_new(p, if l == 0 { p.nfact } else { 0 })?;
        }
        Ok(p.lvl[idx])
    }
}
pub fn pipe_level(pipe: PgRef<'_, CSiftAggPipe>, level: i32) -> Result<PgRef<'_, CSiftAggPipeBatch>, SiftError> {
    unsafe {
        PgRef::from_raw(level_of(pipe.as_ptr(), level)?).ok_or_else(|| SiftError::invariant("missing pipe batch"))
    }
}
pub unsafe fn sift_agg_pipe_gather_payload(
    p: *mut CSiftAggPipe,
    d: i32,
    dim: *const CSiftStarDim,
    b: *mut CSiftAggPipeBatch,
    dim_row: *const u32,
    n: u32,
) {
    unsafe {
        let (pv, dim_ref) = (PipeView::new(&*p), &*dim);
        let b = &mut *b;
        let Some(ext) = pv.ext() else {
            return;
        };
        let xdim = &ext.dim[d as usize];
        let npay = xdim.npay;
        let pay_base = pv.raw().pay_slot[d as usize];
        let nslots = pv.nslots();
        let slot_types = pv.slot_types();
        let slot_typlens = pv.slot_typlens();
        let slot_typbyvals = pv.slot_typbyvals();
        let data_s = opt_slice(b.data, nslots);
        let vec_s = opt_slice_mut(b.vec, nslots);
        for c in 0..npay {
            let s = (pay_base + c) as usize;
            let valid = b.valid.add(s * VEC_WORDS);
            let slot_type = slot_types[s];
            let slot_data = data_s[s];
            let Ok(mut vec) = CSiftVec::from_parts(CSiftVecParts {
                data: slot_data.cast(),
                valid,
                len: n as u16,
                all_valid: false,
                dense: true,
                r#type: slot_type,
                ..Default::default()
            }) else {
                continue;
            };
            if slot_type == SVEC_STRVIEW {
                sift_star_gather_str(
                    dim_ref,
                    c,
                    opt_slice(dim_row, n as usize),
                    opt_slice_mut(slot_data.cast(), n as usize),
                    opt_slice_mut(valid, VEC_WORDS),
                );
            } else if slot_type == SVEC_DATUM && dim_ref.shape.pcls[c as usize] == SSC_STR {
                sift_star_gather_datum(
                    dim_ref,
                    c,
                    opt_slice(dim_row, n as usize),
                    opt_slice_mut(slot_data.cast(), n as usize),
                    opt_slice_mut(valid, VEC_WORDS),
                );
            } else {
                sift_star_gather_bits(
                    dim_ref,
                    c,
                    opt_slice(dim_row, n as usize),
                    opt_slice_mut(slot_data.cast(), n as usize),
                    opt_slice_mut(valid, VEC_WORDS),
                );
            }
            if slot_type == SVEC_DATUM {
                vec.typid = xdim.ptype[c as usize];
                vec.typlen = slot_typlens[s];
                vec.typbyval = slot_typbyvals[s];
            }
            vec_s[s] = vec;
        }
    }
}
pub unsafe fn sift_agg_pipe_null_payload(
    p: *mut CSiftAggPipe,
    d: i32,
    dim: *const CSiftStarDim,
    b: *mut CSiftAggPipeBatch,
    n: u32,
) {
    unsafe {
        let pv = PipeView::new(&*p);
        let Some(ext) = pv.ext() else {
            return;
        };
        if ext.dim[d as usize].npay == 0 {
            return;
        }
        let dim_row = pv.raw().dim_row;
        opt_slice_mut(dim_row, n as usize).fill(0);
        sift_agg_pipe_gather_payload(p, d, dim, b, dim_row, n);
    }
}
pub unsafe fn sift_agg_pipe_pairs_of(
    p: *const CSiftAggPipe,
    nb_ref: &mut CSiftAggPipeBatch,
    b: *const CSiftAggPipeBatch,
    own: i32,
    idx: *const u32,
    m: u32,
) {
    unsafe {
        let (p, b_ref) = (&*p, &*b);
        let own_u = own.max(0) as usize;
        let nb_data = opt_slice(nb_ref.data, own_u);
        for (s, &dst_data) in nb_data.iter().enumerate() {
            let src = b_ref.vec.add(s);
            if !(*src).data_mut_ptr().is_null() {
                sift_vec_gather(nb_ref.vec.add(s), nb_ref.valid.add(s * VEC_WORDS), dst_data.cast(), src, idx, m);
                sift_vec_gather_nan(nb_ref.vec.add(s), nb_ref.nan.add(s * VEC_WORDS), src, idx, m);
            }
        }
        let own_sel = &mut nb_ref.own;
        own_sel.mask = [0u64; VEC_WORDS];
        let pre_mask = p.pre_mask;
        let lvl0 = p.lvl[0].cast_const();
        let idx_s = opt_slice(idx, m as usize);
        for (i, &r_u32) in idx_s.iter().enumerate() {
            own_sel.mask[i >> 6] |= 1u64 << (i & 63);
            if pre_mask != 0 {
                let r = r_u32 as usize;
                nb_ref.root_idx[i] = if ptr::eq(b, lvl0) { r as u16 } else { b_ref.root_idx[r] };
            }
        }
        own_sel.n_raw = m as u16;
        own_sel.n_active = m as u16;
        own_sel.all_active = true;
        own_sel.has_sel = false;
    }
}
pub unsafe fn sift_agg_pipe_pairs_batch(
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
        sift_agg_pipe_pairs_of(p, &mut *nb, b, own, idx, m);
        sift_agg_pipe_gather_payload(p, d, dim, nb, dim_row, m);
        nb
    }
}
