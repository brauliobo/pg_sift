use crate::f2::storage::abi::base::{CColPromo, CDictEnc};
use crate::f2::storage::abi::consts::{SIFT_CHINT_AUTO, SIFT_PROMO_PREFIX_INT};
use crate::f2::storage::abi::granule::{CChunk, CChunkRef};
use crate::f2::storage::abi::structs::CSiftColIn;
use crate::f2::storage::codec::granule_promo::{
    CSiftPromoPrefix, sift_rs_prefix_derive, sift_rs_prefix_get_head, sift_rs_promo_prefix_infer,
};
use crate::f2::storage::codec::granule_tid::{sift_rs_chunk_put_tids, sift_rs_chunk_tids_head};
use crate::f2::storage::codec::skip::sift_rs_skip_join;
use crate::f2::storage::cube::meas::{
    CBaseBins, CListMeasures, CMapMeasures, sift_rs_scope_base_bins_write, sift_rs_scope_list_meas_write,
    sift_rs_scope_map_meas_write,
};
use crate::f2::storage::root::api::{CSiftChunkOpts, append_owned, check_granule_st, check_pg_st, f2e_append_chunk};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;

pub unsafe extern "C" fn sift_chunk_put_tids(
    s: *mut sift_pg_sys::pg::StringInfoData,
    tid: *const u64,
    n: c_int,
    cref: *mut CChunkRef,
    opt: *const CSiftChunkOpts,
) {
    unsafe {
        let mut bytes = Vec::new();
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            bytes = sift_rs_chunk_put_tids(
                opt_slice(tid, n.max(0) as usize),
                (*opt).tier,
                (*opt).alg,
                (*opt).framed,
                (*opt).framed_large,
                cref.as_mut(),
            )?;
            Ok(())
        });
        if st != SiftStatus::Ok {
            return check_granule_st(st, &eb);
        }
        append_owned(bytes, |data, err| f2e_append_chunk(s.cast(), data.as_ptr(), data.len(), false, err));
    }
}
pub unsafe extern "C" fn sift_chunk_tids_head(c: *const CChunk, n: c_int, w: c_int, out: *mut u64) {
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            if w <= 0 {
                return Ok(());
            }
            if (*c).body.is_null() || out.is_null() {
                return Err(crate::storage::common::corrupt_data("null _tid chunk body or output"));
            }
            sift_rs_chunk_tids_head(
                (*c).enc,
                opt_slice((*c).body.cast(), (*c).body_len as usize),
                n,
                sift_pg_base::guard::opt_slice_mut(out, w as usize),
            )
        })
    };
    check_granule_st(st, &eb);
}
pub unsafe extern "C" fn sift_skip_join(
    rel: *mut HostRel,
    src: *const *mut c_void,
    n: c_int,
    aux: *const sift_abi::handles::SiftAuxBudget,
    out: *mut sift_abi::handles::SiftPartBuf,
) -> bool {
    unsafe {
        if n <= 0 {
            return false;
        }
        let count = n as usize;
        let mut eb = SiftErrBuf::default();
        let mut bytes = Vec::new();
        let st = crate::guard::run_ffi(&mut eb, || {
            let mut parts = Vec::with_capacity(count);
            let mut ncols = 0u32;
            for i in 0..count {
                let p = (*src.add(i)).cast::<crate::f2::storage::abi::structs::CSiftPart>();
                let section = crate::f2::storage::part::base::api::sift_r3_part_read_section(
                    sift_pg_col::host::types::PartReader::borrow(&*rel, p)?,
                    sift_f2_wire::tags::SiftSectionTag::SecSkipIndex as u16,
                )?;
                parts.push((section, (*p).hdr().ngranules));
                ncols = ncols.max(u32::from((*p).hdr().ncols));
            }
            let (mut auto_cap, mut explicit_cap, mut off_max) = (0, 0, 0);
            f2e_skip_caps(aux.cast_mut(), &mut auto_cap, &mut explicit_cap, &mut off_max);
            bytes = sift_rs_skip_join(&parts, ncols, auto_cap, explicit_cap, off_max)?;
            Ok(())
        });
        let wrote = !bytes.is_empty();
        if st == SiftStatus::Ok && wrote {
            append_owned(bytes, |data, err| f2e_append_part(out.cast(), data.as_ptr(), data.len(), err));
        } else {
            drop(bytes);
            check_pg_st(st, &eb);
        }
        wrote
    }
}
pub unsafe extern "C" fn sift_scope_map_meas_write(
    out: *mut sift_pg_sys::pg::StringInfoData,
    maps: *const CMapMeasures,
) {
    unsafe {
        append_owned(sift_rs_scope_map_meas_write(maps.as_ref()), |data, err| {
            f2e_append_string(out.cast(), data.as_ptr(), data.len(), err)
        });
    }
}
pub unsafe extern "C" fn sift_scope_base_bins_write(out: *mut sift_pg_sys::pg::StringInfoData, bins: *const CBaseBins) {
    unsafe {
        append_owned(sift_rs_scope_base_bins_write(bins.as_ref()), |data, err| {
            f2e_append_string(out.cast(), data.as_ptr(), data.len(), err)
        });
    }
}
pub unsafe fn sift_scope_list_meas_write(out: &mut sift_pg_sys::pg::StringInfoData, lists: &CListMeasures) {
    unsafe {
        append_owned(sift_rs_scope_list_meas_write(lists), |data, err| {
            f2e_append_string(core::ptr::from_mut(out).cast(), data.as_ptr(), data.len(), err)
        });
    }
}
pub unsafe fn sift_prefix_derive(col: &CSiftColIn, n: c_int, cx: &mut CSiftPromoPrefix) -> bool {
    unsafe { sift_rs_prefix_derive(col, n, cx) }
}
pub unsafe extern "C" fn sift_promo_prefix_infer(
    col: *const CSiftColIn,
    n: c_int,
    dict: *const CDictEnc,
    out: *mut CColPromo,
) -> bool {
    unsafe {
        if (*col).kind != SIFT_CELL_STR as i32
            || (*col).s.is_null()
            || !(*col).dcode.is_null()
            || (*col).hint != SIFT_CHINT_AUTO
            || (*col).group1 > 0
        {
            return false;
        }
        if !sift_rs_promo_prefix_infer(&*col, n, dict.as_ref()) {
            return false;
        }
        *out =
            CColPromo { col: 0, kind: SIFT_PROMO_PREFIX_INT, _b3: 0, _b4: 0, orig_tag: SIFT_COLTAG_UNKNOWN, _tail: 0 };
        true
    }
}
pub unsafe extern "C" fn sift_prefix_put_head(s: *mut sift_pg_sys::pg::StringInfoData, cx: *const CSiftPromoPrefix) {
    unsafe {
        let h: [u8; 8] = [(*cx).plen, (*cx).min_digits, 0, 0, 0, 0, 0, 0];
        let prefix = &(&*cx).prefix[..usize::from((*cx).plen)];
        for (bytes, pad) in [(h.as_slice(), false), (prefix, true)] {
            let mut eb = SiftErrBuf::default();
            let st = f2e_append_chunk(s.cast(), bytes.as_ptr(), bytes.len(), pad, &mut eb);
            check_pg_st(st, &eb);
        }
    }
}
pub unsafe extern "C" fn sift_prefix_get_head(
    b: *const c_char,
    end: *const c_char,
    cx: *mut CSiftPromoPrefix,
) -> usize {
    let avail = if end >= b { (end as usize) - (b as usize) } else { 0 };
    let mut consumed = 0usize;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            let (prefix, used) = sift_rs_prefix_get_head(opt_slice(b.cast(), avail))?;
            cx.write(prefix);
            consumed = used;
            Ok(())
        })
    };
    check_granule_st(st, &eb);
    consumed
}
unsafe extern "C" {
    fn f2e_skip_caps(
        aux: *mut sift_abi::handles::SiftAuxBudget,
        auto_cap: *mut u64,
        explicit_cap: *mut u64,
        off_max: *mut u64,
    );
}
sift_pg_base::pg_status! {
    fn f2e_append_string(dst: *mut u8, data: *const u8, len: usize);
    fn f2e_append_part(dst: *mut u8, data: *const u8, len: usize);
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_2_scope_api: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([sift_scope_map_meas_write as *const (), sift_scope_base_bins_write as *const ()]);
