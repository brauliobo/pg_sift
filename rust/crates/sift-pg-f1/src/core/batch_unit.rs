use crate::c::CAbiHost;
use crate::core::batch::{
    BitmapField, batch_check_keys_inner, batch_group_end_inner, batch_reserve_rows_inner, batch_resize_rows_inner,
    batch_row_begin_inner, bitmap_set_inner, leaf_fits_inner, leaf_is_str, str_record_inner, vals_put_inner,
    vals_put_var_inner, vals_reserve_inner, vals_resize_inner,
};
use crate::core::f1_limit;
use crate::core::unit_read::{sift_rs_cunit_keys, sift_rs_cunit_row_keys, unit_chunk};
use crate::core::{SIFT_COLENC_ISTR, SiftCUnitViewC, SiftColBatchC, bit_test, intern_text};
use crate::table::col::dict::{SiftCDictC, cdict_len};
use crate::table::col::dict_order::sift_cdict_str;
use crate::table::host_helpers::host_alloc;
use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_api::format::SIFT_COL_DICT_MAX_BYTES;
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[derive(Default)]
struct UnitLeaf<'u> {
    present: bool,
    c: Chunk<'u>,
    key: Vec<i64>,
    remap: Vec<u32>,
    eoff: Vec<u32>,
    voff: Vec<u32>,
    vb: Vec<u8>,
    tag: Vec<u8>,
    inl: bool,
}
pub unsafe fn sift_cbatch_reserve(batch: Option<&mut SiftColBatchC>, rows: u32) {
    unsafe {
        let Some(br) = batch else {
            return;
        };
        let want = br.nrows + rows;
        if want > br.rowcap {
            batch_resize_rows_inner(br, want);
        }
        let sr = &*br.schema;
        let ncols = sr.ncols();
        let mcxt = br.mcxt.as_ref();
        for (cdef, v) in sr.cols().iter().zip(opt_slice_mut(br.col, ncols)) {
            if cdef.parent < 0 && cdef.kind != SIFT_COLK_GROUP && v.n + rows > v.cap {
                vals_resize_inner(mcxt, v, v.n + rows);
            }
        }
    }
}
fn unit_emit(
    dst: &mut SiftColBatchC,
    sdict: Option<&SiftCDictC>,
    lf: &mut UnitLeaf<'_>,
    col: usize,
    slot: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mcxt = dst.mcxt.as_ref();
        let ncols = (&*dst.schema).ncols();
        let mut isnull = !lf.present || lf.c.nulls.get(slot);
        let mut ovf = lf.present && lf.c.ovf.get(slot);
        let mut tag = if lf.present && !lf.tag.is_empty() { lf.tag[slot as usize] } else { SIFT_COLTAG_UNKNOWN };
        let mut key = if isnull { 0 } else { lf.key[slot as usize] };
        if lf.inl || !lf.voff.is_empty() {
            let s0 = if !lf.voff.is_empty() { lf.voff[slot as usize] as usize } else { 0 };
            let bytes = if isnull {
                &[][..]
            } else {
                lf.vb
                    .get(s0..)
                    .and_then(|tail| tail.get(..key as usize))
                    .ok_or_else(|| SiftError::corrupt_data("invalid column unit: string outside value buffer"))?
            };
            if !isnull && !leaf_fits_inner(dst, col, (s0 < lf.vb.len()).then_some(bytes), key as u32) {
                isnull = true;
                ovf = true;
                tag = SIFT_COLTAG_UNKNOWN;
            }
            if lf.inl {
                let code_key = if isnull {
                    0
                } else {
                    let ddict = opt_slice(dst.dict, ncols)[col];
                    i64::from(intern_text(ddict, bytes)?)
                };
                vals_put_inner(mcxt, &mut opt_slice_mut(dst.col, ncols)[col], code_key, isnull, ovf, tag);
                if !isnull {
                    str_record_inner(dst, col, key as u32);
                }
            } else {
                let def_ref = &(&*dst.schema).cols()[col];
                let cv = &mut opt_slice_mut(dst.col, ncols)[col];
                vals_put_var_inner(mcxt, cv, def_ref, bytes, isnull, ovf, tag)?;
            }
            return Ok(());
        }
        if !isnull && !lf.remap.is_empty() {
            let Some(sdict) = sdict else {
                return Err(SiftError::corrupt_data("invalid column unit: missing dictionary"));
            };
            let sn = sdict.n;
            if key < 0 || key >= i64::from(sn) {
                return Err(SiftError::corrupt_data(format!(
                    "invalid column unit: dictionary code {key} is outside the dictionary of {sn} values"
                )));
            }
            let ddict = opt_slice(dst.dict, ncols)[col];
            let dict_lim = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES as i64).max(0) as u64;
            let cur = lf.remap[key as usize];
            if cur != u32::MAX {
                let dlong = opt_slice(dst.col, ncols)[col].str_long;
                let dnbytes = (&*ddict).nbytes as u64;
                if dlong || dnbytes > dict_lim {
                    let clen = cdict_len(&*ddict, cur);
                    if !leaf_fits_inner(dst, col, None, clen) {
                        vals_put_inner(
                            mcxt,
                            &mut opt_slice_mut(dst.col, ncols)[col],
                            0,
                            true,
                            true,
                            SIFT_COLTAG_UNKNOWN,
                        );
                        return Ok(());
                    }
                }
                key = i64::from(cur);
            } else {
                let mut slen = 0u32;
                let sdict_look = sdict.look;
                let s = if !sdict_look.is_null() {
                    #[cfg(feature = "host-pg")]
                    {
                        let mut out = core::ptr::null();
                        crate::seg::dict_search_exports::sift_rs_look_str(sdict_look, key as u32, &mut slen, &mut out)?;
                        out
                    }
                    #[cfg(not(feature = "host-pg"))]
                    {
                        ((&*sdict_look).str_fn)(sdict_look, key as u32, &mut slen)
                    }
                } else {
                    sift_cdict_str(sdict, key as u32, &mut slen)
                };
                let s_bytes = opt_slice(s.cast::<u8>(), slen as usize);
                if !leaf_fits_inner(dst, col, Some(s_bytes), slen) {
                    vals_put_inner(mcxt, &mut opt_slice_mut(dst.col, ncols)[col], 0, true, true, SIFT_COLTAG_UNKNOWN);
                    return Ok(());
                }
                let code = intern_text(ddict, s_bytes)?;
                lf.remap[key as usize] = code;
                key = i64::from(code);
            }
            let clen = cdict_len(&*ddict, key as u32);
            str_record_inner(dst, col, clen);
        }
        vals_put_inner(mcxt, &mut opt_slice_mut(dst.col, ncols)[col], key, isnull, ovf, tag);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_cunit_decode(
    v: *const SiftCUnitViewC,
    sb: u32,
    dicts: *const *mut SiftCDictC,
    live: *const u64,
    rows: *const u32,
    m: u32,
    want: *const bool,
    dst: *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if v.is_null() || dst.is_null() {
                return Ok(());
            }
            let (vr, dr) = (&*v, &mut *dst);
            let sr = &*vr.schema;
            let ncols = sr.ncols();
            let d_ncols = (*dr.schema).ncols_raw();
            if d_ncols != sr.ncols_raw() || dr.sb != sb {
                return Err(SiftError::invalid(
                    "sift_col: a unit is decoded into a batch of its own schema and superblock".to_owned(),
                ));
            }
            let mut keys = vec![0u64; (vr.nrows as usize).max(1)];
            if !rows.is_null() {
                let mut some = vec![0u64; (m as usize) + 1];
                let mut eb = SiftErrBuf::default();
                let st = sift_rs_cunit_row_keys(v, sb, rows, m, some.as_mut_ptr(), &mut eb);
                if st != SiftStatus::Ok {
                    return Err(sift_pg_base::guard::err_from_buf(st, &eb));
                }
                let rslice = crate::guard::opt_slice(rows, m as usize);
                for (j, &r) in rslice.iter().enumerate() {
                    keys[r as usize] = some[j];
                }
            } else {
                let mut eb = SiftErrBuf::default();
                let st = sift_rs_cunit_keys(v, sb, keys.as_mut_ptr(), &mut eb);
                if st != SiftStatus::Ok {
                    return Err(sift_pg_base::guard::err_from_buf(st, &eb));
                }
            }
            let cols = sr.cols();
            let want_sl = opt_slice(want, ncols);
            let dicts_sl = opt_slice(dicts, ncols);
            let rslice = opt_slice(rows, m as usize);
            let mut lf: Vec<UnitLeaf<'_>> = (0..ncols).map(|_| UnitLeaf::default()).collect();
            for (col, cdef) in cols.iter().enumerate() {
                if !want_sl.is_empty() && !want_sl[col] {
                    continue;
                }
                let l = &mut lf[col];
                let Some(chunk) = unit_chunk(vr, col)? else {
                    continue;
                };
                (l.present, l.c) = (true, chunk);
                l.key = vec![0i64; (l.c.n as usize).max(1)];
                l.inl = l.c.enc == SIFT_COLENC_ISTR;
                if !rows.is_null()
                    && cdef.kind == SIFT_COLK_SCALAR
                    && cdef.parent < 0
                    && cdef.store != SIFT_COLS_VAR
                    && !l.inl
                {
                    let mut some = vec![0i64; (m as usize).max(1)];
                    l.c.keys_at(&CAbiHost, rslice, &mut some)?;
                    for (j, &r) in rslice.iter().enumerate() {
                        l.key[r as usize] = some[j];
                    }
                } else {
                    l.c.keys_into(&CAbiHost, &mut l.key)?;
                }
                let mut tags = vec![0u8; (l.c.n as usize).max(1)];
                if l.c.tags_into(&mut tags) {
                    l.tag = tags;
                }
                if cdef.store == SIFT_COLS_VAR || l.inl {
                    (l.voff, l.vb) = l.c.texts(&CAbiHost)?;
                }
                if leaf_is_str(cdef) && !l.inl {
                    let dn = (&*dicts_sl[col]).n as usize;
                    l.remap = vec![u32::MAX; dn.max(1)];
                }
                if cdef.kind == SIFT_COLK_GROUP {
                    l.eoff = Vec::with_capacity((vr.nrows as usize) + 1);
                    l.eoff.push(0u32);
                    let mut acc = 0u64;
                    for r in 0..(vr.nrows as usize) {
                        let cnt = l.key[r] as u64;
                        if cnt > u64::from(u32::MAX) || acc + cnt > u64::from(u32::MAX) {
                            return Err(SiftError::corrupt_data(format!(
                                "invalid column unit: the group counts of leaf {col} add up to more than {} elements",
                                u32::MAX
                            )));
                        }
                        acc += cnt;
                        l.eoff.push(acc as u32);
                    }
                }
            }
            for (col, cdef) in cols.iter().enumerate() {
                if cdef.parent >= 0 && lf[col].present {
                    let peoff = &lf[cdef.parent as usize].eoff;
                    let expect = if !peoff.is_empty() { peoff[vr.nrows as usize] } else { 0 };
                    if lf[col].c.n != expect {
                        return Err(SiftError::corrupt_data(format!(
                            "invalid column unit: group leaf {col} has {} values for {expect} elements",
                            lf[col].c.n
                        )));
                    }
                }
            }
            let plain_cols = !rows.is_null()
                && cols.iter().enumerate().all(|(col, cdef)| {
                    let skip = !want_sl.is_empty() && !want_sl[col];
                    skip || (cdef.parent < 0 && cdef.kind != SIFT_COLK_GROUP && !lf[col].inl && lf[col].voff.is_empty())
                });
            if plain_cols {
                let mcxt = dr.mcxt.as_ref();
                batch_reserve_rows_inner(dr, m);
                let dkeys = opt_slice_mut(dr.keys, (dr.nrows as usize) + (m as usize));
                for (i, &r) in rslice.iter().enumerate() {
                    dkeys[(dr.nrows as usize) + i] = keys[r as usize];
                }
                batch_check_keys_inner(dr, m, true)?;
                for (col, l) in lf.iter_mut().enumerate().take(ncols) {
                    if !want_sl.is_empty() && !want_sl[col] {
                        continue;
                    }
                    if l.present && l.remap.is_empty() {
                        let dv = &mut opt_slice_mut(dr.col, ncols)[col];
                        vals_reserve_inner(mcxt, dv, m);
                        let dv_keys = opt_slice_mut(dv.key, (dv.n as usize) + (m as usize));
                        for (i, &r) in rslice.iter().enumerate() {
                            dv_keys[(dv.n as usize) + i] = l.key[r as usize];
                        }
                        for (bits, field) in [(&l.c.nulls, BitmapField::Nulls), (&l.c.ovf, BitmapField::Ovf)] {
                            if bits.is_empty() {
                                continue;
                            }
                            for (i, &r) in rslice.iter().enumerate() {
                                if bits.get(r) {
                                    bitmap_set_inner(mcxt, dv, field, dv.n + i as u32);
                                }
                            }
                        }
                        if !l.tag.is_empty() {
                            for (i, &r) in rslice.iter().enumerate() {
                                let t = l.tag[r as usize];
                                if t != SIFT_COLTAG_UNKNOWN {
                                    if dv.otag.is_null() {
                                        dv.otag = host_alloc(dr.mcxt, dv.cap as usize, 1, true).cast::<u8>();
                                    }
                                    opt_slice_mut(dv.otag, dv.cap as usize)[(dv.n as usize) + i] = t;
                                }
                            }
                        }
                        dv.n += m;
                    } else {
                        let sdict = dicts_sl.get(col).and_then(|&d| d.as_ref());
                        for &r in rslice {
                            unit_emit(dr, sdict, l, col, r)?;
                        }
                    }
                }
                dr.nrows += m;
                return Ok(());
            }
            let total = if !rows.is_null() { m } else { vr.nrows };
            for i in 0..total {
                let r = if !rslice.is_empty() { rslice[i as usize] } else { i };
                if rows.is_null() && !live.is_null() && !bit_test(live, r) {
                    continue;
                }
                batch_row_begin_inner(dr, keys[r as usize])?;
                for (col, cdef) in cols.iter().enumerate() {
                    if cdef.parent >= 0 || (!want_sl.is_empty() && !want_sl[col]) {
                        continue;
                    }
                    let sdict = dicts_sl.get(col).and_then(|&d| d.as_ref());
                    unit_emit(dr, sdict, &mut lf[col], col, r)?;
                    if cdef.kind != SIFT_COLK_GROUP {
                        continue;
                    }
                    let (e0, e1) =
                        if lf[col].present { (lf[col].eoff[r as usize], lf[col].eoff[r as usize + 1]) } else { (0, 0) };
                    batch_group_end_inner(dr, col, e1 - e0);
                    if lf[col].present {
                        for (ch, chdef) in cols.iter().enumerate().skip(col + 1) {
                            if i32::from(chdef.parent) == col as i32 {
                                let ch_dict = dicts_sl.get(ch).and_then(|&d| d.as_ref());
                                for j in e0..e1 {
                                    unit_emit(dr, ch_dict, &mut lf[ch], ch, j)?;
                                }
                            }
                        }
                    }
                }
                dr.nrows += 1;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
