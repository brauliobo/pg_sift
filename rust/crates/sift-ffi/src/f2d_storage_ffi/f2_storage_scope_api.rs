//! Direct Rust C-ABI exports replacing `src/host_pg/f2_storage_pg.c`
//! (compressed-chunk filter pushdown, dynamic JSONB shredder, ALP/ALP-RD float
//! codecs, TID block codec, skip-index join, scope list-cube, scope measures,
//! prefix-int promotion, and OptStream v2 verification).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2_part_l0_ffi::cfilt_types::SiftCfTest;
use crate::f2d_storage_ffi::abi::{CColPromo, CDictEnc, pg_free};
use crate::f2d_storage_ffi::abi_structs::CSiftColIn;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::granule_abi::{CChunk, CChunkRef};
use crate::flip3_f2_storage::cfilt_cc_ffi::sift_rs_cf_cc_filter_live;
use crate::flip3_f2_storage::codec_ffi::sift_rs_cc_buf_free;
use crate::flip3_f2_storage::cube_list_ffi::{
    CListCubeCell, CListCubeGroup, CListCubeHdr, sift_rs_slc_builder_add, sift_rs_slc_builder_drop,
    sift_rs_slc_builder_finish, sift_rs_slc_builder_invalidate, sift_rs_slc_builder_new,
    sift_rs_slc_merge, sift_rs_slc_read_dict, sift_rs_slc_read_header, sift_rs_slc_read_key,
};
use crate::flip3_f2_storage::cube_meas_ffi::{
    CBaseBins, CListMeasures, CMapMeasures, sift_rs_scope_base_bins_read,
    sift_rs_scope_base_bins_write, sift_rs_scope_list_meas_read, sift_rs_scope_list_meas_write,
    sift_rs_scope_map_meas_read, sift_rs_scope_map_meas_write,
};
use crate::flip3_f2_storage::cube_opt_v2_ffi::{
    COptDirHdr, COptStreamFooter, sift_rs_opt_dir_read_footer, sift_rs_opt_verify_block,
};
use crate::flip3_f2_storage::granule_float_ffi::{
    CSiftAlpRd, sift_rs_alp_f8, sift_rs_alp_f8_sel, sift_rs_alp_put_bytes, sift_rs_alp_rd_f8,
    sift_rs_alp_rd_f8_sel, sift_rs_alp_rd_open,
};
use crate::flip3_f2_storage::granule_promo_ffi::{
    CSiftPromoPrefix, sift_rs_prefix_derive, sift_rs_prefix_get_head, sift_rs_promo_prefix_infer,
};
use crate::flip3_f2_storage::granule_tid_ffi::{sift_rs_chunk_put_tids, sift_rs_chunk_tids_head};
use crate::flip3_f2_storage::shred_dyn_ffi::{
    CSiftDynConfig, CSiftDynStats, CSiftDynValue, CSiftDynZone,
    sift_rs_dyn_builder_add_jsonb_bytes, sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_create,
    sift_rs_dyn_builder_drop, sift_rs_dyn_builder_end_row, sift_rs_dyn_builder_finish,
    sift_rs_dyn_builder_put_bool, sift_rs_dyn_builder_put_f64, sift_rs_dyn_builder_put_i64,
    sift_rs_dyn_builder_put_null, sift_rs_dyn_builder_put_raw_json, sift_rs_dyn_builder_put_str,
    sift_rs_dyn_deserialize, sift_rs_dyn_find_subcol, sift_rs_dyn_get_value,
    sift_rs_dyn_part_attno, sift_rs_dyn_part_drop, sift_rs_dyn_part_stats,
    sift_rs_dyn_reconstruct_jsonb, sift_rs_dyn_serialize, sift_rs_dyn_subcol_type_mask,
    sift_rs_dyn_subcol_zone,
};
use crate::flip3_f2_storage::skip_ffi::sift_rs_skip_join;
use crate::r3_f2_gp_ffi::granule_abi::sift_cc_rs_handle;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, sift_pg_raise_status};

use super::f2_storage_api::{
    CSiftChunkOpts, PgStringInfoData, RsHandle, append_and_free, append_bytes, check_granule_st,
    check_pg_st, handle_rs, read_scope_sec_bytes, wrap_mcxt_handle,
};

use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;

const SIFT_OPT_STREAM_RESTART: usize = 256;
const SIFT_CHINT_AUTO: u8 = 0;
const SIFT_PROMO_PREFIX_INT: u8 = 8;

unsafe fn finish_cc_buf(
    kind: i64,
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
            unsafe { check_granule_st(st, eb) };
        } else {
            unsafe { check_pg_st(st, eb) };
        }
    }
    unsafe { append_and_free(kind, out, ptr, len, cap, wrote) };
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
        sift_rs_chunk_put_tids(
            tid,
            n,
            (*opt).tier,
            (*opt).alg,
            (*opt).framed,
            (*opt).framed_large,
            cref.cast(),
            &mut ptr,
            &mut len,
            &mut cap,
            &mut eb,
        )
    };
    unsafe { finish_cc_buf(0, s, st, ptr, len, cap, true, &eb, true) };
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
    unsafe { check_granule_st(st, &eb) };
}

// ---- 5. Skip-Index Join Bridge ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_skip_join(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    aux: *const c_void,
    out: *mut c_void,
) -> bool {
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
            let p =
                unsafe { (*src.add(i)).cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>() };
            let mut slen = 0u64;
            let mut sptr = ptr::null_mut();
            let s = unsafe {
                crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section(
                    rel,
                    p.cast(),
                    sift_f2_wire::tags::SiftSectionTag::SecSkipIndex as u16,
                    &mut slen,
                    &mut sptr,
                    &mut eb,
                )
            };
            if s != SiftStatus::Ok {
                return s;
            }
            secs[i] = sptr.cast();
            lens[i] = slen;
            ngs[i] = unsafe { (*p).hdr.ngranules };
            ncols = ncols.max(unsafe { u32::from((*p).hdr.ncols) });
        }
        let mut cc = F2rCall::new();
        cc.i[0] = 1;
        cc.p[0] = aux.cast_mut();
        unsafe { cc.e_void(205) };
        unsafe {
            sift_rs_skip_join(
                secs.as_ptr(),
                lens.as_ptr(),
                ngs.as_ptr(),
                n,
                ncols,
                cc.u[0],
                cc.u[1],
                cc.u[2],
                &mut wrote,
                &mut ptr,
                &mut len,
                &mut cap,
                &mut eb,
            )
        }
    })();
    unsafe { finish_cc_buf(2, out, st, ptr, len, cap, wrote, &eb, false) }
}

// ---- 6. Scope List-Cube Bridge ----

unsafe extern "C" fn slc_builder_mcxt_cb(arg: *mut c_void) {
    let h = arg.cast::<RsHandle>();
    if !unsafe { (*h).rs }.is_null() {
        unsafe {
            sift_rs_slc_builder_drop((*h).rs);
            (*h).rs = ptr::null_mut();
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_builder_new(
    groups: *const CListCubeGroup,
    ngroups: u16,
) -> *mut c_void {
    let rs = unsafe { sift_rs_slc_builder_new(groups, ngroups) };
    unsafe { wrap_mcxt_handle(rs, slc_builder_mcxt_cb) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_builder_free(b: *mut c_void) {
    if !b.is_null() {
        unsafe { slc_builder_mcxt_cb(b) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_builder_invalidate(b: *mut c_void, group_idx: u8) {
    if !b.is_null() {
        unsafe { sift_rs_slc_builder_invalidate(handle_rs(b), group_idx) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_builder_add(
    b: *mut c_void,
    group_idx: u8,
    scope_key: i64,
    month: i32,
    strs: *const *const c_char,
    str_lens: *const u32,
    str_nulls: *const bool,
    vals: *const f64,
    val_nulls: *const bool,
) {
    if !b.is_null() {
        unsafe {
            sift_rs_slc_builder_add(
                handle_rs(b),
                group_idx,
                scope_key,
                month,
                strs,
                str_lens,
                str_nulls,
                vals,
                val_nulls,
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_builder_finish(b: *mut c_void, out: *mut c_void) -> bool {
    let mut wrote = false;
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_slc_builder_finish(
            handle_rs(b),
            &mut wrote,
            &mut ptr,
            &mut len,
            &mut cap,
            &mut eb,
        )
    };
    unsafe { finish_cc_buf(1, out, st, ptr, len, cap, wrote, &eb, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_slc_merge(
    src: *const *const c_void,
    nsrc: u32,
    out: *mut c_void,
) -> bool {
    if nsrc == 0 {
        return false;
    }
    let count = nsrc as usize;
    let mut eb = SiftErrBuf::zeroed();
    let (mut wrote, mut ptr, mut len, mut cap) = (false, ptr::null_mut(), 0usize, 0usize);
    let st = (|| -> SiftStatus {
        let (mut secs, mut lens) = (vec![ptr::null::<u8>(); count], vec![0u64; count]);
        for i in 0..count {
            let mut c = F2rCall::new();
            c.i[0] = 1;
            c.p[0] = unsafe { (*src.add(i)).cast_mut() };
            let s = unsafe { c.e(206, &mut eb) };
            if s != SiftStatus::Ok {
                for p in &secs {
                    if !p.is_null() {
                        unsafe { pg_free(p.cast_mut().cast()) };
                    }
                }
                return s;
            }
            secs[i] = c.p[1].cast();
            lens[i] = c.u[0];
        }
        let s = unsafe {
            sift_rs_slc_merge(
                secs.as_ptr(),
                lens.as_ptr(),
                nsrc,
                &mut wrote,
                &mut ptr,
                &mut len,
                &mut cap,
                &mut eb,
            )
        };
        for p in &secs {
            if !p.is_null() {
                unsafe { pg_free(p.cast_mut().cast()) };
            }
        }
        s
    })();
    unsafe { finish_cc_buf(1, out, st, ptr, len, cap, wrote, &eb, false) }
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
        unsafe { pg_free(buf.cast()) };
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
        unsafe { pg_free(buf.cast()) };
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
        unsafe { pg_free(buf.cast()) };
    }
    ok
}

// ---- 7. Scope Map/List Measure & Base-Bin Bridge ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_map_meas_write(out: *mut c_void, maps: *const CMapMeasures) {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe {
        sift_rs_scope_map_meas_write(maps, &mut ptr, &mut len, &mut cap);
        append_and_free(1, out, ptr, len, cap, true);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_map_meas_read(
    maps: *mut CMapMeasures,
    sec: *const c_void,
) -> bool {
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null() && unsafe { sift_rs_scope_map_meas_read(maps, buf, len) };
    if !buf.is_null() {
        unsafe { pg_free(buf.cast()) };
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_base_bins_write(out: *mut c_void, bins: *const CBaseBins) {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe {
        sift_rs_scope_base_bins_write(bins, &mut ptr, &mut len, &mut cap);
        append_and_free(1, out, ptr, len, cap, true);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_base_bins_read(
    bins: *mut CBaseBins,
    maps: *mut CMapMeasures,
    sec: *const c_void,
) -> bool {
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null() && unsafe { sift_rs_scope_base_bins_read(bins, maps, buf, len) };
    if !buf.is_null() {
        unsafe { pg_free(buf.cast()) };
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_list_meas_write(out: *mut c_void, lists: *const CListMeasures) {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe {
        sift_rs_scope_list_meas_write(lists, &mut ptr, &mut len, &mut cap);
        append_and_free(1, out, ptr, len, cap, true);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_list_meas_read(meta: *mut c_void, sec: *const c_void) -> bool {
    let mut c = F2rCall::new();
    c.i[0] = 2;
    c.p[0] = meta;
    unsafe { c.e_void(206) };
    let (buf, len) = unsafe { read_scope_sec_bytes(sec) };
    let ok = !buf.is_null()
        && unsafe {
            sift_rs_scope_list_meas_read(c.p[1].cast(), c.p[2].cast(), c.p[3].cast(), buf, len)
        };
    if !buf.is_null() {
        unsafe { pg_free(buf.cast()) };
    }
    ok
}

// ---- 8. Granule Prefix-Int Promotion Bridge ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_derive(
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
            ((*dict).p, (*dict).len, (*dict).n as u32)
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
            _head: 0,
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
        append_bytes(0, s, h.as_ptr(), 8, false);
        append_bytes(
            0,
            s,
            (*cx).prefix.as_ptr().cast(),
            usize::from((*cx).plen),
            true,
        );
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
    unsafe { check_granule_st(st, &eb) };
    consumed
}

// ---- 9. Scope OptStream v2 Directory Bridge ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_opt_dir_read_footer(
    opt_dir: *const c_void,
    expect_magic: u32,
    ft: *mut COptStreamFooter,
) -> bool {
    let mut hdr = [0u8; size_of::<COptDirHdr>()];
    let mut c = F2rCall::new();
    c.i[0] = 3;
    c.p[0] = opt_dir.cast_mut();
    c.p[1] = hdr.as_mut_ptr().cast();
    c.u[0] = 0;
    c.u[1] = hdr.len() as u64;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.e(206, &mut eb) };
    unsafe { check_pg_st(st, &eb) };
    if !c.b[0] {
        return false;
    }
    unsafe { sift_rs_opt_dir_read_footer(hdr.as_ptr(), hdr.len(), c.u[2], expect_magic, ft) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_opt_stream_verify_ranges(
    dir_sec: *const c_void,
    ft: *const COptStreamFooter,
    pay_end: u64,
    off_out: *mut u64,
) -> bool {
    let mut off = 0u64;
    let ft_ref = unsafe { &*ft };
    for b in 0..ft_ref.nrestarts {
        let mut roff = 0u64;
        let mut lens = [0u32; SIFT_OPT_STREAM_RESTART];
        let cnt = (SIFT_OPT_STREAM_RESTART as u32)
            .min(ft_ref.nframes - b * SIFT_OPT_STREAM_RESTART as u32);
        let mut eb = SiftErrBuf::zeroed();
        let mut c1 = F2rCall::new();
        c1.i[0] = 3;
        c1.p[0] = dir_sec.cast_mut();
        c1.p[1] = (&raw mut roff).cast();
        c1.u[0] = ft_ref.restarts_off + u64::from(b) * size_of::<u64>() as u64;
        c1.u[1] = size_of::<u64>() as u64;
        let st1 = unsafe { c1.e(206, &mut eb) };
        unsafe { check_pg_st(st1, &eb) };
        let mut c2 = F2rCall::new();
        c2.i[0] = 3;
        c2.p[0] = dir_sec.cast_mut();
        c2.p[1] = lens.as_mut_ptr().cast();
        c2.u[0] = ft_ref.lengths_off
            + u64::from(b) * (SIFT_OPT_STREAM_RESTART as u64) * size_of::<u32>() as u64;
        c2.u[1] = u64::from(cnt) * size_of::<u32>() as u64;
        let st2 = unsafe { c2.e(206, &mut eb) };
        unsafe { check_pg_st(st2, &eb) };
        if !unsafe { sift_rs_opt_verify_block(roff, lens.as_ptr(), cnt, pay_end, &mut off) } {
            return false;
        }
    }
    unsafe { *off_out = off };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_opt_stream_verify_v2(
    pay_sec: *const c_void,
    opt_dir: *const c_void,
    expect_magic: u32,
) -> bool {
    let mut c = F2rCall::new();
    c.i[0] = 4;
    c.p[0] = pay_sec.cast_mut();
    unsafe { c.e_void(206) };
    let pay_len = c.u[0];
    if pay_len == 0 {
        return true;
    }
    let mut ft: COptStreamFooter = unsafe { zeroed() };
    let mut off = 0u64;
    unsafe {
        sift_opt_dir_read_footer(opt_dir, expect_magic, &mut ft)
            && sift_opt_stream_verify_ranges(opt_dir, &ft, pay_len, &mut off)
            && off == pay_len
    }
}
