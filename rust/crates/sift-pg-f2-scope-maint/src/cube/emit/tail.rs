use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::SiftScopeSectionC;
use crate::cube::common::pg_bytes;
use sift_pg_base::guard::opt_slice;
pub(crate) unsafe fn emit_sec_with(
    out: &mut dyn ScopeOut,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    body: impl FnOnce(&mut dyn ScopeOut, u64) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut s = 0u64;
        sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut s)?;
        body(out, s)?;
        sift_emit_end_section(out, sift_pg_base::guard::opt_slice_mut(dir, (*nsec as usize) + 1), nsec, s);
        Ok(())
    }
}
unsafe fn emit_stream_sec(
    out: &mut dyn ScopeOut,
    dir: &mut [SiftScopeSecEntryC],
    nsec: &mut u32,
    tag: u16,
    sec: Section<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        emit_sec_with(out, dir.as_mut_ptr(), nsec, tag, |out, _| sift_rs_f2a_scope_stream_range(out, sec, 0, sec.len()))
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_tail_sections(
    out: &mut dyn ScopeOut,
    dir: &mut [SiftScopeSecEntryC],
    nsec: &mut u32,
    em: *const SiftEmitC,
    hdr: *mut SiftScopeMetaHeaderC,
    nkeys: u32,
    nnodes: u32,
    keydir: *const i64,
    nkeydir: u32,
    opt: *mut SiftOptWritersC,
    l1_dayindex: &[sift_f2_cube::l1_dayindex::L1DayIndexEntry],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (emr, hr) = (&*em, &mut *hdr);
        let mut s = 0u64;
        sift_rs_f2a_emit_begin_section(out, dir.as_mut_ptr(), nsec, SEC_SCOPE_KEYDIR, &mut s)?;
        if nkeydir > 0 {
            out.append(opt_slice(keydir.cast(), (u64::from(nkeydir) * 8) as usize))?;
        }
        sift_emit_end_section(out, &mut dir[..(*nsec as usize) + 1], nsec, s);
        if emr.ndims_meta > 0 && !emr.dim_desc.is_null() {
            let dmh = SiftScopeDimsMetaHdrC {
                ndims: emr.ndims_meta,
                nrollups: if !emr.rollup_def.is_null() { u16::from(emr.nrollups_meta) } else { 0 },
                pad: 0,
            };
            sift_rs_f2a_emit_begin_section(out, dir.as_mut_ptr(), nsec, SEC_SCOPE_DIMS_META, &mut s)?;
            out.put(&dmh)?;
            out.append(opt_slice(
                emr.dim_desc.cast(),
                (u64::from(dmh.ndims) * (size_of::<SiftScopeDimDescC>() as u64)) as usize,
            ))?;
            if dmh.nrollups > 0 {
                out.append(opt_slice(
                    emr.rollup_def.cast(),
                    (u64::from(dmh.nrollups) * (size_of::<SiftScopeRollupDefC>() as u64)) as usize,
                ))?;
            }
            sift_emit_end_section(out, &mut dir[..(*nsec as usize) + 1], nsec, s);
        }
        let mut buf = pg_bytes(1024)?;
        let mut emit_meta_buf =
            |tag: u16,
             flag: u32,
             fill: &mut dyn FnMut(&mut PgBytes<'_>, &mut bool) -> Result<(), sift_host::SiftError>|
             -> Result<(), sift_host::SiftError> {
                let mut wrote = false;
                let st = fill(&mut buf, &mut wrote);
                if !st.is_ok() || !wrote {
                    return st;
                }
                hr.flags |= flag;
                let st = emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, tag, |out, _| out.append(buf.as_slice()));
                buf.clear();
                st
            };
        let mut st_meta: Result<(), sift_host::SiftError> = Ok(());
        if !emr.map_meas.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_MAP_MEAS, SIFT_SMETA_MAP_MEAS, &mut |b, w| {
                sift_f2a_map_meas_write(b, emr.map_meas, w)
            });
        }
        if st_meta.is_ok() && !emr.base_bins.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_BASE_BINS, 0, &mut |b, w| sift_f2a_base_bins_write(b, emr.base_bins, w));
        }
        if st_meta.is_ok() && !emr.list_meas.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_LIST_MEAS, SIFT_SMETA_LIST_MEAS, &mut |b, w| {
                sift_f2a_list_meas_write(b, emr.list_meas, w)
            });
        }
        st_meta?;
        drop(buf);
        if !emr.dict_src.is_null() {
            let (ds, mut total) = (&*emr.dict_src, 0u64);
            let len_s = sift_pg_base::guard::opt_slice(ds.len, (ds.n) as usize);
            for i in 0..ds.n {
                total += u64::from(len_s[i as usize]);
            }
            if total > u64::from(u32::MAX) {
                hr.flags |= SIFT_SMETA_DICT64;
            } else {
                hr.flags &= !SIFT_SMETA_DICT64;
            }
        }
        let mut src_has_owners = false;
        if !emr.source.is_null() {
            let (mut _np, mut _mg) = (0u32, 0u64);
            sift_f2a_part_source_info(&*emr.source.cast(), &mut _np, &mut _mg, &mut src_has_owners);
        }
        let has_owners = src_has_owners || !emr.part_owners.is_null();
        hr.magic = SIFT_SMETA_META_MAGIC;
        hr.version = if has_owners { SIFT_SCOPE_META_VER_V3 } else { SIFT_SCOPE_META_VER };
        if has_owners {
            hr.flags |= SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3;
        } else {
            hr.flags &= !(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
        }
        hr.nkeys = nkeys;
        hr.nl1_nodes = nnodes;
        hr.nl0_slices = emr.l0_nentries;
        sift_rs_f2a_emit_begin_section(out, dir.as_mut_ptr(), nsec, SEC_SCOPE_HDR, &mut s)?;
        out.append(opt_slice(hdr.cast(), (size_of::<SiftScopeMetaHeaderC>() as u64) as usize))?;
        if !has_owners {
            if !emr.source.is_null() {
                sift_f2a_part_source_write(emr.source, out)?;
            } else if hr.nparts > 0 {
                out.append(opt_slice(
                    emr.parts.cast(),
                    (u64::from(hr.nparts) * (size_of::<SiftScopePartMapEntryC>() as u64)) as usize,
                ))?;
            }
        }
        sift_emit_end_section(out, &mut dir[..(*nsec as usize) + 1], nsec, s);
        if has_owners {
            sift_rs_f2a_v3_emit_part_dir(out, dir.as_mut_ptr().cast(), nsec, em.cast(), hdr.cast())?;
        }
        sift_rs_f2a_emit_begin_section(out, dir.as_mut_ptr(), nsec, SEC_SCOPE_DICT, &mut s)?;
        if !emr.dict_src.is_null() {
            let mut dict64 = false;
            sift_rs_f2a_sdict_write_stream(out, &*emr.dict_src, &mut dict64)?;
            if dict64 != ((hr.flags & SIFT_SMETA_DICT64) != 0) {
                return Err(crate::err_of(SiftStatus::ErrInvariant, "scope object: dictionary width mismatch"));
            }
        } else {
            sift_rs_f2a_scope_stream_range(out, emr.dict.get(), 0, emr.dict.len())?;
        }
        sift_emit_end_section(out, &mut dir[..(*nsec as usize) + 1], nsec, s);
        if (hr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && emr.entity_month.len() > 0 {
            emit_stream_sec(&mut *out, dir, nsec, SEC_SCOPE_ENTITY_MONTH, emr.entity_month.get())?;
        }
        if emr.route_parts.len() > 0 && !emr.route_merge {
            emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                sift_rs_f2a_ent_route_write_parts(out, emr.route_parts.get(), hr.max_part_gen)
            })
        } else if emr.route_nunion > 0 {
            emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                let routes: Vec<_> =
                    opt_slice(emr.route_union, emr.route_nunion as usize).iter().map(SiftScopeSectionC::get).collect();
                sift_rs_f2a_ent_route_union(out, &routes, hr.max_part_gen)
            })
        } else if emr.route_merge {
            emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                sift_rs_f2a_ent_route_delta_merge(
                    out,
                    emr.route_a.get(),
                    emr.route_b.get(),
                    sift_pg_base::guard::opt_slice(emr.retired_gens, (emr.nretired_gens) as usize),
                    emr.route_max_gen,
                )
            })
        } else if emr.route_len > 0 {
            emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                out.append(opt_slice(emr.route.cast(), (emr.route_len) as usize))
            })
        } else {
            Ok(())
        }?;
        if emr.pair_ckpt_v2.len() > 0 {
            emit_stream_sec(&mut *out, dir, nsec, SEC_SCOPE_PAIR_CKPT_V2, emr.pair_ckpt_v2.get())?;
        } else if !emr.pairs.is_null() {
            emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, SEC_SCOPE_PAIR_CKPT_V2, |out, _| {
                sift_rs_f2a_pck2_write_pairs(out, &*emr.pairs)
            })?;
        }
        if emr.member_postings.len() > 0 {
            emit_stream_sec(&mut *out, dir, nsec, SEC_SCOPE_MEMBER_POSTINGS, emr.member_postings.get())?;
        }
        if emr.part_contrib.len() > 0 {
            if has_owners {
                sift_rs_f2a_v3_emit_part_cubes(out, dir.as_mut_ptr().cast(), nsec, emr.part_contrib.get())?;
            } else {
                emit_stream_sec(&mut *out, dir, nsec, SEC_SCOPE_PART_CONTRIB, emr.part_contrib.get())?;
            }
        }
        if !emr.absorbed.is_null() {
            let ab = &*emr.absorbed;
            if ab.nentries > 0 || ab.seen != 0 {
                emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, SEC_SCOPE_ABSORBED, |out, _| {
                    sift_rs_f2a_scope_absorbed_write(out, &*emr.absorbed)
                })?;
            }
        }
        if emr.list_cube.len() > 0 {
            emit_stream_sec(&mut *out, dir, nsec, SEC_SCOPE_LIST_CUBE, emr.list_cube.get())?;
        }
        if !emr.member_list_cube.is_empty() {
            emit_stream_sec(&mut *out, dir, nsec, SEC_SCOPE_MEMBER_LIST_CUBE, emr.member_list_cube.get())?;
        }
        if !l1_dayindex.is_empty() && l1_dayindex.len() == (nnodes as usize) {
            let encoded = sift_f2_cube::l1_dayindex::encode_l1_dayindex(l1_dayindex, 0);
            emit_sec_with(&mut *out, dir.as_mut_ptr(), nsec, crate::f2::consts::SEC_SCOPE_L1_DAYINDEX, |out, _| {
                out.append(&encoded)
            })?;
        }
        if !opt.is_null() {
            emit_opt_streams(&mut *opt, &mut *out, dir, nsec)?;
        }
        out.pad()?;
        let (nsc, dir_off) = (*nsec, out.len());
        let tr = SiftScopeTrailerC { magic: SIFT_SMETA_META_MAGIC, nsec: nsc, dir_off };
        out.append(opt_slice(
            dir.as_mut_ptr().cast(),
            (u64::from(nsc) * (size_of::<SiftScopeSecEntryC>() as u64)) as usize,
        ))?;
        out.put(&tr)
    }
}
