//! Pure-Rust host leaf wrappers and dynamic JSONB/part I/O orchestration,
//! replacing `src/host_pg/f2_storage_pg_part_read.c` and `src/host_pg/f2_storage_pg_part_write.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT,
    SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::pg::JSONBOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::fsm_rt_core::alloc_stream_into_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::alloc_meta_page_top_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::new_gen_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc, CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::sift_maint_page_write_cost;
use crate::f2d_storage_ffi::granule_abi::{CExcReader, CGranuleView, CStrCell};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in,
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_open, sift_rs_granule_open_part,
    sift_rs_granule_strs_range, sift_rs_granule_tags,
};
use crate::f2d_storage_ffi::part_preferred_ffi::{
    sift_part_preferred_of, sift_part_take_preferred,
};
use crate::f2d_storage_ffi::stor_pg::hooks::sift_f2d_rel_locator;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, sql_err, st_fast, st_op, st_op_res, st_req, stor_globals, stor_rel_att,
    stor_rel_info, stor_store_info,
};
use crate::flip3_f2_storage::shred_dyn_ffi::{
    CSiftDynConfig, sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_end_row,
    sift_rs_dyn_builder_put_bool, sift_rs_dyn_builder_put_f64, sift_rs_dyn_builder_put_i64,
    sift_rs_dyn_builder_put_null, sift_rs_dyn_builder_put_str,
};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::fsm_release_guard::{
    sift_fsm_release_blocks_quiet, sift_fsm_release_quiet, sift_rs_uncommitted_guard_alloc_meta,
};
use crate::r3_f2_gp_ffi::du_pg::unit_to_status;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::CDynProbe;
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartColIdentity, CPartIn, CSecInput};
use crate::r3_tbl2_ffi::tbl_ddl::sift_rs_tbl_f2_schema_identities;

const SEC_SCHEMA: u16 = 0x0001;
const RELKIND_INDEX: i32 = b'i' as i32;
const RELKIND_RELATION: i32 = b'r' as i32;
const SIFT_AM_COL: u32 = 2;
const SIFT_DYN_SUBCOL_DEFAULT: u32 = 256;
const SIFT_DYN_BLOB_THRESHOLD: u32 = 4096;

/* ---- Dyn JSONB builder / probe / granule processor (in Rust!) ---- */

#[inline]
unsafe fn varlena_size_any(p: *const u8) -> usize {
    let b0 = unsafe { *p };
    if (b0 & 1) != 0 {
        if b0 == 1 {
            return 1 + usize::from(unsafe { *p.add(1) });
        }
        return usize::from(b0 >> 1);
    }
    let h = u32::from_ne_bytes(unsafe { *(p.cast::<[u8; 4]>()) });
    ((h >> 2) & 0x3FFF_FFFF) as usize
}

#[inline]
unsafe fn varlena_is_extended(p: *const u8) -> bool {
    let b0 = unsafe { *p };
    (b0 & 1) != 0 || (b0 & 2) != 0
}

unsafe fn dyn_decode_jsonb(
    p: *const c_char,
    len: u32,
    jbuf: &mut Vec<u8>,
    row_cx: *mut c_void,
    scratch: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if p.is_null() || len < 1 {
        return Ok(ptr::null_mut());
    }
    let l = len as usize;
    if jbuf.len() < l {
        jbuf.resize(l.max(4096), 0);
    }
    unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), jbuf.as_mut_ptr(), l) };
    if unsafe { varlena_size_any(jbuf.as_ptr()) } > l {
        return Ok(ptr::null_mut());
    }
    if !unsafe { varlena_is_extended(jbuf.as_ptr()) } {
        return Ok(jbuf.as_mut_ptr().cast());
    }
    unsafe { sift_r3_mcxt_switch(row_cx) };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 12;
    r.i32s[1] = 0;
    r.p[0] = jbuf.as_mut_ptr().cast();
    let res = unsafe { st_op_res(4, &mut r) };
    unsafe { sift_r3_mcxt_switch(scratch) };
    res?;
    Ok(r.p[1])
}

pub unsafe fn sift_r3_dyn_probe_rel_try(
    rel: *mut c_void,
    pin: *const CPartIn,
    secs: *const CSecInput,
    nsec: c_int,
    out: *mut CDynProbe,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = CDynProbe::default() };
    let res = (|| -> Result<(), SiftError> {
        let ri = unsafe { stor_rel_info(rel, ptr::null_mut()) };
        let is_index = ri.i32s[2] == RELKIND_INDEX;
        let mut chk = SiftF2StorReq::default();
        chk.i32s[0] = 9;
        chk.p[0] = rel;
        unsafe { st_fast(1, &mut chk) };
        let mut idx_chk = SiftF2StorReq::default();
        idx_chk.i32s[0] = 5;
        idx_chk.i32s[1] = 5;
        idx_chk.p[0] = rel;
        unsafe { st_fast(1, &mut idx_chk) };
        if is_index {
            if idx_chk.i32s[1] == 0 {
                return Ok(());
            }
        } else if ri.i32s[2] != RELKIND_RELATION || chk.i32s[4] == 0 {
            return Ok(());
        }
        let store = store_open_impl(rel)?;
        if store.is_null() {
            return Ok(());
        }
        let s0 = unsafe { stor_store_info(store.cast(), 0) };
        let s1 = unsafe { stor_store_info(store.cast(), 1) };
        let o = unsafe { &mut *out };
        o.is_index = is_index;
        o.store = store.cast();
        o.has_wide_blob_reader = s0.i32s[6] != 0;
        let td_natts = unsafe { stor_rel_att(rel, -1).i32s[1] };
        let store_natts = s0.i32s[2];
        let store_ncols = s0.i32s[1];
        let pin_ncols = i32::from(unsafe { (*pin).ncols });
        let kinds = s0.p[3].cast::<i32>();
        if is_index {
            let ncols = store_ncols.min(pin_ncols);
            let schema_ptr = s0.p[2].cast::<CSiftColSchema>();
            if s0.p[1].is_null() || s0.u32s[1] != SIFT_AM_COL || schema_ptr.is_null() {
                return Ok(());
            }
            let schema = unsafe { &*schema_ptr };
            for a in 1..=td_natts.min(store_natts) {
                let ai = unsafe { stor_rel_att(rel, a - 1) };
                if ai.i32s[4] != 0 || ai.u32s[0] != JSONBOID {
                    continue;
                }
                let attname = unsafe { CStr::from_ptr(ai.p[1].cast()) }.to_bytes();
                let mut gcol = -1i32;
                for c in 0..ncols as usize {
                    let d = unsafe { &*schema.cols.add(c) };
                    if i32::from(d.attno) == a
                        && d.kind == SIFT_COLK_GROUP
                        && d.parent < 0
                        && !d.path.is_null()
                    {
                        let pb = unsafe { CStr::from_ptr(d.path) }.to_bytes();
                        if pb.starts_with(attname) && &pb[attname.len()..] == b".*" {
                            gcol = c as i32;
                            break;
                        }
                    }
                }
                if gcol < 0 || unsafe { *kinds.add(gcol as usize) } != SIFT_CELL_INT as i32 {
                    continue;
                }
                let mut kcol = -1i32;
                let mut vcol = -1i32;
                let mut nvals = 0i32;
                for c in 0..ncols as usize {
                    let d = unsafe { &*schema.cols.add(c) };
                    if i32::from(d.parent) != gcol {
                        continue;
                    }
                    let is_key = d.store == SIFT_COLS_STR
                        && !d.path.is_null()
                        && unsafe { CStr::from_ptr(d.path) }
                            .to_bytes()
                            .windows(4)
                            .any(|w| w == b"#key");
                    if is_key {
                        kcol = c as i32;
                    } else {
                        vcol = c as i32;
                        nvals += 1;
                    }
                }
                if kcol < 0
                    || vcol < 0
                    || nvals != 1
                    || unsafe { *kinds.add(kcol as usize) } != SIFT_CELL_STR as i32
                {
                    continue;
                }
                let vk = unsafe { *kinds.add(vcol as usize) } as u32;
                if vk != SIFT_CELL_INT && vk != SIFT_CELL_F8 && vk != SIFT_CELL_STR {
                    continue;
                }
                o.ok = true;
                o.jsonb_att = a;
                o.group_col = gcol;
                o.key_col = kcol;
                o.val_col = vcol;
                o.val_kind = vk as i32;
                o.val_is_bool =
                    unsafe { (*schema.cols.add(vcol as usize)).r#type } == SIFT_COLT_BOOL;
                break;
            }
        } else {
            let path_first = s1.p[0].cast::<i32>();
            let att_first = s0.p[7].cast::<i32>();
            let mut jsonb_att = 0i32;
            for a in 1..=td_natts.min(store_natts) {
                let ai = unsafe { stor_rel_att(rel, a - 1) };
                if ai.i32s[4] == 0
                    && ai.u32s[0] == JSONBOID
                    && (path_first.is_null() || unsafe { *path_first.add(a as usize) } < 0)
                {
                    jsonb_att = a;
                    break;
                }
            }
            if jsonb_att == 0 {
                return Ok(());
            }
            let mut jsonb_col = unsafe { *att_first.add(jsonb_att as usize) };
            let mut schema_sec: Option<&CSecInput> = None;
            for i in 0..nsec as usize {
                let s = unsafe { &*secs.add(i) };
                if s.tag == SEC_SCHEMA {
                    schema_sec = Some(s);
                    break;
                }
            }
            if let Some(ss) = schema_sec
                && ss.fill.is_none()
                && !ss.data.is_null()
                && ss.len >= 4
            {
                let mut nids: c_int = 0;
                let mut ids_raw: *const c_void = ptr::null();
                host_try(|eb| unsafe {
                    sift_rs_tbl_f2_schema_identities(
                        ss.data.cast(),
                        ss.len,
                        &mut nids,
                        &mut ids_raw,
                        eb,
                    )
                })?;
                let ids = ids_raw.cast::<CPartColIdentity>();
                if !ids.is_null() {
                    jsonb_col = -1;
                    for p in 0..(nids.min(pin_ncols)).max(0) as usize {
                        let id = unsafe { &*ids.add(p) };
                        if i32::from(id.attnum) == jsonb_att
                            && id.path_hash16 == 0
                            && u32::from(id.phys_kind) == SIFT_CELL_STR
                        {
                            jsonb_col = p as i32;
                            break;
                        }
                    }
                }
            } else if jsonb_col < 0
                || jsonb_col >= store_ncols
                || unsafe { *kinds.add(jsonb_col as usize) } != SIFT_CELL_STR as i32
            {
                return Ok(());
            }
            if jsonb_col < 0 || jsonb_col >= pin_ncols {
                return Ok(());
            }
            o.ok = true;
            o.jsonb_att = jsonb_att;
            o.jsonb_col = jsonb_col;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_dyn_builder_create_try(
    jsonb_att: i16,
    granule_rows: u32,
    gran_ends: *const u32,
    ng: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cfg = CSiftDynConfig {
        max_subcols: SIFT_DYN_SUBCOL_DEFAULT,
        min_rows_promote: 2,
        granule_rows,
        blob_threshold: SIFT_DYN_BLOB_THRESHOLD,
        jsonb_att,
        granule_ends: gran_ends,
        ngranule_ends: ng,
    };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 12;
    r.i32s[1] = 2;
    r.p[0] = (&raw const cfg).cast_mut().cast();
    let st = unsafe { st_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1] };
    }
    st
}

pub unsafe fn sift_r3_dyn_builder_free(b: *mut c_void) {
    if b.is_null() {
        return;
    }
    let mut r = st_req(12, 3, b, ptr::null_mut());
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { st_op(4, &mut r, &mut eb) };
}

pub unsafe fn sift_r3_dyn_builder_finish_serialize_try(
    b: *mut c_void,
    is_index: bool,
    out_cx: *mut c_void,
    wire_out: *mut *mut c_void,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = st_req(12, 4, b, out_cx);
    r.i32s[2] = i32::from(is_index);
    let st = unsafe { st_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *wire_out = r.p[2];
            *len_out = r.u64s[0];
        }
    }
    st
}

unsafe fn dyn_read_exc_jsonb(
    v: &CGranuleView,
    col: c_int,
    row: c_int,
    jbuf: &mut Vec<u8>,
    row_cx: *mut c_void,
    scratch: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut er: CExcReader = unsafe { core::mem::zeroed() };
    let mut rlen: u32 = 0;
    let mut rref: *const c_char = ptr::null();
    let res = host_try(|eb| unsafe {
        sift_rs_granule_exc_payload_in(v, col, row, &mut er, &mut rlen, &mut rref, eb)
    })
    .and_then(|()| unsafe { dyn_decode_jsonb(rref, rlen, jbuf, row_cx, scratch) });
    unsafe { sift_exc_reader_close(&mut er) };
    res
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_dyn_process_granule_try(
    rel: *mut c_void,
    probe_ptr: *const CDynProbe,
    tmp_part: *const c_void,
    has_dicts: bool,
    rec: *const c_char,
    data_len: u32,
    gd_ptr: *const c_void,
    b: *mut c_void,
    row_cx: *mut c_void,
    scratch: *mut c_void,
    non_empty: *mut u64,
    incomplete: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let probe = unsafe { &*probe_ptr };
        let gd = unsafe { &*gd_ptr.cast::<CGranuleDesc>() };
        let b_rs = unsafe { *(b.cast::<*mut c_void>()) };
        let mut tags = vec![0u8; SIFT_GRANULE_ROWS];
        let mut jbuf: Vec<u8> = Vec::new();
        unsafe { sift_r3_mcxt_switch(row_cx) };
        let mut v = unsafe { core::mem::zeroed::<CGranuleView>() };
        host_try(|eb| unsafe {
            if has_dicts {
                sift_rs_granule_open_part(
                    rel,
                    tmp_part.cast(),
                    rec,
                    data_len,
                    gd_ptr.cast(),
                    &mut v,
                    eb,
                )
            } else {
                sift_rs_granule_open(rec, data_len, gd_ptr.cast(), &mut v, eb)
            }
        })?;
        let empty_str = CStrCell {
            p: ptr::null(),
            len: 0,
            isnull: true,
            _pad: [0; 3],
        };
        if probe.is_index {
            let mut nelems: c_int = 0;
            host_try(|eb| unsafe {
                sift_rs_granule_chunk_len(&v, probe.key_col, &mut nelems, eb)
            })?;
            let mut val_nelems: c_int = 0;
            host_try(|eb| unsafe {
                sift_rs_granule_chunk_len(&v, probe.val_col, &mut val_nelems, eb)
            })?;
            let mut elem_off: u32 = 0;
            if nelems < 0 || nelems != val_nelems {
                unsafe {
                    sift_r3_mcxt_switch(scratch);
                    *incomplete = true;
                }
                return Ok(());
            }
            let ne = nelems as usize;
            let mut g_cnt = vec![0i64; SIFT_GRANULE_ROWS];
            let mut g_null = vec![false; SIFT_GRANULE_ROWS];
            let mut key_cells = vec![empty_str; ne];
            let mut val_tags = vec![0u8; ne];
            let mut val_ints = if ne > 0 && probe.val_kind == SIFT_CELL_INT as i32 {
                vec![0i64; ne]
            } else {
                Vec::new()
            };
            let mut val_f8s = if ne > 0 && probe.val_kind == SIFT_CELL_F8 as i32 {
                vec![0.0f64; ne]
            } else {
                Vec::new()
            };
            let mut val_strs = if ne > 0 && probe.val_kind == SIFT_CELL_STR as i32 {
                vec![empty_str; ne]
            } else {
                Vec::new()
            };
            let mut val_null = if ne > 0 && probe.val_kind != SIFT_CELL_STR as i32 {
                vec![false; ne]
            } else {
                Vec::new()
            };
            let mut ntags: c_int = 0;
            host_try(|eb| unsafe {
                sift_rs_granule_ints(
                    &v,
                    probe.group_col,
                    g_cnt.as_mut_ptr(),
                    g_null.as_mut_ptr(),
                    eb,
                )
            })?;
            host_try(|eb| unsafe {
                sift_rs_granule_tags(&v, probe.group_col, tags.as_mut_ptr(), &mut ntags, eb)
            })?;
            if ne > 0 {
                host_try(|eb| unsafe {
                    sift_rs_granule_strs_range(
                        &v,
                        probe.key_col,
                        0,
                        nelems,
                        true,
                        key_cells.as_mut_ptr(),
                        eb,
                    )
                })?;
                host_try(|eb| unsafe {
                    sift_rs_granule_tags(&v, probe.val_col, val_tags.as_mut_ptr(), &mut ntags, eb)
                })?;
                if probe.val_kind == SIFT_CELL_INT as i32 {
                    host_try(|eb| unsafe {
                        sift_rs_granule_ints(
                            &v,
                            probe.val_col,
                            val_ints.as_mut_ptr(),
                            val_null.as_mut_ptr(),
                            eb,
                        )
                    })?;
                } else if probe.val_kind == SIFT_CELL_F8 as i32 {
                    host_try(|eb| unsafe {
                        sift_rs_granule_f8(
                            &v,
                            probe.val_col,
                            val_f8s.as_mut_ptr(),
                            val_null.as_mut_ptr(),
                            eb,
                        )
                    })?;
                } else {
                    host_try(|eb| unsafe {
                        sift_rs_granule_strs_range(
                            &v,
                            probe.val_col,
                            0,
                            nelems,
                            true,
                            val_strs.as_mut_ptr(),
                            eb,
                        )
                    })?;
                }
            }
            unsafe { sift_r3_mcxt_switch(scratch) };
            for row in 0..usize::from(gd.nrows) {
                if unsafe { *incomplete } {
                    break;
                }
                if g_null[row] {
                    if tags[row] == SIFT_COLTAG_OBJECT {
                        let jb = unsafe {
                            dyn_read_exc_jsonb(
                                &v,
                                probe.group_col,
                                row as c_int,
                                &mut jbuf,
                                row_cx,
                                scratch,
                            )?
                        };
                        if jb.is_null() {
                            unsafe { *incomplete = true };
                            break;
                        }
                        let mut ar = st_req(12, 5, b, jb);
                        unsafe { st_op_res(4, &mut ar)? };
                        unsafe { *non_empty += 1 };
                    } else {
                        unsafe {
                            sift_rs_dyn_builder_begin_row(b_rs);
                            sift_rs_dyn_builder_end_row(b_rs);
                        }
                    }
                    continue;
                }
                if g_cnt[row] < 0 || elem_off + (g_cnt[row] as u32) > nelems as u32 {
                    unsafe { *incomplete = true };
                    break;
                }
                let cnt = g_cnt[row] as u32;
                unsafe { sift_rs_dyn_builder_begin_row(b_rs) };
                for e in (elem_off as usize)..((elem_off + cnt) as usize) {
                    let ks = key_cells[e].p;
                    let kl = key_cells[e].len;
                    if ks.is_null() {
                        unsafe { *incomplete = true };
                        break;
                    }
                    let vnull = if probe.val_kind == SIFT_CELL_STR as i32 {
                        val_strs[e].p.is_null()
                    } else {
                        val_null[e]
                    };
                    if !vnull {
                        unsafe {
                            if probe.val_kind == SIFT_CELL_INT as i32 {
                                if probe.val_is_bool {
                                    sift_rs_dyn_builder_put_bool(b_rs, ks, kl, val_ints[e] != 0);
                                } else {
                                    sift_rs_dyn_builder_put_i64(b_rs, ks, kl, val_ints[e]);
                                }
                            } else if probe.val_kind == SIFT_CELL_F8 as i32 {
                                sift_rs_dyn_builder_put_f64(b_rs, ks, kl, val_f8s[e]);
                            } else {
                                sift_rs_dyn_builder_put_str(
                                    b_rs,
                                    ks,
                                    kl,
                                    val_strs[e].p,
                                    val_strs[e].len,
                                );
                            }
                        }
                    } else if val_tags[e] == SIFT_COLTAG_JNULL {
                        unsafe { sift_rs_dyn_builder_put_null(b_rs, ks, kl) };
                    } else if val_tags[e] != 0 {
                        let jb = unsafe {
                            dyn_read_exc_jsonb(
                                &v,
                                probe.val_col,
                                e as c_int,
                                &mut jbuf,
                                row_cx,
                                scratch,
                            )?
                        };
                        if jb.is_null() {
                            unsafe { *incomplete = true };
                            break;
                        }
                        let mut pr = SiftF2StorReq::default();
                        pr.i32s[0] = 13;
                        pr.p[0] = b;
                        pr.p[1] = jb;
                        pr.p[2] = ks.cast_mut().cast();
                        pr.u32s[0] = kl;
                        unsafe { st_op_res(4, &mut pr)? };
                    }
                }
                unsafe { sift_rs_dyn_builder_end_row(b_rs) };
                if cnt > 0 {
                    unsafe { *non_empty += 1 };
                }
                elem_off += cnt;
            }
        } else {
            let mut ntags: c_int = 0;
            let mut cells = vec![empty_str; SIFT_GRANULE_ROWS];
            host_try(|eb| unsafe {
                sift_rs_granule_strs_range(
                    &v,
                    probe.jsonb_col,
                    0,
                    c_int::from(gd.nrows),
                    true,
                    cells.as_mut_ptr(),
                    eb,
                )
            })?;
            host_try(|eb| unsafe {
                sift_rs_granule_tags(&v, probe.jsonb_col, tags.as_mut_ptr(), &mut ntags, eb)
            })?;
            unsafe { sift_r3_mcxt_switch(scratch) };
            for row in 0..usize::from(gd.nrows) {
                if tags[row] == SIFT_COLTAG_WIDE_BLOB && probe.has_wide_blob_reader {
                    let mut er: CExcReader = unsafe { core::mem::zeroed() };
                    let mut rlen: u32 = 0;
                    let mut rref: *const c_char = ptr::null();
                    let wres = host_try(|eb| unsafe {
                        sift_rs_granule_exc_payload_in(
                            &v,
                            probe.jsonb_col,
                            row as c_int,
                            &mut er,
                            &mut rlen,
                            &mut rref,
                            eb,
                        )
                    })
                    .and_then(|()| -> Result<bool, SiftError> {
                        if !rref.is_null() && rlen > 0 {
                            let mut wr = st_req(4, 0, rel, probe.store);
                            wr.p[2] = rref.cast_mut().cast();
                            wr.p[3] = row_cx;
                            wr.u32s[0] = rlen;
                            unsafe { st_op_res(3, &mut wr)? };
                            let mut jr =
                                st_req(12, 0, wr.u64s[0] as usize as *mut c_void, ptr::null_mut());
                            unsafe { st_op_res(4, &mut jr)? };
                            let mut ar = st_req(12, 5, b, jr.p[1]);
                            unsafe { st_op_res(4, &mut ar)? };
                            unsafe { *non_empty += 1 };
                            return Ok(true);
                        }
                        Ok(false)
                    });
                    unsafe { sift_exc_reader_close(&mut er) };
                    if wres? {
                        continue;
                    }
                }
                let jb = unsafe {
                    dyn_decode_jsonb(cells[row].p, cells[row].len, &mut jbuf, row_cx, scratch)?
                };
                if !jb.is_null() {
                    let mut ar = st_req(12, 5, b, jb);
                    unsafe { st_op_res(4, &mut ar)? };
                    unsafe { *non_empty += 1 };
                    continue;
                }
                unsafe {
                    sift_rs_dyn_builder_begin_row(b_rs);
                    sift_rs_dyn_builder_end_row(b_rs);
                }
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
