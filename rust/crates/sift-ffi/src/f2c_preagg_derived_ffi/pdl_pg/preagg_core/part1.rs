//! Split submodule of `pdl_pg::preagg_core`.

use super::*;

pub(crate) unsafe fn sift_host_with_stage_guard(
    index: *mut c_void,
    target: *mut c_void,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) -> bool {
    pg_call_val(|| {
        let mut stage_guard = [0u64; 175]; // sizeof(SiftUncommittedGuard) == 1400, 8-byte aligned
        let sg = stage_guard.as_mut_ptr().cast::<c_void>();
        let gi = call_c(7, &[sg, index], &[], &[6, 20])?;
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let res = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || fn_cb(sg, arg))
        };
        match res {
            Ok(ok) => {
                if ok {
                    unsafe {
                        crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_uncommitted_guard_transfer(
                            target.cast(),
                            sg.cast(),
                        );
                    }
                } else {
                    let gf = call_c(7, &[sg], &[0], &[6, 23])?;
                }
                Ok(ok)
            }
            Err(_st) => {
                let gr = call_c(7, &[sg], &[0], &[6, 22])?;
                Ok(false)
            }
        }
    })
}

pub(crate) unsafe fn sift_f2c_current_mem_ctx() -> *mut c_void {
    qa(1, ptr::null(), ptr::null(), 12) as *mut c_void
}

pub(crate) unsafe fn sift_f2c_limit_preagg_dims() -> c_int {
    qa(1, ptr::null(), ptr::null(), 24) as c_int
}

pub(crate) unsafe fn sift_f2c_limit_preagg_meas() -> c_int {
    qa(1, ptr::null(), ptr::null(), 25) as c_int
}

pub(crate) unsafe fn sift_f2c_limit_preagg_rleaves() -> c_int {
    qa(1, ptr::null(), ptr::null(), 26) as c_int
}

pub(crate) unsafe fn sift_f2c_limit_preagg_off_max() -> u64 {
    qa(1, ptr::null(), ptr::null(), 27)
}

pub(crate) unsafe fn sift_preagg_family_predicate_hash(predicate: *const c_void) -> u64 {
    if predicate.is_null() {
        return 0;
    }
    pg_call_val(|| {
        let a = call_a(5, &[predicate.cast_mut()], &[], &[12])?;
        let sp = a.u[0] as *mut c_char;
        let bytes = unsafe { CStr::from_ptr(sp).to_bytes() };
        let mut h = fmix64((bytes.len() as u64) + 1);
        for &b in bytes {
            h = fold64(h, u64::from(b));
        }
        pfree_pg(sp.cast())?;
        Ok(fmix64(h) | 1)
    })
}

pub(crate) unsafe fn sift_host_preagg_check_interrupts() {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 13;
        leaf_a(2, &mut a)
    });
}

pub(crate) unsafe fn sift_host_preagg_fail_corrupt(msg: *const c_char) -> ! {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 6;
        a.p[0] = msg.cast_mut().cast();
        leaf_a(2, &mut a)
    });
    unreachable!()
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_host_preagg_set_cancel_pending() {
    qc(0, ptr::null(), ptr::null(), 5);
}

pub(crate) unsafe fn sift_host_preagg_repalloc(old: *mut c_void, bytes: usize) -> *mut c_void {
    pg_call_val(|| {
        let a = call_c(7, &[old], &[bytes as u64], &[6, 10])?;
        Ok(a.u[0] as *mut c_void)
    })
}

pub(crate) unsafe fn sift_host_preagg_mem_commit(batch: *mut c_void, charge: u64) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 6;
        a.i[1] = 11;
        a.p[0] = batch;
        a.u[0] = charge;
        leaf_b(2, &mut a)
    });
}

pub(crate) unsafe fn sift_host_preagg_index_has_lookup(index: *mut c_void) -> bool {
    let opt = rel_options(index).cast::<CPdlPreaggIndexOptions>();
    !opt.is_null() && unsafe { (*opt).list_lookup != 0 }
}

pub(crate) unsafe fn sift_host_preagg_is_parallel_worker() -> bool {
    qa(1, ptr::null(), ptr::null(), 10) != 0
}

pub(crate) unsafe fn sift_r3_chunk_ctx(p: *const c_void) -> *mut c_void {
    qb(1, p, ptr::null(), 7) as *mut c_void
}

pub(crate) unsafe fn sift_r3_memctx_switch(cx: *mut c_void) -> *mut c_void {
    pg_call_val(|| mcxt_switch(cx))
}

pub(crate) unsafe fn sift_r3_f2pc_memctx_reset(cx: *mut c_void) {
    pg_call(|| mcxt_reset(cx));
}

pub(crate) unsafe fn sift_r3_memctx_delete(cx: *mut c_void) {
    pg_call(|| mcxt_delete(cx));
}

pub(crate) unsafe fn sift_host_f25_write_allowed() -> bool {
    pg_call_val(|| {
        let a = call_b(3, &[], &[], &[5, 3])?;
        Ok(a.u[0] != 0)
    })
}

pub(crate) unsafe fn sift_host_stat_add(kind: c_int, n: i64) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 5;
        a.i[1] = 1;
        a.i[2] = i64::from(kind);
        a.i[3] = n;
        leaf_b(3, &mut a)
    });
}

pub(crate) unsafe fn sift_preagg_host_pending_rows(
    o: *const c_void,
    rows: *mut u16,
    cap: u16,
) -> u16 {
    pg_call_val(|| {
        let a = call_b(3, &[o.cast_mut(), rows.cast()], &[u64::from(cap)], &[3, 0])?;
        Ok(a.u[1] as u16)
    })
}

pub(crate) unsafe fn sift_preagg_host_unseen_rows(
    o: *const c_void,
    unseen: *mut u16,
    cap: u16,
) -> c_int {
    pg_call_val(|| {
        let a = call_b(
            3,
            &[o.cast_mut(), unseen.cast()],
            &[u64::from(cap)],
            &[3, 1],
        )?;
        Ok(a.i[2] as c_int)
    })
}

pub(crate) unsafe fn sift_preagg_host_pending_mask_visit() {
    f2c_phase_visit(169);
}

pub(crate) unsafe fn sift_host_preagg_cd_load_part(
    base: *mut c_void,
    plan: *const crate::f2c_preagg_derived_ffi::derived_host_plan::CPlanSnapshot,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> *mut c_void {
    pg_call_val(|| {
        f2c_phase_visit(170);
        if plan.is_null() || att_bloom == 0 {
            return Ok(ptr::null_mut());
        }
        let p = unsafe { &*plan };
        if p.tails.is_null() {
            return Ok(ptr::null_mut());
        }
        for i in 0..(p.npartitions as usize) {
            let pe = unsafe { &*p.partitions.add(i) };
            if (pe.part_id as u32) != part_id {
                continue;
            }
            let tv = unsafe { &*p.tails.add(i) };
            if !tv.has_col_delta {
                return Ok(ptr::null_mut());
            }
            let snap = unsafe { crate::maint_pg_ffi::vacuum::sift_vacuum_maint_snap(true) };
            if snap.is_null() {
                return Ok(ptr::null_mut());
            }
            let a = call_b(
                3,
                &[
                    base,
                    pe as *const _ as *mut c_void,
                    tv as *const _ as *mut c_void,
                    snap,
                ],
                &[
                    part_gen,
                    att_bloom,
                    u64::from(ngranules),
                    p.manifest_version,
                ],
                &[4, 0],
            )?;
            return Ok(a.p[4]);
        }
        Ok(ptr::null_mut())
    })
}

pub(crate) unsafe fn sift_host_preagg_cd_prior_granule(
    base: *mut c_void,
    entry: *const c_void,
    tail: *const c_void,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: *mut c_void,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const c_void,
    applied: crate::f2c_preagg_derived_ffi::preagg_contrib_cd_ffi::SiftPreaggCdDigestC,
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
            (*tail.cast::<crate::f2c_preagg_derived_ffi::derived_host_plan::CPartTailView>())
                .has_col_delta
        };
        if !has_cd {
            return Ok(ptr::null_mut());
        }
        let a = call_b(
            3,
            &[
                base,
                entry.cast_mut(),
                tail.cast_mut(),
                snap,
                inputs.cast_mut(),
                store.cast_mut(),
                (&raw const applied).cast_mut().cast(),
            ],
            &[
                part_gen,
                att_bloom,
                version,
                u64::from(ngranules),
                u64::from(g),
            ],
            &[4, 1],
        )?;
        Ok(a.p[7])
    })
}

pub(crate) unsafe fn sift_host_preagg_stamp_part(
    hdr: *const SiftDerivedListHdr,
    index: *mut c_void,
    where_str: *const c_char,
    e_stamp: *const SiftConnStamp,
    l_stamp: *const SiftConnStamp,
    out: *mut SiftDerivedListPart,
) {
    unsafe {
        let mut dlp = core::mem::zeroed::<SiftDerivedListPart>();
        dlp.source = index;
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
    index: *mut c_void,
    part: *const CPart,
    hdr: *const c_void,
    len: u64,
    rows: u64,
    dir: *const c_void,
) -> *mut CDv {
    pg_call_val(|| {
        let mut grow = unsafe { (*part).hdr.granule_rows };
        if grow < 1 || grow > PDL_GRANULE_ROWS {
            let gr = call_b(3, &[], &[], &[5, 4])?;
            grow = gr.u[0] as u32;
        }
        let a = call_b(
            3,
            &[hdr.cast_mut(), dir.cast_mut()],
            &[len, rows, u64::from(grow)],
            &[4, 2],
        )?;
        let dv = a.p[4].cast::<CDv>();
        let pgen = unsafe { (*part).hdr.part_gen };
        if dv.is_null() {
            let ca = call_a(
                2,
                &[
                    index,
                    c"The packed pre-aggregate has an invalid deletion vector: %s."
                        .as_ptr()
                        .cast_mut()
                        .cast(),
                    a.p[3],
                ],
                &[pgen],
                &[5],
            )?;
        }
        let mut dead = 0u64;
        let ndirty = unsafe { (*dv).ndirty };
        for i in 0..(ndirty as usize) {
            dead += unsafe { (*(*dv).gran.add(i)).ndead } as u64;
        }
        let ndead_total = unsafe { (*hdr.cast::<CPdlDvHeaderData>()).ndead_total };
        if dead != ndead_total {
            let ca = call_a(
                2,
                &[
                    index,
                    c"The packed pre-aggregate deletion vector has an inconsistent row count."
                        .as_ptr()
                        .cast_mut()
                        .cast(),
                ],
                &[pgen],
                &[4],
            )?;
        }
        Ok(dv)
    })
}

pub(crate) unsafe fn sift_host_preagg_serialize_dv(
    dv: *const CDv,
    len_out: *mut u32,
) -> *mut c_char {
    pg_call_val(|| {
        let a = call_b(3, &[dv.cast_mut().cast()], &[], &[4, 3])?;
        unsafe { *len_out = a.u[0] as u32 };
        Ok(a.p[1].cast())
    })
}

pub(crate) unsafe fn sift_host_preagg_serialize_packed_dv(
    slice: *const CDv,
    dir_off: *const c_void,
    ndead_out: *mut u64,
    len_out: *mut u64,
) -> *mut c_void {
    pg_call_val(|| {
        let mut dead = 0u64;
        if !slice.is_null() {
            for i in 0..(unsafe { (*slice).ndirty } as usize) {
                dead += unsafe { (*(*slice).gran.add(i)).ndead } as u64;
            }
        }
        unsafe { *ndead_out = dead };
        let a = call_b(
            3,
            &[slice.cast_mut().cast(), dir_off.cast_mut()],
            &[],
            &[4, 4],
        )?;
        unsafe { *len_out = a.u[0] };
        Ok(a.p[2])
    })
}

pub(crate) unsafe fn sift_host_preagg_cd_part_dv_deser(
    hdr: *const c_void,
    len: u64,
    src_gen: u64,
    src_dv_gen: u64,
    dir: *const sift_abi::ffi::CSiftGranuleDesc,
    ng: u32,
) -> *const CDv {
    pg_call_val(|| {
        if len < size_of::<CPdlDvHeaderData>() as u64 || len > u64::from(u32::MAX) {
            return Ok(ptr::null());
        }
        let dh = unsafe { &*hdr.cast::<CPdlDvHeaderData>() };
        if dh.ngranules != ng || dh.part_gen != src_gen || dh.dv_gen == 0 || dh.dv_gen > src_dv_gen {
            return Ok(ptr::null());
        }
        let h_dv_gen = dh.dv_gen;
        let rows = palloc_pg((ng.max(1) as usize) * size_of::<u16>(), false)?.cast::<u16>();
        for g in 0..(ng as usize) {
            unsafe { *rows.add(g) = (*dir.add(g)).nrows };
        }
        let a = call_b(
            3,
            &[hdr.cast_mut(), rows.cast()],
            &[len, src_gen, h_dv_gen],
            &[4, 5],
        )?;
        Ok(a.p[2].cast())
    })
}

pub(crate) unsafe fn sift_host_preagg_synopsis_allowed(index: *mut c_void) -> bool {
    pg_call_val(|| {
        let a = call_b(3, &[], &[], &[5, 2])?;
        Ok(a.u[0] != 0 && rel_am(index) == qa(1, ptr::null(), ptr::null(), 1) as u32)
    })
}

pub(crate) unsafe fn sift_host_preagg_kll_open(
    heap: *mut c_void,
    indexoid: u32,
    att: i16,
    base_out: *mut *mut c_void,
    index_out: *mut *mut c_void,
    binding_buf: *mut CDerivedBase,
    leaf_out: *mut c_int,
) -> bool {
    pg_call_val(|| {
        let baseoid = derived_base_oid_rs(heap, indexoid)?;
        if baseoid == 0 {
            return Ok(false);
        }
        let base = if baseoid == rel_oid(heap) {
            heap
        } else {
            let b = rel_open_op(7, baseoid, PDL_ACCESS_SHARE_LOCK, false)?;
            if b.is_null() {
                return Ok(false);
            }
            b
        };
        let index = rel_open_op(7, indexoid, PDL_ACCESS_SHARE_LOCK, false)?;
        let mut pred_nonnil = false;
        if !index.is_null() {
            let pr = call_a(5, &[index], &[], &[8])?;
            pred_nonnil = pr.u[0] != 0;
        }
        if index.is_null()
            || rel_indrelid(index) != rel_oid(heap)
            || (rel_indflags(index) & 1) == 0
            || derived_kind_rs(rel_am(index)) != PDL_AM_PREAGG
            || pred_nonnil
        {
            if !index.is_null() {
                rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK)?;
            }
            if base != heap {
                rel_close_op(3, base, PDL_ACCESS_SHARE_LOCK)?;
            }
            return Ok(false);
        }
        let bnd = derived_bound_rs(heap, index, base)?;
        unsafe { *binding_buf = bnd };
        let leaf = if bnd.rel.is_null() {
            -1
        } else {
            i32::from(unsafe { *bnd.leaf.add(att as usize) })
        };
        if bnd.rel.is_null() || leaf < 0 {
            rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK)?;
            if base != heap {
                rel_close_op(3, base, PDL_ACCESS_SHARE_LOCK)?;
            }
            return Ok(false);
        }
        unsafe {
            *base_out = base;
            *index_out = index;
            *leaf_out = leaf;
        }
        Ok(true)
    })
}

pub(crate) unsafe fn sift_host_preagg_kll_close(
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    ok: bool,
) {
    pg_call(|| {
        if ok {
            let st = call_b(3, &[index], &[], &[5, 0])?;
        }
        rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK)?;
        if base != heap {
            rel_close_op(3, base, PDL_ACCESS_SHARE_LOCK)?;
        }
        Ok(())
    });
}
