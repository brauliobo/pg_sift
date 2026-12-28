pub mod exports;
use crate::c::{sift_host_colz_available, sift_host_colz_bound};
pub use crate::f2::consts::SIFT_STAGE_CHUNK_ROWS;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::abi::granule_gp::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD, SIFT_CELL_F8, SIFT_CELL_INT,
    SIFT_CELL_STR, host_colz_compress,
};
use crate::f2::storage::common::{MAX_ALLOC_SIZE, raw_slice, raw_slice_mut, scope_alloc};
use crate::f2::storage::granule::enc::{sb_append, sb_append_raw, sb_free, sb_init};
use crate::f2::storage::l0::rowbuf::{
    CRowBuf, FROZEN_TRANSACTION_ID, SIFT_BOUND_BYTES, rowbuf_is_child, rowbuf_is_group,
};
use core::ffi::c_int;
use core::ptr;
pub use exports::*;
use sift_f2_l0::stage_slice::{
    SIFT_STAGE_CHUNK_ROWS as RS_STAGE_CHUNK_ROWS, ScanChildColStatsArgs, WriteChildIntsArgs,
    WriteChildStrLensArgs, WriteTopColMetaArgs, all_rows_frozen, is_group_empty,
    row_at as rs_row_at, scan_child_col_stats, scan_top_col_flags, write_child_ints,
    write_child_raw_bytes, write_child_str_lens, write_compact_ints, write_compact_u32s,
    write_group_counts, write_permuted_bytes, write_stage_dels, write_top_col_meta,
    write_xmin_cmin,
};
pub use sift_f2_l0::stage_slice::{
    SIFT_STAGE_CHUNK_TARGET_RAW, STAGE_CHUNK_ALL_FROZEN, STAGE_COL_ALL_NULL, STAGE_COL_ALL_VALID,
    STAGE_COL_EMPTY, STAGE_COL_EMPTY_GROUP, STAGE_COL_HAS_TAG, STAGE_COL_HAS_XPAY, STAGE_ENC_CONST,
    STAGE_ENC_RAW, STAGE_ENC_U8, STAGE_ENC_U16, STAGE_ENC_U32, STAGE_SLICE_MAGIC,
};
use sift_host::SiftError;
/// C-ABI mirror of `StageSliceHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStageSliceHdr {
    pub magic: u32,
    pub nchunks: u32,
    pub nrows: u32,
    pub ndels: u32,
}
/// C-ABI mirror of `StageChunkHdr` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStageChunkHdr {
    pub comp_len: u32,
    pub raw_len: u32,
    pub nrows: u32,
    pub ndels: u32,
    pub alg: u8,
    pub _pad: [u8; 3],
}
/// C-ABI mirror of `SiftF2StageDel` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSliceStageDel {
    pub row_idx: u32,
    pub xmax: u32,
    pub cmax: u32,
}
/// C-ABI mirror of `StageDelHash` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageDelHash {
    pub ended: *const CPendDelRec,
    pub slots: *mut u32,
    pub mask: usize,
}
sift_pg_base::from_zeros!(CStageDelHash);
const _: () = assert!(core::mem::size_of::<CStageSliceHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CStageChunkHdr>() == 20);
const _: () = assert!(core::mem::size_of::<CSliceStageDel>() == 12);
const _: () = assert!(core::mem::size_of::<CStageDelHash>() == 24);
pub use crate::f2::storage::build::core::pg::build::{
    sift_r3_stage_buffile_tell, sift_r3_stage_count_chunk,
};
pub use crate::host::sift_progress_spill as sift_r3_stage_progress_spill;
fn row_raw_est(rb: &CRowBuf, r: usize) -> u64 {
    let ncols = rb.ncols.max(0) as usize;
    let nrows = (r + 1).max(rb.n.max(0) as usize);
    let ngroups = rb.ngroups.max(0) as usize;
    let mut bytes = (SIFT_BOUND_BYTES + 16) as u64 + (ncols as u64) * 10;
    unsafe {
        let kinds = raw_slice(rb.kinds, ncols);
        for (c, &kind) in kinds.iter().enumerate() {
            if rowbuf_is_child(rb, c) {
                continue;
            }
            if kind == SIFT_CELL_STR as i32 && !*(*rb.isnull.add(c)).add(r) {
                bytes += *(*rb.slen.add(c)).add(r) as u64 + 4;
            }
            if !(*rb.xpay.add(c)).is_null() {
                bytes += *(*rb.xplen.add(c)).add(r) as u64 + 4;
            }
        }
        let groups = raw_slice(rb.groups, ngroups);
        let child_off = raw_slice(rb.child_off, ngroups + usize::from(ngroups > 0));
        for gi in 0..ngroups {
            let g = groups[gi] as usize;
            let es = raw_slice(*rb.estart.add(g), nrows + 1);
            let e0 = es[r] as usize;
            let e1 = es[r + 1] as usize;
            let k0 = child_off[gi] as usize;
            let k1 = child_off[gi + 1] as usize;
            for k in k0..k1 {
                let c = *rb.children.add(k) as usize;
                bytes += ((e1 - e0) as u64) * 10;
                if kinds[c] == SIFT_CELL_STR as i32 {
                    let nu = raw_slice(*rb.isnull.add(c), e1);
                    let sl = raw_slice(*rb.slen.add(c), e1);
                    for j in e0..e1 {
                        if !nu[j] {
                            bytes += sl[j] as u64 + 4;
                        }
                    }
                }
                if !(*rb.xpay.add(c)).is_null() {
                    let xl = raw_slice(*rb.xplen.add(c), e1);
                    for &l in &xl[e0..e1] {
                        bytes += l as u64 + 4;
                    }
                }
            }
        }
    }
    bytes
}
fn col_meta_slices(
    rb: &CRowBuf,
    c: usize,
    col_len: usize,
) -> (
    &[bool],
    &[u8],
    *mut *const core::ffi::c_char,
    Option<&[u32]>,
    c_int,
) {
    unsafe {
        let nu = raw_slice(*rb.isnull.add(c), col_len);
        let tg = raw_slice(*rb.tag.add(c), col_len);
        let xp = *rb.xpay.add(c);
        let xl = if xp.is_null() {
            None
        } else {
            Some(raw_slice(*rb.xplen.add(c), col_len))
        };
        (nu, tg, xp, xl, *rb.kinds.add(c))
    }
}
struct WriteColSlicePermArgs<'a0, 'a1, 'a2> {
    rb: &'a0 CRowBuf,
    perm: Option<&'a1 [i32]>,
    lo: usize,
    hi: usize,
    c: usize,
    col_len: usize,
    empty_group: bool,
    out: &'a2 mut Vec<u8>,
}
fn write_col_slice_perm(
    WriteColSlicePermArgs {
        rb,
        perm,
        lo,
        hi,
        c,
        col_len,
        empty_group,
        out,
    }: WriteColSlicePermArgs<'_, '_, '_>,
) {
    unsafe {
        if hi <= lo {
            out.push(if empty_group {
                sift_f2_l0::stage_slice::STAGE_COL_EMPTY_GROUP | STAGE_COL_EMPTY
            } else {
                STAGE_COL_EMPTY
            });
            return;
        }
        let (nu_s, tg_s, xp_ptr, xl_opt, kind) = col_meta_slices(rb, c, col_len);
        let (flags, all_null, all_valid, has_tag, has_xpay) =
            scan_top_col_flags(nu_s, tg_s, xl_opt, perm, lo, hi, empty_group);
        out.push(flags);
        write_top_col_meta(WriteTopColMetaArgs {
            isnull: nu_s,
            tag: tg_s,
            perm,
            lo,
            hi,
            all_null,
            all_valid,
            has_tag,
            out,
        });
        if !all_null {
            let null_opt = if all_valid { None } else { Some(nu_s) };
            if kind == SIFT_CELL_INT as i32 {
                let iv = raw_slice(*rb.i.add(c), col_len);
                write_compact_ints(iv, null_opt, perm, lo, hi, out);
            } else if kind == SIFT_CELL_F8 as i32 {
                let fb = raw_slice((*rb.f.add(c)).cast::<u8>(), col_len * 8);
                write_permuted_bytes(fb, 8, perm, lo, hi, out);
            } else {
                let (sv, sl) = (
                    raw_slice(*rb.s.add(c), col_len),
                    raw_slice(*rb.slen.add(c), col_len),
                );
                write_compact_u32s(sl, null_opt, perm, lo, hi, out);
                for k in lo..hi {
                    let idx = rs_row_at(perm, k);
                    if !nu_s[idx] {
                        let len = sl[idx] as usize;
                        if len > 0 {
                            out.extend_from_slice(raw_slice(sv[idx].cast::<u8>(), len));
                        }
                    }
                }
            }
        }
        if has_xpay && let Some(xl) = xl_opt {
            let xl_bytes = raw_slice(xl.as_ptr().cast::<u8>(), col_len * 4);
            write_permuted_bytes(xl_bytes, 4, perm, lo, hi, out);
            for k in lo..hi {
                let idx = rs_row_at(perm, k);
                let len = xl[idx] as usize;
                if len > 0 {
                    out.extend_from_slice(raw_slice((*xp_ptr.add(idx)).cast::<u8>(), len));
                }
            }
        }
    }
}
fn write_child_slice_perm(
    rb: &CRowBuf,
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    c: usize,
    g: usize,
    out: &mut Vec<u8>,
) {
    unsafe {
        let nrows = match perm {
            Some(p) => p[lo..hi]
                .iter()
                .map(|&r| r as usize + 1)
                .max()
                .unwrap_or(0)
                .max(rb.n.max(0) as usize),
            None => hi.max(rb.n.max(0) as usize),
        };
        let (es, nelem) = (
            raw_slice(*rb.estart.add(g), nrows + 1),
            *rb.nelem.add(g) as usize,
        );
        let Some(p) = perm else {
            let e0 = es[lo] as usize;
            let e1 = es[hi] as usize;
            write_col_slice_perm(WriteColSlicePermArgs {
                rb,
                perm: None,
                lo: e0,
                hi: e1,
                c,
                col_len: nelem,
                empty_group: false,
                out,
            });
            return;
        };
        let (nu_s, tg_s, xp_ptr, xl_opt, kind) = col_meta_slices(rb, c, nelem);
        let (ints_opt, slens_opt) = if kind == SIFT_CELL_INT as i32 {
            (Some(raw_slice(*rb.i.add(c), nelem)), None)
        } else if kind == SIFT_CELL_STR as i32 {
            (None, Some(raw_slice(*rb.slen.add(c), nelem)))
        } else {
            (None, None)
        };
        let st = scan_child_col_stats(ScanChildColStatsArgs {
            estart: es,
            perm: p,
            lo,
            hi,
            isnull: nu_s,
            tag: tg_s,
            xplen: xl_opt,
            ints: ints_opt,
            slens: slens_opt,
        });
        out.push(st.flags);
        if st.nvals == 0 {
            return;
        }
        if !st.all_null && !st.all_valid {
            let nu_bytes = raw_slice(nu_s.as_ptr().cast::<u8>(), nelem);
            write_child_raw_bytes(es, p, lo, hi, nu_bytes, 1, out);
        }
        if st.has_tag {
            write_child_raw_bytes(es, p, lo, hi, tg_s, 1, out);
        }
        if !st.all_null {
            if let Some(iv) = ints_opt {
                write_child_ints(WriteChildIntsArgs {
                    estart: es,
                    perm: p,
                    lo,
                    hi,
                    isnull: nu_s,
                    ints: iv,
                    st: &st,
                    out,
                });
            } else if kind == SIFT_CELL_F8 as i32 {
                let fb = raw_slice((*rb.f.add(c)).cast::<u8>(), nelem * 8);
                write_child_raw_bytes(es, p, lo, hi, fb, 8, out);
            } else if let Some(lv) = slens_opt {
                let sv = raw_slice(*rb.s.add(c), nelem);
                write_child_str_lens(WriteChildStrLensArgs {
                    estart: es,
                    perm: p,
                    lo,
                    hi,
                    isnull: nu_s,
                    slens: lv,
                    st: &st,
                    out,
                });
                for &r_i32 in &p[lo..hi] {
                    let r = r_i32 as usize;
                    for j in (es[r] as usize)..(es[r + 1] as usize) {
                        if !nu_s[j] && lv[j] > 0 {
                            out.extend_from_slice(raw_slice(sv[j].cast::<u8>(), lv[j] as usize));
                        }
                    }
                }
            }
        }
        if st.has_xpay
            && let Some(xl) = xl_opt
        {
            let xl_bytes = raw_slice(xl.as_ptr().cast::<u8>(), nelem * 4);
            write_child_raw_bytes(es, p, lo, hi, xl_bytes, 4, out);
            for &r_i32 in &p[lo..hi] {
                let r = r_i32 as usize;
                for (j, &len_u32) in xl
                    .iter()
                    .enumerate()
                    .take(es[r + 1] as usize)
                    .skip(es[r] as usize)
                {
                    let len = len_u32 as usize;
                    if len > 0 {
                        out.extend_from_slice(raw_slice((*xp_ptr.add(j)).cast::<u8>(), len));
                    }
                }
            }
        }
    }
}
fn compress_stage(alg: c_int, raw: &[u8], comp_tmp: &mut Vec<u8>) -> usize {
    unsafe {
        let bound = sift_host_colz_bound(alg as u8, raw.len());
        if bound == 0 || bound > MAX_ALLOC_SIZE {
            return 0;
        }
        if comp_tmp.len() < bound {
            comp_tmp.resize(bound, 0);
        }
        host_colz_compress(
            alg,
            1,
            raw.as_ptr().cast(),
            raw.len(),
            comp_tmp.as_mut_ptr().cast(),
            bound,
        )
    }
}
pub(crate) struct EncodeChunkArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) rb: &'a0 CRowBuf,
    pub(crate) perm: Option<&'a1 [i32]>,
    pub(crate) lo: usize,
    pub(crate) hi: usize,
    pub(crate) row_base: usize,
    pub(crate) dels: &'a2 [CSliceStageDel],
    pub(crate) raw: &'a3 mut Vec<u8>,
    pub(crate) comp_tmp: &'a4 mut Vec<u8>,
    pub(crate) payloads: &'a5 mut Vec<u8>,
}
fn encode_chunk(
    EncodeChunkArgs {
        rb,
        perm,
        lo,
        hi,
        row_base,
        dels,
        raw,
        comp_tmp,
        payloads,
    }: EncodeChunkArgs<'_, '_, '_, '_, '_, '_>,
) -> CStageChunkHdr {
    unsafe {
        let nrows_total = match perm {
            Some(p) => p[lo..hi]
                .iter()
                .map(|&r| r as usize + 1)
                .max()
                .unwrap_or(0)
                .max(rb.n.max(0) as usize),
            None => hi.max(rb.n.max(0) as usize),
        };
        let nrows = (hi - lo) as u32;
        let start = payloads.len();
        sift_r3_stage_count_chunk();
        raw.clear();
        let (tids_i64, xmins, cmins) = (
            raw_slice(rb.tid.cast::<i64>(), nrows_total),
            raw_slice(rb.xmin, nrows_total),
            raw_slice(rb.cmin, nrows_total),
        );
        let all_frozen = all_rows_frozen(xmins, cmins, perm, lo, hi, FROZEN_TRANSACTION_ID);
        raw.push(if all_frozen {
            STAGE_CHUNK_ALL_FROZEN
        } else {
            0
        });
        write_compact_ints(tids_i64, None, perm, lo, hi, raw);
        if !all_frozen {
            write_xmin_cmin(xmins, cmins, perm, lo, hi, raw);
        }
        for c in 0..rb.ncols.max(0) as usize {
            if !rowbuf_is_child(rb, c) {
                let is_grp = rowbuf_is_group(rb, c);
                let mut empty_grp = is_grp;
                let es_opt = if is_grp {
                    let es = raw_slice(*rb.estart.add(c), nrows_total + 1);
                    empty_grp = is_group_empty(es, perm, lo, hi);
                    Some(es)
                } else {
                    None
                };
                write_col_slice_perm(WriteColSlicePermArgs {
                    rb,
                    perm,
                    lo,
                    hi,
                    c,
                    col_len: nrows_total,
                    empty_group: empty_grp,
                    out: raw,
                });
                if let Some(es) = es_opt
                    && !empty_grp
                {
                    write_group_counts(es, perm, lo, hi, raw);
                }
            } else {
                let g = (*rb.parent.add(c)) as usize;
                write_child_slice_perm(rb, perm, lo, hi, c, g, raw);
            }
        }
        let del_tuples: Vec<(u32, u32, u32)> =
            dels.iter().map(|d| (d.row_idx, d.xmax, d.cmax)).collect();
        write_stage_dels(&del_tuples, (lo - row_base) as u32, raw);
        let mut hdr = CStageChunkHdr {
            comp_len: raw.len() as u32,
            raw_len: raw.len() as u32,
            nrows,
            ndels: dels.len() as u32,
            alg: SIFT_CC_ALG_NONE,
            _pad: [0; 3],
        };
        if raw.len() >= 64 && sift_host_colz_available(SIFT_CC_ALG_LZ4) {
            let clen = compress_stage(i32::from(SIFT_CC_ALG_LZ4), raw, comp_tmp);
            if clen > 0 && clen * 20 < raw.len() * 19 {
                hdr.alg = SIFT_CC_ALG_LZ4;
                hdr.comp_len = clen as u32;
                payloads.extend_from_slice(&comp_tmp[..clen]);
            }
        }
        if raw.len() >= 64
            && hdr.comp_len > (raw.len() as u32) / 4
            && sift_host_colz_available(SIFT_CC_ALG_ZSTD)
        {
            let clen = compress_stage(i32::from(SIFT_CC_ALG_ZSTD), raw, comp_tmp);
            if clen > 0 && clen * 20 < (hdr.comp_len as usize) * 19 {
                hdr.alg = SIFT_CC_ALG_ZSTD;
                hdr.comp_len = clen as u32;
                payloads.truncate(start);
                payloads.extend_from_slice(&comp_tmp[..clen]);
            }
        }
        if hdr.alg == SIFT_CC_ALG_NONE {
            payloads.extend_from_slice(raw);
        }
        hdr
    }
}
fn append_slice_perm_impl(
    rb: &CRowBuf,
    perm_ptr: *const c_int,
    lo_i: c_int,
    hi_i: c_int,
    dels_ptr: *const CSliceStageDel,
    ndels_i: c_int,
    out: &mut CStringInfoData,
) -> Result<usize, SiftError> {
    let lo = lo_i.max(0) as usize;
    let hi = hi_i.max(0) as usize;
    let ndels = ndels_i.max(0) as usize;
    let total_rows = hi.saturating_sub(lo);
    let (perm, dels_all) = unsafe {
        (
            if perm_ptr.is_null() {
                None
            } else {
                Some(raw_slice(perm_ptr, hi))
            },
            raw_slice(dels_ptr, ndels),
        )
    };
    let mut hdrs = Vec::with_capacity((total_rows / 64).max(16));
    let (mut raw, mut comp_tmp, mut payloads) = (Vec::new(), Vec::new(), Vec::new());
    let (mut d_at, mut raw_len) = (0usize, 0usize);
    let mut c_lo = lo;
    while c_lo < hi {
        let (mut c_hi, mut est, d_start) = (c_lo, 0u64, d_at);
        while c_hi < hi && (c_hi - c_lo) < RS_STAGE_CHUNK_ROWS {
            let add = row_raw_est(rb, rs_row_at(perm, c_hi));
            if c_hi > c_lo && est + add > SIFT_STAGE_CHUNK_TARGET_RAW {
                break;
            }
            est += add;
            c_hi += 1;
        }
        while d_at < dels_all.len() && dels_all[d_at].row_idx < (c_hi - lo) as u32 {
            d_at += 1;
        }
        let hdr = encode_chunk(EncodeChunkArgs {
            rb,
            perm,
            lo: c_lo,
            hi: c_hi,
            row_base: lo,
            dels: &dels_all[d_start..d_at],
            raw: &mut raw,
            comp_tmp: &mut comp_tmp,
            payloads: &mut payloads,
        });
        raw_len += hdr.raw_len as usize;
        hdrs.push(hdr);
        c_lo = c_hi;
    }
    let shdr = CStageSliceHdr {
        magic: STAGE_SLICE_MAGIC,
        nchunks: hdrs.len() as u32,
        nrows: total_rows as u32,
        ndels: ndels as u32,
    };
    sb_append_raw(
        out,
        (&raw const shdr).cast::<u8>(),
        core::mem::size_of::<CStageSliceHdr>(),
    )?;
    sb_append_raw(
        out,
        hdrs.as_ptr().cast::<u8>(),
        hdrs.len() * core::mem::size_of::<CStageChunkHdr>(),
    )?;
    sb_append(out, &payloads)?;
    Ok(raw_len)
}
