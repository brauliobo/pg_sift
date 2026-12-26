//! Thin C-ABI shims driving keyspool, position cache/reader, and phrase-group
//! filtering through `#![forbid(unsafe_code)]` `sift_bm25::posting::pos_driver`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::pos_driver::{
    KeySpoolHost, KeySpoolReader, PosCache, PosIoHost, PosMeta, PosReaderState,
    filter_phrase_group, keyspool_add_all, keyspool_encode_list,
};
use sift_host::SiftError;

use super::{cb_call_bytes, cb_call_unit, cb_missing, cb_status_ok};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25_simd::SiftGrp;

/// Opaque Rust handle for `KeySpoolReader`.
#[derive(Debug)]
pub struct RsKeySpoolRead(KeySpoolReader);

/// Opaque Rust handle for per-cursor `PosCache`.
#[derive(Debug)]
pub struct RsPosCache(PosCache);

/// Opaque Rust handle for `PosReaderState`.
#[derive(Debug)]
pub struct RsPosReader(PosReaderState);

/// Host callbacks for keyspool I/O (`src/bm25/bridge/pos.c`).
#[repr(C)]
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

/// Host callbacks for position stream I/O (`src/bm25/bridge/pos.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPosIoOps {
    pub read_pos: Option<
        unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub on_ckpt_bytes: Option<unsafe extern "C" fn(u64)>,
}

/// C-ABI descriptor of a term's position stream (`PosMeta`).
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
        // SAFETY: `cb` wraps C spool write in `R3_TRY`.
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
        // SAFETY: `cb` wraps C spool read in `R3_TRY`.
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
            // SAFETY: non-throwing length query.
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
        // SAFETY: `cb` wraps C spool read in `R3_TRY`.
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
        // SAFETY: `cb` wraps C spool write in `R3_TRY`.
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
        // SAFETY: `cb` wraps C `pos_read` in `R3_TRY`.
        let st = unsafe { cb(self.ctx, off, dst.as_mut_ptr(), dst.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(())
    }

    fn on_ckpt_bytes(&mut self, bytes: u64) {
        if let Some(cb) = self.ops.on_ckpt_bytes {
            // SAFETY: testing stats hook.
            unsafe { cb(bytes) };
        }
    }
}

/* ---- KeySpool FFI ---- */

/// Encodes `keys[..n]` into the keyspool.
///
/// # Safety
/// `ops`, `keys[..n]`, `last_io`, `maxoff_io`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ks_add(
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    keys: *const u64,
    n: u32,
    last_io: *mut u64,
    maxoff_io: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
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
    })
}

/// Opens a `RsKeySpoolRead` rewound to the start of the spool.
///
/// # Safety
/// `ops`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_ks_read_open(
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    n: u32,
    out: *mut *mut RsKeySpoolRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = KsAdapter { ctx, ops: ops_v };
        let r = KeySpoolReader::open(&mut host, n)?;
        // SAFETY: `out` is writable.
        unsafe { *out = Box::into_raw(Box::new(RsKeySpoolRead(r))) };
        Ok(())
    })
}

/// Drops a `RsKeySpoolRead`.
///
/// # Safety
/// `r` must be null or returned by `sift_rs_ks_read_open`.
pub unsafe extern "C" fn sift_rs_ks_read_drop(r: *mut RsKeySpoolRead) {
    if !r.is_null() {
        // SAFETY: `r` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(r) });
    }
}

/// Reads the next superblock group of keys from `RsKeySpoolRead`.
///
/// # Safety
/// `r`, `ops`, `keys_out`, `n_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ks_read_group(
    r: *mut RsKeySpoolRead,
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    keys_out: *mut u64,
    keys_cap: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (rdr, ops_v, out_s) = unsafe {
            (
                &mut (*r).0,
                *ops,
                opt_slice_mut(keys_out, keys_cap as usize),
            )
        };
        let mut host = KsAdapter { ctx, ops: ops_v };
        let k = rdr.next_group(&mut host, out_s)?;
        // SAFETY: `n_out` is writable.
        unsafe { *n_out = k as u32 };
        Ok(())
    })
}

/// Encodes a keyspool as a LIST blob with optional Format 11 restarts.
///
/// # Safety
/// `ops`, `len_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ks_encode_list(
    ctx: *mut c_void,
    ops: *const SiftKeySpoolOps,
    n: u32,
    maxoff: u32,
    write_sw: bool,
    has_tf_restarts: bool,
    has_out_restarts: bool,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = KsAdapter { ctx, ops: ops_v };
        let len = keyspool_encode_list(
            &mut host,
            n,
            maxoff,
            write_sw,
            has_tf_restarts,
            has_out_restarts,
        )?;
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = len };
        Ok(())
    })
}

/* ---- PosCache & PosReader FFI ---- */

/// Allocates a `RsPosCache`.
pub extern "C" fn sift_rs_pos_cache_new() -> *mut RsPosCache {
    Box::into_raw(Box::new(RsPosCache(PosCache::default())))
}

/// Drops a `RsPosCache`.
///
/// # Safety
/// `c` must be null or returned by `sift_rs_pos_cache_new`.
pub unsafe extern "C" fn sift_rs_pos_cache_drop(c: *mut RsPosCache) {
    if !c.is_null() {
        // SAFETY: `c` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(c) });
    }
}

/// Decodes positions for `rank` into a callback-reserved C buffer (`sift_post_positions`).
///
/// # Safety
/// `cache`, `ops`, `meta`, `reserve_cb`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pos_get(
    cache: *mut RsPosCache,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    meta: *const SiftPosMetaC,
    inline_pos: *const u8,
    rank: u32,
    reserve_cb: Option<unsafe extern "C" fn(*mut c_void, u32) -> *mut u32>,
    out_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let (pc, ops_v, m) = unsafe { (&mut (*cache).0, *ops, PosMeta::from(*meta)) };
        let inl = if (m.flags & 0x02) != 0 {
            // SAFETY: `inline_pos` is valid for `poslen` bytes for inline terms.
            unsafe { opt_slice(inline_pos, m.poslen as usize) }
        } else {
            &[]
        };
        let mut host = PosAdapter { ctx, ops: ops_v };
        let mut tmp = Vec::new();
        pc.positions(&mut host, m, inl, rank, &mut tmp)?;
        let cb = reserve_cb.ok_or_else(|| SiftError::Invariant {
            msg: "missing reserve_cb".to_owned(),
        })?;
        // SAFETY: `cb` allocates/reserves `tmp.len()` `u32` slots and sets `out->n`.
        let dst = unsafe { cb(out_arg, tmp.len() as u32) };
        if !tmp.is_empty() && !dst.is_null() {
            // SAFETY: `dst` has `tmp.len()` writable `u32` entries.
            unsafe { ptr::copy_nonoverlapping(tmp.as_ptr(), dst, tmp.len()) };
        }
        Ok(())
    })
}

/// Opens a `RsPosReader`.
///
/// # Safety
/// `meta` (and `inline_pos` when inline) must be valid.
pub unsafe extern "C" fn sift_rs_pr_open(
    meta: *const SiftPosMetaC,
    inline_pos: *const u8,
) -> *mut RsPosReader {
    // SAFETY: `meta` is valid.
    let m = unsafe { PosMeta::from(*meta) };
    let inl = if (m.flags & 0x02) != 0 {
        // SAFETY: `inline_pos` is valid for `poslen` bytes.
        unsafe { opt_slice(inline_pos, m.poslen as usize) }
    } else {
        &[]
    };
    Box::into_raw(Box::new(RsPosReader(PosReaderState::open(m, inl))))
}

/// Drops a `RsPosReader`.
///
/// # Safety
/// `r` must be null or returned by `sift_rs_pr_open`.
pub unsafe extern "C" fn sift_rs_pr_drop(r: *mut RsPosReader) {
    if !r.is_null() {
        // SAFETY: `r` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(r) });
    }
}

/// Reads next position record from `RsPosReader`.
///
/// # Safety
/// `r`, `ops`, `ptr_out`, `len_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_pr_next(
    r: *mut RsPosReader,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r` and `ops` are valid.
        let (pr, ops_v) = unsafe { (&mut (*r).0, *ops) };
        let mut host = PosAdapter { ctx, ops: ops_v };
        let rec = pr.next_record(&mut host)?;
        // SAFETY: output pointers are writable.
        unsafe {
            *ptr_out = rec.as_ptr();
            *len_out = rec.len() as u32;
        }
        Ok(())
    })
}

/// Reads position record at `rank` from `RsPosReader`.
///
/// # Safety
/// `r`, `ops`, `ptr_out`, `len_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_pr_record(
    r: *mut RsPosReader,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    rank: u32,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r` and `ops` are valid.
        let (pr, ops_v) = unsafe { (&mut (*r).0, *ops) };
        let mut host = PosAdapter { ctx, ops: ops_v };
        let rec = pr.record_at(&mut host, rank)?;
        // SAFETY: output pointers are writable.
        unsafe {
            *ptr_out = rec.as_ptr();
            *len_out = rec.len() as u32;
        }
        Ok(())
    })
}

/// Checks checkpoint offset alignment for `rank` (`sift_post_pos_ckpt_ok`).
///
/// # Safety
/// `r`, `ops`, `ok_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_pr_ckpt_ok(
    r: *const RsPosReader,
    ctx: *mut c_void,
    ops: *const SiftPosIoOps,
    rank: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r` and `ops` are valid.
        let (pr, ops_v) = unsafe { (&(*r).0, *ops) };
        let mut host = PosAdapter { ctx, ops: ops_v };
        let ok = pr.ckpt_ok(&mut host, rank)?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// Returns remaining bytes/records (`sift_post_pos_rest`).
///
/// # Safety
/// `r` must be valid.
pub unsafe fn sift_rs_pr_rest(r: *const RsPosReader) -> u64 {
    // SAFETY: `r` is valid.
    unsafe { (*r).0.rest() }
}

/* ---- Phrase Group Filter FFI ---- */

/// Filters a posting group `g` by a doc-level phrase predicate callback into `dst_buf` / `out_grp`.
///
/// # Safety
/// `g`, `dst_buf`, `pred_try`, `out_grp`, `matched_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_phrase_filter_group(
    g: *const SiftGrp,
    dst_buf: *mut u8,
    pred_try: Option<
        unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    >,
    pred_arg: *mut c_void,
    out_grp: *mut SiftGrp,
    matched_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `g` is a valid `SiftGrp`.
        let gr = unsafe { &*g };
        let cb = pred_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing pred_try".to_owned(),
        })?;
        let np: usize = gr.pages.iter().map(|w| w.count_ones() as usize).sum();
        let bytes = np * (gr.w as usize);
        // SAFETY: `gr.off` has `bytes` readable bytes and `dst_buf` has `SIFT_GRP_BYTES`.
        let (src, dst) = unsafe { (opt_slice(gr.off, bytes), opt_slice_mut(dst_buf, bytes)) };
        let res = filter_phrase_group(gr.pages, gr.w as usize, src, dst, |page, off| {
            let mut ok = false;
            let mut eb = SiftErrBuf::default();
            // SAFETY: `cb` wraps C phrase match in `R3_TRY`.
            let st = unsafe { cb(pred_arg, page, off, &mut ok, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
            Ok(ok)
        })?;
        // SAFETY: `out_grp` and `matched_out` are writable.
        unsafe {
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
        }
        Ok(())
    })
}

/// Evaluates a 2-term or N-term phrase match using a zero-longjmp `get_pos_try` callback
/// (`src/bm25/bridge/pos.c:phrase_match`).
///
/// # Safety
/// `order[..nterms]`, `leaves`, `offs` (if non-null), `get_pos_try`, `matched_out`, and `err` must be valid.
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cb = get_pos_try.ok_or_else(|| SiftError::Invariant {
            msg: "missing get_pos_try".to_owned(),
        })?;
        let nt = nterms.max(0) as usize;
        // SAFETY: `order[..nt]` is readable.
        let ord = unsafe { opt_slice(order, nt) };
        let fetch = |leaf_idx: i32| -> Result<(*const u32, usize), SiftError> {
            let mut ptr: *const u32 = core::ptr::null();
            let mut len = 0u32;
            let mut eb = SiftErrBuf::default();
            // SAFETY: `cb` loads positions for `leaf_idx` in `R3_TRY`.
            let st = unsafe { cb(ctx, leaf_idx, &mut ptr, &mut len, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(SiftError::from_err_buf(st, &eb));
            }
            Ok((ptr, len as usize))
        };
        if nt == 2 {
            let i0 = ord[0] as usize;
            let i1 = ord[1] as usize;
            // SAFETY: `leaves[i0]`, `leaves[i1]` and optional `offs` are readable.
            let (l0, l1, oa, ob) = unsafe {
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
            // SAFETY: `p0[..n0]` and `p1[..n1]` are valid position slices.
            let ok = unsafe {
                sift_bm25::posting::phrase::phrase_match2(
                    opt_slice(p0, n0),
                    oa,
                    opt_slice(p1, n1),
                    ob,
                )
            };
            // SAFETY: `matched_out` is writable.
            unsafe { *matched_out = ok };
            return Ok(());
        }
        let mut ptrs = Vec::with_capacity(nt);
        let mut lens = Vec::with_capacity(nt);
        let mut ovec = Vec::with_capacity(nt);
        for &oi in ord {
            let i = oi as usize;
            // SAFETY: `leaves[i]` and optional `offs[i]` are readable.
            let (leaf, off_v) = unsafe {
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
            // SAFETY: `ptrs[k][..lens[k]]` is valid in `PosCtx`.
            slices.push(unsafe { opt_slice(ptrs[k], lens[k]) });
            doffs.push(ovec[k]);
        }
        let mut scratch = vec![0u32; slices.first().map_or(0, |s| s.len())];
        let ok = sift_bm25::posting::phrase::phrase_match_n(&slices, &doffs, &mut scratch);
        // SAFETY: `matched_out` is writable.
        unsafe { *matched_out = ok };
        Ok(())
    })
}
