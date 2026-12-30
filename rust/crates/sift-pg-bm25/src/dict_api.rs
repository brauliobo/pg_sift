use crate::SiftTermInfo;
use crate::c::sift_host_limit_get;
use crate::consts::{SIFT_FST_MAGIC, SIFT_FST_VERSION};
pub(super) use crate::consts::{SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SQ_FUZZY, SQ_REGEX};
use crate::dict_driver::{
    RsDictIter, RsDictReader, RsDictWriter, RsTermMatcher, sift_rs_di_drop, sift_rs_dr_drop,
    sift_rs_dw_add, sift_rs_dw_drop, sift_rs_dw_finish, sift_rs_dw_new, sift_rs_dw_nterms,
    sift_rs_tm_drop,
};
use crate::fst_api::{
    CSiftFstBuilder, CSiftFstHeader, fst_builder_add, fst_flush_chunk, sift_fst_builder_abort,
    sift_fst_builder_bytes,
};
use crate::host::{
    alloc_typed, check_interrupts_err, pg_mcxt_current, pg_pfree, pg_spool_close, raise_sift_err,
    spool_pool, spool_shared, spool_write,
};
use crate::seg_abi::{
    CSiftSegHeaderData, CSiftStreamReader, seg_sr_read, seg_sr_unlock, seg_sw_tell,
    seg_sw_write_spool,
};
use crate::{SiftFst, SiftQNode};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_bm25::dict::driver::{DictReadHost, DictWriteHost};
use sift_host::SiftError;
const SIFT_DICT_BLOCK_MAX_BYTES: i64 = 65535;
pub type SiftDictVisitFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *const SiftTermInfo) -> bool>;
pub type SiftDictSkipFn = Option<
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *const c_char, *mut c_int) -> bool,
>;
pub type SiftDictSampleFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u64, u64)>;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDictWriter {
    pub sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    pub fmt64: bool,
    pub fst: *mut CSiftFstBuilder,
    pub fst_spool: *mut c_void,
    pub fst_estimate: u64,
    pub pool: *mut c_void,
    pub spool: *mut c_void,
    pub idx: *mut c_void,
    pub rs: *mut RsDictWriter,
    pub drop_handle: *mut c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDict {
    pub sr: *mut CSiftStreamReader,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub fst: *mut SiftFst,
    pub rs: *mut RsDictReader,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDictIter {
    pub d: *mut CSiftDict,
    pub rs: *mut RsDictIter,
    pub drop_handle: *mut c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTermMatcher {
    pub leaf: *const SiftQNode,
    pub rs: *mut RsTermMatcher,
}
use crate::dispatch::io::pg_dict_max;
pub(super) use crate::dispatch::stats::pg_dict_stat;
pub(super) use crate::dispatch::{
    rs_drop_handle_now, rs_register_drop_handle, sift_bm25_host_dict_sample_try,
    sift_bm25_host_dict_skip_try, sift_bm25_host_dict_visit_try, sift_bm25_host_matcher_raw_pfx,
};
unsafe extern "C" fn dw_drop_void(p: *mut c_void) {
    unsafe { sift_rs_dw_drop(p.cast::<RsDictWriter>()) };
}
pub(super) unsafe extern "C" fn dr_drop_void(p: *mut c_void) {
    unsafe { sift_rs_dr_drop(p.cast::<RsDictReader>()) };
}
pub(super) unsafe extern "C" fn di_drop_void(p: *mut c_void) {
    unsafe { sift_rs_di_drop(p.cast::<RsDictIter>()) };
}
pub(super) unsafe extern "C" fn tm_drop_void(p: *mut c_void) {
    unsafe { sift_rs_tm_drop(p.cast::<RsTermMatcher>()) };
}
impl DictWriteHost for CSiftDictWriter {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        unsafe { spool_write(self.spool, bytes.as_ptr().cast(), bytes.len()) }
    }

    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        unsafe { spool_write(self.idx, bytes.as_ptr().cast(), bytes.len()) }
    }

    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError> {
        if self.fst.is_null() {
            return Ok(());
        }
        unsafe {
            fst_builder_add(
                self.fst,
                term.as_ptr().cast::<c_char>(),
                term.len() as i32,
                block_id,
            )
        }
    }
}

pub(super) struct StreamDictHost(pub(super) *mut CSiftStreamReader);

impl DictReadHost for StreamDictHost {
    fn read_stream(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        // SAFETY: `self.0` is an open stream reader and `dst` is writable.
        unsafe { seg_sr_read(self.0, off, dst.len(), dst.as_mut_ptr().cast()) }
    }

    fn unlock_stream(&mut self) {
        // SAFETY: `self.0` is an open stream reader.
        unsafe { seg_sr_unlock(self.0) };
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }

    fn on_probe(&mut self) {
        pg_dict_stat(0, 1);
    }

    fn on_scan_block(&mut self) {
        pg_dict_stat(1, 1);
    }

    fn on_fst_bytes(&mut self, n: u64) {
        pg_dict_stat(2, n);
    }
}
#[inline]
fn dict_block_bytes_limit() -> u32 {
    unsafe { sift_host_limit_get(c"dict_block_bytes".as_ptr(), SIFT_DICT_BLOCK_MAX_BYTES) as u32 }
}
unsafe fn alloc_dict_spool(
    pool: *mut c_void,
    arena: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        if !arena.is_null() {
            spool_shared(arena)
        } else {
            spool_pool(pool.cast())
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dict_writer_begin(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    packed: bool,
    pos2: bool,
    fmt64: bool,
    pool: *mut c_void,
    arena: *mut c_void,
) -> Result<*mut CSiftDictWriter, SiftError> {
    unsafe {
        let w_ptr = alloc_typed::<CSiftDictWriter>(pg_mcxt_current(), 1, true, false)?;
        let w = &mut *w_ptr;
        w.sw = sw;
        w.fmt64 = fmt64;
        w.pool = pool;
        if fmt64 {
            let fsp = alloc_dict_spool(pool, arena)?;
            let fb_ptr = match alloc_typed::<CSiftFstBuilder>(pg_mcxt_current(), 1, true, false) {
                Ok(p) => p,
                Err(e) => {
                    pg_spool_close(fsp);
                    return Err(e);
                }
            };
            let fb = &mut *fb_ptr;
            fb.rs = crate::fst::sift_rs_fst_builder_new();
            fb.spool = fsp;
            w.fst = fb_ptr;
        }
        w.spool = alloc_dict_spool(pool, arena)?;
        w.idx = alloc_dict_spool(pool, arena)?;
        w.rs = sift_rs_dw_new(packed, pos2, fmt64, seg_sw_tell(sw));
        w.drop_handle = rs_register_drop_handle(pg_mcxt_current(), w.rs.cast(), dw_drop_void);
        Ok(w_ptr)
    }
}
pub(crate) unsafe fn dict_add(
    w: *mut CSiftDictWriter,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        let rs = w.rs;
        let fmt64 = w.fmt64;
        sift_rs_dw_add(
            &mut *rs,
            w,
            term,
            len,
            info,
            pg_dict_max(fmt64),
            dict_block_bytes_limit(),
        )
    }
}
pub(crate) unsafe fn sift_dict_writer_external_fst(w: *mut CSiftDictWriter) {
    unsafe {
        let w = &mut *w;
        if w.fst.is_null() || sift_rs_dw_nterms(&*w.rs) != 0 {
            raise_sift_err(SiftError::invariant(
                "sift: external FST after dictionary entries",
            ));
        }
        sift_fst_builder_abort(w.fst);
        w.fst = ptr::null_mut();
    }
}
pub(crate) unsafe fn sift_dict_writer_adopt_fst(
    w: *mut CSiftDictWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
    estimate: u64,
) {
    unsafe {
        let w = &mut *w;
        w.fst_spool = sp.cast();
        w.fst_estimate = estimate;
    }
}
pub(crate) unsafe fn dict_writer_finish(
    w: *mut CSiftDictWriter,
    hdr: *mut CSiftSegHeaderData,
) -> Result<u32, SiftError> {
    let (mut nterms, mut nslots, mut dict_len, mut idx_len, mut root_ptr, mut root_n) =
        (0u64, 0u32, 0u64, 0u64, ptr::null(), 0u32);
    unsafe {
        let w = &mut *w;
        let hdr = &mut *hdr;
        let rs = w.rs;
        sift_rs_dw_finish(
            &mut *rs,
            w,
            dict_block_bytes_limit(),
            &mut nterms,
            &mut nslots,
            &mut dict_len,
            &mut idx_len,
            &mut root_ptr,
            &mut root_n,
        )?;
        hdr.nterms = nterms;
        let sw = w.sw;
        let mut write_spool = |sec: usize,
                               len: u64,
                               sp: *mut sift_abi::handles::SiftAggSpec|
         -> Result<(), SiftError> {
            hdr.sections[sec].off = seg_sw_tell(sw);
            hdr.sections[sec].len = len;
            seg_sw_write_spool(sw, sp)
        };
        write_spool(SIFT_SEC_DICT, dict_len, w.spool.cast())?;
        write_spool(SIFT_SEC_DICTIDX, idx_len, w.idx.cast())?;
        hdr.dictroot_off = seg_sw_tell(sw);
        hdr.dictroot_n = root_n;
        if root_n > 0 {
            crate::dispatch::io::seg_sw_write(
                sw,
                root_ptr.cast(),
                (root_n as usize) * core::mem::size_of::<u64>(),
            )?;
        }
        if w.fmt64 {
            let empty = CSiftFstHeader {
                magic: SIFT_FST_MAGIC,
                version: SIFT_FST_VERSION,
                fst_bytes: 0,
            };
            if !w.fst_spool.is_null() && w.fst_estimate <= dict_len {
                let fhdr = CSiftFstHeader {
                    magic: SIFT_FST_MAGIC,
                    version: SIFT_FST_VERSION,
                    fst_bytes: sift_pg_core::sys::runtime::spool::sift_spool_len(
                        w.fst_spool.cast(),
                    ),
                };
                crate::dispatch::io::seg_sw_write(
                    sw,
                    (&raw const fhdr).cast(),
                    core::mem::size_of::<CSiftFstHeader>(),
                )?;
                seg_sw_write_spool(sw, w.fst_spool.cast())?;
                w.fst_spool = ptr::null_mut();
            } else if !w.fst.is_null() && sift_fst_builder_bytes(&*w.fst) <= dict_len {
                let fb_ptr = w.fst;
                w.fst = ptr::null_mut();
                let fb = &mut *fb_ptr;
                crate::fst::sift_rs_fst_builder_seal(fb.rs);
                let flush_res = fst_flush_chunk(fb_ptr);
                let payload_len = crate::fst::sift_rs_fst_builder_written(fb.rs);
                let res = flush_res.and_then(|()| {
                    let fhdr = CSiftFstHeader {
                        magic: SIFT_FST_MAGIC,
                        version: SIFT_FST_VERSION,
                        fst_bytes: payload_len,
                    };
                    crate::dispatch::io::seg_sw_write(
                        sw,
                        (&raw const fhdr).cast(),
                        core::mem::size_of::<CSiftFstHeader>(),
                    )?;
                    seg_sw_write_spool(sw, fb.spool.cast())
                });
                crate::fst::sift_rs_fst_builder_drop(fb.rs);
                pg_pfree(fb_ptr);
                res?;
            } else {
                crate::dispatch::io::seg_sw_write(
                    sw,
                    (&raw const empty).cast(),
                    core::mem::size_of::<CSiftFstHeader>(),
                )?;
            }
            if !w.fst.is_null() {
                sift_fst_builder_abort(w.fst);
                w.fst = ptr::null_mut();
            }
            if !w.fst_spool.is_null() {
                pg_spool_close(w.fst_spool);
                w.fst_spool = ptr::null_mut();
            }
        }
        rs_drop_handle_now(w.drop_handle);
    }
    Ok(nslots)
}
