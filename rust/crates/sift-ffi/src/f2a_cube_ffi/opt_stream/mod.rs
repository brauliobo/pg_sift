//! Live Rust replacement for `src/col/f2/cube/opt_stream.c`.
//!
//! Format 2.3/2.5 optional cube streams (`SEC_SCOPE_DSET_STREAMS` `0x041E`,
//! `SEC_SCOPE_LAZY_GROUPS` `0x0421`): writer, reader, frame codecs, and
//! stream rebinding.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP, SIFT_OPT_STREAM_RESTART,
    SIFT_OPT_STREAM_VER, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSET_CAP, SIFT_SCOPE_DSETS_CAP,
    SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SCOPE_SPILL_BLK, SiftMeasMaskC,
    SiftOptStreamCacheC, SiftOptStreamWriterC, SiftOptWritersC, SiftScopeCubeAccC,
    SiftScopeCubeHeaderC, SiftScopeDimC, SiftScopeMonthCellC, SiftScopeOptStreamFooterC,
    SiftScopeSectionC, sift_f2a_bytes_read, sift_f2a_emit_begin_section, sift_f2a_emit_end_section,
    sift_f2a_meta_opt_info, sift_f2a_opt_dir_read_footer, sift_f2a_opt_stream_verify_ranges,
    sift_f2a_scope_stream_range, sift_f2a_scope_write_pad, sift_f2a_scpool_append,
    sift_f2a_scpool_attach_budget, sift_f2a_scpool_close, sift_f2a_scpool_init,
    sift_f2a_scpool_init_blk, sift_f2a_scpool_len, sift_f2a_scpool_stream_and_close,
    sift_f2a_write_len,
};
use crate::f2a_cube_ffi::cube::{
    sift_dim_limit, sift_dim_size, sift_scube_dset_append, sift_scube_dset_ids, sift_scube_free,
};
use crate::f2a_cube_ffi::cubewire::{
    scube_read_ext_inner, scube_read_header_inner, scube_write_ex_vec,
};
use crate::f2a_cube_ffi::dim::sift_sdim_sort;
use crate::f2a_cube_ffi::extrema::{
    dim_rec, i128_from_a8, i128_to_a8, mm_andnot, mm_any, mm_test, rec_bins_mut, rec_cnt_mut,
    rec_ext_mut, rec_key, rec_m_mut, shape_bin_ord,
};
use crate::f2a_cube_ffi::wire::{
    SIFT_EXT_TOP2_MIN_ROWS, SIFT_EXT_WIRE_COUNTS, SIFT_EXT_WIRE_TOP2, SIFT_SCUBE_EXTERNAL_DSETS,
    SIFT_SCUBE_EXTERNAL_GROUPS, WireCurC, ext_top2_min_rows, get_dim_ext_counts, get_dim_ext_top2,
    put_dim_ext_counts, put_dim_ext_top2, put_mm, put_pod, put_u8, put_var, put_var128, si_append,
    wire_unzig, wire_unzig128, wire_zig, wire_zig128,
};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};

pub(crate) mod frames;
pub(crate) mod rebind;

pub(crate) use frames::{
    opt_stream_read_frame_inner, put_dim_sparse_vec, put_dset_frame_vec, put_one_dset_vec,
};
pub use frames::{
    sift_opt_dset_present_mask, sift_opt_get_dset_frame, sift_opt_get_one_dset,
    sift_opt_group_present_mask, sift_rs_f2a_opt_put_dset_frame, sift_rs_f2a_opt_put_one_dset,
    sift_rs_f2a_opt_stream_read_frame, sift_rs_f2a_opt_stream_verify,
};
pub(crate) use rebind::{opt_rebind_cube_vec, put_group_frame_vec};
pub use rebind::{
    sift_opt_get_dim_head, sift_opt_get_dim_meas_tail, sift_opt_get_dim_sparse,
    sift_opt_get_extrema, sift_opt_get_group_frame, sift_rs_f2a_opt_put_dim_sparse,
    sift_rs_f2a_opt_put_group_frame, sift_rs_f2a_opt_rebind_cube, sift_rs_f2a_opt_rebind_months,
};

#[cfg(feature = "testing")]
#[repr(transparent)]
#[derive(Debug)]
pub struct SyncOptStats(core::cell::UnsafeCell<crate::f2a_cube_ffi::abi::SiftScopeOptStreamStatsC>);

// SAFETY: PostgreSQL backend-local testing counters; C reads/writes the same symbol.
#[cfg(feature = "testing")]
unsafe impl Sync for SyncOptStats {}

#[cfg(feature = "testing")]
impl SyncOptStats {
    #[inline]
    pub const fn as_ptr(&self) -> *mut crate::f2a_cube_ffi::abi::SiftScopeOptStreamStatsC {
        self.0.get()
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_f2_scope_opt_stats: SyncOptStats = SyncOptStats(core::cell::UnsafeCell::new(
    crate::f2a_cube_ffi::abi::SiftScopeOptStreamStatsC {
        dset_stream_reads: 0,
        dset_stream_bytes: 0,
        lazy_group_reads: 0,
        lazy_group_bytes: 0,
        dset_packed_bytes: 0,
        lazy_group_packed_bytes: 0,
        fanout_folds: 0,
        membership_spills: 0,
    },
));

const MAXIMUM_ALIGNOF: u64 = 8;

unsafe fn writer_init_one(
    w: *mut SiftOptStreamWriterC,
    magic: u32,
    mcxt: *mut HostMemCtx,
    limit: u64,
    budget: *mut c_void,
) {
    // SAFETY: `w` is valid.
    unsafe {
        ptr::write_bytes(w, 0, 1);
        (*w).magic = magic;
        (*w).mcxt = mcxt;
        (*w).limit = limit;
        (*w).budget = budget;
    }
}

unsafe fn writer_activate(w: &mut SiftOptStreamWriterC, err: *mut SiftErrBuf) -> SiftStatus {
    if w.active {
        return SiftStatus::Ok;
    }
    let rlim = (w.limit / 8).max(4096);
    let llim = (w.limit / 4).max(8192);
    // SAFETY: initializes pools via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe {
        sift_f2a_scpool_init_blk(
            w.payload.as_mut_ptr().cast::<c_void>(),
            w.mcxt,
            w.limit,
            SIFT_SCOPE_SPILL_BLK,
            1,
            err,
        )
    });
    for (pool, lim) in [
        (w.restarts.as_mut_ptr().cast::<c_void>(), rlim),
        (w.lengths.as_mut_ptr().cast::<c_void>(), llim),
    ] {
        // SAFETY: initializes index pool.
        crate::try_status!(unsafe { sift_f2a_scpool_init(pool, w.mcxt, lim, err) });
    }
    if !w.budget.is_null() {
        // SAFETY: attaches shared budget to pools.
        unsafe {
            sift_f2a_scpool_attach_budget(w.payload.as_mut_ptr().cast::<c_void>(), w.budget);
            sift_f2a_scpool_attach_budget(w.restarts.as_mut_ptr().cast::<c_void>(), w.budget);
            sift_f2a_scpool_attach_budget(w.lengths.as_mut_ptr().cast::<c_void>(), w.budget);
        }
    }
    w.active = true;
    SiftStatus::Ok
}

unsafe fn writer_close_one(
    w: &mut SiftOptStreamWriterC,
    unwind: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !w.active {
        return SiftStatus::Ok;
    }
    // SAFETY: closes pools via `SIFT_HOST_TRY`.
    let s1 = unsafe { sift_f2a_scpool_close(w.payload.as_mut_ptr().cast::<c_void>(), unwind, err) };
    // SAFETY: closes restarts pool.
    let s2 =
        unsafe { sift_f2a_scpool_close(w.restarts.as_mut_ptr().cast::<c_void>(), unwind, err) };
    // SAFETY: closes lengths pool.
    let s3 = unsafe { sift_f2a_scpool_close(w.lengths.as_mut_ptr().cast::<c_void>(), unwind, err) };
    w.active = false;
    if !s1.is_ok() {
        s1
    } else if !s2.is_ok() {
        s2
    } else {
        s3
    }
}

/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_opt_writers_init(
    w: *mut SiftOptWritersC,
    mcxt: *mut HostMemCtx,
    limit: u64,
    budget: *mut c_void,
) {
    // SAFETY: `w` is valid.
    unsafe {
        writer_init_one(
            ptr::addr_of_mut!((*w).dset),
            SIFT_OPT_STREAM_MAGIC_DSET,
            mcxt,
            limit,
            budget,
        );
        writer_init_one(
            ptr::addr_of_mut!((*w).group),
            SIFT_OPT_STREAM_MAGIC_GROUP,
            mcxt,
            limit,
            budget,
        );
    }
}

unsafe fn writer_set_budget_one(w: &mut SiftOptStreamWriterC, budget: *mut c_void) {
    w.budget = budget;
    if w.active && !budget.is_null() {
        // SAFETY: attaches budget to active pools.
        unsafe {
            sift_f2a_scpool_attach_budget(w.payload.as_mut_ptr().cast::<c_void>(), budget);
            sift_f2a_scpool_attach_budget(w.restarts.as_mut_ptr().cast::<c_void>(), budget);
            sift_f2a_scpool_attach_budget(w.lengths.as_mut_ptr().cast::<c_void>(), budget);
        }
    }
}

/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_opt_writers_set_budget(w: *mut SiftOptWritersC, budget: *mut c_void) {
    // SAFETY: `w` is valid.
    unsafe {
        writer_set_budget_one(&mut (*w).dset, budget);
        writer_set_budget_one(&mut (*w).group, budget);
    }
}

unsafe fn opt_read_footer(
    sec: *const SiftScopeSectionC,
    expect_magic: u32,
    ft: &mut SiftScopeOptStreamFooterC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `sec` is valid.
    let slen = unsafe { (*sec).len };
    let ft_sz = size_of::<SiftScopeOptStreamFooterC>() as u64;
    if slen < ft_sz {
        return Ok(false);
    }
    // SAFETY: reads footer via `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2a_bytes_read(
            sec.cast::<c_void>(),
            slen - ft_sz,
            ft_sz,
            ptr::from_mut(ft).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    if ft.magic != expect_magic
        || ft.version != SIFT_OPT_STREAM_VER
        || ft.flags != 0
        || ft.nframes == 0
    {
        return Ok(false);
    }
    if ft.nrestarts != ft.nframes.div_ceil(SIFT_OPT_STREAM_RESTART) {
        return Ok(false);
    }
    let rbytes = u64::from(ft.nrestarts) * (size_of::<u64>() as u64);
    let lbytes = u64::from(ft.nframes) * (size_of::<u32>() as u64);
    if ft.restarts_off > slen - ft_sz
        || rbytes > slen - ft_sz - ft.restarts_off
        || ft.lengths_off != ft.restarts_off + rbytes
        || lbytes != slen - ft_sz - ft.lengths_off
    {
        return Ok(false);
    }
    Ok(true)
}

unsafe fn writer_seed_one(
    w: &mut SiftOptStreamWriterC,
    sec: *const SiftScopeSectionC,
    opt_dir: *const SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `sec` is valid.
    if unsafe { (*sec).len } == 0 {
        return Ok(true);
    }
    let use_dir = if opt_dir.is_null() {
        false
    } else {
        // SAFETY: `opt_dir` is non-null.
        unsafe { (*opt_dir).len > 0 }
    };
    let dir_sec = if use_dir { opt_dir } else { sec };
    let mut ft = SiftScopeOptStreamFooterC::default();
    let ok = if use_dir {
        let mut r = false;
        // SAFETY: reads v2 directory footer via `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2a_opt_dir_read_footer(opt_dir.cast::<c_void>(), w.magic, &mut ft, &mut r, err)
        };
        if !st.is_ok() {
            return Err(st);
        }
        r
    } else {
        // SAFETY: reads v1 footer.
        unsafe { opt_read_footer(sec, w.magic, &mut ft, err)? }
    };
    if !ok {
        return Ok(false);
    }
    let last_cnt = ft.nframes - (ft.nrestarts - 1) * SIFT_OPT_STREAM_RESTART;
    let mut last_off = 0u64;
    let mut lens = [0u32; SIFT_OPT_STREAM_RESTART as usize];
    // SAFETY: reads last restart offset.
    let st = unsafe {
        sift_f2a_bytes_read(
            dir_sec.cast::<c_void>(),
            ft.restarts_off + u64::from(ft.nrestarts - 1) * 8,
            8,
            ptr::from_mut(&mut last_off).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: reads trailing frame lengths.
    let st = unsafe {
        sift_f2a_bytes_read(
            dir_sec.cast::<c_void>(),
            ft.lengths_off + u64::from(ft.nrestarts - 1) * u64::from(SIFT_OPT_STREAM_RESTART) * 4,
            u64::from(last_cnt) * 4,
            lens.as_mut_ptr().cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    for &l in &lens[..last_cnt as usize] {
        last_off += u64::from(l);
    }
    // SAFETY: `sec` and `dir_sec` are valid.
    unsafe {
        w.base_sec = *sec;
        w.base_dir_sec = *dir_sec;
    }
    w.base_nframes = ft.nframes;
    w.base_nrestarts = ft.nrestarts;
    w.base_pay_len = last_off;
    w.base_restarts_off = ft.restarts_off;
    w.base_lengths_off = ft.lengths_off;
    w.nframes = ft.nframes;
    w.nrestarts = ft.nrestarts;
    Ok(true)
}

pub(super) struct MetaOptInfo {
    pub(super) dset_sec: *const SiftScopeSectionC,
    pub(super) group_sec: *const SiftScopeSectionC,
    pub(super) opt_dir: *const SiftScopeSectionC,
    pub(super) cache0: *mut SiftOptStreamCacheC,
    pub(super) cache1: *mut SiftOptStreamCacheC,
}

pub(super) unsafe fn meta_opt_info(m: *const c_void) -> MetaOptInfo {
    let mut info = MetaOptInfo {
        dset_sec: ptr::null(),
        group_sec: ptr::null(),
        opt_dir: ptr::null(),
        cache0: ptr::null_mut(),
        cache1: ptr::null_mut(),
    };
    // SAFETY: queries optional stream sections from `m`.
    unsafe {
        sift_f2a_meta_opt_info(
            m,
            &mut info.dset_sec,
            &mut info.group_sec,
            &mut info.opt_dir,
            &mut info.cache0,
            &mut info.cache1,
        );
    }
    info
}

unsafe fn pool_append_bytes(
    pool: *mut c_void,
    bytes: &[u8],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if bytes.is_empty() {
        return Ok(());
    }
    // SAFETY: appends `bytes` to `pool`.
    let st = unsafe {
        sift_f2a_scpool_append(
            pool,
            bytes.as_ptr().cast::<c_void>(),
            bytes.len() as u64,
            err,
        )
    };
    if st.is_ok() { Ok(()) } else { Err(st) }
}

/// FFI entrypoint for `sift_opt_writers_seed`.
///
/// # Safety
/// `w` and `old` may be null or valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_opt_writers_seed(
    w: *mut SiftOptWritersC,
    old: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if w.is_null() || old.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: queries optional stream sections from `old`.
    let MetaOptInfo {
        dset_sec,
        group_sec,
        opt_dir,
        ..
    } = unsafe { meta_opt_info(old) };
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    // SAFETY: seeds dset writer.
    let ok1 = match unsafe { writer_seed_one(&mut wr.dset, dset_sec, opt_dir, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if ok1 {
        // SAFETY: seeds group writer.
        let ok2 = match unsafe { writer_seed_one(&mut wr.group, group_sec, opt_dir, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if ok2 {
            wr.base_src = old;
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_opt_writers_close`.
///
/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_writers_close(
    w: *mut SiftOptWritersC,
    unwind: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    // SAFETY: closes both stream writers.
    let s1 = unsafe { writer_close_one(&mut wr.dset, unwind, err) };
    // SAFETY: closes group stream writer.
    let s2 = unsafe { writer_close_one(&mut wr.group, unwind, err) };
    if !s1.is_ok() { s1 } else { s2 }
}

pub(crate) unsafe fn opt_stream_append_inner(
    w: &mut SiftOptStreamWriterC,
    data: &[u8],
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let ord = w.nframes;
    // SAFETY: activates pools if needed.
    let st = unsafe { writer_activate(w, err) };
    if !st.is_ok() {
        return Err(st);
    }
    if ord.is_multiple_of(SIFT_OPT_STREAM_RESTART) {
        // SAFETY: reads payload pool length and appends restart offset.
        let plen = unsafe { sift_f2a_scpool_len(w.payload.as_ptr().cast::<c_void>()) };
        let off = w.base_pay_len + plen;
        // SAFETY: appends restart offset.
        unsafe {
            pool_append_bytes(
                w.restarts.as_mut_ptr().cast::<c_void>(),
                &off.to_ne_bytes(),
                err,
            )?
        };
        w.nrestarts += 1;
    }
    // SAFETY: appends frame payload.
    unsafe { pool_append_bytes(w.payload.as_mut_ptr().cast::<c_void>(), data, err)? };
    let len32 = data.len() as u32;
    // SAFETY: appends frame length.
    unsafe {
        pool_append_bytes(
            w.lengths.as_mut_ptr().cast::<c_void>(),
            &len32.to_ne_bytes(),
            err,
        )?
    };
    w.nframes += 1;
    Ok(ord)
}

/// FFI entrypoint for `sift_opt_stream_append`.
///
/// # Safety
/// `w`, `data` (for `len` bytes), and `ord_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_stream_append(
    w: *mut SiftOptStreamWriterC,
    data: *const c_void,
    len: u32,
    ord_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sl = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `data` spans `len` bytes.
        unsafe { slice::from_raw_parts(data.cast::<u8>(), len as usize) }
    };
    // SAFETY: `w` is valid.
    match unsafe { opt_stream_append_inner(&mut *w, sl, err) } {
        Ok(ord) => {
            // SAFETY: `ord_out` is valid.
            unsafe { *ord_out = ord };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_opt_stream_emit`.
///
/// # Safety
/// `w`, `out`, `dir`, and `nsec` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_stream_emit(
    w: *mut SiftOptStreamWriterC,
    out: *mut c_void,
    dir: *mut c_void,
    nsec: *mut u32,
    tag: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    if (!wr.active && wr.base_nframes == 0) || wr.nframes == 0 {
        // SAFETY: closes unused pools.
        return unsafe { writer_close_one(wr, false, err) };
    }
    let mut s = 0u64;
    // SAFETY: begins section via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_f2a_emit_begin_section(out, dir, nsec, tag, &mut s, err) });
    let stream_part = |base_sec: *const SiftScopeSectionC,
                       base_off: u64,
                       base_len: u64,
                       pool: *mut c_void|
     -> SiftStatus {
        if base_len > 0 {
            // SAFETY: streams base section range.
            crate::try_status!(unsafe {
                sift_f2a_scope_stream_range(out, base_sec.cast::<c_void>(), base_off, base_len, err)
            });
        }
        if wr.active {
            // SAFETY: streams and closes pool.
            return unsafe { sift_f2a_scpool_stream_and_close(out, pool, err) };
        }
        SiftStatus::Ok
    };
    crate::try_status!(stream_part(
        &wr.base_sec,
        0,
        wr.base_pay_len,
        wr.payload.as_mut_ptr().cast(),
    ));
    // SAFETY: pads to 8 bytes.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out, err) });
    let stream_at = |off: u64, len: u64, pool: *mut c_void| -> Result<u64, SiftStatus> {
        // SAFETY: reads write offset.
        let at = unsafe { sift_f2a_write_len(out) } - s;
        let st = stream_part(&wr.base_dir_sec, off, len, pool);
        if st.is_ok() { Ok(at) } else { Err(st) }
    };
    let (restarts_off, lengths_off) = match stream_at(
        wr.base_restarts_off,
        u64::from(wr.base_nrestarts) * 8,
        wr.restarts.as_mut_ptr().cast(),
    )
    .and_then(|roff| {
        let loff = stream_at(
            wr.base_lengths_off,
            u64::from(wr.base_nframes) * 4,
            wr.lengths.as_mut_ptr().cast(),
        )?;
        Ok((roff, loff))
    }) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let ft = SiftScopeOptStreamFooterC {
        magic: wr.magic,
        version: SIFT_OPT_STREAM_VER,
        flags: 0,
        nframes: wr.nframes,
        nrestarts: wr.nrestarts,
        restarts_off,
        lengths_off,
    };
    // SAFETY: writes footer.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_pod_st(out, &ft, err) });
    // SAFETY: ends section.
    let st = unsafe { sift_f2a_emit_end_section(out, dir, nsec, s, err) };
    wr.active = false;
    st
}
