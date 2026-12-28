use crate::f2::storage::abi::base::{
    CColDef, CDictEnc, CDvGran, CDvXmaxEntry, CGranuleDesc, CPartDesc, pg_alloc,
    sift_f2d_alloc_huge, sift_f2d_format_version, sift_f2d_meta_upgrade_minor_try,
    sift_f2d_snap_info,
};
use crate::f2::storage::abi::granule::{CExcReader, CGranuleView};
use crate::f2::storage::abi::structs::CSiftF2PartPin;
pub use crate::host::sift_meta_is_f2;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLT_TIMETZ, SIFT_COLT_VARLENA,
    SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
    SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_F2_FMT_2_3;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
const SIFT_F23_GRANULE_STATE: u64 = 1u64 << 31;
use crate::abi::consts::{SIFT_COL_SHAPE_INET, SIFT_COL_SHAPE_RANGE};
use crate::f2::storage::abi::consts::SIFT_SHRED_DEFAULT_TEXT;
#[repr(C)]
#[derive(Debug)]
pub struct CDvCursor {
    pub gran: *const crate::f2::storage::l0::delvec::CDvGran,
    pub pos: c_int,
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
use crate::f2::storage::root::stor::sift_f2d_store_open_try;
#[inline]
unsafe fn sift_dict_code(dict: *const CDictEnc, p: *const c_char, len: u32) -> u32 {
    unsafe { crate::host::sift_dict_code(dict.cast(), p, len) }
}
use crate::f2::manifest::fm::sift_r3_cache_delete_context;
pub use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current as sift_f2d_current_mcxt;
pub use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch as sift_f2d_mcxt_switch;
#[inline]
pub unsafe fn sift_f2d_dict_code(dict: *const CDictEnc, p: *const c_char, len: u32) -> u32 {
    unsafe { sift_dict_code(dict, p, len) }
}
#[inline]
fn col_def_shape(d: &CColDef) -> c_int {
    let dr = d;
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
    unsafe {
        let p = d.cast::<CColDef>();
        let dr = &*p;
        dr.lane > 0
            && (dr.flags & SIFT_COLD_SHAPE) != 0
            && col_def_shape(&*p.sub(usize::from(dr.lane))) == SIFT_COL_SHAPE_INET
    }
}
#[inline]
pub unsafe fn sift_f2d_col_def_is_net_or_usable(def: *const c_void) -> bool {
    unsafe {
        let dr = &*def.cast::<CColDef>();
        (sift_f2d_col_def_net_lane(def))
            || (dr.parent < 0
                && dr.lane == 0
                && dr.lanes <= 1
                && (dr.flags & SIFT_COLD_LOSSY) == 0
                && dr.r#type != SIFT_COLT_VARLENA
                && dr.r#type != SIFT_COLT_TIMETZ)
    }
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
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
        let st = crate::f2::storage::build::pruning_hooks::read_col_meta_page(rel, &mut meta, err);
        sift_pg_base::try_status!(st);
        if meta.common.format_minor < SIFT_F2_FMT_2_3
            || (meta.common.compat_flags & SIFT_F23_GRANULE_STATE) == 0
        {
            return sift_f2d_meta_upgrade_minor_try(
                rel,
                SIFT_F2_FMT_2_3,
                SIFT_F23_GRANULE_STATE,
                err,
            );
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2d_meta_read_f2(
    rel: *mut HostRel,
    is_f2: &mut bool,
    fmt_minor: &mut u16,
    compat_flags: &mut u64,
    f25_allowed: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *is_f2 = false;
        if !sift_meta_is_f2(rel) {
            return SiftStatus::Ok;
        }
        let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
        let st = crate::f2::storage::build::pruning_hooks::read_col_meta_page(rel, &mut meta, err);
        sift_pg_base::try_status!(st);
        *is_f2 = true;
        *fmt_minor = meta.common.format_minor;
        *compat_flags = meta.common.compat_flags;
        *f25_allowed = sift_f2d_format_version() >= 25 && sift_f2d_write_ceiling() >= 25;
        SiftStatus::Ok
    }
}
use sift_pg_base::pg::externs::sift_format_write_ceiling;
#[inline]
fn sift_f2d_write_ceiling() -> c_int {
    unsafe { sift_format_write_ceiling }
}
#[derive(Debug)]
pub struct SiftF2dPartClassifyExcTryArgs<'a0, 'a1, 'a2> {
    pub rel: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub gdir: *const CGranuleDesc,
    pub g: u32,
    pub col: c_int,
    pub tag_mask_out: &'a0 mut u16,
    pub flags_out: &'a1 mut u8,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_f2d_part_classify_exc_try(
    SiftF2dPartClassifyExcTryArgs {
        rel,
        part,
        gdir,
        g,
        col,
        tag_mask_out,
        flags_out,
        err,
    }: SiftF2dPartClassifyExcTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *tag_mask_out = 0;
        *flags_out = 1;
        let p = &*part;
        if gdir.is_null() || g >= p.hdr.ngranules || col < 0 || col >= c_int::from(p.hdr.ncols) {
            *tag_mask_out = 1u16 << SIFT_COLTAG_UNKNOWN;
            return SiftStatus::Ok;
        }
        let gd = gdir.add(g as usize);
        let ncols = usize::from(p.hdr.ncols).max(1);
        let mut want = vec![false; ncols];
        want[col as usize] = true;
        let rec = sift_f2d_alloc_huge(ptr::null_mut(), (*gd).data_len as usize, false, err);
        if rec.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut v: CGranuleView = FromZeros::new_zeroed();
        let mut er: CExcReader = FromZeros::new_zeroed();
        let mut st = crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into(
                rel,
                part,
                g,
                want.as_ptr(),
                gd,
                rec.cast(),
            )
        });
        if st == SiftStatus::Ok {
            st = crate::guard::run_ffi(err, || {
                crate::f2::storage::granule::core::sift_rs_granule_open_part(
                    rel,
                    part,
                    rec.cast(),
                    (*gd).data_len,
                    gd,
                    &mut v,
                )
            });
        }
        if st == SiftStatus::Ok {
            st = crate::guard::run_ffi(err, || {
                crate::f2::storage::granule::core::sift_rs_exc_reader_open(&v, col, &mut er)
            });
        }
        if st != SiftStatus::Ok {
            crate::c::sift_host_free(rec);
            return st;
        }
        let mut mask = 0u16;
        let mut flags = 1u8;
        if er.entries.is_null() || er.n_entries == 0 {
            mask |= 1u16 << SIFT_COLTAG_UNKNOWN;
        } else {
            for i in 0..er.n_entries as usize {
                let e = &*er.entries.add(i);
                let t = e.reserved;
                if t == SIFT_COLTAG_WIDE_BLOB {
                    flags |= 1u8 << 1;
                } else if t == 0 || t == SIFT_COLTAG_UNSURE || t > SIFT_COLTAG_ROOTKEY {
                    mask |= 1u16 << SIFT_COLTAG_UNKNOWN;
                } else {
                    mask |= 1u16 << t;
                    if t == SIFT_COLTAG_STRING {
                        let next_off = (*er.entries.add(i + 1)).payload_off;
                        let plen = next_off.wrapping_sub(e.payload_off);
                        if plen > 0 && plen <= SIFT_SHRED_DEFAULT_TEXT {
                            flags |= 1u8 << 2;
                        }
                    }
                }
            }
        }
        crate::f2::storage::granule::core::sift_exc_reader_close(&mut er);
        crate::c::sift_host_free(rec);
        *tag_mask_out = mask;
        *flags_out = flags;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2d_pin_open_scan_try(
    rel: *mut HostRel,
    desc: *const CPartDesc,
    part_id: u32,
    out_pin: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_pin = ptr::null_mut();
        let mut store = ptr::null();
        let st = sift_f2d_store_open_try(rel, &mut store, err);
        sift_pg_base::try_status!(st);
        let mut pin = ptr::null_mut();
        let st = crate::f2::storage::l0::gbuf::pin_cache::sift_r3_pin_open(
            rel,
            store.cast_mut(),
            desc,
            part_id,
            false,
            &mut pin,
            err,
        );
        sift_pg_base::try_status!(st);
        crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_mark_scan(pin);
        *out_pin = pin;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2d_pin_sync_growth(pin: *mut c_void) {
    unsafe {
        let p = &*pin.cast::<CSiftF2PartPin>();
        if !p.uncached {
            let mut eb = SiftErrBuf::default();
            let _ = crate::host::sift_rs_r3_cache_resync_context(p.cx, &mut eb);
            let mut ok = false;
            let st = crate::host::sift_rs_r3_cache_commit(&mut ok, &mut eb);
            if st != SiftStatus::Ok || !ok {
                crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_uncache(pin);
            }
        }
    }
}
pub unsafe fn sift_f2d_cache_adopt_and_commit(
    dcx: *mut HostMemCtx,
    parent: *mut HostMemCtx,
) -> bool {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let _ = crate::host::sift_rs_r3_cache_adopt_in(dcx, parent, &mut eb);
        let mut ok = false;
        let st = crate::host::sift_rs_r3_cache_commit(&mut ok, &mut eb);
        if st != SiftStatus::Ok || !ok {
            sift_r3_cache_delete_context(dcx);
            return false;
        }
        true
    }
}
pub unsafe fn sift_f2d_daymask_open_into(
    kept: *const c_void,
    len: u64,
    ngranules: u32,
    cx: *mut HostMemCtx,
    out_ptr: &mut *mut c_void,
) {
    unsafe {
        *out_ptr = ptr::null_mut();
        let mut dm: crate::f2::storage::meta::daymask::SiftDaymaskC = FromZeros::new_zeroed();
        let err_msg =
            crate::f2::storage::meta::daymask::sift_daymask_open(kept, len, ngranules, &mut dm);
        if err_msg.is_null() {
            let copy = pg_alloc(
                cx,
                core::mem::size_of::<crate::f2::storage::meta::daymask::SiftDaymaskC>(),
                false,
            )
            .cast::<crate::f2::storage::meta::daymask::SiftDaymaskC>();
            if !copy.is_null() {
                *copy = dm;
                *out_ptr = copy.cast();
            }
        }
    }
}
#[inline]
pub unsafe fn sift_f2d_xid_cache_snap_type(cache: *const c_void) -> c_int {
    unsafe {
        let snap = { *cache.cast::<*const sift_abi::HostSnap>() };
        let (mut snap_type, mut xmin) = (0, 0u32);
        sift_f2d_snap_info(snap, &mut snap_type, &mut xmin);
        snap_type
    }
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
    unsafe {
        let p = &*px.cast::<CPendDelIndexFull>();
        let ix = &*tix_entry.cast::<CSiftTidIndexEntry>();
        ix.tid_max >= p.tid_min && ix.tid_min <= p.tid_max && (ix.blk_bloom & p.blk_bloom) != 0
    }
}
#[inline]
pub unsafe fn sift_f2d_pdel_idx_has(px: *const c_void, tid: u64) -> bool {
    unsafe {
        let mut cur = px.cast::<CPendDelIndexFull>();
        while !cur.is_null() {
            let p = &*cur;
            if let Some(lookup) = p.lookup {
                return lookup(p.arg, tid);
            }
            let mut slot = ((tid.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 32) as u32 & p.mask;
            loop {
                let v = *p.htab.add(slot as usize);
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
}
#[inline]
pub unsafe fn sift_f2d_dv_cursor_init(dc: *mut c_void, dg: *const CDvGran) {
    unsafe {
        *dc.cast::<CDvCursor>() = CDvCursor { gran: dg, pos: 0 };
    }
}
#[inline]
pub unsafe fn sift_f2d_dv_cursor_find(dc: *mut c_void, row: c_int) -> *const CDvXmaxEntry {
    unsafe {
        let c = &mut *dc.cast::<CDvCursor>();
        if c.gran.is_null() {
            return ptr::null();
        }
        let (g, r) = (&*c.gran, row as u16);
        while c.pos < g.ndead && *g.rows.add(c.pos as usize) < r {
            c.pos += 1;
        }
        if c.pos == g.ndead || { *g.rows.add(c.pos as usize) } != r {
            return ptr::null();
        }
        g.xmax.add(c.pos as usize)
    }
}
/* ---- Point dir & prune Rust hooks (formerly in f2_storage_pg_prune.c) ---- */
#[inline]
pub unsafe fn sift_f2d_limit_point_comp() -> c_int {
    unsafe { crate::c::sift_host_limit_get(c"point_comp".as_ptr(), 4) as i32 }
}
#[inline]
pub unsafe fn sift_f2d_limit_point_cols() -> c_int {
    unsafe { crate::c::sift_host_limit_get(c"point_cols".as_ptr(), 16) as i32 }
}
pub unsafe fn sift_f2d_strinfo_append_zeros_try(
    out: *mut c_void,
    n: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    static ZEROS: [u8; 256] = [0u8; 256];
    let mut rem = n.max(0) as usize;
    while rem > 0 {
        let take = rem.min(ZEROS.len());
        let st = unsafe { crate::c::sift_host_stringinfo_append(out, ZEROS.as_ptr(), take, err) };
        sift_pg_base::try_status!(st);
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::core::sift_rs_granule_point_ints(
                v.cast(),
                col,
                rows,
                n,
                vals,
                isnull,
            )
        })
    }
}
#[inline]
pub unsafe fn sift_f2d_granule_point_strs_try(
    v: *const c_void,
    col: c_int,
    rows: *const u16,
    n: u16,
    cells: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::codes::sift_rs_granule_point_strs(
                v.cast(),
                col,
                rows,
                n,
                cells.cast(),
            )
        })
    }
}
pub unsafe fn sift_f2d_pack_prefix(
    v: i64,
    is_null: bool,
    successor: bool,
    flags: u32,
    out: *mut u8,
) -> bool {
    unsafe {
        use sift_pg_core::sys::root::range::{
            SiftBound, sift_bound_clear, sift_bound_pack, sift_bound_prefix_next,
            sift_bound_push_key_i64, sift_bound_push_key_null,
        };
        let mut b: SiftBound = FromZeros::new_zeroed();
        let mut next: SiftBound = FromZeros::new_zeroed();
        sift_bound_clear(&mut b);
        if is_null {
            let _ = sift_bound_push_key_null(&mut b, flags);
        } else {
            let _ = sift_bound_push_key_i64(&mut b, v, flags);
        }
        if successor && !(sift_bound_prefix_next(&b, &mut next)) {
            return false;
        }
        sift_bound_pack(if successor { &next } else { &b }, out);
        true
    }
}
pub use crate::f2::storage::root::entry::sift_rs_f2_key_trusted_gen as sift_f2d_key_trusted_gen_try;
pub unsafe fn sift_f2d_row_key_prefix_next(
    spec: *const c_void,
    cells: *const c_void,
    lo_out: *mut u8,
    hi_out: *mut u8,
    has_hi_out: &mut bool,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        use sift_pg_core::sys::root::range::{
            SiftBound, sift_bound_pack, sift_bound_prefix_next, sift_bound_unpack,
        };
        *ok_out = false;
        *has_hi_out = false;
        let st = crate::f2::storage::l0::rowbuf::sift_r3_row_key(
            spec.cast(),
            cells.cast(),
            0,
            false,
            lo_out,
            err,
        );
        sift_pg_base::try_status!(st);
        if *lo_out != 0 {
            let mut prefix: SiftBound = FromZeros::new_zeroed();
            let mut next: SiftBound = FromZeros::new_zeroed();
            if !(sift_bound_unpack(lo_out, &mut prefix)) {
                let msg = b"sift: invalid row key prefix\0";
                (*err).status = SiftStatus::ErrCorruptIndex as u32;
                (*err).msg_len = (msg.len() - 1) as u32;
                sift_pg_base::guard::write_slice((*err).msg.as_mut_ptr(), msg.as_ref());
                return SiftStatus::ErrCorruptIndex;
            }
            let has_hi = sift_bound_prefix_next(&prefix, &mut next);
            *has_hi_out = has_hi;
            if has_hi {
                sift_bound_pack(&next, hi_out);
            }
            *ok_out = true;
        }
        SiftStatus::Ok
    }
}
#[inline]
pub unsafe fn sift_f2d_mf_leaf_search(entries: *const c_void, n: c_int, key: *const u8) -> c_int {
    unsafe { crate::f2::manifest::ops::sift_rs_mf_leaf_search(entries.cast(), n, key) }
}
pub unsafe fn sift_f2d_key_bound_image(
    image: *const u8,
    bound_flags: *const u8,
    nbound_keys: c_int,
    upper: bool,
    out: *mut u8,
) {
    unsafe {
        use crate::f2::consts::SIFT_KEY_BYTES_MAX;
        use crate::f2::consts::SIFT_KEYCOL_DESC;
        use crate::f2::storage::meta::key_enc::{SiftKeyValC, sift_key_enc_val};
        use sift_pg_base::abi::consts_shared::SIFT_KK_INT8;
        use sift_pg_core::sys::root::range::{SiftBound, sift_bound_comp, sift_bound_unpack};
        let mut bound: SiftBound = FromZeros::new_zeroed();
        let mut len = 0usize;
        if sift_bound_unpack(image, &mut bound) {
            let nk = (bound.ncomp as usize).min(nbound_keys.max(0) as usize);
            for k in 0..nk {
                let mut v = SiftKeyValC {
                    p: ptr::null(),
                    len: 0,
                    i: 0,
                    f: 0.0,
                    isnull: false,
                };
                let flags = *bound_flags.add(k);
                let c = sift_f2_wire::key_marks::enc::SiftKeyCol {
                    kind: SIFT_KK_INT8,
                    flags,
                };
                let comp = sift_bound_comp(&bound, k as u32, &mut v.i);
                v.isnull = comp == sift_col_am::range::SiftComp::Null;
                if (flags & SIFT_KEYCOL_DESC) != 0 {
                    v.i = !v.i;
                }
                len += sift_key_enc_val(
                    &c,
                    &v,
                    out.add(len),
                    (SIFT_KEY_BYTES_MAX - len) as u32,
                    ptr::null_mut(),
                ) as usize;
            }
        }
        let fill = if upper { 0xFFu8 } else { 0u8 };
        if len < SIFT_KEY_BYTES_MAX {
            ptr::write_bytes(out.add(len), fill, SIFT_KEY_BYTES_MAX - len);
        }
    }
}
#[inline]
pub unsafe fn sift_f2d_cfilt_compile(
    cf: *mut c_void,
    col_def: *const c_void,
    pred: *const crate::f2::storage::abi::base::CColPred,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        crate::f2::storage::granule::filter::sift_r3_cfilt_compile(
            cf.cast(),
            col_def.cast(),
            pred,
            &mut ok,
            &mut eb,
        )
    };
    st == SiftStatus::Ok && ok
}
#[inline]
pub unsafe fn sift_f2d_cdi_exceptions_try(
    cd: *const c_void,
    base: *const crate::f2::storage::abi::base::CVariantExcSummary,
    nbase: c_int,
    leaves: *const bool,
    ncols: c_int,
    out_n: *mut c_int,
    out_ptr: *mut *const crate::f2::storage::abi::base::CVariantExcSummary,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::manifest::col_delta_idx::patch::exports::sift_rs_cdi_exceptions(
            cd.cast(),
            base.cast(),
            nbase,
            leaves,
            ncols,
            out_n,
            out_ptr.cast(),
        )
    }
}
pub unsafe fn sift_f2d_elem_dict_none_try(
    index: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    pred: *const crate::f2::storage::abi::base::CColPred,
    none_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        use crate::f2::consts::SIFT_DICT_KIND_STR;
        const SIFT_COL_CMP_EXT_MIN: i32 = 100;
        *none_out = false;
        let p = &*pred;
        let mut d = ptr::null();
        let st = crate::f2::storage::granule::part::read_exports::sift_r3_part_dict_load(
            index,
            part,
            p.col,
            SIFT_DICT_KIND_STR,
            &mut d,
            err,
        );
        if st != SiftStatus::Ok || d.is_null() {
            return st;
        }
        if p.op >= SIFT_COL_CMP_EXT_MIN || crate::host::sift_f2_collation_undecided(pred.cast()) {
            return SiftStatus::Ok;
        }
        let dr = &*d;
        let mut dc = ptr::null_mut();
        let st = crate::f2::storage::granule::filter::sift_r3_dict_pred_prepare(
            pred, dr.n, dr.off, dr.bytes, &mut dc, err,
        );
        sift_pg_base::try_status!(st);
        if !dc.is_null() {
            let dcr = &*dc;
            *none_out = dcr.n_matches + dcr.n_maybe == 0;
        }
        SiftStatus::Ok
    }
}
#[inline]
pub unsafe fn sift_f2d_zone_verdict_try(
    col_def: *const c_void,
    pred: *const crate::f2::storage::abi::base::CColPred,
    z: *const crate::f2::storage::abi::granule::CZone,
    nrows: u32,
    exc: bool,
    pset: *mut c_void,
    out_v: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let v = unsafe {
        crate::f2::storage::l0::zone_verdict::sift_f2_zone_verdict(
            col_def.cast(),
            pred.cast(),
            z.cast(),
            nrows,
            exc,
            pset.cast(),
        )
    };
    *out_v = v as i32;
    Ok(())
}
#[inline]
pub fn sift_f2d_skip_kind_is_bloom(kind: c_int) -> bool {
    kind == 4 || kind == 5
}
#[inline]
pub unsafe fn sift_f2d_granule_filter_live_try(
    v: *const c_void,
    cp: *const c_void,
    live: *const u64,
    out_mask: *mut u64,
    res_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::granule::filter::sift_r3_granule_filter_compressed_live(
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
    rel: *mut HostRel,
    n_out: &mut c_int,
    ents_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut mr: crate::f2::storage::abi::structs::CSiftManifestRead = FromZeros::new_zeroed();
        let st = crate::f2::storage::root::pg_prims::sift_f2_pg_mf_read_range_try(
            rel,
            ptr::null(),
            ptr::null(),
            &mut mr,
            err,
        );
        if st == SiftStatus::Ok {
            *n_out = mr.n;
            *ents_out = mr.entries.cast();
        }
        st
    }
}
