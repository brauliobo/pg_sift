use crate::abi::spec::{CSiftAggPipe, CSiftAggPipeBatch};
use crate::abi::vec::{SVEC_DATUM, SVEC_STRVIEW, allocate};
use crate::host::{sift_star_gather_bits, sift_star_gather_datum, sift_star_gather_str};
use crate::scan::gather::{gather_rows, sift_gather_width, sift_vec_gather_nan};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::shared::plan::abi_star::CSiftStarDim;
use crate::views::PipeView;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SSC_STR;
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox};
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
sift_pg_base::from_zeros!(CSiftAggPipeBatch);
pub(super) fn batch_new(p: &CSiftAggPipe, own_from: i32) -> Result<PgBox<'_, CSiftAggPipeBatch>, SiftError> {
    unsafe {
        let pv = PipeView::new(p);
        let (cx, n) = (pv.raw().cx, pv.nslots());
        let slot_types = pv.slot_types();
        let zero = |bytes: usize| allocate(cx, bytes.max(1), 8, true);
        let mut b = McxtRef::from_raw(cx).boxed(CSiftAggPipeBatch::new_zeroed())?;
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
pub unsafe fn sift_rs_agg_pipe_level_of(p: &mut CSiftAggPipe, l: i32) -> Result<&mut CSiftAggPipeBatch, SiftError> {
    let idx = l as usize;
    if p.lvl[idx].is_null() {
        let batch = batch_new(p, if l == 0 { p.nfact } else { 0 })?;
        p.lvl[idx] = batch.into_raw();
    }
    Ok(unsafe { &mut *p.lvl[idx] })
}
pub fn pipe_level(pipe: PgRef<'_, CSiftAggPipe>, level: i32) -> Result<PgRef<'_, CSiftAggPipeBatch>, SiftError> {
    unsafe {
        PgRef::from_raw(sift_rs_agg_pipe_level_of(&mut *pipe.as_ptr(), level)?)
            .ok_or_else(|| SiftError::invariant("missing pipe batch"))
    }
}
pub unsafe fn sift_agg_pipe_gather_payload(
    p: &CSiftAggPipe,
    d: i32,
    dim: &CSiftStarDim,
    b: &mut CSiftAggPipeBatch,
    dim_row: &[u32],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pv = PipeView::new(p);
        let n = dim_row.len() as u16;
        let Some(ext) = pv.ext() else {
            return Ok(());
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
            let mut vec = CSiftVec::from_parts(CSiftVecParts {
                data: slot_data.cast(),
                valid,
                len: n,
                all_valid: false,
                dense: true,
                r#type: slot_type,
                ..Default::default()
            })?;
            if slot_type == SVEC_STRVIEW {
                sift_star_gather_str(
                    dim,
                    c,
                    dim_row,
                    opt_slice_mut(slot_data.cast(), dim_row.len()),
                    opt_slice_mut(valid, VEC_WORDS),
                );
            } else if slot_type == SVEC_DATUM && dim.shape.pcls[c as usize] == SSC_STR {
                sift_star_gather_datum(
                    dim,
                    c,
                    dim_row,
                    opt_slice_mut(slot_data.cast(), dim_row.len()),
                    opt_slice_mut(valid, VEC_WORDS),
                );
            } else {
                sift_star_gather_bits(
                    dim,
                    c,
                    dim_row,
                    opt_slice_mut(slot_data.cast(), dim_row.len()),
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
    Ok(())
}
pub unsafe fn sift_agg_pipe_null_payload(
    p: &CSiftAggPipe,
    d: i32,
    b: &mut CSiftAggPipeBatch,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pv = PipeView::new(p);
        let Some(ext) = pv.ext() else {
            return Ok(());
        };
        if ext.dim[d as usize].npay == 0 {
            return Ok(());
        }
        let dim_row = opt_slice_mut(p.dim_row, n as usize);
        dim_row.fill(0);
        sift_agg_pipe_gather_payload(p, d, &*p.dim[d as usize], b, dim_row)?;
    }
    Ok(())
}
pub(crate) fn sift_agg_pipe_pairs_of(
    p: &CSiftAggPipe,
    nb_ref: &mut CSiftAggPipeBatch,
    b_ref: &CSiftAggPipeBatch,
    own: i32,
    idx_s: &[u32],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let m = idx_s.len() as u32;
        let own_u = own.max(0) as usize;
        let nb_data = opt_slice(nb_ref.data, own_u);
        for (s, &dst_data) in nb_data.iter().enumerate() {
            let src = &*b_ref.vec.add(s);
            if !src.data_mut_ptr().is_null() {
                gather_rows(
                    <*mut _>::as_mut(nb_ref.vec.add(s).cast()),
                    <*mut _>::as_mut(nb_ref.valid.add(s * VEC_WORDS).cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(dst_data.cast()),
                    Some(src),
                    idx_s,
                    m,
                )?;
                let nan = nb_ref.nan.add(s * VEC_WORDS).cast::<[u64; VEC_WORDS]>();
                sift_vec_gather_nan(nb_ref.vec.add(s).as_mut(), nan.as_mut(), src, idx_s)?;
            }
        }
        let own_sel = &mut nb_ref.own;
        own_sel.mask = [0u64; VEC_WORDS];
        let pre_mask = p.pre_mask;
        let lvl0 = p.lvl[0].cast_const();
        let b_ptr = ptr::from_ref(b_ref);
        for (i, &r_u32) in idx_s.iter().enumerate() {
            own_sel.mask[i >> 6] |= 1u64 << (i & 63);
            if pre_mask != 0 {
                let r = r_u32 as usize;
                nb_ref.root_idx[i] = if ptr::eq(b_ptr, lvl0) { r as u16 } else { b_ref.root_idx[r] };
            }
        }
        own_sel.n_raw = m as u16;
        own_sel.n_active = m as u16;
        own_sel.all_active = true;
        own_sel.has_sel = false;
    }
    Ok(())
}
pub unsafe fn sift_agg_pipe_pairs_batch<'a>(
    p: &'a mut CSiftAggPipe,
    d: i32,
    b: &CSiftAggPipeBatch,
    idx: &[u32],
    dim_row: &[u32],
) -> Result<&'a mut CSiftAggPipeBatch, SiftError> {
    unsafe {
        sift_rs_agg_pipe_level_of(p, d + 1)?;
        let nb = &mut *p.lvl[(d + 1) as usize];
        let own = p.pay_slot[d as usize];
        let dim = &*p.dim[d as usize];
        sift_agg_pipe_pairs_of(p, nb, b, own, idx)?;
        sift_agg_pipe_gather_payload(p, d, dim, nb, dim_row)?;
        Ok(nb)
    }
}
