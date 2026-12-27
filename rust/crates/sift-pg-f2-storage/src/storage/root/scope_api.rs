//! Direct Rust C-ABI exports replacing `src/host_pg/f2_storage_pg.c`
//! (compressed-chunk filter pushdown, dynamic JSONB shredder, ALP/ALP-RD float
//! codecs, TID block codec, skip-index join, scope list-cube, scope measures,
//! prefix-int promotion, and OptStream v2 verification).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{CColPromo, CDictEnc, pg_free};
use crate::f2::storage::abi::granule::{CChunk, CChunkRef};
use crate::f2::storage::abi::structs::CSiftColIn;
use crate::f2::storage::codec::core::sift_rs_cc_buf_free;
use crate::f2::storage::codec::granule_promo::{
    CSiftPromoPrefix, sift_rs_prefix_derive, sift_rs_prefix_get_head, sift_rs_promo_prefix_infer,
};
use crate::f2::storage::codec::granule_tid::{sift_rs_chunk_put_tids, sift_rs_chunk_tids_head};
use crate::f2::storage::codec::skip::sift_rs_skip_join;
use crate::f2::storage::cube::list::{
    CListCubeCell, CListCubeGroup, CListCubeHdr, sift_rs_slc_merge, sift_rs_slc_read_dict,
    sift_rs_slc_read_header, sift_rs_slc_read_key,
};
use crate::f2::storage::cube::meas::{
    CBaseBins, CListMeasures, CMapMeasures, sift_rs_scope_base_bins_read,
    sift_rs_scope_base_bins_write, sift_rs_scope_list_meas_read, sift_rs_scope_list_meas_write,
    sift_rs_scope_map_meas_read, sift_rs_scope_map_meas_write,
};
use crate::f2::storage::cube::opt_v2::{
    COptDirHdr, COptStreamFooter, sift_rs_opt_dir_read_footer, sift_rs_opt_verify_block,
};

use crate::f2::storage::root::api::{
    AppendFn, CSiftChunkOpts, append_and_free, append_bytes, append_chunk, check_granule_st,
    check_pg_st, read_scope_sec_bytes,
};

use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;

use crate::f2::storage::abi::consts::{
    SIFT_CHINT_AUTO, SIFT_OPT_STREAM_RESTART, SIFT_PROMO_PREFIX_INT,
};

unsafe fn finish_cc_buf(
    append: AppendFn,
    out: *mut c_void,
    st: SiftStatus,
    ptr: *mut u8,
    len: usize,
    cap: usize,
    wrote: bool,
    eb: &SiftErrBuf,
    granule: bool,
) -> bool {
    if st != SiftStatus::Ok {
        unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
        if granule {
            check_granule_st(st, eb);
        } else {
            check_pg_st(st, eb);
        }
    }
    unsafe { append_and_free(append, out, ptr, len, cap, wrote) };
    wrote
}

// ---- 4. Granule _tid Block Bridge ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_put_tids(
    s: *mut c_void,
    tid: *const u64,
    n: c_int,
    cref: *mut CChunkRef,
    opt: *const CSiftChunkOpts,
) {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_chunk_put_tids(
                tid,
                n,
                (*opt).tier,
                (*opt).alg,
                (*opt).framed,
                (*opt).framed_large,
                cref,
                &mut ptr,
                &mut len,
                &mut cap,
            )
        })
    };
    unsafe { finish_cc_buf(append_chunk, s, st, ptr, len, cap, true, &eb, true) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_tids_head(c: *const CChunk, n: c_int, w: c_int, out: *mut u64) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_chunk_tids_head(
            (*c).enc,
            (*c).body.cast(),
            (*c).body_len,
            n,
            w,
            out,
            &mut eb,
        )
    };
    check_granule_st(st, &eb);
}

// ---- 5. Skip-Index Join Bridge ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_join(
    rel: *mut HostRel,
    src: *const *mut c_void,
    n: c_int,
    aux: *const c_void,
    out: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n <= 0 {
            return false;
        }
        let count = n as usize;
        let mut eb = SiftErrBuf::zeroed();
        let (mut wrote, mut ptr, mut len, mut cap) = (false, ptr::null_mut(), 0usize, 0usize);
        let st = (|| -> SiftStatus {
            let (mut secs, mut lens, mut ngs) = (
                vec![ptr::null::<u8>(); count],
                vec![0u64; count],
                vec![0u32; count],
            );
            let mut ncols = 0u32;
            for i in 0..count {
                let p = (*src.add(i)).cast::<crate::f2::storage::abi::structs::CSiftPart>();
                let mut slen = 0u64;
                let mut sptr = ptr::null_mut();
                let s = crate::f2::storage::part::base::read::sift_r3_part_read_section(
                    rel,
                    p,
                    sift_f2_wire::tags::SiftSectionTag::SecSkipIndex as u16,
                    &mut slen,
                    &mut sptr,
                    &mut eb,
                );
                if s != SiftStatus::Ok {
                    return s;
                }
                secs[i] = sptr.cast();
                lens[i] = slen;
                ngs[i] = (*p).hdr.ngranules;
                ncols = ncols.max(u32::from((*p).hdr.ncols));
            }
            let mut auto_cap = 0;
            let mut explicit_cap = 0;
            let mut off_max = 0;

            f2e_skip_caps(
                aux.cast_mut(),
                &mut auto_cap,
                &mut explicit_cap,
                &mut off_max,
            );

            sift_rs_skip_join(
                secs.as_ptr(),
                lens.as_ptr(),
                ngs.as_ptr(),
                n,
                ncols,
                auto_cap,
                explicit_cap,
                off_max,
                &mut wrote,
                &mut ptr,
                &mut len,
                &mut cap,
                &mut eb,
            )
        })();
        finish_cc_buf(f2e_append_part, out, st, ptr, len, cap, wrote, &eb, false)
    }
}

// ---- 6. Scope List-Cube Bridge ----

pub unsafe extern "C" fn sift_slc_merge(
    src: *const *const c_void,
    nsrc: u32,
    out: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if nsrc == 0 {
            return false;
        }
        let count = nsrc as usize;
        let mut eb = SiftErrBuf::zeroed();
        let (mut wrote, mut ptr, mut len, mut cap) = (false, ptr::null_mut(), 0usize, 0usize);
        let st = (|| -> SiftStatus {
            let (mut secs, mut lens) = (vec![ptr::null::<u8>(); count], vec![0u64; count]);
            for i in 0..count {
                let mut data_out = ptr::null_mut();
                let mut length_out = 0;
                let s = f2e_scope_list(
                    (*src.add(i)).cast_mut(),
                    &mut data_out,
                    &mut length_out,
                    &mut eb,
                );
                if s != SiftStatus::Ok {
                    for p in &secs {
                        if !p.is_null() {
                            pg_free(p.cast_mut());
                        }
                    }
                    return s;
                }
                secs[i] = data_out.cast();
                lens[i] = length_out;
            }
            let s = sift_rs_slc_merge(
                secs.as_ptr(),
                lens.as_ptr(),
                nsrc,
                &mut wrote,
                &mut ptr,
                &mut len,
                &mut cap,
                &mut eb,
            );
            for p in &secs {
                if !p.is_null() {
                    pg_free(p.cast_mut());
                }
            }
            s
        })();
        finish_cc_buf(f2e_append_string, out, st, ptr, len, cap, wrote, &eb, false)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_read_header(
    sec: *const c_void,
    hdr: *mut CListCubeHdr,
    groups: *mut CListCubeGroup,
) -> bool {
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null() && unsafe { sift_rs_slc_read_header(buf, len, hdr, groups) };
    if !buf.is_null() {
        unsafe { pg_free(buf) };
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_read_dict(
    sec: *const c_void,
    _hdr: *const CListCubeHdr,
    offs_out: *mut *mut u32,
    data_out: *mut *mut c_char,
) -> bool {
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null() && unsafe { sift_rs_slc_read_dict(buf, len, offs_out, data_out) };
    if !buf.is_null() {
        unsafe { pg_free(buf) };
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_read_key(
    sec: *const c_void,
    _hdr: *const CListCubeHdr,
    scope_key: i64,
    cells_out: *mut *mut CListCubeCell,
    ncells_out: *mut u32,
) -> bool {
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null()
        && unsafe { sift_rs_slc_read_key(buf, len, scope_key, cells_out, ncells_out) };
    if !buf.is_null() {
        unsafe { pg_free(buf) };
    }
    ok
}

// ---- 7. Scope Map/List Measure & Base-Bin Bridge ----

pub unsafe extern "C" fn sift_scope_map_meas_write(out: *mut c_void, maps: *const CMapMeasures) {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe {
        sift_rs_scope_map_meas_write(maps, &mut ptr, &mut len, &mut cap);
        append_and_free(f2e_append_string, out, ptr, len, cap, true);
    }
}

pub unsafe extern "C" fn sift_scope_map_meas_read(
    maps: *mut CMapMeasures,
    sec: *const c_void,
) -> bool {
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null() && unsafe { sift_rs_scope_map_meas_read(maps, buf, len) };
    if !buf.is_null() {
        unsafe { pg_free(buf) };
    }
    ok
}

pub unsafe extern "C" fn sift_scope_base_bins_write(out: *mut c_void, bins: *const CBaseBins) {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe {
        sift_rs_scope_base_bins_write(bins, &mut ptr, &mut len, &mut cap);
        append_and_free(f2e_append_string, out, ptr, len, cap, true);
    }
}

pub unsafe extern "C" fn sift_scope_base_bins_read(
    bins: *mut CBaseBins,
    maps: *mut CMapMeasures,
    sec: *const c_void,
) -> bool {
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null() && unsafe { sift_rs_scope_base_bins_read(bins, maps, buf, len) };
    if !buf.is_null() {
        unsafe { pg_free(buf) };
    }
    ok
}

pub unsafe extern "C" fn sift_scope_list_meas_write(out: *mut c_void, lists: *const CListMeasures) {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe {
        sift_rs_scope_list_meas_write(lists, &mut ptr, &mut len, &mut cap);
        append_and_free(f2e_append_string, out, ptr, len, cap, true);
    }
}

pub unsafe extern "C" fn sift_scope_list_meas_read(meta: *mut c_void, sec: *const c_void) -> bool {
    let mut lists = ptr::null_mut();
    let mut maps = ptr::null_mut();
    let mut bins = ptr::null_mut();
    unsafe { f2e_scope_measures(meta, &mut lists, &mut maps, &mut bins) };
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null()
        && unsafe {
            sift_rs_scope_list_meas_read(lists.cast(), maps.cast(), bins.cast(), buf, len)
        };
    if !buf.is_null() {
        unsafe { pg_free(buf) };
    }
    ok
}

// ---- 8. Granule Prefix-Int Promotion Bridge ----

pub unsafe fn sift_prefix_derive(
    col: *const CSiftColIn,
    n: c_int,
    cx: *mut CSiftPromoPrefix,
) -> bool {
    unsafe { sift_rs_prefix_derive((*col).s, (*col).slen, (*col).isnull, (*col).tag, n, cx) }
}

#[unsafe(no_mangle)]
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
        let (dp, dlen, dn) = if dict.is_null() {
            (ptr::null(), ptr::null(), 0)
        } else {
            ((*dict).p, (*dict).len, (*dict).n)
        };
        if !sift_rs_promo_prefix_infer(
            (*col).s,
            (*col).slen,
            (*col).isnull,
            (*col).tag,
            n,
            dp,
            dlen,
            dn,
        ) {
            return false;
        }
        *out = CColPromo {
            col: 0,
            kind: SIFT_PROMO_PREFIX_INT,
            _b3: 0,
            _b4: 0,
            orig_tag: SIFT_COLTAG_UNKNOWN,
            _tail: 0,
        };
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_put_head(s: *mut c_void, cx: *const CSiftPromoPrefix) {
    let h: [u8; 8] = unsafe { [(*cx).plen, (*cx).min_digits, 0, 0, 0, 0, 0, 0] };
    unsafe {
        append_bytes(s, h.as_ptr(), 8, false);
        append_bytes(s, (*cx).prefix.as_ptr(), usize::from((*cx).plen), true);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_get_head(
    b: *const c_char,
    end: *const c_char,
    cx: *mut CSiftPromoPrefix,
) -> usize {
    let avail = if end >= b {
        (end as usize) - (b as usize)
    } else {
        0
    };
    let mut consumed = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_rs_prefix_get_head(b.cast(), avail, cx, &mut consumed, &mut eb) };
    check_granule_st(st, &eb);
    consumed
}

// ---- 9. Scope OptStream v2 Directory Bridge ----

pub unsafe extern "C" fn sift_opt_dir_read_footer(
    opt_dir: *const c_void,
    expect_magic: u32,
    ft: *mut COptStreamFooter,
) -> bool {
    let mut hdr = [0u8; size_of::<COptDirHdr>()];
    let mut size_out = 0;
    let mut valid_out = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        f2e_scope_read(
            opt_dir.cast_mut(),
            hdr.as_mut_ptr().cast(),
            0,
            hdr.len() as u64,
            &mut size_out,
            &mut valid_out,
            &mut eb,
        )
    };
    check_pg_st(st, &eb);
    if !valid_out {
        return false;
    }
    unsafe { sift_rs_opt_dir_read_footer(hdr.as_ptr(), hdr.len(), size_out, expect_magic, ft) }
}

pub unsafe extern "C" fn sift_opt_stream_verify_ranges(
    dir_sec: *const c_void,
    ft: *const COptStreamFooter,
    pay_end: u64,
    off_out: *mut u64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut off = 0u64;
        let ft_ref = &*ft;
        for b in 0..ft_ref.nrestarts {
            let mut roff = 0u64;
            let mut lens = [0u32; SIFT_OPT_STREAM_RESTART as usize];
            let cnt = SIFT_OPT_STREAM_RESTART.min(ft_ref.nframes - b * SIFT_OPT_STREAM_RESTART);
            let mut eb = SiftErrBuf::zeroed();
            let mut restart_size = 0;
            let mut restart_valid = false;
            let st1 = f2e_scope_read(
                dir_sec.cast_mut(),
                (&raw mut roff).cast(),
                ft_ref.restarts_off + u64::from(b) * size_of::<u64>() as u64,
                size_of::<u64>() as u64,
                &mut restart_size,
                &mut restart_valid,
                &mut eb,
            );
            check_pg_st(st1, &eb);
            let mut lengths_size = 0;
            let mut lengths_valid = false;
            let st2 = f2e_scope_read(
                dir_sec.cast_mut(),
                lens.as_mut_ptr().cast(),
                ft_ref.lengths_off
                    + u64::from(b) * (SIFT_OPT_STREAM_RESTART as u64) * size_of::<u32>() as u64,
                u64::from(cnt) * size_of::<u32>() as u64,
                &mut lengths_size,
                &mut lengths_valid,
                &mut eb,
            );
            check_pg_st(st2, &eb);
            if !sift_rs_opt_verify_block(roff, lens.as_ptr(), cnt, pay_end, &mut off) {
                return false;
            }
        }
        *off_out = off;
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_opt_stream_verify_v2(
    pay_sec: *const c_void,
    opt_dir: *const c_void,
    expect_magic: u32,
) -> bool {
    let mut length_out = 0;
    unsafe { f2e_scope_length(pay_sec.cast_mut(), &mut length_out) };
    let pay_len = length_out;
    if pay_len == 0 {
        return true;
    }
    let mut ft = COptStreamFooter::default();
    let mut off = 0u64;
    unsafe {
        sift_opt_dir_read_footer(opt_dir, expect_magic, &mut ft)
            && sift_opt_stream_verify_ranges(opt_dir, &ft, pay_len, &mut off)
            && off == pay_len
    }
}

unsafe extern "C" {
    fn f2e_scope_length(section: *mut c_void, length: *mut u64);
    fn f2e_scope_read(
        section: *mut c_void,
        data: *mut c_void,
        offset: u64,
        length: u64,
        size: *mut u64,
        valid: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_scope_measures(
        meta: *mut c_void,
        lists: *mut *mut c_void,
        maps: *mut *mut c_void,
        bins: *mut *mut c_void,
    );
    fn f2e_scope_list(
        meta: *mut c_void,
        data: *mut *mut c_void,
        length: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_skip_caps(
        aux: *mut c_void,
        auto_cap: *mut u64,
        explicit_cap: *mut u64,
        off_max: *mut u64,
    );
    fn f2e_append_string(
        dst: *mut c_void,
        data: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_append_part(
        dst: *mut c_void,
        data: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl2C([*const core::ffi::c_void; 9]);
unsafe impl Sync for SiftFnTbl2C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_2_scope_api: SiftFnTbl2C = SiftFnTbl2C([
    sift_slc_merge as *const core::ffi::c_void,
    sift_scope_map_meas_write as *const core::ffi::c_void,
    sift_scope_map_meas_read as *const core::ffi::c_void,
    sift_scope_base_bins_write as *const core::ffi::c_void,
    sift_scope_base_bins_read as *const core::ffi::c_void,
    sift_scope_list_meas_write as *const core::ffi::c_void,
    sift_scope_list_meas_read as *const core::ffi::c_void,
    sift_opt_dir_read_footer as *const core::ffi::c_void,
    sift_opt_stream_verify_ranges as *const core::ffi::c_void,
]);
