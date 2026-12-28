use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub use sift_pg_core::sys::shm::tbl_vac_runs::CStrayRange;
use sift_table_am::vac_order::SIFT_VAC_BOUND_BYTES;
use sift_table_am::vac_runs_engine::{
    F2ParImageQueue, F2PathReadyRegistry, F2ValidateBitmap, StrayRangeNode, VacItemMeta,
    VacRunStream, VacSortKey, VacSpoolHost, increment_bound_key, sel_popcount, tags_has_wide_blob,
    vac_runs_finish_engine,
};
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
use crate::leaf::am::vac_spool_io_try as sift_f2_vac_spool_io_try;
const VEXPR_POOL_OPEN: c_int = 1;
const VEXPR_CLOSE: c_int = 2;
const VEXPR_REWIND: c_int = 3;
const VEXPR_LEN: c_int = 4;
const VEXPR_SEEK: c_int = 5;
const VEXPR_READ: c_int = 6;
const VEXPR_WRITE: c_int = 7;
const VEXPR_CFI: c_int = 8;
const VEXPR_LOG_PASSES: c_int = 9;
const VEXPR_LOG_HOST: c_int = 10;
const VEXPR_LOG_TOTAL: c_int = 11;
const VEXPR_TREE_OPEN: c_int = 12;
const VEXPR_TREE_CLOSE: c_int = 13;
const VEXPR_TREE_READ: c_int = 14;
const VEXPR_TREE_WRITE: c_int = 15;
struct PgVacSpoolHost {
    pool: *mut c_void,
}
impl PgVacSpoolHost {
    fn call(&self, op: c_int, mut io: CVacSpoolIo) -> Result<CVacSpoolIo, SiftError> {
        unsafe { sift_f2_vac_spool_io_try(self.pool, op, &mut io) }?;
        Ok(io)
    }
}
impl VacSpoolHost for PgVacSpoolHost {
    type Err = SiftError;
    fn pool_open(&mut self) -> Result<usize, Self::Err> {
        Ok(self.call(VEXPR_POOL_OPEN, CVacSpoolIo::default())?.p0 as usize)
    }
    fn spool_close(&mut self, sp: usize) -> Result<(), Self::Err> {
        self.call(
            VEXPR_CLOSE,
            CVacSpoolIo {
                p0: (sp as *mut u8).cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }
    fn spool_rewind(&mut self, sp: usize) -> Result<(), Self::Err> {
        self.call(
            VEXPR_REWIND,
            CVacSpoolIo {
                p0: (sp as *mut u8).cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }
    fn spool_len_items(&mut self, sp: usize) -> Result<u64, Self::Err> {
        Ok(self
            .call(
                VEXPR_LEN,
                CVacSpoolIo {
                    p0: (sp as *mut u8).cast(),
                    ..Default::default()
                },
            )?
            .a)
    }
    fn spool_seek_item(&mut self, sp: usize, idx: u64) -> Result<(), Self::Err> {
        self.call(
            VEXPR_SEEK,
            CVacSpoolIo {
                a: idx,
                p0: (sp as *mut u8).cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }
    fn spool_read_item(&mut self, sp: usize, buf: &mut [u8]) -> Result<VacItemMeta, Self::Err> {
        let r = self.call(
            VEXPR_READ,
            CVacSpoolIo {
                p0: (sp as *mut u8).cast(),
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
            VEXPR_WRITE,
            CVacSpoolIo {
                a: xid,
                b: gen_id,
                p0: (sp as *mut u8).cast(),
                p1: buf.as_ptr().cast_mut().cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }
    fn check_interrupts(&mut self) -> Result<(), Self::Err> {
        self.call(VEXPR_CFI, CVacSpoolIo::default()).map(|_| ())
    }
    fn log_merge_passes(&mut self, passes: u32) -> Result<(), Self::Err> {
        self.call(
            VEXPR_LOG_PASSES,
            CVacSpoolIo {
                a: u64::from(passes),
                ..Default::default()
            },
        )
        .map(|_| ())
    }
    fn log_host_attached(&mut self, gen_id: u64, attached: u64) -> Result<(), Self::Err> {
        self.call(
            VEXPR_LOG_HOST,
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
            VEXPR_LOG_TOTAL,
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
                VEXPR_TREE_OPEN,
                CVacSpoolIo {
                    a: nnodes,
                    ..Default::default()
                },
            )?
            .p0 as usize)
    }
    fn tree_close(&mut self, handle: usize) -> Result<(), Self::Err> {
        self.call(
            VEXPR_TREE_CLOSE,
            CVacSpoolIo {
                p0: (handle as *mut u8).cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }
    fn tree_read(&mut self, handle: usize, idx: u64) -> Result<StrayRangeNode, Self::Err> {
        let r = self.call(
            VEXPR_TREE_READ,
            CVacSpoolIo {
                a: idx,
                p0: (handle as *mut u8).cast(),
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
            VEXPR_TREE_WRITE,
            CVacSpoolIo {
                a: idx,
                p0: (handle as *mut u8).cast(),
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
sift_pg_base::pg_backend_local! {
    static F2_PAR_IMAGES: RefCell<F2ParImageQueue> = RefCell::new(F2ParImageQueue::default());
    static F2_PATH_READY: RefCell<F2PathReadyRegistry> = RefCell::new(F2PathReadyRegistry::default());
}
#[derive(Debug)]
pub struct SiftRsF2VacRunsFinishArgs {
    pub pool: *mut c_void,
    pub file0: *mut c_void,
    pub file1: *mut c_void,
    pub runs_n: u32,
    pub by_key: bool,
    pub mixed: bool,
    pub item_size: usize,
    pub out: *mut *mut c_void,
}
pub unsafe fn sift_rs_f2_vac_runs_finish(
    SiftRsF2VacRunsFinishArgs {
        pool,
        file0,
        file1,
        runs_n,
        by_key,
        mixed,
        item_size,
        out,
    }: SiftRsF2VacRunsFinishArgs,
) -> Result<(), sift_host::SiftError> {
    let mut host = PgVacSpoolHost { pool };
    let stream = VacRunStream {
        file: [file0 as usize, file1 as usize],
        runs: runs_n,
        by_key,
        last: VacSortKey::default(),
    };
    let sp = vac_runs_finish_engine(&mut host, stream, mixed, item_size)?;
    if !out.is_null() {
        unsafe { *out = (sp as *mut u8).cast() };
    }
    Ok(())
}
pub unsafe fn sift_rs_f2_bound_key_inc(key: *mut u8) -> bool {
    if key.is_null() {
        return false;
    }
    let s = unsafe { opt_slice_mut(key, SIFT_VAC_BOUND_BYTES) };
    let mut arr = [0u8; SIFT_VAC_BOUND_BYTES];
    arr.copy_from_slice(s);
    let ok = increment_bound_key(&mut arr);
    s.copy_from_slice(&arr);
    ok
}
pub unsafe fn sift_rs_f2_val_bmp_new(
    nb: u64,
    budget_bytes: usize,
    step_out: *mut u64,
) -> *mut F2ValidateBitmap {
    let bmp = F2ValidateBitmap::new(nb, budget_bytes);
    unsafe { sift_pg_base::guard::write_opt(step_out, bmp.step) };
    Box::into_raw(Box::new(bmp))
}
pub unsafe fn sift_rs_f2_val_bmp_clear(bmp: *mut F2ValidateBitmap) {
    if !bmp.is_null() {
        unsafe { &mut *bmp }.clear();
    }
}
pub unsafe fn sift_rs_f2_val_bmp_mark(
    bmp: *mut F2ValidateBitmap,
    blk: u32,
    off: u16,
    from_blk: u64,
) {
    if !bmp.is_null() {
        unsafe { &mut *bmp }.mark(blk, off, from_blk);
    }
}
pub unsafe fn sift_rs_f2_val_bmp_test(
    bmp: *const F2ValidateBitmap,
    blk: u32,
    off: u16,
    from_blk: u64,
) -> bool {
    if bmp.is_null() {
        return false;
    }
    unsafe { &*bmp }.is_set(blk, off, from_blk)
}
pub unsafe fn sift_rs_f2_val_bmp_free(bmp: *mut F2ValidateBitmap) {
    if !bmp.is_null() {
        let _ = unsafe { Box::from_raw(bmp) };
    }
}
pub fn sift_rs_f2_par_img_push(relid: u32, subid: u32, ptr: *mut u8) {
    F2_PAR_IMAGES.with(|q| q.borrow_mut().push(relid, subid, ptr as usize));
}
pub fn sift_rs_f2_par_img_take(relid: u32) -> *mut c_void {
    (F2_PAR_IMAGES.with(|q| {
        q.borrow_mut()
            .take_rel(relid)
            .map_or(ptr::null_mut(), |p| p as *mut u8)
    }))
    .cast()
}
pub fn sift_rs_f2_par_img_clear() {
    F2_PAR_IMAGES.with(|q| q.borrow_mut().clear());
}
pub unsafe fn sift_rs_f2_par_img_subxact(
    is_commit: bool,
    subid: u32,
    parent: u32,
    free_cb: Option<unsafe fn(*mut c_void)>,
) {
    let aborted = F2_PAR_IMAGES.with(|q| q.borrow_mut().on_subxact(is_commit, subid, parent));
    if let Some(cb) = free_cb {
        for p in aborted {
            unsafe { cb((p as *mut u8).cast()) };
        }
    }
}
pub unsafe fn sift_rs_f2_tags_has_wide(tags: *const u8, nrows: u16) -> bool {
    if tags.is_null() {
        return false;
    }
    tags_has_wide_blob(unsafe { opt_slice(tags, usize::from(nrows)) })
}
pub unsafe fn sift_rs_f2_sel_popcount(sel: *const u64, nrows: u16) -> u16 {
    if sel.is_null() {
        return 0;
    }
    let nw = usize::from(nrows).div_ceil(64);
    sel_popcount(unsafe { opt_slice(sel, nw) }, nrows)
}
pub fn sift_rs_f2_path_ready_has(store: *const crate::types::CSiftF2Store, gen_id: u64) -> bool {
    F2_PATH_READY.with(|r| r.borrow().contains(store as usize, gen_id))
}
pub fn sift_rs_f2_path_ready_put(store: *const crate::types::CSiftF2Store, gen_id: u64) {
    F2_PATH_READY.with(|r| r.borrow_mut().insert(store as usize, gen_id));
}
pub extern "C" fn sift_rs_f2_path_ready_drop(store: *mut c_void) {
    F2_PATH_READY.with(|r| r.borrow_mut().drop_store(store as usize));
}
