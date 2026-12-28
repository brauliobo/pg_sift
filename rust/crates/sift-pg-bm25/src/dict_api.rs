use crate::SiftTermInfo;
use crate::c::sift_host_limit_get;
use crate::consts::{SIFT_FST_MAGIC, SIFT_FST_VERSION};
pub(super) use crate::consts::{SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SQ_FUZZY, SQ_REGEX};
use crate::dict_driver::{
    RsDictIter, RsDictReader, RsDictWriter, RsTermMatcher, SiftDictReadOps, SiftDictWriteOps,
    SiftRsDwAddArgs, SiftRsDwFinishArgs, sift_rs_di_drop, sift_rs_dr_drop, sift_rs_dw_add,
    sift_rs_dw_drop, sift_rs_dw_finish, sift_rs_dw_new, sift_rs_dw_nterms, sift_rs_tm_drop,
};
use crate::fst_api::{
    CSiftFstBuilder, CSiftFstHeader, fst_builder_add_status, sift_fst_builder_abort,
    sift_fst_builder_bytes,
};
use crate::host::{
    host_alloc_typed, pg_alloc, pg_check_interrupts, pg_mcxt_current, pg_pfree, pg_spool_close,
    pg_spool_write, set_err,
};
use crate::query_api::check_r3;
use crate::seg_abi::{
    CSiftSegHeaderData, CSiftStreamReader, seg_spool_pool, seg_spool_shared, seg_sr_read,
    seg_sr_unlock, seg_sw_tell, seg_sw_write_spool,
};
use crate::{SiftFst, SiftQNode};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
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
    SiftBm25HostDictSkipTryArgs, SiftBm25HostMatcherRawPfxArgs, rs_drop_handle_now,
    rs_register_drop_handle, sift_bm25_host_dict_sample_try, sift_bm25_host_dict_skip_try,
    sift_bm25_host_dict_visit_try, sift_bm25_host_matcher_raw_pfx,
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
unsafe extern "C" fn dw_write_dict_cb(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_spool_write((*ctx.cast::<CSiftDictWriter>()).spool, data.cast(), len, eb) }
}
unsafe extern "C" fn dw_write_idx_cb(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_spool_write((*ctx.cast::<CSiftDictWriter>()).idx, data.cast(), len, eb) }
}
unsafe extern "C" fn dw_fst_add_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    blk: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let w = ctx.cast::<CSiftDictWriter>();
    unsafe {
        if (*w).fst.is_null() {
            return SiftStatus::Ok;
        }
        fst_builder_add_status((*w).fst, term, len, blk, &mut *eb)
    }
}
static DW_OPS: SiftDictWriteOps = SiftDictWriteOps {
    write_dict: Some(dw_write_dict_cb),
    write_idx: Some(dw_write_idx_cb),
    fst_add: Some(dw_fst_add_cb),
};
unsafe extern "C" fn dr_read_cb(
    ctx: *mut c_void,
    off: u64,
    dst: *mut u8,
    len: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { seg_sr_read(ctx.cast::<CSiftStreamReader>(), off, len, dst.cast(), eb) }
}
unsafe extern "C" fn dr_unlock_cb(ctx: *mut c_void) {
    unsafe { seg_sr_unlock(ctx.cast::<CSiftStreamReader>()) };
}
unsafe extern "C" fn dr_on_probe_cb() {
    pg_dict_stat(0, 1);
}
unsafe extern "C" fn dr_on_scan_block_cb() {
    pg_dict_stat(1, 1);
}
unsafe extern "C" fn dr_on_fst_bytes_cb(n: u64) {
    pg_dict_stat(2, n);
}
pub(super) static DR_OPS: SiftDictReadOps = SiftDictReadOps {
    read_stream: Some(dr_read_cb),
    unlock_stream: Some(dr_unlock_cb),
    check_interrupts: Some(pg_check_interrupts),
    on_probe: Some(dr_on_probe_cb),
    on_scan_block: Some(dr_on_scan_block_cb),
    on_fst_bytes: Some(dr_on_fst_bytes_cb),
};
#[inline]
fn dict_block_bytes_limit() -> u32 {
    unsafe { sift_host_limit_get(c"dict_block_bytes".as_ptr(), SIFT_DICT_BLOCK_MAX_BYTES) as u32 }
}
unsafe fn alloc_dict_spool(
    pool: *mut c_void,
    arena: *mut c_void,
    out: *mut *mut c_void,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !arena.is_null() {
            seg_spool_shared(arena, out, eb)
        } else {
            seg_spool_pool(pool.cast(), out, eb)
        }
    }
}
pub(crate) struct DictWriterBeginStatusArgs<'a0, 'a1> {
    pub(crate) sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    pub(crate) packed: bool,
    pub(crate) pos2: bool,
    pub(crate) fmt64: bool,
    pub(crate) pool: *mut c_void,
    pub(crate) arena: *mut c_void,
    pub(crate) out: &'a0 mut *mut CSiftDictWriter,
    pub(crate) eb: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn dict_writer_begin_status(
    DictWriterBeginStatusArgs {
        sw,
        packed,
        pos2,
        fmt64,
        pool,
        arena,
        out,
        eb,
    }: DictWriterBeginStatusArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let w = match host_alloc_typed::<CSiftDictWriter>(pg_mcxt_current(), 1, true, false, eb) {
            Ok(p) => p,
            Err(st) => return st,
        };
        (*w).sw = sw;
        (*w).fmt64 = fmt64;
        (*w).pool = pool;
        if fmt64 {
            let mut fsp = ptr::null_mut();
            crate::try_status!(alloc_dict_spool(pool, arena, &mut fsp, eb));
            let mut fraw = ptr::null_mut();
            let ast = pg_alloc(
                pg_mcxt_current(),
                core::mem::size_of::<CSiftFstBuilder>(),
                true,
                false,
                &mut fraw,
                eb,
            );
            if ast != SiftStatus::Ok {
                pg_spool_close(fsp);
                return ast;
            }
            let fb = fraw.cast::<CSiftFstBuilder>();
            (*fb).rs = crate::fst::sift_rs_fst_builder_new();
            (*fb).spool = fsp;
            (*w).fst = fb;
        }
        crate::try_status!(alloc_dict_spool(pool, arena, &mut (*w).spool, eb));
        crate::try_status!(alloc_dict_spool(pool, arena, &mut (*w).idx, eb));
        (*w).rs = sift_rs_dw_new(packed, pos2, fmt64, seg_sw_tell(sw));
        (*w).drop_handle = rs_register_drop_handle(pg_mcxt_current(), (*w).rs.cast(), dw_drop_void);
        *out = w;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn dict_add_status(
    w: *mut CSiftDictWriter,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            sift_rs_dw_add(SiftRsDwAddArgs {
                w: (*w).rs,
                ctx: w.cast(),
                ops: &DW_OPS,
                term,
                len,
                info,
                dict_max: pg_dict_max((*w).fmt64),
                max_block_bytes: dict_block_bytes_limit(),
            })
        })
    }
}
pub(crate) unsafe fn sift_dict_writer_external_fst(w: *mut CSiftDictWriter) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = if (*w).fst.is_null() || sift_rs_dw_nterms(&*(*w).rs) != 0 {
            set_err(
                &mut eb,
                SiftStatus::ErrInvariant,
                "sift: external FST after dictionary entries",
            )
        } else {
            sift_fst_builder_abort((*w).fst);
            (*w).fst = ptr::null_mut();
            SiftStatus::Ok
        };
        check_r3(st, &eb);
    }
}
pub(crate) unsafe fn sift_dict_writer_adopt_fst(
    w: *mut CSiftDictWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
    estimate: u64,
) {
    unsafe {
        (*w).fst_spool = sp.cast();
        (*w).fst_estimate = estimate;
    }
}
pub(crate) unsafe fn dict_writer_finish_status(
    w: *mut CSiftDictWriter,
    hdr: *mut CSiftSegHeaderData,
    nslots: &mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut nterms: u64 = 0;
    let mut dict_len: u64 = 0;
    let mut idx_len: u64 = 0;
    let mut root_ptr = ptr::null();
    let mut root_n: u32 = 0;
    unsafe {
        crate::try_status!(crate::guard::run_ffi(eb, || sift_rs_dw_finish(
            SiftRsDwFinishArgs {
                w: (*w).rs,
                ctx: w.cast(),
                ops: &DW_OPS,
                max_block_bytes: dict_block_bytes_limit(),
                nterms_out: &mut nterms,
                nslots_out: nslots,
                dict_len_out: &mut dict_len,
                idx_len_out: &mut idx_len,
                root_ptr_out: &mut root_ptr,
                root_n_out: &mut root_n
            }
        )));
        (*hdr).nterms = nterms;
        (*hdr).sections[SIFT_SEC_DICT].off = seg_sw_tell((*w).sw);
        (*hdr).sections[SIFT_SEC_DICT].len = dict_len;
        crate::try_status!(seg_sw_write_spool((*w).sw, (*w).spool.cast(), eb));
        (*hdr).sections[SIFT_SEC_DICTIDX].off = seg_sw_tell((*w).sw);
        (*hdr).sections[SIFT_SEC_DICTIDX].len = idx_len;
        crate::try_status!(seg_sw_write_spool((*w).sw, (*w).idx.cast(), eb));
        (*hdr).dictroot_off = seg_sw_tell((*w).sw);
        (*hdr).dictroot_n = root_n;
        if root_n > 0 {
            crate::try_status!(crate::dispatch::io::seg_sw_write(
                (*w).sw,
                root_ptr.cast::<u8>().cast(),
                (root_n as usize) * core::mem::size_of::<u64>(),
                eb
            ));
        }
        if (*w).fmt64 {
            let empty = CSiftFstHeader {
                magic: SIFT_FST_MAGIC,
                version: SIFT_FST_VERSION,
                fst_bytes: 0,
            };
            if !(*w).fst_spool.is_null() && (*w).fst_estimate <= dict_len {
                let fhdr = CSiftFstHeader {
                    magic: SIFT_FST_MAGIC,
                    version: SIFT_FST_VERSION,
                    fst_bytes: sift_pg_core::sys::runtime::spool::sift_spool_len(
                        (*w).fst_spool.cast(),
                    ),
                };
                crate::try_status!(crate::dispatch::io::seg_sw_write(
                    (*w).sw,
                    ((&raw const fhdr).cast::<u8>()).cast(),
                    core::mem::size_of::<CSiftFstHeader>(),
                    eb
                ));
                crate::try_status!(seg_sw_write_spool((*w).sw, (*w).fst_spool.cast(), eb));
                (*w).fst_spool = ptr::null_mut();
            } else if !(*w).fst.is_null() && sift_fst_builder_bytes(&*(*w).fst) <= dict_len {
                let fb = (*w).fst;
                (*w).fst = ptr::null_mut();
                crate::fst::sift_rs_fst_builder_seal((*fb).rs);
                let st4 = crate::fst_api::fst_flush_chunk_status(fb, eb);
                let payload_len = crate::fst::sift_rs_fst_builder_written((*fb).rs);
                if st4 != SiftStatus::Ok {
                    crate::fst::sift_rs_fst_builder_drop((*fb).rs);
                    pg_pfree(fb);
                    return st4;
                }
                let fhdr = CSiftFstHeader {
                    magic: SIFT_FST_MAGIC,
                    version: SIFT_FST_VERSION,
                    fst_bytes: payload_len,
                };
                let st5 = crate::dispatch::io::seg_sw_write(
                    (*w).sw,
                    ((&raw const fhdr).cast::<u8>()).cast(),
                    core::mem::size_of::<CSiftFstHeader>(),
                    eb,
                );
                let st6 = if st5 == SiftStatus::Ok {
                    seg_sw_write_spool((*w).sw, (*fb).spool.cast(), eb)
                } else {
                    st5
                };
                crate::fst::sift_rs_fst_builder_drop((*fb).rs);
                pg_pfree(fb);
                sift_pg_base::try_status!(st6);
            } else {
                crate::try_status!(crate::dispatch::io::seg_sw_write(
                    (*w).sw,
                    ((&raw const empty).cast::<u8>()).cast(),
                    core::mem::size_of::<CSiftFstHeader>(),
                    eb
                ));
            }
            if !(*w).fst.is_null() {
                sift_fst_builder_abort((*w).fst);
                (*w).fst = ptr::null_mut();
            }
            if !(*w).fst_spool.is_null() {
                pg_spool_close((*w).fst_spool);
                (*w).fst_spool = ptr::null_mut();
            }
        }
        rs_drop_handle_now((*w).drop_handle);
    }
    SiftStatus::Ok
}
