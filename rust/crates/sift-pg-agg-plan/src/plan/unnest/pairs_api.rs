use crate::plan::consts::SIFT_GATHER_NONE;
use core::ffi::c_char;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_WORDS, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftStrViewTail, CSiftVec, CSiftVecParts};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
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
    let mut sv = CSiftStrView::empty();
    sv.len = len;
    if len == 0 {
        return sv;
    }
    if len <= 12 {
        unsafe {
            let dst = ptr::addr_of_mut!(sv.prefix).cast::<u8>();
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), dst, len as usize);
        }
    } else {
        unsafe {
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), sv.prefix.as_mut_ptr(), 4);
        }
        sv.u = CSiftStrViewTail { ptr: p };
    }
    sv
}
pub unsafe fn sift_rs_un_gather_dict_strview(
    out: *mut CSiftVec,
    out_valid: *mut u64,
    out_data: *mut sift_abi::PgNode,
    src: *const CSiftVec,
    idx: *const u32,
    n: u32,
) {
    unsafe {
        let s = &*src;
        let gd = &*s.dict_ptr().cast::<CSiftGranuleDict>();
        let codes = s.u32s().unwrap_or(&[]);
        let dst = crate::guard::opt_slice_mut::<CSiftStrView>(out_data.cast(), n as usize);
        let valid = crate::guard::opt_slice_mut(out_valid, SIFT_VEC_WORDS);
        valid.fill(0);
        for (i, &r) in sift_pg_base::guard::opt_slice(idx, n as usize).iter().enumerate() {
            let ok = r != SIFT_GATHER_NONE && s.valid_at(r as usize);
            if ok {
                let bytes = gd.value(codes[r as usize]);
                dst[i] = strview_from_ptr(bytes.as_ptr().cast(), bytes.len() as u32);
                valid[i >> 6] |= 1u64 << (i & 63);
            } else {
                dst[i] = CSiftStrView::empty();
            }
        }
        *out = CSiftVec::from_parts(CSiftVecParts {
            data: out_data.cast(),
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
        })
        .unwrap_or_else(|_| CSiftVec::empty_typed(SVEC_STRVIEW));
    }
}
pub unsafe fn sift_rs_un_emit_row_numbers(
    pidx: *const u32,
    out_data: *mut sift_abi::PgNode,
    out_valid: *mut u64,
    outv: *mut CSiftVec,
    m: u32,
) {
    unsafe {
        let rows = crate::guard::opt_slice_mut::<i64>(out_data.cast(), m as usize);
        for (row, &idx) in rows.iter_mut().zip(crate::guard::opt_slice(pidx, m as usize)) {
            *row = i64::from(idx);
        }
        sift_pg_base::guard::opt_slice_mut(out_valid, SIFT_VEC_WORDS).fill(u64::MAX);
        *outv = CSiftVec::from_parts(CSiftVecParts {
            data: out_data.cast(),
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
        })
        .unwrap_or_else(|_| CSiftVec::empty_typed(SVEC_I64));
    }
}
