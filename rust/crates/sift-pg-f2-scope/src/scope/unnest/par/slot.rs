use crate::f2::scope::unnest::run::abi::*;
use crate::host::sift_gather_width;
use crate::shared::{CSiftF2ExtBatch, CSiftStrView, CSiftUnSlot, CSiftVec, CSiftVecParts, SIFT_AGG_MAX_DERIVE};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{fmt, ptr};
use sift_abi::SiftStatus;
pub(super) use sift_abi::agg::SIFT_UN_CHUNK_ELEMS;
use sift_abi::agg::{SVEC_DICT32, SVEC_STRVIEW};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
use std::sync::Arc;
pub(super) const SLOT_INLINE_BYTES: usize = 12;
pub(super) const STRING_BLOCK: usize = 64 << 10;
pub(super) const CHUNK_STR_BYTES: usize = 1 << 20;
pub(super) const MAX_UNNEST_COLUMNS: usize = 16;
pub(super) const MAX_UNNEST_ELEMENTS: usize = 16;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct UnParSlotKexpr {
    pub active: bool,
    pub data: *mut u8,
    pub valid: *mut u64,
    pub width: usize,
    pub r#type: u32,
    pub restype: u32,
    pub typlen: i16,
    pub typbyval: bool,
}
impl Default for UnParSlotKexpr {
    fn default() -> Self {
        Self {
            active: false,
            data: ptr::null_mut(),
            valid: ptr::null_mut(),
            width: 0,
            r#type: 0,
            restype: 0,
            typlen: 0,
            typbyval: false,
        }
    }
}
/// Rust-owned `UnParSlot` with `#[repr(C)]` prefix `base: CSiftUnSlot` at offset 0.
#[repr(C)]
pub struct UnParSlotFull {
    pub base: CSiftUnSlot,
    pub serial_only: bool,
    pub has_dict: bool,
    pub dict_n: u32,
    pub dict_codes: *mut u32,
    pub dict_dim_mask: u32,
    pub dim_row: [*mut u32; UN_STAR_MAX_DIMS],
    pub dim_multi: [*mut u8; UN_STAR_MAX_DIMS],
    pub dict_cap: u32,
    pub ndrv: c_int,
    pub drv_data: [*mut c_void; SIFT_AGG_MAX_DERIVE],
    pub drv_valid: [*mut u64; SIFT_AGG_MAX_DERIVE],
    pub drv_width: [usize; SIFT_AGG_MAX_DERIVE],
    pub drv_type: [u32; SIFT_AGG_MAX_DERIVE],
    pub kexpr: [UnParSlotKexpr; UN_STAR_MAX_DIMS],
}
/// The texts of a dictionary of the storage, which stay when the storage goes on to the next granule.
#[derive(Debug)]
pub struct DictSnap {
    generation: u64,
    off: Vec<u32>,
    bytes: Vec<u8>,
    pub(super) c_dict: CSiftGranuleDict,
}
impl DictSnap {
    fn new(generation: u64, off: &[u32], bytes: &[u8]) -> Self {
        let n = off.len().saturating_sub(1) as u32;
        let off = off.to_vec();
        let bytes = bytes.to_vec();
        let c_dict = CSiftGranuleDict { n, off: off.as_ptr(), bytes: bytes.as_ptr().cast(), gcx_gen: 0, part: false };
        Self { generation, off, bytes, c_dict }
    }
    pub fn text(&self, code: usize) -> &[u8] {
        &self.bytes[self.off[code] as usize..self.off[code + 1] as usize]
    }
}
/// The dictionary of one element column. The slots with elements of the same granule share one copy.
#[derive(Debug, Default)]
pub struct DictCopy(Option<Arc<DictSnap>>);
impl DictCopy {
    /// The storage may put the dictionary of the next granule at the same address, so only the generation tells them apart.
    pub fn copy_of(&mut self, generation: u64, off: &[u32], bytes: &[u8]) -> Arc<DictSnap> {
        let same = self.0.take().filter(|copy| generation != 0 && copy.generation == generation);
        let copy = same.unwrap_or_else(|| Arc::new(DictSnap::new(generation, off, bytes)));
        Arc::clone(self.0.insert(copy))
    }
}
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct UnChunk {
    pub(super) first: u32,
    pub(super) end: u32,
    pub(super) mask: [u64; VEC_WORDS],
}
#[derive(Copy, Clone, Debug)]
pub(super) struct UnCursor {
    pub(super) batch: *const CSiftF2ExtBatch,
    pub(super) cols: *const CSiftVec,
    pub(super) keep: *const u64,
    pub(super) mask: [u64; VEC_WORDS],
    pub(super) parent: u32,
    pub(super) elem: u32,
    pub(super) hit: bool,
}
impl Default for UnCursor {
    fn default() -> Self {
        Self {
            batch: ptr::null(),
            cols: ptr::null(),
            keep: ptr::null(),
            mask: [0u64; VEC_WORDS],
            parent: 0,
            elem: 0,
            hit: false,
        }
    }
}
impl Default for UnParSlotFull {
    fn default() -> Self {
        Self {
            base: CSiftUnSlot {
                n: 0,
                nelems: 0,
                ncols: 0,
                nel: 0,
                col: [FromZeros::new_zeroed(); MAX_UNNEST_COLUMNS],
                elem: [FromZeros::new_zeroed(); MAX_UNNEST_ELEMENTS],
                emask: ptr::null(),
                mask: [0; VEC_WORDS],
                doc_valid: [0; VEC_WORDS],
                lengths: [0; VEC_LEN],
                offsets: [0; VEC_LEN + 1],
                block_off: [0; VEC_LEN / 64 + 1],
                data: [ptr::null_mut(); MAX_UNNEST_COLUMNS],
                valid: [ptr::null_mut(); MAX_UNNEST_COLUMNS],
                edata: [ptr::null_mut(); MAX_UNNEST_ELEMENTS],
                evalid: [ptr::null_mut(); MAX_UNNEST_ELEMENTS],
                ebits: ptr::null_mut(),
                strings: ptr::null_mut(),
            },
            serial_only: false,
            has_dict: false,
            dict_n: 0,
            dict_codes: ptr::null_mut(),
            dict_dim_mask: 0,
            dim_row: [ptr::null_mut(); UN_STAR_MAX_DIMS],
            dim_multi: [ptr::null_mut(); UN_STAR_MAX_DIMS],
            dict_cap: 0,
            ndrv: 0,
            drv_data: [ptr::null_mut(); SIFT_AGG_MAX_DERIVE],
            drv_valid: [ptr::null_mut(); SIFT_AGG_MAX_DERIVE],
            drv_width: [0; SIFT_AGG_MAX_DERIVE],
            drv_type: [0; SIFT_AGG_MAX_DERIVE],
            kexpr: [UnParSlotKexpr::default(); UN_STAR_MAX_DIMS],
        }
    }
}
impl fmt::Debug for UnParSlotFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnParSlotFull").finish_non_exhaustive()
    }
}
pub(super) fn fill_slot_elem_vec(
    sl: &mut UnParSlotFull,
    c: usize,
    src: &[u8],
    first: usize,
    nelems: usize,
    width: usize,
    type_id: u32,
    dict_ptr: *const c_void,
) -> Result<(), SiftError> {
    let (vtype, w) = if !dict_ptr.is_null() { (SVEC_DICT32, size_of::<u32>()) } else { (type_id, width) };
    unsafe {
        if nelems > 0 {
            let slice = &src[first * w..first * w + nelems * w];
            sift_pg_base::guard::copy_opt(slice.as_ptr(), sl.base.edata[c].cast::<u8>(), slice.len());
        }
        sl.base.elem[c] = CSiftVec::from_parts(CSiftVecParts {
            data: sl.base.edata[c].cast(),
            valid: sl.base.evalid[c],
            sel: ptr::null_mut(),
            len: nelems as u16,
            all_valid: false,
            dense: true,
            r#type: vtype,
            scale: 0,
            dict: dict_ptr,
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        })?;
    }
    Ok(())
}
#[inline]
pub(super) fn bit_ptr(m: *const u64, i: u32) -> bool {
    if m.is_null() {
        return true;
    }
    (unsafe { *m.add((i >> 6) as usize) } >> (i & 63)) & 1 != 0
}
crate::scope::leaf::pg_safe_fns! {
#[inline]
pub(super) fn string_bytes(v: &CSiftVec, row: u32) -> usize {
    if v.ty() != SVEC_STRVIEW || (!v.all_valid && !bit_ptr(v.valid_mut_ptr(), row)) {
        return 0;
    }
    let len = { (*v.data_mut_ptr().cast::<CSiftStrView>().add(row as usize)).len } as usize;
    if len > SLOT_INLINE_BYTES { len } else { 0 }
}
}
pub(super) fn own_strings(
    cx: &sift_abi::HostMemCtx,
    at: &mut *mut u8,
    left: &mut usize,
    v: &mut CSiftVec,
    n: usize,
    mask: Option<&[u64]>,
) -> Result<(), SiftError> {
    unsafe {
        if v.ty() != SVEC_STRVIEW {
            return Ok(());
        }
        let svs = crate::guard::opt_slice_mut(v.data_mut_ptr().cast::<CSiftStrView>(), n);
        let valid = if v.all_valid || v.valid_mut_ptr().is_null() {
            None
        } else {
            Some(crate::guard::opt_slice(v.valid_mut_ptr(), n.div_ceil(64)))
        };
        for (i, sv) in svs.iter_mut().enumerate() {
            if mask.is_some_and(|m| ((m[i >> 6] >> (i & 63)) & 1) == 0)
                || valid.is_some_and(|m| ((m[i >> 6] >> (i & 63)) & 1) == 0)
                || (sv.len as usize) <= SLOT_INLINE_BYTES
            {
                continue;
            }
            let len = sv.len as usize;
            if len > *left {
                let alloc_sz = len.max(STRING_BLOCK);
                let p = pg_alloc_rs(cx.as_ptr(), ptr::null_mut(), 0, alloc_sz, 0, false)?;
                *at = p.cast();
                *left = alloc_sz;
            }
            let bytes = sv.as_bytes();
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), *at, len);
            *sv = make_str_view(*at, sv.len);
            *at = (*at).add(len);
            *left -= len;
        }
        Ok(())
    }
}
crate::scope::leaf::pg_safe_fns! {
pub(super) fn slot_materialize_dict(sl: &mut UnParSlotFull) {
        let ne = sl.base.nelems as usize;
        for c in 0..(sl.base.nel as usize) {
            let v = &mut sl.base.elem[c];
            if v.ty() != SVEC_DICT32 || v.dict_ptr().is_null() {
                continue;
            }
            let d = &*v.dict_ptr().cast::<CSiftGranuleDict>();
            let codes = crate::guard::opt_slice(v.data_mut_ptr().cast::<u32>(), ne);
            let valid = if v.valid_mut_ptr().is_null() { None } else { Some(crate::guard::opt_slice(v.valid_mut_ptr(), ne.div_ceil(64))) };
            let offs = crate::guard::opt_slice(d.off, d.n as usize + 1);
            let out = crate::guard::opt_slice_mut(sl.base.edata[c].cast::<CSiftStrView>(), ne);
            for i in (0..ne).rev() {
                let ok = valid.is_none_or(|m| ((m[i >> 6] >> (i & 63)) & 1) != 0);
                out[i] = if !ok {
                    CSiftStrView::empty()
                } else {
                    let code = codes[i] as usize;
                    let (o0, o1) = (offs[code] as usize, offs[code + 1] as usize);
                    make_str_view(d.bytes.cast::<u8>().add(o0), (o1 - o0) as u32)
                };
            }
            *v = sift_pg_base::pg::error::callback_result(CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_STRVIEW,
                dict: ptr::null(),
                ..v.parts()
            }));
        }
}
}
pub(super) fn alloc_slot(
    cx: &sift_abi::HostMemCtx,
    ncols: usize,
    nel: usize,
    eused: u32,
    types: &[u32; MAX_UNNEST_COLUMNS + MAX_UNNEST_ELEMENTS],
) -> Result<Box<UnParSlotFull>, SiftError> {
    let cx = cx.as_ptr();
    unsafe {
        let mut sl: Box<UnParSlotFull> = Box::new(UnParSlotFull::default());
        sl.base.ncols = ncols as c_int;
        sl.base.nel = nel as c_int;
        sl.base.strings = crate::scope::leaf::call_host_init(ptr::null_mut(), |out, err| {
            let p = sift_f2agg_mcxt_create(cx, c"sift unnest slot strings".as_ptr(), err);
            if p.is_null() {
                status_from_err(err)
            } else {
                *out = p.cast();
                SiftStatus::Ok
            }
        })?;
        for i in 0..ncols {
            let w = sift_gather_width(types[i]);
            sl.base.data[i] =
                pg_alloc_rs(cx, ptr::null_mut(), 0, VEC_LEN * w + UN_VEC_PAD, UN_VEC_ALIGN, false)?.cast();
            sl.base.valid[i] = pg_alloc_rs(cx, ptr::null_mut(), 0, (VEC_WORDS + 1) * size_of::<u64>(), 0, true)?.cast();
        }
        let ew = (SIFT_UN_CHUNK_ELEMS as usize).div_ceil(64) + 1;
        sl.base.ebits = pg_alloc_rs(cx, ptr::null_mut(), 0, ew * size_of::<u64>(), 0, true)?.cast();
        for c in 0..nel {
            if ((eused >> c) & 1) != 0 {
                let w = sift_gather_width(types[ncols + c]);
                sl.base.edata[c] = pg_alloc_rs(
                    cx,
                    ptr::null_mut(),
                    0,
                    (SIFT_UN_CHUNK_ELEMS as usize) * w + UN_VEC_PAD,
                    UN_VEC_ALIGN,
                    false,
                )?
                .cast();
                sl.base.evalid[c] = pg_alloc_rs(cx, ptr::null_mut(), 0, ew * size_of::<u64>(), 0, true)?.cast();
            }
        }
        Ok(sl)
    }
}
