use crate::c::sift_host_check_interrupts;
use crate::f2::cube::abi::{
    EM_FENCE, EmKeyC, EmOutC, SIFT_EM_DM_WIDE_LEN, SIFT_ENT_MONTH_MAGIC, SIFT_SCOPE_MEAS_CAP,
    SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP, SIFT_SMETA_ENTITY_MONTH, SiftEmDayMasksC, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC, SiftScopeMetaC,
    SiftScopePoolBudgetC, SiftScopeSectionC, SiftScopeShapeC, StringInfoDataC, sift_f2a_bytes_read,
    sift_f2a_bytes_view, sift_f2a_em_default_pool_limit, sift_f2a_merge_job_em_metas,
    sift_f2a_phase_visit_em_read, sift_f2a_scope_meta_fit, sift_f2a_scope_stream_range,
    sift_f2a_scope_write, sift_f2a_scope_write_pad, sift_f2a_scpool_append,
    sift_f2a_scpool_attach_budget, sift_f2a_scpool_close, sift_f2a_scpool_init,
    sift_f2a_scpool_stream_and_close, sift_f2a_write_len,
};
use crate::f2::cube::cube::{
    sift_rs_f2a_scube_merge, sift_scope_shape_compatible, sift_scube_free,
};
use crate::f2::cube::cubewire::{
    scube_fold_bytes_into, sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_read_leaf_nn,
    sift_rs_f2a_scube_write,
};
use crate::f2::cube::dirty::mm_zero;
use crate::f2::cube::ent_month_day::{
    em_dm_wire_len_inner, sift_em_dm_decode, sift_em_dm_merge, sift_rs_f2a_em_dm_encode,
};
use crate::f2::cube::ent_month_part::em_key_cmp;
use crate::f2::cube::extrema::{mm_and, mm_any, mm_eq, mm_or, mm_set, mm_test};
use crate::f2::cube::{palloc, pfree};
use crate::host::sift_host_current_mcxt;
use core::cell::RefCell;
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::sec_hdr_cache::{SecHdrCache, SecHdrKey};

#[derive(Clone, Copy, Default)]
struct EmCurHint {
    sec_p: usize,
    sec_arg: usize,
    sec_off: u64,
    sec_len: u64,
    entries_off: u64,
    nentries: u32,
    last_eid: i64,
    last_at: u32,
}

sift_pg_base::pg_backend_local! {
    static EM_HDR_CACHE: RefCell<SecHdrCache<SiftScopeEntityMonthHeaderC>> =
        const { RefCell::new(SecHdrCache::new()) };
    static EM_CUR_HINT: RefCell<EmCurHint> = const { RefCell::new(EmCurHint {
        sec_p: 0,
        sec_arg: 0,
        sec_off: 0,
        sec_len: 0,
        entries_off: 0,
        nentries: 0,
        last_eid: 0,
        last_at: 0,
    }) };
    static EM_CUBE_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
pub mod cursor;
pub(crate) mod merge_sec;
pub use cursor::{
    sift_rs_f2a_scope_entity_month_cube, sift_rs_f2a_scope_entity_month_presence,
    sift_rs_f2a_scope_entity_months,
};
pub(crate) use merge_sec::{
    sift_rs_f2a_em_merge_filtered, sift_rs_f2a_em_merge_filtered_parts,
    sift_rs_f2a_em_merge_range_budget, sift_rs_f2a_em_merge_sections, sift_rs_f2a_em_split,
    sift_rs_f2a_em_stitch,
};
const EM_SEC_BATCH: usize = 64;
#[inline]
fn mm_clear(m: &mut SiftMeasMaskC, bit: u32) {
    m.w[(bit / 64) as usize] &= !(1u64 << (bit % 64));
}
use crate::f2::cube::emit::bytes_fit;
pub unsafe fn sift_rs_f2a_em_out_init_budget(
    eo: *mut EmOutC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    mut pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if pool_limit == 0 {
            pool_limit = sift_f2a_em_default_pool_limit();
        }
        let eor = {
            *eo = sift_pg_base::zero::FromZeros::new_zeroed();
            &mut *eo
        };
        eor.out = out;
        eor.base = sift_f2a_write_len(out);
        let mcxt = sift_host_current_mcxt();
        sift_f2a_scpool_init(eor.entries_pool.as_mut_ptr().cast(), mcxt, pool_limit)?;
        let st = sift_f2a_scpool_init(eor.fences_pool.as_mut_ptr().cast(), mcxt, pool_limit);
        if !st.is_ok() {
            let _ = sift_f2a_scpool_close(eor.entries_pool.as_mut_ptr().cast(), false);
            return st;
        }
        if !budget.is_null() {
            sift_f2a_scpool_attach_budget(eor.entries_pool.as_mut_ptr().cast(), budget.cast());
            sift_f2a_scpool_attach_budget(eor.fences_pool.as_mut_ptr().cast(), budget.cast());
        }
        eor.pools_open = true;
        let buf = palloc(1024, false).cast::<c_char>();
        sift_pg_base::guard::write_opt(buf, 0);
        eor.scratch = StringInfoDataC {
            data: buf,
            len: 0,
            maxlen: 1024,
            cursor: 0,
        };
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_em_out_init(
    eo: *mut EmOutC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2a_em_out_init_budget(eo, out, 0, ptr::null_mut()) }
}
pub unsafe fn sift_rs_f2a_em_out_free(eo: *mut EmOutC) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let eor = &mut *eo;
        pfree(eor.scratch.data);
        pfree(eor.part_ids);
        eor.scratch = StringInfoDataC::default();
        eor.part_ids = ptr::null_mut();
        eor.npart_ids = 0;
        eor.cap_part_ids = 0;
        eor.pad0 = 0;
        if eor.pools_open {
            eor.pools_open = false;
            let st1 = crate::status_of(
                err,
                sift_f2a_scpool_close(eor.entries_pool.as_mut_ptr().cast(), false),
            );
            let mut eb2 = SiftErrBuf::default();
            let st2 = crate::status_of(
                if st1.is_ok() { err } else { &mut eb2 },
                sift_f2a_scpool_close(eor.fences_pool.as_mut_ptr().cast(), false),
            );
            crate::try_status!(st1);
            return st2;
        }
        SiftStatus::Ok
    })
}
fn em_out_part_slot(eo: &mut EmOutC, part_id: u64) -> u32 {
    unsafe {
        if part_id == 0 {
            return 0;
        }
        let cached = eo.pad0;
        if cached > 0
            && cached <= eo.npart_ids
            && *eo.part_ids.add((cached - 1) as usize) == part_id
        {
            return cached;
        }
        for i in 0..eo.npart_ids {
            if *eo.part_ids.add(i as usize) == part_id {
                let slot = i + 1;
                eo.pad0 = slot;
                return slot;
            }
        }
        crate::f2::cube::pg_vec_push(
            &mut eo.part_ids,
            &mut eo.npart_ids,
            &mut eo.cap_part_ids,
            16,
            part_id,
        );
        eo.pad0 = eo.npart_ids;
        eo.npart_ids
    }
}
pub unsafe fn sift_rs_f2a_em_out_push(
    eo: *mut EmOutC,
    k: *const EmKeyC,
    cube_off: u64,
    cube_len: u32,
    day_mask_len: u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (eor, kr) = (&mut *eo, &*k);
        let part_slot = em_out_part_slot(eor, kr.part_id);
        let e = SiftScopeEntityMonthEntryC {
            entity_id: kr.entity_id,
            month_id: kr.month_id,
            cube_len,
            cube_off,
            is_excl: kr.is_excl,
            day_mask_len,
            pad: [0; 2],
            part_slot,
        };
        if (eor.n % EM_FENCE) == 0 {
            sift_f2a_scpool_append(
                eor.fences_pool.as_mut_ptr().cast(),
                ptr::from_ref(&kr.entity_id).cast(),
                size_of::<i64>() as u64,
            )?;
            eor.nfences += 1;
        }
        sift_f2a_scpool_append(
            eor.entries_pool.as_mut_ptr().cast(),
            ptr::from_ref(&e).cast(),
            size_of::<SiftScopeEntityMonthEntryC>() as u64,
        )?;
        eor.n += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_em_out_emit_cube(
    eo: *mut EmOutC,
    k: &EmKeyC,
    cube: *const SiftScopeCubeAccC,
    dm: *const SiftEmDayMasksC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (eor, cr) = (&mut *eo, &*cube);
        let off = sift_f2a_write_len(eor.out) - eor.base;
        eor.scratch.len = 0;
        eor.scratch.cursor = 0;
        if !eor.scratch.data.is_null() {
            *eor.scratch.data = 0;
        }
        sift_rs_f2a_scube_write(ptr::from_mut(&mut eor.scratch).cast(), cube)?;
        let clen = eor.scratch.len as u32;
        let mut dmlen = 0u8;
        if !dm.is_null() {
            sift_rs_f2a_em_dm_encode(
                dm,
                u32::from(cr.shape.nmeas),
                ptr::from_mut(&mut eor.scratch).cast(),
                &mut dmlen,
            )?;
        }
        sift_f2a_scope_write(eor.out, eor.scratch.data.cast(), eor.scratch.len as u64)?;
        sift_rs_f2a_em_out_push(eo, k, off, clen, dmlen)
    }
}
pub unsafe fn sift_rs_f2a_em_out_finish(eo: *mut EmOutC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let eor = &mut *eo;
        sift_f2a_scope_write_pad(eor.out)?;
        let stream_and_close = |pool: *mut c_void| -> Result<u64, sift_host::SiftError> {
            let off = sift_f2a_write_len(eor.out) - eor.base;
            sift_f2a_scpool_stream_and_close(eor.out, pool)?;
            Ok(off)
        };
        let fences_off = stream_and_close(eor.fences_pool.as_mut_ptr().cast())?;
        let entries_off = stream_and_close(eor.entries_pool.as_mut_ptr().cast())?;
        eor.pools_open = false;
        if eor.npart_ids > 0 {
            sift_f2a_scope_write(
                eor.out,
                eor.part_ids.cast(),
                u64::from(eor.npart_ids) * (size_of::<u64>() as u64),
            )?;
        }
        let hdr = SiftScopeEntityMonthHeaderC {
            magic: SIFT_ENT_MONTH_MAGIC,
            nentries: eor.n,
            nfences: eor.nfences,
            npart_ids: eor.npart_ids,
            fences_off,
            entries_off,
            cubes_off: 0,
        };
        crate::f2::cube::write_pod_st(eor.out, &hdr)
    }
}
pub unsafe fn sift_rs_f2a_em_open_sec_hdr(
    sec: *const SiftScopeSectionC,
    hdr: *mut SiftScopeEntityMonthHeaderC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (sr, hr) = unsafe {
        *ok_out = false;
        (&*sec, &mut *hdr)
    };
    let hsz = size_of::<SiftScopeEntityMonthHeaderC>() as u64;
    if sr.len < hsz {
        return Ok(());
    }
    let cache_key = if sr.p.is_null() && sr.off > 0 {
        let key = SecHdrKey::new(
            sr.p.addr(),
            sr.arg.addr(),
            sr.off,
            sr.len,
            0,
            sr.read.addr() as u64,
        );
        if let Some(hit) =
            EM_HDR_CACHE.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.get(key)))
        {
            *hr = hit;
            *ok_out = true;
            return Ok(());
        }
        Some(key)
    } else {
        None
    };
    let body_end = sr.len - hsz;
    unsafe { sift_f2a_bytes_read(sec, body_end, hsz, hdr.cast()) }?;
    let ent_bytes = u64::from(hr.nentries) * (size_of::<SiftScopeEntityMonthEntryC>() as u64);
    let ok = hr.magic == SIFT_ENT_MONTH_MAGIC
        && hr.nfences == hr.nentries.div_ceil(EM_FENCE)
        && hr.cubes_off <= body_end
        && hr.fences_off <= body_end
        && hr.entries_off <= body_end
        && u64::from(hr.nfences) * (size_of::<i64>() as u64) <= body_end - hr.fences_off
        && ent_bytes <= body_end - hr.entries_off
        && u64::from(hr.npart_ids) * (size_of::<u64>() as u64)
            <= body_end - hr.entries_off - ent_bytes;
    if ok && let Some(key) = cache_key {
        let val = *hr;
        EM_HDR_CACHE.with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                g.insert(key, val);
            }
        });
    }
    *ok_out = ok;
    Ok(())
}
pub unsafe fn sift_rs_f2a_em_has_parts(
    sec: *const SiftScopeSectionC,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut hdr, mut ok) = (SiftScopeEntityMonthHeaderC::default(), false);
        sift_rs_f2a_em_open_sec_hdr(sec, &mut hdr, &mut ok)?;
        *has_out = ok && hdr.npart_ids > 0;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_em_has_unowned(
    sec: *const SiftScopeSectionC,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *has_out = false;
        let mut hdr = SiftScopeEntityMonthHeaderC::default();
        let mut ok = false;
        let st = sift_rs_f2a_em_open_sec_hdr(sec, &mut hdr, &mut ok);
        if !st.is_ok() || !ok || hdr.npart_ids == 0 {
            return st;
        }
        let mut buf = [SiftScopeEntityMonthEntryC::default(); 64];
        let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
        for pos in 0..hdr.nentries {
            let off = (pos as usize) % buf.len();
            if off == 0 {
                let take = (buf.len() as u32).min(hdr.nentries - pos);
                sift_f2a_bytes_read(
                    sec,
                    hdr.entries_off + u64::from(pos) * esz,
                    u64::from(take) * esz,
                    buf.as_mut_ptr().cast(),
                )?;
            }
            if buf[off].part_slot == 0 {
                *has_out = true;
                return Ok(());
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_em_nentries(
    sec: *const SiftScopeSectionC,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut hdr, mut ok) = (SiftScopeEntityMonthHeaderC::default(), false);
        sift_rs_f2a_em_open_sec_hdr(sec, &mut hdr, &mut ok)?;
        *n_out = if ok { hdr.nentries } else { 0 };
        Ok(())
    }
}
#[inline]
unsafe fn read_em_entry_fast(
    sec: *const SiftScopeSectionC,
    entries_off: u64,
    idx: u32,
    out: &mut SiftScopeEntityMonthEntryC,
) -> Result<(), sift_host::SiftError> {
    let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    let off = entries_off + u64::from(idx) * esz;
    unsafe {
        let sr = &*sec;
        if !sr.p.is_null() && off <= sr.len && esz <= sr.len - off {
            sift_pg_base::guard::copy_opt(
                sr.p.add(off as usize).cast::<u8>(),
                ptr::from_mut(out).cast::<u8>(),
                esz as usize,
            );
            return Ok(());
        }
        sift_f2a_bytes_read(sec, off, esz, ptr::from_mut(out).cast())
    }
}

pub unsafe fn sift_rs_f2a_em_find_entity(
    sec: *const SiftScopeSectionC,
    hdr: &SiftScopeEntityMonthHeaderC,
    entity_id: i64,
    pos_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hr = {
            *pos_out = 0;
            hdr
        };
        if hr.nentries == 0 {
            return Ok(());
        }
        let sr = &*sec;
        let hint_pos = EM_CUR_HINT.with(|c| {
            c.try_borrow().ok().and_then(|h| {
                if h.nentries == hr.nentries
                    && h.entries_off == hr.entries_off
                    && h.sec_p == sr.p.addr()
                    && h.sec_arg == sr.arg.addr()
                    && h.sec_off == sr.off
                    && h.sec_len == sr.len
                    && entity_id >= h.last_eid
                    && h.last_at <= hr.nentries
                {
                    Some((h.last_eid, h.last_at))
                } else {
                    None
                }
            })
        });
        if let Some((last_eid, mut at)) = hint_pos {
            if entity_id == last_eid {
                *pos_out = at;
                return Ok(());
            }
            let mut e = SiftScopeEntityMonthEntryC::default();
            let mut found = false;
            for _ in 0..16 {
                if at >= hr.nentries {
                    found = true;
                    break;
                }
                read_em_entry_fast(sec, hr.entries_off, at, &mut e)?;
                if e.entity_id >= entity_id {
                    found = true;
                    break;
                }
                at += 1;
            }
            if found {
                *pos_out = at;
                EM_CUR_HINT.with(|c| {
                    if let Ok(mut h) = c.try_borrow_mut() {
                        h.last_eid = entity_id;
                        h.last_at = at;
                    }
                });
                return Ok(());
            }
        }
        let lo = crate::cube::common::lower_bound_u32(hr.nfences, |mid| {
            let foff = hr.fences_off + u64::from(mid) * 8;
            let fv = if !sr.p.is_null() && foff <= sr.len && 8 <= sr.len - foff {
                let s = sift_pg_base::guard::opt_slice(sr.p.add(foff as usize).cast::<u8>(), 8);
                i64::from_ne_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
            } else {
                let mut v = 0i64;
                sift_f2a_bytes_read(sec, foff, 8, ptr::from_mut(&mut v).cast())?;
                v
            };
            Ok(fv < entity_id)
        })?;
        let f = lo.saturating_sub(1);
        let start = f * EM_FENCE;
        let hi = hr.nentries.min(start + EM_FENCE);
        let pos = sift_host::sort::try_partition_point_usize(start as usize, hi as usize, |mid| {
            let mut e = SiftScopeEntityMonthEntryC::default();
            read_em_entry_fast(sec, hr.entries_off, mid as u32, &mut e)?;
            Ok(e.entity_id < entity_id)
        })? as u32;
        *pos_out = pos;
        EM_CUR_HINT.with(|c| {
            if let Ok(mut h) = c.try_borrow_mut() {
                *h = EmCurHint {
                    sec_p: sr.p.addr(),
                    sec_arg: sr.arg.addr(),
                    sec_off: sr.off,
                    sec_len: sr.len,
                    entries_off: hr.entries_off,
                    nentries: hr.nentries,
                    last_eid: entity_id,
                    last_at: pos,
                };
            }
        });
        Ok(())
    }
}
/// `EmLeafC` does not track second-extrema (`min2_pack`/`max2_pack`), so clear
/// any leaf top2 synthesized when `scube_merge` combines single-value partial
/// cubes; otherwise parallel/spilled builds diverge from in-memory serial builds.
#[inline]
pub(crate) unsafe fn em_clear_leaf_top2(acc: *mut SiftScopeCubeAccC) {
    unsafe {
        if acc.is_null() || (*acc).leaf.is_null() {
            return;
        }
        for m in 0..usize::from((*acc).shape.nmeas) {
            let l = &mut *(*acc).leaf.add(m);
            l.min2_pack = 0;
            l.max2_pack = 0;
        }
    }
}
unsafe fn em_merge_cube(
    acc: *mut SiftScopeCubeAccC,
    c: *mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let compat = sift_scope_shape_compatible(&(*acc).shape, &(*c).shape);
        if !compat {
            sift_scube_free(c);
            return Err(crate::err_of(
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: the cubes of an entity and month differ in shape",
            ));
        }
        let st = sift_rs_f2a_scube_merge(acc, c, ptr::null());
        if st.is_ok() {
            em_clear_leaf_top2(acc);
        }
        sift_scube_free(c);
        st
    }
}
