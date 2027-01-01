use super::*;
use sift_abi::xid::fxid_older;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;

pub unsafe fn sift_r3_part_write_joined(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    part_gen: u64,
    level: u16,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    descs: &[CSiftPartDesc],
    freeze: bool,
    preagg_decl: *const c_void,
    kll: *mut c_void,
    granules_out: &mut u64,
    writer_bytes_out: &mut u64,
    out: *mut CPartDesc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = descs.len() as c_int;
        let parts = opt_slice(src, descs.len());
        let sources = parts.iter().map(|&p| open_part(p)).collect::<Result<Vec<_>, _>>()?;
        let Some((&s0, rest)) = sources.split_first() else {
            return Err(corrupt_err("A join requires a source part."));
        };
        let ng64: u64 = sources.iter().map(|&p| u64::from(p.ngranules())).sum();
        if ng64 > u32::MAX as u64 {
            return Err(corrupt_err(format!("A join of parts would hold {ng64} granules.")));
        }
        let ng = ng64 as u32;
        let nc = s0.ncols() as u32;
        let cx = sift_r3_mcxt_current();
        let alloc_huge = |bytes: usize, zero: bool| -> Result<*mut c_void, SiftError> {
            sift_f2d_alloc_huge(cx.as_ref(), bytes.max(1), zero)
        };
        let alloc_huge_t = |cnt: usize, zero: bool, elem_sz: usize| -> Result<*mut c_void, SiftError> {
            alloc_huge(cnt * elem_sz, zero)
        };
        let ng1 = ng.max(1) as usize;
        let dir = alloc_huge_t(ng1, false, core::mem::size_of::<CGranuleDesc>())?.cast::<CGranuleDesc>();
        let tix = alloc_huge_t(ng1, false, core::mem::size_of::<CTidIndexEntry>())?.cast::<CTidIndexEntry>();
        let tid_end = alloc_huge_t(ng1, false, 4)?.cast::<u32>();
        let zones =
            alloc_huge_t((nc.max(1) as usize) * (ng as usize), true, core::mem::size_of::<CZone>())?.cast::<CZone>();
        let tstride_off = alloc_huge_t(ng as usize + 1, false, 4)?.cast::<u32>();
        let mut first = Vec::with_capacity(sources.len() + 1);
        let mut excs = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        let mut tstrides = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        let mut range_zones = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        let mut skipsec = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        let has_tstride = s0.has(SEC_GRANULE_TSTRIDE);
        let mut has_preagg = s0.has(SEC_PREAGG);
        let mut gtotal = 0u64;
        let mut nrows = 0u64;
        let mut goff = 0u32;
        let mut tstride_total = 0u32;
        let mut pmin = 0u64;
        let mut pmax = 0u64;
        for &p in &sources {
            let pg = p.ngranules();
            let ptix =
                join_section(&*rel, p, SEC_TID_INDEX, (pg as u64) * core::mem::size_of::<CTidIndexEntry>() as u64)?
                    .as_ptr()
                    .cast::<CTidIndexEntry>();
            let ptid_end = join_section(&*rel, p, SEC_TID_OFFSETS, (pg as u64) * 4)?.as_ptr().cast::<u32>();
            let pz =
                join_section(&*rel, p, SEC_ZONES, (nc as u64) * (pg as u64) * core::mem::size_of::<CZone>() as u64)?
                    .as_ptr()
                    .cast::<CZone>();
            let pe_bytes = read_sec(&*rel, p, SEC_VARIANT_EXC)?;
            let pe = pe_bytes.map_or(ptr::null(), |b| b.as_ptr().cast::<CVariantExcSummary>());
            let nexc = pe_bytes.map_or(0, |b| b.len() as u64 / core::mem::size_of::<CVariantExcSummary>() as u64);
            let pts = if has_tstride { Some(join_tstride(&*rel, p)?.as_ptr().cast::<c_char>()) } else { None };
            let pdir = part_granule_dir(&*rel, p)?;
            crate::f2::storage::granule::put::sift_rs_range_zone_join(&mut range_zones, &*rel, &*p.as_ptr(), goff)?;
            first.push(goff);
            let fx_frozen = sift_r3_gpw_xid_to_fxid(FROZEN_XID);
            let start = goff as usize;
            let end = start + pg as usize;
            copy_opt(ptix, tix.add(start), pg as usize);
            copy_opt(ptid_end, tid_end.add(start), pg as usize);
            let src_zones = opt_slice(pz, nc as usize * pg as usize);
            let dst_zones = opt_slice_mut(zones, nc as usize * ng as usize);
            for c in 0..nc as usize {
                let at = c * ng as usize;
                dst_zones[at + start..at + end].copy_from_slice(&src_zones[c * pg as usize..(c + 1) * pg as usize]);
            }
            for (g, src_gd) in (&*pdir).iter().enumerate() {
                let dst_gd = dir.add(start + g);
                dst_gd.write(*src_gd);
                let dst_gd = &mut *dst_gd;
                dst_gd.data_off = gtotal;
                dst_gd.row_base = nrows;
                if freeze {
                    dst_gd.flags = (dst_gd.flags & !SIFT_GDESC_SINGLE_XACT) | SIFT_GDESC_ALL_FROZEN;
                    dst_gd.single_cmin = 0;
                    dst_gd.min_xid = fx_frozen;
                    dst_gd.max_xid = fx_frozen;
                }
                gtotal += typealign8(src_gd.data_len as u64);
                nrows += src_gd.nrows as u64;
            }
            for mut es in opt_slice(pe, nexc as usize).iter().copied() {
                es.granule += goff;
                sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(&mut excs, core::slice::from_ref(&es)))?;
            }
            if let Some(pts) = pts {
                let h = &*pts.cast::<CTStrideHeader>();
                let off_arr = pts.add(core::mem::size_of::<CTStrideHeader>()).cast::<u32>();
                let first_off =
                    typealign8(core::mem::size_of::<CTStrideHeader>() as u64 + (h.ngranules as u64 + 1) * 4);
                if (tstride_total as u64) + (h.total_strides as u64) > u32::MAX as u64 {
                    return Err(corrupt_err(format!(
                        "A join of parts would hold more than {} time strides.",
                        u32::MAX
                    )));
                }
                let offsets = opt_slice_mut(tstride_off.cast::<core::mem::MaybeUninit<u32>>(), ng as usize + 1);
                for (dst, &offset) in offsets[start..end].iter_mut().zip(opt_slice(off_arr, pg as usize)) {
                    dst.write(tstride_total + offset);
                }
                sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(
                    &mut tstrides,
                    opt_slice(
                        pts.add(first_off as usize).cast::<u8>(),
                        h.total_strides as usize * core::mem::size_of::<CTimeStride>()
                    )
                ))?;
                tstride_total += h.total_strides;
            }
            pmin = fxid_older(pmin, p.hdr().min_xid);
            let mx = p.hdr().max_xid;
            if pmax == 0 || mx > pmax {
                pmax = mx;
            }
            scope_free(ptix.cast_mut());
            scope_free(ptid_end.cast_mut());
            scope_free(pz.cast_mut());
            if !pe.is_null() {
                scope_free(pe.cast_mut());
            }
            if let Some(pts) = pts {
                scope_free(pts.cast_mut());
            }
            scope_free(pdir.cast::<CGranuleDesc>());
            goff += pg;
        }
        first.push(ng);
        let mut secs = [CSecInput::default(); 26];
        let mut nsec: c_int = 0;
        let schema = read_sec(&*rel, s0, SEC_SCHEMA)?.unwrap_or(&[]);
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_SCHEMA,
            SIFT_SEC_FLAG_REQUIRED,
            if schema.is_empty() { ptr::null() } else { schema.as_ptr().cast() },
            schema.len() as u64,
            false,
        );
        if let Some(defaults) = read_sec(&*rel, s0, SEC_SCHEMA_DEFAULTS)? {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_SCHEMA_DEFAULTS,
                0,
                defaults.as_ptr().cast(),
                defaults.len() as u64,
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
            rel: &*rel,
            src: &sources,
            first: &first,
            dir: opt_slice(dir, ng as usize),
            at: 0,
            part_idx: 0,
            rec: None,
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
        let dict_len = if let Some(dicts) = read_sec(&*rel, s0, SEC_DICTS)? {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_DICTS,
                SIFT_SEC_FLAG_REQUIRED,
                dicts.as_ptr().cast(),
                dicts.len() as u64,
                false,
            );
            dicts.len() as u64
        } else {
            0
        };
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_TID_INDEX,
            0,
            tix.cast(),
            (ng as u64) * core::mem::size_of::<CTidIndexEntry>() as u64,
            false,
        );
        sift_part_add_section(secs.as_mut_ptr(), &mut nsec, SEC_TID_OFFSETS, 0, tid_end.cast(), (ng as u64) * 4, false);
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
        crate::f2::storage::part::agg_totals::sift_rs_part_agg_totals_join(&*rel, src, n, ng, &mut alen, &mut asec)?;
        super::super::write_stream::add_nonnull_sec(&mut secs, &mut nsec, SEC_AGG_TOTALS, asec.cast(), alen);
        if has_preagg {
            let (mut palen, mut pasec) = (0u64, ptr::null_mut());
            crate::f2::storage::preagg::v2_join::sift_rs_preagg_v2_join(
                &*rel,
                src,
                n,
                dir,
                preagg_decl,
                &mut palen,
                &mut pasec,
            )?;
            super::super::write_stream::add_nonnull_sec(&mut secs, &mut nsec, SEC_PREAGG, pasec.cast(), palen);
            has_preagg = !pasec.is_null();
        }
        if has_tstride {
            part_add_tstride_section_impl(
                &mut secs,
                &mut nsec,
                opt_slice_mut(tstride_off, ng as usize + 1),
                &tstrides,
            )?;
        }
        let mut ext_flags = 0u8;
        if nrows <= u32::MAX as u64 && sources.iter().any(|&p| p.has(SEC_TID_HASH)) {
            let mut hlen = 0u64;
            let hash = join_tid_hash(&*rel, &sources, fill.dir, nrows, &mut hlen)?;
            ext_flags |= SIFT_PART_EXT_TID_HASH;
            sift_part_add_section(secs.as_mut_ptr(), &mut nsec, SEC_TID_HASH, 0, hash.cast(), hlen, false);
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
            sift_part_add_section(secs.as_mut_ptr(), &mut nsec, SEC_VARIANT_EXC, 0, excs.data.cast(), excs.len, false);
        }
        if n == 1
            && let Some(pt) = read_sec(&*rel, s0, SEC_POINT)?
        {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_POINT,
                0,
                pt.as_ptr().cast(),
                pt.len() as u64,
                false,
            );
        }

        let mut aux = sift_aux_begin(
            gtotal + dict_len,
            gtotal + dict_len,
            inline_sec_bytes(&secs, nsec as usize),
            nrows.min(u32::MAX as u64) as u32,
            ng,
            level as u32,
        );
        let before = nsec;
        let src_refs: Vec<&sift_pg_col::host::types::CSiftPart> =
            sift_pg_base::guard::opt_slice(src, n.max(0) as usize).iter().map(|&p| &*p).collect();
        crate::f2::storage::part::marks::sift_rs_f2_marks_join(
            &*rel,
            &src_refs,
            sift_pg_base::guard::opt_slice_mut(secs.as_mut_ptr().cast(), secs.len()),
            &mut nsec,
            &mut ext_flags,
        )?;
        for sec in &secs[before as usize..nsec as usize] {
            if sec.tag == SEC_KEY_MARKS {
                sift_aux_marks(
                    &mut aux,
                    sift_key_marks_aux_bytes(sift_pg_base::guard::opt_slice(sec.data, sec.len as usize)),
                );
            } else if sec.tag == SEC_COL_STATS {
                sift_aux_charge(Some(&mut aux), sec.len);
            }
        }
        let skip_ok = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_gpw_skip_join_try(rel, src.cast(), n, (&raw mut aux).cast(), &mut skipsec, output, eb)
        })?;
        if skip_ok {
            sift_aux_charge(Some(&mut aux), skipsec.len);
            super::super::write_stream::add_nonnull_sec(
                &mut secs,
                &mut nsec,
                SEC_SKIP_INDEX,
                skipsec.data.cast(),
                skipsec.len,
            );
        }
        if let Some(section) =
            kll.cast::<crate::host::CSiftF2KllBuild<'_>>().as_mut().and_then(crate::host::sift_rs_f2_kll_add_section)
        {
            secs[nsec as usize] = section;
            nsec += 1;
        }
        let gens: Vec<_> = descs.iter().map(|d| d.part_gen).collect();
        sift_part_add_section(
            secs.as_mut_ptr(),
            &mut nsec,
            SEC_JOIN_SOURCE_GENS,
            0,
            gens.as_ptr().cast(),
            (n as u64) * 8,
            false,
        );
        let mut tmin = [0i64; SIFT_MANIFEST_TIME_COLS];
        let mut tmax = [0i64; SIFT_MANIFEST_TIME_COLS];
        let mut gr = SIFT_GRANULE_ROWS as u32;
        if cfg!(feature = "testing") {
            gr = rest.iter().fold(s0.hdr().granule_rows, |rows, p| rows.max(p.hdr().granule_rows));
        }
        let fx_frozen = sift_r3_gpw_xid_to_fxid(FROZEN_XID);
        let pin = CPartIn {
            part_id,
            part_gen,
            level,
            ncols: nc as u16,
            flags: (s0.hdr().flags & SIFT_PART_FLAG_UNKEYED)
                | joined_built(descs, level)
                | SIFT_PART_FLAG_ALL_VISIBLE
                | joined_time_bounds(descs, &mut tmin, &mut tmax),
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
        let res = crate::f2::storage::part::base::format_exports::sift_r3_part_write(&*rel, &pin).map(|desc| d = desc);
        fill.release();
        res?;
        let mut wb = fill.held_max + (SIFT_PAGE_PAYLOAD as u64);
        for sec in secs.iter().take(nsec as usize) {
            if sec.fill.is_none() {
                wb += sec.len;
            }
        }
        let full = &mut *ptr::from_mut(&mut d).cast::<CSiftPartDesc>();
        full.ext_flags |= ext_flags | if has_preagg { SIFT_PART_EXT_PREAGG } else { 0 };
        full.key_lo = descs[0].key_lo;
        full.key_hi = descs[rest.len()].key_hi;
        full.time_min = tmin;
        full.time_max = tmax;
        *writer_bytes_out = wb;
        *granules_out = ng as u64;
        *out = d;
        Ok(())
    }
}
