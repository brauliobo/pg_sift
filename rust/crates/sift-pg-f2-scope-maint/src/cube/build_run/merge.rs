use super::*;
use crate::cube::abi::Section;
use crate::cube::common::pg_bytes;
use crate::cube::out::ScopeOut;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::SectionBytes;
#[inline]
fn run_start(v: &SiftBuildViewC, i: u32) -> u64 {
    if i == 0 {
        0
    } else {
        unsafe { sift_pg_base::guard::opt_slice(*v.run_end_ptr, *v.nruns as usize)[(i - 1) as usize] }
    }
}
unsafe fn run_write(
    b: &mut RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(v.acc_cx);
        let mut flush_cx = ptr::null_mut();
        let st = sift_f2a_allocset_exact_create(
            sift_pg_base::pg::context(v.acc_cx),
            c"scope run write key".as_ptr(),
            &mut flush_cx,
        );
        if !st.is_ok() {
            return st;
        }
        let pool = raw_pool_at(v, *v.raw_at);
        let (nactive, nnodes) = ((*v.nactive) as usize, (*v.nnodes) as usize);
        if nactive > 1 {
            let ks = sift_pg_base::guard::opt_slice_mut(*v.keys_ptr, nactive);
            sift_host::sort::sort_unstable_by_key(&mut ks[..], |kp| kp.as_ref().ord);
        }
        if nnodes > 1 {
            let ns = sift_pg_base::guard::opt_slice_mut(*v.nodes_ptr, nnodes);
            sift_host::sort::sort_unstable_by(&mut ns[..], &mut |x, y| {
                x.pm_ord.cmp(&y.pm_ord).then_with(|| x.first_arrival.cmp(&y.first_arrival))
            });
        }
        let mut n = 0usize;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        let track_pc = sbld_track_pcontrib(v, sp);
        let mut from = sift_f2a_bld_mem_used(b);
        for i in 0..nactive {
            let mut key = sift_pg_base::guard::opt_slice(*v.keys_ptr, nactive)[i];
            let k = key.as_mut();
            let (k_ord, first) = ((&*k).ord, n);
            let nodes_sl = sift_pg_base::guard::opt_slice(*v.nodes_ptr, nnodes);
            n += nodes_sl[n..].iter().take_while(|nd| nd.pm_ord == k_ord).count();
            let _flush_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(flush_cx);
            let mut extra = NodeRecC::default();
            let mut has_extra = false;
            if (&*k).nrefs > 0 {
                *v.evictions += 1;
                status = sift_rs_f2a_sbld_encode_l1_node(b, k, &mut extra).and_then(|blk| {
                    extra.block_off = (*v.l1pool).len;
                    (*v.l1pool).append(blk.as_slice())
                });
                if status.is_ok() {
                    status = sift_rs_f2a_sbld_fold_l1_to_l2(b, k);
                }
                step_note(b, &mut *v.write_max, from);
                if status.is_ok() {
                    sift_sbld_release_open_l1(k);
                    let k_ref = &mut *k;
                    k_ref.first_arrival = k_ref.narrivals;
                    has_extra = true;
                }
            }
            if status.is_ok() && track_pc && (&*k).open_part_id != 0 {
                status = sift_rs_f2a_sbld_pcontrib_flush_key(b, k);
            }
            if status.is_ok() {
                let k_ref = &*k;
                let has_l2m = k_ref.l2_months.n > 0
                    || k_ref.l2_days.n > 0
                    || (!k_ref.excl.is_null() && ((&*k_ref.excl).months.n > 0 || (&*k_ref.excl).days.n > 0));
                if has_l2m {
                    status = sift_rs_f2a_sbld_drop_l2_run(b, k);
                }
            }
            let mut rec = None;
            if status.is_ok() {
                let (nodes, extra) = (&nodes_sl[first..n], has_extra.then_some(&extra));
                status = pg_bytes(1024).and_then(|buf| write_key(v, &mut *pool, &*k, nodes, extra, rec.insert(buf)));
            }
            step_note(b, &mut *v.write_max, from);
            drop(rec);
            sift_sbld_release_written(k);
            sift_f2a_mcxt_reset(flush_cx);
            from = sift_f2a_bld_mem_used(b);
            if !status.is_ok() {
                break;
            }
        }
        sift_f2a_mcxt_delete(flush_cx);
        if status.is_ok() && n != nnodes {
            status = Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: a run has nodes of no key"));
        }
        if status.is_ok() {
            if *v.nruns == *v.capruns {
                *v.capruns = (*v.capruns * 2).max(8);
                let sz = size_of::<u64>() * (*v.capruns as usize);
                *v.run_end_ptr = if (*v.run_end_ptr).is_null() {
                    palloc_in(sift_pg_base::pg::context(v.run_cx), sz, false).cast::<u64>()
                } else {
                    crate::cube::common::regrow_in(core::ptr::null_mut(), (*v.run_end_ptr).cast(), sz).cast::<u64>()
                };
            }
            let nr = *v.nruns as usize;
            (*v.run_end_ptr).add(nr).write((&*pool).len);
            *v.nruns += 1;
            sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_RUNS] += 1;
        }
        drop(_mcxt);
        status
    }
}
pub unsafe fn sift_rs_f2a_sbld_run_cut(b: &mut RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp) = {
            let v = bld_view(b);
            let sp = bld_spec(&v);
            let ig = *v.in_granule;
            sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_SPLIT_GRANULES] += u64::from(ig);
            sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_BETWEEN_GRANULES] += u64::from(!ig);
            let used = sift_f2a_bld_mem_used(b);
            let _ = sift_rs_f2a_sbld_room(b, used);
            (v, sp)
        };
        run_write(b, &v, &sp)?;
        sift_f2a_mcxt_reset_release(sift_pg_base::pg::context(v.acc_cx));
        let st = sift_rs_f2a_sbld_run_begin(b);
        if st.is_ok() {
            sift_rs_f2a_sbld_measure(b);
        }
        st
    }
}
unsafe fn cursor_head(c: &mut RawCursors, i: usize) -> Result<(), sift_host::SiftError> {
    if c.off[i] < c.end[i] {
        c.head[i] = c.sec.read(c.off[i])?;
        Ok(())
    } else {
        c.head[i].ord = u32::MAX;
        Ok(())
    }
}
unsafe fn cursors_open(
    v: &SiftBuildViewC,
    first: u32,
    n: u32,
    out: &mut RawCursors,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pool = raw_pool_at(v, *v.raw_at);
        let sec = sift_scpool_section(&*pool);
        let nu = n as usize;
        out.sec = sec;
        out.off.clear();
        out.end.clear();
        out.head.clear();
        out.heap.clear();
        out.off.resize(nu, 0);
        out.end.resize(nu, 0);
        out.head.resize(nu, RawHead::default());
        for i in 0..nu {
            out.off[i] = run_start(v, first + (i as u32));
            out.end[i] = sift_pg_base::guard::opt_slice(*v.run_end_ptr, *v.nruns as usize)[first as usize + i];
            cursor_head(out, i)?;
            out.heap.push(out.head[i].ord, i);
        }
        Ok(())
    }
}
fn cursor_take(c: &mut RawCursors, i: usize) -> Result<SectionBytes<'static>, SiftError> {
    let hsz = size_of::<RawHead>() as u64;
    let len = u64::from(c.head[i].len);
    let bytes = c.sec.view(c.off[i] + hsz, len)?;
    c.off[i] += hsz + len;
    Ok(bytes)
}
unsafe fn fold_raw_for_merge(
    b: &mut RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: &mut KeyAccC,
    r: &mut RawRd,
    nodes: &mut Vec<NodeRecC>,
    folded_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut rk: RawKey = FromZeros::new_zeroed();
        { rd_bytes(r, (&raw mut rk).cast::<u8>(), size_of::<RawKey>()) }?;
        if rk.spill_file >= 0 {
            *folded_out = false;
            return Ok(());
        }
        let mut run_nodes = Section::EMPTY;
        fold_key_body(b, v, sp, k, r, &rk, &mut run_nodes)?;
        k.l2_from_l1 |= rk.l2_from_l1 != 0;
        let narr = k.narrivals;
        for j in 0..rk.nnodes {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            sbld_node_at(run_nodes, j, &mut node)?;
            node.first_arrival += narr;
            nodes.push(node);
        }
        k.narrivals += rk.narrivals;
        *folded_out = true;
        Ok(())
    }
}
unsafe fn runs_merge_level(
    b: &mut RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    fan: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cur_at = *v.raw_at;
        let next = raw_pool_at(v, 1 - cur_at);
        let mut merge_cx = ptr::null_mut();
        sift_f2a_allocset_exact_create(
            sift_pg_base::pg::context(v.run_cx),
            c"scope run merge key".as_ptr(),
            &mut merge_cx,
        )?;
        let st = raw_pool_init(v, sp, &mut *next);
        if !st.is_ok() {
            sift_f2a_mcxt_delete(merge_cx);
            return st;
        }
        let (total_runs, mut nruns) = (*v.nruns, 0u32);
        let mut c = RawCursors {
            sec: Section::EMPTY,
            off: Vec::new(),
            end: Vec::new(),
            head: Vec::new(),
            heap: sift_f2_cube::run_merge::RunMergeHeap::with_capacity(fan as usize),
        };
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        let mut nodes: Vec<NodeRecC> = Vec::new();
        let mut rec = pg_bytes(1024)?;
        let mut first = 0u32;
        while status.is_ok() && first < total_runs {
            let batch = fan.min(total_runs - first);
            status = cursors_open(v, first, batch, &mut c);
            while status.is_ok() {
                let Some((ord, i)) = c.heap.peek_min() else {
                    break;
                };
                if !c.heap.has_tie_at_root() {
                    let h = c.head[i];
                    let rlen = (size_of::<RawHead>() as u64) + u64::from(h.len);
                    status = sift_pg_base::pg::check_interrupts();
                    if status.is_ok() {
                        status = sift_rs_f2a_scpool_append_section(&mut *next, c.sec, c.off[i], rlen);
                    }
                    if status.is_ok() {
                        c.off[i] += rlen;
                        status = cursor_head(&mut c, i);
                    }
                    if status.is_ok() {
                        c.heap.replace_root(c.head[i].ord, i);
                    }
                } else {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(merge_cx);
                    let mut acc = None;
                    nodes.clear();
                    while status.is_ok() {
                        let Some((top_ord, j)) = c.heap.peek_min() else {
                            break;
                        };
                        if top_ord != ord {
                            break;
                        }
                        while status.is_ok() && c.head[j].ord == ord {
                            let h = c.head[j];
                            let off = c.off[j];
                            let raw = match cursor_take(&mut c, j) {
                                Ok(raw) => raw,
                                Err(e) => {
                                    status = Err(e);
                                    break;
                                }
                            };
                            status = sift_pg_base::pg::check_interrupts();
                            if status.is_err() {
                                break;
                            }
                            if acc.is_none() {
                                acc = match new_key(v, sp, ord) {
                                    Ok(key) => Some(key),
                                    Err(e) => {
                                        status = Err(e);
                                        break;
                                    }
                                };
                            }
                            if let Some(key) = &mut acc {
                                let k = key.as_mut();
                                let mut r = RawRd { p: raw.as_ptr(), end: raw.as_ptr().add(raw.len()) };
                                let mut folded = false;
                                status = fold_raw_for_merge(b, v, sp, k, &mut r, &mut nodes, &mut folded);
                                if status.is_ok() && !folded {
                                    if (&*k).narrivals > 0 || !nodes.is_empty() {
                                        status = write_key(v, &mut *next, &*k, &nodes, None, &mut rec);
                                        sift_f2a_mcxt_reset(merge_cx);
                                        acc = None;
                                        nodes.clear();
                                    }
                                    if status.is_ok() {
                                        let rlen = (size_of::<RawHead>() as u64) + u64::from(h.len);
                                        status = sift_rs_f2a_scpool_append_section(&mut *next, c.sec, off, rlen);
                                    }
                                }
                            }
                            drop(raw);
                            if status.is_ok() {
                                status = cursor_head(&mut c, j);
                            }
                        }
                        if status.is_ok() {
                            c.heap.replace_root(c.head[j].ord, j);
                        }
                    }
                    if let Some(key) =
                        acc.filter(|key| status.is_ok() && (key.as_ref().narrivals > 0 || !nodes.is_empty()))
                    {
                        status = write_key(v, &mut *next, key.as_ref(), &nodes, None, &mut rec);
                    }
                    drop(_mcxt);
                    sift_f2a_mcxt_reset(merge_cx);
                }
            }
            if status.is_ok() {
                if !sp.partial {
                    sift_f2a_progress_build_count((first + fan).min(total_runs), total_runs);
                }
                (*v.run_end_ptr).add(nruns as usize).write((&*next).len);
                nruns += 1;
            }
            first += fan;
        }
        drop(rec);
        sift_f2a_mcxt_delete(merge_cx);
        if status.is_ok() {
            sift_scpool_close(raw_pool_at(v, cur_at));
            *v.raw_at = 1 - cur_at;
            *v.nruns = nruns;
            status = (*next).seal();
        }
        status
    }
}
pub unsafe fn sift_rs_f2a_sbld_runs_end(b: &mut RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp) = {
            let v = bld_view(b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        let fan = merge_fan_in(&v, &sp);
        if *v.nactive > 0 {
            run_write(b, &v, &sp)?;
        }
        sift_f2a_mcxt_reset_release(sift_pg_base::pg::context(v.acc_cx));
        sift_rs_f2a_sbld_run_begin(b)?;
        let v = bld_view(b);
        let cur_pool = raw_pool_at(&v, *v.raw_at);
        (*cur_pool).seal()?;
        let skip_merge = *v.nruns <= 128 && (&*cur_pool).spill.disk_len() <= (*v.budget as u64);
        if !sp.partial && !skip_merge && *v.nruns > fan {
            sift_f2a_bld_progress_phase(c"spill_merge".as_ptr(), u64::from(*v.nruns));
        }
        if !skip_merge {
            loop {
                if *v.nruns <= fan {
                    break;
                }
                runs_merge_level(b, &v, &sp, fan)?;
            }
        }
        let p = &mut *(raw_pool_at(&v, *v.raw_at));
        let cap_slots = sift_scpool_read_slots((*v.env_cap / 4) as u64, p.spill.block()).max(2);
        p.spill.set_slots(cap_slots.min((*v.nruns).min(fan).max(1)));
        sift_rs_f2a_sbld_emit(b)
    }
}
pub unsafe fn sift_rs_f2a_sbld_raw_open(
    b: *const crate::cube::abi::RustScopeBuild,
    out: &mut *mut SiftSbldRawIterState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let v = bld_view(&mut *b.cast_mut());
        let nruns = *v.nruns;
        let mut state = SiftSbldRawIterState {
            owner: ptr::null_mut(),
            c: RawCursors {
                sec: Section::EMPTY,
                off: Vec::new(),
                end: Vec::new(),
                head: Vec::new(),
                heap: sift_f2_cube::run_merge::RunMergeHeap::with_capacity(nruns as usize),
            },
        };
        cursors_open(&v, 0, nruns, &mut state.c)?;
        let (raw, owner) = sift_pg_base::pg::mcxt::pg_own_box(ptr::null_mut(), state)?;
        (&mut *raw).owner = owner;
        *out = raw;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_raw_next(
    b: &mut RustScopeBuild,
    it: &mut SiftSbldRawIterState,
    l1_sec: Section<'_>,
    nodes: &mut Section<'static>,
    nnodes: &mut u32,
) -> Result<Option<core::ptr::NonNull<KeyAccC>>, sift_host::SiftError> {
    unsafe {
        let (v, sp, itr) = {
            let v = bld_view(b);
            let sp = bld_spec(&v);
            *nnodes = 0;
            (v, sp, &mut *it)
        };
        let Some((ord, _first_i)) = itr.c.heap.peek_min() else {
            return Ok(None);
        };
        let pool = &mut *v.end_nodes;
        let cur_cx = crate::host::sift_host_current_mcxt();
        sift_rs_f2a_scpool_init_entries(pool, sift_pg_base::pg::context(cur_cx))?;
        if sift_f2a_temp_file_limit() == 0 {
            pool.limit = *v.budget as u64;
        }
        sift_scpool_attach_budget(pool, *v.pool_budget_ptr);
        let mut key = new_key(&v, &sp, ord)?;
        let k = key.as_mut();
        while let Some((top_ord, i)) = itr.c.heap.peek_min() {
            if top_ord != ord {
                break;
            }
            while itr.c.head[i].ord == ord {
                let raw = cursor_take(&mut itr.c, i)?;
                let mut r = RawRd { p: raw.as_ptr(), end: raw.as_ptr().add(raw.len()) };
                let st = fold_key(b, &v, &sp, k, &mut r, l1_sec, pool);
                let st2 = if st.is_ok() { sift_rs_f2a_sbld_time_cut(b, k, false) } else { st };
                drop(raw);
                st2?;
                cursor_head(&mut itr.c, i)?;
            }
            itr.c.heap.replace_root(itr.c.head[i].ord, i);
        }
        *nodes = sift_scpool_section(pool);
        *nnodes = (pool.len / (size_of::<NodeRecC>() as u64)) as u32;
        Ok(Some(key))
    }
}
pub unsafe fn sift_rs_f2a_sbld_raw_close(mut it: Option<&mut SiftSbldRawIterState>) {
    if let Some(it) = it.as_deref_mut() {
        unsafe {
            let owner = (&*it).owner;
            if !owner.is_null() {
                sift_pg_base::pg::externs::sift_rs_owned_drop(owner);
            }
        }
    }
}
