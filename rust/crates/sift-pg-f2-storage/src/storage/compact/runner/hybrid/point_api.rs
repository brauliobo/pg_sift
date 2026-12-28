use crate::f2::storage::abi::base::{
    CGranuleDesc, CPartBuf, CPartDict, pg_alloc, pg_free, sift_f2d_current_mcxt,
    sift_f2d_mcxt_delete, sift_f2d_mcxt_reset, sift_f2d_mcxt_switch,
};
use crate::f2::storage::abi::consts::{
    SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_POINT_MAX_COMP, SIFT_POINT_ROW_BITS,
};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPart};
use crate::f2::storage::compact::hybrid::dict::{
    SiftRsHybRebuildPointDirFullArgs, sift_rs_hyb_rebuild_point_dir_full,
};
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_pack_str_dict_flat;
use crate::f2::storage::compact::sink::CSiftGranuleView;
use crate::f2::storage::granule::dec::exports::{sift_chunk_close, sift_str_own_free};
use crate::f2::storage::part::point_dir::candidates::sift_point_dir_open;
use crate::f2::storage::part::point_dir::{
    CPointCol, CPointDir, sift_point_col_bytes, sift_point_col_put, sift_point_dir_fits,
};
use crate::storage::compact::runner::hybrid::dict_api::{
    CSiftChunk, CSiftPartDicts, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD,
};
use crate::storage::compact::runner::pg_try::{pg_try, pg_try_void};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::ffi::CStringInfoData;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
#[inline]
unsafe fn sift_part_dict_load(
    rel: *mut HostRel,
    part: *const CSiftPart,
    col: c_int,
    kind: c_int,
) -> *const CPartDict {
    (unsafe { crate::host::sift_part_dict_load(rel.cast(), part, col, kind) }).cast()
}
#[inline]
unsafe fn sift_granule_open(
    rel: *mut HostRel,
    rec: *const c_char,
    len: u32,
    gd: *const CGranuleDesc,
) -> CSiftGranuleView {
    unsafe {
        {
            let _r = crate::host::sift_granule_open(rel, rec, len, gd.cast());
            core::ptr::read((&raw const _r))
        }
    }
}
use crate::f2::storage::compact::sink::sift_granule_open_part;
#[inline]
pub(crate) unsafe fn sift_part_read_granule_cols(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd_out: *mut CGranuleDesc,
) -> *mut c_char {
    unsafe {
        crate::host::sift_part_read_granule_cols(rel.cast(), part.cast(), g, want, gd_out.cast())
    }
}
#[inline]
unsafe fn sift_granule_ints(
    v: *const CSiftGranuleView,
    col: c_int,
    dst: *mut i64,
    nulls: *mut bool,
) {
    unsafe { crate::host::sift_granule_ints(v, col, dst, nulls) };
}
#[inline]
unsafe fn sift_chunk_open(v: *const CSiftGranuleView, col_idx: c_int, ch: *mut CSiftChunk) {
    unsafe { crate::host::sift_chunk_open(v.cast(), col_idx, ch.cast()) };
}
#[inline]
unsafe fn sift_chunk_strs_own(
    ch: *const CSiftChunk,
    from: c_int,
    n: c_int,
    sp: *mut *const c_char,
    slen: *mut u32,
    own: *mut [u8; 24],
) {
    unsafe { crate::host::sift_chunk_strs_own(ch.cast(), from, n, sp, slen, own.cast()) };
}
use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_stringinfo_init;
#[inline]
pub const fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}
#[inline]
fn point_hash_bytes(p: *const c_char, mut len: u32) -> u64 {
    unsafe {
        let mut b = p.cast::<u8>();
        let mut h = fmix64(u64::from(len));
        while len >= 8 {
            let mut w = 0u64;
            ptr::copy_nonoverlapping(b, (&raw mut w).cast::<u8>(), 8);
            b = b.add(8);
            h = fmix64(h ^ w);
            len -= 8;
        }
        if len > 0 {
            let mut w = 0u64;
            ptr::copy_nonoverlapping(b, (&raw mut w).cast::<u8>(), len as usize);
            h = fmix64(h ^ w);
        }
        h
    }
}
#[inline]
const fn point_hash_combine(h: u64, x: u64) -> u64 {
    let rhs = x
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(h << 6)
        .wrapping_add(h >> 2);
    fmix64(h ^ rhs)
}
unsafe fn build_point_rew_dicts(
    h: &CSiftHybridCtx,
    pd: *const CPointDir,
    cx: *mut HostMemCtx,
) -> *mut CSiftPartDicts {
    unsafe {
        let dp = &h.dp;
        let dom = dp.dominant as usize;
        let nc = (*h.spec).ncols.max(0) as usize;
        let seen = pg_alloc(ptr::null_mut(), nc.max(1), true);
        let (mut n, pdr) = (0usize, &*pd);
        let old = sift_f2d_mcxt_switch(cx);
        for k in 0..usize::from(pdr.hdr.ncols) {
            let col = &pdr.cols[k];
            for i in 0..usize::from(col.nleaves) {
                let c = usize::from(col.leaves[i]);
                if c < nc
                    && *seen.add(c) == 0
                    && *(*h.spec).kinds.add(c) == 2
                    && (!(*dp.dicts.add(c)).is_null() || !(*dp.fsst_raw.add(c)).is_null())
                {
                    *seen.add(c) = 1;
                    n += 1;
                }
            }
        }
        if n == 0 {
            sift_f2d_mcxt_switch(old);
            pg_free(seen);
            return ptr::null_mut();
        }
        let ds =
            pg_alloc(ptr::null_mut(), size_of::<CSiftPartDicts>(), true).cast::<CSiftPartDicts>();
        (*ds).d = pg_alloc(ptr::null_mut(), n * size_of::<CPartDict>(), true).cast();
        for c in 0..nc {
            if *seen.add(c) == 0 {
                continue;
            }
            if !(*dp.dicts.add(c)).is_null() {
                let idx = (*ds).n as usize;
                (*ds).n += 1;
                let d = &mut *(*ds).d.add(idx);
                d.col = c as u16;
                d.kind = SIFT_DICT_KIND_STR as u8;
                d.n = (*(*dp.dicts.add(c))).n;
                pg_result(h.rel, || {
                    sift_rs_hyb_pack_str_dict_flat(*dp.dicts.add(c), &mut d.off, &mut d.bytes)
                });
            } else if !(*dp.fsst_raw.add(c)).is_null() {
                let kind = if *dp.is_zstd.add(c) {
                    SIFT_DICT_KIND_ZSTD
                } else {
                    SIFT_DICT_KIND_FSST
                };
                let s = sift_part_dict_load(
                    h.rel,
                    (*h.in_parts.add(dom)).part,
                    c as i32,
                    c_int::from(kind),
                );
                if !s.is_null() {
                    let idx = (*ds).n as usize;
                    (*ds).n += 1;
                    *(*ds).d.add(idx) = *s;
                }
            }
        }
        sift_f2d_mcxt_switch(old);
        pg_free(seen);
        if (*ds).n > 0 { ds } else { ptr::null_mut() }
    }
}
pub(crate) struct HybPointColCollectTryArgs<'a0> {
    pub(crate) hx_p: *const c_void,
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) ng: u32,
    pub(crate) rew_dicts_p: *mut c_void,
    pub(crate) pcx_p: *mut c_void,
    pub(crate) src: *const CPointCol,
    pub(crate) want: *mut bool,
    pub(crate) raw_h: *mut u64,
    pub(crate) raw_r: *mut u32,
    pub(crate) nseen_out: &'a0 mut u32,
}
pub(crate) unsafe fn hyb_point_col_collect_try(
    HybPointColCollectTryArgs {
        hx_p,
        grans,
        ng,
        rew_dicts_p,
        pcx_p,
        src,
        want,
        raw_h,
        raw_r,
        nseen_out,
    }: HybPointColCollectTryArgs<'_>,
) -> Result<(), SiftError> {
    let nseen = unsafe {
        pg_try(move || {
            let hx = &*hx_p.cast::<CSiftHybridCtx>();
            let pcx = pcx_p.cast::<HostMemCtx>();
            let sr = &*src;
            let (nleaves, mut nseen) = (usize::from(sr.nleaves), 0u32);
            for g in 0..ng {
                let og = &*grans.add(g as usize);
                let gr_rows = u32::from(og.gd.nrows);
                let old = sift_f2d_mcxt_switch(pcx);
                let mut v = if !og.rec.is_null() {
                    let mut gv = sift_granule_open(hx.rel, og.rec, og.gd.data_len, &og.gd);
                    gv.dicts = rew_dicts_p.cast();
                    gv
                } else {
                    let mut gd: CGranuleDesc = FromZeros::new_zeroed();
                    let part = (*hx.in_parts.add(usize::from(og.src_part)))
                        .part
                        .cast::<CSiftPart>();
                    let rec = sift_part_read_granule_cols(hx.rel, part, og.src_g, want, &mut gd);
                    sift_granule_open_part(hx.rel, part, rec, gd.data_len, &gd)
                };
                let _ = &mut v;
                let mut ints: [*mut i64; SIFT_POINT_MAX_COMP] =
                    [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut sp_arr: [*mut *const c_char; SIFT_POINT_MAX_COMP] =
                    [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut slen: [*mut u32; SIFT_POINT_MAX_COMP] =
                    [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut nulls: [*mut bool; SIFT_POINT_MAX_COMP] =
                    [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut chs: [CSiftChunk; SIFT_POINT_MAX_COMP] = FromZeros::new_zeroed();
                let mut own: [[u8; 24]; SIFT_POINT_MAX_COMP] = [[0; 24]; SIFT_POINT_MAX_COMP];
                let mut ch_open = [false; SIFT_POINT_MAX_COMP];
                let mut nn_pos = [0usize; SIFT_POINT_MAX_COMP];
                for i in 0..nleaves {
                    let leaf = usize::from(sr.leaves[i]);
                    nulls[i] = pg_alloc(ptr::null_mut(), (gr_rows.max(1)) as usize, true).cast();
                    if *(*hx.spec).kinds.add(leaf) == (SIFT_CELL_INT as i32) {
                        ints[i] = pg_alloc(
                            ptr::null_mut(),
                            (gr_rows.max(1) as usize) * size_of::<i64>(),
                            false,
                        )
                        .cast();
                        sift_granule_ints(&v, leaf as i32, ints[i], nulls[i]);
                    } else {
                        sift_chunk_open(&v, (leaf + 1) as i32, &mut chs[i]);
                        ch_open[i] = true;
                        let flags = (*chs[i].r#ref).flags;
                        if (flags & SIFT_CHUNK_ALL_NULL) != 0 {
                            ptr::write_bytes(nulls[i], 1, gr_rows as usize);
                        } else {
                            if (flags & SIFT_CHUNK_ALL_VALID) == 0 && !chs[i].validity.is_null() {
                                for r in 0..gr_rows as usize {
                                    let bit = (*chs[i].validity.add(r >> 3) >> (r & 7)) & 1;
                                    *nulls[i].add(r) = bit == 0;
                                }
                            }
                            if chs[i].nnonnull > 0 {
                                let nn = chs[i].nnonnull as usize;
                                sp_arr[i] = pg_alloc(
                                    ptr::null_mut(),
                                    nn * size_of::<*const c_char>(),
                                    false,
                                )
                                .cast();
                                slen[i] =
                                    pg_alloc(ptr::null_mut(), nn * size_of::<u32>(), false).cast();
                                sift_chunk_strs_own(
                                    &chs[i],
                                    0,
                                    nn as i32,
                                    sp_arr[i],
                                    slen[i],
                                    &mut own[i],
                                );
                            }
                        }
                    }
                }
                for r in 0..gr_rows {
                    let ru = r as usize;
                    let (mut h, mut ok) = (0u64, true);
                    for i in 0..nleaves {
                        if *nulls[i].add(ru) {
                            ok = false;
                            continue;
                        }
                        let leaf = usize::from(sr.leaves[i]);
                        let x = if *(*hx.spec).kinds.add(leaf) == (SIFT_CELL_INT as i32) {
                            fmix64(*ints[i].add(ru) as u64)
                        } else {
                            let p = nn_pos[i];
                            nn_pos[i] = p + 1;
                            point_hash_bytes(*sp_arr[i].add(p), *slen[i].add(p))
                        };
                        if ok {
                            h = if i == 0 { x } else { point_hash_combine(h, x) };
                        }
                    }
                    if ok {
                        *raw_h.add(nseen as usize) = h;
                        *raw_r.add(nseen as usize) = (g << SIFT_POINT_ROW_BITS) | r;
                        nseen += 1;
                    }
                }
                for i in 0..nleaves {
                    sift_str_own_free(own[i].as_mut_ptr().cast());
                    if ch_open[i] {
                        sift_chunk_close((&raw mut chs[i]).cast());
                    }
                }
                sift_f2d_mcxt_switch(old);
                sift_f2d_mcxt_reset(pcx);
            }
            nseen
        })?
    };
    *nseen_out = nseen;
    Ok(())
}
pub(crate) struct HybPointColPutTryArgs {
    pub(crate) raw_h: *const u64,
    pub(crate) raw_r: *const u32,
    pub(crate) nseen: u32,
    pub(crate) part_bytes: u64,
    pub(crate) spent_inout: *mut u64,
    pub(crate) body_p: *mut c_void,
    pub(crate) src: *const CPointCol,
    pub(crate) col_out: *mut CPointCol,
    pub(crate) kept_out: *mut bool,
}
pub(crate) unsafe fn hyb_point_col_put_try(
    HybPointColPutTryArgs {
        raw_h,
        raw_r,
        nseen,
        part_bytes,
        spent_inout,
        body_p,
        src,
        col_out,
        kept_out,
    }: HybPointColPutTryArgs,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_void(move || {
            let cost = sift_point_col_bytes(nseen);
            *kept_out = false;
            if sift_point_dir_fits(*spent_inout, cost, part_bytes, 0) {
                *col_out = *src;
                sift_point_col_put(raw_h, raw_r, nseen, body_p, col_out);
                *spent_inout += cost;
                *kept_out = true;
            }
        })
    }
}
pub unsafe fn sift_hybrid_rebuild_point_dir(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    nrows: u64,
    part_bytes: u64,
    out: &mut CPartBuf,
) -> bool {
    unsafe {
        let h = &*hx;
        let dom_part = (*h.in_parts.add(h.dp.dominant as usize)).part;
        let cur = sift_f2d_current_mcxt();
        let pd = sift_point_dir_open(h.rel, dom_part, cur);
        if pd.is_null() {
            return false;
        }
        let dcx = sift_mem_allocset_create(cur, c"sift hybrid point dicts".as_ptr());
        let pcx = sift_mem_allocset_create(cur, c"sift hybrid point gran".as_ptr());
        let rew_dicts = build_point_rew_dicts(&*hx, pd, dcx);
        let mut body: CStringInfoData = FromZeros::new_zeroed();
        sift_f2c_stringinfo_init(&mut body);
        let ok = pg_result_out(h.rel, false, |ok_out| {
            sift_rs_hyb_rebuild_point_dir_full(SiftRsHybRebuildPointDirFullArgs {
                hx_opaque: hx.cast(),
                in_parts: h.in_parts,
                ngens: h.ngens,
                spec: h.spec,
                pd,
                grans,
                ng,
                nrows,
                part_bytes,
                rew_dicts: rew_dicts.cast(),
                pcx: pcx.cast(),
                body: (&raw mut body).cast(),
                body_data: (&raw const body.data).cast(),
                body_len: &body.len,
                out_buf: out,
                ok_out,
            })
        });
        pg_free(body.data);
        sift_f2d_mcxt_delete(pcx);
        sift_f2d_mcxt_delete(dcx);
        pg_free(pd);
        ok
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
