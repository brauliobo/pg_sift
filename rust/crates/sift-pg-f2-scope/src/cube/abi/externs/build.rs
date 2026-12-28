use crate::cube::abi::*;
use crate::f2::cube::{palloc, set_err, stringinfo_new};
use core::ptr;
#[inline]
pub unsafe fn sift_f2a_mpost_close_files(a: *mut SiftMpostAccC, close_file: *const c_void) {
    unsafe {
        let recs = &mut *a.byte_add(8).cast::<SiftScopeSortC>();
        let unwind = close_file == f2a_cb_ptr(3);
        for i in 0..2 {
            let fp = &raw mut recs.pool[i].spill.file;
            if unwind {
                sift_f2a_buffile_close_unwind_slot(fp);
            } else {
                sift_f2a_buffile_close_slot(fp);
            }
        }
    }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_runs_opt(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    out: *mut SiftEntHomeC,
    caller: *mut HostMemCtx,
    has_cb: *mut bool,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(
            &[3, gidx],
            &[src.cast_mut().cast(), out.cast(), caller.cast()],
        );
        let st = f2a_op(12, &mut a, err);
        (*has_cb, *n_out) = (a.b[0], if st == SiftStatus::Ok { a.n[2] } else { 0 });
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_write_v2() -> bool {
    unsafe { sift_format_version >= core::ffi::c_int::from(sift_abi::format::SIFT_F2_FMT_2_4) }
}
#[inline]
pub fn sift_f2a_scpool_meta(
    p: &SiftScopePoolC,
    limit_out: &mut u64,
    shared_out: &mut *mut SiftScopePoolBudgetC,
) {
    let pr = p;
    *limit_out = pr.limit;
    *shared_out = pr.shared;
}
#[inline]
pub unsafe fn sift_f2a_scpool_set_len(p: *mut SiftScopePoolC, len: u64) {
    unsafe { (*p).len = len };
}
pub unsafe fn sift_f2a_mpost_collect_source_parts(
    src_v: *const c_void,
    parts_out: &mut *mut SiftScopePartMapEntryC,
    owners_out: &mut *mut u64,
    nparts_out: &mut u32,
    has_src_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *parts_out = ptr::null_mut();
        *owners_out = ptr::null_mut();
        *nparts_out = 0;
        if src_v.is_null() {
            *has_src_out = false;
            return SiftStatus::Ok;
        }
        let src = &*src_v.cast::<SiftScopePartSourceC>();
        *has_src_out = src.nparts > 0;
        if src.nparts == 0 {
            return SiftStatus::Ok;
        }
        let mut pbuf = stringinfo_new(256);
        let mut pw = crate::f2::cube::empty_write();
        pw.append = f2a_cb_ptr(2);
        pw.arg = (&raw mut pbuf).cast();
        let mut a = SiftF2aPgArgs::new(&[13], &[src_v.cast_mut(), (&raw mut pw).cast()]);
        crate::try_status!(f2a_op(15, &mut a, err));
        let mut obuf_data: *mut c_char = ptr::null_mut();
        if !src.write_owners.is_null() {
            let mut obuf = stringinfo_new(256);
            let mut ow = crate::f2::cube::empty_write();
            ow.append = f2a_cb_ptr(2);
            ow.arg = (&raw mut obuf).cast();
            a.n[0] = 14;
            a.p[1] = (&raw mut ow).cast();
            crate::try_status!(f2a_op(15, &mut a, err));
            obuf_data = obuf.data;
        }
        *parts_out = pbuf.data.cast();
        *owners_out = obuf_data.cast();
        *nparts_out = src.nparts;
        SiftStatus::Ok
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_rdep_validate(raw: *const c_char, len: u64) -> bool {
    unsafe { crate::host::sift_rdep_validate(raw.cast(), len).is_null() }
}
#[inline]
pub unsafe fn sift_f2a_mpost_rdep_lookup(
    raw: *const c_char,
    len: u64,
    member: i64,
    ctx: *mut c_void,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = crate::host::sift_rdep_lookup_i64(
            raw.cast(),
            len,
            sift_f2_part::SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
            0,
            member,
            Some(crate::f2::cube::mpost_read::lookup::sift_f2a_mpost_rdep_part_cb),
            ctx,
        );
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_f2a_mpost_stat_add(postings: u64, slices: u64) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_preagg_refresh_stats[10] += postings as i64;
        sift_preagg_refresh_stats[11] += slices as i64;
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (postings, slices);
    }
}
#[inline]
pub unsafe fn sift_f2a_mpost_call_hit_cb(
    cb: *const c_void,
    cb_arg: *mut c_void,
    member: i64,
    gidx: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[3, gidx], &[cb.cast_mut(), cb_arg]).signed(&[member]);
    unsafe { f2a_op(15, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_mpost_map_gidx(msrc: *const SiftScopeMergeSrcC, gidx: u32) -> u32 {
    unsafe {
        let m = &*msrc;
        sift_f2a_src_map_gidx(m.part_gidx_map.cast(), m.npart_gidx_map, m.gidx_shift, gidx)
    }
}
#[derive(Debug)]
pub struct SiftF2aMergeJobMpostInfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub job_v: *const SiftScopeMergeJobC,
    pub nsrc: &'a0 mut u32,
    pub srcs_out: &'a1 mut *const *const c_void,
    pub metas_out: &'a2 mut *const *const SiftScopeMetaC,
    pub part_source: &'a3 mut *const c_void,
    pub has_part_source: &'a4 mut bool,
    pub parts: &'a5 mut *const SiftScopePartMapEntryC,
    pub part_ids: &'a6 mut *const u64,
    pub nparts: &'a7 mut u32,
    pub err: &'a8 mut SiftErrBuf,
}
pub unsafe fn sift_f2a_merge_job_mpost_info(
    SiftF2aMergeJobMpostInfoArgs {
        job_v,
        nsrc,
        srcs_out,
        metas_out,
        part_source,
        has_part_source,
        parts,
        part_ids,
        nparts,
        err,
    }: SiftF2aMergeJobMpostInfoArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let job = &*job_v;
        let sp = &*job.spec;
        *nsrc = job.nsrc;
        *srcs_out = ptr::null();
        *metas_out = ptr::null();
        *part_source = sp.source.cast();
        *has_part_source = !sp.source.is_null() && (*sp.source).nparts > 0;
        *parts = job.parts;
        *part_ids = job.part_ids;
        *nparts = job.nparts;
        if job.nsrc == 0 {
            return SiftStatus::Ok;
        }
        let n = job.nsrc as usize;
        let sarr = palloc(n * core::mem::size_of::<*const c_void>(), false).cast::<*const c_void>();
        let marr = palloc(n * core::mem::size_of::<*const SiftScopeMetaC>(), false)
            .cast::<*const SiftScopeMetaC>();
        if sarr.is_null() || marr.is_null() {
            return set_err(err, SiftStatus::ErrOom, "palloc failed");
        }
        for i in 0..n {
            *sarr.add(i) = job.src.add(i).cast();
            *marr.add(i) = (*job.src.add(i)).meta;
        }
        *srcs_out = sarr.cast_const();
        *metas_out = marr.cast_const();
        SiftStatus::Ok
    }
}
#[inline]
pub fn sift_f2a_refresh_job_mpost_info(
    job_v: &RustRefreshJob,
    parts: &mut *const SiftScopePartMapEntryC,
    part_ids: &mut *const u64,
    nparts: &mut u32,
) {
    let j = job_v;
    *parts = j.parts.cast_const();
    *part_ids = j.part_ids.cast_const();
    *nparts = j.nparts;
}
#[inline]
pub unsafe fn sift_f2a_pair_iter_next(
    it: *mut SiftPairIterC,
    out: *mut SiftPairRunC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[8], &[it.cast(), out.cast()]);
        let st = f2a_op(16, &mut a, err);
        if st == SiftStatus::Ok {
            *has_out = a.b[0];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_pair_iter_close(it: *mut SiftPairIterC, err: &mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[9], &[it.cast()]);
    unsafe { f2a_op(16, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_pair_diff_cb(
    cb: *const c_void,
    cb_arg: *mut c_void,
    member: i64,
    key: i64,
    old_mult: u64,
    new_mult: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[4], &[cb.cast_mut(), cb_arg])
        .unsigned(&[old_mult, new_mult])
        .signed(&[member, key]);
    unsafe { f2a_op(15, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_pck2_probe_write(
    pm: *const SiftScopePairMapC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    handled_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[7], &[(*pm).probe, out.cast()]);
        let st = f2a_op(7, &mut a, err);
        if st == SiftStatus::Ok {
            *handled_out = a.b[0];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_cow_call_scan_cb(
    cb: *const c_void,
    ctx: *mut c_void,
    member: i64,
    key: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[5], &[cb.cast_mut(), ctx]).signed(&[member, key]);
    unsafe { f2a_op(15, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_cow_walk_touched(
    pm: *const SiftScopePairMapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    lo: u32,
    hi: u32,
    ts_ctx: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(
        &[10, lo, hi],
        &[pm.cast_mut().cast(), src.cast_mut().cast(), ts_ctx],
    )
    .flags(&[false]);
    unsafe { f2a_op(16, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_cow_probe_scan_range(
    pm: *const SiftScopePairMapC,
    lo: i64,
    hi: i64,
    ctx: *mut c_void,
    used_lazy_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[9], &[(*pm).probe, ctx]).signed(&[lo, hi]);
        let st = f2a_op(7, &mut a, err);
        if st == SiftStatus::Ok {
            *used_lazy_out = a.b[0];
        }
        st
    }
}
#[inline]
pub unsafe extern "C" fn sift_f2a_buffile_close_slot(fp: *mut *mut c_void) {
    unsafe {
        if !fp.is_null() && !(*fp).is_null() {
            BufFileClose(*fp);
            *fp = ptr::null_mut();
        }
    }
}
#[inline]
pub fn sift_f2a_em_test_note_slot_cache_hit() {
    let mut a = SiftF2aPgArgs::new(&[4], &[]);
    f2a_q(6, &mut a);
}
#[inline]
pub unsafe fn sift_f2a_gran_source_rows_direct(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(
        &[2, gidx],
        &[
            src.cast_mut().cast(),
            rows.cast(),
            core::ptr::null_mut(),
            map_out.cast(),
        ],
    );
    unsafe { f2a_op(12, &mut a, err) }
}
#[inline]
pub fn sift_f2a_em_default_pool_limit() -> u64 {
    let mut a = SiftF2aPgArgs::new(&[2], &[]);
    f2a_q(8, &mut a);
    a.u[0]
}
#[inline]
pub unsafe fn sift_f2a_scope_meta_fit(
    m: *const SiftScopeMetaC,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[9], &[m.cast_mut().cast(), out.cast()]);
    unsafe { f2a_op(11, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_pool_dir_transition_log(p: *const SiftScopePoolC) {
    #[cfg(feature = "testing")]
    {
        let mut a = SiftF2aPgArgs::new(&[1], &[p.cast_mut().cast()]);
        f2a_q(6, &mut a);
        let msg = format!(
            "scope directory transition pid={} bytes={}\0",
            a.i[0], a.u[0]
        );
        let mut la = SiftF2aPgArgs::new(&[0], &[msg.as_ptr().cast_mut().cast()]);
        f2a_q(6, &mut la);
    }
    #[cfg(not(feature = "testing"))]
    let _ = p;
}
#[inline]
pub unsafe fn sift_f2a_spill_init_blk(
    s: *mut SiftScopeSpillC,
    mcxt: *mut HostMemCtx,
    name: *const c_char,
    blk: u32,
    nslots: u32,
) {
    let mut a = SiftF2aPgArgs::new(
        &[0, blk, nslots],
        &[s.cast(), mcxt.cast(), name.cast_mut().cast()],
    );
    f2a_q(7, &mut a);
}
#[inline]
pub unsafe fn sift_f2a_spill_append(
    s: *mut SiftScopeSpillC,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[0], &[s.cast(), data.cast_mut()]).unsigned(&[len]);
    unsafe { f2a_op(14, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_spill_read(
    s: *mut SiftScopeSpillC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[1], &[s.cast(), dst]).unsigned(&[off, len]);
    unsafe { f2a_op(14, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_spill_seek(
    s: *mut SiftScopeSpillC,
    off: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[2], &[s.cast()]).unsigned(&[off]);
    unsafe { f2a_op(14, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_spill_seal(s: *mut SiftScopeSpillC, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[3], &[s.cast()]);
    unsafe { f2a_op(14, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_spill_free(s: *mut SiftScopeSpillC) {
    let mut a = SiftF2aPgArgs::new(&[1], &[s.cast()]);
    f2a_q(7, &mut a);
}
#[inline]
pub unsafe fn sift_f2a_spill_copy_block(
    dst: *mut SiftScopeSpillC,
    src: *mut SiftScopeSpillC,
    blk_idx: u32,
    buf: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[4, blk_idx], &[dst.cast(), src.cast(), buf]);
    unsafe { f2a_op(14, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_sec_call_read(
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[6], &[sec.cast_mut().cast(), dst]).unsigned(&[off, len]);
    unsafe { f2a_op(14, &mut a, err) }
}
#[inline]
pub unsafe extern "C" fn sift_f2a_buffile_close_unwind_slot(fp: *mut *mut c_void) {
    unsafe { sift_buffile_close_unwind(fp) };
}
#[inline]
pub fn sift_f2a_em_budget_limit(budget: usize) -> usize {
    let mut a = SiftF2aPgArgs::new(&[0], &[]).unsigned(&[budget as u64]);
    f2a_q(8, &mut a);
    a.u[0] as usize
}
#[inline]
pub unsafe fn sift_f2a_em_gate(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[6], &[]);
    unsafe { f2a_op(15, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_em_spill_debug_log(f: *mut c_void, n: u64) {
    #[cfg(feature = "testing")]
    unsafe {
        let (mut fileno, mut offset) = (0, 0i64);
        BufFileTell(f, &mut fileno, &mut offset);
        let msg =
            format!("sift entity-month spill: {n} records, {fileno} segments, {offset} bytes\0");
        let mut a = SiftF2aPgArgs::new(&[0], &[msg.as_ptr().cast_mut().cast()]);
        f2a_q(6, &mut a);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (f, n);
}
#[inline]
pub fn sift_f2a_em_test_note_sparse_drop() {
    let mut a = SiftF2aPgArgs::new(&[3], &[]);
    f2a_q(6, &mut a);
}
#[inline]
pub unsafe fn sift_f2a_gran_source_cube_direct(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    out: *mut SiftScopeGranCubeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[1, gidx], &[src.cast_mut().cast(), out.cast()]);
    unsafe { f2a_op(12, &mut a, err) }
}
