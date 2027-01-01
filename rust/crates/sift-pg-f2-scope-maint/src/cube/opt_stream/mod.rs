use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    SEC_SCOPE_DSET_STREAMS, SEC_SCOPE_LAZY_GROUPS, SEC_SCOPE_OPT_DIR, SIFT_OPT_STREAM_MAGIC_DSET,
    SIFT_OPT_STREAM_MAGIC_GROUP, SIFT_OPT_STREAM_RESTART, SIFT_OPT_STREAM_VER, SIFT_SCOPE_DIMS_CAP,
    SIFT_SCOPE_DSET_CAP, SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SCOPE_SPILL_BLK,
    SiftMeasMaskC, SiftOptStreamWriterC, SiftOptWritersC, SiftScopeCubeAccC, SiftScopeCubeHeaderC, SiftScopeDimC,
    SiftScopeMonthCellC, SiftScopeOptStreamFooterC, SiftScopeSecEntryC, sift_f2a_scope_stream_range,
    sift_f2a_scpool_append, sift_f2a_scpool_attach_budget, sift_f2a_scpool_init, sift_f2a_scpool_init_blk,
    sift_f2a_scpool_len, sift_f2a_scpool_stream_and_close,
};
use crate::f2::cube::cube::{
    sift_dim_limit, sift_dim_size, sift_scube_dset_append, sift_scube_dset_ids, sift_scube_free,
};
use crate::f2::cube::cubewire::{scube_read_ext_inner, scube_read_header_inner, scube_write_ex_vec};
use crate::f2::cube::dim::sift_sdim_sort;
use crate::f2::cube::emit::tail::emit_sec_with;
use crate::f2::cube::extrema::{
    dim_rec, i128_from_a8, i128_to_a8, meas_cmp_shape, mm_andnot, mm_any, mm_test, rec_bins_mut, rec_cnt_mut,
    rec_ext_mut, rec_key, rec_m_mut, rec_size, shape_bin_ord,
};
use crate::f2::cube::pool::sift_scpool_close;
use crate::f2::cube::wire::{
    SIFT_EXT_TOP2_MIN_ROWS, SIFT_EXT_WIRE_COUNTS, SIFT_EXT_WIRE_TOP2, SIFT_SCUBE_EXTERNAL_DSETS,
    SIFT_SCUBE_EXTERNAL_GROUPS, WireCurC, ext_top2_min_rows, get_dim_ext_counts_nnc, get_dim_ext_top2,
    put_dim_ext_counts, put_dim_ext_top2, put_mm, put_pod, put_u8, put_var, put_var128, skip_dim_ext_counts,
    skip_dim_ext_top2, wire_unzig, wire_unzig128, wire_zig, wire_zig128,
};
use crate::f2::cube::{palloc, pfree};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_f2_cube::opt_dir::{OptDirHeader, OptFrames};
pub(crate) mod frames;
pub(crate) mod rebind;
pub(crate) use frames::{
    frames_len, opt_footer, opt_stream_read_frame_inner, put_dim_sparse_vec, put_dset_frame_vec, put_one_dset_vec,
    read_block,
};
pub use frames::{
    opt_stream_verify, sift_opt_dset_present_mask, sift_opt_get_dset_frame, sift_opt_get_one_dset,
    sift_opt_group_present_mask,
};
pub(crate) use rebind::{opt_rebind_cube_vec, put_group_frame_vec};
pub use rebind::{
    sift_opt_get_dim_head, sift_opt_get_dim_meas_tail, sift_opt_get_dim_sparse, sift_opt_get_extrema,
    sift_opt_get_group_frame, sift_opt_skip_dim_sparse, sift_rs_f2a_opt_rebind_cube, sift_rs_f2a_opt_rebind_months,
};
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_f2_scope_opt_stats: sift_pg_base::backend_cell::PgBackendRaw<
    crate::f2::cube::abi::SiftScopeOptStreamStatsC,
> = sift_pg_base::backend_cell::PgBackendRaw::new(crate::f2::cube::abi::SiftScopeOptStreamStatsC {
    dset_stream_reads: 0,
    dset_stream_bytes: 0,
    lazy_group_reads: 0,
    lazy_group_bytes: 0,
    dset_packed_bytes: 0,
    lazy_group_packed_bytes: 0,
    fanout_folds: 0,
    membership_spills: 0,
});
use crate::abi::consts::MAXIMUM_ALIGNOF;
unsafe fn writer_init_one(
    w: *mut SiftOptStreamWriterC,
    magic: u32,
    mcxt: *mut HostMemCtx,
    limit: u64,
    budget: *mut crate::cube::abi::SiftScopePoolBudgetC,
) {
    unsafe {
        let w = &mut *w;
        *w = sift_pg_base::zero::FromZeros::new_zeroed();
        w.magic = magic;
        w.mcxt = mcxt;
        w.limit = limit;
        w.budget = budget.cast();
    }
}
unsafe fn writer_activate(w: &mut SiftOptStreamWriterC) -> Result<(), sift_host::SiftError> {
    unsafe {
        if w.active {
            return Ok(());
        }
        let rlim = (w.limit / 8).max(4096);
        let llim = (w.limit / 4).max(8192);
        sift_f2a_scpool_init_blk(w.payload.as_mut_ptr().cast(), w.mcxt, w.limit, SIFT_SCOPE_SPILL_BLK, 1)?;
        for (pool, lim) in [(w.restarts.as_mut_ptr().cast(), rlim), (w.lengths.as_mut_ptr().cast(), llim)] {
            sift_f2a_scpool_init(pool, w.mcxt, lim)?;
        }
        if !w.budget.is_null() {
            sift_f2a_scpool_attach_budget(w.payload.as_mut_ptr().cast(), w.budget);
            sift_f2a_scpool_attach_budget(w.restarts.as_mut_ptr().cast(), w.budget);
            sift_f2a_scpool_attach_budget(w.lengths.as_mut_ptr().cast(), w.budget);
        }
        w.active = true;
        Ok(())
    }
}
unsafe fn writer_close_one(w: &mut SiftOptStreamWriterC) {
    if core::mem::take(&mut w.active) {
        for pool in [w.payload.as_mut_ptr(), w.restarts.as_mut_ptr(), w.lengths.as_mut_ptr()] {
            unsafe { sift_scpool_close(pool.cast()) };
        }
    }
}
pub unsafe fn sift_opt_writers_init(w: *mut SiftOptWritersC, mcxt: *mut HostMemCtx, limit: u64, budget: *mut c_void) {
    unsafe {
        let w = &mut *w;
        writer_init_one(ptr::addr_of_mut!(w.dset), SIFT_OPT_STREAM_MAGIC_DSET, mcxt, limit, budget.cast());
        writer_init_one(ptr::addr_of_mut!(w.group), SIFT_OPT_STREAM_MAGIC_GROUP, mcxt, limit, budget.cast());
    }
}
unsafe fn writer_set_budget_one(w: &mut SiftOptStreamWriterC, budget: *mut crate::cube::abi::SiftScopePoolBudgetC) {
    w.budget = budget.cast();
    if w.active && !budget.is_null() {
        unsafe {
            sift_f2a_scpool_attach_budget(w.payload.as_mut_ptr().cast(), budget.cast());
            sift_f2a_scpool_attach_budget(w.restarts.as_mut_ptr().cast(), budget.cast());
            sift_f2a_scpool_attach_budget(w.lengths.as_mut_ptr().cast(), budget.cast());
        }
    }
}
pub unsafe fn sift_opt_writers_set_budget(w: &mut SiftOptWritersC, budget: *mut c_void) {
    unsafe {
        writer_set_budget_one(&mut w.dset, budget.cast());
        writer_set_budget_one(&mut w.group, budget.cast());
    }
}
unsafe fn writer_seed_one(
    w: &mut SiftOptStreamWriterC,
    sec: Section<'_>,
    opt_dir: Section<'_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if sec.is_empty() {
            return Ok(true);
        }
        let Some((dir_sec, ft)) = opt_footer(sec, opt_dir, w.magic)? else {
            return Ok(false);
        };
        let mut lens = [0u32; SIFT_OPT_STREAM_RESTART as usize];
        let (last_off, last) = read_block(dir_sec, &ft, ft.nrestarts - 1, &mut lens)?;
        w.base_sec.set(sec);
        w.base_dir_sec.set(dir_sec);
        w.base_nframes = ft.nframes;
        w.base_nrestarts = ft.nrestarts;
        w.base_pay_len = last_off + frames_len(last);
        w.base_restarts_off = ft.restarts_off;
        w.base_lengths_off = ft.lengths_off;
        w.nframes = ft.nframes;
        w.nrestarts = ft.nrestarts;
        Ok(true)
    }
}
unsafe fn pool_append_bytes(
    pool: *mut crate::cube::abi::SiftScopePoolC,
    bytes: &[u8],
) -> Result<(), sift_host::SiftError> {
    if bytes.is_empty() {
        return Ok(());
    }
    unsafe { sift_f2a_scpool_append(pool, bytes.as_ptr().cast(), bytes.len() as u64) }?;
    Ok(())
}
pub unsafe fn sift_rs_f2a_opt_writers_seed(
    w: *mut SiftOptWritersC,
    old: &crate::cube::abi::SiftScopeMetaC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if w.is_null() {
            return Ok(());
        }
        let opt_dir = old.opt_dir.get();
        let wr = &mut *w;
        let ok1 = writer_seed_one(&mut wr.dset, old.dset_streams.get(), opt_dir)?;
        if ok1 {
            let ok2 = writer_seed_one(&mut wr.group, old.lazy_groups.get(), opt_dir)?;
            if ok2 {
                wr.base_src = old;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_opt_writers_close(wr: &mut SiftOptWritersC) {
    unsafe {
        writer_close_one(&mut wr.dset);
        writer_close_one(&mut wr.group);
    }
}
pub(crate) unsafe fn opt_stream_append_inner(
    w: &mut SiftOptStreamWriterC,
    data: &[u8],
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let ord = w.nframes;
        writer_activate(w)?;
        if ord.is_multiple_of(SIFT_OPT_STREAM_RESTART) {
            let plen = sift_f2a_scpool_len((w.payload.as_ptr()).cast());
            let off = w.base_pay_len + plen;
            pool_append_bytes(w.restarts.as_mut_ptr().cast(), &off.to_ne_bytes())?;
            w.nrestarts += 1;
        }
        pool_append_bytes(w.payload.as_mut_ptr().cast(), data)?;
        let len32 = data.len() as u32;
        pool_append_bytes(w.lengths.as_mut_ptr().cast(), &len32.to_ne_bytes())?;
        w.nframes += 1;
        Ok(ord)
    }
}
unsafe fn stream_part(
    out: &mut dyn ScopeOut,
    base: Section<'_>,
    pool: Option<*mut c_void>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !base.is_empty() {
            sift_f2a_scope_stream_range(out, base, 0, base.len())?;
        }
        pool.map_or(Ok(()), |pool| sift_f2a_scpool_stream_and_close(out, pool))
    }
}
unsafe fn stream_payload(w: &mut SiftOptStreamWriterC, out: &mut dyn ScopeOut) -> Result<(), sift_host::SiftError> {
    let base = w.base_sec.get().range(0, w.base_pay_len)?;
    unsafe { stream_part(out, base, w.active.then_some(w.payload.as_mut_ptr().cast())) }
}
/// Writes the restarts and lengths, which ends the writer, and returns where each of them starts in `out`.
unsafe fn stream_index(
    w: &mut SiftOptStreamWriterC,
    out: &mut dyn ScopeOut,
) -> Result<(u64, u64), sift_host::SiftError> {
    unsafe {
        let dir = w.base_dir_sec.get();
        let restarts = dir.range(w.base_restarts_off, u64::from(w.base_nrestarts) * 8)?;
        let lengths = dir.range(w.base_lengths_off, u64::from(w.base_nframes) * 4)?;
        let restarts_at = out.len();
        stream_part(out, restarts, w.active.then_some(w.restarts.as_mut_ptr().cast()))?;
        let lengths_at = out.len();
        stream_part(out, lengths, w.active.then_some(w.lengths.as_mut_ptr().cast()))?;
        w.active = false;
        Ok((restarts_at, lengths_at))
    }
}
unsafe fn emit_stream(
    w: &mut SiftOptStreamWriterC,
    out: &mut dyn ScopeOut,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    v2: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if w.nframes == 0 {
            writer_close_one(w);
            return Ok(());
        }
        emit_sec_with(out, dir, nsec, tag, |out, start| {
            stream_payload(w, out)?;
            if v2 {
                return Ok(());
            }
            out.pad()?;
            let (restarts_at, lengths_at) = stream_index(w, out)?;
            let ft = SiftScopeOptStreamFooterC {
                magic: w.magic,
                version: SIFT_OPT_STREAM_VER,
                flags: 0,
                nframes: w.nframes,
                nrestarts: w.nrestarts,
                restarts_off: restarts_at - start,
                lengths_off: lengths_at - start,
            };
            out.put(&ft)
        })
    }
}
pub(crate) unsafe fn emit_opt_streams(
    w: &mut SiftOptWritersC,
    out: &mut dyn ScopeOut,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        emit_stream(&mut w.dset, out, dir, nsec, SEC_SCOPE_DSET_STREAMS, w.v2)?;
        emit_stream(&mut w.group, out, dir, nsec, SEC_SCOPE_LAZY_GROUPS, w.v2)?;
        let (has_dset, has_group) = (w.dset.nframes > 0, w.group.nframes > 0);
        if !w.v2 || !(has_dset || has_group) {
            return Ok(());
        }
        emit_sec_with(out, dir, nsec, SEC_SCOPE_OPT_DIR, |out, _| {
            let frames =
                |w: &SiftOptStreamWriterC| OptFrames { magic: w.magic, nframes: w.nframes, nrestarts: w.nrestarts };
            out.put(&OptDirHeader::plan(frames(&w.dset), frames(&w.group)))?;
            if has_dset {
                stream_index(&mut w.dset, out)?;
            }
            if has_dset && has_group {
                out.pad()?;
            }
            if has_group {
                stream_index(&mut w.group, out)?;
            }
            Ok(())
        })
    }
}
