use super::*;

fn encode_member_grans(
    dst: &mut Vec<u8>,
    run_tmp: &mut Vec<u8>,
    grans: &[u32],
    use_v2: bool,
    used_bitmap: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost(5) };
    if grans.is_empty() {
        return set_err(err, SiftStatus::ErrInvariant, "mpost: empty granule list");
    }
    if use_v2 && grans.len() == 1 {
        put_var(dst, u64::from(grans[0]) << 1);
        return SiftStatus::Ok;
    }
    run_tmp.clear();
    let mut nruns = 0u32;
    let mut i = 0usize;
    while i < grans.len() {
        let start = grans[i];
        let prev_end = if i == 0 { 0 } else { grans[i - 1] + 1 };
        let mut j = i + 1;
        while j < grans.len() && grans[j] == grans[j - 1] + 1 {
            j += 1;
        }
        put_var(run_tmp, u64::from(start - prev_end));
        put_var(run_tmp, (j - i - 1) as u64);
        nruns += 1;
        i = j;
    }
    let max_g = grans[grans.len() - 1];
    let bm_bytes = (max_g + 8) / 8;
    let (bm_tag, run_tag) = if use_v2 {
        (
            ((u64::from(max_g) + 1) << 2) | 3,
            (u64::from(nruns) << 2) | 1,
        )
    } else {
        (((u64::from(max_g) + 1) << 1) | 1, u64::from(nruns) << 1)
    };
    if varint_bytes(bm_tag) + bm_bytes < varint_bytes(run_tag) + (run_tmp.len() as u32) {
        let mut bm = vec![0u8; bm_bytes as usize];
        for &g in grans {
            bm[(g >> 3) as usize] |= 1u8 << (g & 7);
        }
        put_var(dst, bm_tag);
        dst.extend_from_slice(&bm);
        *used_bitmap = true;
    } else {
        put_var(dst, run_tag);
        dst.extend_from_slice(run_tmp);
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_mpost_mw_serialize`.
///
/// # Safety
/// `w`, `out_pool`, and `out_sec` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_mw_serialize(
    w: *mut SiftMpostWriterC,
    out_pool: *mut c_void,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    let mut dsec = crate::f2a_cube_ffi::empty_section();
    // SAFETY: gets section view of `wr.data`.
    unsafe { sift_f2a_scpool_section(wr.data.as_ptr().cast::<c_void>(), &mut dsec) };

    let mut rdep_buf: *mut c_void = ptr::null_mut();
    let mut rdep_len = 0u64;
    if wr.nparts > 1 && wr.nblocks > 0 {
        // SAFETY: builds optional reverse-dependency directory via C helper.
        crate::try_status!(unsafe {
            sift_f2a_mpost_build_rdep(w, &dsec, &mut rdep_buf, &mut rdep_len, err)
        });
    }

    let mut hdr = SiftMemberPostHdrC {
        magic: if wr.use_v2 {
            SIFT_MPOST_V2_MAGIC
        } else {
            SIFT_MPOST_MAGIC
        },
        version: if wr.use_v2 {
            SIFT_MPOST_V2_VER
        } else {
            SIFT_MPOST_VER
        },
        flags: if !rdep_buf.is_null() {
            SIFT_MPOST_HDR_RDEP
        } else {
            0
        },
        nparts: wr.nparts,
        reserved: rdep_len as u32,
        parts_off: size_of::<SiftMemberPostHdrC>() as u64,
        blocks_off: 0,
        data_off: 0,
    };
    hdr.blocks_off =
        hdr.parts_off + u64::from(wr.nparts) * (size_of::<SiftMemberPostPartC>() as u64);
    hdr.data_off =
        hdr.blocks_off + u64::from(wr.nblocks) * (size_of::<SiftMemberPostBlockC>() as u64);

    // SAFETY: appends header, parts, blocks, data, pad, rdep to `out_pool`.
    let st = unsafe {
        sift_f2a_scpool_append(
            out_pool,
            ptr::from_ref(&hdr).cast::<c_void>(),
            size_of::<SiftMemberPostHdrC>() as u64,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees `rdep_buf`.
        unsafe { pfree(rdep_buf) };
        return st;
    }
    for (ptr_v, bytes) in [
        (
            wr.parts.cast::<c_void>(),
            u64::from(wr.nparts) * (size_of::<SiftMemberPostPartC>() as u64),
        ),
        (
            wr.blocks.cast::<c_void>(),
            u64::from(wr.nblocks) * (size_of::<SiftMemberPostBlockC>() as u64),
        ),
    ] {
        if bytes > 0 {
            // SAFETY: appends directory array to `out_pool`.
            let st = unsafe { sift_f2a_scpool_append(out_pool, ptr_v, bytes, err) };
            if !st.is_ok() {
                // SAFETY: frees `rdep_buf`.
                unsafe { pfree(rdep_buf) };
                return st;
            }
        }
    }
    // SAFETY: reads `wr.data` length.
    let dlen = unsafe { sift_f2a_scpool_len(wr.data.as_ptr().cast::<c_void>()) };
    if dlen > 0 {
        // SAFETY: appends data payload section.
        let st = unsafe {
            sift_f2a_scpool_append_section(
                out_pool,
                ptr::from_ref(&dsec).cast::<c_void>(),
                0,
                dsec.len,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `rdep_buf`.
            unsafe { pfree(rdep_buf) };
            return st;
        }
    }
    // SAFETY: reads `out_pool->len`.
    let cur_len = unsafe { sift_f2a_scpool_len(out_pool) };
    if (cur_len & 7) != 0 {
        let zeros = [0u8; 8];
        // SAFETY: aligns to 8 bytes.
        let st = unsafe {
            sift_f2a_scpool_append(
                out_pool,
                zeros.as_ptr().cast::<c_void>(),
                8 - (cur_len & 7),
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `rdep_buf`.
            unsafe { pfree(rdep_buf) };
            return st;
        }
    }
    if !rdep_buf.is_null() {
        // SAFETY: appends rdep directory and frees buffer.
        let st = unsafe { sift_f2a_scpool_append(out_pool, rdep_buf, rdep_len, err) };
        // SAFETY: frees `rdep_buf`.
        unsafe { pfree(rdep_buf) };
        crate::try_status!(st);
    }
    // SAFETY: exposes `out_sec`.
    unsafe { sift_f2a_scpool_section(out_pool, out_sec) };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_mpost_mw_close`.
///
/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_mw_close(
    w: *mut SiftMpostWriterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    // SAFETY: closes embedded data pool.
    let st = unsafe { sift_f2a_scpool_close(wr.data.as_mut_ptr().cast::<c_void>(), false, err) };
    // SAFETY: frees parts and blocks arrays.
    unsafe {
        pfree(wr.parts.cast::<c_void>());
        pfree(wr.blocks.cast::<c_void>());
    }
    st
}

struct PartBuildState {
    part: SiftMemberPostPartC,
    budget: u64,
    start_data_len: u64,
    start_nblocks: u32,
    over_budget: bool,
    has_any: bool,
    used_bitmap: bool,
    blk_buf: Vec<u8>,
    run_tmp: Vec<u8>,
    blk_first: i64,
    blk_prev: i64,
    blk_nmem: u16,
}

impl PartBuildState {
    fn new(
        w: &SiftMpostWriterC,
        pl: &SiftMpostLayoutC,
        force_coarse: bool,
        clo: i64,
        chi: i64,
    ) -> Self {
        let base_granule = if pl.nspans > 0 {
            // SAFETY: `pl.nspans > 0`.
            unsafe { (*pl.spans).global_base }
        } else {
            0
        };
        // SAFETY: reads `w.data` length.
        let start_data_len = unsafe { sift_f2a_scpool_len(w.data.as_ptr().cast::<c_void>()) };
        let mut part = SiftMemberPostPartC {
            part_id: pl.part_id,
            part_gen_hash: pl.gen_hash,
            member_lo: 0,
            member_hi: 0,
            base_granule,
            ngranules: pl.ngranules,
            block_first: w.nblocks,
            block_count: 0,
            nmembers: 0,
            flags: 0,
            pad: 0,
        };
        if force_coarse {
            part.member_lo = clo;
            part.member_hi = chi;
        }
        Self {
            part,
            budget: mpost_part_budget(pl.ngranules),
            start_data_len,
            start_nblocks: w.nblocks,
            over_budget: force_coarse,
            has_any: force_coarse,
            used_bitmap: false,
            blk_buf: Vec::with_capacity(4096),
            run_tmp: Vec::with_capacity(256),
            blk_first: 0,
            blk_prev: 0,
            blk_nmem: 0,
        }
    }

    unsafe fn flush_block(&mut self, w: &mut SiftMpostWriterC, err: *mut SiftErrBuf) -> SiftStatus {
        if self.blk_nmem == 0 {
            return SiftStatus::Ok;
        }
        if !self.over_budget {
            // SAFETY: reads `w.data` length.
            let cur_len = unsafe { sift_f2a_scpool_len(w.data.as_ptr().cast::<c_void>()) };
            if (cur_len - self.start_data_len) + (self.blk_buf.len() as u64) > self.budget {
                self.over_budget = true;
                w.nblocks = self.start_nblocks;
                // SAFETY: rolls back `w.data.len`.
                unsafe {
                    sift_f2a_scpool_set_len(
                        w.data.as_mut_ptr().cast::<c_void>(),
                        self.start_data_len,
                    );
                }
            } else {
                // SAFETY: pushes block to writer.
                crate::try_status!(unsafe {
                    mw_push_block_inner(
                        w,
                        self.blk_first,
                        self.blk_buf.as_ptr(),
                        self.blk_buf.len() as u32,
                        self.blk_nmem,
                        err,
                    )
                });
            }
        }
        self.blk_buf.clear();
        self.blk_nmem = 0;
        SiftStatus::Ok
    }

    unsafe fn add_member(
        &mut self,
        w: &mut SiftMpostWriterC,
        member: i64,
        grans: &[u32],
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if grans.is_empty() {
            return SiftStatus::Ok;
        }
        if !self.has_any {
            self.part.member_lo = member;
            self.part.member_hi = member;
            self.has_any = true;
        } else {
            self.part.member_lo = self.part.member_lo.min(member);
            self.part.member_hi = self.part.member_hi.max(member);
        }
        self.part.nmembers += 1;
        if self.over_budget {
            return SiftStatus::Ok;
        }
        if self.blk_nmem == 0 {
            self.blk_first = member;
        } else {
            put_var(
                &mut self.blk_buf,
                (member as u64).wrapping_sub(self.blk_prev as u64),
            );
        }
        self.blk_prev = member;
        crate::try_status!(encode_member_grans(
            &mut self.blk_buf,
            &mut self.run_tmp,
            grans,
            w.use_v2,
            &mut self.used_bitmap,
            err,
        ));
        self.blk_nmem += 1;
        if u32::from(self.blk_nmem) == SIFT_MPOST_BLOCK || self.blk_buf.len() >= 32768 {
            // SAFETY: flushes full block.
            return unsafe { self.flush_block(w, err) };
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn collect_pids_vec(
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
) -> Vec<u64> {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost(8) };
    let mut ids = Vec::with_capacity(nparts as usize);
    for e in 0..(nparts as usize) {
        // SAFETY: `e < nparts`.
        let pe = unsafe { &*parts.add(e) };
        if pe.part_gen != 0 && pe.ngranules > 0 {
            let pid = if !part_ids.is_null() {
                // SAFETY: `e < nparts`.
                unsafe { *part_ids.add(e) }
            } else {
                0
            };
            ids.push(pid);
        }
    }
    if ids.len() > 1 {
        // SAFETY: dedups via `sift_u64_sort_dedup`.
        let u = unsafe { sift_u64_sort_dedup(ids.as_mut_ptr(), ids.len() as u32) };
        ids.truncate(u as usize);
    }
    ids
}

/// FFI entrypoint for `sift_mpost_finish_ver`.
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_mpost_finish_ver(
    a: *mut SiftMpostAccC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    use_v2: bool,
    out_pool: *mut c_void,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, zeroes `*out_sec`, borrows `a`.
    let ar = unsafe {
        sift_f2a_phase_visit_mpost(6);
        ptr::write_bytes(out_sec, 0, 1);
        &mut *a
    };
    if !ar.active || nparts == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: collects sorted unique live partition ids.
    let live_pids = unsafe { collect_pids_vec(parts, part_ids, nparts) };
    if live_pids.is_empty() {
        return SiftStatus::Ok;
    }

    let mut sorted = crate::f2a_cube_ffi::empty_section();
    // SAFETY: finishes sorting posting records.
    crate::try_status!(unsafe {
        sift_f2a_scsort_finish(ar.recs.as_mut_ptr().cast::<c_void>(), &mut sorted, err)
    });
    let rsz = size_of::<SiftMpostRecC>() as u64;
    let nrecs = sorted.len / rsz;

    let mut out_limit = 0u64;
    let mut out_shared: *mut SiftScopePoolBudgetC = ptr::null_mut();
    // SAFETY: reads `out_pool->limit` and `out_pool->shared`.
    unsafe { sift_f2a_scpool_meta(out_pool, &mut out_limit, &mut out_shared) };
    let budget = if !ar.budget.is_null() {
        ar.budget
    } else {
        out_shared
    };
    let mut w = core::mem::MaybeUninit::<SiftMpostWriterC>::zeroed();
    // SAFETY: gets current memory context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes `w`.
    crate::try_status!(unsafe {
        sift_rs_f2a_mpost_mw_init(w.as_mut_ptr(), mcxt, out_limit, budget, err)
    });
    // SAFETY: `w` is initialized.
    let w = unsafe { w.assume_init_mut() };
    w.use_v2 = use_v2;

    let mut grans: Vec<u32> = Vec::with_capacity(64);
    let mut ri = 0u64;
    let mut status = SiftStatus::Ok;

    for &pid in &live_pids {
        // SAFETY: builds zeroed layout and populates via `sift_mpost_build_layout`.
        let mut pl: SiftMpostLayoutC = unsafe { core::mem::zeroed() };
        // SAFETY: builds partition layout.
        unsafe { sift_mpost_build_layout(pid, parts, part_ids, nparts, &mut pl) };
        // SAFETY: checks if `pid` was degraded to coarse.
        let coarse = unsafe { find_coarse(ar, pid) };
        let mut ps = PartBuildState::new(
            w,
            &pl,
            coarse.is_some(),
            coarse.map_or(0, |c| c.member_lo),
            coarse.map_or(0, |c| c.member_hi),
        );

        while ri < nrecs {
            let mut rec = SiftMpostRecC::default();
            // SAFETY: reads sorted posting record.
            status = unsafe {
                crate::f2a_cube_ffi::read_pod_into(
                    ptr::from_ref(&sorted).cast::<c_void>(),
                    ri * rsz,
                    &mut rec,
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            if rec.part_id < pid {
                ri += 1;
                continue;
            }
            if rec.part_id > pid {
                break;
            }
            let mem = rec.member;
            grans.clear();
            while ri < nrecs {
                // SAFETY: reads posting record.
                status = unsafe {
                    crate::f2a_cube_ffi::read_pod_into(
                        ptr::from_ref(&sorted).cast::<c_void>(),
                        ri * rsz,
                        &mut rec,
                        err,
                    )
                };
                if !status.is_ok() {
                    break;
                }
                if rec.part_id != pid || rec.member != mem {
                    break;
                }
                let mut found_lg = false;
                let mut lg = 0u32;
                for si in 0..(pl.nspans as usize) {
                    // SAFETY: `si < pl.nspans`.
                    let sp = unsafe { &*pl.spans.add(si) };
                    if rec.gidx >= sp.global_base && rec.gidx < sp.global_base + sp.ngranules {
                        lg = sp.local_base + (rec.gidx - sp.global_base);
                        found_lg = true;
                        break;
                    }
                }
                if found_lg && grans.last().copied() != Some(lg) {
                    grans.push(lg);
                }
                ri += 1;
            }
            if !status.is_ok() {
                break;
            }
            if !grans.is_empty() {
                // SAFETY: adds member posting to partition state.
                status = unsafe { ps.add_member(w, mem, &grans, err) };
                if !status.is_ok() {
                    break;
                }
            }
        }
        if status.is_ok() {
            // SAFETY: flushes final block for `pid`.
            status = unsafe { ps.flush_block(w, err) };
        }
        if status.is_ok() && ps.has_any {
            if ps.over_budget {
                ps.part.flags |= SIFT_MPOST_PART_COARSE;
                ps.part.block_first = 0;
                ps.part.block_count = 0;
            } else {
                if ps.used_bitmap {
                    ps.part.flags |= SIFT_MPOST_PART_BITMAP;
                }
                ps.part.block_count = w.nblocks - ps.part.block_first;
            }
            // SAFETY: appends `ps.part` to `w.parts`.
            unsafe {
                crate::f2a_cube_ffi::pg_vec_push(
                    &mut w.parts,
                    &mut w.nparts,
                    &mut w.pcap,
                    16,
                    ps.part,
                );
            }
        }
        // SAFETY: frees `pl.spans`.
        unsafe { pfree(pl.spans.cast::<c_void>()) };
        if !status.is_ok() {
            break;
        }
    }

    if status.is_ok() && w.nparts > 0 {
        // SAFETY: serializes writer into `out_pool`/`out_sec`.
        status = unsafe { sift_rs_f2a_mpost_mw_serialize(w, out_pool, out_sec, err) };
    }
    let mut eb_close = SiftErrBuf::zeroed();
    // SAFETY: closes writer.
    let close_st = unsafe { sift_rs_f2a_mpost_mw_close(w, &mut eb_close) };
    crate::try_status!(status);
    if !close_st.is_ok() && !err.is_null() {
        // SAFETY: copies close error.
        unsafe { *err = eb_close };
    }
    close_st
}

/// FFI entrypoint for `sift_mpost_finish`.
///
/// # Safety
/// All non-null pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_finish(
    a: *mut SiftMpostAccC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    out_pool: *mut c_void,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks format version GUC.
    let v2 = unsafe { sift_f2a_mpost_write_v2() };
    // SAFETY: forwards to `sift_rs_f2a_mpost_finish_ver`.
    unsafe { sift_rs_f2a_mpost_finish_ver(a, parts, part_ids, nparts, v2, out_pool, out_sec, err) }
}

/// FFI entrypoint for `sift_mpost_finish_source`.
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_mpost_finish_source(
    a: *mut SiftMpostAccC,
    src: *const c_void,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    out_pool: *mut c_void,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sparts: *mut SiftScopePartMapEntryC = ptr::null_mut();
    let mut sowners: *mut u64 = ptr::null_mut();
    let mut snparts = 0u32;
    let mut has_src = false;
    // SAFETY: collects parts/owners from `SiftScopePartSource` if non-empty.
    crate::try_status!(unsafe {
        sift_f2a_mpost_collect_source_parts(
            src,
            &mut sparts,
            &mut sowners,
            &mut snparts,
            &mut has_src,
            err,
        )
    });
    if !has_src {
        // SAFETY: forwards directly to `sift_rs_f2a_mpost_finish`.
        return unsafe {
            sift_rs_f2a_mpost_finish(a, parts, part_ids, nparts, out_pool, out_sec, err)
        };
    }
    // SAFETY: finishes with collected source parts/owners.
    let st =
        unsafe { sift_rs_f2a_mpost_finish(a, sparts, sowners, snparts, out_pool, out_sec, err) };
    // SAFETY: frees temporary buffers.
    unsafe {
        pfree(sowners.cast::<c_void>());
        pfree(sparts.cast::<c_void>());
    }
    st
}

/// Helper used by C `sift_f2a_mpost_build_rdep` (skips one encoded granule list).
///
/// # Safety
/// `cur` must be valid.
pub unsafe extern "C" fn sift_f2a_mpost_skip_gran_list(cur: *mut WireCurC, is_v2: bool) -> bool {
    // SAFETY: `cur` is valid.
    let cr = unsafe { &mut *cur };
    let tag = cr.get_var();
    if cr.bad {
        return false;
    }
    if is_v2 && (tag & 1) == 0 {
        return true;
    }
    let is_bitmap = if is_v2 {
        (tag & 3) == 3
    } else {
        (tag & 1) != 0
    };
    let payload_n = if is_v2 { tag >> 2 } else { tag >> 1 };
    if is_bitmap {
        let nbytes = payload_n.div_ceil(8);
        if (cr.rem() as u64) < nbytes {
            cr.bad = true;
            return false;
        }
        cr.p = cr.p.wrapping_add(nbytes as usize);
    } else {
        for _ in 0..payload_n {
            if cr.bad {
                break;
            }
            let _ = cr.get_var();
            let _ = cr.get_var();
        }
    }
    !cr.bad
}
