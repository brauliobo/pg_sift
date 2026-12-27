use super::*;
use sift_pg_base::host_result;

fn sc_drop_pin(s: &mut ScanStateRs) {
    if !s.remote_pf.is_null() {
        unsafe { sift_tier_pf_close(s.remote_pf) };
        s.remote_pf = ptr::null_mut();
    }
    s.pf_next_g = 0;
    if !s.pin.is_null() {
        unsafe { sift_f2_pin_unhold(s.pin.cast()) };
        s.pin = ptr::null_mut();
    }
}

pub(super) fn sc_drop_gb(s: &mut ScanStateRs) {
    if !s.gb.is_null() {
        unsafe { sift_f2_gbuf_unhold(s.gb.cast()) };
        s.gb = ptr::null_mut();
    }
    s.loaded = false;
}

pub(super) fn sc_release(s: &mut ScanStateRs) {
    sc_drop_gb(s);
    sc_drop_pin(s);
    if !s.page.is_null() {
        unsafe { sift_rs_tbl_f2_page_end(s.page) };
        s.page = ptr::null_mut();
    }
}

pub(super) fn sc_restart(s: &mut ScanStateRs) {
    if let Some(c) = s.cursor.as_mut() {
        unsafe {
            sift_source_close(&mut c.source);
            **c = zeroed();
        }
    }
    s.span_lo = 0;
    s.span_hi = 0;
    if let Some(vp) = s.validate_parts.as_mut() {
        vp.next = vp.begin;
    }
}

pub(super) fn sc_cap_root(s: &mut ScanStateRs) -> Result<(), SiftError> {
    let mut eio = CSiftF2PgIo {
        p0: s.rel.cast(),
        p1: s.cx.cast(),
        ..Default::default()
    };
    d_op(22, &mut eio)?;
    if eio.b0 {
        unsafe { crate::pg_leaf::scan_prune::sp_read_root_try(s.rel, &mut s.root) }?;
    } else {
        let v = unsafe { view_matching_res(s.rel, s.store, ptr::null(), ptr::null_mut(), s.cx)? };
        s.view = unsafe { sift_col_delta_scan_set_view(s.delta.cast(), v.cast()) }.cast();
        s.root = CScanRoot {
            block: INVALID_BLOCK_NUMBER,
            level: 0,
            version: unsafe { (*s.view).manifest_version },
        };
    }
    Ok(())
}

unsafe extern "C" fn sc_pf_want_cb(a: *mut c_void, g: u32) -> bool {
    let s = unsafe { &*a.cast::<ScanStateRs>() };
    let mut ex = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_tbl_f2_prune_granule(
                s.prune,
                s.rel,
                s.store.cast(),
                s.pin.cast(),
                g,
                ptr::null(),
                &mut ex,
            )
        })
    };
    st == SiftStatus::Ok && !ex
}

fn sc_next_src(
    s: &mut ScanStateRs,
    c: &mut CUnitCursor,
    work: &mut CSiftScanWork,
) -> Result<Option<CScanPartRef>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        loop {
            if !c.open {
                let mut got = false;

                crate::pg_leaf::scan_prune::sp_next_partition_try(
                    s.rel,
                    s.root,
                    ptr::from_mut(c).cast(),
                    ptr::from_mut(work).cast(),
                    &mut got,
                )?;
                if !got {
                    return Ok(None);
                }
            }
            let e = c.entries[(c.next[0] - 1) as usize];
            if c.index == c.page.n {
                let bef = c.source.reads;
                let more =
                    sift_source_next(s.rel, ptr::from_ref(&e).cast(), &mut c.source, &mut c.page);
                work.source_pages += c.source.reads - bef;
                work.peak = work.peak.max(c.source.peak);
                c.index = 0;
                if !more {
                    c.open = false;
                    c.page.n = 0;
                    if c.tail.l0_head == INVALID_BLOCK_NUMBER
                        || sift_rs_tbl_f2_prune_slab(s.prune, ptr::from_ref(&c.tail).cast())
                    {
                        continue;
                    }
                    if s.slabs.is_null() {
                        let old = sift_r3_mcxt_switch(s.cx);
                        let r = host_result!(sift_f2s3_chk_mcxt_create_try(
                            c"sift scan slab rows".as_ptr(),
                            &mut s.slabs
                        ));
                        sift_r3_mcxt_switch(old);
                        r?;
                    }
                    let mut d: CSiftPartDesc = zeroed();
                    if !sift_f2_slab_desc_read(
                        s.rel,
                        s.store,
                        ptr::from_ref(&e),
                        c.tail.l0_head,
                        ptr::from_mut(&mut d),
                        s.slabs,
                    ) {
                        continue;
                    }
                    return Ok(Some(CScanPartRef {
                        entry: e,
                        desc: d,
                        tail: c.tail,
                        manifest_ver: s.root.version,
                        cd_off: 0,
                    }));
                }
            }
            let desc = c.page.parts[c.index as usize];
            c.index += 1;
            return Ok(Some(CScanPartRef {
                entry: e,
                desc: core::ptr::read(ptr::from_ref(&desc).cast()),
                tail: c.tail,
                manifest_ver: s.root.version,
                cd_off: 0,
            }));
        }
    }
}

fn sc_cur_take(
    s: &mut ScanStateRs,
    c: &mut CUnitCursor,
    work: &mut CSiftScanWork,
) -> Result<Option<CScanPartRef>, SiftError> {
    if s.view.is_null() {
        if s.root.block != INVALID_BLOCK_NUMBER {
            return sc_next_src(s, c, work);
        }
        let par = unsafe {
            &*s.par
                .cast::<crate::pg_leaf::scan_prune::CSiftTblF2Parallel>()
        };
        if c.frozen == par.nfrozen {
            return Ok(None);
        }
        let idx = c.frozen as usize;
        c.frozen += 1;
        return Ok(Some(unsafe { *par.frozen.as_ptr().add(idx) }));
    }
    let v = unsafe { &*s.view };
    if let Some(vp) = s.validate_parts.as_mut() {
        if vp.next == vp.end {
            return Ok(None);
        }
        let item = vp.parts[vp.next];
        vp.next += 1;
        return Ok(Some(CScanPartRef {
            entry: unsafe { *v.partitions.add(item.partition) },
            desc: unsafe { *item.desc },
            tail: unsafe { *v.tails.add(item.partition) },
            manifest_ver: v.manifest_version,
            cd_off: 0,
        }));
    }
    while (c.frozen as c_int) < v.npartitions
        && c.index == unsafe { (*v.partlists.add(c.frozen as usize)).nparts } as u32
    {
        c.frozen += 1;
        c.index = 0;
    }
    if (c.frozen as c_int) == v.npartitions {
        return Ok(None);
    }
    let fz = c.frozen as usize;
    let ix = c.index as usize;
    c.index += 1;
    Ok(Some(CScanPartRef {
        entry: unsafe { *v.partitions.add(fz) },
        desc: unsafe { *(*v.partlists.add(fz)).parts.add(ix) },
        tail: unsafe { *v.tails.add(fz) },
        manifest_ver: v.manifest_version,
        cd_off: 0,
    }))
}

fn sc_list_units(
    s: &mut ScanStateRs,
    c: &mut CUnitCursor,
    w: &mut CScanWindow,
    work: &mut CSiftScanWork,
    base: i64,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let old = sift_r3_mcxt_switch(s.cx);
        let res = (|| -> Result<bool, SiftError> {
            let mut part: CScanPartRef = if c.granule != 0 || c.span != 0 {
                w.parts[(w.nparts - 1) as usize]
            } else {
                if !s.slabs.is_null() {
                    pg_mcxt_reset(s.slabs);
                }
                zeroed()
            };
            w.nparts = 0;
            w.n = 0;
            w.prefix[0] = base;
            while !c.done && (w.nparts as usize) < w.parts.len() && (w.n as usize) < w.units.len() {
                crate::pg_leaf::check_interrupts()?;
                if c.granule == 0 && c.span == 0 {
                    match sc_cur_take(s, c, work)? {
                        Some(p) => part = p,
                        None => {
                            c.done = true;
                            break;
                        }
                    }
                }
                if (s.has_range && part_tid_excludes(&part.desc, s.mintid, s.maxtid))
                    || sift_rs_tbl_f2_prune_part(
                        s.prune,
                        part.tail.has_col_delta,
                        ptr::from_ref(&part.desc).cast(),
                    )
                {
                    work.skipped += 1;
                    continue;
                }
                let mut sp: CSiftF2Spans = zeroed();
                let mut n = 0;

                crate::pg_leaf::scan_prune::pr_spans_try(
                    s.prune,
                    s.rel,
                    s.store,
                    ptr::from_ref(&part.entry).cast(),
                    part.tail.has_col_delta,
                    ptr::from_ref(&part.desc).cast(),
                    ptr::from_mut(&mut sp).cast(),
                    &mut n,
                )?;
                if n > 0 {
                    w.parts[w.nparts as usize] = part;
                    w.nparts += 1;
                }
                while c.span < n && (w.n as usize) < w.units.len() {
                    let it = *sp.items.add(c.span as usize);
                    let f = c.granule.max(it[0]);
                    let e = it[1];
                    let l = (e - f).min(SIFT_TBL_SCAN_UNIT_GRANULES);
                    let wn = w.n as usize;
                    w.units[wn] = CScanUnit {
                        part_idx: (w.nparts - 1) as u32,
                        first: f,
                        n: l,
                    };
                    w.prefix[wn + 1] = w.prefix[wn] + i64::from(l);
                    w.n += 1;
                    c.granule = f + l;
                    if c.granule == e {
                        c.span += 1;
                        c.granule = 0;
                    }
                }
                if c.span == n {
                    c.span = 0;
                }
                if !sp.items.is_null() && sp.items != sp.local.as_mut_ptr() {
                    sift_host_free(sp.items);
                }
            }
            Ok(w.n != 0)
        })();
        sift_r3_mcxt_switch(old);
        let ok = res?;
        if ok {
            work.windows += 1;
        }
        work.parts = work.parts.max(w.nparts as u32);
        work.units = work.units.max(w.n as u32);
        Ok(ok)
    }
}

pub(super) fn sc_seek(s: &mut ScanStateRs, g: i64) -> Result<bool, SiftError> {
    if g < s.span_lo {
        s.work.rewinds += 1;
        sc_restart(s);
    }
    while g >= s.span_hi {
        let mut cursor = s.cursor.take().unwrap();
        let mut window = s.window.take().unwrap();
        let mut work = s.work;
        let ok = sc_list_units(s, &mut cursor, &mut window, &mut work, s.span_hi);
        s.work = work;
        let new_hi = window.prefix[window.n as usize];
        s.cursor = Some(cursor);
        s.window = Some(window);
        if !ok? {
            s.span_lo = s.span_hi;
            return Ok(false);
        }
        s.span_lo = s.span_hi;
        s.span_hi = new_hi;
    }
    Ok(true)
}

pub(super) fn sc_complete(s: &mut ScanStateRs) -> Result<(), SiftError> {
    if !s.counted {
        let _ = sc_seek(s, i64::MAX)?;
        s.total = s.span_hi;
        s.counted = true;
        sc_restart(s);
    }
    Ok(())
}

pub(super) fn sc_load_g(s: &mut ScanStateRs, g_idx: i64) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let w = s.window.as_ref().unwrap();
        let (mut lo, mut hi) = (0usize, (w.n as usize).saturating_sub(1));
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            if w.prefix[m + 1] <= g_idx {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        let u = w.units[lo];
        let p = w.parts[u.part_idx as usize];
        let g = u.first + (g_idx - w.prefix[lo]) as u32;
        sc_drop_gb(s);
        s.deleted = 0;
        let same_pin = !s.pin.is_null()
            && s.pin_part_id == p.entry.part_id
            && (*s.pin).desc.part_gen == p.desc.part_gen
            && (*s.pin).desc.header_blk == p.desc.header_blk;
        if !same_pin {
            sc_drop_pin(s);
            s.saw_col_delta |= p.tail.has_col_delta;
            s.pin_part_id = p.entry.part_id;
            let mut tv = p.tail;
            if p.cd_off != 0 {
                tv.cd_entries = (s.par.cast::<u8>().add(p.cd_off)).cast();
            }

            sift_col_delta_scan_set_tail(
                s.delta.cast(),
                ptr::from_ref(&p.entry).cast(),
                ptr::from_ref(&tv).cast(),
                p.manifest_ver,
            );

            let mut pin_raw = ptr::null_mut();

            sift_r3_pin_open(
                s.rel,
                s.store,
                ptr::from_ref(&p.desc).cast(),
                p.entry.part_id as u32,
                false,
                &mut pin_raw,
            )?;
            s.pin = hold_pin_try(pin_raw)?.cast();
        }
        let gd = &*(*s.pin).gdir.add(g as usize);
        if s.has_range && (gd.tid_max < s.mintid || gd.tid_min > s.maxtid) {
            return Ok(false);
        }
        if !s.prune.is_null() {
            let mut gm = ptr::null();

            sift_rs_col_delta_scan_granule(
                s.delta.cast(),
                ptr::from_ref(&p.entry).cast(),
                s.pin.cast(),
                g,
                &mut gm,
            )?;
            let mut ex = false;

            sift_rs_tbl_f2_prune_granule(
                s.prune,
                s.rel,
                s.store.cast(),
                s.pin.cast(),
                g,
                gm,
                &mut ex,
            )?;
            if ex {
                return Ok(false);
            }
        }
        s.unit = lo;
        if s.par.is_null() {
            s.work.reads += 1;
        } else {
            s.parallel_read = true;
        }
        let is_remote = *(*s.pin).part.byte_add(80).cast::<bool>();
        if is_remote {
            sift_tier_pf_table_step(
                s.rel,
                s.pin.cast(),
                g,
                s.cx,
                ptr::from_mut(&mut s.remote_pf),
                &mut s.pf_next_g,
                &mut s.pf_cb_armed,
                if s.prune.is_null() {
                    None
                } else {
                    Some(sc_pf_want_cb)
                },
                ptr::from_mut(s).cast(),
            );
        }
        let mut gb_io = CSiftF2PgIo {
            p0: s.rel.cast(),
            p2: s.store.cast(),
            p3: s.pin.cast(),
            p4: s.cx.cast(),
            a: u32::from((s.flags & SO_TYPE_ANALYZE) != 0),
            b: g,
            ..Default::default()
        };
        d_op(20, &mut gb_io)?;
        let held = hold_gbuf_try(gb_io.p2)?;
        s.gb = if (s.flags & SO_TYPE_ANALYZE) != 0 {
            sift_f2_gbuf_load_maint(s.rel, held).cast()
        } else {
            held.cast()
        };

        sift_rs_col_delta_scan_attach(s.delta.cast(), ptr::from_ref(&p.entry).cast(), s.gb.cast())?;
        if !s.pdel_valid || s.pdel_part != p.entry.part_id {
            let refresh = |index: &mut *mut c_void, snap| -> Result<(), SiftError> {
                sift_pdel_idx_free(core::mem::replace(index, ptr::null_mut()));
                *index = crate::pg_leaf::mvcc::pending_index_head_res(
                    s.rel,
                    p.entry.part_id,
                    p.tail.pd_head,
                    snap,
                )?;
                Ok(())
            };
            refresh(&mut s.pdel, s.snap)?;
            if !s.alive_snap.is_null() {
                refresh(&mut s.alive_pdel, s.alive_snap.cast())?;
            }
            s.pdel_part = p.entry.part_id;
            s.pdel_valid = true;
        }
        let mut ins = 0u16;

        crate::pg_leaf::mvcc::vis_inserts_try(
            ptr::from_mut(&mut s.vis).cast(),
            s.gb.cast(),
            s.sel.as_mut_ptr(),
            &mut ins,
        )?;
        let nrows = (*s.gb).nrows;
        s.deleted = if (s.flags & SO_TYPE_ANALYZE) != 0 && ins < nrows {
            sift_rs_tbl_f2_vis_failed_inserts(s.gb.cast(), s.sel.as_ptr())
        } else {
            0
        };
        let mut n = 0u16;
        if ins > 0 {
            let vis_p = ptr::from_mut(&mut s.vis).cast();

            crate::pg_leaf::mvcc::vis_deletes_try(
                vis_p,
                s.gb.cast(),
                s.pdel,
                s.sel.as_mut_ptr(),
                &mut n,
            )?;
        }
        s.deleted += ins - n;
        if !s.alive_snap.is_null() {
            let mut _an = 0u16;
            let av_p = ptr::from_mut(&mut s.alive_vis).cast();

            sift_rs_tbl_f2_vis_granule(
                av_p,
                s.gb.cast(),
                s.alive_pdel,
                s.alive.as_mut_ptr(),
                &mut _an,
            )?;
        }
        if n > 0 && s.has_range {
            let mut tids = ptr::null();
            sift_r3_gbuf_tids(s.gb.cast(), &mut tids)?;
            for (r, &t) in sift_pg_base::guard::opt_slice(tids, usize::from(nrows))
                .iter()
                .enumerate()
            {
                if t < s.mintid || t > s.maxtid {
                    s.sel[r / 64] &= !(1u64 << (r % 64));
                }
            }
        }
        if n > 0 && !s.prune.is_null() {
            sift_rs_tbl_f2_prune_rows(s.prune, s.gb.cast(), s.sel.as_mut_ptr(), &mut n)?;
        }
        if n == 0 {
            sc_drop_gb(s);
            return Ok(false);
        }
        s.loaded = true;
        Ok(true)
    }
}

pub(super) fn sc_claim(s: &mut ScanStateRs) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let par = &mut *s
            .par
            .cast::<crate::pg_leaf::scan_prune::CSiftTblF2Parallel>();
        d_op(
            15,
            &mut CSiftF2PgIo {
                p1: s.par,
                a: 1,
                ..Default::default()
            },
        )?;
        let claim_res = (|| -> Result<bool, SiftError> {
            par.work.reads += u64::from(s.parallel_read);
            s.parallel_read = false;
            if par.next == par.window.n {
                par.cursor.source.chain.what = c"the list of a partition".as_ptr();
                if par.has_image {
                    let mut eb = SiftErrBuf::zeroed();
                    let img = sift_host_alloc(s.cx, ptr::null_mut(), BLCKSZ, 8, false, &mut eb);
                    if img.is_null() {
                        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                    }
                    ptr::copy_nonoverlapping(par.image.as_ptr(), img.cast(), BLCKSZ);
                    par.cursor.source.image = img.cast();
                }
                let more = sc_list_units(s, &mut par.cursor, &mut par.window, &mut par.work, 0)?;
                par.cursor.source.chain.what = ptr::null();
                par.cursor.source.chain.rel = ptr::null_mut();
                par.has_image = !par.cursor.source.image.is_null();
                if par.has_image {
                    ptr::copy_nonoverlapping(
                        par.cursor.source.image,
                        par.image.as_mut_ptr(),
                        BLCKSZ,
                    );
                    sift_host_free(par.cursor.source.image);

                    par.cursor.source.image = ptr::null_mut();
                }
                par.next = 0;
                if !more {
                    s.work = par.work;
                    return Ok(false);
                }
            }
            par.work.claims += 1;
            let u = par.window.units[par.next as usize];
            let w = s.window.as_mut().unwrap();
            w.parts[0] = par.window.parts[u.part_idx as usize];
            w.units[0] = CScanUnit {
                part_idx: 0,
                first: u.first + par.taken,
                n: 1,
            };
            par.taken += 1;
            if par.taken == u.n {
                par.taken = 0;
                par.next += 1;
            }
            w.n = 1;
            w.prefix[1] = 1;
            s.g_cur = -1;
            s.span_hi = 1;
            Ok(true)
        })();
        let _ = d_op(
            15,
            &mut CSiftF2PgIo {
                p1: s.par,
                a: 2,
                ..Default::default()
            },
        );
        claim_res
    }
}
