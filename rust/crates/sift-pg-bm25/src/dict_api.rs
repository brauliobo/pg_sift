use crate::SiftTermInfo;
use crate::c::sift_host_limit_get;
use crate::consts::{SIFT_FST_MAGIC, SIFT_FST_VERSION};
use crate::consts::{SIFT_SEC_DICT, SIFT_SEC_DICTIDX};
use crate::dict_driver::{RsDictWriter, sift_rs_dw_add, sift_rs_dw_finish, sift_rs_dw_new, sift_rs_dw_nterms};
use crate::fst_api::{
    CSiftFstBuilder, CSiftFstHeader, fst_builder_add, fst_flush_chunk, sift_fst_builder_abort, sift_fst_builder_bytes,
};
use crate::host::{
    alloc_typed, pg_mcxt_current, pg_pfree, pg_spool_close, raise_sift_err, spool_pool, spool_shared, spool_write,
};
use crate::seg_abi::{CSiftSegHeaderData, seg_sw_tell, seg_sw_write_spool};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_bm25::dict::driver::DictWriteHost;
use sift_host::SiftError;
const SIFT_DICT_BLOCK_MAX_BYTES: i64 = 65535;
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
use crate::dispatch::io::pg_dict_max;
use crate::dispatch::{rs_drop_handle_now, rs_register_drop_handle};
pub(crate) unsafe extern "C" fn drop_box_void<T>(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<T>()) };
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
        unsafe { fst_builder_add(self.fst, term.as_ptr().cast::<c_char>(), term.len() as i32, block_id) }
    }
}

#[inline]
fn dict_block_bytes_limit() -> u32 {
    unsafe { sift_host_limit_get(c"dict_block_bytes".as_ptr(), SIFT_DICT_BLOCK_MAX_BYTES) as u32 }
}
unsafe fn alloc_dict_spool(pool: *mut c_void, arena: *mut c_void) -> Result<*mut c_void, SiftError> {
    unsafe { if !arena.is_null() { spool_shared(arena) } else { spool_pool(pool.cast()) } }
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
            fb_ptr.write(CSiftFstBuilder { spool: fsp.cast(), ..CSiftFstBuilder::new() });
            w.fst = fb_ptr;
        }
        w.spool = alloc_dict_spool(pool, arena)?;
        w.idx = alloc_dict_spool(pool, arena)?;
        w.rs = sift_rs_dw_new(packed, pos2, fmt64, seg_sw_tell(sw));
        w.drop_handle = rs_register_drop_handle(pg_mcxt_current(), w.rs.cast(), drop_box_void::<RsDictWriter>);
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
        sift_rs_dw_add(&mut *rs, w, term, len, info, pg_dict_max(fmt64), dict_block_bytes_limit())
    }
}
pub(crate) unsafe fn sift_dict_writer_external_fst(w: *mut CSiftDictWriter) {
    unsafe {
        let w = &mut *w;
        if w.fst.is_null() || sift_rs_dw_nterms(&*w.rs) != 0 {
            raise_sift_err(SiftError::invariant("sift: external FST after dictionary entries"));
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
        let mut write_spool =
            |sec: usize, len: u64, sp: *mut sift_abi::handles::SiftAggSpec| -> Result<(), SiftError> {
                hdr.sections[sec].off = seg_sw_tell(sw);
                hdr.sections[sec].len = len;
                seg_sw_write_spool(sw, sp)
            };
        write_spool(SIFT_SEC_DICT, dict_len, w.spool.cast())?;
        write_spool(SIFT_SEC_DICTIDX, idx_len, w.idx.cast())?;
        hdr.dictroot_off = seg_sw_tell(sw);
        hdr.dictroot_n = root_n;
        if root_n > 0 {
            crate::dispatch::io::seg_sw_write(sw, root_ptr.cast(), (root_n as usize) * core::mem::size_of::<u64>())?;
        }
        if w.fmt64 {
            let empty = CSiftFstHeader { magic: SIFT_FST_MAGIC, version: SIFT_FST_VERSION, fst_bytes: 0 };
            if !w.fst_spool.is_null() && w.fst_estimate <= dict_len {
                let fhdr = CSiftFstHeader {
                    magic: SIFT_FST_MAGIC,
                    version: SIFT_FST_VERSION,
                    fst_bytes: sift_pg_core::sys::runtime::spool::sift_spool_len(w.fst_spool.cast()),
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
                    let fhdr =
                        CSiftFstHeader { magic: SIFT_FST_MAGIC, version: SIFT_FST_VERSION, fst_bytes: payload_len };
                    crate::dispatch::io::seg_sw_write(
                        sw,
                        (&raw const fhdr).cast(),
                        core::mem::size_of::<CSiftFstHeader>(),
                    )?;
                    seg_sw_write_spool(sw, fb.spool.cast())
                });
                rs_drop_handle_now(fb.drop_handle);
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
