use crate::abi::vec::{CSiftBatchSel, CSiftStrView};
use crate::common::make_strview;
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use core::ffi::{c_int, c_void};
use sift_agg_exec::unnest::emit::{
    ArithErr, UNNEST_GATHER_NONE, UNNEST_VEC_DATUM, UNNEST_VEC_STRVIEW, UnnestPairBuf, eval_arith_pairs,
    unnest_derive_clear, unnest_prep_cells_sel, unnest_slot_holds, unnest_slot_raising,
};
use sift_host::SiftError;

pub unsafe fn sift_rs_un_emit_arith_pairs(
    obs_s: &[u64],
    cval_s: &[i64],
    kconst: f64,
    vecs: &[*const CSiftVec],
    f64_s: &[bool],
    out_d: &mut [f64],
    out_v: &mut [u64],
) -> Result<(), SiftError> {
    let m_u = out_d.len();
    let nin_u = vecs.len();
    let (all_v, valid_s, f64_d, i64_d) = unsafe {
        let words = m_u.div_ceil(64);
        let mut all_v = [false; 16];
        let mut valid_s: [Option<&[u64]>; 16] = [None; 16];
        let mut f64_d: [Option<&[f64]>; 16] = [None; 16];
        let mut i64_d: [Option<&[i64]>; 16] = [None; 16];
        for c in 0..nin_u {
            let v = &*vecs[c];
            all_v[c] = v.all_valid;
            if !v.all_valid && !v.valid_mut_ptr().is_null() {
                valid_s[c] = Some(crate::guard::opt_slice(v.valid_mut_ptr(), words));
            }
            if f64_s[c] {
                f64_d[c] = Some({
                    let ptr: *const f64 = v.data_mut_ptr().cast();
                    crate::guard::opt_slice(ptr, m_u)
                });
            } else {
                i64_d[c] = Some({
                    let ptr: *const i64 = v.data_mut_ptr().cast();
                    crate::guard::opt_slice(ptr, m_u)
                });
            }
        }
        (all_v, valid_s, f64_d, i64_d)
    };
    eval_arith_pairs(
        m_u,
        obs_s,
        cval_s,
        kconst,
        f64_s,
        &all_v[..nin_u],
        &valid_s[..nin_u],
        &f64_d[..nin_u],
        &i64_d[..nin_u],
        out_d,
        out_v,
    )
    .map_err(|e| {
        SiftError::range(match e {
            ArithErr::Overflow => "value out of range: overflow",
            ArithErr::Underflow => "value out of range: underflow",
        })
    })
}
pub unsafe fn sift_rs_un_slot_raising(
    di: &super::plan::CSiftUnDeriveIns,
    late_mask: u64,
    read: &[*const c_void],
    slot: c_int,
) -> c_int {
    unsafe {
        derive_inputs(di, read, |nc, nel, late, inputs, errors| {
            unnest_slot_raising(nc, nel, late_mask, late, inputs, errors, slot)
        })
    }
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
    unnest_slot_holds(ncols.max(0) as usize, nel.max(0) as usize, late_elem_mask, on_s, slot, below)
}
pub unsafe fn sift_rs_un_derive_clear(
    di: &super::plan::CSiftUnDeriveIns,
    late_mask: u64,
    read: &[*const c_void],
    on: &mut [bool],
) {
    if !on.is_empty() {
        unsafe {
            derive_inputs(di, read, |nc, nel, late, inputs, errors| {
                unnest_derive_clear(nc, nel, late_mask, late, inputs, errors, on)
            })
        }
    }
}
unsafe fn derive_inputs<R>(
    di: &super::plan::CSiftUnDeriveIns,
    read: &[*const c_void],
    apply: impl FnOnce(usize, usize, bool, &[&[i32]], &[bool]) -> R,
) -> R {
    let mut errors = [false; 129];
    for (dst, p) in errors.iter_mut().zip(read) {
        *dst = !p.is_null();
    }
    let mut inputs: [&[i32]; 64] = [&[]; 64];
    let n = di.nderive.max(0) as usize;
    for (i, cols) in inputs[..n].iter_mut().enumerate() {
        *cols = unsafe { crate::guard::opt_slice(di.r#in[i], di.nin[i].max(0) as usize) };
    }
    let nc = di.ncols.max(0) as usize;
    apply(nc, di.nel.max(0) as usize, !di.late_elem.is_null(), &inputs[..n], &errors[..nc + 1])
}
pub fn sift_rs_un_prep_cells_sel(keep_s: &[u64], eidx_s: &mut [u32], bs_ref: &mut CSiftBatchSel) {
    let m_u = eidx_s.len();
    let n_active = unnest_prep_cells_sel(m_u, keep_s, eidx_s, &mut bs_ref.mask);
    bs_ref.n_raw = m_u as u16;
    bs_ref.n_active = n_active;
    bs_ref.all_active = usize::from(n_active) == m_u;
    bs_ref.has_sel = false;
}
pub unsafe extern "C" fn sift_rs_un_pair_buf_drop(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<UnnestPairBuf>()) };
}
pub unsafe fn sift_rs_un_pair_buf_flush(
    buf: &mut UnnestPairBuf,
    mut flush: impl FnMut(&[u32], &[u32], &[CSiftVec]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if buf.n == 0 {
        return Ok(());
    }
    unsafe {
        let (m, nel) = (buf.n, buf.nel);
        let mut vecs = [CSiftVec::empty_typed(0); 16];
        for (c, vec) in vecs.iter_mut().enumerate().take(nel) {
            if buf.types[c] == UNNEST_VEC_STRVIEW {
                for r in 0..m {
                    if ((buf.valid[c][r >> 6] >> (r & 63)) & 1) != 0 {
                        let view = make_strview(buf.str_bytes(c, r));
                        buf.data[c].as_mut_ptr().cast::<CSiftStrView>().add(r).write_unaligned(view);
                    }
                }
            }
            if let Ok(v) = CSiftVec::from_parts(CSiftVecParts {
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
                typid: if buf.types[c] == UNNEST_VEC_DATUM { buf.typids[c] } else { 0 },
                typlen: buf.typlen[c],
                typbyval: buf.typbyval[c],
            }) {
                *vec = v;
            }
        }
        let result = flush(&buf.pidx[..m], &buf.eidx[..m], &vecs[..nel]);
        buf.clear();
        result
    }
}
pub unsafe fn sift_rs_un_pair_buf_push(
    buf: &mut UnnestPairBuf,
    evs: &[CSiftVec],
    row: u32,
    k: u32,
    flush: impl FnMut(&[u32], &[u32], &[CSiftVec]) -> Result<(), SiftError>,
    mut copy: impl FnMut(i16, u64) -> Result<u64, SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        if buf.is_full() {
            sift_rs_un_pair_buf_flush(buf, flush)?;
        }
        if k == UNNEST_GATHER_NONE {
            buf.push_none(row);
            return Ok(());
        }
        let (nel, ku) = (buf.nel, k as usize);
        let mut col_valid = [false; 16];
        let mut copied_datums = [[0u8; 8]; 16];
        let mut copied_mask = 0u32;
        let mut raw_cells = [&[][..]; 16];
        let mut str_slices = [&[][..]; 16];
        for c in 0..nel {
            let src = &evs[c];
            let v = src.all_valid
                || (!src.valid_mut_ptr().is_null() && (((*src.valid_mut_ptr().add(ku >> 6)) >> (ku & 63)) & 1) != 0);
            if !v {
                continue;
            }
            col_valid[c] = true;
            if buf.types[c] == UNNEST_VEC_STRVIEW {
                let sv = &*src.data_mut_ptr().cast::<CSiftStrView>().add(ku);
                str_slices[c] = sv.as_bytes();
            } else if buf.types[c] == UNNEST_VEC_DATUM && !buf.typbyval[c] {
                let orig = core::ptr::read_unaligned(src.data_mut_ptr().cast::<u64>().add(ku));
                copied_datums[c] = copy(buf.typlen[c], orig)?.to_ne_bytes();
                copied_mask |= 1u32 << c;
            } else {
                let w = buf.widths[c];
                raw_cells[c] = crate::guard::opt_slice(src.data_mut_ptr().cast::<u8>().add(ku * w), w);
            }
        }
        for c in 0..nel {
            if ((copied_mask >> c) & 1) != 0 {
                raw_cells[c] = &copied_datums[c];
            }
        }
        buf.push_row(row, &col_valid[..nel], &raw_cells[..nel], &str_slices[..nel]);
        Ok(())
    }
}
