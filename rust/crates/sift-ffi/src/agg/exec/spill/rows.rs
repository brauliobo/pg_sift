//! Live Rust C-ABI cutover for `src/agg/group/rows.c` (diversion, staging, freeze).

use core::ffi::c_void;
use core::ptr;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::hash::fmix64;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::{sift_host_alloc_huge, write_err_buf};
use crate::agg::exec::spill::group_ops::{group_states_spill, sift_rs_group_spill_all};
use crate::agg::exec::spill::rows_abi::*;
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_write,
};

unsafe fn rows_of(g: *mut c_void, out_rs: *mut *mut AggRows, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let existing: *mut AggRows = rd(g, G_ROWS);
        if !existing.is_null() {
            *out_rs = existing;
            return SiftStatus::Ok;
        }
        let nsets: i32 = rd(g, G_NSETS);
        if nsets > u16::MAX as i32 {
            let msg = format!("agg group rows: {nsets} grouping sets exceeds uint16");
            write_err_buf(err, SiftStatus::ErrInvariant, &msg, None, None);
            return SiftStatus::ErrInvariant;
        }
        let spec: *const c_void = rd(g, G_SPEC);
        let nkeys: i32 = rd(spec, SPEC_NKEYS);
        let nvec = sift_r3_rw_spec_nvec(spec);
        let nslots = nkeys + nvec;
        let mut rs_void: *mut c_void = ptr::null_mut();
        let mut cx: *mut c_void = ptr::null_mut();
        let mut slot_p: *mut c_void = ptr::null_mut();
        let mut input_p: *mut c_void = ptr::null_mut();
        let mut keyvec_p: *mut c_void = ptr::null_mut();
        let mut argvec_p: *mut c_void = ptr::null_mut();
        let st = sift_r3_rw_alloc_rows(
            g,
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
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let rs = rs_void.cast::<AggRows>();
        wr(g, G_ROWS, rs);
        (*rs).cx = cx;
        let budget: u64 = rd(g, G_BUDGET);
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
        let st = sift_r3_rw_hbytes_init(cx, (&raw mut (*rs).rec).cast(), err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_r3_rw_hbytes_init(cx, (&raw mut (*rs).in_buf).cast(), err);
        if st != SiftStatus::Ok {
            return st;
        }
        for i in 0..nslots {
            let sl = &mut *(*rs).slot.add(i as usize);
            let mut data_p: *mut u8 = ptr::null_mut();
            let st =
                sift_r3_rw_init_slot(cx, VEC_BYTES, (&raw mut sl.bytes).cast(), &mut data_p, err);
            if st != SiftStatus::Ok {
                return st;
            }
            sl.data = data_p;
        }
        *out_rs = rs;
        SiftStatus::Ok
    }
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
        let st = sift_r3_sp_hbytes_put(b.cast(), (&raw const header).cast(), 1, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_r3_sp_hbytes_put(b.cast(), (&raw const vv.scale).cast(), 2, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if vv.vtype == (SVEC_DATUM as i32) {
            let st = sift_r3_sp_hbytes_put(b.cast(), (&raw const vv.typid).cast(), 4, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let st = sift_r3_sp_hbytes_put(b.cast(), (&raw const vv.typlen).cast(), 2, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let st = sift_r3_sp_hbytes_put(b.cast(), (&raw const vv.typbyval).cast(), 1, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if !valid {
            return SiftStatus::Ok;
        }
        if type_is_string(vv.vtype) {
            let (p, len) = string_of(v, r);
            let st = sift_r3_sp_hbytes_put(b.cast(), (&raw const len).cast(), 4, err);
            if st != SiftStatus::Ok {
                return st;
            }
            return sift_r3_sp_hbytes_put(b.cast(), p.cast(), len as usize, err);
        }
        if vv.vtype == (SVEC_DATUM as i32) {
            let d = *vv.data.cast::<usize>().add(r as usize);
            if vv.typbyval {
                let len = core::mem::size_of::<usize>() as u32;
                let st = sift_r3_sp_hbytes_put(b.cast(), (&raw const len).cast(), 4, err);
                if st != SiftStatus::Ok {
                    return st;
                }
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

pub(crate) unsafe fn stage_flush(
    rs: *mut AggRows,
    part: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: rs is valid and part < ROW_PARTS.
    unsafe {
        let used = (*rs).used[part];
        if used == 0 {
            return SiftStatus::Ok;
        }
        let st = sift_host_buffile_write(
            (*rs).out[part].file.cast(),
            (*rs).stage[part],
            used as usize,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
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
            let old = crate::agg::exec::common::sift_r3_mcxt_switch((*rs).cx.cast());
            let mut f: *mut HostBufFile = ptr::null_mut();
            let st = sift_host_buffile_create_temp(false, &mut f, err);
            let stg = if st == SiftStatus::Ok {
                sift_host_alloc_huge((*rs).cx.cast(), (*rs).stage_bytes as usize, 0, false, err)
                    .cast::<u8>()
            } else {
                ptr::null_mut()
            };
            crate::agg::exec::common::sift_r3_mcxt_switch(old);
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
            let st = stage_flush(rs, part, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if len > (*rs).stage_bytes {
            let st = sift_host_buffile_write((*rs).out[part].file.cast(), rec, len as usize, err);
            if st != SiftStatus::Ok {
                return st;
            }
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
    g: *mut c_void,
    rs: *mut AggRows,
    set: *mut c_void,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    hash: u64,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let set_base: *const u8 = rd(g, G_SET);
        let s = ((set.cast::<u8>().offset_from(set_base) as usize) / SIZEOF_AGG_SET) as u16;
        let part = part_of(hash, (*rs).level, (*rs).nparts);
        let rec = &raw mut (*rs).rec;
        (*rec).len = 0;
        let zero_u32: u32 = 0;
        let st = sift_r3_sp_hbytes_put(rec.cast(), (&raw const zero_u32).cast(), 4, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_r3_sp_hbytes_put(rec.cast(), (&raw const s).cast(), 2, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_r3_sp_hbytes_put(rec.cast(), (&raw const hash).cast(), 8, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let spec: *const c_void = rd(g, G_SPEC);
        let nkeys: i32 = rd(spec, SPEC_NKEYS);
        let zero_u8: u8 = 0;
        for i in 0..(*rs).nslots {
            let v = if i < nkeys {
                *keyvec.add(i as usize)
            } else {
                *argvec.add((i - nkeys) as usize)
            };
            let st = if v.is_null() {
                sift_r3_sp_hbytes_put(rec.cast(), (&raw const zero_u8).cast(), 1, err)
            } else {
                put_slot(rec, v.cast(), r, err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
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
        let st = row_write(rs, part, (*rec).buf, len, err);
        if st != SiftStatus::Ok {
            return st;
        }
        (*rs).puts += 1;
        (*rs).bytes += len as u64;
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `puts`, `bytes` must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_rs_group_rows_stats(g: *const c_void, puts: *mut u64, bytes: *mut u64) {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let rs: *const AggRows = rd(g, G_ROWS);
        if !rs.is_null() {
            *puts += (*rs).puts;
            *bytes += (*rs).bytes;
        }
    }
}

unsafe fn rows_key_hash(
    g: *mut c_void,
    set: *const c_void,
    keyvec: *const *const c_void,
    r: u16,
) -> u64 {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut nulls: u64 = 0;
        let nk: i32 = rd(set, SET_NK);
        let kidx = fp(set, SET_KIDX).cast::<i32>();
        let gkeys: *const c_void = rd(g, G_GKEYS);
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
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut kept: u16 = 0;
        let slots = g.cast::<u8>().add(G_SLOTS).cast::<*mut c_void>();
        let sel = g.cast::<u8>().add(G_SEL).cast::<u16>();
        let gkeys: *const c_void = rd(g, G_GKEYS);
        let rs: *mut AggRows = rd(g, G_ROWS);
        for k in 0..n as usize {
            if (*slots.add(k)).is_null() {
                let prep: *mut c_void = rd(g, G_ROW_PREPARE);
                if !prep.is_null() {
                    let arg: *mut c_void = rd(g, G_ROW_PREPARE_ARG);
                    wr::<*mut c_void>(g, G_ROW_PREPARE, ptr::null_mut());
                    let st = sift_r3_rw_row_prepare(prep, arg, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
                let row_idx = *sel.add(k);
                let h = if !gkeys.is_null() || hash.is_null() {
                    rows_key_hash(g, set, keyvec, row_idx)
                } else {
                    *hash.add(k)
                };
                let st = put_row(g, rs, set, keyvec, argvec, h, row_idx, err);
                if st != SiftStatus::Ok {
                    return st;
                }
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
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            if rd::<i32>(set_at(g, s), SET_NK) > 0 {
                return true;
            }
        }
        false
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_rows_cheaper(g: *const c_void) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let set0 = set_at(g, 0);
        let mut slots = rd::<*const c_void>(g, G_GEN).is_null()
            && rd::<*const c_void>(g, G_GKEYS).is_null()
            && !(rd::<bool>(g, G_MAY_OVERFLOW) && group_states_spill(g))
            && rd::<i32>(g, G_NDIST) == 0
            && !rd::<bool>(g, G_SPILLED)
            && rd::<i32>(g, G_FOLD) < 0
            && rd::<*const c_void>(set0, SET_TLHT).is_null();
        let mut row_order = false;
        let spec: *const c_void = rd(g, G_SPEC);
        let naggs: i32 = rd(spec, SPEC_NAGGS);
        let aggs: *const u8 = rd(spec, SPEC_AGG);
        for j in 0..naggs {
            if !slots {
                break;
            }
            let call = aggs.add((j as usize) * SIZEOF_AGG_CALL).cast::<c_void>();
            let kind: i32 = rd(call, CALL_KIND);
            let is_text_mm = (kind == (SAGG_MIN as i32) || kind == (SAGG_MAX as i32))
                && sift_r3_sp_agg_class(rd(call, CALL_ARG_TYPID)) == (SAGG_C_TEXT as i32);
            slots = !is_text_mm;
            row_order |= sift_r3_rw_acc_op(call) == AGGA_SUM_F64_ROW;
        }
        let rows_only = rd::<*const c_void>(spec, SPEC_EXT).is_null()
            && sift_r3_rw_gpu_mode() == SIFT_GPU_OFF
            && (row_order || sift_par_pool_threads() < 2);
        slots && !rd::<bool>(g, G_MERGE_CELLS) && rows_only && group_can_freeze(g)
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_freeze(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let st = sift_r3_rw_sets_unfold(g, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut rs: *mut AggRows = ptr::null_mut();
        let st = rows_of(g, &mut rs, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            let set = set_at_mut(g, s);
            if rd::<i32>(set, SET_NK) > 0 {
                let st = sift_r3_rw_compact_flush(g, set, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                wr::<bool>(set, SET_FROZEN, true);
                let ht = set.cast::<u8>().add(SET_HT).cast::<c_void>();
                let cnt: u32 = rd(ht, HT_COUNT);
                wr::<u32>(ht, HT_LOCK_AT, cnt.max(1));
            }
        }
        (*rs).frozen_text_cap = rd(fp(g, G_TX), TARENA_CAP);
        wr::<bool>(g, G_FROZEN, true);
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn rows_unlock(g: *mut c_void) {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            let set = set_at_mut(g, s);
            wr::<bool>(set, SET_FROZEN, false);
            let ht = set.cast::<u8>().add(SET_HT).cast::<c_void>();
            wr::<u32>(ht, HT_LOCK_AT, 0);
        }
        wr::<bool>(g, G_FROZEN, false);
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_spill_if_grown(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let rs: *const AggRows = rd(g, G_ROWS);
        let tx_cap: u64 = rd(fp(g, G_TX), TARENA_CAP);
        if rd::<bool>(g, G_OWN_RECS) && tx_cap > (*rs).frozen_text_cap {
            rows_unlock(g);
            return sift_rs_group_spill_all(g, err);
        }
        SiftStatus::Ok
    }
}
