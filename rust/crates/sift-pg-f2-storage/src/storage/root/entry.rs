use crate::abi::consts::SIFT_BATCH_DIRECT;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{CDv, CDvGran, INVALID_BLOCK_NUMBER, sift_f2d_xid_cache_init};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::part::sec_comp::check_blocked_section;
use crate::f2::storage::part::vis::sift_vis_deleted_cached;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_wire::page::Crc32cHasher;
use sift_f2_wire::tags::{SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_NO_CRC};
use sift_host::SiftError;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in, context_ptr};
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
const _: () = assert!(core::mem::size_of::<CDvJoinIn>() == 16);
const _: () = assert!(core::mem::size_of::<CStrArena>() == 48);
use crate::f2::storage::build::hooks::{
    sift_f2d_dv_settle, sift_f2d_granule_rows, sift_f2d_hash_bytes_u32, sift_f2d_pdel_idx_chain,
};
use crate::f2::storage::build::pruning_hooks::{
    sift_f2d_check_objects_try, sift_f2d_key_trusted_gen_read, sift_f2d_part_pd_head_try,
};
/* ---- 1. dv_join.c ---- */
pub(crate) unsafe fn sift_dv_concat_shifted<'a>(
    in_: &[CDvJoinIn],
    n: c_int,
    out_gen: u64,
    out_dv_gen: u64,
    strip_horizon: u64,
    stripped_out: &mut u64,
) -> Option<&'a mut CDv> {
    unsafe {
        *stripped_out = 0;
        if n <= 0 || in_.is_empty() {
            return None;
        }
        let inputs = in_;
        let mut ndirty = 0usize;
        for inp in inputs {
            if !inp.dv.is_null() {
                ndirty += (*inp.dv).ndirty as usize;
            }
        }
        if ndirty == 0 {
            return None;
        }
        let out = alloc_typed::<CDv>(1, true).unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
        let gran = alloc_typed::<CDvGran>(ndirty, false).unwrap_or_else(|e| {
            crate::storage::abi::base::pg_free(out);
            crate::storage::common::raise_sift_err(e)
        });
        let out_ref = &mut *out;
        out_ref.part_gen = out_gen;
        out_ref.dv_gen = out_dv_gen;
        out_ref.gran = gran;
        let (mut shift, mut stripped) = (0u32, 0u64);
        for inp in inputs {
            if !inp.dv.is_null() {
                let mut settled = 0u64;
                let s = sift_f2d_dv_settle(&*inp.dv, strip_horizon, &mut settled);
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
        (out_ref.ndirty > 0).then_some(out_ref)
    }
}
pub(crate) fn sift_dv_join_sparse(parts: &[CSiftPartDesc], dead_pct: c_int) -> bool {
    !parts.is_empty() && parts.iter().all(|p| u128::from(p.ndead) * 100 < u128::from(p.nrows) * dead_pct as u64 as u128)
}
pub(crate) fn sift_dv_join_keeps_sketch(parts: &[CSiftPartDesc]) -> bool {
    let rows = parts.iter().map(|p| u128::from(p.nrows)).sum::<u128>();
    let dead = parts.iter().map(|p| u128::from(p.ndead)).sum::<u128>();
    dead * 100 <= rows
}
/* ---- 2. batch.c ---- */
pub fn sift_batch_route(nslots: c_int, published: bool, row_triggers: bool) -> c_int {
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
pub fn sift_batch_flush_rows(budget_bytes: u64, row_bytes: u64) -> u32 {
    let granule = sift_f2d_granule_rows();
    let mut rows = budget_bytes / row_bytes.max(1);
    if rows >= granule {
        rows -= rows % granule;
    }
    let floor = (2 * granule).min(rows.max(SIFT_BATCH_RESET_ROWS));
    rows.max(floor).min(8 * granule) as u32
}
pub fn sift_batch_row_bytes(ncols: c_int, nstr: c_int, string_bytes: u32) -> u64 {
    60 + (ncols as u64) * 18 + (nstr as u64) * (u64::from(string_bytes) + 1)
}
pub fn sift_batch_vblocks(nrows: u64, unit: u64) -> u64 {
    let blocks = nrows.div_ceil(SIFT_BATCH_VBLOCK_ROWS);
    blocks.div_ceil(unit) * unit
}
impl CStrArena {
    pub(crate) fn new(cx: Option<&HostMemCtx>) -> Self {
        Self {
            cx: sift_pg_base::pg::mem::context_ptr(cx),
            chunks: ptr::null_mut(),
            at: ptr::null_mut(),
            left: 0,
            nchunks: 0,
            bytes: 0,
        }
    }
}
fn arena_chunk_alloc<'a>(a: &'a mut CStrArena, payload: usize) -> &'a mut [MaybeUninit<u8>] {
    unsafe {
        let c =
            callback_result(alloc_typed_in::<u8>(context_ptr(a.cx.as_ref()), 8 + payload, false)).cast::<*mut c_void>();
        *c = a.chunks.cast();
        a.chunks = c;
        a.nchunks += 1;
        sift_pg_base::guard::opt_slice_mut(c.add(1).cast(), payload)
    }
}
/// A copy of `bytes` with a closing zero, which lives as long as the arena.
pub(crate) unsafe fn sift_str_arena_copy<'a>(ar: &'a mut CStrArena, bytes: &[u8]) -> &'a [u8] {
    unsafe {
        let need = bytes.len() + 1;
        let p = if need > SIFT_BATCH_STR_CHUNK / 4 {
            arena_chunk_alloc(ar, need).as_mut_ptr().cast::<u8>()
        } else {
            if ar.left < need {
                ar.at = arena_chunk_alloc(ar, SIFT_BATCH_STR_CHUNK).as_mut_ptr().cast();
                ar.left = SIFT_BATCH_STR_CHUNK;
            }
            let cur = ar.at;
            ar.at = ar.at.add(need);
            ar.left -= need;
            cur
        };
        bytes.as_ptr().copy_to_nonoverlapping(p, bytes.len());
        *p.add(bytes.len()) = 0;
        ar.bytes += need;
        sift_pg_base::guard::opt_slice(p, need)
    }
}
fn key_column(attnum: i16, flags: u8) -> [u8; 4] {
    let [first, second] = attnum.to_ne_bytes();
    [first, second, flags, 0]
}
fn compute_key_sig(cols: &[[u8; 4]]) -> u32 {
    let bytes = cols.as_flattened();
    sift_f2d_hash_bytes_u32(bytes).max(1)
}
pub unsafe extern "C" fn sift_f2_spec_key_sig(spec: *const sift_pg_base::abi::CSiftPartSpec) -> u32 {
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
        let mut cols = [[0; 4]; SIFT_KEY_ORDER_MAX];
        for (k, slot) in cols.iter_mut().enumerate().take(nsort.min(SIFT_KEY_ORDER_MAX)) {
            let sc = usize::from(*sort_cols.add(k));
            let attnum = ptr::read_unaligned(col_ids.add(sc * 8).cast::<i16>());
            let flags = sort_flags[k];
            *slot = key_column(attnum, flags);
        }
        compute_key_sig(&cols[..nsort.min(SIFT_KEY_ORDER_MAX)])
    }
}
pub(crate) fn sift_rs_f2_part_key_sig(rel: &HostRel, part: PartViewRef<'_>) -> Result<u32, SiftError> {
    let Some(section) = part.section(SEC_SCHEMA) else {
        return Ok(0);
    };
    let schema = section.read(rel)?;

    let Some(ids) = crate::host::sift_rs_tbl_f2_schema_identities(&schema)? else { return Ok(0) };
    let h0 = u16::from_ne_bytes([schema[0], schema[1]]);
    let h1 = u16::from_ne_bytes([schema[2], schema[3]]);
    let nsort = usize::from(h1 & 0x00FF);
    if nsort > SIFT_KEY_ORDER_MAX {
        return Err(corrupt_err(format!("The schema section of a part sorts by {nsort} columns.")));
    }
    let sort_off = (4 + usize::from(h0) + 1) & !1usize;
    let sort = &schema[sort_off..];
    let mut cols = [[0; 4]; SIFT_KEY_ORDER_MAX];
    for (k, slot) in cols.iter_mut().enumerate().take(nsort) {
        let c = usize::from(u16::from_ne_bytes([sort[k * 2], sort[k * 2 + 1]]));
        if c >= ids.len() {
            return Err(corrupt_err("The schema section of a part sorts by a column it does not have."));
        }
        let (attnum, flags) = (ids[c].attnum, sort[nsort * 2 + k]);
        *slot = key_column(attnum, flags);
    }
    Ok(compute_key_sig(&cols[..nsort]))
}
pub unsafe extern "C" fn sift_f2_key_trusted_gen(p_0: *mut HostRel, p_1: u32) -> u64 {
    if p_1 == 0 {
        return 0;
    }
    unsafe {
        pg_result_out(p_0, 0, |out| {
            *out = sift_rs_f2_key_trusted_gen(&*p_0, p_1)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_f2_key_trusted_gen(rel: &HostRel, sig: u32) -> Result<u64, sift_host::SiftError> {
    if sig == 0 {
        return Ok(0);
    }
    let (mut active_hash, mut change_gen) = (0u32, 0u64);
    sift_f2d_key_trusted_gen_read(rel, &mut active_hash, &mut change_gen)?;
    Ok(if active_hash == 0 {
        0
    } else if active_hash == sig {
        change_gen
    } else {
        u64::MAX
    })
}
/* ---- 4. pending.c ---- */
unsafe fn collect_unsorted_pending_dead(
    rel: &HostRel,
    part_id: u64,
    pd_head: u32,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<Option<Vec<u64>>, sift_host::SiftError> {
    unsafe {
        if pd_head == INVALID_BLOCK_NUMBER {
            return Ok(None);
        }
        let chain = crate::storage::l0::del::pend::read_chain(
            rel,
            part_id,
            pd_head,
            crate::storage::l0::del::SIFT_PD_CHAIN_UNSETTLED,
        )?;
        let mut xc: crate::host::CXidCache = sift_pg_base::zero::FromZeros::new_zeroed();
        let xc_ptr = (&raw mut xc).cast();
        sift_f2d_xid_cache_init(xc_ptr, snap.map_or(ptr::null(), ptr::from_ref));
        let mut dead = Vec::with_capacity(chain.records.len());
        for r in chain.records {
            if (r.tid & SIFT_PD_TID_SUCC) == 0 && { sift_vis_deleted_cached(xc_ptr.cast(), r.xmax, r.cmax) } {
                dead.push(r.tid & SIFT_PD_TID_MASK);
            }
        }

        Ok(Some(dead))
    }
}
pub unsafe fn sift_f2_pending_dead_head<'a>(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    snap: Option<&sift_abi::HostSnap>,
    cx: sift_pg_base::pg::McxtRef<'a>,
) -> Option<sift_pg_base::pg::PgSlice<'a, u64>> {
    use sift_pg_base::pg::McxtOps;
    unsafe {
        pg_result_out(rel.as_ptr(), None, |out| {
            if let Some(mut dead) = collect_unsorted_pending_dead(rel, part_id, head, snap)? {
                dead.sort_unstable();
                *out = Some(cx.copy_slice(&dead)?);
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_f2_pending_dead(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<Vec<u64>, sift_host::SiftError> {
    unsafe {
        let head = sift_pg_base::guard::host_out(INVALID_BLOCK_NUMBER, |output, eb| {
            sift_f2d_part_pd_head_try(rel, core::ptr::from_ref(entry).cast(), output, eb)
        })?;
        let mut dead = collect_unsorted_pending_dead(rel, entry.part_id, head, snap)?.unwrap_or_default();
        dead.sort_unstable();
        Ok(dead)
    }
}
pub fn staged_tids(words: &[u64]) -> Result<&[u64], SiftError> {
    match words {
        [SIFT_PAR_VIEW_MAGIC, count, rest @ ..] => rest
            .get(..*count as usize)
            .ok_or_else(|| corrupt_err("The staged delete count exceeds the parallel scan view.")),
        _ => Ok(words),
    }
}
pub unsafe fn sift_f2_staged_index(words: &[u64]) -> Option<&sift_abi::HostPendingIndex> {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(None, |out| {
            let tids = staged_tids(words)?;
            if !tids.is_empty() {
                let index = crate::storage::l0::del::pend::sift_r3_pdel_idx_build(tids)?;
                *out = Some(&*ptr::from_mut(index.leak()).cast());
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_pending_index_head(
    p_0: *mut HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *const sift_abi::HostSnap,
    p_4: *const sift_abi::HostPendingIndex,
) -> *mut sift_abi::HostPendingIndex {
    unsafe {
        pg_result_out(p_0, ptr::null_mut(), |out| {
            let dead = collect_unsorted_pending_dead(&*p_0, p_1, p_2, p_3.as_ref())?;
            *out = match dead {
                Some(v) => sift_f2d_pdel_idx_chain(v.as_ptr(), v.len() as i32, p_4),
                None => sift_f2d_pdel_idx_chain(ptr::null(), 0, p_4),
            };
            Ok(())
        })
    }
}
/* ---- 5. check_objects.c ---- */
pub fn sift_rs_f2_check_section_sums(rel: &HostRel, part: PartViewRef<'_>) -> Result<(), SiftError> {
    let mut buf = vec![0u8; SUM_WINDOW];
    for entry in part.secdir() {
        let Some(sec) = part.section(entry.tag) else { continue };
        if (entry.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            check_blocked_section(rel, sec)?;
        } else if (entry.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            sec.size(rel)?;
        } else if (entry.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
            let mut h = Crc32cHasher::new();
            for off in (0..entry.len).step_by(SUM_WINDOW) {
                let n = (SUM_WINDOW as u64).min(entry.len - off) as usize;
                sift_pg_base::pg::error::check_interrupts()?;
                sec.read_at(rel, off, &mut buf[..n])?;
                h.update(&buf[..n]);
            }
            if h.finalize() != entry.crc32c {
                let tag = entry.tag;
                return Err(corrupt_err(format!("Section 0x{tag:04x} of the part does not match its checksum.")));
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_f2_check_objects(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    sift_f2d_check_objects_try(rel)
}
