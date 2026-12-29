use crate::f2::cube::abi::{
    SEC_SCOPE_KEY_PART_ROUTE, SEC_SCOPE_PART_CUBES, SEC_SCOPE_PART_DIR, SIFT_PART_CONTRIB_MAGIC,
    SIFT_SCOPE_KEY_ROUTE_MAGIC, SIFT_SCOPE_ROOT_V3_MAGIC, SIFT_SCOPE_ROOT_V3_VER,
    SIFT_SRV3_NO_GLOBAL_L2, SIFT_SSTREAM_KEY_ROUTE, SIFT_SSTREAM_PART_CUBES, ScopeGenerationRunV3C,
    ScopeKeyPartEntryC, ScopeKeyPartRouteHdrC, ScopePartitionV3C, ScopeRootV3C, ScopeStreamV3C,
    SiftScopePartContribEntryC, SiftScopePartContribHdrC, SiftScopePartMapEntryC,
    sift_f2a_bytes_read, sift_f2a_emit_begin_section, sift_f2a_emit_end_section,
    sift_f2a_emit_v3_part_dir_inputs, sift_f2a_meta_v3_info, sift_f2a_meta_v3_set_root,
    sift_f2a_scope_index_check, sift_f2a_scope_stream_range, sift_f2a_section_len,
};
use crate::f2::cube::part_contrib_codec::pcontrib_read_hdr_inner;
use crate::f2::cube::pfree;
use crate::f2::cube::wire::put_pod;
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub(crate) mod lookup;
pub(crate) use lookup::v3_route_key_range_inner;
pub use lookup::{
    sift_rs_f2a_v3_copy_parts, sift_rs_f2a_v3_gidx_part, sift_rs_f2a_v3_granule_part_id,
    sift_rs_f2a_v3_part_dir_find_at, sift_rs_f2a_v3_part_owner_at, sift_rs_f2a_v3_route_read_hdr,
};
#[derive(Copy, Clone, Debug)]
struct V3PartOrder {
    part_id: u64,
    orig_idx: u32,
}
fn v3_crc32c_update(mut crc: u32, data: &[u8]) -> u32 {
    crate::f2::cube::abi::sift_f2a_phase_visit_v3(0);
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
pub(crate) unsafe fn sift_v3_part_dir_crc(buf: *const c_char, len: u64) -> u32 {
    unsafe {
        let rsz = size_of::<ScopeRootV3C>() as u64;
        if len < rsz || buf.is_null() {
            return 0;
        }
        let crc_off = offset_of!(ScopeRootV3C, crc32c);
        let head = slice::from_raw_parts(buf.cast::<u8>(), crc_off);
        let mut crc = v3_crc32c_update(0xFFFF_FFFF, head);
        if len > rsz {
            let tail =
                slice::from_raw_parts(buf.cast::<u8>().add(rsz as usize), (len - rsz) as usize);
            crc = v3_crc32c_update(crc, tail);
        }
        crc ^ 0xFFFF_FFFF
    }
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
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(1);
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
        sift_host::sort::sort_unstable_by(&mut ord[..], &mut |a, b| {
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
        let (mut i, mut p) = (0usize, 0usize);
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
        root.crc32c = sift_v3_part_dir_crc(out.as_ptr().cast::<c_char>(), out.len() as u64);
        ptr::copy_nonoverlapping(
            ptr::from_ref(&root).cast::<u8>(),
            out.as_mut_ptr(),
            size_of::<ScopeRootV3C>(),
        );
        out
    }
}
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
    unsafe {
        let p_sl = if nparts == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(parts, nparts as usize)
        };
        let o_sl = if nparts == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(owners, nparts as usize)
        };
        let pf_opt = if nparts == 0 || phys_first.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(phys_first, nparts as usize))
        };
        build_part_dir_vec(p_sl, o_sl, pf_opt, owner_gen, epoch, root_flags, streams)
    }
}
pub unsafe fn sift_rs_f2a_v3_emit_part_dir(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    dir: *mut c_void,
    nsec: &mut u32,
    em: *const c_void,
    hdr: *const c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(3);
        let (mut parts, mut owners, mut phys_first) = (ptr::null(), ptr::null(), ptr::null());
        let (mut nparts, mut max_part_gen, mut meta_epoch) = (0u32, 0u64, 0u64);
        let (mut pcontrib_sec, mut owned_parts) = (ptr::null(), ptr::null_mut());
        let mut owned_owners = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_emit_v3_part_dir_inputs(
                em.cast(),
                hdr.cast(),
                &mut parts,
                &mut owners,
                &mut phys_first,
                &mut nparts,
                &mut max_part_gen,
                &mut meta_epoch,
                &mut pcontrib_sec,
                &mut owned_parts,
                &mut owned_owners
            )
        ));
        let mut streams = [ScopeStreamV3C::default(); 2];
        let mut nstreams = 0usize;
        if sift_f2a_section_len(pcontrib_sec) > 0 {
            let mut pchdr = SiftScopePartContribHdrC::default();
            let ok = match pcontrib_read_hdr_inner(pcontrib_sec, &mut pchdr, err) {
                Ok(v) => v,
                Err(e) => {
                    pfree(owned_parts);
                    pfree(owned_owners);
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
        let buf = build_part_dir_raw(
            parts,
            owners,
            phys_first,
            nparts,
            max_part_gen,
            meta_epoch,
            SIFT_SRV3_NO_GLOBAL_L2,
            &streams[..nstreams],
        );
        pfree(owned_parts);
        pfree(owned_owners);
        let mut s = 0u64;
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_PART_DIR, &mut s)
        ));
        crate::try_status!(crate::status_of(
            err,
            crate::f2::cube::write_bytes_st(out, &buf)
        ));
        crate::status_of(err, sift_f2a_emit_end_section(out, dir, nsec, s))
    })
}
pub unsafe fn sift_rs_f2a_v3_emit_part_cubes(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    dir: *mut c_void,
    nsec: &mut u32,
    pcontrib: *const crate::cube::abi::SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(4);
        if pcontrib.is_null() {
            return SiftStatus::Ok;
        }
        if unsafe { sift_f2a_section_len(pcontrib) } == 0 {
            return SiftStatus::Ok;
        }
        let mut pchdr = SiftScopePartContribHdrC::default();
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
            let e: SiftScopePartContribEntryC = match unsafe {
                crate::f2::cube::read_pod(pcontrib, pchdr.dir_off + u64::from(i) * pe_sz, err)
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
        let mut st = unsafe {
            crate::status_of(
                err,
                sift_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_KEY_PART_ROUTE, &mut s),
            )
        };
        if st.is_ok() {
            st = unsafe { crate::status_of(err, crate::f2::cube::write_pod_st(out, &rhdr)) };
        }
        crate::try_status!(st);
        for i in 0..pchdr.nentries {
            let pe: SiftScopePartContribEntryC = match unsafe {
                crate::f2::cube::read_pod(pcontrib, pchdr.dir_off + u64::from(i) * pe_sz, err)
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
            crate::try_status!(unsafe {
                crate::status_of(err, crate::f2::cube::write_pod_st(out, &re))
            });
        }
        crate::try_status!(unsafe {
            crate::status_of(err, sift_f2a_emit_end_section(out, dir, nsec, s))
        });
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_PART_CUBES, &mut s),
            )
        });
        if pchdr.dir_off > 0 {
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_f2a_scope_stream_range(out, pcontrib, 0, pchdr.dir_off),
                )
            });
        }
        unsafe { crate::status_of(err, sift_f2a_emit_end_section(out, dir, nsec, s)) }
    })
}
pub(crate) struct V3MetaInfo {
    pub is_v3: bool,
    pub nparts: u32,
    pub root_v3: ScopeRootV3C,
    pub part_dir: *const crate::cube::abi::SiftScopeSectionC,
    pub key_part_route: *const crate::cube::abi::SiftScopeSectionC,
    pub part_cubes: *const crate::cube::abi::SiftScopeSectionC,
    pub partmap: *const crate::cube::abi::SiftScopeSectionC,
    pub part_owner: *const crate::cube::abi::SiftScopeSectionC,
    pub part_contrib: *const crate::cube::abi::SiftScopeSectionC,
}
sift_pg_base::from_zeros!(V3MetaInfo);
pub(crate) unsafe fn query_v3_info(m: *const crate::cube::abi::SiftScopeMetaC) -> V3MetaInfo {
    unsafe {
        let mut info: V3MetaInfo = FromZeros::new_zeroed();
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
        info
    }
}
#[inline]
fn runs_base_off(r: &ScopeRootV3C) -> u64 {
    r.directory_off + r.npartitions * (size_of::<ScopePartitionV3C>() as u64)
}
pub(crate) unsafe fn v3_route_read_hdr_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    hdr: &mut ScopeKeyPartRouteHdrC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if m.is_null() {
            return Ok(false);
        }
        let info = query_v3_info(m);
        let rlen = sift_f2a_section_len(info.key_part_route);
        let hsz = size_of::<ScopeKeyPartRouteHdrC>() as u64;
        if rlen < hsz {
            return Ok(false);
        }
        crate::check_status(crate::status_of(
            err,
            sift_f2a_bytes_read(info.key_part_route, 0, hsz, ptr::from_mut(hdr).cast()),
        ))?;
        Ok(hdr.magic == SIFT_SCOPE_KEY_ROUTE_MAGIC
            && hdr.version == SIFT_SCOPE_ROOT_V3_VER
            && hdr.entries_off == hsz
            && hdr.entries_off + u64::from(hdr.nentries) * (size_of::<ScopeKeyPartEntryC>() as u64)
                == rlen)
    }
}
pub unsafe fn sift_rs_f2a_v3_meta_open(
    m: *mut crate::cube::abi::SiftScopeMetaC,
    lazy: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(5);
        let info = query_v3_info(m);
        let pd_len = sift_f2a_section_len(info.part_dir);
        let rsz = size_of::<ScopeRootV3C>() as u64;
        if pd_len < rsz {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let root: ScopeRootV3C = match crate::f2::cube::read_pod(info.part_dir, 0, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        sift_f2a_meta_v3_set_root(&mut *m, &root);
        let p_sz = size_of::<ScopePartitionV3C>() as u64;
        let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
        let st_sz = size_of::<ScopeStreamV3C>() as u64;
        if root.magic != SIFT_SCOPE_ROOT_V3_MAGIC
            || root.version != SIFT_SCOPE_ROOT_V3_VER
            || root.reserved != 0
            || root.directory_off != rsz
            || root.npartitions > (pd_len - rsz) / p_sz
        {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let (pdir_end, mut total_runs) = (root.directory_off + root.npartitions * p_sz, 0u64);
        for p in 0..root.npartitions {
            let sp: ScopePartitionV3C = match crate::f2::cube::read_pod(
                info.part_dir,
                root.directory_off + p * p_sz,
                err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if sp.generation_runs_off != pdir_end + total_runs * run_sz
                || sp.generation_runs_count > (pd_len - pdir_end) / run_sz - total_runs
            {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            total_runs += sp.generation_runs_count;
        }
        let runs_end = pdir_end + total_runs * run_sz;
        if root.nstreams > (pd_len - runs_end) / st_sz
            || runs_end + root.nstreams * st_sz != pd_len
            || total_runs != u64::from(info.nparts)
        {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        if !lazy {
            let (owned, bytes) = sift_pg_base::try_status!(
                value,
                crate::f2::cube::bytes_view(info.part_dir, 0, pd_len, err)
            );
            let crc = sift_v3_part_dir_crc(bytes, pd_len);
            if !owned.is_null() {
                pfree(owned);
            }
            if crc != root.crc32c {
                *ok_out = false;
                return SiftStatus::Ok;
            }
        }
        let route_len = sift_f2a_section_len(info.key_part_route);
        let cubes_len = sift_f2a_section_len(info.part_cubes);
        if route_len > 0 {
            let mut rhdr = ScopeKeyPartRouteHdrC::default();
            let rok = sift_pg_base::try_status!(value, v3_route_read_hdr_inner(m, &mut rhdr, err));
            if !rok || rhdr.payload_bytes != cubes_len {
                *ok_out = false;
                return SiftStatus::Ok;
            }
        } else if cubes_len != 0 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        *ok_out = true;
        SiftStatus::Ok
    })
}
