//! Format 2 index host vtable callbacks (`f2_coldelta_pg_host.c`) and
//! chain-overflow fallback restoration (`f2_coldelta_pg_fallback.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_types::{CSiftColDeltaPatch, CSiftColDeltaStage};
use crate::f2_storage::col_delta::{
    CD_ATT_TID_REMAP, CD_COMPAT_NATIVE_MVCC, CMetaCommon, check_interrupts, run_pg,
    sift_cd_pg_col_info, sift_cd_pg_host_load_info_try, sift_cd_pg_part_spec_clone_try,
    sift_cd_pg_restore_close_try, sift_cd_pg_restore_open_try, sift_cd_pg_restore_step_try,
    sift_cd_pg_vis_filter,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2Rel, CSiftF2Store, CSiftPartSpec,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::flip7_core_root::col_jsonb::sift_col_shred_reset_keys;
use crate::r3_f2_fm_ffi::col_delta_core::sift_col_delta_decode_col;
use crate::r3_f2_gp_ffi::l0_ffi::CStageBy;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_r3_stage_get;
use crate::r3_f2_gp_ffi::l0_ffi::stage_part::sift_r3_stage_pop_update;
use crate::r3_f2_pc_ffi::pg_alloc_in;

/// # Safety
/// Caller upholds `SiftF2HostOps.filter_granule_vis` invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_host_filter_vis(
    vis_ctx: *mut c_void,
    tidx: *const c_void,
    tids: *const u64,
    nrows: u16,
    sel_mask: *mut u64,
) -> u16 {
    // SAFETY: delegates to thin PG visibility filter leaf.
    unsafe { sift_cd_pg_vis_filter(vis_ctx, tidx, tids, nrows, sel_mask) }
}

/// # Safety
/// Caller upholds `SiftF2HostOps.needs_heap_vet` invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_host_needs_vet(
    _store: *const CSiftF2Store,
    meta: *const CMetaCommon,
) -> bool {
    // SAFETY: `meta` points to valid `SiftColMetaPageData`.
    unsafe { ((*meta).compat_flags & CD_COMPAT_NATIVE_MVCC) == 0 }
}

fn copy_in_cx(cx: *mut c_void, src: *const u8, len: usize) -> Result<*mut u8, SiftError> {
    if src.is_null() {
        return Ok(ptr::null_mut());
    }
    let dst = pg_alloc_in(cx, len, false)?;
    if len > 0 {
        // SAFETY: `dst` has at least `len` writable bytes; `src` has `len` readable bytes.
        unsafe { ptr::copy_nonoverlapping(src, dst, len) };
    }
    Ok(dst)
}

fn dup_cstr_in_cx(cx: *mut c_void, src: *const c_char) -> Result<*mut c_char, SiftError> {
    let bytes = if src.is_null() {
        b"".as_slice()
    } else {
        // SAFETY: `src` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(src) }.to_bytes()
    };
    let dst = pg_alloc_in(cx, bytes.len() + 1, true)?;
    if !bytes.is_empty() {
        // SAFETY: `dst` has `bytes.len() + 1` bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
    }
    Ok(dst.cast::<c_char>())
}

unsafe fn host_load_options_impl(
    rel: *mut c_void,
    s: *mut CSiftF2Store,
    cx: *mut c_void,
) -> Result<(), SiftError> {
    let mut r_raw: *const c_void = ptr::null();
    let mut f_raw: *const CSiftF2Rel = ptr::null();
    let mut skip_s: *const c_char = ptr::null();
    let mut tslice_s: *const c_char = ptr::null();
    let mut track = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_cd_pg_host_load_info_try` wraps PG reloption lookups in `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_host_load_info_try(
            rel,
            cx,
            &mut r_raw,
            &mut f_raw,
            &mut skip_s,
            &mut tslice_s,
            &mut track,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut schema: *const CSiftColSchema = ptr::null();
    // SAFETY: `r_raw` is valid `SiftColRel`.
    unsafe {
        sift_cd_pg_col_info(
            ptr::null_mut(),
            r_raw,
            0,
            ptr::null_mut(),
            &mut schema,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    // SAFETY: `s`, `f_raw`, and `schema` are valid pointers.
    let (st_ref, f) = unsafe { (&mut *s, &*f_raw) };
    let empty = dup_cstr_in_cx(cx, ptr::null())?;
    st_ref.opts.key_order = empty;
    st_ref.opts.paths = empty;
    st_ref.opts.compression = empty;
    st_ref.opts.scope = empty;
    st_ref.opts.connect = empty;
    st_ref.opts.preagg = empty;
    st_ref.opts.sketches = empty;
    st_ref.opts.skip_index = dup_cstr_in_cx(cx, skip_s)?;
    st_ref.opts.time_slice = dup_cstr_in_cx(cx, tslice_s)?;
    st_ref.opts.auto_maint = true;
    st_ref.opts.vacuum_truncate = true;
    st_ref.opts.track_changes = track;
    st_ref.host_data = r_raw.cast_mut();
    st_ref.schema = schema.cast_mut();
    st_ref.ncols = f.ncols;
    let nc = f.ncols.max(0) as usize;
    st_ref.kinds = copy_in_cx(cx, f.kinds.cast(), nc * core::mem::size_of::<i32>())?.cast();
    st_ref.hints = copy_in_cx(cx, f.hints, nc)?;
    st_ref.scales = copy_in_cx(cx, f.scales, nc)?;
    st_ref.parent = copy_in_cx(cx, f.parent.cast(), nc * core::mem::size_of::<i16>())?.cast();
    st_ref.has_groups = f.has_groups;
    st_ref.time_unit = f.time_unit;
    st_ref.epoch_kind = f.epoch_kind;
    st_ref.epoch_mult = f.epoch_mult;

    let natts = st_ref.natts.max(0) as usize;
    let att_first =
        pg_alloc_in(cx, (natts + 1) * core::mem::size_of::<c_int>(), false)?.cast::<c_int>();
    let leaf_attno = pg_alloc_in(cx, nc.max(1) * core::mem::size_of::<i16>(), false)?.cast::<i16>();
    for a in 0..=natts {
        // SAFETY: `att_first` has `natts + 1` elements.
        unsafe { *att_first.add(a) = -1 };
    }
    for i in (0..nc).rev() {
        // SAFETY: `schema` has `nc` columns.
        let a = unsafe { (*(*schema).cols.add(i)).attno } as usize;
        let mut is_json = false;
        // SAFETY: reads `r->json[a]`.
        unsafe {
            sift_cd_pg_col_info(
                ptr::null_mut(),
                r_raw,
                a as c_int,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut is_json,
            );
            *leaf_attno.add(i) = a as i16;
            *att_first.add(a) = i as c_int;
        }
        st_ref.has_jsonb = st_ref.has_jsonb || is_json;
    }
    st_ref.att_first = att_first;
    st_ref.leaf_attno = leaf_attno;

    st_ref.key_leaf = copy_in_cx(cx, f.key_leaf.cast(), nc * core::mem::size_of::<bool>())?.cast();
    st_ref.key_len = copy_in_cx(cx, f.key_len.cast(), nc * core::mem::size_of::<u16>())?.cast();
    st_ref.key_attno = copy_in_cx(cx, f.key_attno.cast(), nc * core::mem::size_of::<i16>())?.cast();
    let key_name = pg_alloc_in(cx, nc.max(1) * core::mem::size_of::<*const c_char>(), true)?
        .cast::<*const c_char>();
    for i in 0..nc {
        // SAFETY: `f.key` and `f.key_len` have `nc` elements.
        let kptr = unsafe { *f.key.add(i) };
        if !kptr.is_null() {
            // SAFETY: `f.key_len[i]` is byte length of key string.
            let klen = unsafe { *f.key_len.add(i) } as usize;
            let buf = pg_alloc_in(cx, klen + 1, true)?;
            // SAFETY: copies `klen` bytes into NUL-terminated buffer.
            unsafe {
                ptr::copy_nonoverlapping(kptr.cast::<u8>(), buf, klen);
                *key_name.add(i) = buf.cast::<c_char>();
            }
        }
    }
    st_ref.key_name = key_name;
    st_ref.has_keys = f.has_keys;
    st_ref.nkey = f.nkey;
    st_ref.key_cols = f.key_cols;

    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: clones `SiftPartSpec` options into `cx` under `SIFT_HOST_TRY`.
    let st2 = unsafe { sift_cd_pg_part_spec_clone_try(&f.spec, cx, &mut st_ref.spec, &mut eb2) };
    if st2 != SiftStatus::Ok {
        return Err(err_from_buf(st2, &eb2));
    }
    st_ref.spec.kinds = st_ref.kinds;
    st_ref.spec.hints = st_ref.hints;
    st_ref.spec.scales = st_ref.scales;
    st_ref.spec.sort_cols = st_ref.key_cols.as_mut_ptr();
    st_ref.spec.key_leaf = if st_ref.has_keys {
        st_ref.key_leaf
    } else {
        ptr::null_mut()
    };
    st_ref.spec.parent = if st_ref.has_groups {
        st_ref.parent
    } else {
        ptr::null_mut()
    };
    Ok(())
}

/// # Safety
/// Caller upholds `SiftF2HostOps.load_options` invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_host_load_options(
    rel: *mut c_void,
    s: *mut CSiftF2Store,
    cx: *mut c_void,
) {
    run_pg(rel, || {
        // SAFETY: caller upholds valid `rel`, `s`, `cx`.
        unsafe { host_load_options_impl(rel, s, cx) }
    });
}

/// # Safety
/// Caller upholds `SiftF2HostOps.reset_shred_keys` invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_host_reset_shred(
    rel: *mut c_void,
    _store: *const CSiftF2Store,
) {
    let mut shred: *mut c_void = ptr::null_mut();
    // SAFETY: reads `sift_col_rel(rel)->shred` and resets keys in Rust.
    unsafe {
        sift_cd_pg_col_info(
            rel,
            ptr::null(),
            0,
            &mut shred,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        sift_col_shred_reset_keys(shred.cast());
    }
}

/// # Safety
/// Caller upholds `SiftF2HostOps.key_leaf` invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_host_key_leaf(
    s: *const CSiftF2Store,
    attno: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    if s.is_null() || key.is_null() || len < 0 {
        return -1;
    }
    // SAFETY: `s` is a valid store; `key` has `len` readable bytes.
    let (st, want) = unsafe {
        (
            &*s,
            core::slice::from_raw_parts(key.cast::<u8>(), len as usize),
        )
    };
    for c in 0..st.ncols.max(0) as usize {
        // SAFETY: `key_leaf`, `key_attno`, `key_len`, `key_name` have `st.ncols` entries.
        unsafe {
            if *st.key_leaf.add(c)
                && (*st.key_attno.add(c) as c_int) == attno
                && (*st.key_len.add(c) as usize) == want.len()
            {
                let kp = *st.key_name.add(c);
                if !kp.is_null() && core::slice::from_raw_parts(kp.cast::<u8>(), want.len()) == want
                {
                    return c as c_int;
                }
            }
        }
    }
    -1
}

unsafe fn record_new_tid(rec: *const u8) -> Result<u64, SiftError> {
    // SAFETY: `rec` starts with a 32-byte `SiftColDeltaEntryHdr`.
    let h = unsafe { ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()) };
    let mut p = unsafe { rec.add(core::mem::size_of::<SiftColDeltaEntryHdr>()) };
    let end = unsafe { rec.add(h.rec_bytes as usize) };
    let mut patch = CSiftColDeltaPatch::default();
    for _ in 0..h.ncols {
        // SAFETY: `sift_col_delta_decode_col` decodes within `[p, end)`.
        p = unsafe { sift_col_delta_decode_col(p, end, &mut patch) };
        if p.is_null() {
            return Err(SiftError::invariant("invalid staged column delta record"));
        }
        if patch.attnum == CD_ATT_TID_REMAP {
            return Ok(patch.val);
        }
    }
    Err(SiftError::invariant(
        "staged column delta record missing TID remap",
    ))
}

struct RestoreGuard {
    rc: *mut c_void,
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        if !self.rc.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: closes PG executor state and heap relation.
            let _ = unsafe { sift_cd_pg_restore_close_try(self.rc, &mut eb) };
            self.rc = ptr::null_mut();
        }
    }
}

unsafe fn restore_rows_impl(
    index: *mut c_void,
    st: *mut c_void,
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    mut lo: c_int,
    hi: c_int,
) -> Result<(), SiftError> {
    let mut rc = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: opens heap/executor state under `SIFT_HOST_TRY`.
    let open_st = unsafe { sift_cd_pg_restore_open_try(index, &mut rc, &mut eb) };
    if open_st != SiftStatus::Ok {
        return Err(err_from_buf(open_st, &eb));
    }
    let guard = RestoreGuard { rc };
    while cd.is_null() || lo < hi {
        check_interrupts()?;
        let (new_tid, old_tid, by) = if cd.is_null() {
            let mut ntid = 0u64;
            // SAFETY: `CStageBy` is POD.
            let mut by: CStageBy = unsafe { zeroed() };
            let mut popped = false;
            let mut pop_eb = SiftErrBuf::zeroed();
            // SAFETY: pops next update from Rust stage.
            let pst = unsafe {
                sift_r3_stage_pop_update(st, &mut ntid, &mut by, &mut popped, &mut pop_eb)
            };
            if pst != SiftStatus::Ok {
                return Err(err_from_buf(pst, &pop_eb));
            }
            if !popped {
                break;
            }
            (ntid, 0u64, by)
        } else {
            // SAFETY: `ord[lo]` indexes `cd.items`.
            let idx = unsafe { *ord.add(lo as usize) } as usize;
            lo += 1;
            // SAFETY: `cd` is non-null and `idx` is in bounds.
            let it = unsafe { &*(*cd).items.add(idx) };
            if it.rec.is_null() {
                continue;
            }
            // SAFETY: `it.rec` points to valid entry header.
            let h = unsafe { ptr::read_unaligned(it.rec.cast::<SiftColDeltaEntryHdr>()) };
            let old_tid = ((h.tid_blk as u64) << 16) | (h.tid_off as u64);
            let new_tid = unsafe { record_new_tid(it.rec)? };
            let by = CStageBy {
                xid: h.xmin,
                cid: h.cid,
                sub: it.subxid,
                ..Default::default()
            };
            (new_tid, old_tid, by)
        };
        let mut step_eb = SiftErrBuf::zeroed();
        // SAFETY: fetches heap row and stages index insert (+ optional delete) under `SIFT_HOST_TRY`.
        let sst = unsafe {
            sift_cd_pg_restore_step_try(
                guard.rc,
                st,
                new_tid,
                old_tid,
                !cd.is_null(),
                by,
                &mut step_eb,
            )
        };
        if sst != SiftStatus::Ok {
            return Err(err_from_buf(sst, &step_eb));
        }
    }
    Ok(())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_restore_updates`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_restore_updates(index: *mut c_void, st: *mut c_void) {
    run_pg(index, || {
        // SAFETY: caller guarantees valid `index` and `st`.
        unsafe { restore_rows_impl(index, st, ptr::null(), ptr::null(), 0, 0) }
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_fallback`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_fallback(
    index: *mut c_void,
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
) {
    run_pg(index, || {
        let mut f_ptr: *const CSiftF2Rel = ptr::null();
        // SAFETY: reads `sift_f2_rel(index)` and fetches stage via Rust `sift_r3_stage_get`.
        unsafe {
            sift_cd_pg_col_info(
                index,
                ptr::null(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut f_ptr,
                ptr::null_mut(),
            );
            let mut st_ptr = ptr::null_mut();
            let mut seb = SiftErrBuf::zeroed();
            let gs = sift_r3_stage_get(
                index,
                (&(*f_ptr).spec as *const CSiftPartSpec).cast(),
                &mut st_ptr,
                &mut seb,
            );
            if gs != SiftStatus::Ok {
                return Err(err_from_buf(gs, &seb));
            }
            restore_rows_impl(index, st_ptr, cd, ord, lo, hi)
        }
    });
}
