use super::*;
unsafe fn emit_sec_with(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    err: *mut SiftErrBuf,
    body: impl FnOnce() -> SiftStatus,
) -> SiftStatus {
    unsafe {
        let mut s = 0u64;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut s)
        ));
        crate::try_status!(body());
        sift_emit_end_section(out, dir, nsec, s);
        SiftStatus::Ok
    }
}
unsafe fn emit_stream_sec(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    sec: *const SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        emit_sec_with(out, dir, nsec, tag, err, || {
            crate::status_of(err, sift_rs_f2a_scope_stream_range(out, sec, 0, (*sec).len))
        })
    })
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
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (emr, hr) = (&*em, &mut *hdr);
        let mut s = 0u64;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_KEYDIR, &mut s)
        ));
        if nkeydir > 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scope_write(out, keydir.cast(), u64::from(nkeydir) * 8)
            ));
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
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_DIMS_META, &mut s)
            ));
            crate::try_status!(crate::status_of(
                err,
                crate::f2::cube::write_pod_st(out, &dmh)
            ));
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scope_write(
                    out,
                    emr.dim_desc.cast(),
                    u64::from(dmh.ndims) * (size_of::<SiftScopeDimDescC>() as u64)
                )
            ));
            if dmh.nrollups > 0 {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_scope_write(
                        out,
                        emr.rollup_def.cast(),
                        u64::from(dmh.nrollups) * (size_of::<SiftScopeRollupDefC>() as u64)
                    )
                ));
            }
            sift_emit_end_section(out, dir, nsec, s);
        }
        let mut buf = crate::f2::cube::stringinfo_new(1024);
        let mut emit_meta_buf =
            |tag: u16,
             flag: u32,
             fill: &mut dyn FnMut(&mut StringInfoDataC, &mut bool) -> SiftStatus|
             -> SiftStatus {
                let mut wrote = false;
                let st = fill(&mut buf, &mut wrote);
                if !st.is_ok() || !wrote {
                    return st;
                }
                hr.flags |= flag;
                let st = emit_sec_with(out, dir, nsec, tag, err, || {
                    crate::status_of(
                        err,
                        sift_f2a_scope_write(out, buf.data.cast(), buf.len as u64),
                    )
                });
                buf.len = 0;
                st
            };
        let mut st_meta = SiftStatus::Ok;
        if !emr.map_meas.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_MAP_MEAS, SIFT_SMETA_MAP_MEAS, &mut |b, w| {
                crate::status_of(err, sift_f2a_map_meas_write(b, emr.map_meas, w))
            });
        }
        if st_meta.is_ok() && !emr.base_bins.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_BASE_BINS, 0, &mut |b, w| {
                crate::status_of(err, sift_f2a_base_bins_write(b, emr.base_bins, w))
            });
        }
        if st_meta.is_ok() && !emr.list_meas.is_null() {
            st_meta = emit_meta_buf(SEC_SCOPE_LIST_MEAS, SIFT_SMETA_LIST_MEAS, &mut |b, w| {
                crate::status_of(err, sift_f2a_list_meas_write(b, emr.list_meas, w))
            });
        }
        pfree(buf.data);
        crate::try_status!(st_meta);
        if !emr.dict_src.is_null() {
            let (ds, mut total) = (&*emr.dict_src, 0u64);
            for i in 0..ds.n {
                total += u64::from(*ds.len.add(i as usize));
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
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_HDR, &mut s)
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_scope_write(out, hdr.cast(), size_of::<SiftScopeMetaHeaderC>() as u64)
        ));
        if !has_owners {
            crate::try_status!(if !emr.source.is_null() {
                crate::status_of(err, sift_f2a_part_source_write(emr.source, out))
            } else if hr.nparts > 0 {
                crate::status_of(
                    err,
                    sift_f2a_scope_write(
                        out,
                        emr.parts.cast(),
                        u64::from(hr.nparts) * (size_of::<SiftScopePartMapEntryC>() as u64),
                    ),
                )
            } else {
                SiftStatus::Ok
            });
        }
        sift_emit_end_section(out, dir, nsec, s);
        if has_owners {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_v3_emit_part_dir(out, dir.cast(), nsec, em.cast(), hdr.cast())
            ));
        }
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_DICT, &mut s)
        ));
        if !emr.dict_src.is_null() {
            let mut dict64 = false;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_sdict_write_stream(out, emr.dict_src, &mut dict64)
            ));
            if dict64 != ((hr.flags & SIFT_SMETA_DICT64) != 0) {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope object: dictionary width mismatch",
                );
            }
        } else {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_stream_range(out, &emr.dict, 0, emr.dict.len)
            ));
        }
        sift_emit_end_section(out, dir, nsec, s);
        if (hr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && emr.entity_month.len > 0 {
            crate::try_status!(crate::status_of(
                err,
                emit_stream_sec(out, dir, nsec, SEC_SCOPE_ENTITY_MONTH, &emr.entity_month)
            ));
        }
        crate::try_status!(if emr.route_parts.len > 0 && !emr.route_merge {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                crate::status_of(
                    err,
                    sift_rs_f2a_ent_route_write_parts(out, &emr.route_parts, hr.max_part_gen),
                )
            })
        } else if emr.route_nunion > 0 {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                crate::status_of(
                    err,
                    sift_rs_f2a_ent_route_union(
                        out,
                        emr.route_union,
                        emr.route_nunion,
                        hr.max_part_gen,
                    ),
                )
            })
        } else if emr.route_merge {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                crate::status_of(
                    err,
                    sift_rs_f2a_ent_route_delta_merge(
                        out,
                        &emr.route_a,
                        &emr.route_b,
                        emr.retired_gens,
                        emr.nretired_gens,
                        emr.route_max_gen,
                    ),
                )
            })
        } else if emr.route_len > 0 {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                crate::status_of(
                    err,
                    sift_f2a_scope_write(out, emr.route.cast(), emr.route_len),
                )
            })
        } else {
            SiftStatus::Ok
        });
        if emr.pair_ckpt_v2.len > 0 {
            crate::try_status!(crate::status_of(
                err,
                emit_stream_sec(out, dir, nsec, SEC_SCOPE_PAIR_CKPT_V2, &emr.pair_ckpt_v2)
            ));
        } else if !emr.pairs.is_null() {
            crate::try_status!(emit_sec_with(
                out,
                dir,
                nsec,
                SEC_SCOPE_PAIR_CKPT_V2,
                err,
                || { crate::status_of(err, sift_rs_f2a_pck2_write_pairs(out, emr.pairs)) }
            ));
        }
        if emr.member_postings.len > 0 {
            crate::try_status!(crate::status_of(
                err,
                emit_stream_sec(
                    out,
                    dir,
                    nsec,
                    SEC_SCOPE_MEMBER_POSTINGS,
                    &emr.member_postings
                )
            ));
        }
        if emr.part_contrib.len > 0 {
            crate::try_status!(if has_owners {
                crate::status_of(
                    err,
                    sift_rs_f2a_v3_emit_part_cubes(
                        out,
                        dir.cast(),
                        nsec,
                        ptr::from_ref(&emr.part_contrib),
                    ),
                )
            } else {
                crate::status_of(
                    err,
                    emit_stream_sec(out, dir, nsec, SEC_SCOPE_PART_CONTRIB, &emr.part_contrib),
                )
            });
        }
        if !emr.absorbed.is_null() {
            let ab = &*emr.absorbed;
            if ab.nentries > 0 || ab.seen != 0 {
                crate::try_status!(emit_sec_with(
                    out,
                    dir,
                    nsec,
                    SEC_SCOPE_ABSORBED,
                    err,
                    || {
                        crate::status_of(err, sift_rs_f2a_scope_absorbed_write(out, emr.absorbed))
                    }
                ));
            }
        }
        if emr.list_cube.len > 0 {
            crate::try_status!(crate::status_of(
                err,
                emit_stream_sec(out, dir, nsec, SEC_SCOPE_LIST_CUBE, &emr.list_cube)
            ));
        }
        if !opt.is_null() {
            let is_v2 = (*opt).v2;
            if is_v2 {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_opt_writers_emit_v2(opt, out, dir, nsec)
                ));
            } else {
                let streams = [
                    (ptr::addr_of_mut!((*opt).dset), SEC_SCOPE_DSET_STREAMS),
                    (ptr::addr_of_mut!((*opt).group), SEC_SCOPE_LAZY_GROUPS),
                ];
                for (stream_ptr, tag) in streams {
                    crate::try_status!(crate::status_of(
                        err,
                        sift_rs_f2a_opt_stream_emit(stream_ptr, out, dir.cast(), nsec, tag)
                    ));
                }
            }
        }
        crate::try_status!(crate::status_of(err, sift_f2a_scope_write_pad(out)));
        let (nsc, dir_off) = (*nsec, (*out).len);
        let tr = SiftScopeTrailerC {
            magic: SIFT_SMETA_META_MAGIC,
            nsec: nsc,
            dir_off,
        };
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_scope_write(
                out,
                dir.cast(),
                u64::from(nsc) * (size_of::<SiftScopeSecEntryC>() as u64)
            )
        ));
        crate::status_of(err, crate::f2::cube::write_pod_st(out, &tr))
    })
}
