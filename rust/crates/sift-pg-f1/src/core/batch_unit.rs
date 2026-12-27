//! C-ABI FFI exports for Format 1 unit-to-batch decoding (`src/col/f1/portable.h`),
//! replacing `src/col/f1/batch/unit.c`.

use core::ffi::c_char;
use core::{ptr, slice};
use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_api::format::SIFT_COL_DICT_MAX_BYTES;
use sift_host::SiftError;

use crate::core::batch::{
    batch_check_keys_inner, batch_group_end_inner, batch_reserve_rows_inner,
    batch_resize_rows_inner, batch_row_begin_inner, bitmap_set_inner, leaf_fits_inner, leaf_is_str,
    str_record_inner, vals_put_inner, vals_put_var_inner, vals_reserve_inner, vals_resize_inner,
};
use crate::core::chunk::{decode_chunk_i64_inner, decode_strs_inner, sift_cchunk_tags};
use crate::core::chunk_dec::sift_rs_cchunk_decode_sel;
use crate::core::f1_limit;
use crate::core::unit_read::{sift_rs_cunit_chunk, sift_rs_cunit_keys, sift_rs_cunit_row_keys};
use crate::core::{SIFT_COLENC_ISTR, SiftCChunkC, SiftCUnitViewC, SiftColBatchC, bit_test};
use crate::table::col::dict::{SiftCDictC, cdict_len, sift_rs_cdict_intern};
use crate::table::col::dict_order::sift_cdict_str;
use crate::table::host_helpers::host_alloc;

struct UnitLeaf {
    present: bool,
    c: SiftCChunkC,
    key: Vec<i64>,
    remap: Vec<u32>,
    eoff: Vec<u32>,
    voff: Vec<u32>,
    vb: Vec<u8>,
    tag: Vec<u8>,
    inl: bool,
}

impl Default for UnitLeaf {
    fn default() -> Self {
        Self {
            present: false,
            c: SiftCChunkC::zeroed(),
            key: Vec::new(),
            remap: Vec::new(),
            eoff: Vec::new(),
            voff: Vec::new(),
            vb: Vec::new(),
            tag: Vec::new(),
            inl: false,
        }
    }
}

/// Reserves capacity for `rows` additional rows in `b` (`sift_cbatch_reserve`).
///
/// # Safety
/// `b` must be a valid `SiftColBatchC`.
pub unsafe fn sift_cbatch_reserve(b: *mut SiftColBatchC, rows: u32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        let want = br.nrows + rows;
        if want > br.rowcap {
            batch_resize_rows_inner(br, want);
        }
        let sr = &*br.schema;
        let ncols = sr.ncols.max(0) as usize;
        let cols = slice::from_raw_parts(sr.cols, ncols);
        let mcxt = br.mcxt;
        for (i, cdef) in cols.iter().enumerate() {
            let v = &mut *br.col.add(i);
            if cdef.parent < 0 && cdef.kind != SIFT_COLK_GROUP && v.n + rows > v.cap {
                vals_resize_inner(mcxt, v, v.n + rows);
            }
        }
    }
}

fn unit_emit(
    dst: &mut SiftColBatchC,
    dicts: *const *mut SiftCDictC,
    lf: &mut UnitLeaf,
    col: usize,
    slot: u32,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mcxt = dst.mcxt;
        let mut isnull = !lf.present || bit_test(lf.c.nulls, slot);
        let mut ovf = lf.present && bit_test(lf.c.ovf, slot);
        let mut tag = if lf.present && !lf.tag.is_empty() {
            lf.tag[slot as usize]
        } else {
            SIFT_COLTAG_UNKNOWN
        };
        let mut key = if isnull { 0 } else { lf.key[slot as usize] };

        if lf.inl || !lf.voff.is_empty() {
            let s0 = if !lf.voff.is_empty() {
                lf.voff[slot as usize] as usize
            } else {
                0
            };
            let sptr = if s0 < lf.vb.len() {
                lf.vb.as_ptr().add(s0)
            } else {
                ptr::null()
            };
            if !isnull && !leaf_fits_inner(dst, col, sptr, key as u32) {
                isnull = true;
                ovf = true;
                tag = SIFT_COLTAG_UNKNOWN;
            }
            if lf.inl {
                let code_key = if isnull {
                    0
                } else {
                    let ddict = *dst.dict.add(col);
                    let mut eb = SiftErrBuf::zeroed();
                    let code =
                        sift_rs_cdict_intern(ddict, sptr.cast::<c_char>(), key as u32, &mut eb);
                    if code == u32::MAX && eb.status != SiftStatus::Ok as u32 {
                        return Err(SiftError::from_err_buf(
                            SiftStatus::from_u32(eb.status),
                            &eb,
                        ));
                    }
                    i64::from(code)
                };
                vals_put_inner(mcxt, &mut *dst.col.add(col), code_key, isnull, ovf, tag);
                if !isnull {
                    str_record_inner(dst, col, key as u32);
                }
            } else {
                let (def_ptr, cv) = ((*dst.schema).cols.add(col), &mut *dst.col.add(col));
                vals_put_var_inner(mcxt, cv, def_ptr, sptr, key as u32, isnull, ovf, tag)?;
            }
            return Ok(());
        }

        if !isnull && !lf.remap.is_empty() {
            let sdict = *dicts.add(col);
            let sn = (*sdict).n;
            if key < 0 || key >= i64::from(sn) {
                return Err(SiftError::CorruptData {
                    msg: format!(
                        "invalid column unit: dictionary code {key} is outside the dictionary of {sn} values"
                    ),
                    detail: String::new(),
                });
            }
            let ddict = *dst.dict.add(col);
            let dict_lim = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES as i64).max(0) as u64;
            let cur = lf.remap[key as usize];
            if cur != u32::MAX {
                let (dlong, dnbytes) = ((*dst.col.add(col)).str_long, (*ddict).nbytes as u64);
                if dlong || dnbytes > dict_lim {
                    let clen = cdict_len(&*ddict, cur);
                    if !leaf_fits_inner(dst, col, ptr::null(), clen) {
                        vals_put_inner(
                            mcxt,
                            &mut *dst.col.add(col),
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
                let s = if !(*sdict).look.is_null() {
                    #[cfg(feature = "host-pg")]
                    {
                        let mut out = ptr::null();
                        crate::seg::dict_search_exports::sift_rs_look_str(
                            (*sdict).look,
                            key as u32,
                            &mut slen,
                            &mut out,
                        )?;
                        out
                    }
                    #[cfg(not(feature = "host-pg"))]
                    {
                        ((*(*sdict).look).str_fn)((*sdict).look, key as u32, &mut slen)
                    }
                } else {
                    sift_cdict_str(sdict, key as u32, &mut slen)
                };
                if !leaf_fits_inner(dst, col, s.cast::<u8>(), slen) {
                    vals_put_inner(
                        mcxt,
                        &mut *dst.col.add(col),
                        0,
                        true,
                        true,
                        SIFT_COLTAG_UNKNOWN,
                    );
                    return Ok(());
                }
                let mut eb = SiftErrBuf::zeroed();
                let code = sift_rs_cdict_intern(ddict, s, slen, &mut eb);
                if code == u32::MAX && eb.status != SiftStatus::Ok as u32 {
                    return Err(SiftError::from_err_buf(
                        SiftStatus::from_u32(eb.status),
                        &eb,
                    ));
                }
                lf.remap[key as usize] = code;
                key = i64::from(code);
            }
            let clen = cdict_len(&*ddict, key as u32);
            str_record_inner(dst, col, clen);
        }
        vals_put_inner(mcxt, &mut *dst.col.add(col), key, isnull, ovf, tag);
        Ok(())
    }
}

/// Rust backend for `sift_cunit_decode` and `sift_cunit_decode_rows`.
///
/// # Safety
/// `v` (with `kbody` present), `dst`, and optional `dicts`, `live`, `rows`, `want` must be valid.
#[unsafe(no_mangle)]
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if v.is_null() || dst.is_null() {
                return Ok(());
            }
            let (vr, dr) = (&*v, &mut *dst);
            let sr = &*vr.schema;
            let ncols = sr.ncols.max(0) as usize;
            let d_ncols = (*dr.schema).ncols;
            if d_ncols != sr.ncols || dr.sb != sb {
                return Err(SiftError::InvalidParam {
                    msg:
                        "sift_col: a unit is decoded into a batch of its own schema and superblock"
                            .to_owned(),
                });
            }
            let mut keys = vec![0u64; (vr.nrows as usize).max(1)];
            if !rows.is_null() {
                let mut some = vec![0u64; (m as usize) + 1];
                let mut eb = SiftErrBuf::zeroed();
                let st = sift_rs_cunit_row_keys(v, sb, rows, m, some.as_mut_ptr(), &mut eb);
                if st != SiftStatus::Ok {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                let rslice = slice::from_raw_parts(rows, m as usize);
                for (j, &r) in rslice.iter().enumerate() {
                    keys[r as usize] = some[j];
                }
            } else {
                let mut eb = SiftErrBuf::zeroed();
                let st = sift_rs_cunit_keys(v, sb, keys.as_mut_ptr(), &mut eb);
                if st != SiftStatus::Ok {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
            }
            let cols = slice::from_raw_parts(sr.cols, ncols);
            let mut lf: Vec<UnitLeaf> = (0..ncols).map(|_| UnitLeaf::default()).collect();

            for (col, cdef) in cols.iter().enumerate() {
                if !want.is_null() && !*want.add(col) {
                    continue;
                }
                let l = &mut lf[col];
                let mut present = false;
                let mut eb = SiftErrBuf::zeroed();
                let st = sift_rs_cunit_chunk(v, col as i32, &mut l.c, &mut present, &mut eb);
                if st != SiftStatus::Ok {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                l.present = present;
                if !l.present {
                    continue;
                }
                l.key = vec![0i64; (l.c.n as usize).max(1)];
                l.inl = l.c.enc == SIFT_COLENC_ISTR;
                if !rows.is_null()
                    && cdef.kind == SIFT_COLK_SCALAR
                    && cdef.parent < 0
                    && cdef.store != SIFT_COLS_VAR
                    && !l.inl
                {
                    let mut some = vec![0i64; (m as usize).max(1)];
                    let mut eb = SiftErrBuf::zeroed();
                    let st = sift_rs_cchunk_decode_sel(&l.c, rows, m, some.as_mut_ptr(), &mut eb);
                    if st != SiftStatus::Ok {
                        return Err(SiftError::from_err_buf(st, &eb));
                    }
                    let rslice = slice::from_raw_parts(rows, m as usize);
                    for (j, &r) in rslice.iter().enumerate() {
                        l.key[r as usize] = some[j];
                    }
                } else {
                    decode_chunk_i64_inner(&l.c, &mut l.key)?;
                }
                let mut tags = vec![0u8; (l.c.n as usize).max(1)];
                if sift_cchunk_tags(&l.c, tags.as_mut_ptr()) {
                    l.tag = tags;
                }
                if cdef.store == SIFT_COLS_VAR || l.inl {
                    let (voff, vb) = decode_strs_inner(&l.c)?;
                    l.voff = voff;
                    l.vb = vb;
                }
                if leaf_is_str(cdef) && !l.inl {
                    let dn = (*(*dicts.add(col))).n as usize;
                    l.remap = vec![u32::MAX; dn.max(1)];
                }
                if cdef.kind == SIFT_COLK_GROUP {
                    l.eoff = Vec::with_capacity((vr.nrows as usize) + 1);
                    l.eoff.push(0u32);
                    let mut acc = 0u64;
                    for r in 0..(vr.nrows as usize) {
                        let cnt = l.key[r] as u64;
                        if cnt > u64::from(u32::MAX) || acc + cnt > u64::from(u32::MAX) {
                            return Err(SiftError::CorruptData {
                                msg: format!(
                                    "invalid column unit: the group counts of leaf {col} add up to more than {} elements",
                                    u32::MAX
                                ),
                                detail: String::new(),
                            });
                        }
                        acc += cnt;
                        l.eoff.push(acc as u32);
                    }
                }
            }

            for (col, cdef) in cols.iter().enumerate() {
                if cdef.parent >= 0 && lf[col].present {
                    let peoff = &lf[cdef.parent as usize].eoff;
                    let expect = if !peoff.is_empty() {
                        peoff[vr.nrows as usize]
                    } else {
                        0
                    };
                    if lf[col].c.n != expect {
                        return Err(SiftError::CorruptData {
                            msg: format!(
                                "invalid column unit: group leaf {col} has {} values for {expect} elements",
                                lf[col].c.n
                            ),
                            detail: String::new(),
                        });
                    }
                }
            }

            let plain_cols = !rows.is_null()
                && cols.iter().enumerate().all(|(col, cdef)| {
                    let skip = !want.is_null() && !*want.add(col);
                    skip || (cdef.parent < 0
                        && cdef.kind != SIFT_COLK_GROUP
                        && !lf[col].inl
                        && lf[col].voff.is_empty())
                });

            if plain_cols {
                let rslice = slice::from_raw_parts(rows, m as usize);
                let mcxt = dr.mcxt;
                batch_reserve_rows_inner(dr, m);
                for (i, &r) in rslice.iter().enumerate() {
                    *dr.keys.add((dr.nrows as usize) + i) = keys[r as usize];
                }
                batch_check_keys_inner(dr, m, true)?;
                for (col, l) in lf.iter_mut().enumerate().take(ncols) {
                    if !want.is_null() && !*want.add(col) {
                        continue;
                    }
                    if l.present && l.remap.is_empty() {
                        let dv = &mut *dr.col.add(col);
                        vals_reserve_inner(mcxt, dv, m);
                        for (i, &r) in rslice.iter().enumerate() {
                            *dv.key.add((dv.n as usize) + i) = l.key[r as usize];
                        }
                        if !l.c.nulls.is_null() {
                            for (i, &r) in rslice.iter().enumerate() {
                                if bit_test(l.c.nulls, r) {
                                    bitmap_set_inner(
                                        mcxt,
                                        &mut dv.nulls,
                                        dv.cap,
                                        dv.n + (i as u32),
                                    );
                                }
                            }
                        }
                        if !l.c.ovf.is_null() {
                            for (i, &r) in rslice.iter().enumerate() {
                                if bit_test(l.c.ovf, r) {
                                    bitmap_set_inner(mcxt, &mut dv.ovf, dv.cap, dv.n + (i as u32));
                                }
                            }
                        }
                        if !l.tag.is_empty() {
                            for (i, &r) in rslice.iter().enumerate() {
                                let t = l.tag[r as usize];
                                if t != SIFT_COLTAG_UNKNOWN {
                                    if dv.otag.is_null() {
                                        dv.otag =
                                            host_alloc(mcxt, dv.cap as usize, 1, true).cast::<u8>();
                                    }
                                    *dv.otag.add((dv.n as usize) + i) = t;
                                }
                            }
                        }
                        dv.n += m;
                    } else {
                        for &r in rslice {
                            unit_emit(dr, dicts, l, col, r)?;
                        }
                    }
                }
                dr.nrows += m;
                return Ok(());
            }

            let total = if !rows.is_null() { m } else { vr.nrows };
            for i in 0..total {
                let r = if !rows.is_null() {
                    *rows.add(i as usize)
                } else {
                    i
                };
                if rows.is_null() && !live.is_null() && !bit_test(live, r) {
                    continue;
                }
                batch_row_begin_inner(dr, keys[r as usize])?;
                for (col, cdef) in cols.iter().enumerate() {
                    if cdef.parent >= 0 || (!want.is_null() && !*want.add(col)) {
                        continue;
                    }
                    unit_emit(dr, dicts, &mut lf[col], col, r)?;
                    if cdef.kind != SIFT_COLK_GROUP {
                        continue;
                    }
                    let (e0, e1) = if lf[col].present {
                        (lf[col].eoff[r as usize], lf[col].eoff[r as usize + 1])
                    } else {
                        (0, 0)
                    };
                    batch_group_end_inner(dr, col, e1 - e0);
                    if lf[col].present {
                        for (ch, chdef) in cols.iter().enumerate().skip(col + 1) {
                            if i32::from(chdef.parent) == col as i32 {
                                for j in e0..e1 {
                                    unit_emit(dr, dicts, &mut lf[ch], ch, j)?;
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
