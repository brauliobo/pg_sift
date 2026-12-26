//! Direct Rust replacements for ping-pong, inline-header, and duplicate C hooks
//! formerly in `f2_storage_pg_hooks.c`.

pub(crate) use crate::r3_core_ffi::crt::io_meta::sift_meta_is_f2;
use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLT_TIMETZ, SIFT_COLT_VARLENA,
    SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
    SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_F2_FMT_2_3;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    CColDef, CDictEnc, CDvGran, CDvXmaxEntry, CGranuleDesc, CPartDesc, pg_alloc,
    sift_f2d_alloc_huge, sift_f2d_format_version, sift_f2d_meta_upgrade_minor_try,
    sift_f2d_snap_info,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPart};
use crate::f2d_storage_ffi::granule_abi::{CExcReader, CGranuleView};

const SIFT_F23_GRANULE_STATE: u64 = 1u64 << 31;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_COL_SHAPE_INET;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_COL_SHAPE_RANGE;
use crate::f2::storage::abi::consts::SIFT_SHRED_DEFAULT_TEXT;

#[repr(C)]
struct CDvCursor {
    gran: *const crate::r3_f2_gp_ffi::delvec_ffi::CDvGran,
    pos: c_int,
}

#[repr(C)]
struct CPendDelIndexFull {
    tid_min: u64,
    tid_max: u64,
    blk_bloom: u64,
    n: u32,
    mask: u32,
    htab: *const u64,
    lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    arg: *mut c_void,
    parent: *const CPendDelIndexFull,
}

#[repr(C)]
struct CXidHorizonPrefix {
    next: u64,
    horizon: u64,
}

use crate::f2d_storage_ffi::stor_pg::sift_f2d_store_open_try;
#[inline]
unsafe fn sift_dict_code(dict: *const CDictEnc, p: *const c_char, len: u32) -> u32 {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_dict_code(dict.cast(), p, len) }
}
use crate::r3_f2_fm_ffi::fm_leaf::sift_r3_cache_delete_context;

#[inline]
pub unsafe fn sift_f2d_current_mcxt() -> *mut HostMemCtx {
    unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current().cast() }
}

#[inline]
pub unsafe fn sift_f2d_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch(cx.cast()).cast() }
}

#[inline]
pub unsafe fn sift_f2d_dict_code(dict: *const CDictEnc, p: *const c_char, len: u32) -> u32 {
    unsafe { sift_dict_code(dict, p, len) }
}

#[inline]
unsafe fn col_def_shape(d: *const CColDef) -> c_int {
    let dr = unsafe { &*d };
    if dr.lane != 0 || dr.r#type != SIFT_COLT_VARLENA || (dr.flags & SIFT_COLD_SHAPE) == 0 {
        return 0;
    }
    if (dr.flags & SIFT_COLD_NET) != 0 {
        SIFT_COL_SHAPE_INET
    } else if dr.lanes == 3 {
        SIFT_COL_SHAPE_RANGE
    } else {
        0
    }
}

#[inline]
pub unsafe fn sift_f2d_col_def_is_wide(d: *const c_void) -> bool {
    unsafe { (*d.cast::<CColDef>()).lanes > 1 }
}

#[inline]
pub unsafe fn sift_f2d_col_def_net_lane(d: *const c_void) -> bool {
    let p = d.cast::<CColDef>();
    let dr = unsafe { &*p };
    dr.lane > 0
        && (dr.flags & SIFT_COLD_SHAPE) != 0
        && unsafe { col_def_shape(p.sub(usize::from(dr.lane))) } == SIFT_COL_SHAPE_INET
}

#[inline]
pub unsafe fn sift_f2d_col_def_is_net_or_usable(def: *const c_void) -> bool {
    let dr = unsafe { &*def.cast::<CColDef>() };
    (unsafe { sift_f2d_col_def_net_lane(def) })
        || (dr.parent < 0
            && dr.lane == 0
            && dr.lanes <= 1
            && (dr.flags & SIFT_COLD_LOSSY) == 0
            && dr.r#type != SIFT_COLT_VARLENA
            && dr.r#type != SIFT_COLT_TIMETZ)
}

#[inline]
pub unsafe fn sift_f2d_col_def_store(def: *const c_void) -> c_int {
    c_int::from(unsafe { (*def.cast::<CColDef>()).store })
}

#[inline]
pub unsafe fn sift_f2d_col_def_type(def: *const c_void) -> c_int {
    c_int::from(unsafe { (*def.cast::<CColDef>()).r#type })
}

pub unsafe fn sift_f2d_ensure_gstate_compat_try(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st =
        unsafe { crate::r3_f2_gp_ffi::f2d_rust_hooks_b::read_col_meta_page(rel, &mut meta, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if meta.common.format_minor < SIFT_F2_FMT_2_3
        || (meta.common.compat_flags & SIFT_F23_GRANULE_STATE) == 0
    {
        return unsafe {
            sift_f2d_meta_upgrade_minor_try(rel, SIFT_F2_FMT_2_3, SIFT_F23_GRANULE_STATE, err)
        };
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2d_meta_read_f2(
    rel: *mut c_void,
    is_f2: *mut bool,
    fmt_minor: *mut u16,
    compat_flags: *mut u64,
    f25_allowed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *is_f2 = false };
    if !unsafe { sift_meta_is_f2(rel) } {
        return SiftStatus::Ok;
    }
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st =
        unsafe { crate::r3_f2_gp_ffi::f2d_rust_hooks_b::read_col_meta_page(rel, &mut meta, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        *is_f2 = true;
        *fmt_minor = meta.common.format_minor;
        *compat_flags = meta.common.compat_flags;
        *f25_allowed = sift_f2d_format_version() >= 25 && sift_f2d_write_ceiling() >= 25;
    }
    SiftStatus::Ok
}

unsafe extern "C" {
    static sift_format_write_ceiling: c_int;
}
#[inline]
unsafe fn sift_f2d_write_ceiling() -> c_int {
    unsafe { sift_format_write_ceiling }
}

pub unsafe fn sift_f2d_part_classify_exc_try(
    rel: *mut c_void,
    part: *const c_void,
    gdir: *const CGranuleDesc,
    g: u32,
    col: c_int,
    tag_mask_out: *mut u16,
    flags_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *tag_mask_out = 0;
        *flags_out = 1;
    }
    let p = unsafe { &*part.cast::<CSiftPart>() };
    if gdir.is_null() || g >= p.hdr.ngranules || col < 0 || col >= c_int::from(p.hdr.ncols) {
        unsafe { *tag_mask_out = 1u16 << SIFT_COLTAG_UNKNOWN };
        return SiftStatus::Ok;
    }
    let gd = unsafe { gdir.add(g as usize) };
    let ncols = usize::from(p.hdr.ncols).max(1);
    let mut want = vec![false; ncols];
    want[col as usize] = true;
    let rec = unsafe { sift_f2d_alloc_huge(ptr::null_mut(), (*gd).data_len as usize, false, err) };
    if rec.is_null() {
        return SiftStatus::ErrOom;
    }
    let st = unsafe {
        crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_read_granule_into(
            rel,
            part,
            g,
            want.as_ptr(),
            gd,
            rec.cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { crate::c_host::sift_host_free(rec) };
        return st;
    }
    let mut v: CGranuleView = unsafe { zeroed() };
    let st = unsafe {
        crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_open_part(
            rel,
            part,
            rec.cast(),
            (*gd).data_len,
            gd,
            &mut v,
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { crate::c_host::sift_host_free(rec) };
        return st;
    }
    let mut er: CExcReader = unsafe { zeroed() };
    let st = unsafe {
        crate::f2d_storage_ffi::granule_core_ffi::sift_rs_exc_reader_open(&v, col, &mut er, err)
    };
    if st != SiftStatus::Ok {
        unsafe { crate::c_host::sift_host_free(rec) };
        return st;
    }
    let mut mask = 0u16;
    let mut flags = 1u8;
    if er.entries.is_null() || er.n_entries == 0 {
        mask |= 1u16 << SIFT_COLTAG_UNKNOWN;
    } else {
        for i in 0..er.n_entries as usize {
            let e = unsafe { &*er.entries.add(i) };
            let t = e.reserved;
            if t == SIFT_COLTAG_WIDE_BLOB {
                flags |= 1u8 << 1;
            } else if t == 0 || t == SIFT_COLTAG_UNSURE || t > SIFT_COLTAG_ROOTKEY {
                mask |= 1u16 << SIFT_COLTAG_UNKNOWN;
            } else {
                mask |= 1u16 << t;
                if t == SIFT_COLTAG_STRING {
                    let next_off = unsafe { (*er.entries.add(i + 1)).payload_off };
                    let plen = next_off.wrapping_sub(e.payload_off);
                    if plen > 0 && plen <= SIFT_SHRED_DEFAULT_TEXT {
                        flags |= 1u8 << 2;
                    }
                }
            }
        }
    }
    unsafe {
        crate::f2d_storage_ffi::granule_core_ffi::sift_exc_reader_close(&mut er);
        crate::c_host::sift_host_free(rec);
        *tag_mask_out = mask;
        *flags_out = flags;
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2d_pin_open_scan_try(
    rel: *mut c_void,
    desc: *const CPartDesc,
    part_id: u32,
    out_pin: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_pin = ptr::null_mut() };
    let mut store = ptr::null();
    let st = unsafe { sift_f2d_store_open_try(rel, &mut store, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut pin = ptr::null_mut();
    let st = unsafe {
        crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_r3_pin_open(
            rel,
            store.cast_mut(),
            desc,
            part_id,
            false,
            &mut pin,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_mark_scan(pin);
        *out_pin = pin;
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2d_pin_sync_growth(pin: *mut c_void) {
    let p = unsafe { &*pin.cast::<CSiftF2PartPin>() };
    if !p.uncached {
        let mut eb = SiftErrBuf::zeroed();
        let _ = unsafe {
            crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_resync_context(
                p.cx.cast(),
                &mut eb,
            )
        };
        let mut ok = false;
        let st = unsafe {
            crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_commit(&mut ok, &mut eb)
        };
        if st != SiftStatus::Ok || !ok {
            unsafe { crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_uncache(pin) };
        }
    }
}

pub unsafe fn sift_f2d_cache_adopt_and_commit(
    dcx: *mut HostMemCtx,
    parent: *mut HostMemCtx,
) -> bool {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_adopt_in(
            dcx.cast(),
            parent.cast(),
            &mut eb,
        )
    };
    let mut ok = false;
    let st =
        unsafe { crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_commit(&mut ok, &mut eb) };
    if st != SiftStatus::Ok || !ok {
        unsafe { sift_r3_cache_delete_context(dcx) };
        return false;
    }
    true
}

pub unsafe fn sift_f2d_daymask_open_into(
    kept: *const c_void,
    len: u64,
    ngranules: u32,
    cx: *mut HostMemCtx,
    out_ptr: *mut *mut c_void,
) {
    unsafe { *out_ptr = ptr::null_mut() };
    let mut dm: crate::f2_storage::daymask::SiftDaymaskC = unsafe { zeroed() };
    let err_msg =
        unsafe { crate::f2_storage::daymask::sift_daymask_open(kept, len, ngranules, &mut dm) };
    if err_msg.is_null() {
        let copy = unsafe {
            pg_alloc(
                cx,
                core::mem::size_of::<crate::f2_storage::daymask::SiftDaymaskC>(),
                false,
            )
            .cast::<crate::f2_storage::daymask::SiftDaymaskC>()
        };
        if !copy.is_null() {
            unsafe {
                *copy = dm;
                *out_ptr = copy.cast();
            }
        }
    }
}

#[inline]
pub unsafe fn sift_f2d_xid_cache_snap_type(cache: *const c_void) -> c_int {
    let snap = unsafe { *cache.cast::<*const c_void>() };
    let mut snap_type = 0;
    let mut xmin = 0u32;
    unsafe { sift_f2d_snap_info(snap, &mut snap_type, &mut xmin) };
    snap_type
}

#[inline]
pub unsafe fn sift_f2d_xid_horizon_value(hc: *const c_void) -> u64 {
    unsafe { (*hc.cast::<CXidHorizonPrefix>()).horizon }
}

#[inline]
pub unsafe fn sift_f2d_xid_horizon_next(hc: *const c_void) -> u64 {
    unsafe { (*hc.cast::<CXidHorizonPrefix>()).next }
}

#[inline]
pub unsafe fn sift_f2d_pdel_idx_may_hit(px: *const c_void, tix_entry: *const c_void) -> bool {
    let p = unsafe { &*px.cast::<CPendDelIndexFull>() };
    let ix = unsafe { &*tix_entry.cast::<CSiftTidIndexEntry>() };
    ix.tid_max >= p.tid_min && ix.tid_min <= p.tid_max && (ix.blk_bloom & p.blk_bloom) != 0
}

#[inline]
pub unsafe fn sift_f2d_pdel_idx_has(px: *const c_void, tid: u64) -> bool {
    let mut cur = px.cast::<CPendDelIndexFull>();
    while !cur.is_null() {
        let p = unsafe { &*cur };
        if let Some(lookup) = p.lookup {
            return unsafe { lookup(p.arg, tid) };
        }
        let mut slot = ((tid.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 32) as u32 & p.mask;
        loop {
            let v = unsafe { *p.htab.add(slot as usize) };
            if v == 0 {
                break;
            }
            if v == tid {
                return true;
            }
            slot = (slot + 1) & p.mask;
        }
        cur = p.parent;
    }
    false
}

#[inline]
pub unsafe fn sift_f2d_dv_cursor_init(dc: *mut c_void, dg: *const CDvGran) {
    unsafe {
        *dc.cast::<CDvCursor>() = CDvCursor {
            gran: dg.cast(),
            pos: 0,
        };
    }
}

#[inline]
pub unsafe fn sift_f2d_dv_cursor_find(dc: *mut c_void, row: c_int) -> *const CDvXmaxEntry {
    let c = unsafe { &mut *dc.cast::<CDvCursor>() };
    if c.gran.is_null() {
        return ptr::null();
    }
    let g = unsafe { &*c.gran };
    let r = row as u16;
    while c.pos < g.ndead && unsafe { *g.rows.add(c.pos as usize) } < r {
        c.pos += 1;
    }
    if c.pos == g.ndead || unsafe { *g.rows.add(c.pos as usize) } != r {
        return ptr::null();
    }
    unsafe { g.xmax.add(c.pos as usize).cast() }
}

/* ---- Point dir & prune Rust hooks (formerly in f2_storage_pg_prune.c) ---- */

#[inline]
pub unsafe fn sift_f2d_limit_point_comp() -> c_int {
    unsafe { crate::c_host::sift_host_limit_get(c"point_comp".as_ptr(), 4) as c_int }
}

#[inline]
pub unsafe fn sift_f2d_limit_point_cols() -> c_int {
    unsafe { crate::c_host::sift_host_limit_get(c"point_cols".as_ptr(), 16) as c_int }
}

pub unsafe fn sift_f2d_strinfo_append_zeros_try(
    out: *mut c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    static ZEROS: [u8; 256] = [0u8; 256];
    let mut rem = n.max(0) as usize;
    while rem > 0 {
        let take = rem.min(ZEROS.len());
        let st = unsafe {
            crate::c_host::sift_host_stringinfo_append(out, ZEROS.as_ptr().cast(), take, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
        rem -= take;
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2d_granule_point_ints_try(
    v: *const c_void,
    col: c_int,
    rows: *const u16,
    n: u16,
    vals: *mut i64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_point_ints(
            v.cast(),
            col,
            rows,
            n,
            vals,
            isnull,
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_granule_point_strs_try(
    v: *const c_void,
    col: c_int,
    rows: *const u16,
    n: u16,
    cells: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::granule_codes_ffi::sift_rs_granule_point_strs(
            v.cast(),
            col,
            rows,
            n,
            cells.cast(),
            err,
        )
    }
}

pub unsafe fn sift_f2d_pack_prefix(
    v: i64,
    is_null: bool,
    successor: bool,
    flags: u32,
    out: *mut u8,
) -> bool {
    use crate::flip7_core_root::range::{
        SiftBound, sift_bound_clear, sift_bound_pack, sift_bound_prefix_next,
        sift_bound_push_key_i64, sift_bound_push_key_null,
    };
    let mut b: SiftBound = unsafe { zeroed() };
    let mut next: SiftBound = unsafe { zeroed() };
    unsafe { sift_bound_clear(&mut b) };
    if is_null {
        let _ = unsafe { sift_bound_push_key_null(&mut b, flags) };
    } else {
        let _ = unsafe { sift_bound_push_key_i64(&mut b, v, flags) };
    }
    if successor && !unsafe { sift_bound_prefix_next(&b, &mut next) } {
        return false;
    }
    unsafe { sift_bound_pack(if successor { &next } else { &b }, out) };
    true
}

#[inline]
pub unsafe fn sift_f2d_key_trusted_gen_try(
    rel: *mut c_void,
    sig: u32,
    out_gen: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::f2_root_ffi::sift_rs_f2_key_trusted_gen(rel, sig, out_gen, err)
    }
}

pub unsafe fn sift_f2d_row_key_prefix_next(
    spec: *const c_void,
    cells: *const c_void,
    lo_out: *mut u8,
    hi_out: *mut u8,
    has_hi_out: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::flip7_core_root::range::{
        SiftBound, sift_bound_pack, sift_bound_prefix_next, sift_bound_unpack,
    };
    unsafe {
        *ok_out = false;
        *has_hi_out = false;
    }
    let st = unsafe {
        crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_row_key(
            spec.cast(),
            cells.cast(),
            0,
            false,
            lo_out,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if unsafe { *lo_out } != 0 {
        let mut prefix: SiftBound = unsafe { zeroed() };
        let mut next: SiftBound = unsafe { zeroed() };
        if !unsafe { sift_bound_unpack(lo_out, &mut prefix) } {
            let msg = b"sift: invalid row key prefix\0";
            unsafe {
                (*err).status = SiftStatus::ErrCorruptIndex as u32;
                (*err).msg_len = (msg.len() - 1) as u32;
                ptr::copy_nonoverlapping(msg.as_ptr(), (*err).msg.as_mut_ptr().cast(), msg.len());
            }
            return SiftStatus::ErrCorruptIndex;
        }
        let has_hi = unsafe { sift_bound_prefix_next(&prefix, &mut next) };
        unsafe { *has_hi_out = has_hi };
        if has_hi {
            unsafe { sift_bound_pack(&next, hi_out) };
        }
        unsafe { *ok_out = true };
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2d_mf_leaf_search(entries: *const c_void, n: c_int, key: *const u8) -> c_int {
    unsafe {
        crate::f2_fsm_manifest_ffi::manifest_ops::sift_rs_mf_leaf_search(entries.cast(), n, key)
    }
}

pub unsafe fn sift_f2d_key_bound_image(
    image: *const u8,
    bound_flags: *const u8,
    nbound_keys: c_int,
    upper: bool,
    out: *mut u8,
) {
    use crate::f2_storage::key_enc::{SiftKeyValC, sift_key_enc_val};
    use crate::flip7_core_root::range::{SiftBound, sift_bound_comp, sift_bound_unpack};
    const SIFT_KEY_BYTES_MAX: usize = 40;
    const SIFT_KK_INT8: u8 = 4;
    const SIFT_KEYCOL_DESC: u8 = 1 << 0;
    let mut bound: SiftBound = unsafe { zeroed() };
    let mut len: usize = 0;
    if unsafe { sift_bound_unpack(image, &mut bound) } {
        let nk = (bound.ncomp as usize).min(nbound_keys.max(0) as usize);
        for k in 0..nk {
            let mut v = SiftKeyValC {
                p: ptr::null(),
                len: 0,
                i: 0,
                f: 0.0,
                isnull: false,
            };
            let flags = unsafe { *bound_flags.add(k) };
            let c = sift_f2_wire::key_marks::enc::SiftKeyCol {
                kind: SIFT_KK_INT8,
                flags,
            };
            let comp = unsafe { sift_bound_comp(&bound, k as u32, &mut v.i) };
            v.isnull = comp == sift_col_am::range::SiftComp::Null;
            if (flags & SIFT_KEYCOL_DESC) != 0 {
                v.i = !v.i;
            }
            len += unsafe {
                sift_key_enc_val(
                    &c,
                    &v,
                    out.add(len),
                    (SIFT_KEY_BYTES_MAX - len) as u32,
                    ptr::null_mut(),
                ) as usize
            };
        }
    }
    let fill = if upper { 0xFFu8 } else { 0u8 };
    if len < SIFT_KEY_BYTES_MAX {
        unsafe { ptr::write_bytes(out.add(len), fill, SIFT_KEY_BYTES_MAX - len) };
    }
}

#[inline]
pub unsafe fn sift_f2d_cfilt_compile(
    cf: *mut c_void,
    col_def: *const c_void,
    pred: *const crate::f2d_storage_ffi::abi::CColPred,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        crate::f2::storage::compat::r3_f2_gp_ffi::granule_filter_ffi::sift_r3_cfilt_compile(
            cf.cast(),
            col_def.cast(),
            pred.cast(),
            &mut ok,
            &mut eb,
        )
    };
    st == SiftStatus::Ok && ok
}

#[inline]
pub unsafe fn sift_f2d_cdi_exceptions_try(
    cd: *const c_void,
    base: *const crate::f2d_storage_ffi::abi::CVariantExcSummary,
    nbase: c_int,
    leaves: *const bool,
    ncols: c_int,
    out_n: *mut c_int,
    out_ptr: *mut *const crate::f2d_storage_ffi::abi::CVariantExcSummary,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_fm_ffi::col_delta_idx::patch::exports::sift_rs_cdi_exceptions(
            cd.cast(),
            base.cast(),
            nbase,
            leaves,
            ncols,
            out_n,
            out_ptr.cast(),
            err,
        )
    }
}

pub unsafe fn sift_f2d_elem_dict_none_try(
    index: *mut c_void,
    part: *const c_void,
    pred: *const crate::f2d_storage_ffi::abi::CColPred,
    none_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    const SIFT_DICT_KIND_STR: u16 = 0;
    const SIFT_COLOP_EXT_MIN: i32 = 100;
    unsafe { *none_out = false };
    let p = unsafe { &*pred };
    let mut d = ptr::null();
    let st = unsafe {
        crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_dict_load(
            index,
            part,
            p.col,
            SIFT_DICT_KIND_STR,
            &mut d,
            err,
        )
    };
    if st != SiftStatus::Ok || d.is_null() {
        return st;
    }
    if p.op >= SIFT_COLOP_EXT_MIN
        || unsafe { crate::f2e_f2agg_ffi::pred::eval::sift_f2_collation_undecided(pred.cast()) }
    {
        return SiftStatus::Ok;
    }
    let dr = unsafe { &*d };
    let mut dc = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::compat::r3_f2_gp_ffi::granule_filter_ffi::sift_r3_dict_pred_prepare(
            pred.cast(),
            dr.n,
            dr.off,
            dr.bytes,
            &mut dc,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !dc.is_null() {
        let dcr = unsafe { &*dc };
        unsafe { *none_out = dcr.n_matches + dcr.n_maybe == 0 };
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2d_zone_verdict_try(
    col_def: *const c_void,
    pred: *const crate::f2d_storage_ffi::abi::CColPred,
    z: *const crate::f2d_storage_ffi::granule_abi::CZone,
    nrows: u32,
    exc: bool,
    pset: *mut c_void,
    out_v: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let v = unsafe {
        crate::f2_part_l0_ffi::zone_verdict::sift_f2_zone_verdict(
            col_def.cast(),
            pred.cast(),
            z.cast(),
            nrows,
            exc,
            pset.cast(),
        )
    };
    unsafe { *out_v = v as c_int };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2d_skip_kind_is_bloom(kind: c_int) -> bool {
    kind == 4 || kind == 5
}

#[inline]
pub unsafe fn sift_f2d_granule_filter_live_try(
    v: *const c_void,
    cp: *const c_void,
    live: *const u64,
    out_mask: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::compat::r3_f2_gp_ffi::granule_filter_ffi::sift_r3_granule_filter_compressed_live(
            v.cast(),
            cp.cast(),
            live,
            out_mask,
            res_out,
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_mf_read_all_entries_try(
    rel: *mut c_void,
    n_out: *mut c_int,
    ents_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mr: crate::f2d_storage_ffi::abi_structs::CSiftManifestRead = unsafe { zeroed() };
    let st = unsafe {
        crate::f2d_storage_ffi::pg_prims::sift_f2_pg_mf_read_range_try(
            rel,
            ptr::null(),
            ptr::null(),
            &mut mr,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe {
            *n_out = mr.n;
            *ents_out = mr.entries.cast();
        }
    }
    st
}
