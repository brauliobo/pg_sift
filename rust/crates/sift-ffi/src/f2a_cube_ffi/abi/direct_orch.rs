//! Rust orchestration functions migrated out of `host_pg/f2_cube_pg*.c`.
//!
//! Replaces C orchestration loops (`sift_f2a_em_close_parts`,
//! `sift_f2a_merge_job_em_metas`, `sift_f2a_sbld_preagg_*`,
//! `sift_f2a_pcw_pools_close`, `sift_f2a_rjob_subbuild`,
//! `sift_f2a_refresh_compact_rebuild`, `sift_f2a_mpost_build_rdep`) with direct
//! Rust calls, keeping only irreducible PG struct/API leaf primitives in C.

use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::{
    SIFT_MPOST_PART_COARSE, SiftBuildViewC, SiftEntityMonthAccC, SiftMpostWriterC,
    SiftRefreshJobSnapC, SiftScopeCubeAccC, SiftScopeGranHeadC, SiftScopeGranMaskC,
    SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC, SiftScopePoolC,
    SiftScopeSectionC, SiftScopeWriteC, StringInfoDataC, sift_f2a_bld_view,
    sift_f2a_buffile_close_slot, sift_f2a_buffile_close_unwind_slot, sift_f2a_bytes_view,
    sift_f2a_pcw_pools_fields, sift_f2a_rjob_get, sift_f2a_scpool_read_fn,
    sift_f2a_scpool_write_cb_fn,
};
use crate::f2a_cube_ffi::wire::WireCurC;
use crate::f2a_cube_ffi::{palloc, pfree, set_err};

/// Minimal C-ABI descriptor for remapped granule sources.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct F2aRemapRunC {
    pub new_base: u32,
    pub old_base: u32,
    pub ngranules: u32,
}

#[repr(C)]
struct F2aRemapSrcC {
    inner: *const super::SiftScopeGranSourceC,
    runs: *const F2aRemapRunC,
    nruns: u32,
}

#[repr(C)]
struct F2aCompactRsrcHolderC {
    rsrc: super::SiftScopeGranSourceC,
    rs: F2aRemapSrcC,
}

#[inline]
pub(crate) unsafe fn sift_f2a_bld_source_active_part_id(
    b: *const c_void,
    has_write_owners_out: *mut bool,
) -> u64 {
    unsafe {
        let src = (*b.cast::<super::RustScopeBuild>()).spec.source;
        let has_wo = !src.is_null() && !(*src).write_owners.is_null();
        *has_write_owners_out = has_wo;
        if has_wo { (*src).active_part_id } else { 0 }
    }
}

pub(crate) unsafe fn sift_f2a_rjob_subbuild_spec_init(
    job_v: *mut c_void,
    slice_base: u32,
    scratch_out: *mut SiftScopeWriteC,
    bs_buf: *mut c_void,
    _bs_buf_len: usize,
    use_scratch_out: *mut bool,
    out_write_ptr: *mut *mut SiftScopeWriteC,
) {
    unsafe {
        let j = &*job_v.cast::<super::RustRefreshJob>();
        let old = &*j.old;
        let bs = &mut *bs_buf.cast::<super::SiftScopeBuildSpecC>();
        *bs = j.spec;
        bs.slice_base = slice_base;
        bs.flags |= old.hdr.flags & super::SIFT_SMETA_L1_MEAS_ONLY;
        bs.l1_full_shape = j.all_hi > j.all_lo
            && (old.hdr.flags & super::SIFT_SMETA_L1_MEAS_ONLY) != 0
            && super::shape_needs_pcontrib(j.spec.shape);
        if j.nretired_gens == 0 && j.all_lo == j.all_hi {
            bs.flags &= !super::SIFT_SMETA_ENTITY_MONTH;
        } else if (old.hdr.flags & super::SIFT_SMETA_ENTITY_MONTH) != 0 {
            bs.flags |= super::SIFT_SMETA_ENTITY_MONTH;
        } else {
            bs.flags &= !super::SIFT_SMETA_ENTITY_MONTH;
        }
        let use_scratch = bs.scratch.is_null();
        *use_scratch_out = use_scratch;
        bs.output = if use_scratch {
            scratch_out
        } else {
            j.spec.scratch
        };
        *out_write_ptr = bs.output;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_rjob_add_sub_granules(stats: *mut c_void, add: u64) {
    if !stats.is_null() {
        unsafe { (*stats.cast::<super::SiftScopeBuildStatsBaseC>()).core[0] += add };
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_compact_check_defer(
    spec_v: *const c_void,
    stats: *mut c_void,
    reason: *const c_char,
) -> bool {
    unsafe {
        let sp = &*spec_v.cast::<super::SiftScopeBuildSpecC>();
        if sp.defer_rebuild.is_null() {
            return false;
        }
        *sp.defer_rebuild = true;
        if !sp.defer_rebuild_reason.is_null() {
            *sp.defer_rebuild_reason = reason;
        }
        if !stats.is_null() {
            let mut a = super::SiftF2aPgArgs::default();
            a.n[0] = 12;
            a.p[0] = stats;
            a.p[1] = reason.cast_mut().cast();
            super::f2a_q(6, &mut a);
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2a_compact_setup_spec(
    old: *const SiftScopeMetaC,
    spec_v: *const c_void,
    pm: *mut SiftScopePairMapC,
    src_v: *const c_void,
    runs: *const F2aRemapRunC,
    nruns: u32,
    bs_buf: *mut c_void,
    _bs_buf_len: usize,
    rsrc_buf: *mut c_void,
    _rsrc_buf_len: usize,
    mat_out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sp = &*spec_v.cast::<super::SiftScopeBuildSpecC>();
        let src = &*src_v.cast::<super::SiftScopeGranSourceC>();
        let bs = &mut *bs_buf.cast::<super::SiftScopeBuildSpecC>();
        let h = &mut *rsrc_buf.cast::<F2aCompactRsrcHolderC>();
        *bs = *sp;
        bs.flags |= (*old).hdr.flags
            & (super::SIFT_SMETA_ENTITY_MONTH
                | super::SIFT_SMETA_EM_DAY_MASKS
                | super::SIFT_SMETA_L1_MEAS_ONLY);
        h.rs = F2aRemapSrcC {
            inner: src_v.cast(),
            runs,
            nruns,
        };
        h.rsrc = super::SiftScopeGranSourceC {
            arg: (&raw mut h.rs).cast(),
            head: super::f2a_cb_ptr(6),
            cube: if src.cube.is_null() {
                ptr::null()
            } else {
                super::f2a_cb_ptr(7)
            },
            tail_ring: if src.tail_ring.is_null() {
                ptr::null()
            } else {
                super::f2a_cb_ptr(8)
            },
            rows: if src.rows.is_null() {
                ptr::null()
            } else {
                super::f2a_cb_ptr(9)
            },
            runs: if src.runs.is_null() {
                ptr::null()
            } else {
                super::f2a_cb_ptr(10)
            },
            member_mask: if src.member_mask.is_null() {
                ptr::null()
            } else {
                super::f2a_cb_ptr(11)
            },
            part_preagg: if src.part_preagg.is_null() {
                ptr::null()
            } else {
                super::f2a_cb_ptr(12)
            },
        };
        *mat_out = ptr::null_mut();
        let mut a = super::SiftF2aPgArgs::default();
        a.n[0] = 8;
        a.p[0] = (*pm).probe;
        let st = super::f2a_op(7, &mut a, err);
        if st == SiftStatus::Ok {
            *mat_out = a.p[1].cast();
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_compact_note_rebuild(stats: *mut c_void, reason: *const c_char) {
    let mut a = super::SiftF2aPgArgs::default();
    a.n[0] = 9;
    a.p[0] = stats;
    a.p[1] = reason.cast_mut().cast();
    unsafe { super::f2a_q(6, &mut a) };
}

#[inline]
pub(crate) unsafe fn sift_f2a_rdep_begin(
    max_bytes: u64,
    handle_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = palloc(
            core::mem::size_of::<crate::f2_part_l0_ffi::rdep::SiftRdepBuilder>(),
            true,
        )
        .cast::<crate::f2_part_l0_ffi::rdep::SiftRdepBuilder>();
        if rb.is_null() {
            return set_err(err, SiftStatus::ErrOom, "rdep builder palloc failed");
        }
        crate::f2_part_l0_ffi::rdep::sift_rdep_builder_init(
            rb,
            crate::r3_f2_fm_ffi::sift_r3_current_mcxt(),
            max_bytes,
        );
        *handle_out = rb.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_rdep_add(
    handle: *mut c_void,
    member: i64,
    part_idx: u32,
    overflow_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = handle.cast::<crate::f2_part_l0_ffi::rdep::SiftRdepBuilder>();
        crate::f2_part_l0_ffi::rdep::sift_rdep_add_i64(
            rb,
            sift_f2_part::SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
            0,
            member,
            part_idx,
        );
        *overflow_out = (*rb).overflow;
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_rdep_finish(
    handle: *mut c_void,
    nparts: u32,
    out_buf: *mut *mut c_void,
    out_len: *mut u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = handle.cast::<crate::f2_part_l0_ffi::rdep::SiftRdepBuilder>();
        let mut len = 0u64;
        let mut out = if nparts > 0 {
            crate::f2_part_l0_ffi::rdep::sift_rdep_builder_finish(rb, nparts, &mut len)
        } else {
            ptr::null_mut()
        };
        crate::f2_part_l0_ffi::rdep::sift_rdep_builder_free(rb);
        pfree(rb.cast());
        if !out.is_null() && len > u64::from(u32::MAX) {
            pfree(out);
            len = 0;
            out = ptr::null_mut();
        }
        *out_buf = out;
        *out_len = len;
    }
    SiftStatus::Ok
}

/// Closes all entity-month part and pending files using `close_file_fn`.
#[inline]
pub(crate) unsafe fn sift_f2a_em_close_parts(
    a: *mut SiftEntityMonthAccC,
    close_file_fn: *const c_void,
) {
    let unwind = close_file_fn == sift_f2a_buffile_close_unwind_slot as *const c_void;
    let close_slot = |fp: *mut *mut c_void| {
        // SAFETY: closes BufFile slot using normal or unwind closer.
        unsafe {
            if unwind {
                sift_f2a_buffile_close_unwind_slot(fp);
            } else {
                sift_f2a_buffile_close_slot(fp);
            }
        }
    };
    // SAFETY: `a` points to a valid `SiftEntityMonthAccC`.
    let ar = unsafe { &mut *a };
    if ar.parted {
        let np = (ar.nparts as usize).min(ar.parts.len());
        for p in 0..np {
            close_slot(ptr::addr_of_mut!(ar.parts[p].f));
        }
        ar.parted = false;
    }
    if !ar.pend.is_null() {
        for i in 0..ar.npend as usize {
            // SAFETY: `ar.pend` has `ar.npend` valid entries.
            close_slot(unsafe { ptr::addr_of_mut!((*ar.pend.add(i)).f) });
        }
    }
    ar.npend = 0;
}

/// Extracts the array of `SiftScopeMetaC` pointers from a merge job in Rust.
#[inline]
pub(crate) unsafe fn sift_f2a_merge_job_em_metas(
    job: *const c_void,
    nsrc: *mut u32,
    metas_out: *mut *const *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `job` is a valid `SiftScopeMergeJobC`.
    let jr = unsafe { &*job.cast::<SiftScopeMergeJobC>() };
    let n = jr.nsrc as usize;
    let bytes = n.max(1) * core::mem::size_of::<*const SiftScopeMetaC>();
    // SAFETY: allocates array in PG `CurrentMemoryContext`.
    let arr = unsafe { palloc(bytes, false) }.cast::<*const SiftScopeMetaC>();
    if arr.is_null() {
        return set_err(err, SiftStatus::ErrOom, "palloc failed");
    }
    for i in 0..n {
        // SAFETY: `jr.src` has `n` entries.
        unsafe { *arr.add(i) = (*jr.src.add(i)).meta };
    }
    // SAFETY: writes outputs.
    unsafe {
        *nsrc = jr.nsrc;
        *metas_out = arr.cast_const();
    }
    SiftStatus::Ok
}

/// Closes a `SiftPcwPools` pair (`blob_pool` and `entry_sort`) directly in Rust.
#[inline]
pub(crate) unsafe fn sift_f2a_pcw_pools_close(p: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    let mut blob_pool: *mut c_void = ptr::null_mut();
    let mut dir_pool: *mut c_void = ptr::null_mut();
    let mut entry_sort: *mut c_void = ptr::null_mut();
    let mut sort_budget: *mut c_void = ptr::null_mut();
    // SAFETY: projects pool/sort pointers from `SiftPcwPools`.
    unsafe {
        sift_f2a_pcw_pools_fields(
            p,
            &mut blob_pool,
            &mut dir_pool,
            &mut entry_sort,
            &mut sort_budget,
        );
        crate::f2a_cube_ffi::pool::sort::sift_scpool_close(blob_pool.cast());
        crate::f2a_cube_ffi::pool::sort::sift_scsort_close(entry_sort.cast());
    }
    SiftStatus::Ok
}

#[inline]
unsafe fn get_bld_view(b: *mut c_void) -> SiftBuildViewC {
    let mut v = MaybeUninit::<SiftBuildViewC>::zeroed();
    // SAFETY: fills `SiftBuildViewC` from `SiftScopeBuild`.
    unsafe {
        sift_f2a_bld_view(b, v.as_mut_ptr());
        v.assume_init()
    }
}

/// Prepares build state for preagg part ingestion directly in Rust.
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_prepare_part(
    b: *mut c_void,
    caller_cx: *mut HostMemCtx,
    base_gidx: u32,
) {
    // SAFETY: accesses build fields via `SiftBuildViewC`.
    unsafe {
        let v = get_bld_view(b);
        *v.caller_ptr = caller_cx;
        *v.in_granule = true;
        let cur_pid = if *v.has_part_ids {
            let mut has_wo = false;
            let active_pid = sift_f2a_bld_source_active_part_id(b, &mut has_wo);
            if has_wo {
                active_pid
            } else {
                crate::f2a_cube_ffi::part_contrib::sift_scope_part_id_in(
                    *v.parts_ptr,
                    ptr::null(),
                    *v.part_ids_ptr,
                    *v.nparts,
                    base_gidx,
                )
            }
        } else {
            0
        };
        *v.cur_part_id = cur_pid;
        crate::f2a_cube_ffi::ent_month::run_writer::sift_em_set_part(*v.em_ptr, cur_pid);
    }
}

/// Adds a preagg cube into `b->em` directly in Rust.
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_em_add(
    b: *mut c_void,
    member: i64,
    month_id: i32,
    cube: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `b->em` via `SiftBuildViewC` and calls `sift_rs_f2a_em_add_cube`.
    unsafe {
        let v = get_bld_view(b);
        crate::f2a_cube_ffi::ent_month::finish::sift_rs_f2a_em_add_cube(
            *v.em_ptr, member, month_id, 0, cube, err,
        )
    }
}

/// Notes member postings for a preagg granule directly in Rust.
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_mpost_note(
    b: *mut c_void,
    gidx: u32,
    head: *const SiftScopeGranHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads build fields and head zone via `SiftBuildViewC`.
    unsafe {
        let v = get_bld_view(b);
        let mp = v.mpost;
        if mp.is_null() || !(*mp).active {
            return SiftStatus::Ok;
        }
        let mask = *v.mask_ptr;
        if !mask.is_null() && (gidx < (*mask).all_lo || gidx >= (*mask).all_hi) {
            return SiftStatus::Ok;
        }
        let h = &*head;
        let pid = *v.cur_part_id;
        if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
            crate::f2a_cube_ffi::mpost::sift_rs_f2a_mpost_note_granule(
                mp,
                pid,
                gidx,
                head,
                ptr::null(),
                ptr::null(),
                *v.caller_ptr,
                err,
            )
        } else {
            let (lo, hi) = if h.member.has_min_max {
                (h.member.min, h.member.max)
            } else {
                (i64::MIN, i64::MAX)
            };
            crate::f2a_cube_ffi::mpost::sift_mpost_note_coarse(mp, pid, lo, hi);
            SiftStatus::Ok
        }
    }
}

/// Commits preagg part stats and enforces build budget directly in Rust.
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_finish_part(
    b: *mut c_void,
    ngranules: u32,
    commit_stats: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: updates `SiftScopeBuild` stats via `SiftBuildViewC` and enforces budget.
    unsafe {
        let v = get_bld_view(b);
        if commit_stats {
            *v.stats_core += u64::from(ngranules);
            *v.stats_core.add(4) += 1;
            *v.run_granules += ngranules;
        }
        *v.in_granule = false;
        if commit_stats {
            crate::f2a_cube_ffi::evict::unspill::sift_rs_f2a_sbld_enforce_budget(b, err)
        } else {
            SiftStatus::Ok
        }
    }
}

/// Orchestrates `sift_f2a_rjob_subbuild` directly in Rust.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2a_rjob_subbuild(
    job: *mut c_void,
    src: *const c_void,
    mask: *const SiftScopeGranMaskC,
    slice_base: u32,
    pool_inline: u64,
    stats: *mut c_void,
    scratch_pool: *mut SiftScopePoolC,
    rebuilt_out: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
    // SAFETY: snapshots `SiftRefreshJob` fields.
    let j = unsafe {
        sift_f2a_rjob_get(job, snap.as_mut_ptr());
        snap.assume_init()
    };
    let mut bs_buf = [0u64; 512];
    let mut scratch_out = crate::f2a_cube_ffi::empty_write();
    let mut use_scratch = false;
    let mut out_write: *mut SiftScopeWriteC = ptr::null_mut();
    // SAFETY: initializes local `SiftScopeBuildSpec` copy for subbuild.
    unsafe {
        sift_f2a_rjob_subbuild_spec_init(
            job,
            slice_base,
            &mut scratch_out,
            bs_buf.as_mut_ptr().cast(),
            core::mem::size_of_val(&bs_buf),
            &mut use_scratch,
            &mut out_write,
        );
    }
    if use_scratch {
        // SAFETY: initializes scratch pool in current PG context.
        let st = unsafe {
            crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_init(
                scratch_pool,
                ptr::null_mut(),
                pool_inline,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        // SAFETY: wires scratch_out callbacks to `scratch_pool`.
        unsafe {
            scratch_out.append = sift_f2a_scpool_write_cb_fn();
            scratch_out.arg = scratch_pool.cast();
            scratch_out.read = sift_f2a_scpool_read_fn();
        }
        out_write = &raw mut scratch_out;
    }
    let mut b: *mut c_void = ptr::null_mut();
    // SAFETY: begins subbuild directly in Rust.
    let st = unsafe {
        crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_begin(
            bs_buf.as_ptr().cast(),
            j.sub,
            &mut b,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: seeds dictionary directly in Rust.
    let st =
        unsafe { crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_seed_dict(b, j.old, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    for o in 0..j.nparts as usize {
        // SAFETY: iterates parts in base_order.
        let i = unsafe { *j.base_order.add(o) as usize };
        // SAFETY: reads part descriptor.
        let pe = unsafe { *j.parts.add(i) };
        let pid = if j.part_ids.is_null() {
            0
        } else {
            // SAFETY: `part_ids` has `j.nparts` entries.
            unsafe { *j.part_ids.add(i) }
        };
        let mut pb = 0u32;
        // SAFETY: adds owned part directly in Rust.
        let st = unsafe {
            crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_add_part_owned(
                b,
                pe.part_gen,
                pe.ngranules,
                pid,
                &mut pb,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if pb != pe.base_granule_idx {
            return set_err(
                err,
                SiftStatus::ErrCorruptIndex,
                "scope refresh: part base granule mismatch",
            );
        }
        if !j.part_phys_first.is_null() {
            // SAFETY: sets physical-first granule index directly in Rust.
            unsafe {
                crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_set_last_phys_first(
                    b,
                    *j.part_phys_first.add(i),
                );
            }
        }
    }
    // SAFETY: applies mask, runs pass list, and finishes subbuild directly in Rust.
    unsafe {
        crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_set_mask(b, mask);
        let st = crate::f2a_cube_ffi::build::pass::sift_rs_f2a_scope_build_pass_list(
            b, src, j.pass, j.npass, err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let st = crate::f2a_cube_ffi::build_end::emit::exports::sift_rs_f2a_scope_build_end(
            b,
            ptr::null_mut(),
            stats,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        if !stats.is_null() {
            sift_f2a_rjob_add_sub_granules(stats, j.sub_granules);
        }
        let mut sec = crate::f2a_cube_ffi::empty_section();
        sec.len = (*out_write).len;
        sec.read = (*out_write).read;
        sec.arg = (*out_write).arg;
        *rebuilt_out = sec;
    }
    SiftStatus::Ok
}

/// Orchestrates `sift_f2a_refresh_compact_rebuild` directly in Rust.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2a_refresh_compact_rebuild(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *mut SiftScopePairMapC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    part_phys_first: *const u32,
    nparts: u32,
    src: *const c_void,
    out: *mut StringInfoDataC,
    stats: *mut c_void,
    reason: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks deferred rebuild flag on `spec`.
    if unsafe { sift_f2a_compact_check_defer(spec, stats, reason) } {
        return SiftStatus::Ok;
    }
    let mut runs = Vec::with_capacity(nparts as usize);
    let mut cur = 0u32;
    for i in 0..nparts as usize {
        // SAFETY: `parts` has `nparts` entries.
        let pe = unsafe { *parts.add(i) };
        if pe.part_gen == 0 {
            continue;
        }
        runs.push(F2aRemapRunC {
            new_base: cur,
            old_base: pe.base_granule_idx,
            ngranules: pe.ngranules,
        });
        cur += pe.ngranules;
    }
    let mut bs_buf = [0u64; 512];
    let mut rsrc_buf = [0u64; 32];
    let mut mat: *mut SiftScopePairMapC = ptr::null_mut();
    // SAFETY: initializes remapped `SiftScopeBuildSpec` and `SiftScopeGranSource` in C.
    let st = unsafe {
        sift_f2a_compact_setup_spec(
            old,
            spec,
            pm,
            src,
            runs.as_ptr(),
            runs.len() as u32,
            bs_buf.as_mut_ptr().cast(),
            core::mem::size_of_val(&bs_buf),
            rsrc_buf.as_mut_ptr().cast(),
            core::mem::size_of_val(&rsrc_buf),
            &mut mat,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let use_pm = if mat.is_null() { pm } else { mat };
    let mut b: *mut c_void = ptr::null_mut();
    // SAFETY: runs compact rebuild directly in Rust.
    let st = unsafe {
        crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_begin(
            bs_buf.as_ptr().cast(),
            use_pm,
            &mut b,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: seeds dict directly in Rust.
    let st = unsafe { crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_seed_dict(b, old, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    for i in 0..nparts as usize {
        // SAFETY: reads part descriptor.
        let pe = unsafe { *parts.add(i) };
        if pe.part_gen == 0 {
            continue;
        }
        let pid = if part_ids.is_null() {
            0
        } else {
            // SAFETY: `part_ids` has `nparts` entries.
            unsafe { *part_ids.add(i) }
        };
        let mut pb = 0u32;
        // SAFETY: adds part directly in Rust.
        let st = unsafe {
            crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_add_part_owned(
                b,
                pe.part_gen,
                pe.ngranules,
                pid,
                &mut pb,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if !part_phys_first.is_null() {
            // SAFETY: sets physical-first directly in Rust.
            unsafe {
                crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_set_last_phys_first(
                    b,
                    *part_phys_first.add(i),
                );
            }
        }
    }
    // SAFETY: runs pass2 and finishes build directly in Rust.
    let st = unsafe {
        crate::f2a_cube_ffi::build::pass::sift_rs_f2a_scope_build_pass2(
            b,
            rsrc_buf.as_ptr().cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: finishes build and cleans up materialized pairmap.
    let st = unsafe {
        crate::f2a_cube_ffi::build_end::emit::exports::sift_rs_f2a_scope_build_end(
            b, out, stats, err,
        )
    };
    if !mat.is_null() {
        // SAFETY: frees temporary materialized pairmap.
        let _ = unsafe { crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_free(mat, err) };
    }
    if st == SiftStatus::Ok {
        // SAFETY: records internal rebuild reason on stats under SIFT_TESTING.
        unsafe { sift_f2a_compact_note_rebuild(stats, reason) };
    }
    st
}

#[inline]
unsafe fn wire_get_var(cur: &mut WireCurC) -> u64 {
    let mut val = 0u64;
    let mut shift = 0u32;
    while cur.p < cur.end {
        // SAFETY: `cur.p < cur.end`.
        let b = unsafe { *cur.p } as u8;
        // SAFETY: advances within `[cur.p, cur.end]`.
        cur.p = unsafe { cur.p.add(1) };
        val |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return val;
        }
        shift += 7;
        if shift >= 64 {
            cur.bad = true;
            return 0;
        }
    }
    cur.bad = true;
    0
}

/// Builds the member-postings reverse-dependency filter directly in Rust.
pub(crate) unsafe fn sift_f2a_mpost_build_rdep(
    w: *mut SiftMpostWriterC,
    dsec: *const SiftScopeSectionC,
    out_buf: *mut *mut c_void,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes output slots.
    unsafe {
        *out_buf = ptr::null_mut();
        *out_len = 0;
    }
    // SAFETY: reads writer and section headers.
    let (wr, dlen) = unsafe { (&*w, (*dsec).len) };
    let max_bytes = (dlen
        .saturating_mul(4)
        .saturating_add(u64::from(wr.nparts) * 1024))
    .clamp(256u64 << 10, 32u64 << 20);
    let mut rdep_h: *mut c_void = ptr::null_mut();
    // SAFETY: creates PG rdep builder.
    let st = unsafe { sift_f2a_rdep_begin(max_bytes, &mut rdep_h, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut overflow = false;
    for pi in 0..wr.nparts {
        if overflow {
            break;
        }
        // SAFETY: `wr.parts` has `wr.nparts` entries.
        let p = unsafe { &*wr.parts.add(pi as usize) };
        if (p.flags & SIFT_MPOST_PART_COARSE) != 0 || p.block_count == 0 {
            continue;
        }
        for b in 0..p.block_count {
            if overflow {
                break;
            }
            // SAFETY: `p.block_first + b < wr.nblocks`.
            let blk = unsafe { &*wr.blocks.add((p.block_first + b) as usize) };
            let mut owned: *mut c_char = ptr::null_mut();
            let mut raw: *const c_char = ptr::null();
            // SAFETY: views block bytes from `dsec`.
            let st_v = unsafe {
                sift_f2a_bytes_view(
                    dsec.cast(),
                    blk.data_off,
                    u64::from(blk.data_len),
                    &mut owned,
                    &mut raw,
                    err,
                )
            };
            if st_v != SiftStatus::Ok {
                // SAFETY: cleans up rdep handle on error.
                let mut tmp_p = ptr::null_mut();
                let mut tmp_l = 0u64;
                let mut ig = SiftErrBuf::zeroed();
                let _ = unsafe { sift_f2a_rdep_finish(rdep_h, 0, &mut tmp_p, &mut tmp_l, &mut ig) };
                return st_v;
            }
            let mut cur = WireCurC {
                p: raw,
                // SAFETY: `raw` spans `blk.data_len` bytes.
                end: unsafe { raw.add(blk.data_len as usize) },
                bad: false,
            };
            let mut cur_mem = blk.first_member;
            for i in 0..blk.nmembers {
                if cur.bad || overflow {
                    break;
                }
                if i > 0 {
                    // SAFETY: decodes varint delta.
                    cur_mem =
                        (cur_mem as u64).wrapping_add(unsafe { wire_get_var(&mut cur) }) as i64;
                }
                // SAFETY: adds member to PG rdep builder.
                let st_a = unsafe { sift_f2a_rdep_add(rdep_h, cur_mem, pi, &mut overflow, err) };
                if st_a != SiftStatus::Ok {
                    // SAFETY: frees owned buffer on error.
                    unsafe { pfree(owned.cast()) };
                    let mut tmp_p = ptr::null_mut();
                    let mut tmp_l = 0u64;
                    let mut ig = SiftErrBuf::zeroed();
                    let _ =
                        unsafe { sift_f2a_rdep_finish(rdep_h, 0, &mut tmp_p, &mut tmp_l, &mut ig) };
                    return st_a;
                }
                // SAFETY: skips granule list directly in Rust.
                if !unsafe {
                    crate::f2a_cube_ffi::mpost::serialize::sift_f2a_mpost_skip_gran_list(
                        &mut cur, wr.use_v2,
                    )
                } {
                    break;
                }
            }
            // SAFETY: frees owned copy if allocated.
            unsafe { pfree(owned.cast()) };
        }
    }
    // SAFETY: finishes and frees PG rdep builder.
    unsafe { sift_f2a_rdep_finish(rdep_h, wr.nparts, out_buf, out_len, err) }
}
