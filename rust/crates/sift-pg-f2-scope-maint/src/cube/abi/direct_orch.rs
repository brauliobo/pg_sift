use super::{
    SIFT_MPOST_PART_COARSE, SiftBuildViewC, SiftEntityMonthAccC, SiftMpostWriterC,
    SiftRefreshJobSnapC, SiftScopeCubeAccC, SiftScopeGranHeadC, SiftScopeGranMaskC,
    SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC, SiftScopePoolC,
    SiftScopeSectionC, SiftScopeWriteC, StringInfoDataC, sift_f2a_bld_view, sift_f2a_bytes_view,
    sift_f2a_pcw_pools_fields, sift_f2a_rjob_get, sift_f2a_scpool_read_fn,
    sift_f2a_scpool_write_cb_fn,
};
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::f2::cube::wire::WireCurC;
use crate::f2::cube::{palloc, pfree, set_err};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostScopeBuildStats, SiftErrBuf, SiftStatus};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
pub(crate) struct F2aCompactRsrcHolderC {
    rsrc: super::SiftScopeGranSourceC,
    rs: F2aRemapSrcC,
}
#[inline]
pub(crate) unsafe fn sift_f2a_bld_source_active_part_id(
    b: *const crate::cube::abi::RustScopeBuild,
    has_write_owners_out: &mut bool,
) -> u64 {
    unsafe {
        let src = (*b).spec.source;
        let has_wo = !src.is_null() && !(*src).write_owners.is_null();
        *has_write_owners_out = has_wo;
        if has_wo { (*src).active_part_id } else { 0 }
    }
}
pub(crate) unsafe fn sift_f2a_rjob_subbuild_spec_init(
    job_v: *mut crate::cube::abi::RustRefreshJob,
    slice_base: u32,
    scratch_out: &mut SiftScopeWriteC,
    bs_buf: *mut super::SiftScopeBuildSpecC,
    _bs_buf_len: usize,
    use_scratch_out: &mut bool,
    out_write_ptr: &mut *mut SiftScopeWriteC,
) {
    unsafe {
        let j = &*job_v;
        let old = &*j.old;
        let bs = &mut *bs_buf;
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
pub(crate) unsafe fn sift_f2a_rjob_add_sub_granules(stats: *mut HostScopeBuildStats, add: u64) {
    if !stats.is_null() {
        unsafe { (*stats.cast::<super::SiftScopeBuildStatsBaseC>()).core[0] += add };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_compact_check_defer(
    spec_v: *const crate::cube::abi::SiftScopeBuildSpecC,
    stats: *mut HostScopeBuildStats,
    reason: *const c_char,
) -> bool {
    unsafe {
        let sp = &*spec_v;
        if sp.defer_rebuild.is_null() {
            return false;
        }
        *sp.defer_rebuild = true;
        if !sp.defer_rebuild_reason.is_null() {
            *sp.defer_rebuild_reason = reason;
        }
        if !stats.is_null() {
            cube_reads::sift_pg_cube_read_rebuild_reason(stats.cast(), reason.cast_mut().cast());
        }
        true
    }
}
pub(crate) struct SiftF2aCompactSetupSpecArgs {
    pub(crate) old: *const SiftScopeMetaC,
    pub(crate) spec_v: *const crate::cube::abi::SiftScopeBuildSpecC,
    pub(crate) pm: *mut SiftScopePairMapC,
    pub(crate) src_v: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) runs: *const F2aRemapRunC,
    pub(crate) nruns: u32,
    pub(crate) bs_buf: *mut super::SiftScopeBuildSpecC,
    pub(crate) _bs_buf_len: usize,
    pub(crate) rsrc_buf: *mut F2aCompactRsrcHolderC,
    pub(crate) _rsrc_buf_len: usize,
    pub(crate) mat_out: *mut *mut SiftScopePairMapC,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2a_compact_setup_spec(
    SiftF2aCompactSetupSpecArgs {
        old,
        spec_v,
        pm,
        src_v,
        runs,
        nruns,
        bs_buf,
        _bs_buf_len,
        rsrc_buf,
        _rsrc_buf_len,
        mat_out,
        err,
    }: SiftF2aCompactSetupSpecArgs,
) -> SiftStatus {
    unsafe {
        let sp = &*spec_v;
        let src = &*src_v;
        let bs = &mut *bs_buf;
        let h = &mut *rsrc_buf;
        *bs = *sp;
        bs.flags |= (*old).hdr.flags
            & (super::SIFT_SMETA_ENTITY_MONTH
                | super::SIFT_SMETA_EM_DAY_MASKS
                | super::SIFT_SMETA_L1_MEAS_ONLY);
        h.rs = F2aRemapSrcC {
            inner: src_v,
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
        let mut a_ptr1: *mut u8 = core::ptr::null_mut();
        let st = cube::sift_pg_cube_materialize((*pm).probe.cast(), (&raw mut a_ptr1).cast(), err);
        if st == SiftStatus::Ok {
            *mat_out = a_ptr1.cast();
        }
        st
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_compact_note_rebuild(
    stats: *mut HostScopeBuildStats,
    reason: *const c_char,
) {
    unsafe {
        cube_reads::sift_pg_cube_read_internal_rebuild(stats.cast(), reason.cast_mut().cast())
    };
}
#[inline]
pub(crate) unsafe fn sift_f2a_rdep_begin(
    max_bytes: u64,
    handle_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = palloc(core::mem::size_of::<crate::shared::SiftRdepBuilder>(), true)
            .cast::<crate::shared::SiftRdepBuilder>();
        if rb.is_null() {
            return set_err(err, SiftStatus::ErrOom, "rdep builder palloc failed");
        }
        crate::host::sift_rdep_builder_init(rb, crate::host::sift_r3_current_mcxt(), max_bytes);
        *handle_out = rb.cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_f2a_rdep_add(
    handle: *mut crate::shared::SiftRdepBuilder,
    member: i64,
    part_idx: u32,
    overflow_out: &mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = handle;
        crate::host::sift_rdep_add_i64(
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
    handle: *mut crate::shared::SiftRdepBuilder,
    nparts: u32,
    out_buf: *mut *mut c_void,
    out_len: *mut u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = handle;
        let mut len = 0u64;
        let mut out = if nparts > 0 {
            crate::host::sift_rdep_builder_finish(rb, nparts, &mut len)
        } else {
            ptr::null_mut()
        };
        crate::host::sift_rdep_builder_free(rb);
        pfree(rb);
        if !out.is_null() && len > u64::from(u32::MAX) {
            pfree(out);
            len = 0;
            out = ptr::null_mut();
        }
        *out_buf = out.cast();
        *out_len = len;
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_f2a_em_close_parts(
    a: *mut SiftEntityMonthAccC,
    close_slot: unsafe extern "C" fn(*mut *mut sift_abi::HostBufFile),
) {
    unsafe {
        let ar = { &mut *a };
        if ar.parted {
            let np = (ar.nparts as usize).min(ar.parts.len());
            for p in 0..np {
                close_slot(ptr::addr_of_mut!(ar.parts[p].f));
            }
            ar.parted = false;
        }
        if !ar.pend.is_null() {
            for i in 0..ar.npend as usize {
                close_slot({ ptr::addr_of_mut!((*ar.pend.add(i)).f) });
            }
        }
        ar.npend = 0;
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_merge_job_em_metas(
    job: *const SiftScopeMergeJobC,
    nsrc: *mut u32,
    metas_out: *mut *const *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let jr = { &*job };
        let n = jr.nsrc as usize;
        let bytes = n.max(1) * core::mem::size_of::<*const SiftScopeMetaC>();
        let arr = { palloc(bytes, false) }.cast::<*const SiftScopeMetaC>();
        if arr.is_null() {
            return set_err(err, SiftStatus::ErrOom, "palloc failed");
        }
        for i in 0..n {
            {
                *arr.add(i) = (*jr.src.add(i)).meta
            };
        }
        {
            *nsrc = jr.nsrc;
            *metas_out = arr.cast_const();
        }
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_pcw_pools_close(p: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    let mut blob_pool = core::ptr::null_mut();
    let mut dir_pool = core::ptr::null_mut();
    let mut entry_sort = core::ptr::null_mut();
    let mut sort_budget = core::ptr::null_mut();
    unsafe {
        sift_f2a_pcw_pools_fields(
            p.cast(),
            &mut blob_pool,
            &mut dir_pool,
            &mut entry_sort,
            &mut sort_budget,
        );
        crate::f2::cube::pool::sort::sift_scpool_close(blob_pool.cast());
        crate::f2::cube::pool::sort::sift_scsort_close(entry_sort.cast());
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn get_bld_view(b: *mut crate::cube::abi::RustScopeBuild) -> SiftBuildViewC {
    let mut v = SiftBuildViewC::default();
    unsafe {
        sift_f2a_bld_view(b, &raw mut v);
        v
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_prepare_part(
    b: *mut crate::cube::abi::RustScopeBuild,
    caller_cx: *mut HostMemCtx,
    base_gidx: u32,
) {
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
                crate::f2::cube::part_contrib::sift_scope_part_id_in(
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
        crate::f2::cube::ent_month::run_writer::sift_em_set_part(*v.em_ptr, cur_pid);
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_em_add(
    b: *mut crate::cube::abi::RustScopeBuild,
    member: i64,
    month_id: i32,
    cube: &SiftScopeCubeAccC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let v = get_bld_view(b);
        crate::f2::cube::ent_month::finish::sift_rs_f2a_em_add_cube(
            *v.em_ptr, member, month_id, 0, cube, err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_mpost_note(
    b: *mut crate::cube::abi::RustScopeBuild,
    gidx: u32,
    head: *const SiftScopeGranHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
        let (h, pid) = (&*head, *v.cur_part_id);
        if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
            crate::f2::cube::mpost::sift_rs_f2a_mpost_note_granule(
                crate::f2::cube::mpost::SiftRsF2aMpostNoteGranuleArgs {
                    a: mp,
                    part_id: pid,
                    gidx,
                    hr: &*head,
                    src: ptr::null(),
                    homes: ptr::null(),
                    caller: *v.caller_ptr,
                    err,
                },
            )
        } else {
            let (lo, hi) = if h.member.has_min_max {
                (h.member.min, h.member.max)
            } else {
                (i64::MIN, i64::MAX)
            };
            crate::f2::cube::mpost::sift_mpost_note_coarse(&mut *mp, pid, lo, hi);
            SiftStatus::Ok
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_finish_part(
    b: *mut crate::cube::abi::RustScopeBuild,
    ngranules: u32,
    commit_stats: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let v = get_bld_view(b);
        if commit_stats {
            *v.stats_core += u64::from(ngranules);
            *v.stats_core.add(4) += 1;
            *v.run_granules += ngranules;
        }
        *v.in_granule = false;
        if commit_stats {
            crate::f2::cube::evict::unspill::sift_rs_f2a_sbld_enforce_budget(b, err)
        } else {
            SiftStatus::Ok
        }
    }
}
pub(crate) struct SiftF2aRjobSubbuildArgs<'a0, 'a1> {
    pub(crate) job: *mut crate::cube::abi::RustRefreshJob,
    pub(crate) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) mask: &'a0 SiftScopeGranMaskC,
    pub(crate) slice_base: u32,
    pub(crate) pool_inline: u64,
    pub(crate) stats: *mut HostScopeBuildStats,
    pub(crate) scratch_pool: *mut SiftScopePoolC,
    pub(crate) rebuilt_out: &'a1 mut SiftScopeSectionC,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2a_rjob_subbuild(
    SiftF2aRjobSubbuildArgs {
        job,
        src,
        mask,
        slice_base,
        pool_inline,
        stats,
        scratch_pool,
        rebuilt_out,
        err,
    }: SiftF2aRjobSubbuildArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut snap = SiftRefreshJobSnapC::default();
        let j = {
            sift_f2a_rjob_get(&*job, &raw mut snap);
            snap
        };
        let mut bs_buf = [0u64; 512];
        let mut scratch_out = crate::f2::cube::empty_write();
        let (mut use_scratch, mut out_write) = (false, ptr::null_mut());
        sift_f2a_rjob_subbuild_spec_init(
            job,
            slice_base,
            &mut scratch_out,
            bs_buf.as_mut_ptr().cast(),
            core::mem::size_of_val(&bs_buf),
            &mut use_scratch,
            &mut out_write,
        );
        if use_scratch {
            crate::try_status!(crate::f2::cube::pool::sift_rs_f2a_scpool_init(
                scratch_pool,
                ptr::null_mut(),
                pool_inline,
                err,
            ));
            scratch_out.append = sift_f2a_scpool_write_cb_fn();
            scratch_out.arg = scratch_pool.cast();
            scratch_out.read = sift_f2a_scpool_read_fn();
            out_write = &raw mut scratch_out;
        }
        let mut b = ptr::null_mut();
        crate::try_status!(crate::f2::cube::build::sift_rs_f2a_scope_build_begin(
            bs_buf.as_ptr().cast(),
            j.sub,
            &mut b,
            err,
        ));
        crate::try_status!(crate::f2::cube::build::sift_rs_f2a_scope_build_seed_dict(
            &mut *b, j.old, err
        ));
        for o in 0..j.nparts as usize {
            let i = *j.base_order.add(o) as usize;
            let pe = *j.parts.add(i);
            let mut pb = 0u32;
            crate::try_status!(add_part_owned_at(
                &mut *b,
                pe.part_gen,
                pe.ngranules,
                j.part_ids,
                i,
                &mut pb,
                err
            ));
            if pb != pe.base_granule_idx {
                return set_err(
                    err,
                    SiftStatus::ErrCorruptIndex,
                    "scope refresh: part base granule mismatch",
                );
            }
            if !j.part_phys_first.is_null() {
                crate::f2::cube::build::sift_rs_f2a_scope_build_set_last_phys_first(
                    &mut *b,
                    *j.part_phys_first.add(i),
                );
            }
        }
        crate::f2::cube::build::sift_rs_f2a_scope_build_set_mask(&mut *b, mask);
        crate::try_status!(
            crate::f2::cube::build::pass::sift_rs_f2a_scope_build_pass_list(
                b, src, j.pass, j.npass, err,
            )
        );
        crate::try_status!(
            crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end(
                b,
                ptr::null_mut(),
                stats,
                err,
            )
        );
        if !stats.is_null() {
            sift_f2a_rjob_add_sub_granules(stats, j.sub_granules);
        }
        let mut sec = crate::f2::cube::empty_section();
        sec.len = (*out_write).len;
        sec.read = (*out_write).read;
        sec.arg = (*out_write).arg;
        *rebuilt_out = sec;
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2aRefreshCompactRebuildArgs {
    pub(crate) nparts: u32,
    pub(crate) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) out: *mut StringInfoDataC,
    pub(crate) stats: *mut HostScopeBuildStats,
    pub(crate) reason: *const c_char,
    pub(crate) err: *mut SiftErrBuf,
}
impl SiftF2aRefreshCompactRebuildArgs {
    #[inline(always)]
    pub(crate) fn new(
        nparts: u32,
        src: *const crate::cube::abi::SiftScopeGranSourceC,
        out: *mut StringInfoDataC,
        stats: *mut HostScopeBuildStats,
        reason: *const c_char,
        err: *mut SiftErrBuf,
    ) -> Self {
        Self {
            nparts,
            src,
            out,
            stats,
            reason,
            err,
        }
    }
}
pub(crate) unsafe fn sift_f2a_refresh_compact_rebuild(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    part_phys_first: *const u32,
    SiftF2aRefreshCompactRebuildArgs {
        nparts,
        src,
        out,
        stats,
        reason,
        err,
    }: SiftF2aRefreshCompactRebuildArgs,
) -> SiftStatus {
    unsafe {
        if sift_f2a_compact_check_defer(spec, stats, reason) {
            return SiftStatus::Ok;
        }
        let mut runs = Vec::with_capacity(nparts as usize);
        let mut cur = 0u32;
        for &pe in { sift_pg_base::guard::opt_slice(parts, nparts as usize) } {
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
        let mut mat = ptr::null_mut();
        crate::try_status!({
            sift_f2a_compact_setup_spec(SiftF2aCompactSetupSpecArgs {
                old,
                spec_v: spec,
                pm,
                src_v: src,
                runs: runs.as_ptr(),
                nruns: runs.len() as u32,
                bs_buf: bs_buf.as_mut_ptr().cast(),
                _bs_buf_len: core::mem::size_of_val(&bs_buf),
                rsrc_buf: rsrc_buf.as_mut_ptr().cast(),
                _rsrc_buf_len: core::mem::size_of_val(&rsrc_buf),
                mat_out: &mut mat,
                err,
            })
        });
        let use_pm = if mat.is_null() { pm } else { mat };
        let mut b = ptr::null_mut();
        crate::try_status!({
            crate::f2::cube::build::sift_rs_f2a_scope_build_begin(
                bs_buf.as_ptr().cast(),
                use_pm,
                &mut b,
                err,
            )
        });
        crate::try_status!({
            crate::f2::cube::build::sift_rs_f2a_scope_build_seed_dict(&mut *b, old, err)
        });
        for (i, &pe) in { sift_pg_base::guard::opt_slice(parts, nparts as usize) }
            .iter()
            .enumerate()
        {
            if pe.part_gen == 0 {
                continue;
            }
            let mut pb = 0u32;
            crate::try_status!({
                add_part_owned_at(b, pe.part_gen, pe.ngranules, part_ids, i, &mut pb, err)
            });
            if !part_phys_first.is_null() {
                {
                    crate::f2::cube::build::sift_rs_f2a_scope_build_set_last_phys_first(
                        &mut *b,
                        *part_phys_first.add(i),
                    );
                }
            }
        }
        crate::try_status!({
            crate::f2::cube::build::pass::sift_rs_f2a_scope_build_pass2(
                b,
                rsrc_buf.as_ptr().cast(),
                &mut *err,
            )
        });
        let st = {
            crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end(
                b, out, stats, err,
            )
        };
        if !mat.is_null() {
            let _ = { crate::f2::cube::pairmap::sift_rs_f2a_spm_free(mat, &mut *err) };
        }
        if st == SiftStatus::Ok {
            {
                sift_f2a_compact_note_rebuild(stats, reason)
            };
        }
        st
    }
}
#[inline]
fn wire_get_var(cur: &mut WireCurC) -> u64 {
    unsafe {
        let (mut val, mut shift) = (0u64, 0u32);
        while cur.p < cur.end {
            let b = (*cur.p) as u8;
            cur.p = cur.p.add(1);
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
}
pub(crate) unsafe fn sift_f2a_mpost_build_rdep(
    w: *mut SiftMpostWriterC,
    dsec: *const SiftScopeSectionC,
    out_buf: *mut *mut c_void,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *out_buf = ptr::null_mut();
            *out_len = 0;
        }
        let (wr, dlen) = { (&*w, (*dsec).len) };
        let max_bytes = (dlen
            .saturating_mul(4)
            .saturating_add(u64::from(wr.nparts) * 1024))
        .clamp(256u64 << 10, 32u64 << 20);
        let mut rdep_h = ptr::null_mut();
        crate::try_status!({ sift_f2a_rdep_begin(max_bytes, &mut rdep_h, err) });
        let mut overflow = false;
        for pi in 0..wr.nparts {
            if overflow {
                break;
            }
            let p = { &*wr.parts.add(pi as usize) };
            if (p.flags & SIFT_MPOST_PART_COARSE) != 0 || p.block_count == 0 {
                continue;
            }
            for b in 0..p.block_count {
                if overflow {
                    break;
                }
                let blk = { &*wr.blocks.add((p.block_first + b) as usize) };
                let mut owned = ptr::null_mut();
                let mut raw = ptr::null();
                let st_v = {
                    sift_f2a_bytes_view(
                        dsec,
                        blk.data_off,
                        u64::from(blk.data_len),
                        &mut owned,
                        &mut raw,
                        err,
                    )
                };
                if st_v != SiftStatus::Ok {
                    let mut tmp_p = ptr::null_mut();
                    let mut tmp_l = 0u64;
                    let mut ig = SiftErrBuf::default();
                    let _ =
                        { sift_f2a_rdep_finish(rdep_h.cast(), 0, &mut tmp_p, &mut tmp_l, &mut ig) };
                    return st_v;
                }
                let mut cur = WireCurC {
                    p: raw,
                    end: { raw.add(blk.data_len as usize) },
                    bad: false,
                };
                let mut cur_mem = blk.first_member;
                for i in 0..blk.nmembers {
                    if cur.bad || overflow {
                        break;
                    }
                    if i > 0 {
                        cur_mem = (cur_mem as u64).wrapping_add({ wire_get_var(&mut cur) }) as i64;
                    }
                    let st_a =
                        { sift_f2a_rdep_add(rdep_h.cast(), cur_mem, pi, &mut overflow, err) };
                    if st_a != SiftStatus::Ok {
                        {
                            pfree(owned)
                        };
                        let mut tmp_p = ptr::null_mut();
                        let mut tmp_l = 0u64;
                        let mut ig = SiftErrBuf::default();
                        let _ = {
                            sift_f2a_rdep_finish(rdep_h.cast(), 0, &mut tmp_p, &mut tmp_l, &mut ig)
                        };
                        return st_a;
                    }
                    if !crate::f2::cube::mpost::serialize::sift_f2a_mpost_skip_gran_list(
                        &mut cur, wr.use_v2,
                    ) {
                        break;
                    }
                }
                {
                    pfree(owned)
                };
            }
        }
        sift_f2a_rdep_finish(rdep_h.cast(), wr.nparts, out_buf, out_len, err)
    }
}
unsafe fn add_part_owned_at(
    b: *mut crate::cube::abi::RustScopeBuild,
    part_gen: u64,
    ngranules: u32,
    part_ids: *const u64,
    idx: usize,
    base_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pid = if part_ids.is_null() {
        0
    } else {
        unsafe { *part_ids.add(idx) }
    };
    unsafe {
        crate::f2::cube::build::sift_rs_f2a_scope_build_add_part_owned(
            &mut *b, part_gen, ngranules, pid, base_out, err,
        )
    }
}
