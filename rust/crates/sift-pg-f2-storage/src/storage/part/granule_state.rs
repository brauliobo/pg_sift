use crate::f2::storage::abi::base::{
    CColDeltaPatch, PG_MAX_ALLOC_SIZE, SEC_GRANULE_STATE, SIFT_CELL_F8, SIFT_CELL_INT, pg_free,
    sift_f2d_hash_bytes_ext, sift_f2d_part_read_sec_try,
};
use crate::f2::storage::common::{corrupt_err, limit_err};
#[cfg(feature = "testing")]
use crate::f2::storage::part::agg_totals::f2d_phase_visit;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::granule_state::{
    GranuleColDigest, GranuleState, GranuleStateHeader, LEGACY_ENTRY_SIZE, SIFT_GRANULE_STATE_MAGIC,
    SIFT_GRANULE_STATE_VERSION, SIFT_GRANULE_STATE_VERSION_LEGACY, SIFT_GSTATE_HASH_SEED0, SIFT_GSTATE_HASH_SEED1,
    SIFT_GSTATE_HDR_KNOWN, decode_legacy_entry, finish_digest, project_digest, reserve_digest_slot, valid_entries,
};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice, write_slice};
use sift_pg_base::pg::mcxt::pg_alloc_cur;
use sift_pg_col::host::types::CSiftPart;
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
        let value =
            if patch.flags & SIFT_CDCOL_IS_NULL == 0 && kind != SIFT_CELL_INT as u8 && kind != SIFT_CELL_F8 as u8 {
                let data = ptr::with_exposed_provenance::<u8>(patch.val_bits as usize);
                Some(opt_slice(data, usize::from(patch.vlen)))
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
        let digest = if any { finish_digest((*h0, *h1)) } else { (0, 0) };
        (*h0, *h1) = digest;
    }
}
/// The states of the granules of a part, in the order of their numbers, with the digests of their changed columns.
#[derive(Copy, Clone, Debug)]
pub struct GranuleStates<'a> {
    entries: &'a [GranuleState],
    columns: &'a [GranuleColDigest],
}

impl<'a> GranuleStates<'a> {
    /// # Safety
    /// `section` is null or a section that [`read_granule_states`] or [`write_granule_states`] made, and lives for `'a`.
    pub unsafe fn from_section(section: *const c_void) -> Option<Self> {
        // SAFETY: a section is a header with the counts of the entries and of the digests that follow it.
        unsafe {
            let header = section.cast::<GranuleStateHeader>().as_ref()?;
            let entries = section.byte_add(size_of::<GranuleStateHeader>()).cast::<GranuleState>();
            let columns = entries.add(header.count as usize).cast();
            Some(Self {
                entries: opt_slice(entries, header.count as usize),
                columns: opt_slice(columns, header.col_count as usize),
            })
        }
    }

    pub const fn entries(&self) -> &'a [GranuleState] {
        self.entries
    }

    pub fn find(&self, slot: u32) -> Option<&'a GranuleState> {
        f2d_phase_visit(20);
        GranuleState::find(self.entries, slot)
    }

    /// The digest of the changes that a state has of the columns in `att_bloom`, if there are any.
    pub fn column_digest(&self, state: &GranuleState, att_bloom: u64) -> Option<(u64, u64)> {
        let first = state.col_off as usize;
        project_digest(self.columns.get(first..first + state.col_count as usize)?, att_bloom)
    }
}

fn section_limit(count: usize, what: &str) -> SiftError {
    limit_err(
        format!("sift: granule state section exceeds allocation limit ({count} {what})"),
        "Compact or rebuild the relation to reduce per-granule state entries.",
    )
}

/// Makes a section of states in the current memory context. Returns it with its length.
pub fn write_granule_states(
    entries: &[GranuleState],
    columns: &[GranuleColDigest],
    flags: u16,
) -> Result<(*mut c_void, u64), SiftError> {
    f2d_phase_visit(22);
    let room = PG_MAX_ALLOC_SIZE - size_of::<GranuleStateHeader>();
    if entries.len() > room / size_of::<GranuleState>() {
        return Err(section_limit(entries.len(), "entries"));
    }
    if columns.len() > (room - size_of_val(entries)) / size_of::<GranuleColDigest>() {
        return Err(section_limit(columns.len(), "column digests"));
    }
    let header = GranuleStateHeader {
        magic: SIFT_GRANULE_STATE_MAGIC,
        version: SIFT_GRANULE_STATE_VERSION,
        flags,
        count: entries.len() as u32,
        col_count: columns.len() as u32,
    };
    let len = size_of_val(&header) + size_of_val(entries) + size_of_val(columns);
    let section = pg_alloc_cur(len, false)?.cast::<GranuleStateHeader>();
    // SAFETY: the allocation has room for the three, one after the other, and all their sizes are multiples of 8.
    unsafe {
        section.write(header);
        let to = section.add(1).cast::<GranuleState>();
        write_slice(to, entries);
        write_slice(to.add(entries.len()).cast(), columns);
    }
    Ok((section.cast(), len as u64))
}

/// Reads the states of the granules of a part into the current memory context, or returns null if it has none.
///
/// # Safety
/// The relation is open, and `part` is null or an open part of it.
pub unsafe fn read_granule_states(rel: *mut HostRel, part: *const CSiftPart) -> Result<*mut c_void, SiftError> {
    const GRANULE_STATE_HEADER: usize = size_of::<GranuleStateHeader>();
    let invalid = || corrupt_err("The granule state section is invalid.");
    if part.is_null() {
        return Ok(ptr::null_mut());
    }
    f2d_phase_visit(21);
    let mut raw = ptr::null_mut();
    // SAFETY: the caller upholds the same contract. A section that was read has `len` bytes.
    let bytes = unsafe {
        let len =
            host_out(0u64, |len, eb| sift_f2d_part_read_sec_try(rel, part, SEC_GRANULE_STATE, len, &mut raw, eb))?;
        opt_slice(raw.cast::<u8>(), len as usize)
    };
    if raw.is_null() {
        return Ok(ptr::null_mut());
    }
    let header = GranuleStateHeader::decode(bytes).map_err(|_| invalid())?;
    if header.magic != SIFT_GRANULE_STATE_MAGIC || header.flags & !SIFT_GSTATE_HDR_KNOWN != 0 {
        return Err(invalid());
    }
    let (count, stored) = (header.count as usize, bytes.len() - GRANULE_STATE_HEADER);
    let section = if header.version == SIFT_GRANULE_STATE_VERSION_LEGACY {
        let (states, rest) = bytes[GRANULE_STATE_HEADER..].as_chunks::<LEGACY_ENTRY_SIZE>();
        if header.col_count != 0 || states.len() != count || !rest.is_empty() {
            return Err(invalid());
        }
        let states: Vec<_> = states.iter().map(decode_legacy_entry).collect();
        let (section, _) = write_granule_states(&states, &[], header.flags)?;
        // SAFETY: nothing refers to the bytes any more.
        unsafe { pg_free(raw) };
        section
    } else {
        let expected = count * size_of::<GranuleState>() + header.col_count as usize * size_of::<GranuleColDigest>();
        if header.version != SIFT_GRANULE_STATE_VERSION || stored != expected {
            return Err(invalid());
        }
        raw.cast()
    };
    // SAFETY: the section has the length that its header says.
    if !unsafe { GranuleStates::from_section(section) }.is_some_and(|s| valid_entries(s.entries, header.col_count)) {
        return Err(corrupt_err("The granule state section entries are invalid."));
    }
    Ok(section)
}
