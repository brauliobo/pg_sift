use crate::f2::storage::abi::base::{
    CColDeltaPatch, PG_MAX_ALLOC_SIZE, SEC_GRANULE_STATE, SIFT_CELL_F8, SIFT_CELL_INT, pg_alloc,
    pg_free, sift_f2d_ensure_gstate_compat_try, sift_f2d_hash_bytes_ext,
    sift_f2d_part_read_sec_try,
};
use crate::f2::storage::common::{corrupt_err, limit_err, oom_err};
#[cfg(feature = "testing")]
use crate::f2::storage::part::agg_totals::f2d_phase_visit;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::granule_state::{
    GranuleColDigest, GranuleState, GranuleStateHeader, LEGACY_ENTRY_SIZE,
    SIFT_GRANULE_STATE_MAGIC, SIFT_GRANULE_STATE_VERSION, SIFT_GRANULE_STATE_VERSION_LEGACY,
    SIFT_GSTATE_HASH_SEED0, SIFT_GSTATE_HASH_SEED1, SIFT_GSTATE_HDR_KNOWN, decode_legacy_entry,
    finish_digest, project_digest, reserve_digest_slot, valid_entries,
};
#[cfg(not(feature = "testing"))]
#[inline]
fn f2d_phase_visit(_which: i32) {}
use crate::abi::SIFT_CDCOL_IS_NULL;
pub use sift_f2_part::granule_state::cd_att_bit;
#[inline]
fn mix_bytes(h0: &mut u64, h1: &mut u64, data: &[u8]) {
    unsafe {
        let len = data.len() as i32;
        *h0 = sift_f2d_hash_bytes_ext(data.as_ptr(), len, *h0);
        *h1 = sift_f2d_hash_bytes_ext(data.as_ptr(), len, *h1);
    }
}
fn digest_patch(slot: &mut GranuleColDigest, patch: &CColDeltaPatch, value: Option<&[u8]>) {
    let (lo, hi) = (&mut slot.hash_lo, &mut slot.hash_hi);
    let [a, b] = patch.attnum.to_ne_bytes();
    let [c, d] = patch.row_ordinal.to_ne_bytes();
    mix_bytes(lo, hi, &[a, b, c, d, patch.flags, patch.tag, 0, 0]);
    if let Some(bytes) = value {
        mix_bytes(lo, hi, &patch.vlen.to_ne_bytes());
        if !bytes.is_empty() {
            mix_bytes(lo, hi, bytes);
        }
    } else if patch.flags & SIFT_CDCOL_IS_NULL == 0 {
        mix_bytes(lo, hi, &patch.val_bits.to_ne_bytes());
    }
}
pub unsafe fn sift_granule_state_digest_col_patch(
    cols: *mut *mut GranuleColDigest,
    ncols: *mut u32,
    cap: *mut u32,
    p: *const CColDeltaPatch,
) {
    unsafe {
        if cols.is_null() || ncols.is_null() || cap.is_null() || p.is_null() {
            return;
        }
        let patch = &*p;
        let entries = sift_pg_base::guard::opt_slice_mut(*cols, *ncols as usize);
        let slot = if let Some(slot) = entries.iter_mut().find(|c| c.attnum == patch.attnum) {
            slot
        } else {
            if let Err(err) = reserve_digest_slot(*ncols, &mut *cap, |next| {
                *cols = sift_pg_base::pg::mem::grow_typed(*cols, next)?;
                Ok(())
            }) {
                return sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(err));
            }
            let slot = (*cols).add(*ncols as usize);
            slot.write(GranuleColDigest {
                attnum: patch.attnum,
                reserved: [0; 3],
                hash_lo: SIFT_GSTATE_HASH_SEED0,
                hash_hi: SIFT_GSTATE_HASH_SEED1,
            });
            *ncols += 1;
            &mut *slot
        };
        let kind = (patch.flags >> 1) & 3;
        let value = if patch.flags & SIFT_CDCOL_IS_NULL == 0
            && kind != SIFT_CELL_INT as u8
            && kind != SIFT_CELL_F8 as u8
        {
            let data = ptr::with_exposed_provenance::<u8>(patch.val_bits as usize);
            Some(sift_pg_base::guard::opt_slice(
                data,
                usize::from(patch.vlen),
            ))
        } else {
            None
        };
        digest_patch(slot, patch, value);
    }
}
pub unsafe fn sift_granule_state_digest_finish(any: bool, h0: *mut u64, h1: *mut u64) {
    if h0.is_null() || h1.is_null() {
        return;
    }
    unsafe {
        let digest = if any {
            finish_digest((*h0, *h1))
        } else {
            (0, 0)
        };
        (*h0, *h1) = digest;
    }
}
pub unsafe fn sift_granule_state_project_digest(
    sec: *const GranuleStateHeader,
    st: *const GranuleState,
    att_bloom: u64,
    h0_out: &mut u64,
    h1_out: &mut u64,
) -> bool {
    unsafe {
        *h0_out = 0;
        *h1_out = 0;
        if sec.is_null() || st.is_null() || att_bloom == 0 {
            return false;
        }
        let (hdr, s) = (&*sec, &*st);
        if s.col_count == 0 {
            return false;
        }
        let cols_off = core::mem::size_of::<GranuleStateHeader>()
            + (hdr.count as usize) * core::mem::size_of::<GranuleState>();
        let cols_base = sec.byte_add(cols_off).cast::<GranuleColDigest>();
        let cols =
            sift_pg_base::guard::opt_slice(cols_base.add(s.col_off as usize), s.col_count as usize);
        let Some(digest) = project_digest(cols, att_bloom) else {
            return false;
        };
        (*h0_out, *h1_out) = digest;
        true
    }
}
pub unsafe fn sift_granule_state_find(
    sec: *const GranuleStateHeader,
    slot: u32,
) -> *const GranuleState {
    unsafe {
        f2d_phase_visit(20);
        if sec.is_null() {
            return ptr::null();
        }
        let count = (&*sec).count as usize;
        if count == 0 {
            return ptr::null();
        }
        let base = sec
            .byte_add(core::mem::size_of::<GranuleStateHeader>())
            .cast::<GranuleState>();
        let entries = sift_pg_base::guard::opt_slice(base, count);
        match entries.binary_search_by_key(&slot, |e| e.slot) {
            Ok(idx) => &entries[idx],
            Err(_) => ptr::null(),
        }
    }
}
pub unsafe fn sift_rs_granule_state_serialize_cols(
    entries: *const GranuleState,
    count: u32,
    cols: *const GranuleColDigest,
    col_count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
    out_ptr: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *len_out = 0;
        *out_ptr = ptr::null_mut();
        f2d_phase_visit(22);
        if entries.is_null() || count == 0 {
            return Ok(());
        }
        let hdr_sz = core::mem::size_of::<GranuleStateHeader>();
        let ent_sz = core::mem::size_of::<GranuleState>();
        let col_sz = core::mem::size_of::<GranuleColDigest>();
        if (count as usize) > (PG_MAX_ALLOC_SIZE - hdr_sz) / ent_sz {
            return Err(limit_err(
                format!("sift: granule state section exceeds allocation limit ({count} entries)"),
                "Compact or rebuild the relation to reduce per-granule state entries.",
            ));
        }
        let entry_bytes = (count as usize) * ent_sz;
        if (col_count as usize) > (PG_MAX_ALLOC_SIZE - hdr_sz - entry_bytes) / col_sz {
            return Err(limit_err(
                format!(
                    "sift: granule state section exceeds allocation limit ({col_count} column digests)"
                ),
                "Compact or rebuild the relation to reduce per-granule state entries.",
            ));
        }
        let col_bytes = (col_count as usize) * col_sz;
        let bytes = hdr_sz + entry_bytes + col_bytes;
        let buf = pg_alloc(ptr::null_mut(), bytes, false);
        if buf.is_null() {
            return Err(oom_err());
        }
        let hdr = GranuleStateHeader {
            magic: SIFT_GRANULE_STATE_MAGIC,
            version: SIFT_GRANULE_STATE_VERSION,
            flags: hdr_flags,
            count,
            col_count,
        };
        ptr::write_unaligned(buf.cast::<GranuleStateHeader>(), hdr);
        sift_pg_base::guard::copy_opt(entries.cast::<u8>(), buf.add(hdr_sz), entry_bytes);
        if col_count > 0 && !cols.is_null() {
            sift_pg_base::guard::copy_opt(
                cols.cast::<u8>(),
                buf.add(hdr_sz + entry_bytes),
                col_bytes,
            );
        }
        *len_out = bytes as u64;
        *out_ptr = buf.cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_state_read(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out_ptr: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out_ptr = ptr::null_mut();
        if part.is_null() {
            return Ok(());
        }
        f2d_phase_visit(21);
        let mut raw = ptr::null_mut();
        let len = sift_pg_base::guard::host_out(0u64, |output, eb| {
            sift_f2d_part_read_sec_try(rel, part, SEC_GRANULE_STATE, output, &mut raw, eb)
        })?;
        if raw.is_null() {
            return Ok(());
        }
        let hdr_sz = core::mem::size_of::<GranuleStateHeader>();
        let ent_sz = core::mem::size_of::<GranuleState>();
        let col_sz = core::mem::size_of::<GranuleColDigest>();
        if (len as usize) < hdr_sz {
            return Err(corrupt_err("The granule state section is invalid."));
        }
        let hdr = ptr::read_unaligned(raw.cast::<GranuleStateHeader>());
        if hdr.magic != SIFT_GRANULE_STATE_MAGIC || (hdr.flags & !SIFT_GSTATE_HDR_KNOWN) != 0 {
            return Err(corrupt_err("The granule state section is invalid."));
        }
        let mut sec_ptr = raw.cast::<u8>();
        let rem = len as usize - hdr_sz;
        if hdr.version == SIFT_GRANULE_STATE_VERSION_LEGACY {
            if hdr.col_count != 0
                || rem / LEGACY_ENTRY_SIZE != (hdr.count as usize)
                || !rem.is_multiple_of(LEGACY_ENTRY_SIZE)
                || (hdr.count as usize) > (PG_MAX_ALLOC_SIZE - hdr_sz) / ent_sz
            {
                return Err(corrupt_err("The granule state section is invalid."));
            }
            let out_bytes = hdr_sz + (hdr.count as usize) * ent_sz;
            let out = pg_alloc(ptr::null_mut(), out_bytes, false);
            if out.is_null() {
                return Err(oom_err());
            }
            let mut new_hdr = hdr;
            new_hdr.version = SIFT_GRANULE_STATE_VERSION;
            ptr::write_unaligned(out.cast::<GranuleStateHeader>(), new_hdr);
            let src = sift_pg_base::guard::opt_slice(sec_ptr.add(hdr_sz), rem);
            let dst = out.add(hdr_sz).cast::<GranuleState>();
            for (i, bytes) in src.as_chunks::<LEGACY_ENTRY_SIZE>().0.iter().enumerate() {
                dst.add(i).write(decode_legacy_entry(bytes));
            }
            pg_free(raw);
            sec_ptr = out;
        } else if hdr.version != SIFT_GRANULE_STATE_VERSION
            || rem < (hdr.count as usize) * ent_sz
            || rem - (hdr.count as usize) * ent_sz != (hdr.col_count as usize) * col_sz
        {
            return Err(corrupt_err("The granule state section is invalid."));
        }
        let entries =
            sift_pg_base::guard::opt_slice(sec_ptr.add(hdr_sz).cast(), hdr.count as usize);
        if !valid_entries(entries, hdr.col_count) {
            return Err(corrupt_err(
                "The granule state section entries are invalid.",
            ));
        }
        *out_ptr = sec_ptr.cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_state_ensure_compat(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2d_ensure_gstate_compat_try(rel) }
}
