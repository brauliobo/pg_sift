//! C-ABI adapter for `sift_f2_scope_store::dim_infer` over the PostgreSQL
//! primitives of `src/col/f2/scope/dims.c`.

use core::ffi::{c_char, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::dim_infer::{
    DimInferHost, DimInferInput, DimPart, DimStrRows, DimStrSink, IntStats, append_dim_dicts,
    infer_dim_candidates, scan_str_dim,
};
use sift_f2_scope_store::dims_slot_ent_exec::DimColMeta;
use sift_host::SiftError;

use super::dims_p1_ffi::{
    CSiftDimCand, CSiftDimStrItem, CSiftDimStrVec, CSiftScopeDimDesc, dim_cand_arr_flags,
    dim_cand_dict, dim_vec_add_impl, sift_f2s_dim_vec_init,
};
use super::dims_slot_ent_ffi::{DimColMetaFfi, to_dim_meta};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

const SIFT_SDIM_INT: u8 = 0;
const SIFT_SDIM_KEY_EXISTS: u8 = 2;

const DIM_PART_SKIP: u8 = 0;
const DIM_PART_UNREADABLE: u8 = 1;
const DIM_PART_DICTIONARY: u8 = 2;

/// Exact C ABI mirror of `F2bDimStats`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDimStats {
    pub nrows: u64,
    pub nnull: u64,
    pub min: i64,
    pub max: i64,
    pub nsamples: u32,
    pub range: bool,
}

/// Exact C ABI mirror of `F2bDimPart`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDimPart {
    pub dict_bytes: *const c_char,
    pub dict_off: *const u32,
    pub len: u32,
    pub state: u8,
}

/// Exact C ABI mirror of `F2bDimInfer`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDimInfer {
    pub cols: *const DimColMetaFfi,
    pub explicit: *const i32,
    pub ncols: u32,
    pub nexplicit: u32,
    pub dict_budget: usize,
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub dual_excl_leaf: i32,
    pub max_candidates: u32,
    pub explicit_dims: bool,
    pub is_table: bool,
}

const _: () = assert!(size_of::<CDimStats>() == 40);
const _: () = assert!(size_of::<CDimPart>() == 24);
const _: () = assert!(size_of::<CDimInfer>() == 56);

use super::dims_rt::{
    sift_f2b_dim_granule, sift_f2b_dim_nparts, sift_f2b_dim_part, sift_f2b_dim_sample,
    sift_f2b_dim_seen_begin, sift_f2b_dim_seen_end, sift_f2b_dim_stats, sift_f2b_dim_stored_str,
};

/// Strings deduplicated into a host `SiftDimStrVec`.
pub(super) struct HostStrVec {
    pub vec: CSiftDimStrVec,
    pub seen: *mut c_void,
}

impl HostStrVec {
    pub(super) fn new(max_items: u32, max_bytes: usize) -> Self {
        // SAFETY: all-zero is a valid `SiftDimStrVec`, initialized right below.
        let mut vec: CSiftDimStrVec = unsafe { zeroed() };
        // SAFETY: `vec` is writable.
        unsafe { sift_f2s_dim_vec_init(&mut vec, max_items, max_bytes) };
        Self {
            vec,
            seen: ptr::null_mut(),
        }
    }
}

impl DimStrSink for HostStrVec {
    type Error = SiftError;

    fn max_items(&self) -> u32 {
        self.vec.max_items
    }

    fn len(&self) -> u32 {
        self.vec.n
    }

    fn add(&mut self, s: &[u8], allow_overflow: bool) -> Result<bool, SiftError> {
        let (p, len) = (s.as_ptr().cast(), s.len() as u32);
        dim_vec_add_impl(self.seen, &mut self.vec, p, len, 1, allow_overflow)
    }
}

impl HostStrVec {
    fn items(&mut self) -> &mut [CSiftDimStrItem] {
        // SAFETY: the vector holds `n` initialized items.
        unsafe { opt_slice_mut(self.vec.items, self.vec.n as usize) }
    }
}

/// The parts read through a `F2bDimReader`.
pub(super) struct HostRows {
    pub reader: *mut c_void,
    part: CDimPart,
}

impl HostRows {
    pub(super) fn new(reader: *mut c_void) -> Self {
        let part = CDimPart {
            dict_bytes: ptr::null(),
            dict_off: ptr::null(),
            len: 0,
            state: DIM_PART_SKIP,
        };
        Self { reader, part }
    }
}

impl DimStrRows<HostStrVec> for HostRows {
    fn nparts(&self) -> u32 {
        // SAFETY: `reader` is a live `F2bDimReader`.
        unsafe { sift_f2b_dim_nparts(self.reader) }
    }

    fn open_part(&mut self, part: u32, leaf: u32, is_child: bool) -> Result<DimPart, SiftError> {
        crate::guard::host_try(|eb| {
            // SAFETY: `reader` is live and `self.part` is writable.
            unsafe { sift_f2b_dim_part(self.reader, part, leaf, is_child, &mut self.part, eb) }
        })?;
        let len = self.part.len;
        Ok(match self.part.state {
            DIM_PART_SKIP => DimPart::Skip,
            DIM_PART_UNREADABLE => DimPart::Unreadable,
            DIM_PART_DICTIONARY => DimPart::Dictionary { len },
            _ => DimPart::Granules { len },
        })
    }

    fn add_dictionary(&mut self, sink: &mut HostStrVec) -> Result<bool, SiftError> {
        for c in 0..self.part.len as usize {
            // SAFETY: a dictionary of `len` strings has `len + 1` offsets into `dict_bytes`.
            let s = unsafe {
                let at = *self.part.dict_off.add(c);
                let len = (*self.part.dict_off.add(c + 1) - at) as usize;
                opt_slice(self.part.dict_bytes.add(at as usize).cast(), len)
            };
            if !sink.add(s, false)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn add_stored(&mut self, code: u32, sink: &mut HostStrVec) -> Result<bool, SiftError> {
        let (mut s, mut len, _eb) = (ptr::null(), 0, SiftErrBuf::zeroed());
        crate::guard::host_try(|eb| {
            // SAFETY: `reader` is live; outputs are writable.
            unsafe { sift_f2b_dim_stored_str(self.reader, code, &mut s, &mut len, eb) }
        })?;
        // SAFETY: the host returns `len` readable bytes.
        sink.add(unsafe { opt_slice(s, len as usize) }, false)
    }

    fn add_granule(
        &mut self,
        granule: u32,
        allow_overflow: bool,
        sink: &mut HostStrVec,
    ) -> Result<bool, SiftError> {
        let (mut cells, mut n, _eb) = (ptr::null(), 0, SiftErrBuf::zeroed());
        crate::guard::host_try(|eb| {
            // SAFETY: `reader` is live; outputs are writable.
            unsafe { sift_f2b_dim_granule(self.reader, granule, &mut cells, &mut n, eb) }
        })?;
        // SAFETY: the host returns `n` cells that live until its next granule read.
        for cell in unsafe { opt_slice(cells, n as usize) } {
            if !cell.isnull {
                // SAFETY: a non-null cell points at `len` bytes.
                let bytes = unsafe { opt_slice(cell.p, cell.len as usize) };
                if !sink.add(bytes, allow_overflow)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

struct HostInfer<'a> {
    rows: HostRows,
    dict_budget: usize,
    cands: &'a mut Vec<CSiftDimCand>,
}

impl HostInfer<'_> {
    fn push_plain(&mut self, leaf: u32, kind: u8, card: u32, wide_dict: bool) {
        // SAFETY: all-zero is a valid `SiftDimCand`.
        let mut cand: CSiftDimCand = unsafe { zeroed() };
        cand.desc = CSiftScopeDimDesc {
            leaf: leaf as i16,
            kind,
            wide_dict: u32::from(wide_dict),
            ..CSiftScopeDimDesc::default()
        };
        cand.card = card;
        self.cands.push(cand);
    }
}

impl DimInferHost for HostInfer<'_> {
    type Error = SiftError;
    type Vec = HostStrVec;

    fn int_stats(&mut self, leaf: u32) -> Result<IntStats, SiftError> {
        let (mut s, _eb) = (CDimStats::default(), SiftErrBuf::zeroed());
        crate::guard::host_try(|eb| {
            // SAFETY: `reader` is live and `s` is writable.
            unsafe { sift_f2b_dim_stats(self.rows.reader, leaf, &mut s, eb) }
        })?;
        Ok(IntStats {
            nrows: s.nrows,
            nnull: s.nnull,
            range: s.range.then_some((s.min, s.max)),
            nsamples: s.nsamples,
        })
    }

    fn int_sample(
        &mut self,
        sample: u32,
        leaf: u32,
        out: &mut Vec<i64>,
    ) -> Result<bool, SiftError> {
        let (mut vals, mut nulls, mut n) = (ptr::null(), ptr::null(), 0);
        let (mut readable, _eb) = (false, SiftErrBuf::zeroed());
        crate::guard::host_try(|eb| {
            // SAFETY: `reader` is live; outputs are writable.
            unsafe {
                sift_f2b_dim_sample(
                    self.rows.reader,
                    sample,
                    leaf,
                    &mut vals,
                    &mut nulls,
                    &mut n,
                    &mut readable,
                    eb,
                )
            }
        })?;
        // SAFETY: the host returns `n` values and null flags.
        let (vals, nulls) = unsafe { (opt_slice(vals, n as usize), opt_slice(nulls, n as usize)) };
        out.extend(
            vals.iter()
                .zip(nulls)
                .filter(|(_, null)| !**null)
                .map(|(v, _)| *v),
        );
        Ok(readable)
    }

    fn new_vec(&mut self, max_items: u32, budgeted: bool) -> HostStrVec {
        HostStrVec::new(max_items, if budgeted { self.dict_budget } else { 0 })
    }

    fn collect(
        &mut self,
        leaf: u32,
        is_child: bool,
        vec: &mut HostStrVec,
    ) -> Result<bool, SiftError> {
        crate::guard::host_try(|eb| {
            // SAFETY: `reader` is live; the set lives until `seen_end`.
            unsafe { sift_f2b_dim_seen_begin(self.rows.reader, &mut vec.seen, eb) }
        })?;
        let ok = scan_str_dim(&mut self.rows, vec, leaf, is_child);
        vec.seen = ptr::null_mut();
        // SAFETY: releases the set made by `seen_begin`.
        unsafe { sift_f2b_dim_seen_end(self.rows.reader) };
        ok
    }

    fn emit_int(&mut self, leaf: u32, card: u32, wide_dict: bool) {
        self.push_plain(leaf, SIFT_SDIM_INT, card, wide_dict);
    }

    fn emit_key_exists(&mut self, leaf: u32) {
        self.push_plain(leaf, SIFT_SDIM_KEY_EXISTS, 2, false);
    }

    fn emit_dict(
        &mut self,
        leaf: u32,
        vec: &mut HostStrVec,
        wide_dict: bool,
    ) -> Result<(), SiftError> {
        let mut cand = dim_cand_dict(leaf as i32, vec.items())?;
        cand.desc.wide_dict = u32::from(wide_dict);
        self.cands.push(cand);
        Ok(())
    }

    fn emit_arr_flags(&mut self, leaf: u32, vec: &mut HostStrVec) {
        self.cands
            .push(dim_cand_arr_flags(leaf as i32, vec.items()));
    }
}

/// Fills `raw` with the dimension candidates of the relation (`sift_f2s_dims_infer`).
///
/// # Safety
/// `input` describes live slices, `reader` is a live `F2bDimReader`, `raw` holds
/// `max_candidates` entries and the outputs are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dims_infer(
    input: *const CDimInfer,
    reader: *mut c_void,
    raw: *mut CSiftDimCand,
    nraw: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a live input.
        let i = unsafe { &*input };
        // SAFETY: the slices are bounded by the input's lengths.
        let (cols, explicit) = unsafe {
            (
                opt_slice(i.cols, i.ncols as usize),
                opt_slice(i.explicit, i.nexplicit as usize),
            )
        };
        let cols: Vec<DimColMeta> = cols.iter().map(to_dim_meta).collect();
        let mut cands = Vec::new();
        let mut host = HostInfer {
            rows: HostRows::new(reader),
            dict_budget: i.dict_budget,
            cands: &mut cands,
        };
        infer_dim_candidates(
            &mut host,
            &DimInferInput {
                cols: &cols,
                explicit: i.explicit_dims.then_some(explicit),
                is_table: i.is_table,
                member_leaf: i.member_leaf,
                time_leaf: i.time_leaf,
                dual_excl_leaf: i.dual_excl_leaf,
                max_candidates: i.max_candidates as usize,
            },
        )?;
        // SAFETY: at most `max_candidates` entries were emitted and `raw` holds that many.
        unsafe {
            ptr::copy_nonoverlapping(cands.as_ptr(), raw, cands.len());
            *nraw = cands.len() as u32;
        }
        Ok(())
    })
}

/// Extends the stored dictionary for an incremental refresh (`sift_f2s_dims_append`).
///
/// # Safety
/// `reader` is a live `F2bDimReader`, `leaves` covers `nleaves`, `seen` is the
/// live set of the dictionary and `vec` an initialized `SiftDimStrVec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dims_append(
    reader: *mut c_void,
    leaves: *const u32,
    nleaves: u32,
    stored: u32,
    seen: *mut c_void,
    vec: *mut CSiftDimStrVec,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a live vector and `nleaves` leaves.
        let (leaves, held) = unsafe { (opt_slice(leaves, nleaves as usize), *vec) };
        let mut sink = HostStrVec { vec: held, seen };
        let done = append_dim_dicts(&mut HostRows::new(reader), &mut sink, leaves, stored);
        // SAFETY: hands the grown vector back.
        unsafe { *vec = sink.vec };
        // SAFETY: `ok` is writable.
        unsafe { *ok = done? };
        Ok(())
    })
}
