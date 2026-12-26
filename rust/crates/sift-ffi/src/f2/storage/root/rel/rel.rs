//! Format 2 relation leaf metadata, row/key conversion, and L0 staging
//! (replaces `src/host_pg/f2_root_pg_rel.c`).

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_GRANULE_ROWS, SIFT_KEY_ORDER_MAX};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::rel_view::{
    TimeLeafMetaC, cell_tag, def_hint, def_kind, def_map_key, def_top_key, parse_skip_decl,
    select_time_leaves,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::abi_structs::CSiftPartSpec;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_alloc_in_try,
};
use crate::f2d_storage_ffi::pg_prims::mf_read_range;
use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_f2_pc_ffi::{pg_mcxt_reset, pg_rs_call, pg_rs_call_out};
use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLTAG_ARRAY, SIFT_COLTAG_OBJECT};

use crate::f2::storage::abi::consts::SIFT_STAGE_HEAP_REFS;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftCell {
    pub isnull: bool,
    pub tag: u8,
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
    pub xp: *const c_char,
    pub xplen: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Rel {
    pub ncols: c_int,
    pub kinds: *mut i32,
    pub hints: *mut u8,
    pub scales: *mut u8,
    pub key_cols: [u16; SIFT_KEY_ORDER_MAX],
    pub nkey: c_int,
    pub parent: *mut i16,
    pub key_leaf: *mut bool,
    pub key: *mut *const c_char,
    pub key_len: *mut u16,
    pub key_attno: *mut i16,
    pub has_keys: bool,
    pub has_groups: bool,
    pub time_unit: [i64; 2],
    pub epoch_kind: c_int,
    pub epoch_mult: u32,
    pub kll: *mut c_void,
    pub spec: CSiftPartSpec,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct CColDefInfo {
    pub(super) id: i16,
    pub(super) parent: i16,
    pub(super) kind: u8,
    pub(super) store: u8,
    pub(super) flags: u16,
    pub(super) attno: i16,
    pub(super) col_type: u8,
    pub(super) scale: u8,
    pub(super) lanes: u8,
    pub(super) lane: u8,
    pub(super) has_kinds: bool,
    pub(super) is_present: bool,
    pub(super) name: *const c_char,
    pub(super) path: *const c_char,
    pub(super) typid: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CColValue {
    isnull: bool,
    overflow: bool,
    tag: u8,
    i_or_f_or_s: u64,
    len: u32,
    xp: *const c_char,
    xplen: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftStageBy {
    pub xid: u32,
    pub cid: u32,
    pub subxid: u32,
    pub provisional: bool,
    pub unchanged: bool,
    pub row_bounds: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct CRelBuildCtx {
    pub(super) cached: *mut CSiftF2Rel,
    pub(super) indexcxt: *mut c_void,
    pub(super) ncols: c_int,
    pub(super) schema_ncols: c_int,
    pub(super) nscope: c_int,
    pub(super) scope_time_leaf: c_int,
    pub(super) preagg: bool,
    pub(super) preagg_decl: *const c_void,
    pub(super) kll_ptr: *mut c_void,
    pub(super) ko_n: c_int,
    pub(super) ko_flags: [u8; SIFT_KEY_ORDER_MAX],
    pub(super) ko_names: [*const c_char; SIFT_KEY_ORDER_MAX],
    pub(super) rel_name: *const c_char,
    pub(super) skip_opt: *const c_char,
    pub(super) epoch_kind: c_int,
    pub(super) epoch_mult: u32,
}

thread_local! {
    static STAGE_SCRATCH: RefCell<(Vec<CSiftCell>, Vec<*mut CSiftCell>)> =
        const { RefCell::new((Vec::new(), Vec::new())) };
}

use super::prims::{
    sift_f2s3_rel_build_finish_try, sift_f2s3_rel_build_prep_try, sift_f2s3_rel_def_info,
    sift_f2s3_rel_holds_check_try, sift_f2s3_rel_href_bounds_try, sift_f2s3_rel_key_of_try,
    sift_f2s3_rel_make_row_try, sift_f2s3_rel_schema_col_info, sift_f2s3_rel_scope_key_order_try,
    sift_f2s3_rel_spec_sizes, sift_f2s3_rel_stage_add_try, sift_f2s3_rel_stage_prep_try,
    sift_f2s3_rel_val_info,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_def_kind(d: *const c_void) -> i32 {
    let mut info = CColDefInfo::default();
    unsafe { sift_f2s3_rel_def_info(d, &mut info) };
    def_kind(info.store)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_def_hint(d: *const c_void) -> u8 {
    let mut info = CColDefInfo::default();
    unsafe { sift_f2s3_rel_def_info(d, &mut info) };
    def_hint(
        info.store,
        info.col_type,
        info.lanes,
        info.flags,
        info.has_kinds,
        info.is_present,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_key_order(
    index: *mut c_void,
    r: *const c_void,
) -> *const c_char {
    unsafe {
        pg_rs_call_out(index, ptr::null(), |out, eb| {
            sift_f2s3_rel_scope_key_order_try(index, r, out, eb)
        })
    }
}

fn def_top_key_info(info: &CColDefInfo) -> Option<(usize, usize)> {
    if info.path.is_null() {
        return None;
    }
    let p_bytes = unsafe { CStr::from_ptr(info.path) }.to_bytes();
    let n_bytes = if info.name.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(info.name) }.to_bytes())
    };
    def_top_key(info.parent, info.lane, info.flags, n_bytes, p_bytes)
}

fn def_map_key_info(info: &CColDefInfo) -> bool {
    if info.path.is_null() {
        return false;
    }
    let p_bytes = unsafe { CStr::from_ptr(info.path) }.to_bytes();
    def_map_key(info.parent, p_bytes)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_def_top_key(
    d: *const c_void,
    key: *mut *const c_char,
    len: *mut c_int,
) -> bool {
    let mut info = CColDefInfo::default();
    unsafe { sift_f2s3_rel_def_info(d, &mut info) };
    if let Some((off, klen)) = def_top_key_info(&info) {
        unsafe {
            *key = info.path.add(off);
            *len = klen as c_int;
        }
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_def_map_key(d: *const c_void) -> bool {
    let mut info = CColDefInfo::default();
    unsafe { sift_f2s3_rel_def_info(d, &mut info) };
    def_map_key_info(&info)
}

unsafe fn alloc_in(cx: *mut c_void, bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_tail_mcxt_alloc_in_try(cx, bytes.max(1), zero, &mut out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rel(index: *mut c_void) -> *mut CSiftF2Rel {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut ctx = CRelBuildCtx::default();
                let mut defs_ptr = ptr::null_mut();
                let mut is_json_ptr = ptr::null_mut();
                let st = sift_f2s3_rel_build_prep_try(
                    index,
                    &mut ctx,
                    &mut defs_ptr,
                    &mut is_json_ptr,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if !ctx.cached.is_null() {
                    *out = ctx.cached;
                    return Ok(());
                }
                let cx = ctx.indexcxt;
                let n = usize::try_from(ctx.ncols).unwrap_or(0);
                let snc = usize::try_from(ctx.schema_ncols).unwrap_or(0);
                let defs = opt_slice(defs_ptr, snc);
                let is_json = opt_slice(is_json_ptr, snc);

                let f = alloc_in(cx, size_of::<CSiftF2Rel>(), true)?.cast::<CSiftF2Rel>();
                let fr = &mut *f;
                fr.ncols = ctx.ncols;
                fr.kinds = alloc_in(cx, n.max(1) * size_of::<i32>(), false)?.cast();
                fr.hints = alloc_in(cx, n.max(1), false)?.cast();
                fr.scales = alloc_in(cx, n.max(1), false)?.cast();
                fr.parent = alloc_in(cx, n.max(1) * size_of::<i16>(), false)?.cast();
                fr.key_leaf = alloc_in(cx, n.max(1), true)?.cast();
                fr.key = alloc_in(cx, n.max(1) * size_of::<*const c_char>(), true)?.cast();
                fr.key_len = alloc_in(cx, n.max(1) * size_of::<u16>(), true)?.cast();
                fr.key_attno = alloc_in(cx, n.max(1) * size_of::<i16>(), true)?.cast();
                let mut map_key: *mut bool = ptr::null_mut();

                for (i, d) in defs.iter().enumerate().take(n) {
                    *fr.parent.add(i) = d.parent;
                    fr.has_groups |= d.kind == SIFT_COLK_GROUP;
                    if is_json[i]
                        && let Some((off, klen)) = def_top_key_info(d)
                    {
                        *fr.key_leaf.add(i) = true;
                        *fr.key.add(i) = d.path.add(off);
                        *fr.key_len.add(i) = klen as u16;
                        *fr.key_attno.add(i) = d.attno;
                        fr.has_keys = true;
                    }
                    if def_map_key_info(d) {
                        if map_key.is_null() {
                            map_key = alloc_in(cx, n.max(1), true)?.cast();
                        }
                        *map_key.add(i) = true;
                    }
                    *fr.kinds.add(i) = def_kind(d.store);
                    *fr.hints.add(i) = def_hint(
                        d.store,
                        d.col_type,
                        d.lanes,
                        d.flags,
                        d.has_kinds,
                        d.is_present,
                    );
                    *fr.scales.add(i) = d.scale;
                }
                let nk = usize::try_from(ctx.ko_n)
                    .unwrap_or(0)
                    .min(SIFT_KEY_ORDER_MAX);
                fr.nkey = nk as c_int;
                for k in 0..nk {
                    let nm_p = ctx.ko_names[k];
                    let nm = CStr::from_ptr(nm_p).to_bytes();
                    let mut found: i32 = -1;
                    for (i, d) in defs.iter().enumerate() {
                        if !d.path.is_null()
                            && *d.path == 0
                            && !d.name.is_null()
                            && CStr::from_ptr(d.name).to_bytes() == nm
                        {
                            let key_ok = d.lanes <= 1
                                && d.kind == 1 // SIFT_COLK_SCALAR
                                && (d.store == 1 // SIFT_COLS_INT
                                    || (d.store == 4 // SIFT_COLS_STR
                                        && d.lane == 0
                                        && d.parent < 0
                                        && (d.flags & 0x0063) == 0 // LOSSY | ASTEXT | DERIVED
                                        && matches!(d.typid, 25 | 1043 | 2950)));
                            found = if key_ok { i as i32 } else { -2 };
                            break;
                        }
                    }
                    let nm_s = CStr::from_ptr(nm_p).to_string_lossy();
                    if found == -2 {
                        let rn = CStr::from_ptr(ctx.rel_name).to_string_lossy();
                        return Err(SiftError::InvalidParam {
                            msg: format!(
                                "key_order column \"{nm_s}\" of index \"{rn}\" is not an integer, date, timestamp, boolean, text, uuid or numeric(p <= 18, s) column"
                            ),
                        });
                    }
                    if found < 0 {
                        return Err(SiftError::InvalidParam {
                            msg: format!(
                                "invalid key_order option \"{nm_s}\": column \"{nm_s}\" is not a column of the index"
                            ),
                        });
                    }
                    fr.key_cols[k] = found as u16;
                }

                let mut skip_decl: *mut u8 = ptr::null_mut();
                if !ctx.skip_opt.is_null() {
                    let opt_str = CStr::from_ptr(ctx.skip_opt).to_str().unwrap_or("");
                    if !opt_str.is_empty() {
                        let names: Vec<Option<&str>> = defs
                            .iter()
                            .take(n)
                            .map(|d| {
                                if d.name.is_null() {
                                    None
                                } else {
                                    CStr::from_ptr(d.name).to_str().ok()
                                }
                            })
                            .collect();
                        let elig: Vec<bool> = defs
                            .iter()
                            .take(n)
                            .map(|d| {
                                !d.path.is_null()
                                    && *d.path == 0
                                    && d.lane == 0
                                    && !d.name.is_null()
                            })
                            .collect();
                        match parse_skip_decl(opt_str, &names, &elig) {
                            Ok(Some(v)) => {
                                skip_decl = alloc_in(cx, v.len().max(1), true)?.cast();
                                ptr::copy_nonoverlapping(v.as_ptr(), skip_decl, v.len());
                            }
                            Ok(None) => {}
                            Err(msg) => return Err(SiftError::InvalidParam { msg }),
                        }
                    }
                }

                let metas: Vec<TimeLeafMetaC> = defs
                    .iter()
                    .map(|d| {
                        let empty = !d.path.is_null() && *d.path == 0;
                        TimeLeafMetaC {
                            parent: d.parent,
                            flags: d.flags,
                            store: d.store,
                            lanes: d.lanes,
                            lane: d.lane,
                            kind: d.kind,
                            col_type: d.col_type,
                            path_empty: empty,
                            pad: [0; 2],
                        }
                    })
                    .collect();
                let (tc, tu) = select_time_leaves(&fr.key_cols[..nk], &metas);
                fr.time_unit = tu;
                fr.epoch_kind = ctx.epoch_kind;
                fr.epoch_mult = ctx.epoch_mult;
                fr.kll = ctx.kll_ptr;
                fr.spec = CSiftPartSpec {
                    ncols: ctx.ncols,
                    _pad0: 0,
                    kinds: fr.kinds,
                    nsort: fr.nkey,
                    _pad1: 0,
                    sort_cols: fr.key_cols.as_ptr(),
                    sort_flags: ctx.ko_flags,
                    sort_without_tid: false,
                    preagg: ctx.preagg,
                    _pad2: [0; 6],
                    preagg_decl: ctx.preagg_decl,
                    hints: fr.hints,
                    scales: fr.scales,
                    key_leaf: if fr.has_keys {
                        fr.key_leaf
                    } else {
                        ptr::null()
                    },
                    map_key,
                    time_col: if ctx.nscope > 0 && ctx.scope_time_leaf >= 0 {
                        ctx.scope_time_leaf + 1
                    } else {
                        0
                    },
                    time_cols: [c_int::from(tc[0]), c_int::from(tc[1])],
                    compress_alg: 0,
                    parent: if fr.has_groups {
                        fr.parent
                    } else {
                        ptr::null()
                    },
                    kll: fr.kll,
                    skip_decl,
                    col_ids: ptr::null(),
                    ncol_ids: 0,
                    _pad3: 0,
                    defaults: ptr::null(),
                    defaults_len: 0,
                    defaults_stamp: 0,
                    _pad4: 0,
                    r#gen: 0,
                };
                if !defs_ptr.is_null() {
                    pg_free(defs_ptr.cast());
                }
                if !is_json_ptr.is_null() {
                    pg_free(is_json_ptr.cast());
                }
                let st = sift_f2s3_rel_build_finish_try(index, f, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                *out = f;
                Ok(())
            })
        })
    }
}

unsafe fn copy_opt(
    cx: *mut c_void,
    src: *const c_void,
    len: usize,
) -> Result<*mut c_void, SiftError> {
    if src.is_null() || len == 0 {
        return Ok(ptr::null_mut());
    }
    let dst = unsafe { alloc_in(cx, len, false)? };
    unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), dst.cast::<u8>(), len) };
    Ok(dst)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_spec_clone_options(
    src: *const CSiftPartSpec,
    cx: *mut c_void,
) -> CSiftPartSpec {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), *src, |out, eb| {
            run_ffi(eb, || {
                let s = &*src;
                let mut preagg_sz = 0usize;
                let mut kll_sz = 0usize;
                let mut colid_sz = 0usize;
                sift_f2s3_rel_spec_sizes(&mut preagg_sz, &mut kll_sz, &mut colid_sz);
                let nc = usize::try_from(s.ncols).unwrap_or(0);
                let nci = usize::try_from(s.ncol_ids).unwrap_or(0);
                let mut spec = *s;
                spec.preagg_decl = copy_opt(cx, s.preagg_decl, preagg_sz)?;
                spec.map_key = copy_opt(cx, s.map_key.cast(), nc)?.cast();
                spec.kll = copy_opt(cx, s.kll, kll_sz)?;
                spec.skip_decl = copy_opt(cx, s.skip_decl.cast(), nc)?.cast();
                spec.col_ids = copy_opt(cx, s.col_ids, nci * colid_sz)?;
                spec.defaults = copy_opt(cx, s.defaults, s.defaults_len as usize)?;
                *out = spec;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_leaf(
    f: *const CSiftF2Rel,
    attno: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    let fr = unsafe { &*f };
    let nc = usize::try_from(fr.ncols).unwrap_or(0);
    let klen = usize::try_from(len).unwrap_or(0);
    let want = unsafe { opt_slice(key.cast::<u8>(), klen) };
    for c in 0..nc {
        unsafe {
            if *fr.key_leaf.add(c)
                && i32::from(*fr.key_attno.add(c)) == attno
                && usize::from(*fr.key_len.add(c)) == klen
                && opt_slice((*fr.key.add(c)).cast::<u8>(), klen) == want
            {
                return c as c_int;
            }
        }
    }
    -1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_value_cell(kind: i32, v: *const c_void) -> CSiftCell {
    let mut cell = CSiftCell::default();
    unsafe { sift_f2s3_rel_val_info(v, kind, &mut cell) };
    let _ = (SIFT_CELL_INT, SIFT_CELL_F8, cell_tag);
    cell
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_of(
    r: *const c_void,
    f: *const CSiftF2Rel,
    cells: *mut CSiftCell,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    key: *mut u8,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_f2s3_rel_key_of_try(r, f, cells, tid, values, isnull, key, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_overflow_large_groups(
    schema: *const c_void,
    ncols: c_int,
    cells: *mut CSiftCell,
) {
    let nc = usize::try_from(ncols).unwrap_or(0);
    for g in 0..nc {
        let cell = unsafe { &mut *cells.add(g) };
        if cell.isnull || cell.i <= SIFT_GRANULE_ROWS as i64 {
            continue;
        }
        let mut info = CColDefInfo::default();
        unsafe { sift_f2s3_rel_schema_col_info(schema, g as c_int, &mut info) };
        if info.kind != SIFT_COLK_GROUP {
            continue;
        }
        cell.isnull = true;
        cell.i = 0;
        cell.tag = SIFT_COLTAG_ARRAY;
        cell.xp = ptr::null();
        cell.xplen = 0;
        for c in (g + 1)..nc {
            let mut cinfo = CColDefInfo::default();
            unsafe { sift_f2s3_rel_schema_col_info(schema, c as c_int, &mut cinfo) };
            if cinfo.parent == g as i16 && def_map_key_info(&cinfo) {
                cell.tag = SIFT_COLTAG_OBJECT;
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_row(
    index: *mut c_void,
    f: *mut CSiftF2Rel,
    rowcxt: *mut c_void,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    cells: *mut CSiftCell,
    elem: *mut *mut CSiftCell,
    key: *mut u8,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_rel_make_row_try(
                index, f, rowcxt, tid, values, isnull, cells, elem, key, false, eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_write_row(
    index: *mut c_void,
    f: *mut CSiftF2Rel,
    rowcxt: *mut c_void,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    cells: *mut CSiftCell,
    elem: *mut *mut CSiftCell,
    key: *mut u8,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_rel_make_row_try(
                index, f, rowcxt, tid, values, isnull, cells, elem, key, true, eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_href_row_bounds(
    index: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    key: *const u8,
    row_b: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_rel_href_bounds_try(
                index,
                ptr::null_mut(),
                ptr::null_mut(),
                values,
                isnull,
                key,
                row_b,
                false,
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_href_tuple_bounds(
    index: *mut c_void,
    heap: *mut c_void,
    tup: *mut c_void,
    key: *const u8,
    row_b: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_f2s3_rel_href_bounds_try(
                index,
                heap,
                tup,
                ptr::null(),
                ptr::null(),
                key,
                row_b,
                true,
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_row(
    index: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    heap_tid: *const c_void,
    mut by: CSiftStageBy,
) {
    let f = unsafe { sift_f2_rel(index) };
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut col_rel = ptr::null();
                let mut rowcxt = ptr::null_mut();
                let mut stage = ptr::null_mut();
                let mut row_source: c_int = 0;
                let mut tid = 0u64;
                let st = sift_f2s3_rel_stage_prep_try(
                    index,
                    f,
                    &mut col_rel,
                    &mut rowcxt,
                    &mut stage,
                    &mut row_source,
                    heap_tid,
                    &mut tid,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if by.provisional && row_source == SIFT_STAGE_HEAP_REFS {
                    let st = sift_f2s3_rel_stage_add_try(
                        index,
                        stage,
                        ptr::null(),
                        tid,
                        by,
                        ptr::null(),
                        ptr::null(),
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    return Ok(());
                }
                let nc = usize::try_from((*f).ncols).unwrap_or(0).max(1);
                let mut key = [0u8; SIFT_BOUND_BYTES];
                STAGE_SCRATCH.with(|cell| -> Result<(), SiftError> {
                    let (cells, elems) = &mut *cell.borrow_mut();
                    if cells.len() < nc {
                        cells.resize(nc.max(16), CSiftCell::default());
                        elems.resize(nc.max(16), ptr::null_mut());
                    }
                    if row_source == SIFT_STAGE_HEAP_REFS {
                        let mut row_b = [0u8; 160];
                        let old = sift_f2s3_chk_mcxt_switch(rowcxt);
                        let kst = sift_f2s3_rel_key_of_try(
                            col_rel,
                            f,
                            cells.as_mut_ptr(),
                            heap_tid,
                            values,
                            isnull,
                            key.as_mut_ptr(),
                            &mut ceb,
                        );
                        let bst = if kst == SiftStatus::Ok {
                            sift_f2s3_rel_href_bounds_try(
                                index,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                values,
                                isnull,
                                key.as_ptr(),
                                row_b.as_mut_ptr().cast(),
                                false,
                                &mut ceb,
                            )
                        } else {
                            kst
                        };
                        sift_f2s3_chk_mcxt_switch(old);
                        if bst != SiftStatus::Ok {
                            pg_mcxt_reset(rowcxt);
                            return Err(err_from_buf(bst, &ceb));
                        }
                        by.row_bounds = row_b.as_ptr().cast();
                        let ast = sift_f2s3_rel_stage_add_try(
                            index,
                            stage,
                            key.as_ptr(),
                            tid,
                            by,
                            ptr::null(),
                            ptr::null(),
                            &mut ceb,
                        );
                        pg_mcxt_reset(rowcxt);
                        if ast != SiftStatus::Ok {
                            return Err(err_from_buf(ast, &ceb));
                        }
                        return Ok(());
                    }
                    for c in &mut cells[..nc] {
                        *c = CSiftCell::default();
                    }
                    for e in &mut elems[..nc] {
                        *e = ptr::null_mut();
                    }
                    let mst = sift_f2s3_rel_make_row_try(
                        index,
                        f,
                        rowcxt,
                        heap_tid,
                        values,
                        isnull,
                        cells.as_mut_ptr(),
                        elems.as_mut_ptr(),
                        key.as_mut_ptr(),
                        true,
                        &mut ceb,
                    );
                    if mst != SiftStatus::Ok {
                        pg_mcxt_reset(rowcxt);
                        return Err(err_from_buf(mst, &ceb));
                    }
                    let ast = sift_f2s3_rel_stage_add_try(
                        index,
                        stage,
                        key.as_ptr(),
                        tid,
                        by,
                        cells.as_ptr(),
                        elems.as_ptr().cast(),
                        &mut ceb,
                    );
                    pg_mcxt_reset(rowcxt);
                    if ast != SiftStatus::Ok {
                        return Err(err_from_buf(ast, &ceb));
                    }
                    Ok(())
                })
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_holds_rows(rel: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mr = mf_read_range(rel, ptr::null(), ptr::null())?;
                let mut holds = false;
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_rel_holds_check_try(rel, ptr::null(), &mut holds, &mut ceb);
                if st != SiftStatus::Ok {
                    if !mr.entries.is_null() {
                        pg_free(mr.entries.cast());
                    }
                    return Err(err_from_buf(st, &ceb));
                }
                let nmr = usize::try_from(mr.n).unwrap_or(0);
                for ent in opt_slice(mr.entries, nmr) {
                    if holds {
                        break;
                    }
                    if ent.nparts > 0 {
                        holds = true;
                        break;
                    }
                    let st = sift_f2s3_rel_holds_check_try(
                        rel,
                        ptr::from_ref(ent).cast(),
                        &mut holds,
                        &mut ceb,
                    );
                    if let Err(err) = check_eb(st, &ceb) {
                        if !mr.entries.is_null() {
                            pg_free(mr.entries.cast());
                        }
                        return Err(err);
                    }
                }
                if !mr.entries.is_null() {
                    pg_free(mr.entries.cast());
                }
                *out = holds;
                let _ = (INVALID_BLOCK_NUMBER, zeroed::<CColValue>);
                Ok(())
            })
        })
    }
}
