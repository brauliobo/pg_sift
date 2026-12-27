use crate::abi::consts::SIFT_BATCH_DIRECT;
use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::base::{
    CDv, CDvGran, CPartHeaderData, INVALID_BLOCK_NUMBER, pg_alloc, pg_free,
    sift_f2d_part_read_sec_bytes_try, sift_f2d_part_read_sec_try, sift_f2d_xid_cache_init,
};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::common::{corrupt_err, err_from_buf, oom_err};
use crate::f2::storage::part::sec_comp::sift_rs_part_check_blocked_section;
use crate::f2::storage::part::vis::sift_vis_deleted_cached;
use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::Crc32cHasher;
use sift_f2_wire::tags::{SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_NO_CRC};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::pg_result_out;
const SIFT_BATCH_STAGED_SMALL: c_int = 1;
const SIFT_BATCH_STAGED_PUBLISHED: c_int = 2;
const SIFT_BATCH_STAGED_TRIGGERS: c_int = 3;
const SIFT_BATCH_MIN_SLOTS: c_int = 64;
const SIFT_BATCH_RESET_ROWS: u64 = 1024;
const SIFT_BATCH_VBLOCK_ROWS: u64 = 291;
const SIFT_BATCH_STR_CHUNK: usize = 262_144;
use crate::f2::storage::abi::consts::{SIFT_PAR_VIEW_MAGIC, SIFT_PD_TID_MASK, SIFT_PD_TID_SUCC};
const SUM_WINDOW: usize = 1024 * 1024;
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
    pub rel: *mut HostRel,
    pub what: *const c_char,
    pub steps: u64,
    pub bound: u64,
}
const _: () = assert!(core::mem::size_of::<CDvJoinIn>() == 16);
const _: () = assert!(core::mem::size_of::<CStrArena>() == 48);
use crate::f2::storage::build::hooks::{
    sift_f2d_dv_settle, sift_f2d_granule_rows, sift_f2d_hash_bytes_u32, sift_f2d_main_nblocks_try,
    sift_f2d_part_sec_len_try, sift_f2d_part_secdir_of, sift_f2d_pdel_idx_chain,
    sift_f2d_pend_del_read_live_try,
};
use crate::f2::storage::build::pruning_hooks::{
    sift_f2d_check_l0_try, sift_f2d_check_objects_try, sift_f2d_key_trusted_gen_read,
    sift_f2d_part_pd_head_try,
};
use crate::f2::storage::root::stor::sift_f2d_mf_write_image_try;
/* ---- 1. dv_join.c ---- */
pub(crate) unsafe fn sift_dv_concat_shifted(
    in_: *const CDvJoinIn,
    n: c_int,
    out_gen: u64,
    out_dv_gen: u64,
    strip_horizon: u64,
    stripped_out: &mut u64,
) -> *mut CDv {
    unsafe {
        *stripped_out = 0;
        if n <= 0 || in_.is_null() {
            return ptr::null_mut();
        }
        let inputs = slice::from_raw_parts(in_, n as usize);
        let mut ndirty = 0usize;
        for inp in inputs {
            if !inp.dv.is_null() {
                ndirty += (*inp.dv).ndirty as usize;
            }
        }
        if ndirty == 0 {
            return ptr::null_mut();
        }
        let out = pg_alloc(ptr::null_mut(), core::mem::size_of::<CDv>(), true).cast::<CDv>();
        let gran = pg_alloc(
            ptr::null_mut(),
            ndirty * core::mem::size_of::<CDvGran>(),
            false,
        )
        .cast::<CDvGran>();
        if out.is_null() || gran.is_null() {
            return ptr::null_mut();
        }
        let out_ref = &mut *out;
        out_ref.part_gen = out_gen;
        out_ref.dv_gen = out_dv_gen;
        out_ref.gran = gran;
        let (mut shift, mut stripped) = (0u32, 0u64);
        for inp in inputs {
            if !inp.dv.is_null() {
                let mut settled = 0u64;
                let s = sift_f2d_dv_settle(inp.dv, strip_horizon, &mut settled);
                stripped = stripped.max(settled);
                let sr = &*s;
                for j in 0..(sr.ndirty as usize) {
                    let mut g = *sr.gran.add(j);
                    if g.ndead == 0 {
                        continue;
                    }
                    g.granule_id += shift;
                    ptr::write(out_ref.gran.add(out_ref.ndirty as usize), g);
                    out_ref.ndirty += 1;
                }
            }
            shift += inp.ngranules;
        }
        out_ref.ngranules = shift;
        *stripped_out = stripped;
        if out_ref.ndirty > 0 {
            out
        } else {
            ptr::null_mut()
        }
    }
}
pub(crate) unsafe fn sift_dv_join_sparse(
    nrows: *const u64,
    ndead: *const u64,
    n: c_int,
    dead_pct: c_int,
) -> bool {
    unsafe {
        let pct = dead_pct as u64;
        let (mut rows, mut dead) = (0u64, 0u64);
        for (i, &r) in (sift_pg_base::guard::opt_slice(nrows, n.max(0) as usize))
            .iter()
            .enumerate()
        {
            let d = *ndead.add(i);
            if d * 100 >= r * pct {
                return false;
            }
            rows += r;
            dead += d;
        }
        dead * 100 < rows * pct
    }
}
pub(crate) unsafe fn sift_dv_join_keeps_sketch(
    nrows: *const u64,
    ndead: *const u64,
    n: c_int,
) -> bool {
    unsafe {
        let (mut rows, mut dead) = (0u64, 0u64);
        for i in 0..(n.max(0) as usize) {
            rows += *nrows.add(i);
            dead += *ndead.add(i);
        }
        dead * 100 <= rows
    }
}
/* ---- 2. batch.c ---- */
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
pub extern "C" fn sift_batch_flush_rows(budget_bytes: u64, row_bytes: u64) -> u32 {
    let granule = unsafe { sift_f2d_granule_rows() };
    let mut rows = budget_bytes / row_bytes.max(1);
    if rows >= granule {
        rows -= rows % granule;
    }
    let floor = (2 * granule).min(rows.max(SIFT_BATCH_RESET_ROWS));
    rows.max(floor).min(8 * granule) as u32
}
pub extern "C" fn sift_batch_row_bytes(ncols: c_int, nstr: c_int, string_bytes: u32) -> u64 {
    60 + (ncols as u64) * 18 + (nstr as u64) * (u64::from(string_bytes) + 1)
}
pub extern "C" fn sift_batch_vblocks(nrows: u64, unit: u64) -> u64 {
    let blocks = nrows.div_ceil(SIFT_BATCH_VBLOCK_ROWS);
    blocks.div_ceil(unit) * unit
}
pub unsafe fn sift_str_arena_init(a: *mut CStrArena, cx: *mut HostMemCtx) {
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
fn arena_chunk_alloc(a: &mut CStrArena, payload: usize) -> *mut u8 {
    unsafe {
        let c = pg_alloc(a.cx, 8 + payload, false).cast::<*mut c_void>();
        *c = a.chunks.cast::<c_void>();
        a.chunks = c;
        a.nchunks += 1;
        c.cast::<u8>().add(8)
    }
}
pub unsafe fn sift_str_arena_copy(a: *mut CStrArena, s: *const c_char, len: u32) -> *mut c_char {
    unsafe {
        let ar = &mut *a;
        let need = (len as usize) + 1;
        let p = if need > SIFT_BATCH_STR_CHUNK / 4 {
            arena_chunk_alloc(ar, need)
        } else {
            if ar.left < need {
                ar.at = arena_chunk_alloc(ar, SIFT_BATCH_STR_CHUNK);
                ar.left = SIFT_BATCH_STR_CHUNK;
            }
            let cur = ar.at;
            ar.at = ar.at.add(need);
            ar.left -= need;
            cur
        };
        if len > 0 && !s.is_null() {
            ptr::copy_nonoverlapping(s.cast::<u8>(), p, len as usize);
        }
        *p.add(len as usize) = 0;
        ar.bytes += need;
        p.cast::<c_char>()
    }
}
pub unsafe fn sift_str_arena_free(a: *mut CStrArena) {
    unsafe {
        let ar = &mut *a;
        let mut c = ar.chunks;
        while !c.is_null() {
            let next = (*c).cast::<*mut c_void>();
            pg_free(c.cast::<c_void>());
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
    let h =
        unsafe { sift_f2d_hash_bytes_u32(cols.as_ptr().cast::<u8>(), (cols.len() * 4) as c_int) };
    if h != 0 { h } else { 1 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_spec_key_sig(
    spec: *const sift_pg_base::abi::CSiftPartSpec,
) -> u32 {
    unsafe {
        if spec.is_null() {
            return 0;
        }
        let sp = &*spec;
        let col_ids = sp.col_ids.cast::<u8>();
        if col_ids.is_null() {
            return 0;
        }
        let nsort = sp.nsort.max(0) as usize;
        let (sort_cols, sort_flags) = (sp.sort_cols, sp.sort_flags);
        let mut cols = [KeyCol::default(); SIFT_KEY_ORDER_MAX];
        for (k, slot) in cols
            .iter_mut()
            .enumerate()
            .take(nsort.min(SIFT_KEY_ORDER_MAX))
        {
            let sc = usize::from(*sort_cols.add(k));
            let attnum = ptr::read_unaligned(col_ids.add(sc * 8).cast::<i16>());
            let flags = sort_flags[k];
            *slot = KeyCol {
                attnum,
                flags,
                pad: 0,
            };
        }
        compute_key_sig(&cols[..nsort.min(SIFT_KEY_ORDER_MAX)])
    }
}
pub unsafe fn sift_f2_part_key_sig(
    p_0: *mut HostRel,
    p_1: *const sift_pg_col::host::types::CSiftPart,
) -> u32 {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_rs_f2_part_key_sig(p_0, p_1, out, eb)
        })
    }
}
pub unsafe fn sift_rs_f2_part_key_sig(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sig_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                *sig_out = 0;
                let (mut raw, mut len) = (ptr::null_mut(), 0u64);
                let mut eb = SiftErrBuf::zeroed();
                let st =
                    sift_f2d_part_read_sec_try(rel, part, SEC_SCHEMA, &mut len, &mut raw, &mut eb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if raw.is_null() {
                    return Ok(());
                }
                let res = (|| -> Result<u32, sift_host::SiftError> {
                    let schema = raw.cast::<u8>();
                    let (h0, h1) = (
                        ptr::read_unaligned(schema.cast::<u16>()),
                        ptr::read_unaligned(schema.add(2).cast::<u16>()),
                    );
                    let mut nids: c_int = 0;
                    let mut ids_ptr = ptr::null();
                    crate::host::sift_rs_tbl_f2_schema_identities(
                        schema.cast(),
                        len,
                        &mut nids,
                        &mut ids_ptr,
                    )?;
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
                    let sort = schema.add(sort_off);
                    let mut cols = [KeyCol::default(); SIFT_KEY_ORDER_MAX];
                    for (k, slot) in cols.iter_mut().enumerate().take(nsort) {
                        let c = ptr::read_unaligned(sort.add(k * 2).cast::<u16>()) as usize;
                        if c >= nids as usize {
                            return Err(corrupt_err(
                                "The schema section of a part sorts by a column it does not have.",
                            ));
                        }
                        let (attnum, flags) = (
                            ptr::read_unaligned(ids.byte_add(c * 8)),
                            *sort.add(nsort * 2 + k),
                        );
                        *slot = KeyCol {
                            attnum,
                            flags,
                            pad: 0,
                        };
                    }
                    Ok(compute_key_sig(&cols[..nsort]))
                })();
                pg_free(raw);
                let sig = res?;
                *sig_out = sig;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_trusted_gen(p_0: *mut HostRel, p_1: u32) -> u64 {
    unsafe { pg_result_out(p_0, 0, |out| sift_rs_f2_key_trusted_gen(p_0, p_1, out)) }
}
pub unsafe fn sift_rs_f2_key_trusted_gen(
    rel: *mut HostRel,
    sig: u32,
    gen_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if sig == 0 {
            *gen_out = 0;
            return Ok(());
        }
        let (mut active_hash, mut change_gen) = (0u32, 0u64);
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2d_key_trusted_gen_read(rel, &mut active_hash, &mut change_gen, &mut eb);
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
        *gen_out = out;
        Ok(())
    }
}
/* ---- 4. pending.c ---- */
unsafe fn collect_unsorted_pending_dead(
    rel: *mut HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *const sift_abi::HostSnap,
) -> Result<Option<Vec<u64>>, sift_host::SiftError> {
    unsafe {
        if pd_head == INVALID_BLOCK_NUMBER {
            return Ok(None);
        }
        let mut nrecs: c_int = 0;
        let recs = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2d_pend_del_read_live_try(rel, part_id, pd_head, &mut nrecs, output, eb)
        })?;
        let mut xc = [0u64; 67];
        let xc_ptr = xc.as_mut_ptr().cast::<c_void>();
        sift_f2d_xid_cache_init(xc_ptr, snap);
        let mut dead = Vec::with_capacity(nrecs.max(0) as usize);
        if nrecs > 0 && !recs.is_null() {
            let rslice = slice::from_raw_parts(recs, nrecs as usize);
            for r in rslice {
                if (r.tid & SIFT_PD_TID_SUCC) == 0
                    && sift_vis_deleted_cached(xc_ptr, r.xmax, r.cmax)
                {
                    dead.push(r.tid & SIFT_PD_TID_MASK);
                }
            }
        }
        pg_free(recs.cast::<c_void>());
        Ok(Some(dead))
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2_pending_dead_head(
    p_0: *mut HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *const sift_abi::HostSnap,
    p_4: *mut c_int,
) -> *mut u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, core::ptr::null_mut(), |out| {
            sift_rs_f2_pending_dead_head(p_0, p_1, p_2, p_3, p_4, out)
        })
    }
}
pub unsafe fn sift_rs_f2_pending_dead_head(
    rel: *mut HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *const sift_abi::HostSnap,
    n_out: *mut c_int,
    out_ptr: *mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *n_out = 0;
        *out_ptr = ptr::null_mut();
        let Some(mut dead) = collect_unsorted_pending_dead(rel, part_id, pd_head, snap)? else {
            return Ok(());
        };
        dead.sort_unstable();
        let buf = pg_alloc(ptr::null_mut(), dead.len().max(1) * 8, false).cast::<u64>();
        if buf.is_null() {
            return Err(oom_err());
        }
        sift_pg_base::guard::write_slice(buf, dead.as_ref());
        *n_out = dead.len() as c_int;
        *out_ptr = buf;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2_pending_dead(
    rel: *mut HostRel,
    entry: *const c_void,
    snap: *const sift_abi::HostSnap,
    n_out: &mut c_int,
    out_ptr: &mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let head = sift_pg_base::guard::host_out(INVALID_BLOCK_NUMBER, |output, eb| {
            sift_f2d_part_pd_head_try(rel, entry, output, eb)
        })?;
        let part_id = (*entry.cast::<CSiftPartitionEntry>()).part_id;
        sift_rs_f2_pending_dead_head(rel, part_id, head, snap, n_out, out_ptr)?;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_staged_index(
    mut staged: *const u64,
    mut nstaged: c_int,
) -> *mut sift_abi::HostPendingIndex {
    unsafe {
        if nstaged >= 2 && !staged.is_null() {
            if *staged == SIFT_PAR_VIEW_MAGIC {
                nstaged = (*staged.add(1)) as c_int;
                staged = staged.add(2);
            }
        }
        sift_f2d_pdel_idx_chain(staged, nstaged, ptr::null())
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pending_index_head(
    p_0: *mut HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *const sift_abi::HostSnap,
    p_4: *const sift_abi::HostPendingIndex,
) -> *mut sift_abi::HostPendingIndex {
    unsafe {
        pg_result_out(p_0, core::ptr::null_mut(), |out| {
            sift_rs_f2_pending_index_head(p_0, p_1, p_2, p_3, p_4, out)
        })
    }
}
pub unsafe fn sift_rs_f2_pending_index_head(
    rel: *mut HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *const sift_abi::HostSnap,
    staged_px: *const sift_abi::HostPendingIndex,
    out_px: *mut *mut sift_abi::HostPendingIndex,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dead = collect_unsorted_pending_dead(rel, part_id, pd_head, snap)?;
        let px = match dead {
            Some(ref v) => sift_f2d_pdel_idx_chain(v.as_ptr(), v.len() as c_int, staged_px),
            None => sift_f2d_pdel_idx_chain(ptr::null(), 0, staged_px),
        };
        *out_px = px;
        Ok(())
    }
}
/* ---- 5. check_objects.c ---- */
pub unsafe fn sift_rs_f2_check_section_sums(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nsec = usize::from((*part.cast::<CPartHeaderData>()).nsec);
        let secdir = sift_f2d_part_secdir_of(part);
        let mut buf = vec![0u8; SUM_WINDOW];
        for s in sift_pg_base::guard::opt_slice(secdir, nsec) {
            if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
                sift_rs_part_check_blocked_section(rel, part, s)?;
                continue;
            }
            if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
                host_result!(sift_f2d_part_sec_len_try(rel, part, s))?;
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
                let ist = sift_host_check_interrupts(&mut ieb);
                if ist != SiftStatus::Ok {
                    return Err(err_from_buf(ist, &ieb));
                }
                let mut reb = SiftErrBuf::zeroed();
                let rst = sift_f2d_part_read_sec_bytes_try(
                    rel,
                    part,
                    s,
                    off,
                    n,
                    buf.as_mut_ptr().cast::<c_void>(),
                    &mut reb,
                );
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
    }
}
pub unsafe fn sift_rs_f2_check_l0(
    rel: *mut HostRel,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    entry: *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| sift_f2d_check_l0_try(rel, spec, entry, eb)) }
}
pub unsafe fn sift_rs_f2_check_objects(rel: *mut HostRel, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| sift_f2d_check_objects_try(rel, eb)) }
}
/* ---- 6. core/f2/walk.c + core/f2/manifest/pages.c ---- */
use crate::f2::consts::SIFT_WALK_EAGER;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_walk_grow(w: *mut CWalk, blk: u32) {
    unsafe {
        let rel = if w.is_null() {
            ptr::null_mut()
        } else {
            (*w).rel
        };
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_walk_grow(w, blk));
    }
}
pub unsafe fn sift_rs_walk_grow(w: *mut CWalk, blk: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let wr = &mut *w;
        let mut nblks = 0u32;
        sift_f2d_main_nblocks_try(wr.rel, &mut nblks)?;
        wr.bound = u64::from(nblks).max(SIFT_WALK_EAGER);
        if wr.steps > wr.bound {
            let what = if wr.what.is_null() {
                "chain"
            } else {
                core::ffi::CStr::from_ptr(wr.what)
                    .to_str()
                    .unwrap_or("chain")
            };
            return Err(corrupt_err(format!(
                "Block {blk}: {what} has more pages than the index has blocks ({}), a link loops back.",
                wr.bound
            )));
        }
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_write_image(rel: *mut HostRel, blk: u32, image: *const c_char) {
    unsafe {
        crate::f2::storage::common::pg_rs_call(rel, |eb| {
            sift_rs_mf_write_image(rel, blk, image, eb)
        })
    };
}
pub unsafe fn sift_rs_mf_write_image(
    rel: *mut HostRel,
    blk: u32,
    image: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_f2d_mf_write_image_try(rel, blk, image, eb))
    }
}
