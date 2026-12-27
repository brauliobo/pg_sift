//! Live Rust C-ABI cutover for `src/agg/group/rows.c` (diversion, staging, freeze).

use crate::group::abi::{CAggSet, CSiftAggGroup};
use core::ffi::c_void;
use core::ptr;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::hash::fmix64;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use crate::abi::vec::{sift_host_alloc_huge, write_err_buf};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_write,
};
use crate::spill::group_ops::{group_states_spill, sift_rs_group_spill_all};
use crate::spill::rows_abi::*;

unsafe fn rows_of(
    g: *mut CSiftAggGroup,
    out_rs: *mut *mut AggRows,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let existing: *mut AggRows = (*g).rows.cast();
        if !existing.is_null() {
            *out_rs = existing;
            return Ok(());
        }
        let nsets = (*g).nsets;
        if nsets > u16::MAX as i32 {
            let msg = format!("agg group rows: {nsets} grouping sets exceeds uint16");
            return Err(sift_host::SiftError::Invariant { msg });
        }
        let spec = (*g).spec;
        let nkeys = (*spec).nkeys;
        let nvec = sift_r3_rw_spec_nvec(spec.cast());
        let nslots = nkeys + nvec;
        let mut rs_void: *mut c_void = ptr::null_mut();
        let mut cx: *mut c_void = ptr::null_mut();
        let mut slot_p: *mut c_void = ptr::null_mut();
        let mut input_p: *mut c_void = ptr::null_mut();
        let mut keyvec_p: *mut c_void = ptr::null_mut();
        let mut argvec_p: *mut c_void = ptr::null_mut();
        crate::leaf::spill_stream::sift_r3_rw_alloc_rows(
            g.cast(),
            core::mem::size_of::<AggRows>(),
            nslots,
            nkeys,
            nvec,
            core::mem::size_of::<RowSlot>(),
            core::mem::size_of::<RowInput>(),
            VEC_BYTES,
            &mut rs_void,
            &mut cx,
            &mut slot_p,
            &mut input_p,
            &mut keyvec_p,
            &mut argvec_p,
        )?;
        let rs = rs_void.cast::<AggRows>();
        (*g).rows = rs.cast();
        (*rs).cx = cx;
        let budget = (*g).budget;
        let stage_bytes = (budget / (4 * ROW_PARTS as u64)).clamp(ROW_STAGE_MIN, ROW_STAGE) as u32;
        (*rs).stage_bytes = stage_bytes;
        (*rs).nparts = if budget == u64::MAX {
            ROW_PARTS as u32
        } else {
            let denom = stage_bytes as u64 + (BLCKSZ as u64);
            let raw = ((budget / 2) / denom).min(ROW_PARTS as u64).max(2) as u32;
            prevpower2_32(raw)
        };
        (*rs).nslots = nslots;
        (*rs).slot = slot_p.cast();
        (*rs).input = input_p.cast();
        (*rs).keyvec = keyvec_p.cast();
        (*rs).argvec = argvec_p.cast();
        crate::leaf::spill_stream::sift_r3_rw_hbytes_init(cx, (&raw mut (*rs).rec).cast())?;
        crate::leaf::spill_stream::sift_r3_rw_hbytes_init(cx, (&raw mut (*rs).in_buf).cast())?;
        for i in 0..nslots {
            let sl = &mut *(*rs).slot.add(i as usize);
            let mut data_p: *mut u8 = ptr::null_mut();
            crate::leaf::spill_stream::sift_r3_rw_init_slot(
                cx,
                VEC_BYTES,
                (&raw mut sl.bytes).cast(),
                &mut data_p,
            )?;
            sl.data = data_p;
        }
        *out_rs = rs;
        Ok(())
    }
}

unsafe fn put_bytes(b: *mut SiftHugeBytes, bytes: &[u8], err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_sp_hbytes_put(b.cast(), bytes.as_ptr().cast(), bytes.len(), err) }
}

unsafe fn put_slot(
    b: *mut SiftHugeBytes,
    v: *const SiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: b and v are valid pointers.
    unsafe {
        let vv = &*v;
        let valid = vec_is_valid(v, r);
        let tag = (if vv.vtype == (SVEC_DICT32 as i32) {
            SVEC_STRVIEW as i32
        } else {
            vv.vtype
        } + 1) as u8;
        let flags =
            (if valid { ROW_VALID } else { 0 }) | (if vec_nan_at(v, r) { ROW_NAN } else { 0 });
        let header = (tag << ROW_TAG_SHIFT) | flags;
        crate::try_status!(put_bytes(b, &header.to_ne_bytes(), err));
        crate::try_status!(put_bytes(b, &vv.scale.to_ne_bytes(), err));
        if vv.vtype == (SVEC_DATUM as i32) {
            crate::try_status!(put_bytes(b, &vv.typid.to_ne_bytes(), err));
            crate::try_status!(put_bytes(b, &vv.typlen.to_ne_bytes(), err));
            crate::try_status!(put_bytes(b, &u8::from(vv.typbyval).to_ne_bytes(), err));
        }
        if !valid {
            return SiftStatus::Ok;
        }
        if type_is_string(vv.vtype) {
            let (p, len) = string_of(v, r);
            crate::try_status!(put_bytes(b, &len.to_ne_bytes(), err));
            return sift_r3_sp_hbytes_put(b.cast(), p.cast(), len as usize, err);
        }
        if vv.vtype == (SVEC_DATUM as i32) {
            let d = *vv.data.cast::<usize>().add(r as usize);
            if vv.typbyval {
                let len = core::mem::size_of::<usize>() as u32;
                crate::try_status!(put_bytes(b, &len.to_ne_bytes(), err));
                return sift_r3_sp_hbytes_put(b.cast(), (&raw const d).cast(), len as usize, err);
            }
            return sift_r3_rw_put_datum_byref(b.cast(), d, vv.typlen, err);
        }
        let csz = vec_cell_size(vv.vtype);
        sift_r3_sp_hbytes_put(
            b.cast(),
            vv.data.cast::<u8>().add(r as usize * csz).cast(),
            csz,
            err,
        )
    }
}

#[inline]
fn part_of(hash: u64, level: u32, nparts: u32) -> usize {
    ((fmix64(hash.wrapping_add((level as u64).wrapping_mul(SIFT_FIB64))) >> 32) as u32
        & (nparts - 1)) as usize
}

pub unsafe fn stage_flush(rs: *mut AggRows, part: usize, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: rs is valid and part < ROW_PARTS.
    unsafe {
        let used = (*rs).used[part];
        if used == 0 {
            return SiftStatus::Ok;
        }
        crate::try_status!(sift_host_buffile_write(
            (*rs).out[part].file.cast(),
            (*rs).stage[part],
            used as usize,
            err,
        ));
        (*rs).used[part] = 0;
        SiftStatus::Ok
    }
}

unsafe fn row_write(
    rs: *mut AggRows,
    part: usize,
    rec: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: rs is valid and part < ROW_PARTS.
    unsafe {
        if (*rs).out[part].file.is_null() {
            let old = crate::shared::externs::sift_cpg_mcxt_switch((*rs).cx.cast());
            let mut f: *mut HostBufFile = ptr::null_mut();
            let st = sift_host_buffile_create_temp(false, &mut f, err);
            let stg = if st == SiftStatus::Ok {
                sift_host_alloc_huge((*rs).cx.cast(), (*rs).stage_bytes as usize, 0, false, err)
                    .cast::<u8>()
            } else {
                ptr::null_mut()
            };
            crate::shared::externs::sift_cpg_mcxt_switch(old);
            if st != SiftStatus::Ok {
                return st;
            }
            if stg.is_null() {
                sift_host_buffile_close(f);
                return SiftStatus::ErrOom;
            }
            (*rs).out[part].file = f.cast();
            (*rs).stage[part] = stg;
        }
        if (*rs).used[part] as u64 + len as u64 > (*rs).stage_bytes as u64 {
            crate::try_status!(stage_flush(rs, part, err));
        }
        if len > (*rs).stage_bytes {
            crate::try_status!(sift_host_buffile_write(
                (*rs).out[part].file.cast(),
                rec,
                len as usize,
                err
            ));
        } else {
            ptr::copy_nonoverlapping(
                rec,
                (*rs).stage[part].add((*rs).used[part] as usize),
                len as usize,
            );
            (*rs).used[part] += len;
        }
        (*rs).out[part].rows += 1;
        SiftStatus::Ok
    }
}

unsafe fn put_row(
    g: *mut CSiftAggGroup,
    rs: *mut AggRows,
    set: *mut CAggSet,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    hash: u64,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let set_base = (*g).set;
        let s = set.offset_from(set_base) as u16;
        let part = part_of(hash, (*rs).level, (*rs).nparts);
        let rec = &raw mut (*rs).rec;
        (*rec).len = 0;
        crate::try_status!(put_bytes(rec, &0u32.to_ne_bytes(), err));
        crate::try_status!(put_bytes(rec, &s.to_ne_bytes(), err));
        crate::try_status!(put_bytes(rec, &hash.to_ne_bytes(), err));
        let spec = (*g).spec;
        let nkeys = (*spec).nkeys;
        for i in 0..(*rs).nslots {
            let v = if i < nkeys {
                *keyvec.add(i as usize)
            } else {
                *argvec.add((i - nkeys) as usize)
            };
            crate::try_status!(if v.is_null() {
                put_bytes(rec, &0u8.to_ne_bytes(), err)
            } else {
                put_slot(rec, v.cast(), r, err)
            });
        }
        if (*rec).len > u32::MAX as usize {
            let msg = format!("a spilled row of {} bytes is over 4 GB", (*rec).len);
            write_err_buf(
                err,
                SiftStatus::ErrLimit,
                &msg,
                None,
                Some("Use shorter or fewer key and value columns."),
            );
            return SiftStatus::ErrLimit;
        }
        let len = (*rec).len as u32;
        ptr::copy_nonoverlapping((&raw const len).cast::<u8>(), (*rec).buf, 4);
        crate::try_status!(row_write(rs, part, (*rec).buf, len, err));
        (*rs).puts += 1;
        (*rs).bytes += len as u64;
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `puts`, `bytes` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_group_rows_stats(g: *const c_void, puts: *mut u64, bytes: *mut u64) {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let rs: *const AggRows = (*g).rows.cast();
        if !rs.is_null() {
            *puts += (*rs).puts;
            *bytes += (*rs).bytes;
        }
    }
}

unsafe fn rows_key_hash(
    g: *mut CSiftAggGroup,
    set: *const CAggSet,
    keyvec: *const *const c_void,
    r: u16,
) -> u64 {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut nulls: u64 = 0;
        let nk = (*set).nk;
        let kidx = (*set).kidx.as_ptr();
        let gkeys = (*g).gkeys;
        for i in 0..nk {
            let k = *kidx.add(i as usize);
            let v = (*keyvec.add(k as usize)).cast::<SiftVec>();
            let is_gkey_nan = !gkeys.is_null() && sift_agg_genkeys_is(gkeys, k) && vec_nan_at(v, r);
            if !vec_is_valid(v, r) && !is_gkey_nan {
                nulls |= 1u64 << i;
            }
        }
        let mut hash = aggk_hash1(nulls);
        for i in 0..nk {
            let k = *kidx.add(i as usize);
            if ((nulls >> i) & 1) != 0 {
                continue;
            }
            let v = (*keyvec.add(k as usize)).cast::<SiftVec>();
            let kh = if !gkeys.is_null() && sift_agg_genkeys_is(gkeys, k) {
                u64::from(sift_agg_genkeys_vec_hash(gkeys, k, v.cast(), r))
            } else if (*v).vtype == (SVEC_STRVIEW as i32) || (*v).vtype == (SVEC_DICT32 as i32) {
                let (p, len) = string_of(v, r);
                sift_aggk_hash_bytes(p.cast(), len)
            } else {
                aggk_hash1(vec_int(v, r) as u64)
            };
            hash = aggk_hash1(hash ^ kh);
        }
        hash
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_split(
    g: *mut c_void,
    set: *mut c_void,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    hash: *const u64,
    n: u16,
    out_kept: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut kept: u16 = 0;
        let slots = (*g).slots.as_mut_ptr();
        let sel = (*g).sel.as_mut_ptr();
        let gkeys = (*g).gkeys;
        let rs: *mut AggRows = (*g).rows.cast();
        for k in 0..n as usize {
            if (*slots.add(k)).is_null() {
                let prep: *mut c_void = (*g).row_prepare.cast_mut();
                if !prep.is_null() {
                    let arg = (*g).row_prepare_arg;
                    (*g).row_prepare = ptr::null_mut();
                    crate::try_status!(sift_r3_rw_row_prepare(prep, arg, err));
                }
                let row_idx = *sel.add(k);
                let h = if !gkeys.is_null() || hash.is_null() {
                    rows_key_hash(g, set.cast(), keyvec, row_idx)
                } else {
                    *hash.add(k)
                };
                crate::try_status!(put_row(g, rs, set.cast(), keyvec, argvec, h, row_idx, err));
            } else {
                *sel.add(kept as usize) = *sel.add(k);
                *slots.add(kept as usize) = *slots.add(k);
                kept += 1;
            }
        }
        *out_kept = kept;
        SiftStatus::Ok
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_can_freeze(g: *const c_void) -> bool {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets = (*g).nsets;
        for s in 0..nsets {
            if (*set_at(g, s).cast::<CAggSet>()).nk > 0 {
                return true;
            }
        }
        false
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_rows_cheaper(g: *const c_void) -> bool {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let set0 = set_at(g, 0);
        let mut slots = (*g).r#gen.is_null()
            && (*g).gkeys.is_null()
            && !((*g).may_overflow && group_states_spill(g.cast()))
            && (*g).ndist == 0
            && !(*g).spilled
            && (*g).fold < 0
            && (*set0.cast::<CAggSet>()).tlht.is_null();
        let mut row_order = false;
        let spec = (*g).spec;
        let naggs = (*spec).naggs;
        let aggs = (*spec).agg;
        for j in 0..naggs {
            if !slots {
                break;
            }
            let call = aggs.add(j as usize);
            let kind: i32 = (*call).kind as i32;
            let is_text_mm = (kind == (SAGG_MIN as i32) || kind == (SAGG_MAX as i32))
                && sift_r3_sp_agg_class((*call).arg.typid) == (SAGG_C_TEXT as i32);
            slots = !is_text_mm;
            row_order |= sift_r3_rw_acc_op(call.cast()) == AGGA_SUM_F64_ROW;
        }
        let rows_only = (*spec).ext.is_null()
            && sift_r3_rw_gpu_mode() == SIFT_GPU_OFF
            && (row_order || sift_par_pool_threads() < 2);
        slots && !(*g).merge_cells && rows_only && group_can_freeze(g.cast())
    }
}

pub(crate) unsafe fn native_group_freeze(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        crate::leaf::grp_compact::group_sets_unfold_rs(g)?;
        let mut rs: *mut AggRows = ptr::null_mut();
        rows_of(g, &mut rs)?;
        let nsets = (*g).nsets;
        for s in 0..nsets {
            let set = set_at_mut(g, s);
            if (*set).nk > 0 {
                crate::leaf::grp_compact::native_group_compact_flush(g, set, false)?;
                (*set).frozen = true;
                let ht = &raw mut (*set).ht;
                let cnt = (*ht).count;
                (*ht).lock_at = cnt.max(1);
            }
        }
        (*rs).frozen_text_cap = (*g).tx.cap;
        (*g).frozen = true;
        Ok(())
    }
}

pub unsafe fn rows_unlock(g: *mut CSiftAggGroup) {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets = (*g).nsets;
        for s in 0..nsets {
            let set = set_at_mut(g, s);
            (*set).frozen = false;
            let ht = &raw mut (*set).ht;
            (*ht).lock_at = 0;
        }
        (*g).frozen = false;
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_spill_if_grown(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let rs: *const AggRows = (*g).rows.cast();
        let tx_cap = (*g).tx.cap;
        if (*g).own_recs && tx_cap > (*rs).frozen_text_cap {
            rows_unlock(g);
            return sift_rs_group_spill_all(g.cast(), err);
        }
        SiftStatus::Ok
    }
}
