//! Main chunk-tree packer (`ctree_pack_impl`) replacing the second half of
//! `src/col/f2/scope/chunk_pack.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_COMPACT_BYTES, SIFT_SCOPE_CTREE_MAGIC,
    SIFT_SCOPE_CTREE_MAX_CHUNKS, SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
    SIFT_SCOPE_PACK_LEVEL, SIFT_SCOPE_PREBUILT_HDR_PAD,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use super::chunk_pack::{
    SIFT_SCOPE_DERIVED_LEVEL, choose_nchunks, estimate_packed, hot_chunks, pack_single_blob,
    pack_stream_chunks, sift_f2b_hook_write_stopped, stream_level, write_chunk,
};
use super::chunk_part::{
    sift_rs_f2b_partition_stream_ex, sift_rs_f2b_preserve_stream, sift_rs_f2b_read_footer_meta,
};
use super::chunk_part_pack::{
    sift_f2b_hook_chunk_raw_read, sift_f2b_hook_write_mark, sift_rs_f2b_fill_chunk_keys,
    sift_scope_preserve_stream_direct,
};
use super::chunk_part_plan::{CScopeKeyLayout, CScopeStreamSeg, CSiftScopeSecEntry};
use super::chunk_planes_io::{
    le_u16, le_u32, le_u64, sift_f2b_hook_scope_write, sift_f2b_hook_write_meta,
    sift_rs_f2b_plane_spans,
};
use super::chunk_tree_types::{
    CScopeChunkReader, CScopeChunkTreeHdr, CScopePackedRange, CScopeSubIndexPatch,
};
use super::impact_members::CScopeKeyRangeChunk;
use super::{
    CScopePlaneSpan, CSiftScopeSection, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, SEC_SCOPE_ENT_ROUTE,
    SEC_SCOPE_HDR, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_MEMBER_KEYS, SEC_SCOPE_MONTHMAP,
    SIFT_PAGE_PAYLOAD, SIFT_SCOPE_SECTIONS_CAP,
};
use crate::c_host::{sift_host_colz_available, sift_host_colz_bound};
use crate::ffi_guard;
use crate::r3_col_ffi::compress::sift_colz_compress;

#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_DICT;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_DSET_STREAMS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_ENTITY_MONTH;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_KEY_PART_ROUTE;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_KEYDIR;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_LAZY_GROUPS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_MEMBER_POSTINGS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_OPT_DIR;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_PAIR_CKPT_V2;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_PART_CONTRIB;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_PART_CUBES;
use crate::f2::scope::common::SIFT_SCOPE_COW_TARGET_PACKED;
const SIFT_SCOPE_COW_SAMPLE_MIN: u64 = 16 * SIFT_SCOPE_COW_TARGET_PACKED;
use sift_abi::format::SIFT_CC_ALG_LZ4;

struct ScopeColdInput {
    raw: *const CSiftScopeSection,
    monthmap: CScopePackedRange,
}

unsafe extern "C" fn read_cold_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: `arg` points to stack-allocated `ScopeColdInput`.
    let src = unsafe { &*(arg.cast::<ScopeColdInput>()) };
    let mm = src.monthmap;
    let lo = off.max(mm.raw_off);
    let hi = (off + len).min(mm.raw_off + mm.raw_len);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: guarded raw read.
    let _ = unsafe { sift_f2b_hook_chunk_raw_read(src.raw, off, len, dst, &mut eb) };
    if hi > lo {
        // SAFETY: zeroes the masked monthmap slice within `dst[0..len)`.
        unsafe {
            ptr::write_bytes(
                dst.cast::<u8>().add((lo - off) as usize),
                0,
                (hi - lo) as usize,
            )
        };
    }
}

fn scope_write_bytes(out: *mut c_void, data: &[u8]) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: guarded `sift_scope_write`.
        unsafe { sift_f2b_hook_scope_write(out, data.as_ptr().cast(), data.len() as u64, eb) }
    })
}

fn scope_write_val<T: Copy>(out: *mut c_void, v: &T) -> Result<(), SiftError> {
    // SAFETY: `T` is `#[repr(C)]` plain data.
    let bytes = unsafe { slice::from_raw_parts((v as *const T).cast::<u8>(), size_of::<T>()) };
    scope_write_bytes(out, bytes)
}

pub(crate) fn out_len_of(out: *const c_void) -> u64 {
    let (mut len, mut hm, mut hmr, mut rr) = (0u64, false, false, false);
    // SAFETY: reads `out->len`.
    unsafe { sift_f2b_hook_write_meta(out, &mut len, &mut hm, &mut hmr, &mut rr) };
    len
}

fn raw_read_bytes(
    obj: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: guarded raw read.
        unsafe {
            sift_f2b_hook_chunk_raw_read(obj, off, dst.len() as u64, dst.as_mut_ptr().cast(), eb)
        }
    })
}

/// Replaces `sift_scope_ctree_pack` / `sift_scope_ctree_pack_prebuilt` /
/// `sift_scope_ctree_pack_ex` (`src/col/f2/scope/chunk_pack.c`).
///
/// # Safety
/// All non-optional pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_ctree_pack_impl(
    raw_obj: *const CSiftScopeSection,
    out: *mut c_void,
    old_ctree: *mut CScopeChunkReader,
    chunk_dirty: *const bool,
    chunk_max_raw: u64,
    reserve_hot_hdr: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: default false.
        unsafe { *ok_out = false };
        // SAFETY: checks `out->stop`.
        if unsafe { sift_f2b_hook_write_stopped(out) } {
            return Ok(());
        }
        #[cfg(feature = "testing")]
        // SAFETY: resets per-pack testing counters.
        unsafe {
            let st = super::chunk_tree_types::sift_f2_scope_chunk_stats.as_ptr();
            (*st).last_reused_chunks = 0;
            (*st).last_total_chunks = 0;
            (*st).extent_writes = 0;
            (*st).extent_reuses = 0;
            (*st).reused_bytes_written = 0;
            (*st).extent_payload_written = 0;
            (*st).extent_bytes_written = 0;
            (*st).clean_payload_bytes_reencoded = 0;
            (*st).cow_spans_reused_early = 0;
            (*st).cow_spans_deduped_late = 0;
            (*st).em_spans_reused_early = 0;
            (*st).em_spans_rebuilt = 0;
            (*st).em_cubes_reencoded = 0;
            (*st).packed_temp_bytes = 0;
            (*st).cow_bytes_written = 0;
        }

        let (mut _ol, mut has_mark, mut has_mark_reused, mut ref_reused) =
            (0u64, false, false, false);
        // SAFETY: reads `out` flags.
        unsafe {
            sift_f2b_hook_write_meta(
                out,
                &mut _ol,
                &mut has_mark,
                &mut has_mark_reused,
                &mut ref_reused,
            )
        };
        // SAFETY: `raw_obj` is valid.
        let raw_len = unsafe { (*raw_obj).len };

        let mut spans = [CScopePlaneSpan::default(); SIFT_SCOPE_SECTIONS_CAP];
        let mut nspans_i = -1i32;
        crate::guard::host_try(|eb| {
            // SAFETY: calls our own `sift_rs_f2b_plane_spans`.
            unsafe { sift_rs_f2b_plane_spans(raw_obj, spans.as_mut_ptr(), &mut nspans_i, eb) }
        })?;
        if nspans_i < 0 {
            return Err(SiftError::CorruptIndex {
                msg: "scope summary: invalid chunk layout".to_owned(),
                detail: String::new(),
            });
        }
        let nspans = nspans_i as usize;
        let spans_s = &spans[..nspans];

        let mut tr = [0u8; 16];
        raw_read_bytes(raw_obj, raw_len - 16, &mut tr)?;
        let nsec = le_u32(&tr, 4) as usize;
        let dir_off = le_u64(&tr, 8);
        let mut dir_bytes = vec![0u8; nsec * 24];
        raw_read_bytes(raw_obj, dir_off, &mut dir_bytes)?;
        let mut dir = [CSiftScopeSecEntry::default(); SIFT_SCOPE_SECTIONS_CAP];
        for i in 0..nsec {
            let b = &dir_bytes[i * 24..(i + 1) * 24];
            dir[i] = CSiftScopeSecEntry {
                tag: le_u16(b, 0),
                flags: le_u16(b, 2),
                pad: 0,
                off: le_u64(b, 8),
                len: le_u64(b, 16),
            };
        }

        let tail_start = dir_off;
        let mut mh_nkeys = 0u32;
        let mut kl = CScopeKeyLayout {
            obj: raw_obj,
            nkeys: 0,
            pad0: 0,
            l2_roots_base: 0,
            l1_descs_base: 0,
            l1_hi_base: 0,
            l1_nnodes: 0,
            l1_off64: false,
            pad1: [0; 3],
        };
        let mut cold_end = 0u64;
        let mut hot_hdr_start = 0u64;
        let mut dict_start = 0u64;
        let mut em_start = 0u64;
        let mut em_sec_len = 0u64;
        let mut route_start = 0u64;
        let mut pair_data = 0u64;
        let (mut have_cold_end, mut have_hot_hdr, mut have_dict, mut have_em, mut have_route) =
            (false, false, false, false, false);
        let mut monthmap = CScopePackedRange::default();
        let mut dset_rng = CScopePackedRange::default();
        let mut lazy_rng = CScopePackedRange::default();
        let mut opt_dir_rng = CScopePackedRange::default();

        for e in &dir[..nsec] {
            if e.tag == SEC_SCOPE_HDR {
                let mut mh = [0u8; 160];
                raw_read_bytes(raw_obj, e.off, &mut mh)?;
                mh_nkeys = le_u32(&mh, 16);
            }
            if has_mark && e.tag == SEC_SCOPE_MONTHMAP {
                monthmap = CScopePackedRange {
                    raw_off: e.off,
                    raw_len: e.len,
                    blob_off: 0,
                    blob_len: 0,
                };
            }
            if e.tag == SEC_SCOPE_L1 {
                let (mut nr, mut ro, mut pl, mut o64, mut ok) = (0u32, 0u64, 0u64, false, false);
                crate::guard::host_try(|eb| {
                    // SAFETY: calls our own footer reader.
                    unsafe {
                        sift_rs_f2b_read_footer_meta(
                            raw_obj, e, 104, &mut nr, &mut ro, &mut pl, &mut o64, &mut ok, eb,
                        )
                    }
                })?;
                if ok {
                    kl.l1_descs_base = ro;
                    kl.l1_nnodes = nr;
                    kl.l1_off64 = o64;
                    kl.l1_hi_base = ro + u64::from(nr) * 104;
                }
            }
            if e.tag == SEC_SCOPE_L2 && !have_cold_end {
                cold_end = e.off;
                have_cold_end = true;
                let (mut nr, mut ro, mut pl, mut ok) = (0u32, 0u64, 0u64, false);
                crate::guard::host_try(|eb| {
                    // SAFETY: calls our own footer reader.
                    unsafe {
                        sift_rs_f2b_read_footer_meta(
                            raw_obj,
                            e,
                            104,
                            &mut nr,
                            &mut ro,
                            &mut pl,
                            ptr::null_mut(),
                            &mut ok,
                            eb,
                        )
                    }
                })?;
                if ok {
                    kl.l2_roots_base = ro;
                }
            }
            if e.tag == SEC_SCOPE_KEYDIR && !have_hot_hdr {
                hot_hdr_start = e.off;
                have_hot_hdr = true;
            }
            if e.tag == SEC_SCOPE_DICT && !have_dict {
                dict_start = e.off;
                have_dict = true;
            }
            if e.tag == SEC_SCOPE_ENTITY_MONTH && !have_em {
                em_start = e.off;
                em_sec_len = e.len;
                have_em = true;
            }
            if has_mark
                && have_em
                && (e.tag == SEC_SCOPE_MEMBER_KEYS
                    || (e.tag == SEC_SCOPE_PAIR_CKPT_V2 && e.len >= 48))
            {
                pair_data = e.off
                    + if e.tag == SEC_SCOPE_PAIR_CKPT_V2 {
                        48
                    } else {
                        32
                    };
            }
            if !have_route
                && matches!(
                    e.tag,
                    SEC_SCOPE_ENT_ROUTE
                        | SEC_SCOPE_MEMBER_KEYS
                        | SEC_SCOPE_PAIR_CKPT_V2
                        | SEC_SCOPE_MEMBER_POSTINGS
                        | SEC_SCOPE_PART_CONTRIB
                        | SEC_SCOPE_KEY_PART_ROUTE
                        | SEC_SCOPE_PART_CUBES
                )
            {
                route_start = e.off;
                have_route = true;
            }
            if matches!(
                e.tag,
                SEC_SCOPE_MEMBER_POSTINGS | SEC_SCOPE_PART_CONTRIB | SEC_SCOPE_KEY_PART_ROUTE
            ) && pair_data != 0
                && route_start < pair_data
            {
                route_start = e.off;
                have_route = true;
            }
            let mk_rng = |o: u64, l: u64| CScopePackedRange {
                raw_off: o,
                raw_len: l,
                blob_off: 0,
                blob_len: 0,
            };
            match e.tag {
                SEC_SCOPE_DSET_STREAMS => dset_rng = mk_rng(e.off, e.len),
                SEC_SCOPE_LAZY_GROUPS => lazy_rng = mk_rng(e.off, e.len),
                SEC_SCOPE_OPT_DIR => opt_dir_rng = mk_rng(e.off, e.len),
                _ => {}
            }
        }

        let mut cth = CScopeChunkTreeHdr {
            magic: SIFT_SCOPE_CTREE_MAGIC,
            version: if opt_dir_rng.raw_len > 0 {
                SIFT_SCOPE_CTREE_VER_OPT_SPLIT
            } else {
                SIFT_SCOPE_CTREE_VER
            },
            ..CScopeChunkTreeHdr::default()
        };
        let opt_start = if dset_rng.raw_len > 0 {
            dset_rng.raw_off
        } else if lazy_rng.raw_len > 0 {
            lazy_rng.raw_off
        } else if opt_dir_rng.raw_len > 0 {
            opt_dir_rng.raw_off
        } else {
            tail_start
        };
        if !have_route || (pair_data != 0 && route_start < pair_data) {
            route_start = opt_start;
        }
        if !have_em {
            em_start = route_start;
        }
        if !have_dict {
            dict_start = em_start;
        }
        if !have_hot_hdr {
            hot_hdr_start = dict_start;
        }
        if !have_cold_end {
            cold_end = hot_hdr_start;
        }

        let cold_data_len = cold_end;
        let hot_data_len = hot_hdr_start - cold_end;
        let hot_hdr_raw_len = (dict_start - hot_hdr_start) + (raw_len - tail_start);
        let dict_raw_len = em_start - dict_start;
        let em_raw_len = route_start - em_start;
        let route_raw_len = opt_start - route_start;
        kl.nkeys = mh_nkeys;

        let max_chunks = if has_mark {
            (SIFT_SCOPE_CTREE_MAX_CHUNKS as u32).min(128u32.max(kl.nkeys / 8))
        } else {
            128
        };
        let target: u16 = if !old_ctree.is_null() && {
            // SAFETY: `old_ctree` is valid.
            let oct = unsafe { &*old_ctree };
            oct.hdr.nchunks > 1
                && usize::from(oct.hdr.nchunks) <= SIFT_SCOPE_CTREE_MAX_CHUNKS
                && (oct.nextents > 0
                    || !oct.cow.is_null()
                    || (raw_len >= oct.rawlen / 2 && raw_len <= oct.rawlen * 2))
        } {
            // SAFETY: `old_ctree` is valid.
            unsafe { (*old_ctree).hdr.nchunks }
        } else {
            let hc = hot_chunks(raw_obj, cold_end, hot_data_len, spans_s)?;
            let mut t = choose_nchunks(hc, cold_data_len, max_chunks);
            if t > 1
                && kl.nkeys > 1
                && hot_data_len + cold_data_len >= 16 * (SIFT_SCOPE_CHUNK_BYTES as u64)
            {
                t = (SIFT_SCOPE_CTREE_MAX_CHUNKS as u32).min(t.max(128));
            }
            t as u16
        };
        let mut cold_target = target;
        let mut hot_target = target;
        let mut cold_cap = chunk_max_raw;
        let mut hot_cap = chunk_max_raw;
        let wide_keys = has_mark && hot_data_len > u64::from(kl.nkeys) * (SIFT_PAGE_PAYLOAD as u64);
        if wide_keys && old_ctree.is_null() {
            cold_target =
                u64::from(target).min(1 + cold_data_len / (SIFT_SCOPE_CHUNK_BYTES as u64)) as u16;
            hot_target =
                u64::from(target).min(1 + hot_data_len / (SIFT_SCOPE_CHUNK_BYTES as u64)) as u16;
        }
        if ref_reused
            && old_ctree.is_null()
            && hot_data_len + cold_data_len >= SIFT_SCOPE_COW_SAMPLE_MIN
        {
            let cold_est = estimate_packed(raw_obj, 0, cold_data_len, cold_end, spans_s)?;
            let hot_est = estimate_packed(raw_obj, cold_end, hot_data_len, cold_end, spans_s)?;
            let half = SIFT_SCOPE_COW_TARGET_PACKED / 2;
            let packed_cap = SIFT_SCOPE_COW_TARGET_PACKED + (2u64 << 20);
            cold_cap = u128::from(chunk_max_raw).min(
                u128::from(cold_data_len) * u128::from(packed_cap) / u128::from(cold_est.max(1)),
            ) as u64;
            hot_cap = u128::from(chunk_max_raw)
                .min(u128::from(hot_data_len) * u128::from(packed_cap) / u128::from(hot_est.max(1)))
                as u64;
            cold_target = (SIFT_SCOPE_CTREE_MAX_CHUNKS as u64)
                .min(((cold_est + half) / SIFT_SCOPE_COW_TARGET_PACKED).max(1))
                as u16;
            hot_target = (SIFT_SCOPE_CTREE_MAX_CHUNKS as u64)
                .min(((hot_est + half) / SIFT_SCOPE_COW_TARGET_PACKED).max(1))
                as u16;
        }

        let stable_cow = ref_reused || has_mark_reused;
        let split_footers = has_mark;
        let mut hot_segs = vec![CScopeStreamSeg::default(); SIFT_SCOPE_CTREE_MAX_CHUNKS];
        let mut cold_segs = vec![CScopeStreamSeg::default(); SIFT_SCOPE_CTREE_MAX_CHUNKS];
        let mut nhot_segs = 0u16;
        let mut ncold_segs = 0u16;
        let mut direct_hot = false;
        let mut direct_cold = false;
        let old_has_ext_or_cow = !old_ctree.is_null() && {
            // SAFETY: `old_ctree` is valid.
            let oct = unsafe { &*old_ctree };
            oct.nextents > 0 || !oct.cow.is_null()
        };
        let old_has_cow = !old_ctree.is_null() && {
            // SAFETY: `old_ctree` is valid.
            unsafe { !(*old_ctree).cow.is_null() }
        };
        if has_mark_reused && old_has_cow {
            // SAFETY: calls our own `sift_scope_preserve_stream_direct`.
            nhot_segs = unsafe {
                sift_scope_preserve_stream_direct(
                    raw_obj,
                    old_ctree.cast(),
                    true,
                    cold_end,
                    hot_hdr_start,
                    hot_segs.as_mut_ptr(),
                )
            };
            direct_hot = nhot_segs > 0;
            // SAFETY: calls our own `sift_scope_preserve_stream_direct`.
            ncold_segs = unsafe {
                sift_scope_preserve_stream_direct(
                    raw_obj,
                    old_ctree.cast(),
                    false,
                    0,
                    cold_end,
                    cold_segs.as_mut_ptr(),
                )
            };
            direct_cold = ncold_segs > 0;
        }
        let part_and_preserve = |hot: bool,
                                 lo: u64,
                                 hi: u64,
                                 target: u16,
                                 cap: u64,
                                 segs: &mut [CScopeStreamSeg],
                                 nsegs: &mut u16|
         -> Result<(), SiftError> {
            super::call_eb(|eb| {
                // SAFETY: calls our own `sift_rs_f2b_partition_stream_ex`.
                unsafe {
                    sift_rs_f2b_partition_stream_ex(
                        &raw const kl,
                        dir.as_ptr(),
                        nsec as u32,
                        lo,
                        hi,
                        target,
                        cap,
                        stable_cow,
                        split_footers,
                        segs.as_mut_ptr(),
                        nsegs,
                        eb,
                    )
                }
            })?;
            if stable_cow && old_has_ext_or_cow {
                let cur = *nsegs;
                super::call_eb(|eb| {
                    // SAFETY: calls our own `sift_rs_f2b_preserve_stream`.
                    unsafe {
                        sift_rs_f2b_preserve_stream(
                            raw_obj,
                            old_ctree.cast(),
                            hot,
                            segs.as_mut_ptr(),
                            cur,
                            nsegs,
                            eb,
                        )
                    }
                })?;
            }
            Ok(())
        };
        if !direct_hot {
            part_and_preserve(
                true,
                cold_end,
                hot_hdr_start,
                hot_target,
                hot_cap,
                &mut hot_segs,
                &mut nhot_segs,
            )?;
        }
        if !direct_cold {
            part_and_preserve(
                false,
                0,
                cold_end,
                cold_target,
                cold_cap,
                &mut cold_segs,
                &mut ncold_segs,
            )?;
        }

        let nchunks = nhot_segs.max(ncold_segs).max(1);
        let mut chunks = vec![
            CScopeKeyRangeChunk {
                key_lo: 0,
                key_hi: 0,
                hot_off: 0,
                cold_off: 0,
                key_first: 0,
                key_count: 0,
                l1_first: 0,
                l1_count: 0,
                l0_first: 0,
                l0_count: 0,
                hot_len: 0,
                hot_raw_len: 0,
                hot_crc: 0,
                cold_len: 0,
                cold_raw_len: 0,
                cold_crc: 0,
            };
            usize::from(nchunks)
        ];
        crate::guard::host_try(|eb| {
            // SAFETY: calls our own `sift_rs_f2b_fill_chunk_keys`.
            unsafe {
                sift_rs_f2b_fill_chunk_keys(
                    raw_obj,
                    &raw const kl,
                    old_ctree.cast(),
                    stable_cow,
                    direct_hot && direct_cold,
                    hot_segs.as_ptr(),
                    nhot_segs,
                    cold_segs.as_ptr(),
                    ncold_segs,
                    chunks.as_mut_ptr(),
                    nchunks,
                    eb,
                )
            }
        })?;

        cth.nchunks = nchunks;
        cth.raw_total_len = raw_len;
        let hdr_off = out_len_of(out);
        scope_write_val(out, &cth)?;
        if nspans > 0 {
            // SAFETY: `spans_s` is `#[repr(C)]` plain data.
            scope_write_bytes(out, unsafe {
                slice::from_raw_parts(
                    spans_s.as_ptr().cast::<u8>(),
                    nspans * size_of::<CScopePlaneSpan>(),
                )
            })?;
        }
        let chunks_off = out_len_of(out);
        // SAFETY: `chunks` is `#[repr(C)]` plain data.
        scope_write_bytes(out, unsafe {
            slice::from_raw_parts(
                chunks.as_ptr().cast::<u8>(),
                chunks.len() * size_of::<CScopeKeyRangeChunk>(),
            )
        })?;
        scope_write_val(out, &cold_end)?;
        scope_write_val(out, &hot_hdr_start)?;
        scope_write_val(out, &route_start)?;
        scope_write_val(out, &tail_start)?;
        scope_write_val(out, &nspans_i)?;
        scope_write_val(out, &em_start)?;
        let em_meta_off = out_len_of(out);
        let z64 = 0u64;
        scope_write_val(out, &z64)?;
        scope_write_val(out, &z64)?;
        scope_write_val(out, &dict_start)?;
        let dict_meta_off = out_len_of(out);
        scope_write_val(out, &z64)?;
        scope_write_val(out, &z64)?;
        let mut monthmap_meta = 0u64;
        if has_mark {
            monthmap_meta = out_len_of(out);
            scope_write_val(out, &monthmap)?;
        }
        let dset_meta_off = out_len_of(out);
        scope_write_val(out, &dset_rng)?;
        let lazy_meta_off = out_len_of(out);
        scope_write_val(out, &lazy_rng)?;
        let mut opt_dir_meta_off = 0u64;
        if cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            opt_dir_meta_off = out_len_of(out);
            scope_write_val(out, &opt_dir_rng)?;
        }

        if hot_hdr_raw_len >= MAX_ALLOC_SIZE as u64 || out_len_of(out) > u64::from(u32::MAX) {
            return Err(SiftError::Limit {
                msg: "scope summary hot header exceeds size limit".to_owned(),
                detail: String::new(),
                hint: "Use fewer keys per member or cluster the scope.".to_owned(),
            });
        }
        let mut hot_hdr_buf = vec![0u8; (hot_hdr_raw_len as usize).max(1)];
        let dpart = (dict_start - hot_hdr_start) as usize;
        raw_read_bytes(raw_obj, hot_hdr_start, &mut hot_hdr_buf[..dpart])?;
        raw_read_bytes(
            raw_obj,
            tail_start,
            &mut hot_hdr_buf[dpart..hot_hdr_raw_len as usize],
        )?;
        let hot_hdr_crc = crc32c(&hot_hdr_buf[..hot_hdr_raw_len as usize]);
        let mut hot_lz4: Vec<u8> = Vec::new();
        let mut lz4_len = 0usize;
        // SAFETY: pure availability query.
        if hot_hdr_raw_len > 0 && unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) } {
            // SAFETY: pure bound calculation.
            let cap = unsafe { sift_host_colz_bound(SIFT_CC_ALG_LZ4, hot_hdr_raw_len as usize) };
            if cap > 0 && cap <= MAX_ALLOC_SIZE {
                hot_lz4.resize(cap, 0);
                // SAFETY: `hot_hdr_buf` and `hot_lz4` have valid sizes; matches `sift_scope_lz4_pack` HC level 9.
                lz4_len = unsafe {
                    sift_colz_compress(
                        i32::from(SIFT_CC_ALG_LZ4),
                        9,
                        hot_hdr_buf.as_ptr().cast(),
                        hot_hdr_raw_len as usize,
                        hot_lz4.as_mut_ptr().cast(),
                        cap,
                    )
                };
            }
        }
        let hdr_payload = if lz4_len > 0 && lz4_len < hot_hdr_raw_len as usize {
            &hot_lz4[..lz4_len]
        } else {
            &hot_hdr_buf[..hot_hdr_raw_len as usize]
        };
        cth.hot_hdr_off = out_len_of(out) as u32;
        cth.hot_hdr_len = hdr_payload.len() as u32;
        cth.hot_hdr_raw_len = hot_hdr_raw_len as u32;
        cth.hot_hdr_crc = hot_hdr_crc;
        scope_write_bytes(out, hdr_payload)?;
        if reserve_hot_hdr && hot_hdr_raw_len > hdr_payload.len() as u64 {
            let pad = (hot_hdr_raw_len - hdr_payload.len() as u64)
                .min(SIFT_SCOPE_PREBUILT_HDR_PAD as u64) as usize;
            scope_write_bytes(out, &vec![0u8; pad])?;
        }

        let mut cold_in = ScopeColdInput {
            raw: raw_obj,
            monthmap,
        };
        let masked = CSiftScopeSection {
            p: ptr::null(),
            len: raw_len,
            off: 0,
            read: Some(read_cold_cb),
            arg: (&raw mut cold_in).cast::<c_void>(),
        };
        let cold_src = if has_mark { &raw const masked } else { raw_obj };
        let mut patches: Vec<CScopeSubIndexPatch> = Vec::new();

        let inline_cap = SIFT_PAGE_PAYLOAD - 104 - 24;
        let mut packed_compact = false;
        if nchunks == 1
            && cold_data_len > 0
            && hot_data_len > 0
            && cold_data_len + hot_data_len <= SIFT_SCOPE_COMPACT_BYTES as u64
            && em_raw_len == 0
            && route_raw_len <= SIFT_SCOPE_CHUNK_BYTES as u64
            && dset_rng.raw_len <= SIFT_SCOPE_CHUNK_BYTES as u64
            && lazy_rng.raw_len <= SIFT_SCOPE_CHUNK_BYTES as u64
            && opt_dir_rng.raw_len <= SIFT_SCOPE_CHUNK_BYTES as u64
            && dict_raw_len <= SIFT_SCOPE_CHUNK_BYTES as u64
        {
            let dict_bound = if dict_raw_len > 0 {
                dict_raw_len + 4 + 16
            } else {
                0
            };
            let (compact, whole_crc) = pack_single_blob(
                cold_src,
                0,
                (cold_data_len + hot_data_len) as u32,
                cold_end,
                spans_s,
                SIFT_SCOPE_PACK_LEVEL,
            )?;
            let aligned_end = (out_len_of(out) + compact.len() as u64 + dict_bound + 7) & !7;
            if aligned_end <= inline_cap as u64 {
                chunks[0].hot_raw_len = hot_data_len as u32;
                chunks[0].cold_raw_len = cold_data_len as u32;
                chunks[0].hot_off = write_chunk(out, &compact)?;
                chunks[0].hot_len = compact.len() as u32;
                if has_mark {
                    crate::guard::host_try(|eb| {
                        // SAFETY: guarded mark callback.
                        unsafe {
                            sift_f2b_hook_write_mark(
                                out,
                                chunks[0].hot_off,
                                u64::from(chunks[0].hot_len),
                                SEC_SCOPE_COW_CHUNK,
                                eb,
                            )
                        }
                    })?;
                }
                chunks[0].hot_crc = whole_crc;
                chunks[0].cold_off = 0;
                chunks[0].cold_len = 0;
                chunks[0].cold_crc = 0;
                cth.cold_stream_off = out_len_of(out);
                packed_compact = true;
                #[cfg(feature = "testing")]
                // SAFETY: single-threaded PG backend testing stat counters.
                unsafe {
                    let st = super::chunk_tree_types::sift_f2_scope_chunk_stats.as_ptr();
                    (*st).last_total_chunks = 1;
                    (*st).scope_chunks_rewritten += 1;
                }
            }
        }
        if !packed_compact {
            let old_compact = !old_ctree.is_null() && {
                // SAFETY: `old_ctree` is valid.
                let oct = unsafe { &*old_ctree };
                oct.hdr.nchunks == 1 && {
                    // SAFETY: `oct.chunks` has 1 entry.
                    let c0 = unsafe { *oct.chunks };
                    c0.cold_len == 0 && c0.cold_raw_len > 0
                }
            };
            let hot_slice = &hot_segs[..usize::from(nhot_segs)];
            let cold_slice = &cold_segs[..usize::from(ncold_segs)];
            for &(is_hot, src_obj, segs, end_off, data_len) in &[
                (true, raw_obj, hot_slice, hot_hdr_start, hot_data_len),
                (false, cold_src, cold_slice, cold_end, cold_data_len),
            ] {
                if !is_hot {
                    cth.cold_stream_off = out_len_of(out);
                }
                let lvl = if has_mark {
                    SIFT_SCOPE_DERIVED_LEVEL
                } else {
                    stream_level(data_len)
                };
                if !pack_stream_chunks(
                    src_obj,
                    out,
                    segs,
                    hot_slice,
                    nchunks,
                    end_off,
                    cold_end,
                    spans_s,
                    lvl,
                    is_hot,
                    old_ctree,
                    old_compact,
                    chunk_dirty,
                    &mut chunks,
                    &mut patches,
                )? {
                    super::chunk_pack_tail::free_patches(&mut patches);
                    return Ok(());
                }
            }
        }

        let tail_args = super::chunk_pack_tail::PackTailArgs {
            raw_obj,
            out,
            old_ctree,
            dir: &dir[..nsec],
            spans_s,
            chunks: &chunks,
            has_mark,
            has_mark_reused,
            route_start,
            route_raw_len,
            em_start,
            em_raw_len,
            em_sec_len,
            pair_data,
            dict_start,
            dict_raw_len,
            hdr_off,
            chunks_off,
            em_meta_off,
            dict_meta_off,
            monthmap_meta,
            dset_meta_off,
            lazy_meta_off,
            opt_dir_meta_off,
        };
        if !super::chunk_pack_tail::pack_tail_and_patch(
            &tail_args,
            &mut cth,
            &mut dset_rng,
            &mut lazy_rng,
            &mut opt_dir_rng,
            &mut cold_in.monthmap,
            &mut patches,
        )? {
            return Ok(());
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = true };
        Ok(())
    })
}
