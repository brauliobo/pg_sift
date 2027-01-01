use crate::common::{TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, sift_tbl_f2_pg_log};
use sift_pg_base::pg::externs::sift_r3_host_now_us;
use sift_pg_base::pg::{McxtOps, PgMemCtx, RelFields};
use sift_pg_base::zero::FromZeros;
mod paths;
use crate::am::ops_upgrade::{CR3MetaPeek, CR3RowState};
use crate::cd::dir_cov_pg::CSiftExtent;
use crate::common::{
    INVALID_BLOCK_NUMBER, SIFT_DEFAULTS_OK, SIFT_PAGE_HDR_SIZE, TABLE_ERR_FEATURE_NOT_SUPPORTED, cstr_str, raise_pg_err,
};
use crate::f2::defaults_paths::sift_rs_tbl_f2_paths_distinct;
use crate::host::sift_r3_rs_num64_exc_datum_inner as sift_r3_rs_num64_exc_datum;
use crate::host::{
    sift_col_shred_leaf, sift_col_shred_nleaves, sift_defaults_add, sift_defaults_add_dropped, sift_defaults_check,
    sift_defaults_decode, sift_defaults_encode, sift_defaults_free, sift_defaults_new, sift_defaults_status_text,
    sift_f2_def_hint, sift_f2_def_kind, sift_f2_inspect_partitions, sift_f2_pg_blk_read_try,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_page_expect_try, sift_f2_rel_invalidate, sift_plan_cache_get,
    sift_r3_mcxt_current, sift_r3_part_open_desc, sift_r3_part_read_section, sift_r3_rs_num64_datum,
    sift_r3_stage_note_uncommitted_layout,
};
pub use crate::leaf::aux::paths::*;
use crate::leaf::ddl::ddl_build_col_map_try;
use crate::leaf::{CSiftF2PgIo, c_op, cell_of_datum, def_pth_op, tbl_extra, upg_op};
use crate::row::orch::read_row_state_inner;
use crate::types::{CDefaultVal as CSiftDefaultVal, CSchemaDefaults as CSiftSchemaDefaults, CSiftColRemap};
use crate::types::{CSiftF2Store, CSiftPartTailView};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_UNKEYED};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::BUFFER_LOCK_SHARE;
use sift_pg_base::abi::consts_shared::{
    SEC_SCHEMA_DEFAULTS, SIFT_DEFAULT_F8, SIFT_DEFAULT_INT, SIFT_DEFAULT_STR, SIFT_PT_DATA,
};
use sift_pg_base::abi::sift_types::CSiftCell;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
use sift_pg_col::compress::{sift_colz_available, sift_colz_decompress};
use sift_pg_core::sys::root::extent::sift_ext_vec_add;
use std::ffi::CString;
#[inline]
pub fn scan_rel(sc: &sift_abi::HostScan) -> &HostRel {
    unsafe { &**sc.as_ptr().cast::<*mut HostRel>() }
}
unsafe extern "C" fn ops_unkeyed_cb(
    _rel: *mut HostRel,
    _e: *const sift_f2_manifest::wire::SiftPartitionEntry,
    _t: *const CSiftPartTailView,
    p: *const sift_f2_manifest::wire::SiftPartDesc,
    n: c_int,
    arg: *mut c_void,
) -> bool {
    let parts = unsafe { sift_pg_base::guard::opt_slice(p, n.max(0) as usize) };
    let unkeyed = parts.iter().any(|part| u32::from(part.flags) & SIFT_PART_FLAG_UNKEYED != 0);
    unsafe { *arg.cast::<bool>() = unkeyed };
    !unkeyed
}
pub fn ops_has_unkeyed_part(rel: &HostRel) -> bool {
    let mut unkeyed = false;
    unsafe { sift_f2_inspect_partitions(rel, true, Some(ops_unkeyed_cb), ptr::from_mut(&mut unkeyed).cast()) };
    unkeyed
}
pub unsafe fn ops_row_state_read_try(rel: &HostRel, tid: u64, o: &mut CR3RowState) -> Result<(), sift_host::SiftError> {
    let rs = unsafe { read_row_state_inner(rel, tid)? };
    *o = CR3RowState { found: rs.found, xmin: rs.xmin, cmin: rs.cmin, xmax: rs.xmax, cmax: rs.cmax };
    Ok(())
}
/* ---- Upgrade host hooks ---- */
pub unsafe fn upg_open_try(relid: u32) -> Result<*mut HostRel, sift_host::SiftError> {
    let (p, _) = upg_op(1, relid, ptr::null_mut(), 0)?;
    Ok(p.cast())
}
pub unsafe fn upg_peek_try(rel: &HostRel, out: &mut CR3MetaPeek) -> Result<(), sift_host::SiftError> {
    let (_, packed) = upg_op(2, 0, rel.as_ptr(), 0)?;
    *out = CR3MetaPeek { status: (packed >> 32) as i32, major: packed as u16 };
    Ok(())
}
pub unsafe fn upg_resolve_major_try(rel: &HostRel, out: &mut u16) -> Result<(), sift_host::SiftError> {
    *out = upg_op(3, 0, rel.as_ptr(), 0)?.1 as u16;
    Ok(())
}
pub fn upg_corrupt_try(rel: &HostRel, msg: &core::ffi::CStr) -> Result<(), sift_host::SiftError> {
    crate::leaf::cd_report_err(crate::leaf::CdError::Corrupt(rel), msg)
}
fn fmt_size_pretty(bytes: u64) -> String {
    let limit = 10 * 1024u64;
    if bytes < limit {
        return format!("{bytes} bytes");
    }
    let kb = (bytes + 512) / 1024;
    if kb < limit {
        return format!("{kb} kB");
    }
    let mb = (kb + 512) / 1024;
    if mb < limit {
        return format!("{mb} MB");
    }
    let gb = (mb + 512) / 1024;
    if gb < limit {
        return format!("{gb} GB");
    }
    format!("{} TB", (gb + 512) / 1024)
}
use crate::host::sift_r3_host_pstrdup_in_cur;
pub unsafe fn upg_left_as_is_try(rel: *mut HostRel, why: *const c_char) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (rname, w) = (cstr_str(sift_r3_host_rel_name(rel)), cstr_str(why));
        if let Ok(msg) = CString::new(format!("sift_table \"{rname}\" {w}")) {
            sift_tbl_f2_pg_log(18, msg.as_ptr());
        }
        c_op(35, &mut CSiftF2PgIo { p1: rel.cast(), b0: true, ..Default::default() })
    }
}
pub unsafe fn upg_execute_try(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    let oid = crate::leaf::rel_id(unsafe { &*rel });
    let name = unsafe { cstr_str(sift_r3_host_rel_name(rel)) }.to_owned();
    let mut sz0 = CSiftF2PgIo { p0: rel.cast(), ..Default::default() };
    c_op(6, &mut sz0)?;
    let before = u64::from(sz0.a) * 8192;
    let oldest = crate::leaf::vm_oldest_xid(unsafe { rel.as_ref() })?;
    let t0 = unsafe { sift_r3_host_now_us() };
    let (_, rows_bits) = upg_op(7, oid, rel, oldest)?;
    let rows = f64::from_bits(rows_bits);
    let mut ro = CSiftF2PgIo { a: oid, ..Default::default() };
    c_op(34, &mut ro)?;
    let mut sz1 = CSiftF2PgIo { p0: ro.p1, ..Default::default() };
    c_op(6, &mut sz1)?;
    let _ = c_op(35, &mut CSiftF2PgIo { p1: ro.p1, ..Default::default() });
    let after = u64::from(sz1.a) * 8192;
    let ms = (unsafe { sift_r3_host_now_us() } - t0) as f64 / 1000.0;
    if let Ok(msg) = CString::new(format!(
        "sift_table \"{name}\" upgraded to Format 2.0 ({} rows, {} -> {}, {ms:.1} ms)",
        rows as i64,
        fmt_size_pretty(before),
        fmt_size_pretty(after)
    )) {
        unsafe { sift_tbl_f2_pg_log(18, msg.as_ptr()) };
    }
    Ok(())
}
pub(crate) fn damage_other(message: &str) -> SiftError {
    let msg = sift_pg_base::cstr::cstring_lossy(message);
    crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)
        .err()
        .unwrap_or_else(|| SiftError::corrupt_other_data(message))
}
/* ---- Defaults & Paths host hooks ---- */
pub(crate) fn rel_natts(rel: &HostRel) -> Result<c_int, SiftError> {
    let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 1, ..Default::default() };
    def_pth_op(&mut io)?;
    Ok(io.u0 as i32)
}
fn leaf_is_path(s: &CSiftF2Store, leaf: c_int) -> bool {
    !s.path_def.is_null() && !unsafe { (*s.path_def.add(leaf as usize)).path }.is_null()
}
fn paths_missing(store: &CSiftF2Store, phys: &[i16]) -> bool {
    phys.iter().enumerate().any(|(c, &column)| column < 0 && leaf_is_path(store, c as i32))
}
fn plain_varlena(s: &[u8]) -> bool {
    let Some(&b0) = s.first() else {
        return false;
    };
    if (b0 & 0x01) != 0 {
        return b0 != 0x01 && ((b0 >> 1) as usize) == s.len();
    }
    if s.len() < 4 {
        return false;
    }
    let hdr = u32::from_ne_bytes([s[0], s[1], s[2], s[3]]);
    if (hdr & 0x03) == 0x02 {
        return false;
    }
    ((hdr >> 2) as usize) == s.len()
}
struct Defaults<'a>(&'a mut CSiftSchemaDefaults);
impl Drop for Defaults<'_> {
    fn drop(&mut self) {
        unsafe { sift_defaults_free(self.0) };
    }
}
pub unsafe fn def_attach_scan_try(rel: &HostRel, store: &mut CSiftF2Store) -> Result<(), SiftError> {
    unsafe {
        let cx = &*store.cx;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(store.cx);
        let tmp = PgMemCtx::growing(cx, c"sift table defaults")?;
        let defaults =
            Defaults(sift_defaults_new().as_mut().ok_or_else(|| SiftError::oom("cannot allocate table defaults", ""))?);
        let d = &mut *defaults.0;
        for a in 1..=store.natts {
            let (f, _) = crate::leaf::def_att_info(rel, a)?;
            let mut ds = SIFT_DEFAULTS_OK;
            if (f & 1) != 0 {
                ds = sift_defaults_add_dropped(d, a as i16);
            } else if (f & 2) != 0 && (f & 4) != 0 {
                let k = (f >> 8) as u32;
                let mut dv: CSiftDefaultVal = FromZeros::new_zeroed();
                dv.attnum = a as i16;
                dv.kind = if k == SIFT_CELL_INT {
                    SIFT_DEFAULT_INT
                } else if k == SIFT_CELL_F8 {
                    SIFT_DEFAULT_F8
                } else {
                    SIFT_DEFAULT_STR
                };
                let mut cell: CSiftCell = FromZeros::new_zeroed();
                let mut io = CSiftF2PgIo {
                    p0: rel.as_ptr().cast(),
                    p1: ptr::from_mut(store).cast(),
                    p2: tmp.mcxt().as_ptr().cast(),
                    p3: ptr::from_mut(&mut cell).cast(),
                    a: 3,
                    b: a as u32,
                    ..Default::default()
                };
                def_pth_op(&mut io)?;
                let isnull = io.b0;
                dv.isnull = isnull;
                if !isnull {
                    if cell.tag != 0 {
                        dv.kind = SIFT_DEFAULT_STR;
                        dv.s = cell.xp.cast();
                        dv.slen = cell.xplen;
                    } else {
                        dv.i = cell.i;
                        dv.f = cell.f;
                        dv.s = cell.s.cast();
                        dv.slen = cell.slen;
                    }
                }
                ds = sift_defaults_add(d, &dv);
            }
            if ds != SIFT_DEFAULTS_OK {
                let (rname, stxt) = (rel.name(), cstr_str(sift_defaults_status_text(ds)));
                return Err(raise_pg_err(
                    TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                    &format!("the default of column {a} of sift_table \"{rname}\" cannot be kept in its parts: {stxt}"),
                    None,
                    Some(
                        "Set the default on a column of fewer or smaller defaults, or rewrite the table with VACUUM FULL so that no part keeps an old one.",
                    ),
                ));
            }
        }
        if d.n == 0 && d.ndropped == 0 {
            return Ok(());
        }
        let mut bytes = ptr::null_mut();
        let mut len = 0u64;
        if sift_defaults_encode(d, &mut bytes, &mut len) != SIFT_DEFAULTS_OK {
            let rname = rel.name();
            return Err(raise_pg_err(
                TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("the defaults of sift_table \"{rname}\" are larger than a part keeps"),
                None,
                Some(
                    "Drop a column that has a large default, or rewrite the table with VACUUM FULL so that no part keeps the old ones.",
                ),
            ));
        }

        store.spec.defaults = bytes.cast();
        store.spec.defaults_len = len;
        store.spec.defaults_stamp = d.stamp;
        (*tbl_extra(store)).defaults = ptr::from_mut(d).cast();
        core::mem::forget(defaults);
        Ok(())
    }
}
pub unsafe fn def_build_col_remap_try<'a>(
    store: &'a CSiftF2Store,
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cx: sift_pg_base::pg::McxtRef<'a>,
) -> Result<Option<&'a CSiftColRemap>, SiftError> {
    unsafe {
        let Some(map) = ddl_build_col_map_try(store, rel, part, cx)? else {
            return Ok(None);
        };
        let m = &*map.as_ptr();
        let (mut slen, mut bytes) = (0u64, ptr::null_mut());
        sift_r3_part_read_section(rel.as_ptr(), part, SEC_SCHEMA_DEFAULTS, &mut slen, &mut bytes)?;
        if !bytes.is_null() {
            let mut pd = ptr::null_mut();
            let ds = sift_defaults_decode(bytes.cast(), slen, &mut pd);
            sift_host_free(bytes);
            if ds != SIFT_DEFAULTS_OK {
                let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
                let dtxt = cstr_str(sift_defaults_status_text(ds));
                let msg = CString::new(format!("the defaults of a part of sift_table \"{rname}\" are damaged: {dtxt}"))
                    .unwrap_or_default();
                crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)?;
            }
            let defaults = Defaults(&mut *pd);
            let entries = sift_pg_base::guard::opt_slice_mut(defaults.0.e, defaults.0.n.max(0) as usize);
            for e in entries {
                let lf =
                    if c_int::from(e.attnum) <= store.natts { *store.att_first.add(e.attnum as usize) } else { -1 };
                if e.isnull
                    || lf < 0
                    || *m.phys_col.add(lf as usize) < 0
                    || *m.phys_kind.add(lf as usize) != SIFT_CELL_INT as u8
                    || *store.kinds.add(lf as usize) != SIFT_CELL_STR as i32
                    || (e.kind != SIFT_DEFAULT_INT
                        && (e.kind != SIFT_DEFAULT_STR
                            || !plain_varlena(sift_pg_base::guard::opt_slice(e.s, e.slen as usize))))
                {
                    continue;
                }
                let mut cell: CSiftCell = FromZeros::new_zeroed();
                let mut num_d = 0u64;
                if e.kind == SIFT_DEFAULT_INT {
                    let sc = *m.old_scale.add(lf as usize);
                    sift_r3_rs_num64_datum(e.i, sc, &mut num_d)?;
                } else {
                    let cur_cx = sift_r3_mcxt_current();
                    sift_pg_base::host_result!(sift_r3_rs_num64_exc_datum(e.s.cast(), e.slen, cur_cx, &mut num_d))?;
                }
                let num_ptr: *mut u8 = core::ptr::with_exposed_provenance_mut(num_d as usize);
                cell_of_datum(Some(rel), store, None, c_int::from(e.attnum) as u32, num_d as usize, &mut cell)?;
                let mut eb = SiftErrBuf::default();
                let cur_cx = sift_r3_mcxt_current();
                let cp = sift_host_alloc(cur_cx, ptr::null_mut(), (cell.slen as usize).max(1), 8, false, &mut eb);
                if cp.is_null() {
                    return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                }
                if cell.slen > 0 {
                    sift_pg_base::guard::copy_opt(cell.s.cast::<u8>(), cp.cast(), cell.slen as usize);
                }
                if !e.s.is_null() {
                    sift_host_free(e.s.cast_mut());
                }
                *e = CSiftDefaultVal {
                    attnum: e.attnum,
                    kind: SIFT_DEFAULT_STR,
                    isnull: false,
                    _pad0: 0,
                    i: 0,
                    f: 0.0,
                    s: cp.cast(),
                    slen: cell.slen,
                    _pad1: 0,
                };
                if cell.s.cast() != num_ptr && !cell.s.is_null() {
                    sift_host_free(cell.s.cast_mut());
                }
                sift_pg_base::guard::free_opt(num_ptr);
            }
            let none: CSiftSchemaDefaults = FromZeros::new_zeroed();
            let cat = (*tbl_extra(store)).defaults.cast::<CSiftSchemaDefaults>();
            let mut bad = 0i16;
            let chk = sift_defaults_check(defaults.0, if cat.is_null() { &none } else { cat }, &mut bad);
            if chk != SIFT_DEFAULTS_OK {
                let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
                let msg = CString::new(format!(
                    "column {bad} of sift_table \"{rname}\" has another fast default or another dropped state than a part was written under"
                ))
                .unwrap_or_default();
                crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)?;
            }
        }
        let cur_n = usize::from(m.cur_ncols);
        let phys = sift_pg_base::guard::opt_slice(m.phys_col, cur_n);
        let kinds = sift_pg_base::guard::opt_slice(m.phys_kind, cur_n);
        let current = sift_pg_base::guard::opt_slice(store.kinds, cur_n);
        let mut scales: Option<&mut [i16]> = None;

        for (c, &column) in phys.iter().enumerate() {
            if column >= 0 && kinds[c] == SIFT_CELL_INT as u8 && current[c] == SIFT_CELL_STR as i32 {
                let values = match &mut scales {
                    Some(values) => values,
                    None => {
                        let values = cx.alloc_zeroed_slice::<i16>(cur_n)?;
                        values.fill(-1);
                        scales.insert(values)
                    }
                };
                values[c] = i16::from(*m.old_scale.add(c));
            }
        }
        Ok(Some(cx.alloc(CSiftColRemap {
            ncols: c_int::from(m.cur_ncols),
            _pad0: 0,
            phys: m.phys_col,
            missing: m.missing_cell.cast(),
            num64_scale: scales.as_deref().map_or(ptr::null(), <[i16]>::as_ptr),
            incomplete: paths_missing(store, phys),
            _pad1: [0; 7],
        })?))
    }
}
