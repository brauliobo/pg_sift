use super::*;
pub(super) struct RefreshArgs<'a0, 'a1> {
    pub(super) f: &'a0 mut PartsFilter,
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) heap: *mut sift_abi::HostRel,
    pub(super) plan: *const c_void,
    pub(super) probe: &'a1 ProbeRange,
    pub(super) pfp: u64,
    pub(super) allow_cover: bool,
    pub(super) key_fp: CUniqSlabKeyFn,
    pub(super) arg: *mut c_void,
}
pub(super) fn refresh(
    RefreshArgs {
        f,
        index,
        heap,
        plan,
        probe,
        pfp,
        allow_cover,
        key_fp,
        arg,
    }: RefreshArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        f.torn = true;
        let np = plan_npartitions(plan) as usize;
        let pl = plan_partlists(plan);
        let mut now: Vec<Covered> = Vec::new();
        let mut rows = 0u64;
        for (i, list) in sift_pg_base::guard::opt_slice(pl, np).iter().enumerate() {
            for p in 0..list.nparts as usize {
                let d = list.parts.add(p).cast::<CPartDesc>();
                let nr = desc_nrows(d);
                if nr > PART_ROWS_MAX {
                    continue;
                }
                if nr <= DIRECT_ROWS_THRESHOLD {
                    rows += nr;
                }
                if now.len() < COVERED_MAX {
                    let id = desc_part_id(d);
                    if let Some(&known) = covered_find(f, &id) {
                        let mut c = known;
                        c.partition = i as c_int;
                        c.part_idx = p as c_int;
                        c.desc = *d;
                        now.push(c);
                    }
                }
            }
        }
        let keep_n = union_fit(f, rows, &now)?;
        now.truncate(keep_n);
        if allow_cover && !f.full {
            for i in probe.first..(probe.first + probe.count) {
                if f.full || now.len() >= COVERED_MAX {
                    break;
                }
                let list = &*pl.add(i as usize);
                let pe = plan_partitions(plan).add((i as usize) * SIZEOF_PARTITION_ENTRY);
                let part_id = pe_part_id(pe);
                for p in 0..list.nparts as usize {
                    if f.full || now.len() >= COVERED_MAX {
                        break;
                    }
                    let d = list.parts.add(p).cast::<CPartDesc>();
                    let id = desc_part_id(d);
                    if desc_nrows(d) <= PART_ROWS_MAX
                        && sift_r3_uniq_part_overlaps(d, &probe.keys)
                        && covered_find(f, &id).is_none()
                    {
                        let mut c: Covered = core::mem::zeroed();
                        if cover(CoverArgs {
                            f,
                            index,
                            heap,
                            partition_id: part_id,
                            partition: i,
                            part_idx: p as c_int,
                            d,
                            key_fp,
                            arg,
                            out: &mut c,
                        })? {
                            now.push(c);
                        }
                    }
                }
            }
        }
        sift_host::sort::sort_by_key(&mut now[..], |c| c.id.part_gen);
        if !f.covered.is_null() {
            let old = core::slice::from_raw_parts(f.covered, f.ncovered as usize);
            let mut j = 0usize;
            for o in old {
                while j < now.len() && now[j].id.part_gen < o.id.part_gen {
                    j += 1;
                }
                if j == now.len() || now[j].bloom != o.bloom {
                    scope_free(o.bloom);
                    if !o.tags.is_null() {
                        scope_free(o.tags);
                    }
                }
            }
            scope_free(f.covered);
        }
        let mut eb = SiftErrBuf::default();
        let cbuf = sift_r3_rb_alloc(
            f.cx,
            now.len().max(1) * core::mem::size_of::<Covered>(),
            false,
            false,
            &mut eb,
        )
        .cast::<Covered>();
        if cbuf.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        sift_pg_base::guard::write_slice(cbuf, now.as_ref());
        f.covered = cbuf;
        f.ncovered = now.len() as c_int;
        f.has_direct = now.iter().any(|c| c.tags.is_null());
        build_rest_partlists(f, plan.cast())?;
        f.parts_fp = pfp;
        f.parts_fp_valid = true;
        f.npartitions = plan_npartitions(plan);
        f.torn = false;
        Ok(())
    }
}
pub(super) fn shallow_snapshot(
    plan: *const sift_abi::handles::Plan,
    partlists: *mut CPlanPartList,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let out = sift_r3_rb_alloc(cx, SIZEOF_PLAN_SNAPSHOT, false, false, &mut eb);
        if out.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        ptr::copy_nonoverlapping(plan.cast::<u8>(), out.cast::<u8>(), SIZEOF_PLAN_SNAPSHOT);
        *plan_partlists_mut(out) = partlists;
        *out.cast::<u8>().add(584) = 0; // fingerprinted = false
        *out.byte_add(112).cast::<*mut c_void>() = ptr::null_mut(); // part_id_ht
        *out.byte_add(120).cast::<u32>() = 0; // part_id_mask
        *out.byte_add(124).cast::<c_int>() = 0; // nscopes
        *out.byte_add(128).cast::<*mut c_void>() = ptr::null_mut(); // scopes
        *out.byte_add(160).cast::<*mut c_void>() = ptr::null_mut(); // card_view
        Ok(out)
    }
}
pub(super) fn narrowed(
    f: &PartsFilter,
    plan: *const sift_abi::handles::Plan,
    tag: u32,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut CPlanPartList, SiftError> {
    unsafe {
        let cov = core::slice::from_raw_parts(f.covered, f.ncovered as usize);
        let mut pick: Vec<usize> = Vec::new();
        for (i, c) in cov.iter().enumerate() {
            if uniq_bloom_has(c.bloom, c.nblocks, tag) {
                pick.push(i);
            }
        }
        if pick.is_empty() {
            return Ok(f.rest_partlists);
        }
        let np = plan_npartitions(plan.cast()) as usize;
        let partlists: *mut CPlanPartList =
            crate::f2::storage::l0::ops::stage::rb_alloc_typed(cx, np.max(1), false)?;
        ptr::copy_nonoverlapping(f.rest_partlists, partlists, np);
        let mut counts = vec![0usize; np.max(1)];
        for &pi in &pick {
            counts[cov[pi].partition as usize] += 1;
        }
        for (i, &cnt) in counts.iter().enumerate().take(np) {
            if cnt > 0 {
                let (list, rest) = (&mut *partlists.add(i), &*f.rest_partlists.add(i));
                let total = (list.nparts as usize) + cnt;
                let arr: *mut CPartDesc =
                    crate::f2::storage::l0::ops::stage::rb_alloc_typed(cx, total, false)?;
                if rest.nparts > 0 {
                    ptr::copy_nonoverlapping(
                        rest.parts.cast::<CPartDesc>(),
                        arr,
                        rest.nparts as usize,
                    );
                }
                list.parts = arr.cast();
            }
        }
        let src_pl = plan_partlists(plan.cast());
        for &pi in &pick {
            let c = &cov[pi];
            let list = &mut *partlists.add(c.partition as usize);
            let fresh = *(*src_pl.add(c.partition as usize))
                .parts
                .add(c.part_idx as usize);
            *list.parts.add(list.nparts as usize) = fresh;
            list.nparts += 1;
        }
        Ok(partlists)
    }
}
pub(crate) fn uniq_cache_alloc_ctx<T>(
    name: &core::ffi::CStr,
) -> Result<(*mut c_void, *mut T), SiftError> {
    unsafe {
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_uniq_cache_create_cx_try(name.as_ptr(), ptr::null_mut(), output, eb)
        })?;
        let val: *mut T = crate::f2::storage::l0::ops::stage::rb_alloc_typed(cx, 1, true)?;
        Ok((cx.cast(), val))
    }
}
pub(super) fn filter_make() -> Result<*mut PartsFilter, SiftError> {
    let (cx, f) = uniq_cache_alloc_ctx::<PartsFilter>(c"sift cache unique part keys")?;
    unsafe { (*f).cx = cx.cast() };
    Ok(f)
}
pub(super) fn candidate_parts(
    plan: *const sift_abi::handles::Plan,
    parts: *mut CPlanPartList,
    probe: &ProbeRange,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*const c_void, SiftError> {
    unsafe {
        sift_r3_uniq_phase_visit(1);
        let range = &probe.keys.range[0];
        if !range.has_lo && !range.has_hi {
            return if parts == plan_partlists(plan.cast()) {
                Ok(plan.cast())
            } else {
                Ok(shallow_snapshot(plan, parts, cx)?.cast_const())
            };
        }
        let count = probe.count.max(0) as usize;
        let lists: *mut CPlanPartList =
            crate::f2::storage::l0::ops::stage::rb_alloc_typed(cx, count.max(1), false)?;
        let slice = shallow_snapshot(plan, lists, cx)?;
        *plan_npartitions_mut(slice) = probe.count;
        *plan_partitions_mut(slice) =
            (*plan_partitions_mut(slice)).add((probe.first as usize) * SIZEOF_PARTITION_ENTRY);
        *plan_tails_mut(slice) =
            (*plan_tails_mut(slice)).add((probe.first as usize) * SIZEOF_PART_TAIL_VIEW);
        for i in 0..count {
            let (src, dst) = (&*parts.add((probe.first as usize) + i), &mut *lists.add(i));
            *dst = *src;
            dst.nparts = 0;
            for j in 0..src.nparts as usize {
                let part = src.parts.add(j);
                if !sift_r3_uniq_part_overlaps(part.cast(), &probe.keys) {
                    continue;
                }
                if dst.nparts == 0 {
                    dst.parts = crate::f2::storage::l0::ops::stage::rb_alloc_typed(
                        cx,
                        src.nparts as usize,
                        false,
                    )?;
                }
                *dst.parts.add(dst.nparts as usize) = *part;
                dst.nparts += 1;
            }
        }
        Ok(slice.cast_const())
    }
}
pub(crate) unsafe fn sift_uniq_parts_forget(locator: *const CRelFileLocator) {
    unsafe { sift_r3_uniq_parts_lru_forget(locator) };
}
#[derive(Debug)]
pub struct SiftR3UniqPartsPruneArgs<'a0, 'a1> {
    pub index: *mut sift_abi::HostRel,
    pub heap: *mut sift_abi::HostRel,
    pub plan: *const sift_abi::handles::Plan,
    pub r: &'a0 CF2KeyRange,
    pub fp64: u64,
    pub key_fp: CUniqSlabKeyFn,
    pub arg: *mut c_void,
    pub allow_cover: bool,
    pub cx: *mut sift_abi::HostMemCtx,
    pub out: &'a1 mut *const c_void,
}
pub unsafe fn sift_r3_uniq_parts_prune(
    SiftR3UniqPartsPruneArgs {
        index,
        heap,
        plan,
        r,
        fp64,
        key_fp,
        arg,
        allow_cover,
        cx,
        out,
    }: SiftR3UniqPartsPruneArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let first =
            sift_r3_uniq_first_reaching(plan, if r.has_lo { r.lo.as_ptr() } else { ptr::null() });
        let last = sift_r3_uniq_last_overlapping(
            plan,
            first,
            if r.has_hi { r.hi.as_ptr() } else { ptr::null() },
        );
        let mut keys: CF2KeySet = core::mem::zeroed();
        keys.n = 1;
        keys.range[0] = *(r as *const _ as *const crate::f2::storage::part::prune::CF2KeyRange);
        let probe = ProbeRange {
            first,
            count: last - first + 1,
            keys,
        };
        let loc = sift_r3_uniq_rel_locator(index);
        let part_key = if probe.count == 1 {
            pe_part_id(
                plan_partitions(plan.cast()).add((probe.first as usize) * SIZEOF_PARTITION_ENTRY),
            )
        } else {
            0
        };
        let mut entry = ptr::null_mut();
        let mut used = 0u64;
        let mut f_ptr = sift_r3_uniq_parts_lru_find(&loc, part_key, &mut entry, &mut used)
            .cast::<PartsFilter>();
        if f_ptr.is_null() && allow_cover && sift_r3_uniq_cache_room(8192) {
            let nf = filter_make()?;
            let mut eb = SiftErrBuf::default();
            let rc = sift_r3_uniq_parts_lru_enter_try(
                &loc,
                part_key,
                nf.cast(),
                &mut entry,
                &mut used,
                &mut eb,
            );
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            f_ptr = nf;
        }
        let lists = if f_ptr.is_null() {
            plan_partlists(plan.cast())
        } else {
            if (*f_ptr).torn {
                let old_cx = (*f_ptr).cx;
                let fresh = filter_make()?;
                sift_r3_uniq_parts_lru_set_filter(entry, fresh.cast());
                sift_r3_uniq_cache_delete_cx(old_cx);
                f_ptr = fresh;
            }
            let f = &mut *f_ptr;
            let pfp = plan_parts_fp(plan.cast());
            let mut bypass = false;
            if f.tombstone {
                if f.tomb_budget_bytes == sift_r3_uniq_cache_limit_bytes()
                    && (f.parts_fp == pfp || sift_r3_uniq_cache_used_in_xact(f.tomb_xact_used))
                {
                    bypass = true;
                } else {
                    f.tombstone = false;
                    f.full = false;
                    f.parts_fp_valid = false;
                }
            }
            if bypass {
                plan_partlists(plan.cast())
            } else {
                let mut committed = true;
                if !f.parts_fp_valid || f.parts_fp != pfp {
                    refresh(RefreshArgs {
                        f,
                        index,
                        heap,
                        plan: plan.cast(),
                        probe: &probe,
                        pfp,
                        allow_cover,
                        key_fp,
                        arg,
                    })?;
                    if allow_cover && !sift_r3_uniq_cache_commit() {
                        let old_cx = f.cx;
                        let tomb = filter_make()?;
                        (*tomb).full = true;
                        (*tomb).tombstone = true;
                        (*tomb).parts_fp_valid = true;
                        (*tomb).parts_fp = pfp;
                        (*tomb).tomb_budget_bytes = sift_r3_uniq_cache_limit_bytes();
                        (*tomb).tomb_xact_used = used;
                        sift_r3_uniq_parts_lru_set_filter(entry, tomb.cast());
                        sift_r3_uniq_cache_delete_cx(old_cx);
                        sift_r3_uniq_cache_commit();
                        committed = false;
                    }
                } else if !f.all_covered && plan_vis_fp(plan.cast()) != f.visibility_fp {
                    build_rest_partlists(f, plan)?;
                }
                if !committed || (f.full && f.ncovered == 0) {
                    plan_partlists(plan.cast())
                } else {
                    let tag = uniq_bloom_tag(fp64);
                    let mut hit = !f.ubits.is_null() && union_has(f, tag);
                    if !hit && f.has_direct {
                        let cov = core::slice::from_raw_parts(f.covered, f.ncovered as usize);
                        for c in cov {
                            if c.tags.is_null() && uniq_bloom_has(c.bloom, c.nblocks, tag) {
                                hit = true;
                                break;
                            }
                        }
                    }
                    if hit {
                        narrowed(f, plan, tag, cx)?
                    } else {
                        f.rest_partlists
                    }
                }
            }
        };
        *out = candidate_parts(plan, lists, &probe, cx)?;
        Ok(())
    }
}
