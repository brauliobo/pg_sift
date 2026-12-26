//! Live C-ABI cutover for `src/col/f2/{dv_join,batch,key_sig,pending,check_objects}.c`,
//! `src/core/f2/walk.c`, and `src/core/f2/manifest/pages.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_KEY_ORDER_MAX;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::Crc32cHasher;
use sift_f2_wire::tags::{
    SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_NO_CRC, SiftSectionTag,
};

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{
    CDv, CDvGran, CPartHeaderData, CPendDelRec, INVALID_BLOCK_NUMBER, pg_alloc, pg_free,
    sift_f2d_part_read_sec_bytes_try, sift_f2d_part_read_sec_try, sift_f2d_xid_cache_init,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartSpec, CSiftPartitionEntry};
use crate::f2d_storage_ffi::part_sec_comp_ffi::sift_rs_part_check_blocked_section;
use crate::f2d_storage_ffi::part_vis_ffi::sift_vis_deleted_cached;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err};
use crate::ffi_guard;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_BATCH_DIRECT;
const SIFT_BATCH_STAGED_SMALL: c_int = 1;
const SIFT_BATCH_STAGED_PUBLISHED: c_int = 2;
const SIFT_BATCH_STAGED_TRIGGERS: c_int = 3;
const SIFT_BATCH_MIN_SLOTS: c_int = 64;
const SIFT_BATCH_RESET_ROWS: u64 = 1024;
const SIFT_BATCH_VBLOCK_ROWS: u64 = 291;
const SIFT_BATCH_STR_CHUNK: usize = 262_144;
use crate::f2::storage::abi::consts::SIFT_PAR_VIEW_MAGIC;
use crate::f2::storage::abi::consts::SIFT_PD_TID_MASK;
use crate::f2::storage::abi::consts::SIFT_PD_TID_SUCC;
const SUM_WINDOW: usize = 1024 * 1024;
#[allow(unused_imports)]
use crate::abi::consts::SEC_SCHEMA;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvJoinIn {
    pub dv: *const CDv,
    pub ngranules: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct CStrArena {
    pub cx: *mut HostMemCtx,
    pub chunks: *mut *mut c_void,
    pub at: *mut u8,
    pub left: usize,
    pub nchunks: usize,
    pub bytes: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWalk {
    pub rel: *mut c_void,
    pub what: *const c_char,
    pub steps: u64,
    pub bound: u64,
}

const _: () = assert!(core::mem::size_of::<CDvJoinIn>() == 16);
const _: () = assert!(core::mem::size_of::<CStrArena>() == 48);

use crate::r3_f2_gp_ffi::f2d_rust_hooks::{
    sift_f2d_dv_settle, sift_f2d_granule_rows, sift_f2d_hash_bytes_u32, sift_f2d_main_nblocks_try,
    sift_f2d_part_sec_len_try, sift_f2d_part_secdir_of, sift_f2d_pdel_idx_chain,
    sift_f2d_pend_del_read_live_try,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::{
    sift_f2d_check_l0_try, sift_f2d_check_objects_try, sift_f2d_key_trusted_gen_read,
    sift_f2d_part_pd_head_try,
};

use crate::f2d_storage_ffi::stor_pg::{sift_f2d_mf_alloc_meta_try, sift_f2d_mf_write_image_try};

/* ---- 1. dv_join.c ---- */

/// # Safety
/// `in_` holds `n` readable `CDvJoinIn` entries; `stripped_out` is writable.
pub(crate) unsafe fn sift_dv_concat_shifted(
    in_: *const CDvJoinIn,
    n: c_int,
    out_gen: u64,
    out_dv_gen: u64,
    strip_horizon: u64,
    stripped_out: *mut u64,
) -> *mut CDv {
    // SAFETY: `stripped_out` is writable.
    unsafe { *stripped_out = 0 };
    if n <= 0 || in_.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `in_` holds `n` entries.
    let inputs = unsafe { slice::from_raw_parts(in_, n as usize) };
    let mut ndirty = 0usize;
    for inp in inputs {
        if !inp.dv.is_null() {
            // SAFETY: `inp.dv` is valid.
            ndirty += unsafe { (*inp.dv).ndirty } as usize;
        }
    }
    if ndirty == 0 {
        return ptr::null_mut();
    }
    // SAFETY: allocates output `SiftDv` and granule array in CurrentMemoryContext.
    let out = unsafe { pg_alloc(ptr::null_mut(), core::mem::size_of::<CDv>(), true) }.cast::<CDv>();
    let gran =
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { pg_alloc(ptr::null_mut(), ndirty * core::mem::size_of::<CDvGran>(), false) }
            .cast::<CDvGran>();
    if out.is_null() || gran.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: initializes `out`.
    let out_ref = unsafe { &mut *out };
    out_ref.part_gen = out_gen;
    out_ref.dv_gen = out_dv_gen;
    out_ref.gran = gran;
    let mut shift = 0u32;
    let mut stripped = 0u64;
    for inp in inputs {
        if !inp.dv.is_null() {
            let mut settled = 0u64;
            // SAFETY: settles deletion vector at `strip_horizon`.
            let s = unsafe { sift_f2d_dv_settle(inp.dv, strip_horizon, &mut settled) };
            stripped = stripped.max(settled);
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let sr = unsafe { &*s };
            for j in 0..(sr.ndirty as usize) {
                // SAFETY: `j < sr.ndirty`.
                let mut g = unsafe { *sr.gran.add(j) };
                if g.ndead == 0 {
                    continue;
                }
                g.granule_id += shift;
                // SAFETY: `out_ref.ndirty < ndirty`.
                unsafe { ptr::write(out_ref.gran.add(out_ref.ndirty as usize), g) };
                out_ref.ndirty += 1;
            }
        }
        shift += inp.ngranules;
    }
    out_ref.ngranules = shift;
    // SAFETY: `stripped_out` is writable.
    unsafe { *stripped_out = stripped };
    if out_ref.ndirty > 0 {
        out
    } else {
        ptr::null_mut()
    }
}

/// # Safety
/// `nrows` and `ndead` each hold `n` readable u64s.
pub(crate) unsafe fn sift_dv_join_sparse(
    nrows: *const u64,
    ndead: *const u64,
    n: c_int,
    dead_pct: c_int,
) -> bool {
    let pct = dead_pct as u64;
    let mut rows = 0u64;
    let mut dead = 0u64;
    for i in 0..(n.max(0) as usize) {
        // SAFETY: `i < n`.
        let r = unsafe { *nrows.add(i) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let d = unsafe { *ndead.add(i) };
        if d * 100 >= r * pct {
            return false;
        }
        rows += r;
        dead += d;
    }
    dead * 100 < rows * pct
}

/// # Safety
/// `nrows` and `ndead` each hold `n` readable u64s.
pub(crate) unsafe fn sift_dv_join_keeps_sketch(
    nrows: *const u64,
    ndead: *const u64,
    n: c_int,
) -> bool {
    let mut rows = 0u64;
    let mut dead = 0u64;
    for i in 0..(n.max(0) as usize) {
        // SAFETY: `i < n`.
        rows += unsafe { *nrows.add(i) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        dead += unsafe { *ndead.add(i) };
    }
    dead * 100 <= rows
}

/* ---- 2. batch.c ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_batch_route(nslots: c_int, published: bool, row_triggers: bool) -> c_int {
    if published {
        SIFT_BATCH_STAGED_PUBLISHED
    } else if row_triggers {
        SIFT_BATCH_STAGED_TRIGGERS
    } else if nslots < SIFT_BATCH_MIN_SLOTS {
        SIFT_BATCH_STAGED_SMALL
    } else {
        SIFT_BATCH_DIRECT
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_batch_flush_rows(budget_bytes: u64, row_bytes: u64) -> u32 {
    // SAFETY: reads F2 granule row target.
    let granule = unsafe { sift_f2d_granule_rows() };
    let mut rows = budget_bytes / row_bytes.max(1);
    if rows >= granule {
        rows -= rows % granule;
    }
    let floor = (2 * granule).min(rows.max(SIFT_BATCH_RESET_ROWS));
    rows.max(floor).min(8 * granule) as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_batch_row_bytes(ncols: c_int, nstr: c_int, string_bytes: u32) -> u64 {
    60 + (ncols as u64) * 18 + (nstr as u64) * (u64::from(string_bytes) + 1)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_batch_vblocks(nrows: u64, unit: u64) -> u64 {
    let blocks = nrows.div_ceil(SIFT_BATCH_VBLOCK_ROWS);
    blocks.div_ceil(unit) * unit
}

/// # Safety
/// `a` is writable; `cx` is a valid PostgreSQL `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_str_arena_init(a: *mut CStrArena, cx: *mut HostMemCtx) {
    // SAFETY: `a` is writable.
    unsafe {
        *a = CStrArena {
            cx,
            chunks: ptr::null_mut(),
            at: ptr::null_mut(),
            left: 0,
            nchunks: 0,
            bytes: 0,
        };
    }
}

unsafe fn arena_chunk_alloc(a: &mut CStrArena, payload: usize) -> *mut u8 {
    // SAFETY: allocates linked chunk in `a.cx` (8-byte header + payload).
    let c = unsafe { pg_alloc(a.cx, 8 + payload, false) }.cast::<*mut c_void>();
    // SAFETY: links new chunk at head of `a.chunks`.
    unsafe {
        *c = a.chunks.cast::<c_void>();
        a.chunks = c;
        a.nchunks += 1;
        c.cast::<u8>().add(8)
    }
}

/// # Safety
/// `a` is initialized and `s` holds `len` readable bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_str_arena_copy(
    a: *mut CStrArena,
    s: *const c_char,
    len: u32,
) -> *mut c_char {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let need = (len as usize) + 1;
    let p = if need > SIFT_BATCH_STR_CHUNK / 4 {
        // SAFETY: allocates dedicated oversized chunk.
        unsafe { arena_chunk_alloc(ar, need) }
    } else {
        if ar.left < need {
            // SAFETY: allocates fresh slab chunk.
            ar.at = unsafe { arena_chunk_alloc(ar, SIFT_BATCH_STR_CHUNK) };
            ar.left = SIFT_BATCH_STR_CHUNK;
        }
        let cur = ar.at;
        // SAFETY: advances bump pointer by `need <= ar.left`.
        ar.at = unsafe { ar.at.add(need) };
        ar.left -= need;
        cur
    };
    if len > 0 && !s.is_null() {
        // SAFETY: copies `len` string bytes.
        unsafe { ptr::copy_nonoverlapping(s.cast::<u8>(), p, len as usize) };
    }
    // SAFETY: NUL-terminates copied string.
    unsafe { *p.add(len as usize) = 0 };
    ar.bytes += need;
    p.cast::<c_char>()
}

/// # Safety
/// `a` is initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_str_arena_free(a: *mut CStrArena) {
    // SAFETY: walks linked list of chunks and frees each.
    let ar = unsafe { &mut *a };
    let mut c = ar.chunks;
    while !c.is_null() {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let next = unsafe { (*c).cast::<*mut c_void>() };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { pg_free(c.cast::<c_void>()) };
        c = next;
    }
    let cx = ar.cx;
    *ar = CStrArena {
        cx,
        chunks: ptr::null_mut(),
        at: ptr::null_mut(),
        left: 0,
        nchunks: 0,
        bytes: 0,
    };
}

/* ---- 3. key_sig.c ---- */

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct KeyCol {
    attnum: i16,
    flags: u8,
    pad: u8,
}

fn compute_key_sig(cols: &[KeyCol]) -> u32 {
    // SAFETY: calls PG `hash_bytes`.
    let h =
        unsafe { sift_f2d_hash_bytes_u32(cols.as_ptr().cast::<u8>(), (cols.len() * 4) as c_int) };
    if h != 0 { h } else { 1 }
}

/// # Safety
/// `spec` points to a readable `SiftPartSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_spec_key_sig(spec: *const c_void) -> u32 {
    if spec.is_null() {
        return 0;
    }
    // SAFETY: `spec` points to a valid `SiftPartSpec`.
    let sp = unsafe { &*spec.cast::<CSiftPartSpec>() };
    let col_ids = sp.col_ids.cast::<u8>();
    if col_ids.is_null() {
        return 0;
    }
    let nsort = sp.nsort.max(0) as usize;
    let sort_cols = sp.sort_cols;
    let sort_flags = sp.sort_flags;
    let mut cols = [KeyCol::default(); SIFT_KEY_ORDER_MAX];
    for (k, slot) in cols
        .iter_mut()
        .enumerate()
        .take(nsort.min(SIFT_KEY_ORDER_MAX))
    {
        // SAFETY: `sort_cols[k]` indexes `col_ids` (stride 8, `attnum` at offset 0).
        let sc = usize::from(unsafe { *sort_cols.add(k) });
        // SAFETY: `col_ids[sc].attnum` is `i16` at offset 0 of 8-byte `SiftPartColIdentity`.
        let attnum = unsafe { ptr::read_unaligned(col_ids.add(sc * 8).cast::<i16>()) };
        let flags = sort_flags[k];
        *slot = KeyCol {
            attnum,
            flags,
            pad: 0,
        };
    }
    compute_key_sig(&cols[..nsort.min(SIFT_KEY_ORDER_MAX)])
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_part_key_sig`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_part_key_sig`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_key_sig(p_0: *mut c_void, p_1: *const c_void) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_rs_f2_part_key_sig(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_part_key_sig(
    rel: *mut c_void,
    part: *const c_void,
    sig_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `sig_out` is writable.
        unsafe { *sig_out = 0 };
        let mut raw: *mut c_void = ptr::null_mut();
        let mut len = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads `SEC_SCHEMA`.
        let st =
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { sift_f2d_part_read_sec_try(rel, part, SEC_SCHEMA, &mut len, &mut raw, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if raw.is_null() {
            return Ok(());
        }
        let res = (|| -> Result<u32, sift_host::SiftError> {
            let schema = raw.cast::<u8>();
            // SAFETY: reads schema header `[ncols, flags_nsort]`.
            let h0 = unsafe { ptr::read_unaligned(schema.cast::<u16>()) };
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let h1 = unsafe { ptr::read_unaligned(schema.add(2).cast::<u16>()) };
            let mut nids: c_int = 0;
            let mut ids_ptr: *const c_void = ptr::null();
            let mut ieb = SiftErrBuf::zeroed();
            // SAFETY: parses schema column identities (attnum array stride 8).
            let ist = unsafe {
                crate::r3_tbl2_ffi::tbl_ddl::sift_rs_tbl_f2_schema_identities(
                    schema.cast(),
                    len,
                    &mut nids,
                    &mut ids_ptr,
                    &mut ieb,
                )
            };
            if ist != SiftStatus::Ok {
                return Err(err_from_buf(ist, &ieb));
            }
            let ids = ids_ptr.cast::<i16>();
            if ids.is_null() {
                return Ok(0);
            }
            let nsort = usize::from(h1 & 0x00FF);
            if nsort > SIFT_KEY_ORDER_MAX {
                return Err(corrupt_err(format!(
                    "The schema section of a part sorts by {nsort} columns."
                )));
            }
            let sort_off = (4 + usize::from(h0) + 1) & !1usize;
            // SAFETY: `sort_off` lies inside schema section.
            let sort = unsafe { schema.add(sort_off) };
            let mut cols = [KeyCol::default(); SIFT_KEY_ORDER_MAX];
            for (k, slot) in cols.iter_mut().enumerate().take(nsort) {
                // SAFETY: reads `uint16` sort col index and trailing `uint8` flag.
                let c = unsafe { ptr::read_unaligned(sort.add(k * 2).cast::<u16>()) } as usize;
                if c >= nids as usize {
                    return Err(corrupt_err(
                        "The schema section of a part sorts by a column it does not have.",
                    ));
                }
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let attnum =
                    unsafe { ptr::read_unaligned(ids.cast::<u8>().add(c * 8).cast::<i16>()) };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let flags = unsafe { *sort.add(nsort * 2 + k) };
                *slot = KeyCol {
                    attnum,
                    flags,
                    pad: 0,
                };
            }
            Ok(compute_key_sig(&cols[..nsort]))
        })();
        // SAFETY: frees `SEC_SCHEMA` buffer.
        unsafe { pg_free(raw) };
        let sig = res?;
        // SAFETY: `sig_out` is writable.
        unsafe { *sig_out = sig };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_key_trusted_gen`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_key_trusted_gen`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_trusted_gen(p_0: *mut c_void, p_1: u32) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_rs_f2_key_trusted_gen(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_key_trusted_gen(
    rel: *mut c_void,
    sig: u32,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if sig == 0 {
            // SAFETY: `gen_out` is writable.
            unsafe { *gen_out = 0 };
            return Ok(());
        }
        let mut active_hash = 0u32;
        let mut change_gen = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads active key order hash and change gen from meta page.
        let st =
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { sift_f2d_key_trusted_gen_read(rel, &mut active_hash, &mut change_gen, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let out = if active_hash == 0 {
            0
        } else if active_hash == sig {
            change_gen
        } else {
            u64::MAX
        };
        // SAFETY: `gen_out` is writable.
        unsafe { *gen_out = out };
        Ok(())
    })
}

/* ---- 4. pending.c ---- */

unsafe fn collect_unsorted_pending_dead(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    snap: *const c_void,
) -> Result<Option<Vec<u64>>, sift_host::SiftError> {
    if pd_head == INVALID_BLOCK_NUMBER {
        return Ok(None);
    }
    let mut nrecs: c_int = 0;
    let mut recs: *mut CPendDelRec = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: reads live pending delete records under SIFT_HOST_TRY.
        unsafe { sift_f2d_pend_del_read_live_try(rel, part_id, pd_head, &mut nrecs, &mut recs, eb) }
    })?;
    let mut xc = [0u64; 67];
    let xc_ptr = xc.as_mut_ptr().cast::<c_void>();
    // SAFETY: initializes xid cache.
    unsafe { sift_f2d_xid_cache_init(xc_ptr, snap) };
    let mut dead = Vec::with_capacity(nrecs.max(0) as usize);
    if nrecs > 0 && !recs.is_null() {
        // SAFETY: `recs` holds `nrecs` entries.
        let rslice = unsafe { slice::from_raw_parts(recs, nrecs as usize) };
        for r in rslice {
            if (r.tid & SIFT_PD_TID_SUCC) == 0
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                && unsafe { sift_vis_deleted_cached(xc_ptr, r.xmax, r.cmax) }
            {
                dead.push(r.tid & SIFT_PD_TID_MASK);
            }
        }
    }
    // SAFETY: frees `recs`.
    unsafe { pg_free(recs.cast::<c_void>()) };
    Ok(Some(dead))
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pending_dead_head`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pending_dead_head`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pending_dead_head(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *const c_void,
    p_4: *mut c_int,
) -> *mut u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_f2_pending_dead_head(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pending_dead_head(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    snap: *const c_void,
    n_out: *mut c_int,
    out_ptr: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: outputs are writable.
        unsafe {
            *n_out = 0;
            *out_ptr = ptr::null_mut();
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let Some(mut dead) =
            (unsafe { collect_unsorted_pending_dead(rel, part_id, pd_head, snap)? })
        else {
            return Ok(());
        };
        dead.sort_unstable();
        // SAFETY: allocates returned TID array in CurrentMemoryContext.
        let buf = unsafe { pg_alloc(ptr::null_mut(), dead.len().max(1) * 8, false) }.cast::<u64>();
        if buf.is_null() {
            return Err(oom_err());
        }
        if !dead.is_empty() {
            // SAFETY: copies sorted dead TIDs.
            unsafe { ptr::copy_nonoverlapping(dead.as_ptr(), buf, dead.len()) };
        }
        // SAFETY: writes outputs.
        unsafe {
            *n_out = dead.len() as c_int;
            *out_ptr = buf;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pending_dead`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pending_dead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pending_dead(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
    p_3: *mut c_int,
) -> *mut u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_f2_pending_dead(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pending_dead(
    rel: *mut c_void,
    entry: *const c_void,
    snap: *const c_void,
    n_out: *mut c_int,
    out_ptr: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut head = INVALID_BLOCK_NUMBER;
        crate::guard::host_try(|eb| {
            // SAFETY: reads `pd_head` for partition entry `entry`.
            unsafe { sift_f2d_part_pd_head_try(rel, entry, &mut head, eb) }
        })?;
        // SAFETY: `entry` points to a valid `SiftPartitionEntry`.
        let part_id = unsafe { (*entry.cast::<CSiftPartitionEntry>()).part_id };
        let mut deb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let dst = unsafe {
            sift_rs_f2_pending_dead_head(rel, part_id, head, snap, n_out, out_ptr, &mut deb)
        };
        if dst != SiftStatus::Ok {
            return Err(err_from_buf(dst, &deb));
        }
        Ok(())
    })
}

/// # Safety
/// `staged` is null or holds `nstaged` readable u64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_staged_index(
    mut staged: *const u64,
    mut nstaged: c_int,
) -> *mut c_void {
    if nstaged >= 2 && !staged.is_null() {
        // SAFETY: `staged` holds at least 2 u64s.
        if unsafe { *staged } == SIFT_PAR_VIEW_MAGIC {
            // SAFETY: `staged[1]` holds payload count, followed by payload TIDs.
            nstaged = unsafe { *staged.add(1) } as c_int;
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            staged = unsafe { staged.add(2) };
        }
    }
    // SAFETY: builds pending delete index chain.
    unsafe { sift_f2d_pdel_idx_chain(staged, nstaged, ptr::null()) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pending_index_head`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pending_index_head`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pending_index_head(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *const c_void,
    p_4: *const c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_f2_pending_index_head(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pending_index_head(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    snap: *const c_void,
    staged_px: *const c_void,
    out_px: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let dead = unsafe { collect_unsorted_pending_dead(rel, part_id, pd_head, snap)? };
        let px = match dead {
            Some(ref v) => {
                // SAFETY: builds pending delete index chained onto `staged_px`.
                unsafe { sift_f2d_pdel_idx_chain(v.as_ptr(), v.len() as c_int, staged_px) }
            }
            None => {
                // SAFETY: builds pending delete index chained onto `staged_px`.
                unsafe { sift_f2d_pdel_idx_chain(ptr::null(), 0, staged_px) }
            }
        };
        // SAFETY: `out_px` is writable.
        unsafe { *out_px = px };
        Ok(())
    })
}

/* ---- 5. check_objects.c ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_check_section_sums`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_check_section_sums`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_section_sums(p_0: *mut c_void, p_1: *const c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_rs_f2_check_section_sums(p_0, p_1, eb))
    };
}

pub unsafe extern "C" fn sift_rs_f2_check_section_sums(
    rel: *mut c_void,
    part: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `SiftPart.hdr` is `CPartHeaderData` at offset 0 (`nsec: u16`).
        let nsec = usize::from(unsafe { (*part.cast::<CPartHeaderData>()).nsec });
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let secdir = unsafe { sift_f2d_part_secdir_of(part) };
        let mut buf = vec![0u8; SUM_WINDOW];
        for i in 0..nsec {
            // SAFETY: `i < nsec`.
            let s = unsafe { &*secdir.add(i) };
            if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: checks blocked section CRC and blocks.
                    unsafe { sift_rs_part_check_blocked_section(rel, part, s, eb) }
                })?;
                continue;
            }
            if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: validates compressed section length/decompression.
                    unsafe { sift_f2d_part_sec_len_try(rel, part, s, eb) }
                })?;
                continue;
            }
            if (s.flags & SIFT_SEC_FLAG_NO_CRC) != 0 {
                continue;
            }
            let mut h = Crc32cHasher::new();
            let mut off = 0u64;
            while off < s.len {
                let n = (SUM_WINDOW as u64).min(s.len - off);
                let mut ieb = SiftErrBuf::zeroed();
                // SAFETY: checks interrupts.
                let ist = unsafe { sift_host_check_interrupts(&mut ieb) };
                if ist != SiftStatus::Ok {
                    return Err(err_from_buf(ist, &ieb));
                }
                let mut reb = SiftErrBuf::zeroed();
                // SAFETY: reads window `[off..off + n)` of section `s`.
                let rst = unsafe {
                    sift_f2d_part_read_sec_bytes_try(
                        rel,
                        part,
                        s,
                        off,
                        n,
                        buf.as_mut_ptr().cast::<c_void>(),
                        &mut reb,
                    )
                };
                if rst != SiftStatus::Ok {
                    return Err(err_from_buf(rst, &reb));
                }
                h.update(&buf[..n as usize]);
                off += n;
            }
            if h.finalize() != s.crc32c {
                return Err(corrupt_err(format!(
                    "Section 0x{:04x} of the part does not match its checksum.",
                    s.tag
                )));
            }
        }
        let _ = core::mem::size_of::<CPartHeaderData>();
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_check_l0`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_check_l0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_l0(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_rs_f2_check_l0(p_0, p_1, p_2, eb)) };
}

pub unsafe extern "C" fn sift_rs_f2_check_l0(
    rel: *mut c_void,
    spec: *const c_void,
    entry: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs L0 check under SIFT_HOST_TRY.
    unsafe { crate::guard::run_host_try(err, |eb| sift_f2d_check_l0_try(rel, spec, entry, eb)) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_check_objects`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_check_objects`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_objects(p_0: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_rs_f2_check_objects(p_0, eb)) };
}

pub unsafe extern "C" fn sift_rs_f2_check_objects(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs scope object checks under SIFT_HOST_TRY.
    unsafe { crate::guard::run_host_try(err, |eb| sift_f2d_check_objects_try(rel, eb)) }
}

/* ---- 6. core/f2/walk.c + core/f2/manifest/pages.c ---- */

#[allow(unused_imports)]
use crate::f2::consts::SIFT_WALK_EAGER;

/// # Safety
/// Direct C-ABI entrypoint for `sift_walk_grow`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_walk_grow(w: *mut CWalk, blk: u32) {
    let rel = if w.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*w).rel }
    };
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| sift_rs_walk_grow(w, blk, eb)) };
}

pub unsafe extern "C" fn sift_rs_walk_grow(
    w: *mut CWalk,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` is valid.
        let wr = unsafe { &mut *w };
        let mut nblks = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: reads relation block count under SIFT_HOST_TRY.
            unsafe { sift_f2d_main_nblocks_try(wr.rel, &mut nblks, eb) }
        })?;
        wr.bound = u64::from(nblks).max(SIFT_WALK_EAGER);
        if wr.steps > wr.bound {
            // SAFETY: `wr.what` is a static C string literal.
            let what = if wr.what.is_null() {
                "chain"
            } else {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { core::ffi::CStr::from_ptr(wr.what) }
                    .to_str()
                    .unwrap_or("chain")
            };
            return Err(corrupt_err(format!(
                "Block {blk}: {what} has more pages than the index has blocks ({}), a link loops back.",
                wr.bound
            )));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_mf_new_page_blk` / `sift_mf_chain_blk`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_mf_new_page_blk`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_new_page_blk(p_0: *mut c_void, p_1: *mut c_void) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, sift_abi::pg::INVALID_BLOCK_NUMBER, |out, eb| {
            sift_rs_mf_new_page_blk(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_mf_new_page_blk(
    rel: *mut c_void,
    created: *mut c_void,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates preferred or FSM meta page and appends to `created`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_mf_alloc_meta_try(rel, created, blk_out, eb)
        })
    }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_mf_chain_blk`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_chain_blk(rel: *mut c_void, created: *mut c_void) -> u32 {
    unsafe { sift_mf_new_page_blk(rel, created) }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_mf_write_image`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_write_image(rel: *mut c_void, blk: u32, image: *const c_char) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| sift_rs_mf_write_image(rel, blk, image, eb))
    };
}

pub unsafe extern "C" fn sift_rs_mf_write_image(
    rel: *mut c_void,
    blk: u32,
    image: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: writes full page image via vm rmgr or GenericXLog.
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_f2d_mf_write_image_try(rel, blk, image, eb))
    }
}
