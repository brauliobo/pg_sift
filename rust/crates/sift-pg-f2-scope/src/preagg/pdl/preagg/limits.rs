use crate::preagg::pdl::preagg::*;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_host_with_stage_guard(
    index: *mut sift_abi::HostRel,
    target: *mut sift_abi::HostBuildGuard,
    fn_cb: unsafe extern "C" fn(*mut sift_abi::HostBuildGuard, *mut c_void) -> bool,
    arg: *mut c_void,
) -> bool {
    pg_call_val(|| {
        let mut stage_guard = [0u64; 175]; // sizeof(SiftUncommittedGuard) == 1400, 8-byte aligned
        let sg = stage_guard.as_mut_ptr().cast::<c_void>();
        sift_pdl_pg_uncommitted_guard_init(sg, index.cast())?;
        let mut eb = sift_abi::SiftErrBuf::default();
        let res = unsafe { sift_pg_f2_storage::host::try_thunk(&mut eb, || fn_cb(sg.cast(), arg)) };
        match res {
            Ok(ok) => {
                if ok {
                    unsafe {
                        crate::host::sift_uncommitted_guard_transfer(target.cast(), sg.cast());
                    }
                } else {
                    sift_pdl_pg_uncommitted_guard_finish(sg, 0)?;
                }
                Ok(ok)
            }
            Err(_st) => {
                sift_pdl_pg_uncommitted_guard_rethrow(sg, 0)?;
                Ok(false)
            }
        }
    })
}
pub fn sift_f2c_current_mem_ctx() -> *mut sift_abi::HostMemCtx {
    sift_pdl_current_context()
}
pub(crate) fn sift_f2c_limit_preagg_dims() -> c_int {
    sift_pdl_max_dims()
}
pub(crate) fn sift_f2c_limit_preagg_meas() -> c_int {
    sift_pdl_max_measures()
}
pub(crate) fn sift_f2c_limit_preagg_rleaves() -> c_int {
    sift_pdl_max_leaves()
}
pub fn sift_f2c_limit_preagg_off_max() -> u64 {
    sift_pdl_max_offset()
}
pub(crate) unsafe fn sift_preagg_family_predicate_hash(predicate: *const c_void) -> u64 {
    if predicate.is_null() {
        return 0;
    }
    pg_call_val(|| {
        let a = sift_pdl_pg_node_to_string(predicate.cast_mut())?;
        let sp = a;
        let bytes = unsafe { CStr::from_ptr(sp).to_bytes() };
        let mut h = fmix64((bytes.len() as u64) + 1);
        for &b in bytes {
            h = fold64(h, u64::from(b));
        }
        pfree_pg(sp.cast())?;
        Ok(fmix64(h) | 1)
    })
}
pub(crate) use crate::f2::preagg::pdl::derived_run::sift_host_derived_check_interrupts as sift_host_preagg_check_interrupts;
pub(crate) unsafe fn sift_host_preagg_fail_corrupt(msg: *const c_char) -> ! {
    pg_call(|| sift_pdl_pg_fail_corrupt(msg.cast_mut().cast()));
    unreachable!()
}
#[cfg(feature = "testing")]
pub(crate) fn sift_host_preagg_set_cancel_pending() {
    sift_pdl_cancel();
}
pub(crate) fn sift_host_preagg_repalloc(old: *mut c_void, bytes: usize) -> *mut c_void {
    pg_call_val(|| {
        let a = sift_pdl_pg_repalloc(old, bytes as u64)?;
        Ok(a as *mut c_void)
    })
}
pub(crate) fn sift_host_preagg_mem_commit(batch: *mut c_void, charge: u64) {
    pg_call(|| sift_pdl_pg_commit_memory(batch, charge));
}
pub(crate) use crate::f2::preagg::pdl::derived_run::sift_host_derived_index_has_lookup as sift_host_preagg_index_has_lookup;
pub(crate) fn sift_host_preagg_is_parallel_worker() -> bool {
    sift_pdl_parallel_worker() != 0
}
pub unsafe fn sift_r3_chunk_ctx(p: *const c_void) -> *mut c_void {
    sift_pdl_chunk_context(p)
}
pub unsafe fn sift_r3_memctx_switch(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx {
    pg_call_val(|| mcxt_switch(cx))
}
pub unsafe fn sift_r3_memctx_delete(cx: *mut sift_abi::HostMemCtx) {
    pg_call(|| mcxt_delete(cx));
}
pub(crate) fn sift_host_f25_write_allowed() -> bool {
    pg_call_val(|| {
        let a = sift_pdl_pg_f25_write_allowed();
        Ok(a != 0)
    })
}
pub(crate) fn sift_host_stat_add(kind: c_int, n: i64) {
    pg_call(|| sift_pdl_pg_stat_add(i64::from(kind), n));
}
pub(crate) unsafe fn sift_preagg_host_pending_rows(
    o: *const c_void,
    rows: *mut u16,
    cap: u16,
) -> u16 {
    pg_call_val(|| {
        let a = sift_pdl_pg_cdi_gran_remaps(o.cast_mut(), rows.cast(), u64::from(cap))?;
        Ok(a as u16)
    })
}
pub(crate) unsafe fn sift_preagg_host_unseen_rows(
    o: *const c_void,
    unseen: *mut u16,
    cap: u16,
) -> c_int {
    pg_call_val(|| {
        let a = sift_pdl_pg_vis_inserted(o.cast_mut(), unseen.cast(), u64::from(cap))?;
        Ok(a as i32)
    })
}
pub(crate) fn sift_preagg_host_pending_mask_visit() {
    f2c_phase_visit(169);
}
pub(crate) unsafe fn sift_host_preagg_cd_load_part(
    base: *mut c_void,
    plan: *const crate::f2::preagg::derived_host_plan::CPlanSnapshot,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> *mut c_void {
    unsafe {
        pg_call_val(|| {
            f2c_phase_visit(170);
            if plan.is_null() || att_bloom == 0 {
                return Ok(ptr::null_mut());
            }
            let p = &*plan;
            if p.tails.is_null() {
                return Ok(ptr::null_mut());
            }
            for (i, pe) in (sift_pg_base::guard::opt_slice(p.partitions, p.npartitions as usize))
                .iter()
                .enumerate()
            {
                if (pe.part_id as u32) != part_id {
                    continue;
                }
                let tv = &*p.tails.add(i);
                if !tv.has_col_delta {
                    return Ok(ptr::null_mut());
                }
                let snap = { crate::host::sift_vacuum_maint_snap(true) };
                if snap.is_null() {
                    return Ok(ptr::null_mut());
                }
                let a = sift_pdl_pg_tbl_f2_vis_begin(
                    base,
                    pe as *const _ as *mut c_void,
                    tv as *const _ as *mut c_void,
                    snap,
                    part_gen,
                    att_bloom,
                    u64::from(ngranules),
                    p.manifest_version,
                )?;
                return Ok(a);
            }
            Ok(ptr::null_mut())
        })
    }
}
pub(crate) unsafe fn sift_host_preagg_cd_prior_granule(
    base: *mut c_void,
    entry: *const c_void,
    tail: *const c_void,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: *mut sift_abi::HostSnap,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const c_void,
    applied: crate::f2::preagg::contrib_cd::SiftPreaggCdDigestC,
) -> *mut c_void {
    pg_call_val(|| {
        if applied.delta_cut == 0
            || entry.is_null()
            || tail.is_null()
            || snap.is_null()
            || att_bloom == 0
        {
            return Ok(ptr::null_mut());
        }
        let has_cd = unsafe {
            (*tail.cast::<crate::f2::preagg::derived_host_plan::CPartTailView>()).has_col_delta
        };
        if !has_cd {
            return Ok(ptr::null_mut());
        }
        let a = sift_pdl_pg_col_delta_read_captured_chain(
            base,
            entry.cast_mut(),
            tail.cast_mut(),
            snap.cast(),
            inputs.cast_mut(),
            store.cast_mut(),
            (&raw const applied).cast_mut().cast(),
            part_gen,
            att_bloom,
            version,
            u64::from(ngranules),
            u64::from(g),
        )?;
        Ok(a)
    })
}
pub(crate) unsafe fn sift_host_preagg_stamp_part(
    hdr: *const SiftDerivedListHdr,
    index: *mut sift_abi::HostRel,
    where_str: *const c_char,
    e_stamp: *const SiftConnStamp,
    l_stamp: *const SiftConnStamp,
    out: *mut SiftDerivedListPart,
) {
    unsafe {
        let mut dlp = <SiftDerivedListPart as FromZeros>::new_zeroed();
        dlp.source = index.cast();
        dlp.hdr = *hdr;
        dlp.where_str = where_str.cast_mut();
        let hp = (&raw mut dlp.hdr).cast::<CPdlDerivedListHdr>();
        if !where_str.is_null() {
            (*hp).where_str_len = CStr::from_ptr(where_str).to_bytes().len() as u32;
        }
        if !e_stamp.is_null() {
            (*hp).entity_stamp = *e_stamp;
        }
        if !l_stamp.is_null() {
            (*hp).lookup_stamp = *l_stamp;
        }
        *out = dlp;
    }
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CPdlDvHeaderData {
    magic: u32,
    version: u16,
    flags: u16,
    crc32c: u32,
    ngranules: u32,
    part_gen: u64,
    dv_gen: u64,
    xid_min: u64,
    xid_max: u64,
    ndead_total: u64,
    ndirty_granules: u32,
    stream_len: u32,
    nextents: u32,
    pad: u32,
}
const _: () = assert!(size_of::<CPdlDvHeaderData>() == 72);
const _: () = assert!(core::mem::offset_of!(CPdlDvHeaderData, ndead_total) == 48);
pub(crate) unsafe fn sift_host_preagg_packed_dv_deser(
    index: *mut sift_abi::HostRel,
    part: *const CPart,
    hdr: *const c_void,
    len: u64,
    rows: u64,
    dir: *const c_void,
) -> *mut CDv {
    unsafe {
        pg_call_val(|| {
            let mut grow = (*part).hdr.granule_rows;
            if grow < 1 || grow > PDL_GRANULE_ROWS {
                let gr = sift_pdl_pg_f2_granule_rows();
                grow = gr as u32;
            }
            let a =
                sift_pdl_pg_decode_dv(hdr.cast_mut(), dir.cast_mut(), len, rows, u64::from(grow))?;
            let dv = a.1.cast::<CDv>();
            let pgen = (*part).hdr.part_gen;
            if dv.is_null() {
                let why = if a.0.is_null() {
                    std::borrow::Cow::Borrowed("")
                } else {
                    core::ffi::CStr::from_ptr(a.0.cast()).to_string_lossy()
                };
                let msg =
                    format!("The packed pre-aggregate has an invalid deletion vector: {why}.\0");
                sift_pdl_pg_seg_corrupt(index.cast(), msg.as_ptr().cast_mut().cast(), pgen)?;
            }
            let (mut dead, ndirty) = (0u64, (*dv).ndirty);
            for i in 0..(ndirty as usize) {
                dead += ((*(*dv).gran.add(i)).ndead) as u64;
            }
            let ndead_total = (*hdr.cast::<CPdlDvHeaderData>()).ndead_total;
            if dead != ndead_total {
                sift_pdl_pg_seg_corrupt(
                    index.cast(),
                    c"The packed pre-aggregate deletion vector has an inconsistent row count."
                        .as_ptr()
                        .cast_mut()
                        .cast(),
                    pgen,
                )?;
            }
            Ok(dv)
        })
    }
}
pub(crate) unsafe fn sift_host_preagg_serialize_dv(
    dv: *const CDv,
    len_out: *mut u32,
) -> *mut c_char {
    pg_call_val(|| {
        let a = sift_pdl_pg_serialize_dv(dv.cast_mut().cast())?;
        unsafe { *len_out = a.1 as u32 };
        Ok(a.0.cast())
    })
}
pub(crate) unsafe fn sift_host_preagg_serialize_packed_dv(
    slice: *const CDv,
    dir_off: *const c_void,
    ndead_out: *mut u64,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        pg_call_val(|| {
            let mut dead = 0u64;
            if !slice.is_null() {
                for i in 0..(((*slice).ndirty) as usize) {
                    dead += ((*(*slice).gran.add(i)).ndead) as u64;
                }
            }
            *ndead_out = dead;
            let a = sift_pdl_pg_serialize_dv_chain(slice.cast_mut().cast(), dir_off.cast_mut())?;
            *len_out = a.1;
            Ok(a.0)
        })
    }
}
pub(crate) unsafe fn sift_host_preagg_cd_part_dv_deser(
    hdr: *const c_void,
    len: u64,
    src_gen: u64,
    src_dv_gen: u64,
    dir: *const sift_abi::ffi::CSiftGranuleDesc,
    ng: u32,
) -> *const CDv {
    unsafe {
        pg_call_val(|| {
            if len < size_of::<CPdlDvHeaderData>() as u64 || len > u64::from(u32::MAX) {
                return Ok(ptr::null());
            }
            let dh = &*hdr.cast::<CPdlDvHeaderData>();
            if dh.ngranules != ng
                || dh.part_gen != src_gen
                || dh.dv_gen == 0
                || dh.dv_gen > src_dv_gen
            {
                return Ok(ptr::null());
            }
            let h_dv_gen = dh.dv_gen;
            let rows = palloc_pg((ng.max(1) as usize) * size_of::<u16>(), false)?.cast::<u16>();
            for g in 0..(ng as usize) {
                *rows.add(g) = (*dir.add(g)).nrows;
            }
            let a = sift_pdl_pg_read_dv(hdr.cast_mut(), rows.cast(), len, src_gen, h_dv_gen)?;
            Ok(a.cast())
        })
    }
}
pub(crate) unsafe fn sift_host_preagg_synopsis_allowed(index: *mut sift_abi::HostRel) -> bool {
    pg_call_val(|| {
        let a = sift_pdl_pg_f24_cost_synopsis_write_allowed();
        Ok(a != 0 && rel_am(index.cast()) == sift_pdl_preagg_am())
    })
}
pub(crate) unsafe fn sift_host_preagg_kll_open(
    heap: *mut sift_abi::HostRel,
    indexoid: u32,
    att: i16,
    base_out: *mut *mut c_void,
    index_out: *mut *mut sift_abi::HostRel,
    binding_buf: *mut CDerivedBase,
    leaf_out: *mut c_int,
) -> bool {
    unsafe {
        pg_call_val(|| {
            let baseoid = derived_base_oid_rs(heap, indexoid)?;
            if baseoid == 0 {
                return Ok(false);
            }
            let base = if baseoid == rel_oid(heap.cast()) {
                heap
            } else {
                let b = sift_pdl_pg_try_index_open(u64::from(baseoid), PDL_ACCESS_SHARE_LOCK)?;
                if b.is_null() {
                    return Ok(false);
                }
                b.cast()
            };
            let index = sift_pdl_pg_try_index_open(u64::from(indexoid), PDL_ACCESS_SHARE_LOCK)?;
            let mut pred_nonnil = false;
            if !index.is_null() {
                let pr = sift_pdl_pg_relation_get_index_predicate(index)?;
                pred_nonnil = !pr.is_null();
            }
            if index.is_null()
                || rel_indrelid(index) != rel_oid(heap.cast())
                || (rel_indflags(index) & 1) == 0
                || derived_kind_rs(rel_am(index)) != PDL_AM_PREAGG
                || pred_nonnil
            {
                if !index.is_null() {
                    sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK)?;
                }
                if base != heap {
                    sift_pdl_pg_index_close(base.cast(), PDL_ACCESS_SHARE_LOCK)?;
                }
                return Ok(false);
            }
            let bnd = derived_bound_rs(heap, index.cast(), base)?;
            *binding_buf = bnd;
            let leaf = if bnd.rel.is_null() {
                -1
            } else {
                i32::from(*bnd.leaf.add(att as usize))
            };
            if bnd.rel.is_null() || leaf < 0 {
                sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK)?;
                if base != heap {
                    sift_pdl_pg_index_close(base.cast(), PDL_ACCESS_SHARE_LOCK)?;
                }
                return Ok(false);
            }
            *base_out = base.cast();
            *index_out = index.cast();
            *leaf_out = leaf;
            Ok(true)
        })
    }
}
pub(crate) unsafe fn sift_host_preagg_kll_close(
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    ok: bool,
) {
    pg_call(|| {
        if ok {
            sift_pdl_pg_pgstat_count_index_scan(index.cast())?;
        }
        sift_pdl_pg_index_close(index.cast(), PDL_ACCESS_SHARE_LOCK)?;
        if base != heap.cast() {
            sift_pdl_pg_index_close(base, PDL_ACCESS_SHARE_LOCK)?;
        }
        Ok(())
    });
}
