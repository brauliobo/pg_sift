use crate::consts::SIFT_AGG_XELEM_COLS;
pub(crate) use crate::leaf::ops::sift_f2e_pg_elem_eval_one;
use crate::preagg::elem::sift_agg_preagg_dict_str_vec;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::c_int;
use core::ptr;
use sift_abi::SiftErrBuf;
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
    pub(crate) unsafe fn new(cdim: *const c_int, eev_cols: u64) -> Self {
        let single_dim = if !cdim.is_null() && eev_cols.count_ones() == 1 {
            let c = eev_cols.trailing_zeros() as usize;
            if c < SIFT_AGG_XELEM_COLS {
                unsafe { *cdim.add(c) }
            } else {
                -1
            }
        } else {
            -1
        };
        Self {
            single_dim,
            null_state: 0,
            inline: [0; ELEM_WHERE_INLINE_CODES],
            overflow: Vec::new(),
        }
    }

    pub(crate) unsafe fn passes(
        &mut self,
        grp: *const CSiftPreaggGroupHdr,
        cdim: *const c_int,
        dict: *const CSiftKeyDict,
        ev: *const CSiftVec,
        eev: *mut sift_abi::handles::SiftAggElemEval,
        eev_cols: u64,
    ) -> bool {
        unsafe {
            if self.single_dim < 0 || grp.is_null() {
                return sift_agg_preagg_elem_where_passes(grp, cdim, dict, ev, eev, eev_cols);
            }
            {
                let gr = &*grp;
                let du = self.single_dim as usize;
                if ((gr.dim_null_mask >> du) & 1) != 0 {
                    if self.null_state != 0 {
                        return self.null_state == 2;
                    }
                    let ok = sift_agg_preagg_elem_where_passes(grp, cdim, dict, ev, eev, eev_cols);
                    self.null_state = if ok { 2 } else { 1 };
                    return ok;
                }
                let code = gr.keys[du];
                if code >= 0 && (code as usize) < ELEM_WHERE_INLINE_CODES {
                    let idx = code as usize;
                    let st = self.inline[idx];
                    if st != 0 {
                        return st == 2;
                    }
                    let ok = sift_agg_preagg_elem_where_passes(grp, cdim, dict, ev, eev, eev_cols);
                    self.inline[idx] = if ok { 2 } else { 1 };
                    return ok;
                }
                if code >= 0 && (code as usize) < ELEM_WHERE_MAX_CODES {
                    let idx = (code as usize) - ELEM_WHERE_INLINE_CODES;
                    if idx < self.overflow.len() {
                        let st = self.overflow[idx];
                        if st != 0 {
                            return st == 2;
                        }
                    }
                    let ok = sift_agg_preagg_elem_where_passes(grp, cdim, dict, ev, eev, eev_cols);
                    if self.overflow.len() <= idx {
                        self.overflow.resize(idx + 1, 0);
                    }
                    self.overflow[idx] = if ok { 2 } else { 1 };
                    return ok;
                }
                sift_agg_preagg_elem_where_passes(grp, cdim, dict, ev, eev, eev_cols)
            }
        }
    }
}

pub unsafe fn sift_agg_preagg_elem_where_passes(
    grp: *const CSiftPreaggGroupHdr,
    cdim: *const c_int,
    dict: *const CSiftKeyDict,
    ev: *const CSiftVec,
    eev: *mut sift_abi::handles::SiftAggElemEval,
    eev_cols: u64,
) -> bool {
    unsafe {
        if grp.is_null() || cdim.is_null() || ev.is_null() || eev.is_null() {
            return false;
        }
        let gr = &*grp;
        let mut ev1 = [crate::common::make_sift_vec(
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            false,
            false,
            0,
            ptr::null(),
        ); SIFT_AGG_XELEM_COLS];
        let mut buf1 = [CSiftStrView::empty(); SIFT_AGG_XELEM_COLS];
        let mut valid1 = [0u64; SIFT_AGG_XELEM_COLS];
        let mut keep = [0u64; VEC_WORDS];
        let mut m = eev_cols;
        while m != 0 {
            let c = m.trailing_zeros() as usize;
            m &= m - 1;
            if c >= SIFT_AGG_XELEM_COLS {
                return false;
            }
            let d = *cdim.add(c);
            if d < 0 {
                return false;
            }
            let ev_ty = (*ev.add(c)).r#type;
            ev1[c] = crate::common::make_sift_vec(
                ptr::addr_of_mut!(buf1[c]).cast(),
                ptr::addr_of_mut!(valid1[c]),
                1,
                false,
                true,
                ev_ty,
                ptr::null(),
            );
            let du = d as usize;
            if ((gr.dim_null_mask >> du) & 1) == 0 {
                sift_agg_preagg_dict_str_vec(&mut ev1[c], dict.add(du), gr.keys[du], 0);
                valid1[c] = 1;
            }
        }
        sift_f2e_pg_elem_eval_one(
            eev,
            ev1.as_ptr(),
            keep.as_mut_ptr(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
        (keep[0] & 1) != 0
    }
}
