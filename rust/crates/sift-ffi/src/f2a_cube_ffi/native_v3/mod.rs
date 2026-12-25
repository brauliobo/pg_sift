//! Live Rust replacement for `src/col/f2/cube/native_v3.c`.
//!
//! Format 2.3 native partition-local `ScopeRootV3` directory, generation runs,
//! CRC32C, emission, and route lookup.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SEC_SCOPE_KEY_PART_ROUTE, SEC_SCOPE_PART_CUBES, SEC_SCOPE_PART_DIR, SIFT_PART_CONTRIB_MAGIC,
    SIFT_SCOPE_KEY_ROUTE_MAGIC, SIFT_SCOPE_ROOT_V3_MAGIC, SIFT_SCOPE_ROOT_V3_VER,
    SIFT_SRV3_NO_GLOBAL_L2, SIFT_SSTREAM_KEY_ROUTE, SIFT_SSTREAM_PART_CUBES, ScopeGenerationRunV3C,
    ScopeKeyPartEntryC, ScopeKeyPartRouteHdrC, ScopePartitionV3C, ScopeRootV3C, ScopeStreamV3C,
    SiftScopePartContribEntryC, SiftScopePartContribHdrC, SiftScopePartMapEntryC,
    sift_f2a_bytes_read, sift_f2a_emit_begin_section, sift_f2a_emit_end_section,
    sift_f2a_emit_v3_part_dir_inputs, sift_f2a_meta_v3_info, sift_f2a_meta_v3_set_root,
    sift_f2a_scope_index_check, sift_f2a_scope_stream_range, sift_f2a_section_len,
};
use crate::f2a_cube_ffi::part_contrib_codec::pcontrib_read_hdr_inner;
use crate::f2a_cube_ffi::pfree;
use crate::f2a_cube_ffi::wire::{put_pod, si_append};

pub(crate) mod lookup;

pub(crate) use lookup::v3_route_key_range_inner;
pub use lookup::{
    sift_rs_f2a_v3_copy_parts, sift_rs_f2a_v3_gidx_part, sift_rs_f2a_v3_granule_part_id,
    sift_rs_f2a_v3_part_at, sift_rs_f2a_v3_part_dir_find_at, sift_rs_f2a_v3_part_owner_at,
    sift_rs_f2a_v3_part_phys_first_at, sift_rs_f2a_v3_resolve_local,
    sift_rs_f2a_v3_route_key_range, sift_rs_f2a_v3_route_read_hdr,
    sift_rs_f2a_v3_unreachable_bytes,
};

#[derive(Copy, Clone, Debug)]
struct V3PartOrder {
    part_id: u64,
    orig_idx: u32,
}

fn v3_crc32c_update(mut crc: u32, data: &[u8]) -> u32 {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(0) };
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// # Safety
/// `buf` must be readable for `len` bytes when `len >= size_of::<ScopeRootV3C>()`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_part_dir_crc(buf: *const c_char, len: u64) -> u32 {
    let rsz = size_of::<ScopeRootV3C>() as u64;
    if len < rsz || buf.is_null() {
        return 0;
    }
    let crc_off = offset_of!(ScopeRootV3C, crc32c);
    // SAFETY: `len >= rsz > crc_off`.
    let head = unsafe { slice::from_raw_parts(buf.cast::<u8>(), crc_off) };
    let mut crc = v3_crc32c_update(0xFFFF_FFFF, head);
    if len > rsz {
        // SAFETY: `buf + rsz` spans `len - rsz` bytes.
        let tail = unsafe {
            slice::from_raw_parts(buf.cast::<u8>().add(rsz as usize), (len - rsz) as usize)
        };
        crc = v3_crc32c_update(crc, tail);
    }
    crc ^ 0xFFFF_FFFF
}

fn build_part_dir_vec(
    parts: &[SiftScopePartMapEntryC],
    owners: &[u64],
    phys_first: Option<&[u32]>,
    owner_gen: u64,
    epoch: u64,
    root_flags: u16,
    streams: &[ScopeStreamV3C],
) -> Vec<u8> {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(1) };
    let nparts = parts.len();
    let mut ord: Vec<V3PartOrder> = Vec::with_capacity(nparts);
    let mut live_granules = 0u64;
    for i in 0..nparts {
        ord.push(V3PartOrder {
            part_id: owners[i],
            orig_idx: i as u32,
        });
        if parts[i].part_gen != 0 {
            live_granules += u64::from(parts[i].ngranules);
        }
    }
    ord.sort_unstable_by(|a, b| {
        a.part_id
            .cmp(&b.part_id)
            .then_with(|| a.orig_idx.cmp(&b.orig_idx))
    });
    let mut npartitions = 0usize;
    for i in 0..nparts {
        if i == 0 || ord[i].part_id != ord[i - 1].part_id {
            npartitions += 1;
        }
    }
    let mut pdirs = vec![ScopePartitionV3C::default(); npartitions];
    let mut runs = Vec::with_capacity(nparts);
    let runs_off =
        (size_of::<ScopeRootV3C>() + npartitions * size_of::<ScopePartitionV3C>()) as u64;
    let mut i = 0usize;
    let mut p = 0usize;
    while i < nparts {
        let mut j = i;
        pdirs[p].partition_id = ord[i].part_id;
        pdirs[p].generation_runs_off =
            runs_off + (runs.len() as u64) * (size_of::<ScopeGenerationRunV3C>() as u64);
        while j < nparts && ord[j].part_id == ord[i].part_id {
            let oi = ord[j].orig_idx as usize;
            let pe = &parts[oi];
            runs.push(ScopeGenerationRunV3C {
                local_base: u64::from(pe.base_granule_idx),
                part_gen: pe.part_gen,
                physical_first: phys_first.map_or(0, |pf| pf[oi]),
                granule_count: pe.ngranules,
            });
            j += 1;
        }
        pdirs[p].generation_runs_count = (j - i) as u64;
        p += 1;
        i = j;
    }
    let mut root = ScopeRootV3C {
        magic: SIFT_SCOPE_ROOT_V3_MAGIC,
        version: SIFT_SCOPE_ROOT_V3_VER,
        flags: root_flags,
        owner_gen,
        epoch,
        live_granules,
        directory_off: size_of::<ScopeRootV3C>() as u64,
        npartitions: npartitions as u64,
        nstreams: streams.len() as u64,
        crc32c: 0,
        reserved: 0,
    };
    let mut out = Vec::with_capacity(
        size_of::<ScopeRootV3C>()
            + pdirs.len() * size_of::<ScopePartitionV3C>()
            + runs.len() * size_of::<ScopeGenerationRunV3C>()
            + core::mem::size_of_val(streams),
    );
    put_pod(&mut out, &root);
    for pd in &pdirs {
        put_pod(&mut out, pd);
    }
    for r in &runs {
        put_pod(&mut out, r);
    }
    for s in streams {
        put_pod(&mut out, s);
    }
    // SAFETY: `out` has at least `size_of::<ScopeRootV3C>()` bytes.
    root.crc32c = unsafe { sift_v3_part_dir_crc(out.as_ptr().cast::<c_char>(), out.len() as u64) };
    // SAFETY: copies updated root header with CRC into prefix of `out`.
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&root).cast::<u8>(),
            out.as_mut_ptr(),
            size_of::<ScopeRootV3C>(),
        );
    }
    out
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_part_dir_raw(
    parts: *const SiftScopePartMapEntryC,
    owners: *const u64,
    phys_first: *const u32,
    nparts: u32,
    owner_gen: u64,
    epoch: u64,
    root_flags: u16,
    streams: &[ScopeStreamV3C],
) -> Vec<u8> {
    let p_sl = if nparts == 0 {
        &[][..]
    } else {
        // SAFETY: `parts` has `nparts` entries.
        unsafe { slice::from_raw_parts(parts, nparts as usize) }
    };
    let o_sl = if nparts == 0 {
        &[][..]
    } else {
        // SAFETY: `owners` has `nparts` entries.
        unsafe { slice::from_raw_parts(owners, nparts as usize) }
    };
    let pf_opt = if nparts == 0 || phys_first.is_null() {
        None
    } else {
        // SAFETY: `phys_first` has `nparts` entries.
        Some(unsafe { slice::from_raw_parts(phys_first, nparts as usize) })
    };
    build_part_dir_vec(p_sl, o_sl, pf_opt, owner_gen, epoch, root_flags, streams)
}

/// FFI entrypoint for `sift_v3_build_part_dir_buf`.
///
/// # Safety
/// Pointers must be valid for their counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_v3_build_part_dir_buf(
    parts: *const SiftScopePartMapEntryC,
    owners: *const u64,
    phys_first: *const u32,
    nparts: u32,
    owner_gen: u64,
    epoch: u64,
    root_flags: u16,
    streams: *const ScopeStreamV3C,
    nstreams: u32,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s_sl = if nstreams == 0 || streams.is_null() {
        &[][..]
    } else {
        // SAFETY: `streams` has `nstreams` entries.
        unsafe { slice::from_raw_parts(streams, nstreams as usize) }
    };
    // SAFETY: builds v3 part directory bytes from caller slices.
    let buf = unsafe {
        build_part_dir_raw(
            parts, owners, phys_first, nparts, owner_gen, epoch, root_flags, s_sl,
        )
    };
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

/// FFI entrypoint for `sift_v3_emit_part_dir`.
///
/// # Safety
/// `out`, `dir`, `nsec`, `em`, and `hdr` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_emit_part_dir(
    out: *mut c_void,
    dir: *mut c_void,
    nsec: *mut u32,
    em: *const c_void,
    hdr: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(3) };
    let mut parts: *const SiftScopePartMapEntryC = ptr::null();
    let mut owners: *const u64 = ptr::null();
    let mut phys_first: *const u32 = ptr::null();
    let mut nparts = 0u32;
    let mut max_part_gen = 0u64;
    let mut meta_epoch = 0u64;
    let mut pcontrib_sec: *const c_void = ptr::null();
    let mut owned_parts: *mut SiftScopePartMapEntryC = ptr::null_mut();
    let mut owned_owners: *mut u64 = ptr::null_mut();
    // SAFETY: collects part arrays (materializing `em->source` if present) via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe {
        sift_f2a_emit_v3_part_dir_inputs(
            em,
            hdr,
            &mut parts,
            &mut owners,
            &mut phys_first,
            &mut nparts,
            &mut max_part_gen,
            &mut meta_epoch,
            &mut pcontrib_sec,
            &mut owned_parts,
            &mut owned_owners,
            err,
        )
    });
    let mut streams = [ScopeStreamV3C::default(); 2];
    let mut nstreams = 0usize;
    // SAFETY: `pcontrib_sec` is valid.
    if unsafe { sift_f2a_section_len(pcontrib_sec) } > 0 {
        let mut pchdr = SiftScopePartContribHdrC::default();
        // SAFETY: reads part_contrib header.
        let ok = match unsafe { pcontrib_read_hdr_inner(pcontrib_sec, &mut pchdr, err) } {
            Ok(v) => v,
            Err(e) => {
                // SAFETY: frees temporary buffers.
                unsafe {
                    pfree(owned_parts.cast::<c_void>());
                    pfree(owned_owners.cast::<c_void>());
                }
                return e;
            }
        };
        if ok && pchdr.nentries > 0 {
            let route_len = size_of::<ScopeKeyPartRouteHdrC>() as u64
                + u64::from(pchdr.nentries) * (size_of::<ScopeKeyPartEntryC>() as u64);
            let cubes_len = pchdr.dir_off.min(u64::from(u32::MAX)) as u32;
            let rlen32 = route_len.min(u64::from(u32::MAX)) as u32;
            streams[0] = ScopeStreamV3C {
                raw_len: cubes_len,
                stored_len: cubes_len,
                kind: SIFT_SSTREAM_PART_CUBES,
                ..ScopeStreamV3C::default()
            };
            streams[1] = ScopeStreamV3C {
                raw_len: rlen32,
                stored_len: rlen32,
                kind: SIFT_SSTREAM_KEY_ROUTE,
                ..ScopeStreamV3C::default()
            };
            nstreams = 2;
        }
    }
    // SAFETY: builds v3 part directory bytes from collected arrays.
    let buf = unsafe {
        build_part_dir_raw(
            parts,
            owners,
            phys_first,
            nparts,
            max_part_gen,
            meta_epoch,
            SIFT_SRV3_NO_GLOBAL_L2,
            &streams[..nstreams],
        )
    };
    // SAFETY: frees temporary collector arrays.
    unsafe {
        pfree(owned_parts.cast::<c_void>());
        pfree(owned_owners.cast::<c_void>());
    }
    let mut s = 0u64;
    // SAFETY: begins section.
    crate::try_status!(unsafe {
        sift_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_PART_DIR, &mut s, err)
    });
    // SAFETY: writes part dir buffer.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_bytes_st(out, &buf, err) });
    // SAFETY: ends section.
    unsafe { sift_f2a_emit_end_section(out, dir, nsec, s, err) }
}

/// FFI entrypoint for `sift_v3_emit_part_cubes`.
///
/// # Safety
/// `out`, `dir`, `nsec` must be valid; `pcontrib` may be null.
pub unsafe extern "C" fn sift_rs_f2a_v3_emit_part_cubes(
    out: *mut c_void,
    dir: *mut c_void,
    nsec: *mut u32,
    pcontrib: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(4) };
    if pcontrib.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `pcontrib` is non-null.
    if unsafe { sift_f2a_section_len(pcontrib) } == 0 {
        return SiftStatus::Ok;
    }
    let mut pchdr = SiftScopePartContribHdrC::default();
    // SAFETY: reads part_contrib header.
    let ok = match unsafe { pcontrib_read_hdr_inner(pcontrib, &mut pchdr, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !ok || pchdr.nentries == 0 {
        return SiftStatus::Ok;
    }
    let pe_sz = size_of::<SiftScopePartContribEntryC>() as u64;
    let mut nkeys_routed = 0u32;
    let mut prev_key = u32::MAX;
    for i in 0..pchdr.nentries {
        // SAFETY: reads `SiftScopePartContribEntryC` from section.
        let e: SiftScopePartContribEntryC = match unsafe {
            crate::f2a_cube_ffi::read_pod(pcontrib, pchdr.dir_off + u64::from(i) * pe_sz, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if e.key_ord != prev_key {
            prev_key = e.key_ord;
            nkeys_routed += 1;
        }
    }
    let rhdr = ScopeKeyPartRouteHdrC {
        magic: SIFT_SCOPE_KEY_ROUTE_MAGIC,
        version: SIFT_SCOPE_ROOT_V3_VER,
        flags: 0,
        nentries: pchdr.nentries,
        nkeys_routed,
        entries_off: size_of::<ScopeKeyPartRouteHdrC>() as u64,
        payload_bytes: pchdr.dir_off,
    };
    let mut s = 0u64;
    // SAFETY: begins route section and writes route header.
    let mut st = unsafe {
        sift_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_KEY_PART_ROUTE, &mut s, err)
    };
    if st.is_ok() {
        // SAFETY: writes route header.
        st = unsafe { crate::f2a_cube_ffi::write_pod_st(out, &rhdr, err) };
    }
    crate::try_status!(st);
    for i in 0..pchdr.nentries {
        // SAFETY: reads `SiftScopePartContribEntryC` from section.
        let pe: SiftScopePartContribEntryC = match unsafe {
            crate::f2a_cube_ffi::read_pod(pcontrib, pchdr.dir_off + u64::from(i) * pe_sz, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let re = ScopeKeyPartEntryC {
            key_ord: pe.key_ord,
            cube_len: pe.cube_len,
            partition_id: pe.part_id,
            cube_off: pe.cube_off,
        };
        // SAFETY: writes route entry.
        crate::try_status!(unsafe { crate::f2a_cube_ffi::write_pod_st(out, &re, err) });
    }
    // SAFETY: ends route section.
    crate::try_status!(unsafe { sift_f2a_emit_end_section(out, dir, nsec, s, err) });
    // SAFETY: begins part cubes section.
    crate::try_status!(unsafe {
        sift_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_PART_CUBES, &mut s, err)
    });
    if pchdr.dir_off > 0 {
        // SAFETY: streams cube payload range.
        crate::try_status!(unsafe {
            sift_f2a_scope_stream_range(out, pcontrib, 0, pchdr.dir_off, err)
        });
    }
    // SAFETY: ends part cubes section.
    unsafe { sift_f2a_emit_end_section(out, dir, nsec, s, err) }
}

pub(crate) struct V3MetaInfo {
    pub is_v3: bool,
    pub nparts: u32,
    pub root_v3: ScopeRootV3C,
    pub part_dir: *const c_void,
    pub key_part_route: *const c_void,
    pub part_cubes: *const c_void,
    pub partmap: *const c_void,
    pub part_owner: *const c_void,
    pub part_contrib: *const c_void,
}

pub(crate) unsafe fn query_v3_info(m: *const c_void) -> V3MetaInfo {
    // SAFETY: POD/pointer fields initialized immediately by `sift_f2a_meta_v3_info`.
    let mut info: V3MetaInfo = unsafe { core::mem::zeroed() };
    let V3MetaInfo {
        is_v3,
        nparts,
        root_v3,
        part_dir,
        key_part_route,
        part_cubes,
        partmap,
        part_owner,
        part_contrib,
    } = &mut info;
    // SAFETY: queries v3 fields from `SiftScopeMeta`.
    unsafe {
        sift_f2a_meta_v3_info(
            m,
            is_v3,
            nparts,
            root_v3,
            part_dir,
            key_part_route,
            part_cubes,
            partmap,
            part_owner,
            part_contrib,
        );
    }
    info
}

#[inline]
fn runs_base_off(r: &ScopeRootV3C) -> u64 {
    r.directory_off + r.npartitions * (size_of::<ScopePartitionV3C>() as u64)
}

pub(crate) unsafe fn v3_route_read_hdr_inner(
    m: *const c_void,
    hdr: &mut ScopeKeyPartRouteHdrC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if m.is_null() {
        return Ok(false);
    }
    // SAFETY: queries v3 sections.
    let info = unsafe { query_v3_info(m) };
    // SAFETY: `info.key_part_route` is valid.
    let rlen = unsafe { sift_f2a_section_len(info.key_part_route) };
    let hsz = size_of::<ScopeKeyPartRouteHdrC>() as u64;
    if rlen < hsz {
        return Ok(false);
    }
    // SAFETY: reads route header.
    let st = unsafe {
        sift_f2a_bytes_read(
            info.key_part_route,
            0,
            hsz,
            ptr::from_mut(hdr).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(hdr.magic == SIFT_SCOPE_KEY_ROUTE_MAGIC
        && hdr.version == SIFT_SCOPE_ROOT_V3_VER
        && hdr.entries_off == hsz
        && hdr.entries_off + u64::from(hdr.nentries) * (size_of::<ScopeKeyPartEntryC>() as u64)
            == rlen)
}

/// FFI entrypoint for `sift_v3_meta_open`.
///
/// # Safety
/// `m` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_meta_open(
    m: *mut c_void,
    lazy: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(5) };
    // SAFETY: queries v3 sections.
    let info = unsafe { query_v3_info(m) };
    // SAFETY: `info.part_dir` is valid.
    let pd_len = unsafe { sift_f2a_section_len(info.part_dir) };
    let rsz = size_of::<ScopeRootV3C>() as u64;
    if pd_len < rsz {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: reads `ScopeRootV3C` from section.
    let root: ScopeRootV3C = match unsafe { crate::f2a_cube_ffi::read_pod(info.part_dir, 0, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: stores `root_v3` into `SiftScopeMeta`.
    unsafe { sift_f2a_meta_v3_set_root(m, &root) };
    let p_sz = size_of::<ScopePartitionV3C>() as u64;
    let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
    let st_sz = size_of::<ScopeStreamV3C>() as u64;
    if root.magic != SIFT_SCOPE_ROOT_V3_MAGIC
        || root.version != SIFT_SCOPE_ROOT_V3_VER
        || root.reserved != 0
        || root.directory_off != rsz
        || root.npartitions > (pd_len - rsz) / p_sz
    {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let pdir_end = root.directory_off + root.npartitions * p_sz;
    let mut total_runs = 0u64;
    for p in 0..root.npartitions {
        // SAFETY: reads `ScopePartitionV3C` from section.
        let sp: ScopePartitionV3C = match unsafe {
            crate::f2a_cube_ffi::read_pod(info.part_dir, root.directory_off + p * p_sz, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if sp.generation_runs_off != pdir_end + total_runs * run_sz
            || sp.generation_runs_count > (pd_len - pdir_end) / run_sz - total_runs
        {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            return SiftStatus::Ok;
        }
        total_runs += sp.generation_runs_count;
    }
    let runs_end = pdir_end + total_runs * run_sz;
    if root.nstreams > (pd_len - runs_end) / st_sz
        || runs_end + root.nstreams * st_sz != pd_len
        || total_runs != u64::from(info.nparts)
    {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    if !lazy {
        // SAFETY: views section bytes.
        let (owned, bytes) =
            match unsafe { crate::f2a_cube_ffi::bytes_view(info.part_dir, 0, pd_len, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        // SAFETY: computes CRC over `pd_len` bytes.
        let crc = unsafe { sift_v3_part_dir_crc(bytes, pd_len) };
        if !owned.is_null() {
            // SAFETY: frees view buffer.
            unsafe { pfree(owned.cast::<c_void>()) };
        }
        if crc != root.crc32c {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: checks route/part_cubes lengths.
    let route_len = unsafe { sift_f2a_section_len(info.key_part_route) };
    // SAFETY: `info.part_cubes` is valid.
    let cubes_len = unsafe { sift_f2a_section_len(info.part_cubes) };
    if route_len > 0 {
        let mut rhdr = ScopeKeyPartRouteHdrC::default();
        // SAFETY: reads route header.
        let rok = match unsafe { v3_route_read_hdr_inner(m, &mut rhdr, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !rok || rhdr.payload_bytes != cubes_len {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            return SiftStatus::Ok;
        }
    } else if cubes_len != 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
