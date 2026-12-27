use super::{cb_call_bytes, cb_call_unit, cb_missing, cb_status_ok};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::pos_driver::{
    KeySpoolHost, KeySpoolReader, PosCache, PosIoHost, PosMeta, PosReaderState,
    filter_phrase_group, keyspool_add_all, keyspool_encode_list,
};
use sift_host::SiftError;
use sift_pg_core::bm25::simd::SiftGrp;
#[derive(Debug)]
pub struct RsKeySpoolRead(KeySpoolReader);
#[derive(Debug)]
pub struct RsPosCache(PosCache);
#[derive(Debug)]
pub struct RsPosReader(PosReaderState);
#[derive(Copy, Clone, Debug)]
pub struct SiftKeySpoolOps {
    pub spool_write:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub spool_read:
        Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub spool_rewind: Option<unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus>,
    pub spool_len: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub sw_write:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub tf_rewind: Option<unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus>,
    pub tf_read:
        Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub out_write:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPosIoOps {
    pub read_pos: Option<
        unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub on_ckpt_bytes: Option<unsafe extern "C" fn(u64)>,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPosMetaC {
    pub post_off: u64,
    pub poslen: u64,
    pub df: u32,
    pub nck: u32,
    pub flags: u8,
}
impl From<SiftPosMetaC> for PosMeta {
    fn from(m: SiftPosMetaC) -> Self {
        Self {
            post_off: m.post_off,
            poslen: m.poslen,
            df: m.df,
            nck: m.nck,
            flags: m.flags,
        }
    }
}
struct KsAdapter {
    ctx: *mut c_void,
    ops: SiftKeySpoolOps,
}
impl KeySpoolHost for KsAdapter {
    fn spool_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let cb = self.ops.spool_write.ok_or_else(|| SiftError::Invariant {
            msg: "missing spool_write".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        let st = unsafe { cb(self.ctx, data.as_ptr(), data.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }
    fn spool_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self.ops.spool_read.ok_or_else(|| SiftError::Invariant {
            msg: "missing spool_read".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        let st = unsafe { cb(self.ctx, dst.as_mut_ptr(), dst.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }
    fn spool_rewind(&mut self) -> Result<(), SiftError> {
        cb_call_unit(self.ops.spool_rewind, self.ctx, "spool_rewind")
    }
    fn spool_len(&self) -> u64 {
        match self.ops.spool_len {
            Some(cb) => unsafe { cb(self.ctx) },
            None => 0,
        }
    }
    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        cb_call_bytes(self.ops.sw_write, self.ctx, data, "sw_write")
    }
    fn tf_restarts_rewind(&mut self) -> Result<(), SiftError> {
        cb_call_unit(self.ops.tf_rewind, self.ctx, "tf_rewind")
    }
    fn tf_restarts_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self.ops.tf_read.ok_or_else(|| cb_missing("tf_read"))?;
        let mut eb = SiftErrBuf::default();
        cb_status_ok(
            unsafe { cb(self.ctx, dst.as_mut_ptr(), dst.len(), &mut eb) },
            &eb,
        )
    }
    fn out_restarts_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let cb = self.ops.out_write.ok_or_else(|| SiftError::Invariant {
            msg: "missing out_write".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        let st = unsafe { cb(self.ctx, data.as_ptr(), data.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }
}
struct PosAdapter {
    ctx: *mut c_void,
    ops: SiftPosIoOps,
}
impl PosIoHost for PosAdapter {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self.ops.read_pos.ok_or_else(|| SiftError::Invariant {
            msg: "missing read_pos".to_owned(),
        })?;
        let mut eb = SiftErrBuf::default();
        let st = unsafe { cb(self.ctx, off, dst.as_mut_ptr(), dst.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }
    fn on_ckpt_bytes(&mut self, bytes: u64) {
        if let Some(cb) = self.ops.on_ckpt_bytes {
            unsafe { cb(bytes) };
        }
    }
}
/* ---- KeySpool FFI ---- */
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_ks_add(
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    keys: *const u64,
    n: u32,
    last_io: *mut u64,
    maxoff_io: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let (ops_v, ks, last, maxoff) = unsafe {
        (
            *ops,
            opt_slice(keys, n as usize),
            &mut *last_io,
            &mut *maxoff_io,
        )
    };
    let mut host = KsAdapter { ctx, ops: ops_v };
    keyspool_add_all(&mut host, ks, last, maxoff)
}
pub unsafe fn sift_rs_ks_read_open(
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    n: u32,
    out: *mut *mut RsKeySpoolRead,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ops_v = *ops;
        let mut host = KsAdapter { ctx, ops: ops_v };
        let r = KeySpoolReader::open(&mut host, n)?;
        *out = Box::into_raw(Box::new(RsKeySpoolRead(r)));
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_ks_read_drop(r: *mut RsKeySpoolRead) {
    if !r.is_null() {
        drop(unsafe { Box::from_raw(r) });
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_ks_read_group(
    r: *mut RsKeySpoolRead,
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    keys_out: *mut u64,
    keys_cap: u32,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (rdr, ops_v, out_s) = (
            &mut (*r).0,
            *ops,
            opt_slice_mut(keys_out, keys_cap as usize),
        );
        let mut host = KsAdapter { ctx, ops: ops_v };
        let k = rdr.next_group(&mut host, out_s)?;
        *n_out = k as u32;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_ks_encode_list(
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    n: u32,
    maxoff: u32,
    write_sw: bool,
    has_tf_restarts: bool,
    has_out_restarts: bool,
    len_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ops_v = *ops;
        let mut host = KsAdapter { ctx, ops: ops_v };
        let len = keyspool_encode_list(
            &mut host,
            n,
            maxoff,
            write_sw,
            has_tf_restarts,
            has_out_restarts,
        )?;
        *len_out = len;
        Ok(())
    }
}
/* ---- PosCache & PosReader FFI ---- */
pub extern "C" fn sift_rs_pos_cache_new() -> *mut RsPosCache {
    Box::into_raw(Box::new(RsPosCache(PosCache::default())))
}
pub unsafe extern "C" fn sift_rs_pos_cache_drop(c: *mut RsPosCache) {
    if !c.is_null() {
        drop(unsafe { Box::from_raw(c) });
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_pos_get(
    cache: *mut RsPosCache,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    meta: *const SiftPosMetaC,
    inline_pos: *const u8,
    rank: u32,
    reserve_cb: Option<unsafe extern "C" fn(*mut c_void, u32) -> *mut u32>,
    out_arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pc, ops_v, m) = (&mut (*cache).0, *ops, PosMeta::from(*meta));
        let inl = if (m.flags & 0x02) != 0 {
            opt_slice(inline_pos, m.poslen as usize)
        } else {
            &[]
        };
        let mut host = PosAdapter { ctx, ops: ops_v };
        let mut tmp = Vec::new();
        pc.positions(&mut host, m, inl, rank, &mut tmp)?;
        let cb = reserve_cb.ok_or_else(|| SiftError::Invariant {
            msg: "missing reserve_cb".to_owned(),
        })?;
        let dst = cb(out_arg, tmp.len() as u32);
        if !tmp.is_empty() && !dst.is_null() {
            sift_pg_base::guard::write_slice(dst, tmp.as_ref());
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_pr_open(
    meta: *const SiftPosMetaC,
    inline_pos: *const u8,
) -> *mut RsPosReader {
    unsafe {
        let m = PosMeta::from(*meta);
        let inl = if (m.flags & 0x02) != 0 {
            opt_slice(inline_pos, m.poslen as usize)
        } else {
            &[]
        };
        Box::into_raw(Box::new(RsPosReader(PosReaderState::open(m, inl))))
    }
}
pub unsafe extern "C" fn sift_rs_pr_drop(r: *mut RsPosReader) {
    if !r.is_null() {
        drop(unsafe { Box::from_raw(r) });
    }
}
pub unsafe fn sift_rs_pr_next(
    r: *mut RsPosReader,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pr, ops_v) = (&mut (*r).0, *ops);
        let mut host = PosAdapter { ctx, ops: ops_v };
        let rec = pr.next_record(&mut host)?;
        *ptr_out = rec.as_ptr();
        *len_out = rec.len() as u32;
        Ok(())
    }
}
pub unsafe fn sift_rs_pr_record(
    r: *mut RsPosReader,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    rank: u32,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pr, ops_v) = (&mut (*r).0, *ops);
        let mut host = PosAdapter { ctx, ops: ops_v };
        let rec = pr.record_at(&mut host, rank)?;
        *ptr_out = rec.as_ptr();
        *len_out = rec.len() as u32;
        Ok(())
    }
}
pub unsafe fn sift_rs_pr_ckpt_ok(
    r: *const RsPosReader,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    rank: u32,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pr, ops_v) = (&(*r).0, *ops);
        let mut host = PosAdapter { ctx, ops: ops_v };
        let ok = pr.ckpt_ok(&mut host, rank)?;
        *ok_out = ok;
        Ok(())
    }
}
pub unsafe fn sift_rs_pr_rest(r: *const RsPosReader) -> u64 {
    unsafe { (*r).0.rest() }
}
/* ---- Phrase Group Filter FFI ---- */
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_phrase_filter_group(
    g: *const SiftGrp,
    dst_buf: *mut u8,
    pred_try: Option<
        unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    >,
    pred_arg: *mut c_void,
    out_grp: *mut SiftGrp,
    matched_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gr = &*g;
        let cb = pred_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing pred_try".to_owned(),
        })?;
        let np: usize = gr.pages.iter().map(|w| w.count_ones() as usize).sum();
        let bytes = np * (gr.w as usize);
        let (src, dst) = (opt_slice(gr.off, bytes), opt_slice_mut(dst_buf, bytes));
        let res = filter_phrase_group(gr.pages, gr.w as usize, src, dst, |page, off| {
            let (mut ok, mut eb) = (false, SiftErrBuf::default());
            let st = cb(pred_arg, page, off, &mut ok, &mut eb);
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
            Ok(ok)
        })?;
        match res {
            Some(pages) => {
                *out_grp = SiftGrp {
                    gid: gr.gid,
                    w: gr.w,
                    base: 0,
                    n: 0,
                    pages,
                    off: dst_buf,
                };
                *matched_out = true;
            }
            None => *matched_out = false,
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_phrase_match_eval(
    ctx: *mut c_void,
    nterms: c_int,
    order: *const c_int,
    leaves: *const c_int,
    offs: *const c_int,
    get_pos_try: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            *mut *const u32,
            *mut u32,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    matched_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cb = get_pos_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing get_pos_try".to_owned(),
        })?;
        let nt = nterms.max(0) as usize;
        let ord = opt_slice(order, nt);
        let fetch = |leaf_idx: i32| -> Result<(*const u32, usize), SiftError> {
            let (mut ptr, mut len) = (core::ptr::null(), 0u32);
            let mut eb = SiftErrBuf::default();
            let st = cb(ctx, leaf_idx, &mut ptr, &mut len, &mut eb);
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
            Ok((ptr, len as usize))
        };
        if nt == 2 {
            let i0 = ord[0] as usize;
            let i1 = ord[1] as usize;
            let (l0, l1, oa, ob) = {
                let l0 = *leaves.add(i0);
                let l1 = *leaves.add(i1);
                let oa = if offs.is_null() {
                    i0 as u32
                } else {
                    *offs.add(i0) as u32
                };
                let ob = if offs.is_null() {
                    i1 as u32
                } else {
                    *offs.add(i1) as u32
                };
                (l0, l1, oa, ob)
            };
            let (p0, n0) = fetch(l0)?;
            let (p1, n1) = fetch(l1)?;
            let ok = sift_bm25::posting::phrase::phrase_match2(
                opt_slice(p0, n0),
                oa,
                opt_slice(p1, n1),
                ob,
            );
            *matched_out = ok;
            return Ok(());
        }
        let mut ptrs = Vec::with_capacity(nt);
        let mut lens = Vec::with_capacity(nt);
        let mut ovec = Vec::with_capacity(nt);
        for &oi in ord {
            let i = oi as usize;
            let (leaf, off_v) = {
                let l = *leaves.add(i);
                let o = if offs.is_null() {
                    i as u32
                } else {
                    *offs.add(i) as u32
                };
                (l, o)
            };
            let (p, n) = fetch(leaf)?;
            ptrs.push(p);
            lens.push(n);
            ovec.push(off_v);
        }
        let mut drive = 0usize;
        if nt > 0 && lens[0] > 64 {
            for k in 1..nt {
                if lens[k] < lens[drive] {
                    drive = k;
                }
            }
        }
        let mut slices: Vec<&[u32]> = Vec::with_capacity(nt);
        let mut doffs: Vec<u32> = Vec::with_capacity(nt);
        for s in 0..nt {
            let k = if s == 0 {
                drive
            } else if s - 1 < drive {
                s - 1
            } else {
                s
            };
            slices.push(opt_slice(ptrs[k], lens[k]));
            doffs.push(ovec[k]);
        }
        let mut scratch = vec![0u32; slices.first().map_or(0, |s| s.len())];
        let ok = sift_bm25::posting::phrase::phrase_match_n(&slices, &doffs, &mut scratch);
        *matched_out = ok;
        Ok(())
    }
}
