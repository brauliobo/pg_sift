use crate::consts::SIFT_AGG_XELEM_COLS;
pub(crate) use crate::leaf::ops::sift_f2e_pg_elem_eval_one;
use crate::preagg::elem::sift_agg_preagg_dict_str_vec;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_vec::VEC_WORDS;
const ELEM_WHERE_INLINE_CODES: usize = 256;
const ELEM_WHERE_MAX_CODES: usize = 4096;

pub(crate) struct ElemWhereCache {
    single_dim: i32,
    null_state: u8,
    inline: [u8; ELEM_WHERE_INLINE_CODES],
    overflow: Vec<u8>,
}

impl ElemWhereCache {
    pub(crate) fn new(cdim: &[c_int], eev_cols: u64) -> Self {
        let single_dim = if eev_cols.count_ones() == 1 {
            cdim.get(eev_cols.trailing_zeros() as usize).copied().unwrap_or(-1)
        } else {
            -1
        };
        Self { single_dim, null_state: 0, inline: [0; ELEM_WHERE_INLINE_CODES], overflow: Vec::new() }
    }

    pub(crate) unsafe fn passes(
        &mut self,
        grp: &CSiftPreaggGroupHdr,
        cdim: &[c_int],
        dict: &[CSiftKeyDict],
        ev: &[CSiftVec],
        eev: ptr::NonNull<sift_abi::handles::SiftAggElemEval>,
        eev_cols: u64,
    ) -> Result<bool, SiftError> {
        unsafe {
            let eval = || sift_agg_preagg_elem_where_passes(grp, cdim, dict, ev, eev, eev_cols);
            if self.single_dim < 0 {
                return eval();
            }
            let dim = self.single_dim as usize;
            let state = if grp.dim_null_mask & (1 << dim) != 0 {
                &mut self.null_state
            } else {
                let code = grp.keys[dim] as usize;
                if code >= ELEM_WHERE_MAX_CODES {
                    return eval();
                }
                if code < ELEM_WHERE_INLINE_CODES {
                    &mut self.inline[code]
                } else {
                    let i = code - ELEM_WHERE_INLINE_CODES;
                    if self.overflow.len() <= i {
                        self.overflow.resize(i + 1, 0);
                    }
                    &mut self.overflow[i]
                }
            };
            if *state == 0 {
                *state = 1 + u8::from(eval()?);
            }
            Ok(*state == 2)
        }
    }
}
pub unsafe fn sift_agg_preagg_elem_where_passes(
    grp: &CSiftPreaggGroupHdr,
    cdim: &[c_int],
    dict: &[CSiftKeyDict],
    ev: &[CSiftVec],
    eev: ptr::NonNull<sift_abi::handles::SiftAggElemEval>,
    eev_cols: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let gr = grp;
        let mut ev1 = [CSiftVec::default(); SIFT_AGG_XELEM_COLS];
        let mut buf1 = [CSiftStrView::empty(); SIFT_AGG_XELEM_COLS];
        let mut valid1 = [0u64; SIFT_AGG_XELEM_COLS];
        let mut keep = [0u64; VEC_WORDS];
        let mut m = eev_cols;
        while m != 0 {
            let c = m.trailing_zeros() as usize;
            m &= m - 1;
            if c >= SIFT_AGG_XELEM_COLS {
                return Ok(false);
            }
            let d = cdim[c];
            if d < 0 {
                return Ok(false);
            }
            let ev_ty = ev[c].ty();
            ev1[c] = crate::common::make_sift_vec(
                ptr::addr_of_mut!(buf1[c]).cast(),
                ptr::addr_of_mut!(valid1[c]),
                1,
                false,
                true,
                ev_ty,
                ptr::null(),
            )?;
            let du = d as usize;
            if ((gr.dim_null_mask >> du) & 1) == 0 {
                sift_agg_preagg_dict_str_vec(&mut ev1[c], dict.get(du), gr.keys[du], 0)?;
                valid1[c] = 1;
            }
        }
        sift_f2e_pg_elem_eval_one(eev.as_ptr(), ev1.as_ptr(), &mut keep)?;
        Ok((keep[0] & 1) != 0)
    }
}
