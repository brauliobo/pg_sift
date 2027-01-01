use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::abi::vec::{
    CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};
use crate::c::sift_host_free;
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::win::stream_abi::PgSlice;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::float::f8_cmp;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub const SIFT_CELL_STATE_NULL: u8 = 0;
pub const SIFT_CELL_STATE_VALUE: u8 = 1;
pub const SIFT_CELL_STATE_NAN: u8 = 2;
pub const PS_CHUNK: usize = 65536;
pub const PS_MIN_CAP: u32 = 256;
/// C-ABI mirror of `SiftWinPsKey` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinPsKey {
    pub slot: i32,
    pub desc: bool,
    pub nulls_first: bool,
    pub _pad: [u8; 2],
    pub typid: u32,
    pub collid: u32,
}
/// C-ABI mirror of `SiftWinPsSpec` (size 3632).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinPsSpec {
    pub ncols: i32,
    pub r#type: [u32; SIFT_AGG_MAX_COLS],
    pub scale: [i16; SIFT_AGG_MAX_COLS],
    pub typid: [u32; SIFT_AGG_MAX_COLS],
    pub collid: [u32; SIFT_AGG_MAX_COLS],
    pub n_part: i32,
    pub part_slot: *const i32,
    pub n_ord: i32,
    pub ord: *const CSiftWinPsKey,
    pub max_bytes: u64,
    pub keep: u64,
}
sift_pg_base::from_zeros!(CSiftWinPsSpec);
/// C-ABI mirror of `SiftWinSpillOut` (size 4120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinSpillOut {
    pub cx: *mut HostMemCtx,
    pub col: [*mut u8; SIFT_AGG_MAX_COLS],
    pub state: [*mut u8; SIFT_AGG_MAX_COLS],
    pub tag: *mut u64,
    pub peer: *mut *mut i64,
}
/// C-ABI mirror of `SiftAggBatch` (`src/agg/planning.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBatch {
    pub n: u16,
    pub col: *const CSiftVec,
    pub masks: *const c_void,
    pub mask: *const u64,
    pub tag: *const u64,
    pub raises: *const *const u64,
}
sift_pg_base::from_zeros!(CSiftAggBatch);
pub trait BatchAbi {
    type Callback<F: Copy + core::fmt::Debug>: Copy + core::fmt::Debug;
    type Datum;
}
impl BatchAbi for CSiftAggBatch {
    type Callback<F: Copy + core::fmt::Debug> = Option<F>;
    type Datum = u64;
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSource<B: BatchAbi = CSiftAggBatch> {
    pub next: B::Callback<unsafe extern "C" fn(*mut Self, *mut B) -> bool>,
    pub skip: Option<unsafe extern "C" fn(*mut Self, *const i64, *const bool)>,
    pub fetch: B::Callback<unsafe extern "C" fn(*mut Self, u64, *const i16, i32, *mut B::Datum, *mut bool) -> bool>,
    pub close: B::Callback<unsafe extern "C" fn(*mut Self)>,
    pub _pad: [u64; 2],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PsCol {
    pub r#type: u32,
    pub esz: usize,
    pub typid: u32,
    pub collid: u32,
    pub typlen: i16,
    pub typbyval: bool,
    pub cmp_set: bool,
    pub cmp_fn: *mut c_void,
    pub data: *mut u8,
    pub valid: *mut u8,
}
#[repr(C)]
#[derive(Debug)]
pub struct PsChunk {
    pub next: *mut PsChunk,
    pub used: usize,
}
#[repr(C)]
#[derive(Debug)]
pub struct CPartSort {
    pub src: CSiftAggSource,
    pub in_src: *mut CSiftAggSource,
    pub cx: *mut HostMemCtx,
    pub part_mem: *mut HostMemCtx,
    pub spec: CSiftWinPsSpec,
    pub ib: CSiftAggBatch,
    pub ipos: u16,
    pub ib_live: bool,
    pub eof: bool,
    pub col: [PsCol; SIFT_AGG_MAX_COLS],
    pub(super) tag: PgSlice<u64>,
    pub n: u32,
    pub cap: u32,
    pub row_bytes: u64,
    pub bytes: u64,
    pub chunks: *mut PsChunk,
    pub sp: *mut c_void,
    pub bcx: *mut HostMemCtx,
    pub(super) ostate: [PgSlice<u8>; SIFT_AGG_MAX_COLS],
    pub speer: *mut [i64; VEC_LEN],
    pub spill_peer: *mut *mut i64,
    pub(super) perm: PgSlice<u32>,
    peer: PgSlice<PgSlice<i64>>,
    pub opos: u32,
    pub part_no: i64,
    pub(super) ovec: PgSlice<CSiftVec>,
    pub(super) obuf: PgSlice<*mut u8>,
    ovalid: PgSlice<[u64; VEC_WORDS]>,
    onan: PgSlice<[u64; VEC_WORDS]>,
    pub otag: [u64; VEC_LEN],
}
impl CPartSort {
    pub(super) fn peer_mut(&mut self, k: usize) -> &mut [i64] {
        &mut self.peer[k]
    }
    pub(super) fn seal_column(&mut self, c: usize, m: u16) -> Result<(), sift_host::SiftError> {
        let valid = &mut self.ovalid[c];
        let nan = &mut self.onan[c];
        valid.fill(0);
        nan.fill(0);
        let mut has_nan = false;
        for (i, &st) in self.ostate[c][..m as usize].iter().enumerate() {
            if st == SIFT_CELL_STATE_VALUE {
                valid[i >> 6] |= 1u64 << (i & 63);
            } else if st == SIFT_CELL_STATE_NAN {
                nan[i >> 6] |= 1u64 << (i & 63);
                has_nan = true;
            }
        }
        let v = unsafe {
            CSiftVec::from_parts(CSiftVecParts {
                data: self.obuf[c],
                valid: valid.as_mut_ptr(),
                nan: if has_nan { nan.as_mut_ptr() } else { ptr::null_mut() },
                len: m,
                all_valid: false,
                dense: true,
                r#type: self.col[c].r#type,
                scale: self.spec.scale[c],
                ..Default::default()
            })
        }?;
        self.ovec[c] = v;
        Ok(())
    }
    pub(super) fn synthetic_column(
        &mut self,
        slot: usize,
        m: u16,
        peers: Option<&[i64]>,
    ) -> Result<(), sift_host::SiftError> {
        let mu = m as usize;
        let out_ptr: *mut i64 = self.obuf[slot].cast();
        // SAFETY: `obuf[slot]` holds `VEC_LEN` `i64` elements allocated in `alloc_output_bufs`.
        let out = unsafe { sift_pg_base::guard::opt_slice_mut(out_ptr, mu) };
        match peers {
            None => out.fill(self.part_no),
            Some(p) => out.copy_from_slice(&p[..mu]),
        }
        let v = unsafe {
            CSiftVec::from_parts(CSiftVecParts {
                data: out_ptr.cast(),
                valid: ptr::null_mut(),
                len: m,
                all_valid: true,
                dense: true,
                r#type: SVEC_I64,
                ..Default::default()
            })
        }?;
        self.ovec[slot] = v;
        Ok(())
    }
    pub(super) fn memory_batch(&mut self) -> Result<u16, sift_host::SiftError> {
        let m = (self.n - self.opos).min(VEC_LEN as u32) as u16;
        let (nc, no, opos, mu) = (self.spec.ncols as usize, self.spec.n_ord as usize, self.opos as usize, m as usize);
        for c in 0..nc {
            let (esz, src_data, src_valid, dst_data) =
                (self.col[c].esz, self.col[c].data, self.col[c].valid, self.obuf[c]);
            for i in 0..mu {
                let row = self.perm[opos + i] as usize;
                // SAFETY: `src_data`/`src_valid` hold `self.cap` rows and `dst_data` holds `VEC_LEN` rows.
                unsafe {
                    sift_pg_base::guard::copy_opt(src_data.add(row * esz), dst_data.add(i * esz), esz);
                    self.ostate[c][i] = *src_valid.add(row);
                }
            }
            self.seal_column(c, m)?;
        }
        for k in 0..no {
            let mut pbuf = [0i64; VEC_LEN];
            pbuf[..mu].copy_from_slice(&self.peer[k][opos..opos + mu]);
            self.synthetic_column(nc + 1 + k, m, Some(&pbuf[..mu]))?;
        }
        for i in 0..mu {
            self.otag[i] = self.tag[self.perm[opos + i] as usize];
        }
        self.opos += u32::from(m);
        Ok(m)
    }
    pub(super) fn alloc_output_bufs(
        &mut self,
        cx: sift_pg_base::pg::McxtRef<'_>,
        nc: usize,
        no: usize,
    ) -> Result<(), sift_host::SiftError> {
        use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
        let cx_p = cx.as_ptr();
        let nout = nc + 1 + no;
        unsafe {
            self.spill_peer = crate::abi::vec::allocate(cx_p, (no * size_of::<*mut i64>()).max(1), 8, false)?.cast();
            self.speer = crate::abi::vec::allocate(cx_p, (no * size_of::<[i64; VEC_LEN]>()).max(1), 8, false)?.cast();
        }
        self.peer = PgSlice::alloc(cx, no, 0, 8)?;
        self.ovec = PgSlice::alloc(cx, nout, 0, 8)?;
        self.obuf = PgSlice::alloc(cx, nout, 0, 8)?;
        self.ovalid = PgSlice::alloc(cx, nout, 0, 8)?;
        self.onan = PgSlice::alloc(cx, nout, 0, 8)?;
        for c in 0..nc {
            self.ostate[c] = PgSlice::alloc(cx, VEC_LEN, 0, 1)?;
        }
        for i in 0..nout {
            let esz = if i < nc { self.col[i].esz } else { 8 };
            self.obuf[i] =
                unsafe { crate::abi::vec::allocate(cx_p, esz * VEC_LEN + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?.cast() };
        }
        Ok(())
    }
    pub(super) fn free_buffers(&mut self) {
        let (nc, no) = (self.spec.ncols as usize, self.spec.n_ord as usize);
        unsafe {
            if self.cap > 0 {
                for col in self.col.iter().take(nc) {
                    sift_host_free(col.data);
                    sift_host_free(col.valid);
                }
            }
            for &b in &*self.obuf {
                sift_host_free(b);
            }
            sift_host_free(self.spill_peer);
            sift_host_free(self.speer);
        }
        for k in 0..no {
            self.peer[k].free();
        }
        for c in 0..nc {
            self.ostate[c].free();
        }
        self.tag.free();
        self.perm.free();
        self.peer.free();
        self.ovec.free();
        self.obuf.free();
        self.ovalid.free();
        self.onan.free();
    }
}
pub use crate::common::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
pub use crate::leaf::{
    sift_r3_datum_copy_in, sift_r3_datum_size, sift_r3_ps_collate_is_c, sift_r3_ps_datum_cmp, sift_r3_ps_spill_begin,
    sift_r3_ps_spill_end, sift_r3_ps_spill_read, sift_r3_ps_spill_sort, sift_r3_ps_src_close, sift_r3_ps_src_next,
    sift_r3_ps_varstr_cmp, sift_r3_ps_vtable,
};
pub fn sift_win_ps_elem_size(t: u32) -> usize {
    match t {
        SVEC_BOOL => 1,
        SVEC_I32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
        SVEC_NUM128 => 16,
        _ => size_of::<CSiftStrView>(),
    }
}
pub fn sift_win_ps_type_ok(t: u32) -> bool {
    matches!(t, SVEC_I32 | SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_NUM128 | SVEC_STRVIEW | SVEC_BOOL | SVEC_DATUM)
}
pub fn sv_cmp(a: &CSiftStrView, b: &CSiftStrView, collid: u32) -> Result<i32, sift_host::SiftError> {
    unsafe {
        if collid != 0 && !sift_r3_ps_collate_is_c(collid) {
            let c = sift_r3_ps_varstr_cmp(a.as_ptr(), a.len as i32, b.as_ptr(), b.len as i32, collid)?;
            return Ok(i32::from(c > 0) - i32::from(c < 0));
        }
        Ok(a.as_bytes().cmp(b.as_bytes()) as i32)
    }
}
pub fn cell_cmp(c: &PsCol, i: usize, j: usize, collid: u32) -> Result<i32, sift_host::SiftError> {
    unsafe {
        match c.r#type {
            SVEC_BOOL => Ok(i32::from(*c.data.add(i) != 0) - i32::from(*c.data.add(j) != 0)),
            SVEC_I32 => {
                let (a, b) =
                    (c.data.cast::<i32>().add(i).read_unaligned(), c.data.cast::<i32>().add(j).read_unaligned());
                Ok(i32::from(a > b) - i32::from(a < b))
            }
            SVEC_F64 => {
                Ok(f8_cmp(c.data.cast::<f64>().add(i).read_unaligned(), c.data.cast::<f64>().add(j).read_unaligned()))
            }
            SVEC_NUM128 => {
                let (ra, rb) = (
                    c.data.cast::<[u64; 2]>().add(i).read_unaligned(),
                    c.data.cast::<[u64; 2]>().add(j).read_unaligned(),
                );
                let a = ((ra[1] as i64 as i128) << 64) | i128::from(ra[0]);
                let b = ((rb[1] as i64 as i128) << 64) | i128::from(rb[0]);
                Ok(i32::from(a > b) - i32::from(a < b))
            }
            SVEC_STRVIEW => sv_cmp(
                &c.data.cast::<CSiftStrView>().add(i).read_unaligned(),
                &c.data.cast::<CSiftStrView>().add(j).read_unaligned(),
                collid,
            ),
            SVEC_DATUM => {
                let r = sift_r3_ps_datum_cmp(
                    c.cmp_fn.cast(),
                    collid,
                    c.data.cast::<u64>().add(i).read_unaligned(),
                    c.data.cast::<u64>().add(j).read_unaligned(),
                )?;
                Ok(i32::from(r > 0) - i32::from(r < 0))
            }
            _ => {
                let (a, b) =
                    (c.data.cast::<i64>().add(i).read_unaligned(), c.data.cast::<i64>().add(j).read_unaligned());
                Ok(i32::from(a > b) - i32::from(a < b))
            }
        }
    }
}
pub fn key_cmp(ps: &CPartSort, k: &CSiftWinPsKey, i: usize, j: usize) -> Result<i32, sift_host::SiftError> {
    let c = &ps.col[k.slot as usize];
    let (si, sj) = unsafe { (*c.valid.add(i), *c.valid.add(j)) };
    if si == SIFT_CELL_STATE_NULL || sj == SIFT_CELL_STATE_NULL {
        return Ok(if si == sj {
            0
        } else if (si == SIFT_CELL_STATE_NULL) == k.nulls_first {
            -1
        } else {
            1
        });
    }
    let r = if si != sj {
        if si == SIFT_CELL_STATE_NAN { 1 } else { -1 }
    } else if si == SIFT_CELL_STATE_NAN {
        0
    } else {
        cell_cmp(c, i, j, k.collid)?
    };
    Ok(if k.desc { -r } else { r })
}
pub fn resize(ps: &mut CPartSort, cap: u32) -> Result<(), sift_host::SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    unsafe {
        let cap_u = cap as usize;
        let fresh = ps.cap == 0;
        let grow = |old: *mut u8, bytes: usize, align: usize| -> Result<*mut u8, sift_host::SiftError> {
            if fresh {
                crate::common::pg_alloc_bytes(ps.cx, bytes, align, false)
            } else {
                crate::common::pg_realloc_bytes(old, bytes)
            }
        };

        for c in 0..(ps.spec.ncols as usize) {
            let pc = &mut ps.col[c];
            pc.data = grow(pc.data.cast(), pc.esz * cap_u, align_of::<CSiftStrView>())?.cast();
            pc.valid = grow(pc.valid.cast(), cap_u, 1)?.cast();
        }
        let cx_ref = McxtRef::from_raw(ps.cx);
        ps.tag.realloc(cx_ref, cap_u, 8)?;
        ps.perm.realloc(cx_ref, cap_u, 4)?;
        for k in 0..(ps.spec.n_ord as usize) {
            ps.peer[k].realloc(cx_ref, cap_u, 8)?;
        }
        ps.cap = cap;

        Ok(())
    }
}
pub fn arena_copy(ps: &mut CPartSort, bytes: &[u8]) -> Result<*const u8, sift_host::SiftError> {
    let len_u = bytes.len();
    unsafe {
        let mut ch = ps.chunks;
        if ch.is_null() || (*ch).used + len_u > PS_CHUNK {
            let hdr = size_of::<PsChunk>();
            let need = (hdr + PS_CHUNK).max(hdr + len_u);
            if need > PG_MAX_ALLOC_SIZE {
                return Err(sift_host::SiftError::limit("a value of a row of a window exceeds 1 GB", ""));
            }
            ch = crate::common::pg_alloc_bytes(ps.cx, need, 8, false)?.cast::<PsChunk>();
            (*ch).next = ps.chunks;
            (*ch).used = 0;
            ps.chunks = ch;
        }
        let dst = ch.cast::<u8>().add(size_of::<PsChunk>() + (*ch).used);
        sift_pg_base::guard::copy_opt(bytes.as_ptr(), dst, len_u);
        (*ch).used += len_u;
        Ok(dst)
    }
}
pub unsafe fn free_chunks(mut ch: *mut PsChunk) {
    unsafe {
        while !ch.is_null() {
            let next = (*ch).next;
            sift_host_free(ch);
            ch = next;
        }
    }
}
pub fn release_chunks(ps: &mut CPartSort) {
    unsafe {
        free_chunks(ps.chunks);
        ps.chunks = ptr::null_mut();
        sift_r3_mcxt_reset(ps.part_mem);
    }
}
