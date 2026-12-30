use super::*;
pub(super) unsafe fn emit_sec_with(
    out: &mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    body: impl FnOnce(&mut SiftScopeWriteC, u64) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut s = 0u64;
        sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut s)?;
        body(out, s)?;
        sift_emit_end_section(out, dir, nsec, s);
        Ok(())
    }
}
unsafe fn emit_stream_sec(
    out: &mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    sec: *const SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        emit_sec_with(out, dir, nsec, tag, |out, _| {
            sift_rs_f2a_scope_stream_range(out, sec, 0, (&*sec).len)
        })
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_tail_sections(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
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
        sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_KEYDIR, &mut s)?;
        if nkeydir > 0 {
            sift_f2a_scope_write(out, keydir.cast(), u64::from(nkeydir) * 8)?;
        }
        sift_emit_end_section(out, dir, nsec, s);
        if emr.ndims_meta > 0 && !emr.dim_desc.is_null() {
            let dmh = SiftScopeDimsMetaHdrC {
                ndims: emr.ndims_meta,
                nrollups: if !emr.rollup_def.is_null() {
                    u16::from(emr.nrollups_meta)
                } else {
                    0
                },
                pad: 0,
            };
            sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_DIMS_META, &mut s)?;
            crate::f2::cube::write_pod_st(out, &dmh)?;
            sift_f2a_scope_write(
                out,
                emr.dim_desc.cast(),
                u64::from(dmh.ndims) * (size_of::<SiftScopeDimDescC>() as u64),
            )?;
            if dmh.nrollups > 0 {
                sift_f2a_scope_write(
                    out,
                    emr.rollup_def.cast(),
                    u64::from(dmh.nrollups) * (size_of::<SiftScopeRollupDefC>() as u64),
                )?;
            }
            sift_emit_end_section(out, dir, nsec, s);
        }
        let mut buf = crate::f2::cube::stringinfo_new(1024);
        let mut emit_meta_buf = |tag: u16,
                                 flag: u32,
                                 fill: &mut dyn FnMut(
            &mut StringInfoDataC,
            &mut bool,
        )
            -> Result<(), sift_host::SiftError>|
         -> Result<(), sift_host::SiftError> {
            let mut wrote = false;
            let st = fill(&mut buf, &mut wrote);
            if !st.is_ok() || !wrote {
                return st;
            }
            hr.flags |= flag;
            let st = emit_sec_with(&mut *out, dir, nsec, tag, |out, _| {
                sift_f2a_scope_write(out, buf.data.cast(), buf.len as u64)
            });
            buf.len = 0;
            st
        };
        let mut st_meta: Result<(), sift_host::SiftError> = Ok(());
        if !emr.map_meas.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_MAP_MEAS, SIFT_SMETA_MAP_MEAS, &mut |b, w| {
                sift_f2a_map_meas_write(b, emr.map_meas, w)
            });
        }
        if st_meta.is_ok() && !emr.base_bins.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_BASE_BINS, 0, &mut |b, w| {
                sift_f2a_base_bins_write(b, emr.base_bins, w)
            });
        }
        if st_meta.is_ok() && !emr.list_meas.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_LIST_MEAS, SIFT_SMETA_LIST_MEAS, &mut |b, w| {
                sift_f2a_list_meas_write(b, emr.list_meas, w)
            });
        }
        pfree(buf.data);
        st_meta?;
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
            sift_f2a_part_source_info(emr.source.cast(), &mut _np, &mut _mg, &mut src_has_owners);
        }
        let has_owners = src_has_owners || !emr.part_owners.is_null();
        hr.magic = SIFT_SMETA_META_MAGIC;
        hr.version = if has_owners {
            SIFT_SCOPE_META_VER_V3
        } else {
            SIFT_SCOPE_META_VER
        };
        if has_owners {
            hr.flags |= SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3;
        } else {
            hr.flags &= !(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
        }
        hr.nkeys = nkeys;
        hr.nl1_nodes = nnodes;
        hr.nl0_slices = emr.l0_nentries;
        sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_HDR, &mut s)?;
        sift_f2a_scope_write(out, hdr.cast(), size_of::<SiftScopeMetaHeaderC>() as u64)?;
        if !has_owners {
            if !emr.source.is_null() {
                sift_f2a_part_source_write(emr.source, out)?;
            } else if hr.nparts > 0 {
                sift_f2a_scope_write(
                    out,
                    emr.parts.cast(),
                    u64::from(hr.nparts) * (size_of::<SiftScopePartMapEntryC>() as u64),
                )?;
            }
        }
        sift_emit_end_section(out, dir, nsec, s);
        if has_owners {
            sift_rs_f2a_v3_emit_part_dir(out, dir.cast(), nsec, em.cast(), hdr.cast())?;
        }
        sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_DICT, &mut s)?;
        if !emr.dict_src.is_null() {
            let mut dict64 = false;
            sift_rs_f2a_sdict_write_stream(out, emr.dict_src, &mut dict64)?;
            if dict64 != ((hr.flags & SIFT_SMETA_DICT64) != 0) {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope object: dictionary width mismatch",
                ));
            }
        } else {
            sift_rs_f2a_scope_stream_range(out, &emr.dict, 0, emr.dict.len)?;
        }
        sift_emit_end_section(out, dir, nsec, s);
        if (hr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && emr.entity_month.len > 0 {
            emit_stream_sec(
                &mut *out,
                dir,
                nsec,
                SEC_SCOPE_ENTITY_MONTH,
                &emr.entity_month,
            )?;
        }
        if emr.route_parts.len > 0 && !emr.route_merge {
            emit_sec_with(&mut *out, dir, nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                sift_rs_f2a_ent_route_write_parts(out, &emr.route_parts, hr.max_part_gen)
            })
        } else if emr.route_nunion > 0 {
            emit_sec_with(&mut *out, dir, nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                sift_rs_f2a_ent_route_union(out, emr.route_union, emr.route_nunion, hr.max_part_gen)
            })
        } else if emr.route_merge {
            emit_sec_with(&mut *out, dir, nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                sift_rs_f2a_ent_route_delta_merge(
                    out,
                    &emr.route_a,
                    &emr.route_b,
                    emr.retired_gens,
                    emr.nretired_gens,
                    emr.route_max_gen,
                )
            })
        } else if emr.route_len > 0 {
            emit_sec_with(&mut *out, dir, nsec, SEC_SCOPE_ENT_ROUTE, |out, _| {
                sift_f2a_scope_write(out, emr.route.cast(), emr.route_len)
            })
        } else {
            Ok(())
        }?;
        if emr.pair_ckpt_v2.len > 0 {
            emit_stream_sec(
                &mut *out,
                dir,
                nsec,
                SEC_SCOPE_PAIR_CKPT_V2,
                &emr.pair_ckpt_v2,
            )?;
        } else if !emr.pairs.is_null() {
            emit_sec_with(&mut *out, dir, nsec, SEC_SCOPE_PAIR_CKPT_V2, |out, _| {
                sift_rs_f2a_pck2_write_pairs(out, emr.pairs)
            })?;
        }
        if emr.member_postings.len > 0 {
            emit_stream_sec(
                &mut *out,
                dir,
                nsec,
                SEC_SCOPE_MEMBER_POSTINGS,
                &emr.member_postings,
            )?;
        }
        if emr.part_contrib.len > 0 {
            if has_owners {
                sift_rs_f2a_v3_emit_part_cubes(
                    out,
                    dir.cast(),
                    nsec,
                    ptr::from_ref(&emr.part_contrib),
                )?;
            } else {
                emit_stream_sec(
                    &mut *out,
                    dir,
                    nsec,
                    SEC_SCOPE_PART_CONTRIB,
                    &emr.part_contrib,
                )?;
            }
        }
        if !emr.absorbed.is_null() {
            let ab = &*emr.absorbed;
            if ab.nentries > 0 || ab.seen != 0 {
                emit_sec_with(&mut *out, dir, nsec, SEC_SCOPE_ABSORBED, |out, _| {
                    sift_rs_f2a_scope_absorbed_write(out, emr.absorbed)
                })?;
            }
        }
        if emr.list_cube.len > 0 {
            emit_stream_sec(&mut *out, dir, nsec, SEC_SCOPE_LIST_CUBE, &emr.list_cube)?;
        }
        if !l1_dayindex.is_empty() && l1_dayindex.len() == (nnodes as usize) {
            let encoded = sift_f2_cube::l1_dayindex::encode_l1_dayindex(l1_dayindex, 0);
            emit_sec_with(
                &mut *out,
                dir,
                nsec,
                crate::f2::consts::SEC_SCOPE_L1_DAYINDEX,
                |out, _| sift_f2a_scope_write(out, encoded.as_ptr().cast(), encoded.len() as u64),
            )?;
        }
        if !opt.is_null() {
            let is_v2 = (&*opt).v2;
            if is_v2 {
                sift_f2a_opt_writers_emit_v2(opt, out, dir, nsec)?;
            } else {
                let opt_ref = &mut *opt;
                let streams = [
                    (ptr::addr_of_mut!(opt_ref.dset), SEC_SCOPE_DSET_STREAMS),
                    (ptr::addr_of_mut!(opt_ref.group), SEC_SCOPE_LAZY_GROUPS),
                ];
                for (stream_ptr, tag) in streams {
                    sift_rs_f2a_opt_stream_emit(stream_ptr, out, dir.cast(), nsec, tag)?;
                }
            }
        }
        sift_f2a_scope_write_pad(out)?;
        let (nsc, dir_off) = (*nsec, crate::cube::abi::sift_f2a_write_len(out));
        let tr = SiftScopeTrailerC {
            magic: SIFT_SMETA_META_MAGIC,
            nsec: nsc,
            dir_off,
        };
        sift_f2a_scope_write(
            out,
            dir.cast(),
            u64::from(nsc) * (size_of::<SiftScopeSecEntryC>() as u64),
        )?;
        crate::f2::cube::write_pod_st(out, &tr)
    }
}
