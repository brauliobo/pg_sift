use crate::SiftTermInfo;
use crate::c::sift_host_limit_get;
use crate::consts::{SIFT_FST_MAGIC, SIFT_FST_VERSION};
use crate::consts::{SIFT_SEC_DICT, SIFT_SEC_DICTIDX};
use crate::dict_driver::{RsDictWriter, sift_rs_dw_add, sift_rs_dw_finish, sift_rs_dw_new, sift_rs_dw_nterms};
use crate::fst_api::{
    CSiftFstBuilder, CSiftFstHeader, fst_builder_add, fst_flush_chunk, sift_fst_builder_abort, sift_fst_builder_bytes,
};
use crate::host::{alloc_typed, pg_mcxt_current, pg_pfree, raise_sift_err};
use crate::record::bytes_of;
use crate::runs::RunSpool;
use crate::seg_abi::CSiftSpoolPool;
use crate::seg_abi::{CSiftSegHeaderData, seg_sw_tell};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::ptr::NonNull;
use sift_abi::handles::SiftSpoolArena;
use sift_bm25::dict::driver::DictWriteHost;
use sift_host::SiftError;
const SIFT_DICT_BLOCK_MAX_BYTES: i64 = 65535;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDictWriter {
    pub sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    pub fmt64: bool,
    pub fst: *mut CSiftFstBuilder,
    pub fst_spool: Option<crate::runs::RunSpool>,
    pub fst_estimate: u64,
    pub spool: Option<RunSpool>,
    pub idx: Option<RunSpool>,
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
        opened(&self.spool)?.write(bytes)
    }

    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        opened(&self.idx)?.write(bytes)
    }

    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError> {
        if self.fst.is_null() {
            return Ok(());
        }
        unsafe { fst_builder_add(self.fst, term.as_ptr().cast::<c_char>(), term.len() as i32, block_id) }
    }
}

#[inline]
pub(crate) fn dict_block_bytes_limit() -> u32 {
    unsafe { sift_host_limit_get(c"dict_block_bytes".as_ptr(), SIFT_DICT_BLOCK_MAX_BYTES) as u32 }
}
unsafe fn alloc_dict_spool(
    pool: &mut CSiftSpoolPool,
    arena: Option<NonNull<SiftSpoolArena>>,
) -> Result<RunSpool, SiftError> {
    unsafe {
        match arena {
            Some(arena) => RunSpool::in_arena(arena),
            None => RunSpool::pooled(pool),
        }
    }
}
fn opened_fst(fb: &mut CSiftFstBuilder) -> Result<RunSpool, SiftError> {
    fb.spool.take().ok_or_else(|| SiftError::invariant("sift: dictionary spool is closed"))
}
fn opened(spool: &Option<RunSpool>) -> Result<&RunSpool, SiftError> {
    spool.as_ref().ok_or_else(|| SiftError::invariant("sift: dictionary spool is closed"))
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dict_writer_begin(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    packed: bool,
    pos2: bool,
    fmt64: bool,
    pool: &mut CSiftSpoolPool,
    arena: Option<NonNull<SiftSpoolArena>>,
) -> Result<*mut CSiftDictWriter, SiftError> {
    unsafe {
        let w_ptr = alloc_typed::<CSiftDictWriter>(None, 1, true, false)?;
        let w = &mut *w_ptr;
        w.sw = sw;
        w.fmt64 = fmt64;
        if fmt64 {
            let fsp = alloc_dict_spool(pool, arena)?;
            let fb_ptr = alloc_typed::<CSiftFstBuilder>(None, 1, true, false)?;
            fb_ptr.write(CSiftFstBuilder { spool: Some(fsp), ..CSiftFstBuilder::new() });
            w.fst = fb_ptr;
        }
        w.spool = Some(alloc_dict_spool(pool, arena)?);
        w.idx = Some(alloc_dict_spool(pool, arena)?);
        w.rs = sift_rs_dw_new(packed, pos2, fmt64, seg_sw_tell(&*sw));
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
pub(crate) unsafe fn sift_dict_writer_external_fst(w: &mut CSiftDictWriter) {
    unsafe {
        let w = &mut *w;
        if w.fst.is_null() || sift_rs_dw_nterms(&*w.rs) != 0 {
            raise_sift_err(SiftError::invariant("sift: external FST after dictionary entries"));
        }
        sift_fst_builder_abort(w.fst);
        w.fst = ptr::null_mut();
    }
}
pub(crate) unsafe fn dict_writer_finish(
    w: &mut CSiftDictWriter,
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
        for (sec, len, spool) in [(SIFT_SEC_DICT, dict_len, &mut w.spool), (SIFT_SEC_DICTIDX, idx_len, &mut w.idx)] {
            hdr.sections[sec].off = seg_sw_tell(&*sw);
            hdr.sections[sec].len = len;
            let spool = spool.take().ok_or_else(|| SiftError::invariant("sift: dictionary spool is closed"))?;
            spool.drain_into(&mut *sw)?;
        }
        hdr.dictroot_off = seg_sw_tell(&*sw);
        hdr.dictroot_n = root_n;
        if root_n > 0 {
            crate::dispatch::io::seg_sw_write(
                &mut *sw,
                crate::guard::opt_slice(root_ptr.cast(), (root_n as usize) * core::mem::size_of::<u64>()),
            )?;
        }
        if w.fmt64 {
            let empty = CSiftFstHeader { magic: SIFT_FST_MAGIC, version: SIFT_FST_VERSION, fst_bytes: 0 };
            if let Some(spool) = w.fst_spool.take().filter(|_| w.fst_estimate <= dict_len) {
                let fhdr = CSiftFstHeader { magic: SIFT_FST_MAGIC, version: SIFT_FST_VERSION, fst_bytes: spool.len() };
                crate::dispatch::io::seg_sw_write(&mut *sw, bytes_of(&fhdr))?;
                spool.drain_into(&mut *sw)?;
            } else if !w.fst.is_null() && sift_fst_builder_bytes(&*w.fst) <= dict_len {
                let fb_ptr = w.fst;
                w.fst = ptr::null_mut();
                let fb = &mut *fb_ptr;
                crate::fst::sift_rs_fst_builder_seal(fb.rs.as_mut());
                let flush_res = fst_flush_chunk(fb_ptr);
                let payload_len = crate::fst::sift_rs_fst_builder_written(fb.rs.as_ref());
                let res = flush_res.and_then(|()| {
                    let fhdr =
                        CSiftFstHeader { magic: SIFT_FST_MAGIC, version: SIFT_FST_VERSION, fst_bytes: payload_len };
                    crate::dispatch::io::seg_sw_write(&mut *sw, bytes_of(&fhdr))?;
                    opened_fst(fb)?.drain_into(&mut *sw)
                });
                rs_drop_handle_now(fb.drop_handle);
                pg_pfree(fb_ptr);
                res?;
            } else {
                crate::dispatch::io::seg_sw_write(&mut *sw, bytes_of(&empty))?;
            }
            if !w.fst.is_null() {
                sift_fst_builder_abort(w.fst);
                w.fst = ptr::null_mut();
            }
        }
        rs_drop_handle_now(w.drop_handle);
    }
    Ok(nslots)
}
