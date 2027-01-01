use crate::cube::pool::sort::sift_scpool_section;
use crate::f2::cube::abi::{
    SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_EXCL, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_L2_YEAR, SEC_SCOPE_MONTHMAP,
    SEC_SCOPE_TOPK, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_TOPK, SIFT_PAR_SHARD_L1_OFF64, SIFT_PAR_SHARD_MAGIC,
    SIFT_PAR_SHARD_OFF64, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_SECTIONS_CAP, SIFT_SCOPE_SPILL_BLK, SIFT_SEC_FOOTER_OFF64,
    SIFT_SEC_LZ4, SIFT_SEC_TOPK_BLOCKS, SIFT_SEC_TOPK_BLOCKS64, SIFT_SMETA_DSETS, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_L0_OFF64, SIFT_SMETA_L1_OFF64, SIFT_SMETA_L2_ONLY, SIFT_SMETA_OFF64, SIFT_SMETA_TOPK_DELTA,
    SIFT_SMETA_TOPK_WIDE, SIFT_SMETA_VAR_TOPK, SIFT_TOPK_COMPACT_GRANS, Section, SiftEmitC, SiftEmitStreamStitchC,
    SiftKeyExclC, SiftKeyNodeRecC, SiftKeyRecC, SiftOptWritersC, SiftParShardFooterC, SiftScopeDayBlockEntryC,
    SiftScopeExclFooterC, SiftScopeExclKeyC, SiftScopeExclMonthCellC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopePoolBudgetC, SiftScopePoolC, SiftScopeSecEntryC, SiftScopeTopKBlock64C, SiftScopeTopKBlockC,
    SiftScopeYearCellC, sift_f2a_allocset_exact_create, sift_f2a_mcxt_delete, sift_f2a_mcxt_mem_allocated,
    sift_f2a_temp_file_limit,
};
use crate::f2::cube::dayblock::{sift_sday_free, sift_syear_free};
use crate::f2::cube::dayblock_emit::{
    sift_rs_f2a_emit_dayblocks_key, sift_rs_f2a_emit_excl_key, sift_rs_f2a_emit_years_key,
};
use crate::f2::cube::emit::{
    compute_l1_dayindex_entry, scope_monthmap_offset, sift_emit_end_section, sift_rs_f2a_emit_begin_section,
    sift_rs_f2a_emit_l0_section, sift_rs_f2a_emit_l1_node, sift_rs_f2a_emit_l2_root, sift_rs_f2a_emit_tail_sections,
    sift_rs_f2a_scope_stream_range,
};
use crate::f2::cube::opt_stream::{sift_opt_writers_init, sift_opt_writers_set_budget, sift_rs_f2a_opt_writers_close};
use crate::f2::cube::out::{OutRef, ScopeOut};
use crate::f2::cube::pool::{sift_scpool_attach_budget, sift_scpool_close};
use crate::f2::cube::topk::{sift_hdr_rings, sift_rings_bytes};
use crate::f2::cube::{align8_u64, palloc_in, pfree};
use crate::host::sift_host_current_mcxt;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_pg_base::guard::opt_slice;
pub(crate) mod finish;
pub(crate) mod init;
pub(crate) mod topk;
use crate::f2::consts::SIFT_MEM_POOL_MAX_INLINE;
use crate::f2::cube::common::SIFT_EMIT_STREAM_POOL_CAP;
pub use finish::{
    sift_emit_stream_abort, sift_emit_stream_stitch_info, sift_key_rec_free, sift_rs_f2a_emit_stream_finish,
    sift_rs_f2a_emit_stream_shard_finish, sift_rs_f2a_emit_stream_stitch_root,
};
pub(crate) use init::{sift_rs_f2a_emit_stream_begin, sift_rs_f2a_emit_stream_shard_begin};
use sift_abi::format::SIFT_CC_ALG_ZSTD;
pub use topk::{
    sift_rs_f2a_emit_stream_key_begin, sift_rs_f2a_emit_stream_key_finish, sift_rs_f2a_emit_stream_l1_node,
    sift_rs_f2a_emit_stream_stitch_l1_desc,
};
#[inline]
const fn scope_ring_offset(r: &SiftScopeL2RootC) -> u64 {
    ((r.reserved0 as u64) << 32) | (r.topk_off as u64)
}
#[inline]
pub(crate) unsafe fn key_excl_free(e: &mut *mut SiftKeyExclC) {
    let p = *e;
    if !p.is_null() {
        unsafe {
            let excl = &mut *p;
            crate::f2::cube::free_excl_tables(
                &mut excl.all,
                Some(&mut excl.years),
                &mut excl.months,
                &mut excl.days,
                p.cast(),
            );
            *e = ptr::null_mut();
        }
    }
}
#[derive(Debug)]
pub struct SiftEmitStreamState {
    mcxt: *mut HostMemCtx,
    peak_root: *mut HostMemCtx,
    peak_bytes: *mut u64,
    closed: bool,
    shard_mode: bool,
    in_key: bool,
    key_l1_first: u32,
    key_l1_count: u32,
    out: OutRef,
    dir: [SiftScopeSecEntryC; SIFT_SCOPE_SECTIONS_CAP],
    nsec: u32,
    l1_start: u64,
    desc_limit: u64,
    shared_room: u64,
    sharing_room: bool,
    pool_budget: *mut SiftScopePoolBudgetC,
    opt: *mut SiftOptWritersC,
    wide: bool,
    nrings: u32,
    has_time: bool,
    has_excl: bool,
    off64: bool,
    l0_off64: bool,
    l1_off64: bool,
    nkeys: u32,
    root_pool: SiftScopePoolC,
    has_root_pool: bool,
    keydir: Vec<i64>,
    l1_desc_pool: SiftScopePoolC,
    has_l1_desc_pool: bool,
    l1_hi_pool: SiftScopePoolC,
    has_l1_hi_pool: bool,
    l1_dayindex: Vec<sift_f2_cube::l1_dayindex::L1DayIndexEntry>,
    l1_dayindex_src_meta: *const crate::f2::cube::abi::SiftScopeMetaC,
    l1_dayindex_src_sec: Option<Section<'static>>,
    nnodes: u32,
    topk_pool: SiftScopePoolC,
    has_topk_pool: bool,
    raw_topk: bool,
    topk_blk: Vec<u8>,
    topk_blk_keys: u32,
    topk_raw: u64,
    topk_dir: Vec<SiftScopeTopKBlock64C>,
    mm_pool: SiftScopePoolC,
    has_mm_pool: bool,
    l2_pool: SiftScopePoolC,
    has_l2_pool: bool,
    year_pool: SiftScopePoolC,
    has_year_pool: bool,
    year_desc_pool: SiftScopePoolC,
    has_year_desc_pool: bool,
    nyears: u32,
    day_pool: SiftScopePoolC,
    has_day_pool: bool,
    day_desc_pool: SiftScopePoolC,
    has_day_desc_pool: bool,
    ndays: u32,
    excl_pool: SiftScopePoolC,
    has_excl_pool: bool,
    excl_key_pool: SiftScopePoolC,
    has_excl_key_pool: bool,
    excl_year_pool: SiftScopePoolC,
    has_excl_year_pool: bool,
    excl_month_pool: SiftScopePoolC,
    has_excl_month_pool: bool,
    excl_db_pool: SiftScopePoolC,
    has_excl_db_pool: bool,
    nexcl_keys: u32,
    nexcl_years: u32,
    nexcl_months: u32,
    nexcl_dbs: u32,
    tmp_years: *mut SiftScopeYearCellC,
    cap_tmp_years: u32,
    tmp_days: *mut SiftScopeDayBlockEntryC,
    cap_tmp_days: u32,
    tmp_ekeys: *mut SiftScopeExclKeyC,
    cap_tmp_ekeys: u32,
    tmp_eyears: *mut SiftScopeYearCellC,
    cap_tmp_eyears: u32,
    tmp_emonths: *mut SiftScopeExclMonthCellC,
    cap_tmp_emonths: u32,
    tmp_edbs: *mut SiftScopeDayBlockEntryC,
    cap_tmp_edbs: u32,
}
impl SiftEmitStreamState {
    fn all_pools_mut(&mut self) -> [(&mut SiftScopePoolC, &mut bool); 15] {
        [
            (&mut self.root_pool, &mut self.has_root_pool),
            (&mut self.l1_desc_pool, &mut self.has_l1_desc_pool),
            (&mut self.l1_hi_pool, &mut self.has_l1_hi_pool),
            (&mut self.topk_pool, &mut self.has_topk_pool),
            (&mut self.mm_pool, &mut self.has_mm_pool),
            (&mut self.l2_pool, &mut self.has_l2_pool),
            (&mut self.year_pool, &mut self.has_year_pool),
            (&mut self.year_desc_pool, &mut self.has_year_desc_pool),
            (&mut self.day_pool, &mut self.has_day_pool),
            (&mut self.day_desc_pool, &mut self.has_day_desc_pool),
            (&mut self.excl_pool, &mut self.has_excl_pool),
            (&mut self.excl_key_pool, &mut self.has_excl_key_pool),
            (&mut self.excl_year_pool, &mut self.has_excl_year_pool),
            (&mut self.excl_month_pool, &mut self.has_excl_month_pool),
            (&mut self.excl_db_pool, &mut self.has_excl_db_pool),
        ]
    }
    unsafe fn close_all_pools(&mut self) {
        for (p, flag) in self.all_pools_mut() {
            if core::mem::take(flag) {
                unsafe { sift_scpool_close(p) };
            }
        }
    }
    unsafe fn free_tmp_arrays(&mut self) {
        unsafe {
            pfree(self.tmp_years);
            self.tmp_years = ptr::null_mut();
            pfree(self.tmp_days);
            self.tmp_days = ptr::null_mut();
            pfree(self.tmp_ekeys);
            self.tmp_ekeys = ptr::null_mut();
            pfree(self.tmp_eyears);
            self.tmp_eyears = ptr::null_mut();
            pfree(self.tmp_emonths);
            self.tmp_emonths = ptr::null_mut();
            pfree(self.tmp_edbs);
            self.tmp_edbs = ptr::null_mut();
        }
    }
    unsafe fn sample_peak(&self) {
        unsafe {
            if !self.peak_bytes.is_null() && !self.peak_root.is_null() {
                let cur = sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(self.peak_root), true) as u64;
                if cur > *self.peak_bytes {
                    *self.peak_bytes = cur;
                }
            }
        }
    }
}
unsafe fn init_pool(
    p: *mut SiftScopePoolC,
    flag: &mut bool,
    mcxt: &HostMemCtx,
    limit: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::cube::pool::sift_rs_f2a_scpool_init_blk(
            p,
            mcxt,
            limit,
            crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
            crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
        )
    }?;
    *flag = true;
    Ok(())
}
pub unsafe fn sift_rs_f2a_scpool_stream_and_close(
    out: &mut dyn ScopeOut,
    p: &mut SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = if p.nrefs > 0 {
            sift_rs_f2a_scope_stream_range(out, sift_scpool_section(p), 0, p.len)
        } else if !p.spill.is_open() {
            out.append(opt_slice(p.bytes.data.cast(), p.bytes.len as usize))
        } else {
            p.spill.for_each_block(|bytes| out.append(bytes))
        };
        if st.is_ok() {
            sift_scpool_close(p);
        }
        st
    }
}
unsafe fn stream_and_close_pool(
    out: &mut dyn ScopeOut,
    p: &mut SiftScopePoolC,
    flag: &mut bool,
) -> Result<(), sift_host::SiftError> {
    if !*flag {
        return Ok(());
    }
    let st = unsafe { sift_rs_f2a_scpool_stream_and_close(out, p) };
    if st.is_ok() {
        *flag = false;
    }
    st
}
pub unsafe fn sift_emit_stream_mem_used(st: &SiftEmitStreamState) -> u64 {
    unsafe { sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(st.mcxt), true) as u64 }
}
fn stream_pool_share_limit(cap: u64, avail: u64) -> u64 {
    let lim_cap = SIFT_MEM_POOL_MAX_INLINE;
    let base = cap.max(1024);
    if base > lim_cap || avail >= (lim_cap + 1) + lim_cap.div_ceil(2) - cap.min(lim_cap + 1) {
        return lim_cap;
    }
    let half_lim = (avail + cap) / 3;
    if half_lim < base {
        return base - 1;
    }
    let max_m = 2u64 << (63 - half_lim.leading_zeros());
    (max_m - 1).min(lim_cap)
}
fn stream_share_room(s: &mut SiftEmitStreamState) {
    let used = unsafe { sift_emit_stream_mem_used(s) };
    let avail = s.shared_room.saturating_sub(used);
    for (p, flag) in s.all_pools_mut() {
        if *flag && !p.spill.is_open() {
            p.limit = stream_pool_share_limit(p.bytes.maxlen as u64, avail);
        }
    }
}
pub unsafe fn sift_emit_stream_set_budget(st: &mut SiftEmitStreamState, budget: *mut SiftScopePoolBudgetC) {
    unsafe {
        let s = &mut *st;
        s.pool_budget = budget;
        for (p, flag) in s.all_pools_mut() {
            if *flag {
                if !budget.is_null() && !p.spill.is_open() {
                    p.spill.plan_block(SIFT_SCOPE_SPILL_BLK);
                }
                sift_scpool_attach_budget(p, budget);
            }
        }
        if !s.opt.is_null() {
            sift_opt_writers_set_budget(&mut *s.opt, budget.cast::<c_void>());
        }
    }
}
pub fn sift_emit_stream_share_room(s: &mut SiftEmitStreamState, room: u64) {
    s.shared_room = room;
    s.sharing_room = true;
    stream_share_room(s);
}
pub unsafe fn sift_emit_stream_set_peak(st: &mut SiftEmitStreamState, root_cx: &HostMemCtx, peak_bytes: *mut u64) {
    st.peak_root = root_cx.as_ptr();
    st.peak_bytes = peak_bytes;
}
pub unsafe fn sift_emit_stream_opt(st: *mut SiftEmitStreamState) -> *mut SiftOptWritersC {
    if st.is_null() { ptr::null_mut() } else { unsafe { (&*st).opt } }
}
pub unsafe fn sift_emit_stream_is_shard(st: *const SiftEmitStreamState) -> bool {
    !st.is_null() && unsafe { (&*st).shard_mode }
}
pub unsafe fn sift_emit_stream_set_opt(mut st: Option<&mut SiftEmitStreamState>, opt: *mut SiftOptWritersC) {
    if let Some(st) = st.as_deref_mut() {
        (&mut *st).opt = opt;
    }
}
impl Drop for SiftEmitStreamState {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        unsafe {
            self.close_all_pools();
            if !self.opt.is_null() {
                sift_rs_f2a_opt_writers_close(&mut *self.opt);
            }
        }
    }
}
unsafe fn stream_close(st: Option<&mut SiftEmitStreamState>) {
    unsafe {
        let Some(st) = st else {
            return;
        };
        let b = &mut *st;
        if b.closed {
            return;
        }
        b.closed = true;
        b.topk_blk = Vec::new();
        b.free_tmp_arrays();
        b.close_all_pools();
        if !b.opt.is_null() {
            sift_rs_f2a_opt_writers_close(&mut *b.opt);
        }
        let mcxt = b.mcxt;
        sift_f2a_mcxt_delete(mcxt);
    }
}

sift_pg_base::from_zeros!(SiftEmitStreamState);
