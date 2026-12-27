use crate::plan::common::SiftRsF6OpReq;
use crate::plan::consts::{MONTH_CACHE_LEN, SIFT_GATHER_NONE};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::agg::{SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftStrViewTail, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_planner::runtime_layout::{calendar_date_to_ts, calendar_trunc, unnest_month_hash_slot};
pub unsafe fn sift_rs_un_bs_set_all(bs: *mut CSiftBatchSel, m: u32) {
    unsafe {
        let b = &mut *bs;
        b.mask = [0u64; SIFT_VEC_WORDS];
        for i in 0..m as usize {
            b.mask[i >> 6] |= 1u64 << (i & 63);
        }
        b.n_raw = m as u16;
        b.n_active = m as u16;
        b.all_active = true;
        b.has_sel = false;
    }
}
#[inline]
pub unsafe fn strview_from_ptr(p: *const c_char, len: u32) -> CSiftStrView {
    unsafe {
        let mut sv = CSiftStrView::empty();
        sv.len = len;
        if len == 0 {
            return sv;
        }
        if len <= 12 {
            let dst = ptr::addr_of_mut!(sv.prefix).cast::<u8>();
            ptr::copy_nonoverlapping(p.cast::<u8>(), dst, len as usize);
        } else {
            ptr::copy_nonoverlapping(p.cast::<u8>(), sv.prefix.as_mut_ptr(), 4);
            sv.u = CSiftStrViewTail { ptr: p };
        }
        sv
    }
}
pub unsafe fn sift_rs_un_gather_dict_strview(
    out: *mut CSiftVec,
    out_valid: *mut u64,
    out_data: *mut c_void,
    src: *const CSiftVec,
    idx: *const u32,
    n: u32,
) {
    unsafe {
        let s = &*src;
        let gd = &*s.dict.cast::<CSiftGranuleDict>();
        let codes = s.data.cast::<u32>();
        let dst = out_data.cast::<CSiftStrView>();
        ptr::write_bytes(out_valid, 0, SIFT_VEC_WORDS);
        for (i, &r) in sift_pg_base::guard::opt_slice(idx, n as usize)
            .iter()
            .enumerate()
        {
            let ok = r != SIFT_GATHER_NONE && s.valid_at(r as usize);
            if ok {
                let c = *codes.add(r as usize) as usize;
                let off0 = *gd.off.add(c);
                let off1 = *gd.off.add(c + 1);
                *dst.add(i) = strview_from_ptr(gd.bytes.add(off0 as usize), off1 - off0);
                *out_valid.add(i >> 6) |= 1u64 << (i & 63);
            } else {
                *dst.add(i) = CSiftStrView::empty();
            }
        }
        *out = CSiftVec {
            data: out_data,
            valid: out_valid,
            sel: ptr::null_mut(),
            len: n as u16,
            all_valid: false,
            dense: true,
            r#type: SVEC_STRVIEW,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
    }
}
pub unsafe fn sift_rs_un_emit_row_numbers(
    pidx: *const u32,
    out_data: *mut c_void,
    out_valid: *mut u64,
    outv: *mut CSiftVec,
    m: u32,
) {
    unsafe {
        let rows = out_data.cast::<i64>();
        for i in 0..m as usize {
            *rows.add(i) = i64::from(*pidx.add(i));
        }
        ptr::write_bytes(out_valid, 0xff, SIFT_VEC_WORDS);
        *outv = CSiftVec {
            data: out_data,
            valid: out_valid,
            sel: ptr::null_mut(),
            len: m as u16,
            all_valid: true,
            dense: true,
            r#type: SVEC_I64,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
    }
}
fn month_cache_probe_op(r: &mut SiftRsF6OpReq) -> u64 {
    let at = unnest_month_hash_slot(r.i32[0]);
    let stride = r.i64[0];
    unsafe {
        let keys = r.pm[0].cast::<i32>();
        let cstride = r.pm[1].cast::<i64>();
        if *cstride != stride {
            ptr::write_bytes(keys, 0, MONTH_CACHE_LEN);
            *keys = -1;
            *cstride = stride;
        }
        r.out_u32[0] = at as u32;
        if *keys.add(at) == r.i32[0] {
            r.out_i32[0] = *r.p[0].cast::<i32>().add(at);
            return 1;
        }
    }
    0
}
pub unsafe fn sift_rs_un_pairs_op(op: u32, req: *mut SiftRsF6OpReq) -> u64 {
    unsafe {
        let Some(r) = req.as_mut() else {
            return 0;
        };
        match op {
            1 => month_cache_probe_op(r),
            2 => {
                let src = r.p[0].cast::<CSiftVec>();
                let mask = r.p[1].cast::<u64>();
                let dst_data = r.pm[0].cast::<i64>();
                let dst_valid = r.pm[1].cast::<u64>();
                let n = r.i32[0];
                let stride = r.i64[0];
                let date_source = (r.u32[0] & 1) != 0;
                let s = &*src;
                let sdata = s.data.cast::<i64>();
                ptr::write_bytes(dst_valid, 0, SIFT_VEC_WORDS);
                let nwords = (n as usize).div_ceil(64);
                for w in 0..nwords {
                    let vw = if s.all_valid {
                        *mask.add(w)
                    } else {
                        *mask.add(w) & *s.valid.add(w)
                    };
                    *dst_valid.add(w) = vw;
                    let mut bits = vw;
                    while bits != 0 {
                        let row = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let mut ts = *sdata.add(row);
                        if date_source && let Some(conv) = calendar_date_to_ts(ts) {
                            ts = conv;
                        }
                        let (out_val, _) = calendar_trunc(ts, stride);
                        *dst_data.add(row) = out_val;
                    }
                }
                1
            }
            _ => 0,
        }
    }
}
