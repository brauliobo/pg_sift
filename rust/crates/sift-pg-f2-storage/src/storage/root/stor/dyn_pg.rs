use crate::f2::consts::{RELKIND_INDEX, RELKIND_RELATION, SIFT_AM_COL};
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::consts::SEC_SCHEMA;
use crate::f2::storage::abi::granule::{CExcReader, CGranuleView, CStrCell};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch;
use crate::f2::storage::abi::structs::CSiftColSchema;
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::codec::shred_dyn::{
    CSiftDynConfig, sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_end_row,
    sift_rs_dyn_builder_put_bool, sift_rs_dyn_builder_put_f64, sift_rs_dyn_builder_put_i64,
    sift_rs_dyn_builder_put_null, sift_rs_dyn_builder_put_str,
};
use crate::f2::storage::granule::core::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in,
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_open, sift_rs_granule_open_part,
    sift_rs_granule_strs_range, sift_rs_granule_tags,
};
use crate::f2::storage::granule::part::write_abi::{CPartColIdentity, CPartIn, CSecInput};
use crate::f2::storage::part::base::format_abi::CDynProbe;
use crate::f2::storage::root::stor::{
    PartitionTier, StorageMetadata, stor_rel_att, stor_rel_info, stor_store_info,
};
use crate::f2::storage::store::store_open_impl;
use crate::guard::call_host;
use crate::host::sift_rs_tbl_f2_schema_identities;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT,
    SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const SIFT_DYN_SUBCOL_DEFAULT: u32 = 256;
const SIFT_DYN_BLOB_THRESHOLD: u32 = 4096;
/* ---- Dyn JSONB builder / probe / granule processor (in Rust!) ---- */
#[inline]
unsafe fn varlena_size_any(p: *const u8) -> usize {
    unsafe {
        let b0 = *p;
        if (b0 & 1) != 0 {
            if b0 == 1 {
                return 1 + usize::from({ *p.add(1) });
            }
            return usize::from(b0 >> 1);
        }
        let h = u32::from_ne_bytes({ *(p.cast::<[u8; 4]>()) });
        ((h >> 2) & 0x3FFF_FFFF) as usize
    }
}
#[inline]
fn varlena_is_extended(p: *const u8) -> bool {
    let b0 = unsafe { *p };
    (b0 & 1) != 0 || (b0 & 2) != 0
}
unsafe fn dyn_decode_jsonb(
    p: *const c_char,
    len: u32,
    jbuf: &mut Vec<u8>,
    row_cx: *mut sift_abi::HostMemCtx,
    scratch: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        if p.is_null() || len < 1 {
            return Ok(ptr::null_mut());
        }
        let l = len as usize;
        if jbuf.len() < l {
            jbuf.resize(l.max(4096), 0);
        }
        ptr::copy_nonoverlapping(p.cast::<u8>(), jbuf.as_mut_ptr(), l);
        if { varlena_size_any(jbuf.as_ptr()) } > l {
            return Ok(ptr::null_mut());
        }
        if !{ varlena_is_extended(jbuf.as_ptr()) } {
            return Ok(jbuf.as_mut_ptr().cast());
        }
        sift_r3_mcxt_switch(row_cx);
        let mut r = PartitionTier::new(12, 0, (jbuf.as_mut_ptr()).cast());
        let res = r.read_result();
        sift_r3_mcxt_switch(scratch);
        res?;
        Ok(r.partition)
    }
}
pub unsafe fn sift_r3_dyn_probe_rel_try(
    rel: *mut HostRel,
    pin: *const CPartIn,
    secs: *const CSecInput,
    nsec: c_int,
    out: &mut CDynProbe,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = CDynProbe::default();
        let res = (|| -> Result<(), SiftError> {
            let ri = stor_rel_info(rel, ptr::null_mut());
            let is_index = ri.result_code == RELKIND_INDEX;
            let mut chk = StorageMetadata::new(9, 0, rel.cast());
            chk.inspect();
            let mut idx_chk = StorageMetadata::new(5, 5, rel.cast());
            idx_chk.inspect();
            if is_index {
                if idx_chk.mode == 0 {
                    return Ok(());
                }
            } else if ri.result_code != RELKIND_RELATION || chk.detail == 0 {
                return Ok(());
            }
            let store = store_open_impl(rel)?;
            if store.is_null() {
                return Ok(());
            }
            let s0 = stor_store_info(store, 0);
            let s1 = stor_store_info(store, 1);
            let o = &mut *out;
            o.is_index = is_index;
            o.store = store.cast();
            o.has_wide_blob_reader = s0.width != 0;
            let td_natts = stor_rel_att(rel, -1).mode;
            let store_natts = s0.result_code;
            let store_ncols = s0.mode;
            let pin_ncols = i32::from({ (*pin).ncols });
            let kinds = s0.kinds.cast::<i32>();
            if is_index {
                let ncols = store_ncols.min(pin_ncols);
                let schema_ptr = s0.schema.cast::<CSiftColSchema>();
                if s0.host.is_null() || s0.block != SIFT_AM_COL as u32 || schema_ptr.is_null() {
                    return Ok(());
                }
                let schema = &*schema_ptr;
                for a in 1..=td_natts.min(store_natts) {
                    let ai = stor_rel_att(rel, a - 1);
                    if ai.detail != 0 || ai.oid != JSONBOID {
                        continue;
                    }
                    let attname = { CStr::from_ptr(ai.name.cast()) }.to_bytes();
                    let mut gcol = -1i32;
                    for (c, d) in { sift_pg_base::guard::opt_slice(schema.cols, ncols as usize) }
                        .iter()
                        .enumerate()
                    {
                        if i32::from(d.attno) == a
                            && d.kind == SIFT_COLK_GROUP
                            && d.parent < 0
                            && !d.path.is_null()
                        {
                            let pb = { CStr::from_ptr(d.path) }.to_bytes();
                            if pb.starts_with(attname) && &pb[attname.len()..] == b".*" {
                                gcol = c as i32;
                                break;
                            }
                        }
                    }
                    if gcol < 0 || { *kinds.add(gcol as usize) } != SIFT_CELL_INT as i32 {
                        continue;
                    }
                    let mut kcol = -1i32;
                    let mut vcol = -1i32;
                    let mut nvals = 0i32;
                    for (c, d) in { sift_pg_base::guard::opt_slice(schema.cols, ncols as usize) }
                        .iter()
                        .enumerate()
                    {
                        if i32::from(d.parent) != gcol {
                            continue;
                        }
                        let is_key = d.store == SIFT_COLS_STR && !d.path.is_null() && {
                            CStr::from_ptr(d.path)
                        }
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
                    if kcol < 0 || vcol < 0 || nvals != 1 || { *kinds.add(kcol as usize) }
                        != SIFT_CELL_STR as i32
                    {
                        continue;
                    }
                    let vk = { *kinds.add(vcol as usize) } as u32;
                    if vk != SIFT_CELL_INT && vk != SIFT_CELL_F8 && vk != SIFT_CELL_STR {
                        continue;
                    }
                    o.ok = true;
                    o.jsonb_att = a;
                    o.group_col = gcol;
                    o.key_col = kcol;
                    o.val_col = vcol;
                    o.val_kind = vk as i32;
                    o.val_is_bool = { (*schema.cols.add(vcol as usize)).r#type } == SIFT_COLT_BOOL;
                    break;
                }
            } else {
                let path_first = s1.store.cast::<i32>();
                let att_first = s0.metadata.cast::<i32>();
                let mut jsonb_att = 0i32;
                for a in 1..=td_natts.min(store_natts) {
                    let ai = stor_rel_att(rel, a - 1);
                    if ai.detail == 0
                        && ai.oid == JSONBOID
                        && (path_first.is_null() || { *path_first.add(a as usize) } < 0)
                    {
                        jsonb_att = a;
                        break;
                    }
                }
                if jsonb_att == 0 {
                    return Ok(());
                }
                let mut jsonb_col = *att_first.add(jsonb_att as usize);
                let mut schema_sec: Option<&CSecInput> = None;
                for s in { sift_pg_base::guard::opt_slice(secs, nsec as usize) } {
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
                    let mut ids_raw = ptr::null();
                    {
                        sift_rs_tbl_f2_schema_identities(
                            ss.data.cast(),
                            ss.len,
                            &mut nids,
                            &mut ids_raw,
                        )
                    }?;
                    let ids = ids_raw.cast::<CPartColIdentity>();
                    if !ids.is_null() {
                        jsonb_col = -1;
                        for (p, id) in {
                            sift_pg_base::guard::opt_slice(
                                ids,
                                (nids.min(pin_ncols)).max(0) as usize,
                            )
                        }
                        .iter()
                        .enumerate()
                        {
                            if i32::from(id.attnum) == jsonb_att
                                && id.path_hash16 == 0
                                && u32::from(id.phys_kind) == SIFT_CELL_STR
                            {
                                jsonb_col = p as i32;
                                break;
                            }
                        }
                    }
                } else if jsonb_col < 0 || jsonb_col >= store_ncols || {
                    *kinds.add(jsonb_col as usize)
                } != SIFT_CELL_STR as i32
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
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_dyn_builder_create_try(
    jsonb_att: i16,
    granule_rows: u32,
    gran_ends: *const u32,
    ng: u32,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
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
    let mut r = PartitionTier::new(12, 2, ((&raw const cfg).cast_mut()).cast());
    let st = unsafe { r.read(err) };
    if st == SiftStatus::Ok {
        *out = r.partition;
    }
    st
}
pub unsafe fn sift_r3_dyn_builder_free(b: *mut c_void) {
    if b.is_null() {
        return;
    }
    let mut r = PartitionTier::new(12, 3, b.cast());
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { r.read(&mut eb) };
}
pub unsafe fn sift_r3_dyn_builder_finish_serialize_try(
    b: *mut c_void,
    is_index: bool,
    out_cx: *mut sift_abi::HostMemCtx,
    wire_out: &mut *mut c_void,
    len_out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: out_cx.cast(),
        ..PartitionTier::new(12, 4, b.cast())
    };
    r.result_code = i32::from(is_index);
    let st = unsafe { r.read(err) };
    if st == SiftStatus::Ok {
        *wire_out = r.data.cast();
        *len_out = r.value;
    }
    st
}
unsafe fn dyn_read_exc_jsonb(
    v: &CGranuleView,
    col: c_int,
    row: c_int,
    jbuf: &mut Vec<u8>,
    row_cx: *mut sift_abi::HostMemCtx,
    scratch: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut er: CExcReader = core::mem::zeroed();
        let mut rlen: u32 = 0;
        let mut rref = ptr::null();
        let res = { sift_rs_granule_exc_payload_in(v, col, row, &mut er, &mut rlen, &mut rref) }
            .and_then(|()| dyn_decode_jsonb(rref, rlen, jbuf, row_cx, scratch));
        sift_exc_reader_close(&mut er);
        res
    }
}
#[derive(Debug)]
pub struct SiftR3DynProcessGranuleTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub rel: *mut HostRel,
    pub probe: &'a0 CDynProbe,
    pub tmp_part: *const c_void,
    pub has_dicts: bool,
    pub rec: *const c_char,
    pub data_len: u32,
    pub gd_ptr: *const CGranuleDesc,
    pub b: *mut c_void,
    pub row_cx: *mut sift_abi::HostMemCtx,
    pub scratch: *mut sift_abi::HostMemCtx,
    pub non_empty: &'a1 mut u64,
    pub incomplete: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_r3_dyn_process_granule_try(
    SiftR3DynProcessGranuleTryArgs {
        rel,
        probe,
        tmp_part,
        has_dicts,
        rec,
        data_len,
        gd_ptr,
        b,
        row_cx,
        scratch,
        non_empty,
        incomplete,
        err,
    }: SiftR3DynProcessGranuleTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (gd, b_rs) = (&*gd_ptr, *(b.cast::<*mut c_void>()));
            let mut tags = vec![0u8; SIFT_GRANULE_ROWS];
            let mut jbuf: Vec<u8> = Vec::new();
            sift_r3_mcxt_switch(row_cx);
            let mut v = core::mem::zeroed::<CGranuleView>();
            call_host(|eb| {
                if has_dicts {
                    sift_pg_base::guard::run_ffi(eb, || {
                        sift_rs_granule_open_part(
                            rel,
                            tmp_part.cast(),
                            rec,
                            data_len,
                            gd_ptr.cast(),
                            &mut v,
                        )
                    })
                } else {
                    sift_pg_base::guard::run_ffi(eb, || {
                        sift_rs_granule_open(rec, data_len, gd_ptr.cast(), &mut v)
                    })
                }
            })?;
            let empty_str = CStrCell {
                p: ptr::null(),
                len: 0,
                isnull: true,
            };
            if probe.is_index {
                let mut nelems: c_int = 0;
                { sift_rs_granule_chunk_len(&v, probe.key_col, &mut nelems) }?;
                let mut val_nelems: c_int = 0;
                { sift_rs_granule_chunk_len(&v, probe.val_col, &mut val_nelems) }?;
                let mut elem_off: u32 = 0;
                if nelems < 0 || nelems != val_nelems {
                    {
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
                {
                    sift_rs_granule_ints(
                        &v,
                        probe.group_col,
                        g_cnt.as_mut_ptr(),
                        g_null.as_mut_ptr(),
                    )
                }?;
                { sift_rs_granule_tags(&v, probe.group_col, tags.as_mut_ptr(), &mut ntags) }?;
                if ne > 0 {
                    {
                        sift_rs_granule_strs_range(
                            &v,
                            probe.key_col,
                            0,
                            nelems,
                            true,
                            key_cells.as_mut_ptr(),
                        )
                    }?;
                    { sift_rs_granule_tags(&v, probe.val_col, val_tags.as_mut_ptr(), &mut ntags) }?;
                    if probe.val_kind == SIFT_CELL_INT as i32 {
                        {
                            sift_rs_granule_ints(
                                &v,
                                probe.val_col,
                                val_ints.as_mut_ptr(),
                                val_null.as_mut_ptr(),
                            )
                        }?;
                    } else if probe.val_kind == SIFT_CELL_F8 as i32 {
                        {
                            sift_rs_granule_f8(
                                &v,
                                probe.val_col,
                                val_f8s.as_mut_ptr(),
                                val_null.as_mut_ptr(),
                            )
                        }?;
                    } else {
                        {
                            sift_rs_granule_strs_range(
                                &v,
                                probe.val_col,
                                0,
                                nelems,
                                true,
                                val_strs.as_mut_ptr(),
                            )
                        }?;
                    }
                }
                sift_r3_mcxt_switch(scratch);
                for row in 0..usize::from(gd.nrows) {
                    if *incomplete {
                        break;
                    }
                    if g_null[row] {
                        if tags[row] == SIFT_COLTAG_OBJECT {
                            let jb = {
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
                                *incomplete = true;
                                break;
                            }
                            let mut ar = PartitionTier {
                                partition: jb,
                                ..PartitionTier::new(12, 5, b.cast())
                            };
                            ar.read_result()?;
                            *non_empty += 1;
                        } else {
                            {
                                sift_rs_dyn_builder_begin_row(b_rs);
                                sift_rs_dyn_builder_end_row(b_rs);
                            }
                        }
                        continue;
                    }
                    if g_cnt[row] < 0 || elem_off + (g_cnt[row] as u32) > nelems as u32 {
                        *incomplete = true;
                        break;
                    }
                    let cnt = g_cnt[row] as u32;
                    sift_rs_dyn_builder_begin_row(b_rs);
                    for e in (elem_off as usize)..((elem_off + cnt) as usize) {
                        let ks = key_cells[e].p;
                        let kl = key_cells[e].len;
                        if ks.is_null() {
                            *incomplete = true;
                            break;
                        }
                        let vnull = if probe.val_kind == SIFT_CELL_STR as i32 {
                            val_strs[e].p.is_null()
                        } else {
                            val_null[e]
                        };
                        if !vnull {
                            {
                                if probe.val_kind == SIFT_CELL_INT as i32 {
                                    if probe.val_is_bool {
                                        sift_rs_dyn_builder_put_bool(
                                            b_rs,
                                            ks,
                                            kl,
                                            val_ints[e] != 0,
                                        );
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
                            sift_rs_dyn_builder_put_null(b_rs, ks, kl);
                        } else if val_tags[e] != 0 {
                            let jb = {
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
                                *incomplete = true;
                                break;
                            }
                            let mut pr = PartitionTier {
                                partition: jb.cast(),
                                data: ks.cast_mut().cast(),
                                oid: kl,
                                ..PartitionTier::new(13, 0, b.cast())
                            };
                            pr.read_result()?;
                        }
                    }
                    sift_rs_dyn_builder_end_row(b_rs);
                    if cnt > 0 {
                        *non_empty += 1;
                    }
                    elem_off += cnt;
                }
            } else {
                let mut ntags: c_int = 0;
                let mut cells = vec![empty_str; SIFT_GRANULE_ROWS];
                {
                    sift_rs_granule_strs_range(
                        &v,
                        probe.jsonb_col,
                        0,
                        c_int::from(gd.nrows),
                        true,
                        cells.as_mut_ptr(),
                    )
                }?;
                { sift_rs_granule_tags(&v, probe.jsonb_col, tags.as_mut_ptr(), &mut ntags) }?;
                sift_r3_mcxt_switch(scratch);
                for row in 0..usize::from(gd.nrows) {
                    if tags[row] == SIFT_COLTAG_WIDE_BLOB && probe.has_wide_blob_reader {
                        let mut er = CExcReader::default();
                        let mut rlen: u32 = 0;
                        let mut rref = ptr::null();
                        let wres = {
                            sift_rs_granule_exc_payload_in(
                                &v,
                                probe.jsonb_col,
                                row as c_int,
                                &mut er,
                                &mut rlen,
                                &mut rref,
                            )
                        }
                        .and_then(|()| -> Result<bool, SiftError> {
                            if !rref.is_null() && rlen > 0 {
                                let mut wr = PartitionTier {
                                    partition: probe.store.cast(),
                                    ..PartitionTier::new(4, 0, rel.cast())
                                };
                                wr.data = rref.cast_mut().cast();
                                wr.source = row_cx.cast();
                                wr.oid = rlen;
                                wr.partition_result()?;
                                let mut jr = PartitionTier::new(
                                    12,
                                    0,
                                    core::ptr::with_exposed_provenance_mut(wr.value as usize),
                                );
                                jr.read_result()?;
                                let mut ar = PartitionTier {
                                    partition: jr.partition,
                                    ..PartitionTier::new(12, 5, b.cast())
                                };
                                ar.read_result()?;
                                *non_empty += 1;
                                return Ok(true);
                            }
                            Ok(false)
                        });
                        sift_exc_reader_close(&mut er);
                        if wres? {
                            continue;
                        }
                    }
                    let jb =
                        dyn_decode_jsonb(cells[row].p, cells[row].len, &mut jbuf, row_cx, scratch)?;
                    if !jb.is_null() {
                        let mut ar = PartitionTier {
                            partition: jb,
                            ..PartitionTier::new(12, 5, b.cast())
                        };
                        ar.read_result()?;
                        *non_empty += 1;
                        continue;
                    }
                    {
                        sift_rs_dyn_builder_begin_row(b_rs);
                        sift_rs_dyn_builder_end_row(b_rs);
                    }
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
