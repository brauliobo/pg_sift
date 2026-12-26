//! Rust-side dispatcher for Format 2 index scan ops, replacing ~46 C cases in
//! `src/host_pg/f2_scan_pg.c` with direct Rust/C calls inside `pg_try`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BUFFER;
use sift_host::SiftError;

use crate::f2_storage::store::op_dispatch::{pdel_has, pred_nleaves};
use crate::f2_storage::store::op_dispatch_scan::skip_kind_is_bloom;
pub(super) use crate::f2_storage::store::types::{
    CSiftGranuleView, pg_alloc0, pg_free, scan_mask_empty, scan_mask_intersect,
};
pub(super) use crate::f2_storage::store::types_scan::{CSiftDictPredCache, CSiftPartDict};
pub(super) use crate::f2d_storage_ffi::abi::{CColDef, CGranuleDesc};
pub(super) use crate::f2d_storage_ffi::abi_structs::{CSiftF2Rel, CSiftRowBuf};
pub(super) use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{part_l0_head, pg_try};

pub(super) use super::types::{
    CScanOp, CScanPgInfo, CSiftF2Spans, FLG_TIDS_UNNEEDED, SIFT_COLS_STR, pg_op_c,
    sift_scan_pg_misc_cb_c, sift_scan_pg_set,
};

pub(super) const SIFT_DICT_KIND_STR: c_int = 0;
pub(super) use crate::f2::storage::abi::consts::SIFT_DICT_KIND_FSST;
pub(super) const PG_INVALID_BLOCK: u32 = u32::MAX;
pub(super) const PART_READ_PAGE_SIZE: usize = 8208;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CItemPointer {
    pub bi_hi: u16,
    pub bi_lo: u16,
    pub ip_posid: u16,
}

unsafe extern "C" {

    pub(super) fn sift_cfstr_memo_open(cx: *mut c_void);

    pub(super) fn sift_f2_filter_chunks(
        rel: *mut c_void,
        s: *mut c_void,
        g: u32,
        lg: *mut c_void,
        v: *const c_void,
        pp: *const c_void,
        exceptions: *const bool,
        decided: *mut bool,
        active: *mut u64,
    ) -> u32;
    pub(super) fn sift_f2_sink_verdict(
        s: *const c_void,
        v: c_int,
        live: *mut u64,
        maybe: *mut u64,
        r: c_int,
    );

    pub(crate) fn sift_host_pg_blk_read_copy(
        rel: *mut c_void,
        blk: u32,
        bas: *mut c_void,
        dst: *mut c_void,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;

    #[cfg(feature = "testing")]
    static mut sift_f2_scan_stats: [i64; 15];
}

#[allow(non_snake_case)]
#[inline]
unsafe fn UnlockReleaseBuffer(buf: c_int) {
    unsafe { crate::pg::externs::UnlockReleaseBuffer(buf) };
}

#[inline]
pub(super) unsafe fn sift_part_read_nonnull_rows(
    rel: *mut c_void,
    part: *const c_void,
    gdesc: *const CGranuleDesc,
    col: c_int,
    out: *mut u16,
    cap: u16,
) -> u16 {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_nonnull_rows(
            rel,
            part,
            gdesc.cast(),
            col,
            out,
            cap,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_part_dict_load(
    rel: *mut c_void,
    part: *const c_void,
    col: c_int,
    kind: c_int,
) -> *const CSiftPartDict {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_dict_load(rel, part, col, kind) }).cast()
}

#[inline]
pub(super) unsafe fn sift_dict_pred_prepare(
    p: *const c_void,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
) -> *mut c_void {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_dict_pred_prepare(p, n, off, bytes) }
}

#[inline]
pub(super) unsafe fn sift_fsst_pred_prepare(fsst: *const c_void, p: *const c_void) -> *mut c_void {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_fsst_pred_prepare(fsst, p) }
}

#[inline]
pub(super) unsafe fn sift_lazy_granule_load(
    rel: *mut c_void,
    lg: *mut c_void,
    chunks: *const c_int,
    n: c_int,
) -> u64 {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_lazy_granule_load(rel, lg, chunks, n) }
}

#[inline]
pub(super) unsafe fn sift_lazy_granule_open_desc(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut c_void,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps::sift_lazy_granule_open_desc(rel, part, g, gd.cast(), lg)
    };
}

#[inline]
pub(super) unsafe fn sift_granule_open_part(
    rel: *mut c_void,
    part: *const c_void,
    rec: *const c_char,
    len: u32,
    desc: *const CGranuleDesc,
) -> CSiftGranuleView {
    {
        let _r = unsafe {
            crate::r3_col_ffi::gran_tramps_b::sift_granule_open_part(
                rel,
                part,
                rec,
                len,
                desc.cast(),
            )
        };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) unsafe fn sift_f2_prefetch_window(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const c_void,
    dir: *const CGranuleDesc,
    zones: *const *const c_void,
    bound_zones: *const c_void,
    g0: u32,
    w: *mut c_void,
    tix: *const c_void,
    snap: *mut c_void,
    offer_zones: *mut *const c_void,
    offer_exc: *mut bool,
    px: *const c_void,
) {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_prefetch_window(
            rel,
            s,
            pin.cast(),
            pp,
            schema.cast(),
            dir,
            zones.cast(),
            bound_zones.cast(),
            g0,
            w,
            tix,
            snap,
            offer_zones.cast(),
            offer_exc,
            px,
        )
    };
}

#[inline]
pub(super) unsafe fn sift_f2_call_sink(s: *mut c_void, b: *const c_void) {
    unsafe { crate::f2::agg::proj::ord_ops_ext::sift_f2_call_sink(s, b.cast()) };
}

#[inline]
pub(super) unsafe fn sift_f2_call_part_sink(
    s: *mut c_void,
    d: *const c_void,
    clean: bool,
    tids_unneeded: *mut bool,
) -> bool {
    unsafe {
        crate::f2::agg::proj::ord_ops_ext::sift_f2_call_part_sink(s, d.cast(), clean, tids_unneeded)
    }
}

#[inline]
pub(super) unsafe fn sift_f2_scan_point(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const c_void,
    pin: *mut c_void,
    patched: bool,
    cands: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_point(
            rel,
            s,
            schema.cast(),
            pin.cast(),
            patched,
            cands,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_f2_part_dicts_answer(
    rel: *mut c_void,
    s: *mut c_void,
    e: *const c_void,
    has_col_delta: bool,
    pin: *mut c_void,
    px: *const c_void,
) -> bool {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_part_dicts_answer(
            rel,
            s,
            e.cast(),
            has_col_delta,
            pin.cast(),
            px,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_f2_zones_answer(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut c_void,
    e: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
    px: *const c_void,
) -> bool {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_zones_answer(
            rel,
            s,
            pin.cast(),
            e.cast(),
            has_col_delta,
            d.cast(),
            px,
        )
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) unsafe fn sift_f2_scan_pinned_frontier(
    rel: *mut c_void,
    s: *mut c_void,
    schema: *const c_void,
    pin: *mut c_void,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: *const c_void,
    snap: *mut c_void,
) {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_pinned_frontier(
            rel,
            s,
            schema.cast(),
            pin.cast(),
            pp,
            spans,
            nspans,
            px,
            snap,
        )
    };
}

#[inline]
pub(super) unsafe fn sift_f2_pin_hold(pin: *mut c_void) -> *mut c_void {
    unsafe { crate::f2::storage::root::stor_pg::gbuf_pg::sift_f2_pin_hold(pin) }
}

#[inline]
pub(super) unsafe fn sift_f2_pin_unhold(pin: *mut c_void) {
    unsafe { crate::f2::storage::root::stor_pg::gbuf_pg::sift_f2_pin_unhold(pin) };
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) unsafe fn sift_f2_walk_units_frontier(
    rel: *mut c_void,
    s: *mut c_void,
    plan: *const c_void,
    snap: *mut c_void,
    staged: *const u64,
    nstaged: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_walk_units_frontier(
            rel, s, plan, snap, staged, nstaged, fn_cb, arg,
        )
    };
}

#[inline]
pub(super) unsafe fn sift_granule_tids_head(v: *const c_void, w: c_int, out: *mut u64) {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_granule_tids_head(v.cast(), w, out) };
}

#[inline]
pub(super) unsafe fn sift_f2_scan_stride_mask(
    rel: *mut c_void,
    part: *const c_void,
    pp: *const c_void,
    g: u32,
    nrows: c_int,
    active: *mut u64,
) {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_stride_mask(
            rel,
            part.cast(),
            pp,
            g,
            nrows,
            active,
        )
    };
}

#[inline]
pub(super) unsafe fn sift_part_read_gdesc(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
) -> CGranuleDesc {
    {
        let _r = unsafe { crate::r3_col_ffi::gran_tramps::sift_part_read_gdesc(rel, part, g) };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

#[inline]
pub(super) unsafe fn sift_part_granule_dir(
    rel: *mut c_void,
    part: *const c_void,
) -> *mut CGranuleDesc {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_granule_dir(rel, part) }).cast()
}

#[inline]
pub(super) unsafe fn sift_f2_deferred_load_elems(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
) {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_deferred_load_elems(ctx, leaf, elems, nelems)
    };
}

#[inline]
pub(super) unsafe fn sift_f2_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut c_void,
    nrows_out: *mut u32,
) -> bool {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_deferred_leaf_zone(
            ctx,
            leaf,
            zone_out.cast(),
            nrows_out,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_f2_scan_stride_begin(
    rel: *mut c_void,
    s: *const c_void,
    pin: *mut c_void,
    pp: *mut c_void,
) {
    unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_stride_begin(rel, s, pin.cast(), pp)
    };
}

#[inline]
pub(super) unsafe fn sift_part_read_tstride(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    n: *mut c_int,
) -> *mut c_void {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_read_tstride(rel, part, g, n) }
}

pub(crate) unsafe fn scan_pg_gran_stat(s: *mut c_void, field: c_int, add: u64) {
    if field == 11 || field == 12 {
        let mut a = CScanOp {
            s,
            u0: add,
            ..Default::default()
        };
        unsafe { super::types::sift_scan_pg_misc_cb_c(if field == 11 { 14 } else { 15 }, &mut a) };
        return;
    }
    let info = unsafe { CScanPgInfo::load(s) };
    if info.grans.is_null() {
        return;
    }
    // `SiftF2GranCounts` field offsets in bytes (`src/col/f2/sink/sink.h`):
    // 0..10: scanned..bytes_decoded (0..80), 13: point_rows (160), 14: aio_batches (168), 15: aio_blocks (176).
    let off: Option<usize> = match field {
        0..=10 => Some((field as usize) * 8),
        13 => Some(160),
        14 => Some(168),
        15 => Some(176),
        _ => None,
    };
    if let Some(byte_off) = off {
        // SAFETY: `info.grans` is a valid `SiftF2GranCounts` (200 bytes).
        unsafe {
            let ptr = info.grans.cast::<u8>().add(byte_off).cast::<u64>();
            *ptr = (*ptr).wrapping_add(add);
        }
    }
}

#[inline]
pub(crate) unsafe fn scan_pg_stat(field: c_int, add: u64) {
    #[cfg(feature = "testing")]
    {
        const IDX: [usize; 14] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 14];
        if field >= 0 && (field as usize) < IDX.len() {
            // SAFETY: backend-local test counter global in C.
            unsafe { sift_f2_scan_stats[IDX[field as usize]] += add as i64 };
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (field, add);
    }
}

use crate::f2::storage::abi::consts::SIFT_L0_SLAB_MAGIC;
use crate::f2::storage::abi::consts::SIFT_TSTRIDE_ROWS;
pub(super) const SIFT_PT_L0_SLAB_U32: u32 = 37;
pub(super) const SIFT_PT_DATA_U32: u32 = 4;
const SIFT_IOS_SELECTIVE: u32 = 2;

#[repr(C)]
struct CL0SlabHdr {
    magic: u32,
    flags: u16,
    nbatches: u16,
    crc32c: u32,
    next_blk: u32,
}

pub(super) unsafe extern "C" fn scan_part_match_cb(e: *const c_void, arg: *mut c_void) -> bool {
    // SAFETY: `arg` is `F2Scan*`; `CScanPgInfo::load` reads `&s->keys`.
    let info = unsafe { CScanPgInfo::load(arg) };
    unsafe { crate::f2e_f2agg_ffi::scan_zones::sift_f2_entry_meets_keys(e, info.keys_ptr.cast()) }
}

#[inline]
pub(crate) unsafe fn scan_pdel_has(px: *const c_void, tid: u64) -> bool {
    // SAFETY: forwards to pure-Rust `pdel_has`.
    unsafe { pdel_has(px, tid) }
}

pub(crate) unsafe fn dispatch_scan_misc(op: c_int, a: *mut CScanOp) {
    // SAFETY: `a` is valid.
    unsafe {
        let a = &mut *a;
        match op {
            1 => sift_f2_pin_unhold(a.pin.cast()),
            3 => {
                let sp = &*a.p0.cast::<CSiftF2Spans>();
                if sp.items != (&raw const sp.local).cast_mut().cast() {
                    pg_free(sp.items.cast());
                }
            }
            5 => {
                let cols = (*a.schema).cols.cast::<CColDef>();
                let d = &*cols.add(a.k as usize);
                a.n = if !a.p0.is_null() {
                    pred_nleaves(cols.cast(), a.p0.cast())
                } else {
                    0
                };
                a.b0 = d.lanes > 1;
                a.b1 = !d.path.is_null() && *d.path != 0;
                a.b2 = d.store == SIFT_COLS_STR;
            }
            7 => a.b0 = skip_kind_is_bloom(a.k),
            8 => {
                if let Ok(rp) = pg_alloc0(ptr::null_mut(), PART_READ_PAGE_SIZE) {
                    let part = a.part.cast_mut();
                    (*part).read_page = rp;
                    (*part).read_page_mask = 0;
                }
            }
            9 => {
                let cf = &*a.p0.cast::<super::types::CSiftCfiltPred>();
                let dc = cf.part.cast::<CSiftDictPredCache>();
                a.b1 = !dc.is_null();
                if !dc.is_null() {
                    a.u0 = u64::from((*dc).n_matches);
                    a.u1 = u64::from((*dc).n_maybe);
                    a.u2 = u64::from(*dc.cast::<u32>());
                } else {
                    a.u0 = 0;
                    a.u1 = 0;
                    a.u2 = 0;
                }
            }
            11 => {
                let n = a.n.max(0) as usize;
                if a.b0 {
                    let sl = crate::guard::opt_slice(a.p0.cast::<u64>(), n.div_ceil(64));
                    a.b1 = scan_mask_empty(sl, n);
                } else {
                    let dst = crate::guard::opt_slice_mut(a.p1.cast::<u64>(), n.div_ceil(64));
                    scan_mask_intersect(a.p0.cast(), dst, n);
                }
            }
            12 => {
                let tid = &*a.p0.cast::<CItemPointer>();
                let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
                a.u0 = (blk << 16) | u64::from(tid.ip_posid);
            }
            _ => sift_scan_pg_misc_cb_c(op, a),
        }
    }
}

pub(crate) fn dispatch_scan_pg_op(op: c_int, a: &mut CScanOp) -> Result<(), SiftError> {
    match op {
        1 | 3 | 16 | 36 | 38 => pg_op_c(op, a),
        9 if a.b0 => pg_op_c(op, a),
        39 => dispatch_op39(a),
        44 if a.b0 => dispatch_op44_read(a),
        53 => dispatch_op53(a),
        _ => super::op_dispatch_ops::dispatch_scan_pg_op_rs(op, a),
    }
}

fn dispatch_op44_read(a: &mut CScanOp) -> Result<(), SiftError> {
    let rel = a.rel;
    let part = a.part;
    let g = a.g;
    let mut n: c_int = 0;
    let np = &raw mut n;
    let strides = unsafe { pg_try(move || sift_part_read_tstride(rel, part.cast(), g, np))? };
    a.n = n;
    let want = (a.k + SIFT_TSTRIDE_ROWS - 1) / SIFT_TSTRIDE_ROWS;
    if a.n != want {
        return crate::r3_f2_pc_ffi::tier_policy_ffi::pg_ereport(
            crate::r3_f2_pc_ffi::tier_policy_ffi::PG_ERROR,
            crate::r3_f2_pc_ffi::tier_policy_ffi::ERRCODE_DATA_CORRUPTED,
            &format!("The time stride count does not match granule {}.", a.g),
            None,
        );
    }
    a.p0 = strides;
    Ok(())
}

fn dispatch_op39(a: &mut CScanOp) -> Result<(), SiftError> {
    let mut pg_buf = [0u8; 8192];
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let st = unsafe {
        sift_host_pg_blk_read_copy(
            a.rel,
            a.g,
            ptr::null_mut(),
            pg_buf.as_mut_ptr().cast(),
            &mut eb,
        )
    };
    if st != sift_abi::SiftStatus::Ok {
        return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
    }
    let pgp = pg_buf.as_ptr();
    let ap: *mut CScanOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            crate::f2_fsm_manifest_ffi::f2_rt_io_meta::sift_page_expect(
                a.rel,
                pgp,
                a.g,
                SIFT_PT_L0_SLAB_U32,
                0,
                (*a.e).part_id as u32,
            );
            let data = crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_data(
                pgp.cast_mut().cast(),
            );
            let sl = &*data.cast::<CL0SlabHdr>();
            a.b0 = sl.magic != SIFT_L0_SLAB_MAGIC
                || !crate::f2_part_l0_ffi::delvec_l0_wire::sift_l0_slab_sum_ok(pgp.cast(), false);
            a.g0 = sl.next_blk;
            if !a.b0 {
                let used = crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_get_used(
                    pgp.cast(),
                );
                a.u0 = u64::from(used);
                a.n = c_int::from(sl.nbatches);
                ptr::copy_nonoverlapping(data.cast::<u8>(), a.p0.cast::<u8>(), used as usize);
            }
        })
    }
}

fn dispatch_op53(a: &mut CScanOp) -> Result<(), SiftError> {
    let np = a.n.max(0) as usize;
    if np == 0 {
        return Ok(());
    }
    let pages = unsafe { crate::guard::opt_slice(a.p0.cast::<u64>(), np) };
    let mut reqs = Vec::with_capacity(np);
    for &p in pages {
        let blk = unsafe {
            crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_page_block(a.part.cast(), p)
        };
        reqs.push(crate::f2_fsm_manifest_ffi::f2_rt_io_meta::CSiftBlockReq {
            blkno: blk,
            logical_page: p as u32,
            ..unsafe { core::mem::zeroed() }
        });
    }
    let mut ios: crate::f2_fsm_manifest_ffi::f2_rt_io_meta::CSiftExtentReadStream =
        unsafe { core::mem::zeroed() };
    let ios_p = &raw mut ios;
    let reqs_p = reqs.as_ptr();
    let rel = a.rel;
    let pgen = unsafe { (*a.part).hdr.part_gen };
    let pid = unsafe { (*a.part).hdr.part_id };
    unsafe {
        pg_try(move || {
            crate::f2_fsm_manifest_ffi::f2_rt_io_meta::sift_ios_begin_reqs(
                ios_p,
                rel,
                reqs_p,
                np as u32,
                SIFT_PT_DATA_U32,
                pgen,
                pid,
                SIFT_IOS_SELECTIVE,
            );
        })?;
    }
    let mut res = Ok(());
    loop {
        let mut meta: crate::f2_fsm_manifest_ffi::f2_rt_io_meta::CSiftIoBufMeta =
            unsafe { core::mem::zeroed() };
        let mp = &raw mut meta;
        match unsafe {
            pg_try(move || crate::f2_fsm_manifest_ffi::f2_rt_io_meta::sift_ios_next(ios_p, mp))
        } {
            Ok(buf) if buf != INVALID_BUFFER => {
                if let Err(e) = unsafe { pg_try(move || UnlockReleaseBuffer(buf)) } {
                    res = Err(e);
                    break;
                }
            }
            Ok(_) => break,
            Err(e) => {
                res = Err(e);
                break;
            }
        }
    }
    let _ = unsafe {
        pg_try(move || {
            crate::f2_fsm_manifest_ffi::f2_rt_io_meta::sift_ios_end(ios_p);
        })
    };
    res
}
