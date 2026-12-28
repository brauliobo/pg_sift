use super::*;
use sift_pg_base::zero::FromZeros;
#[derive(Debug)]
pub struct SiftR3PartWriteJoinedArgs<'a0, 'a1> {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u32,
    pub part_gen: u64,
    pub level: u16,
    pub src: *const *mut sift_pg_col::host::types::CSiftPart,
    pub sdesc: *const CPartDesc,
    pub n: c_int,
    pub freeze: bool,
    pub preagg_decl: *const c_void,
    pub kll: *mut c_void,
    pub granules_out: &'a0 mut u64,
    pub writer_bytes_out: &'a1 mut u64,
    pub out: *mut CPartDesc,
}
pub unsafe fn sift_r3_part_write_joined(
    SiftR3PartWriteJoinedArgs {
        rel,
        part_id,
        part_gen,
        level,
        src,
        sdesc,
        n,
        freeze,
        preagg_decl,
        kll,
        granules_out,
        writer_bytes_out,
        out,
    }: SiftR3PartWriteJoinedArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut ng64 = 0u64;
        for i in 0..n as usize {
            ng64 += part_ngranules(*src.add(i)) as u64;
        }
        if ng64 > u32::MAX as u64 {
            return Err(corrupt_err(format!(
                "A join of parts would hold {ng64} granules."
            )));
        }
        let ng = ng64 as u32;
        let s0 = *src;
        let nc = part_ncols(s0) as u32;
        let cx = sift_r3_mcxt_current();
        let alloc_huge = |bytes: usize, zero: bool| -> Result<*mut c_void, SiftError> {
            let mut eb2 = SiftErrBuf::default();
            let p = sift_r3_rb_alloc(cx, bytes.max(1), zero, true, &mut eb2);
            if p.is_null() {
                Err(err_from_buf(status_from_eb(&eb2, SiftStatus::ErrOom), &eb2))
            } else {
                Ok(p)
            }
        };
        let alloc_huge_t =
            |cnt: usize, zero: bool, elem_sz: usize| -> Result<*mut c_void, SiftError> {
                alloc_huge(cnt * elem_sz, zero)
            };
        let ng1 = ng.max(1) as usize;
        let dir =
            alloc_huge_t(ng1, false, core::mem::size_of::<CGranuleDesc>())?.cast::<CGranuleDesc>();
        let tix = alloc_huge_t(ng1, false, core::mem::size_of::<CTidIndexEntry>())?
            .cast::<CTidIndexEntry>();
        let tid_end = alloc_huge_t(ng1, false, 4)?.cast::<u32>();
        let zones = alloc_huge_t(
            (nc.max(1) as usize) * (ng as usize),
            true,
            core::mem::size_of::<CZone>(),
        )?
        .cast::<CZone>();
        let tstride_off = alloc_huge_t(ng as usize + 1, false, 4)?.cast::<u32>();
        let first = scope_alloc((n as usize + 1) * 4, false)?.cast::<u32>();
        let mut excs = CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let mut tstrides = CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let mut range_zones = CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let mut skipsec = CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let has_tstride = !sift_part_section(s0, SEC_GRANULE_TSTRIDE).is_null();
        let mut has_preagg = !sift_part_section(s0, SEC_PREAGG).is_null();
        let mut gtotal = 0u64;
        let mut nrows = 0u64;
        let mut goff = 0u32;
        let mut tstride_total = 0u32;
        let mut pmin = 0u64;
        let mut pmax = 0u64;
        for (i, &p) in sift_pg_base::guard::opt_slice(src, n as usize)
            .iter()
            .enumerate()
        {
            let pg = part_ngranules(p);
            let ptix = join_section(
                rel,
                p,
                SEC_TID_INDEX,
                (pg as u64) * core::mem::size_of::<CTidIndexEntry>() as u64,
            )?
            .cast::<CTidIndexEntry>();
            let ptid_end = join_section(rel, p, SEC_TID_OFFSETS, (pg as u64) * 4)?.cast::<u32>();
            let pz = join_section(
                rel,
                p,
                SEC_ZONES,
                (nc as u64) * (pg as u64) * core::mem::size_of::<CZone>() as u64,
            )?
            .cast::<CZone>();
            let mut elen = 0u64;
            let pe = read_sec(rel, p, SEC_VARIANT_EXC, &mut elen)?.cast::<CVariantExcSummary>();
            let nexc = if !pe.is_null() {
                elen / core::mem::size_of::<CVariantExcSummary>() as u64
            } else {
                0
            };
            let pts = if has_tstride {
                join_tstride(rel, p)?
            } else {
                ptr::null()
            };
            let mut pdir = ptr::null_mut();
            let rc = sift_r3_gpw_part_granule_dir_try(rel, p, &mut pdir, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            let rc = sift_r3_gpw_range_zone_join_try(&mut range_zones, rel, p, goff, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            *first.add(i) = goff;
            let fx_frozen = sift_r3_gpw_xid_to_fxid(FROZEN_XID);
            for g in 0..pg {
                let dst_g = (goff + g) as usize;
                let (src_gd, dst_gd) = (pdir.add(g as usize), dir.add(dst_g));
                *dst_gd = *src_gd;
                (*dst_gd).data_off = gtotal;
                (*dst_gd).row_base = nrows;
                if freeze {
                    (*dst_gd).flags =
                        ((*dst_gd).flags & !SIFT_GDESC_SINGLE_XACT) | SIFT_GDESC_ALL_FROZEN;
                    (*dst_gd).single_cmin = 0;
                    (*dst_gd).min_xid = fx_frozen;
                    (*dst_gd).max_xid = fx_frozen;
                }
                *tix.add(dst_g) = *ptix.add(g as usize);
                *tid_end.add(dst_g) = *ptid_end.add(g as usize);
                for c in 0..nc as usize {
                    *zones.add(c * (ng as usize) + dst_g) = *pz.add(c * (pg as usize) + g as usize);
                }
                gtotal += typealign8(gd_data_len(src_gd) as u64);
                nrows += gd_nrows(src_gd) as u64;
            }
            for e in 0..nexc as usize {
                let mut es = *pe.add(e);
                es.granule += goff;
                let rc = sift_r3_gpw_buf_append_try(
                    &mut excs,
                    (&raw const es).cast(),
                    core::mem::size_of::<CVariantExcSummary>() as u64,
                    &mut eb,
                );
                sift_pg_base::pg::error::check_status(rc, &eb)?;
            }
            if has_tstride {
                let h = &*pts.cast::<CTStrideHeader>();
                let off_arr = pts
                    .add(core::mem::size_of::<CTStrideHeader>())
                    .cast::<u32>();
                let first_off = typealign8(
                    core::mem::size_of::<CTStrideHeader>() as u64 + (h.ngranules as u64 + 1) * 4,
                );
                if (tstride_total as u64) + (h.total_strides as u64) > u32::MAX as u64 {
                    return Err(corrupt_err(format!(
                        "A join of parts would hold more than {} time strides.",
                        u32::MAX
                    )));
                }
                for g in 0..pg {
                    *tstride_off.add((goff + g) as usize) =
                        tstride_total + *off_arr.add(g as usize);
                }
                let rc = sift_r3_gpw_buf_append_try(
                    &mut tstrides,
                    pts.add(first_off as usize).cast(),
                    (h.total_strides as u64) * core::mem::size_of::<CTimeStride>() as u64,
                    &mut eb,
                );
                sift_pg_base::pg::error::check_status(rc, &eb)?;
                tstride_total += h.total_strides;
            }
            let mn = part_min_xid(p);
            let mx = part_max_xid(p);
            if pmin == 0 || mn < pmin {
                pmin = mn;
            }
            if pmax == 0 || mx > pmax {
                pmax = mx;
            }
            scope_free(ptix);
            scope_free(ptid_end);
            scope_free(pz);
            if !pe.is_null() {
                scope_free(pe);
            }
            if !pts.is_null() {
                scope_free(pts.cast_mut());
            }
            scope_free(pdir);
            goff += pg;
        }
        *first.add(n as usize) = ng;
        let mut secs = [CSecInput::default(); 26];
        let mut nsec: c_int = 0;
        let mut len = 0u64;
        let schema = read_sec(rel, s0, SEC_SCHEMA, &mut len)?;
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_SCHEMA,
            SIFT_SEC_FLAG_REQUIRED,
            schema.cast(),
            len,
            false,
        );
        let mut deflen = 0u64;
        let defaults = read_sec(rel, s0, SEC_SCHEMA_DEFAULTS, &mut deflen)?;
        if !defaults.is_null() {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_SCHEMA_DEFAULTS,
                0,
                defaults.cast(),
                deflen,
                false,
            );
        }
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_GRANULE_DIR,
            SIFT_SEC_FLAG_REQUIRED,
            dir.cast(),
            (ng as u64) * core::mem::size_of::<CGranuleDesc>() as u64,
            false,
        );
        let mut fill = JoinFill {
            rel,
            src,
            first,
            dir,
            ng,
            at: 0,
            part_idx: 0,
            rec: ptr::null_mut(),
            held_max: 0,
        };
        secs[nsec as usize] = CSecInput {
            tag: SEC_GRANULES,
            flags: SIFT_SEC_FLAG_REQUIRED,
            _pad0: 0,
            data: ptr::null(),
            len: gtotal,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: Some(sift_r3_gpw_join_fill_fn()),
            fill_arg: (&raw mut fill).cast(),
        };
        nsec += 1;
        let mut dict_len = 0u64;
        let dicts = read_sec(rel, s0, SEC_DICTS, &mut dict_len)?;
        if !dicts.is_null() {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_DICTS,
                SIFT_SEC_FLAG_REQUIRED,
                dicts.cast(),
                dict_len,
                false,
            );
        }
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_TID_INDEX,
            0,
            tix.cast(),
            (ng as u64) * core::mem::size_of::<CTidIndexEntry>() as u64,
            false,
        );
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_TID_OFFSETS,
            0,
            tid_end.cast(),
            (ng as u64) * 4,
            false,
        );
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_ZONES,
            0,
            zones.cast(),
            (nc as u64) * (ng as u64) * core::mem::size_of::<CZone>() as u64,
            false,
        );
        let (mut alen, mut asec) = (0u64, ptr::null_mut());
        crate::f2::storage::part::agg_totals::sift_rs_part_agg_totals_join(
            rel, src, n, ng, &mut alen, &mut asec,
        )?;
        super::super::write_stream::add_nonnull_sec(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_AGG_TOTALS,
            asec.cast(),
            alen,
        );
        if has_preagg {
            let (mut palen, mut pasec) = (0u64, ptr::null_mut());
            sift_r3_gpw_preagg_join_try(rel, src, n, dir, preagg_decl, &mut palen, &mut pasec)?;
            super::super::write_stream::add_nonnull_sec(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_PREAGG,
                pasec.cast(),
                palen,
            );
            has_preagg = !pasec.is_null();
        }
        if has_tstride {
            part_add_tstride_section_impl(
                secs.as_mut_ptr(),
                &mut nsec,
                ng,
                tstride_off,
                &tstrides,
            )?;
        }
        let mut ext_flags = 0u8;
        if nrows <= u32::MAX as u64 && any_tid_hash(src, n) {
            let mut hlen = 0u64;
            let hash = join_tid_hash(crate::storage::granule::part::join::JoinTidHashArgs {
                rel,
                src,
                n,
                first,
                dir,
                ng,
                nrows,
                len: &mut hlen,
            })?;
            ext_flags |= SIFT_PART_EXT_TID_HASH;
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_TID_HASH,
                0,
                hash.cast(),
                hlen,
                false,
            );
        }
        if range_zones.len > 0 {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_RANGE_ZONES,
                0,
                range_zones.data.cast(),
                range_zones.len,
                false,
            );
        }
        if excs.len > 0 {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_VARIANT_EXC,
                0,
                excs.data.cast(),
                excs.len,
                false,
            );
        }
        if n == 1 {
            let pt = read_sec(rel, s0, SEC_POINT, &mut len)?;
            if !pt.is_null() {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_POINT,
                    0,
                    pt.cast(),
                    len,
                    false,
                );
            }
        }
        let mut aux = CAuxBudget::default();
        sift_aux_begin(
            (&raw mut aux).cast(),
            gtotal + dict_len,
            gtotal + dict_len,
            inline_sec_bytes(&secs, nsec as usize),
            nrows.min(u32::MAX as u64) as u32,
            ng,
            level as u32,
        );
        let before = nsec;
        let rc = sift_r3_gpw_marks_join_try(
            rel,
            src,
            n,
            secs.as_mut_ptr(),
            &mut nsec,
            &mut ext_flags,
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        for sec in &secs[before as usize..nsec as usize] {
            if sec.tag == SEC_KEY_MARKS {
                sift_aux_marks(
                    (&raw mut aux).cast(),
                    sift_key_marks_aux_bytes(sec.data, sec.len),
                );
            } else if sec.tag == SEC_COL_STATS {
                sift_aux_charge((&raw mut aux).cast(), sec.len);
            }
        }
        let skip_ok = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_gpw_skip_join_try(rel, src.cast(), n, &mut aux, &mut skipsec, output, eb)
        })?;
        if skip_ok {
            sift_aux_charge((&raw mut aux).cast(), skipsec.len);
            super::super::write_stream::add_nonnull_sec(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_SKIP_INDEX,
                skipsec.data.cast(),
                skipsec.len,
            );
        }
        if !kll.is_null() {
            sift_r3_gpw_kll_add_sec_try(kll, secs.as_mut_ptr(), &mut nsec)?;
        }
        let gens = scope_alloc((n as usize) * 8, false)?.cast::<u64>();
        for i in 0..n as usize {
            *gens.add(i) = pdesc_part_gen(sdesc.add(i));
        }
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_JOIN_SOURCE_GENS,
            0,
            gens.cast(),
            (n as u64) * 8,
            false,
        );
        let mut tmin = [0i64; SIFT_MANIFEST_TIME_COLS];
        let mut tmax = [0i64; SIFT_MANIFEST_TIME_COLS];
        let mut gr = SIFT_GRANULE_ROWS as u32;
        if sift_r3_gpw_is_testing() {
            gr = part_granule_rows(s0);
            for i in 1..n as usize {
                gr = gr.max(part_granule_rows(*src.add(i)));
            }
        }
        let fx_frozen = sift_r3_gpw_xid_to_fxid(FROZEN_XID);
        let pin = CPartIn {
            part_id,
            part_gen,
            level,
            ncols: nc as u16,
            flags: (part_flags(s0) & SIFT_PART_FLAG_UNKEYED)
                | joined_built(sdesc, n, level)
                | SIFT_PART_FLAG_ALL_VISIBLE
                | joined_time_bounds(sdesc, n, &mut tmin, &mut tmax),
            nrows,
            ngranules: ng,
            granule_rows: gr,
            min_xid: if freeze { fx_frozen } else { pmin },
            max_xid: if freeze { fx_frozen } else { pmax },
            sections: secs.as_ptr(),
            nsections: nsec,
            inline_extent_cap: -1,
            bulk_tail: true,
            ..CPartIn::default()
        };
        let mut d: CPartDesc = FromZeros::new_zeroed();
        let rc = sift_r3_gpw_part_write_try(rel, &pin, &mut d, &mut eb);
        if !fill.rec.is_null() {
            scope_free(fill.rec);
        }
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let mut wb = fill.held_max + (SIFT_PAGE_PAYLOAD as u64);
        for sec in secs.iter().take(nsec as usize) {
            if sec.fill.is_none() {
                wb += sec.len;
            }
        }
        *pdesc_ext_flags_mut(&mut d) |=
            ext_flags | if has_preagg { SIFT_PART_EXT_PREAGG } else { 0 };
        ptr::copy_nonoverlapping(
            pdesc_key_lo_ptr(sdesc),
            pdesc_key_lo_mut(&mut d),
            SIFT_BOUND_BYTES,
        );
        ptr::copy_nonoverlapping(
            pdesc_key_hi_ptr(sdesc.add(n as usize - 1)),
            pdesc_key_hi_mut(&mut d),
            SIFT_BOUND_BYTES,
        );
        ptr::copy_nonoverlapping(
            tmin.as_ptr(),
            pdesc_time_min_mut(&mut d),
            SIFT_MANIFEST_TIME_COLS,
        );
        ptr::copy_nonoverlapping(
            tmax.as_ptr(),
            pdesc_time_max_mut(&mut d),
            SIFT_MANIFEST_TIME_COLS,
        );
        *writer_bytes_out = wb;
        *granules_out = ng as u64;
        *out = d;
        Ok(())
    }
}
