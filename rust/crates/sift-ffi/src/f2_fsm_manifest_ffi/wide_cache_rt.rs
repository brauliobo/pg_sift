//! Wide block LRU cache & DSM stats runtime migrated out of `core_f2_io_leaf_pg.c`.

use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::core_f2_leaf::{
    CurrentMemoryContext, SiftCoreF2PgArgs, cf2_op, pfree, sift_cf2_rt_wide_lru_op,
};
use super::pg_io::pg_call_res;
use crate::guard::host_try;
use crate::r3_core_ffi::CRelFileLocator;

const SIFT_WIDE_BLOCK_SIZE: usize = 64 * 1024;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWideIoStats {
    pub blocks_read: u64,
    pub disk_bytes_read: u64,
    pub raw_bytes_served: u64,
    pub streams_opened: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftBlockCacheKey {
    pub locator: CRelFileLocator,
    pub header_blk: u32,
    pub part_id: u32,
    pub part_gen: u64,
    pub stream_id: u32,
    pub block_idx: u32,
    pub cacheable: bool,
    pub cache_put: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct WideBlkKey {
    locator: CRelFileLocator,
    header_blk: u32,
    part_id: u32,
    part_gen: u64,
    stream_id: u32,
    block_idx: u32,
}

thread_local! {
    static WIDE_IO_STATS: RefCell<CSiftWideIoStats> = RefCell::new(CSiftWideIoStats::default());
}

#[inline]
fn wide_stat_add(idx: usize, delta: u64) {
    WIDE_IO_STATS.with(|c| {
        let mut s = c.borrow_mut();
        match idx {
            0 => s.blocks_read += delta,
            1 => s.disk_bytes_read += delta,
            2 => s.raw_bytes_served += delta,
            3 => s.streams_opened += delta,
            4 => s.cache_hits += delta,
            5 => s.cache_misses += delta,
            _ => {}
        }
    });
    #[cfg(feature = "testing")]
    {
        let ws = super::core_f2_dsm_rt::wide_shm_slot();
        if !ws.is_null() {
            unsafe { (*ws).v[idx].fetch_add(delta, Ordering::Relaxed) };
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ios_wide_note_stream() {
    wide_stat_add(3, 1);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ios_wide_note_disk(bytes: u64) {
    wide_stat_add(1, bytes);
}

unsafe fn load_slice(
    key: &CSiftBlockCacheKey,
    slice_off: u32,
    slice_len: u32,
    dst: *mut u8,
    raw: *mut u8,
    loader: *const c_void,
    loader_arg: *mut c_void,
) -> Result<u32, SiftError> {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = loader.cast_mut();
    a.p[1] = loader_arg;
    a.p[2] = raw.cast();
    host_try(|eb| unsafe { cf2_op(106, &mut a, eb) })?;
    let got = a.n[0];
    wide_stat_add(5, 1);
    if got == 0 {
        return Ok(0);
    }
    if u64::from(slice_off) + u64::from(slice_len) > u64::from(got) {
        return Err(SiftError::Invariant {
            msg: format!(
                "sift: wide stream {} block {} returned {got} bytes, need [{slice_off}, +{slice_len})",
                key.stream_id, key.block_idx
            ),
        });
    }
    unsafe {
        ptr::copy_nonoverlapping(raw.add(slice_off as usize), dst, slice_len as usize);
    }
    Ok(got)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ios_wide_read_block(
    key_ptr: *const CSiftBlockCacheKey,
    slice_off: u32,
    slice_len: u32,
    dst: *mut u8,
    loader: *const c_void,
    loader_arg: *mut c_void,
) {
    pg_call_res(ptr::null_mut(), || unsafe {
        let key = &*key_ptr;
        wide_stat_add(0, 1);
        wide_stat_add(2, u64::from(slice_len));
        let wk = WideBlkKey {
            locator: key.locator,
            header_blk: key.header_blk,
            part_id: key.part_id,
            part_gen: key.part_gen,
            stream_id: key.stream_id,
            block_idx: key.block_idx,
        };
        let use_cache =
            key.cacheable && crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes() > 0;
        if use_cache {
            let mut bytes = 0u32;
            let mut data: *mut c_void = ptr::null_mut();
            let e = sift_cf2_rt_wide_lru_op(
                0,
                (&raw const wk).cast(),
                ptr::null_mut(),
                &mut bytes,
                &mut data,
            );
            if !e.is_null() {
                wide_stat_add(4, 1);
                if u64::from(slice_off) + u64::from(slice_len) > u64::from(bytes) {
                    return Err(SiftError::Invariant {
                        msg: format!(
                            "sift: wide stream {} block {} cached {bytes} bytes, need [{slice_off}, +{slice_len})",
                            key.stream_id, key.block_idx
                        ),
                    });
                }
                ptr::copy_nonoverlapping(
                    data.cast::<u8>().add(slice_off as usize),
                    dst,
                    slice_len as usize,
                );
                return Ok(());
            }
        }
        let cache_cx = if use_cache && key.cache_put {
            sift_cf2_rt_wide_lru_op(
                1,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } else {
            ptr::null_mut()
        };
        let try_cache = !cache_cx.is_null();
        let mut aa = SiftCoreF2PgArgs::default();
        aa.p[0] = if try_cache {
            cache_cx
        } else {
            CurrentMemoryContext.cast()
        };
        aa.u[0] = SIFT_WIDE_BLOCK_SIZE as u64;
        host_try(|eb| cf2_op(1, &mut aa, eb))?;
        let raw = aa.p[1].cast::<u8>();
        let load_res = load_slice(key, slice_off, slice_len, dst, raw, loader, loader_arg);
        if try_cache {
            match load_res {
                Ok(0) => {
                    sift_cf2_rt_wide_lru_op(
                        3,
                        ptr::null(),
                        raw.cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    return Ok(());
                }
                Ok(mut got) => {
                    let mut dptr: *mut c_void = raw.cast();
                    let _ = sift_cf2_rt_wide_lru_op(
                        2,
                        (&raw const wk).cast(),
                        ptr::null_mut(),
                        &mut got,
                        &mut dptr,
                    );
                    return Ok(());
                }
                Err(err) => {
                    sift_cf2_rt_wide_lru_op(
                        3,
                        ptr::null(),
                        raw.cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    return Err(err);
                }
            }
        }
        pfree(raw.cast());
        load_res.map(|_| ())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ios_wide_stats() -> *const CSiftWideIoStats {
    #[cfg(feature = "testing")]
    {
        let ws = super::core_f2_dsm_rt::wide_shm_slot();
        if !ws.is_null() {
            WIDE_IO_STATS.with(|c| {
                let mut s = c.borrow_mut();
                unsafe {
                    s.blocks_read = (*ws).v[0].load(Ordering::Relaxed);
                    s.disk_bytes_read = (*ws).v[1].load(Ordering::Relaxed);
                    s.raw_bytes_served = (*ws).v[2].load(Ordering::Relaxed);
                    s.streams_opened = (*ws).v[3].load(Ordering::Relaxed);
                    s.cache_hits = (*ws).v[4].load(Ordering::Relaxed);
                    s.cache_misses = (*ws).v[5].load(Ordering::Relaxed);
                }
            });
        }
    }
    WIDE_IO_STATS.with(|c| c.as_ptr().cast_const())
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ios_wide_stats_reset() {
    WIDE_IO_STATS.with(|c| *c.borrow_mut() = CSiftWideIoStats::default());
    #[cfg(feature = "testing")]
    {
        let ws = super::core_f2_dsm_rt::wide_shm_slot();
        if !ws.is_null() {
            for j in 0..6 {
                unsafe { (*ws).v[j].store(0, Ordering::Relaxed) };
            }
        }
    }
}
