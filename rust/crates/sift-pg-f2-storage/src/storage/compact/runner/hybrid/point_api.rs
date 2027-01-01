use crate::f2::storage::abi::base::{
    CGranuleDesc, CPartBuf, CPartDict, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset,
};
use crate::f2::storage::abi::consts::{
    SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_POINT_MAX_COMP, SIFT_POINT_ROW_BITS,
};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPart};
use crate::f2::storage::compact::hybrid::dict::sift_rs_hyb_rebuild_point_dir_full;
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_pack_str_dict_flat;
use crate::f2::storage::compact::sink::CSiftGranuleView;
use crate::f2::storage::granule::dec::exports::{sift_chunk_close, sift_str_own_free};
use crate::f2::storage::part::point_dir::candidates::sift_point_dir_open;
use crate::f2::storage::part::point_dir::{
    CPointCol, CPointDir, sift_point_col_bytes, sift_point_dir_fits, sift_rs_point_col_put,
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
#[inline]
unsafe fn sift_part_dict_load(rel: *mut HostRel, part: *const CSiftPart, col: c_int, kind: c_int) -> *const CPartDict {
    (unsafe { crate::host::sift_part_dict_load(rel, part, col, kind) }).cast()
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
pub(crate) use crate::host::sift_part_read_granule_cols;
#[inline]
unsafe fn sift_granule_ints(v: *const CSiftGranuleView, col: c_int, dst: *mut i64, nulls: *mut bool) {
    unsafe { crate::host::sift_granule_ints(v, col, dst, nulls) };
}
#[inline]
unsafe fn sift_chunk_open(v: *const CSiftGranuleView, col_idx: c_int, ch: *mut CSiftChunk) {
    unsafe { crate::host::sift_chunk_open(v.cast(), col_idx, ch.cast()) };
}
use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_stringinfo_init;
use sift_f2_part::point_dir::{point_hash_bytes, point_hash_combine, point_hash_i64};
unsafe fn build_point_rew_dicts(
    h: &CSiftHybridCtx<'_>,
    pd: *const CPointDir,
    cx: *mut HostMemCtx,
) -> *mut CSiftPartDicts {
    unsafe {
        let dp = &h.dp;
        let dom = dp.dominant as usize;
        let nc = h.spec.ncols.max(0) as usize;
        let seen = pg_alloc(None, nc.max(1), true);
        let (mut n, pdr) = (0usize, &*pd);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        for k in 0..usize::from(pdr.hdr.ncols) {
            let col = &pdr.cols[k];
            for i in 0..usize::from(col.nleaves) {
                let c = usize::from(col.leaves[i]);
                if c < nc
                    && *seen.add(c) == 0
                    && *h.spec.kinds.add(c) == 2
                    && (dp.encoder(c).is_some() || dp.adopted(c).is_some())
                {
                    *seen.add(c) = 1;
                    n += 1;
                }
            }
        }
        if n == 0 {
            drop(_mcxt);
            pg_free(seen);
            return ptr::null_mut();
        }
        let ds = pg_alloc(None, size_of::<CSiftPartDicts>(), true).cast::<CSiftPartDicts>();
        (*ds).d = pg_alloc(None, n * size_of::<CPartDict>(), true).cast();
        for c in 0..nc {
            if *seen.add(c) == 0 {
                continue;
            }
            if let Some(dict) = dp.encoder(c) {
                let idx = (*ds).n as usize;
                (*ds).n += 1;
                let d = &mut *(*ds).d.add(idx);
                d.col = c as u16;
                d.kind = SIFT_DICT_KIND_STR as u8;
                d.n = dict.n;
                pg_result(h.rel.as_ptr(), || sift_rs_hyb_pack_str_dict_flat(dict, &mut d.off, &mut d.bytes));
            } else if let Some(adopted) = dp.adopted(c) {
                let kind = if adopted.zstd { SIFT_DICT_KIND_ZSTD } else { SIFT_DICT_KIND_FSST };
                let s = sift_part_dict_load(h.rel.as_ptr(), h.in_parts[dom].part, c as c_int, c_int::from(kind));
                if !s.is_null() {
                    let idx = (*ds).n as usize;
                    (*ds).n += 1;
                    *(*ds).d.add(idx) = *s;
                }
            }
        }
        drop(_mcxt);
        pg_free(seen);
        if (*ds).n > 0 { ds } else { ptr::null_mut() }
    }
}

pub(crate) unsafe fn hyb_point_col_collect_try(
    hx: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    rew_dicts_p: *mut c_void,
    pcx_p: *mut sift_abi::HostMemCtx,
    src: *const CPointCol,
    want: *mut bool,
    raw_h: *mut u64,
    raw_r: *mut u32,
    nseen_out: &mut u32,
) -> Result<(), SiftError> {
    let nseen = unsafe {
        pg_try(move || {
            let pcx = pcx_p;
            let sr = &*src;
            let (nleaves, mut nseen) = (usize::from(sr.nleaves), 0u32);
            for (g, og) in grans.iter().enumerate() {
                let gr_rows = u32::from(og.gd.nrows);
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx);
                let mut v = if !og.rec.is_null() {
                    let mut gv = sift_granule_open(hx.rel.as_ptr(), og.rec, og.gd.data_len, &og.gd);
                    gv.dicts = rew_dicts_p.cast();
                    gv
                } else {
                    let mut gd: CGranuleDesc = sift_pg_base::zero::FromZeros::new_zeroed();
                    let part = hx.in_parts[usize::from(og.src_part)].part.cast::<CSiftPart>();
                    let rec =
                        sift_part_read_granule_cols(hx.rel.as_ptr(), part.cast(), og.src_g, want, (&raw mut gd).cast());
                    sift_granule_open_part(hx.rel, part, rec, gd.data_len, &gd)
                };
                let _ = &mut v;
                let mut ints: [*mut i64; SIFT_POINT_MAX_COMP] = [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut sp_arr: [*mut *const c_char; SIFT_POINT_MAX_COMP] = [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut slen: [*mut u32; SIFT_POINT_MAX_COMP] = [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut nulls: [*mut bool; SIFT_POINT_MAX_COMP] = [ptr::null_mut(); SIFT_POINT_MAX_COMP];
                let mut chs: [CSiftChunk; SIFT_POINT_MAX_COMP] = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut own: [[u8; 24]; SIFT_POINT_MAX_COMP] = [[0; 24]; SIFT_POINT_MAX_COMP];
                let mut ch_open = [false; SIFT_POINT_MAX_COMP];
                let mut nn_pos = [0usize; SIFT_POINT_MAX_COMP];
                for i in 0..nleaves {
                    let leaf = usize::from(sr.leaves[i]);
                    nulls[i] = pg_alloc(None, (gr_rows.max(1)) as usize, true).cast();
                    if *hx.spec.kinds.add(leaf) == (SIFT_CELL_INT as i32) {
                        ints[i] = pg_alloc(None, (gr_rows.max(1) as usize) * size_of::<i64>(), false).cast();
                        sift_granule_ints(&v, leaf as c_int, ints[i], nulls[i]);
                    } else {
                        sift_chunk_open(&v, (leaf + 1) as c_int, &mut chs[i]);
                        ch_open[i] = true;
                        let flags = (*chs[i].r#ref).flags;
                        if (flags & SIFT_CHUNK_ALL_NULL) != 0 {
                            sift_pg_base::guard::opt_slice_mut(nulls[i], gr_rows as usize).fill(true);
                        } else {
                            if (flags & SIFT_CHUNK_ALL_VALID) == 0 && !chs[i].validity.is_null() {
                                for r in 0..gr_rows as usize {
                                    let bit = (*chs[i].validity.add(r >> 3) >> (r & 7)) & 1;
                                    *nulls[i].add(r) = bit == 0;
                                }
                            }
                            if chs[i].nnonnull > 0 {
                                let nn = chs[i].nnonnull as usize;
                                sp_arr[i] = pg_alloc(None, nn * size_of::<*const c_char>(), false).cast();
                                slen[i] = pg_alloc(None, nn * size_of::<u32>(), false).cast();
                                sift_pg_col::gran::tramps::gran_result(None, || {
                                    crate::storage::granule::dec::chunk_strs_own_impl(
                                        &*ptr::from_ref(&chs[i]).cast(),
                                        0,
                                        nn as c_int,
                                        sift_pg_base::guard::opt_slice_mut(sp_arr[i].cast(), nn),
                                        sift_pg_base::guard::opt_slice_mut(slen[i].cast(), nn),
                                        Some(&mut *ptr::from_mut(&mut own[i]).cast()),
                                    )
                                });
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
                        let x = if *hx.spec.kinds.add(leaf) == (SIFT_CELL_INT as i32) {
                            point_hash_i64(*ints[i].add(ru))
                        } else {
                            let p = nn_pos[i];
                            nn_pos[i] = p + 1;
                            point_hash_bytes(sift_pg_base::guard::opt_slice(
                                (*sp_arr[i].add(p)).cast::<u8>(),
                                *slen[i].add(p) as usize,
                            ))
                        };
                        if ok {
                            h = if i == 0 { x } else { point_hash_combine(h, x) };
                        }
                    }
                    if ok {
                        *raw_h.add(nseen as usize) = h;
                        *raw_r.add(nseen as usize) = ((g as u32) << SIFT_POINT_ROW_BITS) | r;
                        nseen += 1;
                    }
                }
                for i in 0..nleaves {
                    sift_str_own_free(&mut *own[i].as_mut_ptr().cast());
                    if ch_open[i] {
                        sift_chunk_close((&raw mut chs[i]).cast());
                    }
                }
                drop(_mcxt);
                sift_f2d_mcxt_reset(pcx);
            }
            nseen
        })?
    };
    *nseen_out = nseen;
    Ok(())
}

pub(crate) unsafe fn hyb_point_col_put_try(
    raw_h: *const u64,
    raw_r: *const u32,
    nseen: u32,
    part_bytes: u64,
    spent_inout: *mut u64,
    body_p: *mut c_void,
    src: *const CPointCol,
    col_out: *mut CPointCol,
    kept_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_void(move || {
            let cost = sift_point_col_bytes(nseen);
            *kept_out = false;
            if sift_point_dir_fits(*spent_inout, cost, part_bytes, 0) {
                *col_out = *src;
                let n = nseen as usize;
                let hashes = sift_pg_base::guard::opt_slice(raw_h, n);
                let refs = sift_pg_base::guard::opt_slice(raw_r, n);
                sift_pg_base::pg::frame::global::result(|| {
                    sift_rs_point_col_put(hashes, refs, &mut *body_p.cast(), &mut *col_out)
                });
                *spent_inout += cost;
                *kept_out = true;
            }
        })
    }
}
pub unsafe fn sift_hybrid_rebuild_point_dir(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    nrows: u64,
    part_bytes: u64,
    out: &mut CPartBuf,
) -> bool {
    unsafe {
        let dom_part = h.in_parts[h.dp.dominant as usize].part;
        let cur = sift_f2d_current_mcxt();
        let Some(pd) = sift_point_dir_open(h.rel, &*dom_part, cur.as_ref()) else { return false };
        let dcx = sift_mem_allocset_create(cur, c"sift hybrid point dicts".as_ptr());
        let pcx = sift_mem_allocset_create(cur, c"sift hybrid point gran".as_ptr());
        let rew_dicts = build_point_rew_dicts(h, &*pd, dcx);
        let mut body: CStringInfoData = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_f2c_stringinfo_init(&mut body);
        let ok = pg_result_out(h.rel.as_ptr(), false, |ok_out| {
            sift_rs_hyb_rebuild_point_dir_full(
                h,
                &*pd,
                grans,
                nrows,
                part_bytes,
                rew_dicts.cast(),
                pcx.cast(),
                (&raw mut body).cast(),
                (&raw const body.data).cast(),
                &body.len,
                out,
                ok_out,
            )
        });
        pg_free(body.data);
        sift_f2d_mcxt_delete(pcx);
        sift_f2d_mcxt_delete(dcx);
        ok
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
