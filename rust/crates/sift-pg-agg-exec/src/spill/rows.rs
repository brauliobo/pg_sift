use crate::c::sift_host_buffile_close;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::spill::group_ops::{group_states_spill, sift_rs_group_spill_all};
use crate::spill::rows_abi::*;
use core::ffi::c_void;
use core::ptr;
use sift_abi::hash::{SIFT_FIB64, fmix64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
unsafe fn rows_of(g: *mut CSiftAggGroup) -> Result<*mut AggRows, sift_host::SiftError> {
    unsafe {
        let existing: *mut AggRows = (*g).rows.cast();
        if !existing.is_null() {
            return Ok(existing);
        }
        let nsets = (*g).nsets;
        if nsets > u16::MAX as i32 {
            let msg = format!("agg group rows: {nsets} grouping sets exceeds uint16");
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::Invariant { msg },
            ));
        }
        let spec = (*g).spec;
        let nkeys = (*spec).nkeys;
        let nvec = sift_r3_rw_spec_nvec(spec.cast());
        let nslots = nkeys + nvec;
        let (mut rs_void, mut cx, mut slot_p) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let (mut input_p, mut keyvec_p, mut argvec_p) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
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
        let rs_ptr = rs_void.cast::<AggRows>();
        let rs = &mut *rs_ptr;
        rs.cx = cx.cast();
        let budget = (*g).budget;
        let stage_bytes = (budget / (4 * ROW_PARTS as u64)).clamp(ROW_STAGE_MIN, ROW_STAGE) as u32;
        rs.stage_bytes = stage_bytes;
        rs.nparts = if budget == u64::MAX {
            ROW_PARTS as u32
        } else {
            let denom = stage_bytes as u64 + (BLCKSZ as u64);
            let raw = ((budget / 2) / denom).min(ROW_PARTS as u64).max(2) as u32;
            prevpower2_32(raw)
        };
        rs.nslots = nslots;
        rs.slot = slot_p.cast();
        rs.input = input_p.cast();
        rs.keyvec = keyvec_p.cast();
        rs.argvec = argvec_p.cast();
        crate::leaf::spill_stream::sift_r3_rw_hbytes_init(cx.cast(), (&raw mut rs.rec).cast())?;
        crate::leaf::spill_stream::sift_r3_rw_hbytes_init(cx.cast(), (&raw mut rs.in_buf).cast())?;
        for sl in opt_slice_mut(rs.slot, nslots.max(0) as usize) {
            sl.data = crate::leaf::spill_stream::sift_r3_rw_init_slot(
                cx.cast(),
                VEC_BYTES,
                (&raw mut sl.bytes).cast(),
            )?;
        }
        (*g).rows = rs_ptr.cast();
        Ok(rs_ptr)
    }
}
unsafe fn put_bytes(b: *mut SiftHugeBytes, bytes: &[u8]) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_sp_hbytes_put(b.cast(), bytes.as_ptr().cast(), bytes.len()) }
}
unsafe fn put_slot(
    b: *mut SiftHugeBytes,
    v: *const SiftVec,
    r: u16,
) -> Result<(), sift_host::SiftError> {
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
        put_bytes(b, &header.to_ne_bytes())?;
        put_bytes(b, &vv.scale.to_ne_bytes())?;
        if vv.vtype == (SVEC_DATUM as i32) {
            put_bytes(b, &vv.typid.to_ne_bytes())?;
            put_bytes(b, &vv.typlen.to_ne_bytes())?;
            put_bytes(b, &u8::from(vv.typbyval).to_ne_bytes())?;
        }
        if !valid {
            return Ok(());
        }
        if type_is_string(vv.vtype) {
            let (p, len) = string_of(&*v, r);
            put_bytes(b, &len.to_ne_bytes())?;
            return sift_r3_sp_hbytes_put(b.cast(), p.cast(), len as usize);
        }
        if vv.vtype == (SVEC_DATUM as i32) {
            let d = core::ptr::read_unaligned(vv.data.cast::<usize>().add(r as usize));
            if vv.typbyval {
                let len = core::mem::size_of::<usize>() as u32;
                put_bytes(b, &len.to_ne_bytes())?;
                return sift_r3_sp_hbytes_put(b.cast(), (&raw const d).cast(), len as usize);
            }
            return sift_r3_rw_put_datum_byref(b.cast(), d, vv.typlen);
        }
        let csz = vec_cell_size(vv.vtype);
        sift_r3_sp_hbytes_put(b.cast(), vv.data.byte_add(r as usize * csz), csz)
    }
}
#[inline]
fn part_of(hash: u64, level: u32, nparts: u32) -> usize {
    ((fmix64(hash.wrapping_add((level as u64).wrapping_mul(SIFT_FIB64))) >> 32) as u32
        & (nparts - 1)) as usize
}
pub unsafe fn stage_flush(rs: &mut AggRows, part: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        let used = rs.used[part];
        if used == 0 {
            return Ok(());
        }
        crate::leaf::direct::buffile_write(
            rs.out[part].file.cast(),
            rs.stage[part],
            used as usize,
        )?;
        rs.used[part] = 0;
        Ok(())
    }
}
unsafe fn row_write(
    rs: &mut AggRows,
    part: usize,
    rec: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if rs.out[part].file.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rs.cx.cast());
            let res = crate::leaf::direct::buffile_create_temp(false).and_then(|f| {
                crate::common::pg_alloc_bytes(rs.cx.cast(), rs.stage_bytes as usize, 0, false)
                    .map(|stg| (f, stg))
                    .map_err(|e| {
                        sift_host_buffile_close(f);
                        e
                    })
            });
            drop(_old_mcxt);
            let (f, stg) = res?;
            rs.out[part].file = f.cast();
            rs.stage[part] = stg;
        }
        if rs.used[part] as u64 + len as u64 > rs.stage_bytes as u64 {
            stage_flush(rs, part)?;
        }
        if len > rs.stage_bytes {
            crate::leaf::direct::buffile_write(rs.out[part].file.cast(), rec, len as usize)?;
        } else {
            sift_pg_base::guard::copy_opt(
                rec,
                rs.stage[part].add(rs.used[part] as usize),
                len as usize,
            );
            rs.used[part] += len;
        }
        rs.out[part].rows += 1;
        Ok(())
    }
}
unsafe fn put_row(
    g: &mut CSiftAggGroup,
    rs: &mut AggRows,
    set: *mut CAggSet,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    hash: u64,
    r: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = set.offset_from(g.set) as u16;
        let part = part_of(hash, rs.level, rs.nparts);
        let rec = &raw mut rs.rec;
        let rec = &mut *rec;
        rec.len = 0;
        put_bytes(rec, &0u32.to_ne_bytes())?;
        put_bytes(rec, &s.to_ne_bytes())?;
        put_bytes(rec, &hash.to_ne_bytes())?;
        let nkeys = (*g.spec).nkeys;
        for i in 0..rs.nslots {
            let v = if i < nkeys {
                *keyvec.add(i as usize)
            } else {
                *argvec.add((i - nkeys) as usize)
            };
            if v.is_null() {
                put_bytes(rec, &0u8.to_ne_bytes())?;
            } else {
                put_slot(rec, v.cast(), r)?;
            }
        }
        if rec.len > u32::MAX as usize {
            return Err(sift_host::SiftError::limit(
                format!("a spilled row of {} bytes is over 4 GB", rec.len),
                "Use shorter or fewer key and value columns.",
            ));
        }
        let len = rec.len as u32;
        sift_pg_base::guard::copy_opt((&raw const len).cast::<u8>(), rec.buf, 4);
        let buf = rec.buf;
        row_write(rs, part, buf, len)?;
        rs.puts += 1;
        rs.bytes += len as u64;
        Ok(())
    }
}
pub unsafe fn sift_rs_group_rows_stats(g: *const CSiftAggGroup, puts: *mut u64, bytes: *mut u64) {
    unsafe {
        if let Some(rs) = (*g).rows.cast::<AggRows>().as_ref() {
            *puts += rs.puts;
            *bytes += rs.bytes;
        }
    }
}
unsafe fn rows_key_hash(
    g: &mut CSiftAggGroup,
    set: &CAggSet,
    keyvec: *const *const c_void,
    r: u16,
) -> u64 {
    unsafe {
        let (mut nulls, kidx, gkeys) = (0u64, &set.kidx[..set.nk.max(0) as usize], g.gkeys);
        for (i, &k) in kidx.iter().enumerate() {
            let v = (*keyvec.add(k as usize)).cast::<SiftVec>();
            let is_gkey_nan =
                !gkeys.is_null() && sift_agg_genkeys_is(gkeys.cast(), k) && vec_nan_at(v, r);
            if !vec_is_valid(v, r) && !is_gkey_nan {
                nulls |= 1u64 << i;
            }
        }
        let mut hash = aggk_hash1(nulls);
        for (i, &k) in kidx.iter().enumerate() {
            if ((nulls >> i) & 1) != 0 {
                continue;
            }
            let v = (*keyvec.add(k as usize)).cast::<SiftVec>();
            let kh = if !gkeys.is_null() && sift_agg_genkeys_is(gkeys.cast(), k) {
                u64::from(sift_agg_genkeys_vec_hash(gkeys, k, v.cast(), r))
            } else if (*v).vtype == (SVEC_STRVIEW as i32) || (*v).vtype == (SVEC_DICT32 as i32) {
                let (p, len) = string_of(&*v, r);
                sift_aggk_hash_bytes(p.cast(), len)
            } else {
                aggk_hash1(vec_int(&*v, r) as u64)
            };
            hash = aggk_hash1(hash ^ kh);
        }
        hash
    }
}
#[derive(Debug)]
pub struct SiftRsGroupRowsSplitArgs<'a0> {
    pub g: *mut c_void,
    pub set: *mut c_void,
    pub keyvec: *const *const c_void,
    pub argvec: *const *const c_void,
    pub hash: *const u64,
    pub n: u16,
    pub out_kept: *mut u16,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_group_rows_split(
    SiftRsGroupRowsSplitArgs {
        g,
        set,
        keyvec,
        argvec,
        hash,
        n,
        out_kept,
        err,
    }: SiftRsGroupRowsSplitArgs<'_>,
) -> SiftStatus {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                let g_r = &mut *g;
                let mut kept = 0u16;
                let gkeys = g_r.gkeys;
                let rs = &mut *g_r.rows.cast::<AggRows>();
                let hashes = opt_slice(hash, n as usize);
                for k in 0..n as usize {
                    if g_r.slots[k].is_null() {
                        let prep = g_r.row_prepare.cast_mut();
                        if !prep.is_null() {
                            let arg = g_r.row_prepare_arg;
                            g_r.row_prepare = ptr::null_mut();
                            sift_r3_rw_row_prepare(prep.cast(), arg.cast())?;
                        }
                        let row_idx = g_r.sel[k];
                        let h = if !gkeys.is_null() || hashes.is_empty() {
                            rows_key_hash(g_r, &*set.cast(), keyvec, row_idx)
                        } else {
                            hashes[k]
                        };
                        put_row(g_r, rs, set.cast(), keyvec, argvec, h, row_idx)?;
                    } else {
                        g_r.sel[kept as usize] = g_r.sel[k];
                        g_r.slots[kept as usize] = g_r.slots[k];
                        kept += 1;
                    }
                }
                *out_kept = kept;
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn group_can_freeze(g: *const CSiftAggGroup) -> bool {
    unsafe {
        let g = &*g;
        opt_slice(g.set, g.nsets.max(0) as usize)
            .iter()
            .any(|s| s.nk > 0)
    }
}
pub unsafe fn group_rows_cheaper(g: *const CSiftAggGroup) -> bool {
    unsafe {
        let g_r = &*g;
        let mut slots = g_r.r#gen.is_null()
            && g_r.gkeys.is_null()
            && !(g_r.may_overflow && group_states_spill(g.cast()))
            && g_r.ndist == 0
            && !g_r.spilled
            && g_r.fold < 0
            && (*set_at(g, 0)).tlht.is_null();
        let (mut row_order, spec) = (false, &*g_r.spec);
        for call in opt_slice(spec.agg, spec.naggs.max(0) as usize) {
            if !slots {
                break;
            }
            let kind: i32 = call.kind as i32;
            let is_text_mm = (kind == (SAGG_MIN as i32) || kind == (SAGG_MAX as i32))
                && sift_r3_sp_agg_class(call.arg.typid) == (SAGG_C_TEXT as i32);
            slots = !is_text_mm;
            row_order |= sift_r3_rw_acc_op(ptr::from_ref(call).cast()) == AGGA_SUM_F64_ROW;
        }
        let rows_only = spec.ext.is_null()
            && sift_r3_rw_gpu_mode() == SIFT_GPU_OFF
            && (row_order || sift_par_pool_threads() < 2);
        slots && !g_r.merge_cells && rows_only && group_can_freeze(g)
    }
}
pub(crate) unsafe fn native_group_freeze(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::grp_compact::group_sets_unfold_rs(g)?;
        let rs = rows_of(g)?;
        let nsets = (*g).nsets.max(0) as usize;
        for s in 0..nsets {
            let set = (*g).set.add(s);
            if (*set).nk > 0 {
                crate::leaf::grp_compact::native_group_compact_flush(g, set, false)?;
                (*set).frozen = true;
                (*set).ht.lock_at = (*set).ht.count.max(1);
            }
        }
        (*rs).frozen_text_cap = (*g).tx.cap;
        (*g).frozen = true;
        Ok(())
    }
}
pub unsafe fn rows_unlock(g: *mut CSiftAggGroup) {
    unsafe {
        let g_r = &mut *g;
        for set in opt_slice_mut(g_r.set, g_r.nsets.max(0) as usize) {
            set.frozen = false;
            set.ht.lock_at = 0;
        }
        g_r.frozen = false;
    }
}
pub unsafe fn sift_rs_group_rows_spill_if_grown(
    g: *mut CSiftAggGroup,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g_r = &*g;
        let rs: &AggRows = &*g_r.rows.cast();
        if g_r.own_recs && g_r.tx.cap > rs.frozen_text_cap {
            rows_unlock(g);
            return crate::common::status(sift_rs_group_spill_all(g.cast()), err);
        }
        SiftStatus::Ok
    }
}
