//! Live C-ABI FFI shims for Format 2 vacuum merge runs (`vac_runs_host.c`),
//! rewrite bound-key & validate presence bitmap (`dml_pg.c`), parallel scan
//! image queue & prune tag scan (`scan_pg.c`), and path-ready cache (`aux_pg.c`),
//! backed by `#![forbid(unsafe_code)]` `sift-table-am::vac_runs_engine`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_am::vac_order::SIFT_VAC_BOUND_BYTES;
use sift_table_am::vac_runs_engine::{
    F2ParImageQueue, F2PathReadyRegistry, F2ValidateBitmap, StrayRangeNode, VacItemMeta,
    VacRunStream, VacSortKey, VacSpoolHost, increment_bound_key, sel_popcount, tags_has_wide_blob,
    vac_runs_finish_engine,
};

use crate::ffi_guard;
use crate::guard::host_try;
use crate::guard::{opt_slice, opt_slice_mut};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStrayRange {
    pub lo: [u8; SIFT_VAC_BOUND_BYTES],
    pub hi: [u8; SIFT_VAC_BOUND_BYTES],
    pub live: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVacItemMeta {
    pub nbytes: u64,
    pub xid: u64,
    pub gen_id: u64,
    pub part_xid: u64,
    pub part_gen: u64,
    pub lo: [u8; SIFT_VAC_BOUND_BYTES],
    pub hi: [u8; SIFT_VAC_BOUND_BYTES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVacSpoolIo {
    pub a: u64,
    pub b: u64,
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub meta: CVacItemMeta,
    pub range: CStrayRange,
}

impl Default for CVacSpoolIo {
    fn default() -> Self {
        Self {
            a: 0,
            b: 0,
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            meta: CVacItemMeta {
                nbytes: 0,
                xid: 0,
                gen_id: 0,
                part_xid: 0,
                part_gen: 0,
                lo: [0; SIFT_VAC_BOUND_BYTES],
                hi: [0; SIFT_VAC_BOUND_BYTES],
            },
            range: CStrayRange {
                lo: [0; SIFT_VAC_BOUND_BYTES],
                hi: [0; SIFT_VAC_BOUND_BYTES],
                live: false,
            },
        }
    }
}

use crate::r3_tbl2_ffi::pg_leaf::am::vac_spool_io_try as sift_f2_vac_spool_io_try;

const VOP_POOL_OPEN: c_int = 1;
const VOP_CLOSE: c_int = 2;
const VOP_REWIND: c_int = 3;
const VOP_LEN: c_int = 4;
const VOP_SEEK: c_int = 5;
const VOP_READ: c_int = 6;
const VOP_WRITE: c_int = 7;
const VOP_CFI: c_int = 8;
const VOP_LOG_PASSES: c_int = 9;
const VOP_LOG_HOST: c_int = 10;
const VOP_LOG_TOTAL: c_int = 11;
const VOP_TREE_OPEN: c_int = 12;
const VOP_TREE_CLOSE: c_int = 13;
const VOP_TREE_READ: c_int = 14;
const VOP_TREE_WRITE: c_int = 15;

struct PgVacSpoolHost {
    pool: *mut c_void,
}

impl PgVacSpoolHost {
    fn call(&self, op: c_int, mut io: CVacSpoolIo) -> Result<CVacSpoolIo, SiftError> {
        // SAFETY: `sift_f2_vac_spool_io_try` wraps PG calls inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_f2_vac_spool_io_try(self.pool, op, &mut io, eb) })?;
        Ok(io)
    }
}

impl VacSpoolHost for PgVacSpoolHost {
    type Err = SiftError;

    fn pool_open(&mut self) -> Result<usize, Self::Err> {
        Ok(self.call(VOP_POOL_OPEN, CVacSpoolIo::default())?.p0 as usize)
    }

    fn spool_close(&mut self, sp: usize) -> Result<(), Self::Err> {
        self.call(
            VOP_CLOSE,
            CVacSpoolIo {
                p0: sp as *mut c_void,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn spool_rewind(&mut self, sp: usize) -> Result<(), Self::Err> {
        self.call(
            VOP_REWIND,
            CVacSpoolIo {
                p0: sp as *mut c_void,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn spool_len_items(&mut self, sp: usize) -> Result<u64, Self::Err> {
        Ok(self
            .call(
                VOP_LEN,
                CVacSpoolIo {
                    p0: sp as *mut c_void,
                    ..Default::default()
                },
            )?
            .a)
    }

    fn spool_seek_item(&mut self, sp: usize, idx: u64) -> Result<(), Self::Err> {
        self.call(
            VOP_SEEK,
            CVacSpoolIo {
                a: idx,
                p0: sp as *mut c_void,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn spool_read_item(&mut self, sp: usize, buf: &mut [u8]) -> Result<VacItemMeta, Self::Err> {
        let r = self.call(
            VOP_READ,
            CVacSpoolIo {
                p0: sp as *mut c_void,
                p1: buf.as_mut_ptr().cast(),
                ..Default::default()
            },
        )?;
        Ok(VacItemMeta {
            nbytes: r.meta.nbytes,
            key: VacSortKey {
                xid: r.meta.xid,
                gen_id: r.meta.gen_id,
                part_xid: r.meta.part_xid,
                part_gen: r.meta.part_gen,
                lo: r.meta.lo,
            },
            key_hi: r.meta.hi,
        })
    }

    fn spool_write_item(
        &mut self,
        sp: usize,
        buf: &[u8],
        xid: u64,
        gen_id: u64,
    ) -> Result<(), Self::Err> {
        self.call(
            VOP_WRITE,
            CVacSpoolIo {
                a: xid,
                b: gen_id,
                p0: sp as *mut c_void,
                p1: buf.as_ptr().cast_mut().cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn check_interrupts(&mut self) -> Result<(), Self::Err> {
        self.call(VOP_CFI, CVacSpoolIo::default()).map(|_| ())
    }

    fn log_merge_passes(&mut self, passes: u32) -> Result<(), Self::Err> {
        self.call(
            VOP_LOG_PASSES,
            CVacSpoolIo {
                a: u64::from(passes),
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn log_host_attached(&mut self, gen_id: u64, attached: u64) -> Result<(), Self::Err> {
        self.call(
            VOP_LOG_HOST,
            CVacSpoolIo {
                a: gen_id,
                b: attached,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn log_total_attached(&mut self, strays: u64, attached: u64) -> Result<(), Self::Err> {
        self.call(
            VOP_LOG_TOTAL,
            CVacSpoolIo {
                a: strays,
                b: attached,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn tree_open(&mut self, nnodes: u64) -> Result<usize, Self::Err> {
        Ok(self
            .call(
                VOP_TREE_OPEN,
                CVacSpoolIo {
                    a: nnodes,
                    ..Default::default()
                },
            )?
            .p0 as usize)
    }

    fn tree_close(&mut self, handle: usize) -> Result<(), Self::Err> {
        self.call(
            VOP_TREE_CLOSE,
            CVacSpoolIo {
                p0: handle as *mut c_void,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn tree_read(&mut self, handle: usize, idx: u64) -> Result<StrayRangeNode, Self::Err> {
        let r = self.call(
            VOP_TREE_READ,
            CVacSpoolIo {
                a: idx,
                p0: handle as *mut c_void,
                ..Default::default()
            },
        )?;
        Ok(StrayRangeNode {
            lo: r.range.lo,
            hi: r.range.hi,
            live: r.range.live,
        })
    }

    fn tree_write(
        &mut self,
        handle: usize,
        idx: u64,
        node: StrayRangeNode,
    ) -> Result<(), Self::Err> {
        self.call(
            VOP_TREE_WRITE,
            CVacSpoolIo {
                a: idx,
                p0: handle as *mut c_void,
                range: CStrayRange {
                    lo: node.lo,
                    hi: node.hi,
                    live: node.live,
                },
                ..Default::default()
            },
        )
        .map(|_| ())
    }
}

thread_local! {
    static F2_PAR_IMAGES: RefCell<F2ParImageQueue> = RefCell::new(F2ParImageQueue::default());
    static F2_PATH_READY: RefCell<F2PathReadyRegistry> = RefCell::new(F2PathReadyRegistry::default());
}

/// Runs `sift_vac_runs_finish` completely in safe Rust with zero-longjmp `SIFT_HOST_TRY` I/O.
///
/// # Safety
/// All pointers must be valid; `out` and `err` must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2_vac_runs_finish(
    pool: *mut c_void,
    file0: *mut c_void,
    file1: *mut c_void,
    runs_n: u32,
    by_key: bool,
    mixed: bool,
    item_size: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut host = PgVacSpoolHost { pool };
        let stream = VacRunStream {
            file: [file0 as usize, file1 as usize],
            runs: runs_n,
            by_key,
            last: VacSortKey::default(),
        };
        let sp = vac_runs_finish_engine(&mut host, stream, mixed, item_size)?;
        if !out.is_null() {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = sp as *mut c_void };
        }
        Ok(())
    })
}

/// Increments a 40-byte big-endian bound key in place (`rw_write_dels` in `dml_pg.c`).
///
/// # Safety
/// `key` must point to 40 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_bound_key_inc(key: *mut u8) -> bool {
    if key.is_null() {
        return false;
    }
    // SAFETY: caller guarantees 40 writable bytes.
    let s = unsafe { opt_slice_mut(key, SIFT_VAC_BOUND_BYTES) };
    let mut arr = [0u8; SIFT_VAC_BOUND_BYTES];
    arr.copy_from_slice(s);
    let ok = increment_bound_key(&mut arr);
    s.copy_from_slice(&arr);
    ok
}

/// Allocates a `F2ValidateBitmap` for `sift_r3_am_index_validate_try` (`dml_pg.c`).
///
/// # Safety
/// `step_out` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_val_bmp_new(
    nb: u64,
    budget_bytes: usize,
    step_out: *mut u64,
) -> *mut c_void {
    let bmp = F2ValidateBitmap::new(nb, budget_bytes);
    if !step_out.is_null() {
        // SAFETY: writable pointer.
        unsafe { *step_out = bmp.step };
    }
    Box::into_raw(Box::new(bmp)).cast::<c_void>()
}

/// # Safety
/// `bmp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_val_bmp_clear(bmp: *mut c_void) {
    if !bmp.is_null() {
        // SAFETY: valid `F2ValidateBitmap`.
        unsafe { &mut *bmp.cast::<F2ValidateBitmap>() }.clear();
    }
}

/// # Safety
/// `bmp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_val_bmp_mark(
    bmp: *mut c_void,
    blk: u32,
    off: u16,
    from_blk: u64,
) {
    if !bmp.is_null() {
        // SAFETY: valid `F2ValidateBitmap`.
        unsafe { &mut *bmp.cast::<F2ValidateBitmap>() }.mark(blk, off, from_blk);
    }
}

/// # Safety
/// `bmp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_val_bmp_test(
    bmp: *const c_void,
    blk: u32,
    off: u16,
    from_blk: u64,
) -> bool {
    if bmp.is_null() {
        return false;
    }
    // SAFETY: valid `F2ValidateBitmap`.
    unsafe { &*bmp.cast::<F2ValidateBitmap>() }.is_set(blk, off, from_blk)
}

/// # Safety
/// `bmp` must be null or returned by `sift_rs_f2_val_bmp_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_val_bmp_free(bmp: *mut c_void) {
    if !bmp.is_null() {
        // SAFETY: created via `Box::into_raw`.
        let _ = unsafe { Box::from_raw(bmp.cast::<F2ValidateBitmap>()) };
    }
}

/// Parallel scan image queue (`scan_pg.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_par_img_push(relid: u32, subid: u32, ptr: *mut c_void) {
    F2_PAR_IMAGES.with(|q| q.borrow_mut().push(relid, subid, ptr as usize));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_par_img_take(relid: u32) -> *mut c_void {
    F2_PAR_IMAGES.with(|q| {
        q.borrow_mut()
            .take_rel(relid)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_par_img_clear() {
    F2_PAR_IMAGES.with(|q| q.borrow_mut().clear());
}

/// Handles subxact commit/abort on `F2_PAR_IMAGES`, invoking `free_cb` on aborted images.
///
/// # Safety
/// `free_cb` must be a valid callback when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_par_img_subxact(
    is_commit: bool,
    subid: u32,
    parent: u32,
    free_cb: Option<unsafe extern "C" fn(*mut c_void)>,
) {
    let aborted = F2_PAR_IMAGES.with(|q| q.borrow_mut().on_subxact(is_commit, subid, parent));
    if let Some(cb) = free_cb {
        for p in aborted {
            // SAFETY: caller provides valid cleanup callback.
            unsafe { cb(p as *mut c_void) };
        }
    }
}

/// Checks if `tags[0..nrows]` contains `SIFT_COLTAG_WIDE_BLOB` (`scan_pg.c`).
///
/// # Safety
/// `tags` must cover `nrows` readable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_tags_has_wide(tags: *const u8, nrows: u16) -> bool {
    if tags.is_null() {
        return false;
    }
    // SAFETY: caller provides `nrows` readable bytes.
    tags_has_wide_blob(unsafe { opt_slice(tags, usize::from(nrows)) })
}

/// Counts set bits in `sel[0..ceil(nrows/64)]` (`scan_pg.c`).
///
/// # Safety
/// `sel` must cover `ceil(nrows/64)` readable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_sel_popcount(sel: *const u64, nrows: u16) -> u16 {
    if sel.is_null() {
        return 0;
    }
    let nw = usize::from(nrows).div_ceil(64);
    // SAFETY: caller provides `nw` readable `u64`s.
    sel_popcount(unsafe { opt_slice(sel, nw) }, nrows)
}

/// Path-ready cache replacing `HTAB *path_parts` in `aux_pg.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_path_ready_has(store: *const c_void, gen_id: u64) -> bool {
    F2_PATH_READY.with(|r| r.borrow().contains(store as usize, gen_id))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_path_ready_put(store: *const c_void, gen_id: u64) {
    F2_PATH_READY.with(|r| r.borrow_mut().insert(store as usize, gen_id));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_path_ready_drop(store: *mut c_void) {
    F2_PATH_READY.with(|r| r.borrow_mut().drop_store(store as usize));
}
