use super::*;

unsafe fn emit_sec_with(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    err: *mut SiftErrBuf,
    body: impl FnOnce() -> SiftStatus,
) -> SiftStatus {
    let mut s = 0u64;
    // SAFETY: begins section.
    crate::try_status!(unsafe { sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut s, err) });
    crate::try_status!(body());
    // SAFETY: ends section.
    unsafe { sift_emit_end_section(out, dir, nsec, s) };
    SiftStatus::Ok
}

unsafe fn emit_stream_sec(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    sec: *const SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: begins section, streams body, ends section.
    unsafe {
        emit_sec_with(out, dir, nsec, tag, err, || {
            sift_rs_f2a_scope_stream_range(out, sec, 0, (*sec).len, err)
        })
    }
}

/// FFI entrypoint for `sift_emit_tail_sections`.
///
/// # Safety
/// `out`, `dir`, `nsec`, `em`, and `hdr` must be valid; `keydir` and `opt` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_emit_tail_sections(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    em: *const SiftEmitC,
    hdr: *mut SiftScopeMetaHeaderC,
    nkeys: u32,
    nnodes: u32,
    keydir: *const i64,
    nkeydir: u32,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `em` and `hdr` are valid.
    let (emr, hr) = unsafe { (&*em, &mut *hdr) };
    let mut s = 0u64;

    // 1. KEYDIR
    // SAFETY: begins KEYDIR section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_KEYDIR, &mut s, err)
    });
    if nkeydir > 0 {
        // SAFETY: writes keydir entries.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(
                out.cast::<c_void>(),
                keydir.cast::<c_void>(),
                u64::from(nkeydir) * 8,
                err,
            )
        });
    }
    // SAFETY: ends KEYDIR section.
    unsafe { sift_emit_end_section(out, dir, nsec, s) };

    // 2. DIMS_META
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
        // SAFETY: begins DIMS_META section.
        crate::try_status!(unsafe {
            sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_DIMS_META, &mut s, err)
        });
        // SAFETY: writes DIMS_META header.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &dmh, err)
        });
        // SAFETY: writes dim descriptors.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(
                out.cast::<c_void>(),
                emr.dim_desc.cast::<c_void>(),
                u64::from(dmh.ndims) * (size_of::<SiftScopeDimDescC>() as u64),
                err,
            )
        });
        if dmh.nrollups > 0 {
            // SAFETY: writes rollup descriptors.
            crate::try_status!(unsafe {
                sift_f2a_scope_write(
                    out.cast::<c_void>(),
                    emr.rollup_def.cast::<c_void>(),
                    u64::from(dmh.nrollups) * (size_of::<SiftScopeRollupDefC>() as u64),
                    err,
                )
            });
        }
        // SAFETY: ends DIMS_META section.
        unsafe { sift_emit_end_section(out, dir, nsec, s) };
    }

    // 3. MAP_MEAS, BASE_BINS, LIST_MEAS
    // SAFETY: allocates temporary StringInfo buffer.
    let mut buf = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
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
            // SAFETY: emits buffered metadata section.
            let st = unsafe {
                emit_sec_with(out, dir, nsec, tag, err, || {
                    sift_f2a_scope_write(
                        out.cast::<c_void>(),
                        buf.data.cast::<c_void>(),
                        buf.len as u64,
                        err,
                    )
                })
            };
            buf.len = 0;
            st
        };
    let mut st_meta = SiftStatus::Ok;
    if !emr.map_meas.is_null() {
        st_meta = emit_meta_buf(SEC_SCOPE_MAP_MEAS, SIFT_SMETA_MAP_MEAS, &mut |b, w| {
            // SAFETY: writes map_meas if non-empty.
            unsafe { sift_f2a_map_meas_write(b, emr.map_meas, w, err) }
        });
    }
    if st_meta.is_ok() && !emr.base_bins.is_null() {
        st_meta = emit_meta_buf(SEC_SCOPE_BASE_BINS, 0, &mut |b, w| {
            // SAFETY: writes base_bins if non-empty.
            unsafe { sift_f2a_base_bins_write(b, emr.base_bins, w, err) }
        });
    }
    if st_meta.is_ok() && !emr.list_meas.is_null() {
        st_meta = emit_meta_buf(SEC_SCOPE_LIST_MEAS, SIFT_SMETA_LIST_MEAS, &mut |b, w| {
            // SAFETY: writes list_meas if non-empty.
            unsafe { sift_f2a_list_meas_write(b, emr.list_meas, w, err) }
        });
    }
    // SAFETY: frees temporary buffer.
    unsafe { pfree(buf.data.cast::<c_void>()) };
    crate::try_status!(st_meta);

    // 4. DICT64 flag check
    if !emr.dict_src.is_null() {
        // SAFETY: `emr.dict_src` is valid.
        let ds = unsafe { &*emr.dict_src };
        let mut total = 0u64;
        for i in 0..ds.n {
            // SAFETY: `i < ds.n`.
            total += u64::from(unsafe { *ds.len.add(i as usize) });
        }
        if total > u64::from(u32::MAX) {
            hr.flags |= SIFT_SMETA_DICT64;
        } else {
            hr.flags &= !SIFT_SMETA_DICT64;
        }
    }

    // 5. HDR + optional V3 PART_DIR
    let mut src_has_owners = false;
    if !emr.source.is_null() {
        let mut _np = 0u32;
        let mut _mg = 0u64;
        // SAFETY: queries part source ownership flag.
        unsafe { sift_f2a_part_source_info(emr.source, &mut _np, &mut _mg, &mut src_has_owners) };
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

    // SAFETY: begins HDR section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_HDR, &mut s, err)
    });
    // SAFETY: writes metadata header.
    crate::try_status!(unsafe {
        sift_f2a_scope_write(
            out.cast::<c_void>(),
            hdr.cast::<c_void>(),
            size_of::<SiftScopeMetaHeaderC>() as u64,
            err,
        )
    });
    if !has_owners {
        crate::try_status!(if !emr.source.is_null() {
            // SAFETY: writes legacy parts via part source callback.
            unsafe { sift_f2a_part_source_write(emr.source, out, err) }
        } else if hr.nparts > 0 {
            // SAFETY: writes legacy part array.
            unsafe {
                sift_f2a_scope_write(
                    out.cast::<c_void>(),
                    emr.parts.cast::<c_void>(),
                    u64::from(hr.nparts) * (size_of::<SiftScopePartMapEntryC>() as u64),
                    err,
                )
            }
        } else {
            SiftStatus::Ok
        });
    }
    // SAFETY: ends HDR section.
    unsafe { sift_emit_end_section(out, dir, nsec, s) };

    if has_owners {
        // SAFETY: emits V3 PART_DIR + PART_OWNER.
        crate::try_status!(unsafe {
            sift_rs_f2a_v3_emit_part_dir(
                out.cast::<c_void>(),
                dir.cast::<c_void>(),
                nsec,
                em.cast::<c_void>(),
                hdr.cast::<c_void>(),
                err,
            )
        });
    }

    // 6. DICT
    // SAFETY: begins DICT section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_begin_section(out, dir, nsec, SEC_SCOPE_DICT, &mut s, err)
    });
    if !emr.dict_src.is_null() {
        let mut dict64 = false;
        // SAFETY: streams dictionary.
        crate::try_status!(unsafe {
            sift_rs_f2a_sdict_write_stream(out, emr.dict_src, &mut dict64, err)
        });
        if dict64 != ((hr.flags & SIFT_SMETA_DICT64) != 0) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope object: dictionary width mismatch",
            );
        }
    } else {
        // SAFETY: streams pre-encoded dictionary section.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_stream_range(out, &emr.dict, 0, emr.dict.len, err)
        });
    }
    // SAFETY: ends DICT section.
    unsafe { sift_emit_end_section(out, dir, nsec, s) };

    // 7. ENTITY_MONTH
    if (hr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && emr.entity_month.len > 0 {
        // SAFETY: streams ENTITY_MONTH section.
        crate::try_status!(unsafe {
            emit_stream_sec(
                out,
                dir,
                nsec,
                SEC_SCOPE_ENTITY_MONTH,
                &emr.entity_month,
                err,
            )
        });
    }

    // 8. ENT_ROUTE
    crate::try_status!(if emr.route_parts.len > 0 && !emr.route_merge {
        // SAFETY: encodes route_parts into ENT_ROUTE section.
        unsafe {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                sift_rs_f2a_ent_route_write_parts(
                    out.cast::<c_void>(),
                    &emr.route_parts,
                    hr.max_part_gen,
                    err,
                )
            })
        }
    } else if emr.route_nunion > 0 {
        // SAFETY: unions route sections into ENT_ROUTE section.
        unsafe {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                sift_rs_f2a_ent_route_union(
                    out.cast::<c_void>(),
                    emr.route_union,
                    emr.route_nunion,
                    hr.max_part_gen,
                    err,
                )
            })
        }
    } else if emr.route_merge {
        // SAFETY: delta-merges routes into ENT_ROUTE section.
        unsafe {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                sift_rs_f2a_ent_route_delta_merge(
                    out.cast::<c_void>(),
                    &emr.route_a,
                    &emr.route_b,
                    emr.retired_gens,
                    emr.nretired_gens,
                    emr.route_max_gen,
                    err,
                )
            })
        }
    } else if emr.route_len > 0 {
        // SAFETY: writes raw route bytes into ENT_ROUTE section.
        unsafe {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_ENT_ROUTE, err, || {
                sift_f2a_scope_write(
                    out.cast::<c_void>(),
                    emr.route.cast::<c_void>(),
                    emr.route_len,
                    err,
                )
            })
        }
    } else {
        SiftStatus::Ok
    });

    // 9. PAIR_CKPT_V2
    if emr.pair_ckpt_v2.len > 0 {
        // SAFETY: streams pair checkpoint v2.
        crate::try_status!(unsafe {
            emit_stream_sec(
                out,
                dir,
                nsec,
                SEC_SCOPE_PAIR_CKPT_V2,
                &emr.pair_ckpt_v2,
                err,
            )
        });
    } else if !emr.pairs.is_null() {
        // SAFETY: writes pair checkpoint from pairmap.
        crate::try_status!(unsafe {
            emit_sec_with(out, dir, nsec, SEC_SCOPE_PAIR_CKPT_V2, err, || {
                sift_rs_f2a_pck2_write_pairs(out.cast::<c_void>(), emr.pairs, err)
            })
        });
    }

    // 10. MEMBER_POSTINGS
    if emr.member_postings.len > 0 {
        // SAFETY: streams MEMBER_POSTINGS section.
        crate::try_status!(unsafe {
            emit_stream_sec(
                out,
                dir,
                nsec,
                SEC_SCOPE_MEMBER_POSTINGS,
                &emr.member_postings,
                err,
            )
        });
    }

    // 11. PART_CONTRIB / V3 PART_CUBES
    if emr.part_contrib.len > 0 {
        crate::try_status!(if has_owners {
            // SAFETY: emits V3 PART_CUBES + KEY_PART_ROUTE.
            unsafe {
                sift_rs_f2a_v3_emit_part_cubes(
                    out.cast::<c_void>(),
                    dir.cast::<c_void>(),
                    nsec,
                    ptr::from_ref(&emr.part_contrib).cast::<c_void>(),
                    err,
                )
            }
        } else {
            // SAFETY: streams legacy PART_CONTRIB section.
            unsafe {
                emit_stream_sec(
                    out,
                    dir,
                    nsec,
                    SEC_SCOPE_PART_CONTRIB,
                    &emr.part_contrib,
                    err,
                )
            }
        });
    }

    // 12. ABSORBED
    if !emr.absorbed.is_null() {
        // SAFETY: `emr.absorbed` is non-null.
        let ab = unsafe { &*emr.absorbed };
        if ab.nentries > 0 || ab.seen != 0 {
            // SAFETY: writes absorbed rows/deltas into ABSORBED section.
            crate::try_status!(unsafe {
                emit_sec_with(out, dir, nsec, SEC_SCOPE_ABSORBED, err, || {
                    sift_rs_f2a_scope_absorbed_write(out.cast::<c_void>(), emr.absorbed, err)
                })
            });
        }
    }

    // 13. LIST_CUBE
    if emr.list_cube.len > 0 {
        // SAFETY: streams LIST_CUBE section.
        crate::try_status!(unsafe {
            emit_stream_sec(out, dir, nsec, SEC_SCOPE_LIST_CUBE, &emr.list_cube, err)
        });
    }

    // 14. OPT streams
    if !opt.is_null() {
        // SAFETY: `opt` is non-null.
        let is_v2 = unsafe { (*opt).v2 };
        if is_v2 {
            // SAFETY: emits OptStream v2 sections.
            crate::try_status!(unsafe { sift_f2a_opt_writers_emit_v2(opt, out, dir, nsec, err) });
        } else {
            // SAFETY: `opt` is non-null; takes pointers to its dset and group writers.
            let streams = unsafe {
                [
                    (ptr::addr_of_mut!((*opt).dset), SEC_SCOPE_DSET_STREAMS),
                    (ptr::addr_of_mut!((*opt).group), SEC_SCOPE_LAZY_GROUPS),
                ]
            };
            for (stream_ptr, tag) in streams {
                // SAFETY: emits opt stream section.
                crate::try_status!(unsafe {
                    sift_rs_f2a_opt_stream_emit(
                        stream_ptr,
                        out.cast::<c_void>(),
                        dir.cast::<c_void>(),
                        nsec,
                        tag,
                        err,
                    )
                });
            }
        }
    }

    // 15. Directory + Trailer
    // SAFETY: pads before directory.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) });
    // SAFETY: builds and writes section directory + trailer.
    let (nsc, dir_off) = unsafe { (*nsec, (*out).len) };
    let tr = SiftScopeTrailerC {
        magic: SIFT_SMETA_META_MAGIC,
        nsec: nsc,
        dir_off,
    };
    // SAFETY: writes section directory.
    crate::try_status!(unsafe {
        sift_f2a_scope_write(
            out.cast::<c_void>(),
            dir.cast::<c_void>(),
            u64::from(nsc) * (size_of::<SiftScopeSecEntryC>() as u64),
            err,
        )
    });
    // SAFETY: writes trailer.
    unsafe { crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &tr, err) }
}
