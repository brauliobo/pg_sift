use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    PG_ENUM_TYPE_KIND, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_PRESENT,
    SIFT_F1_JSON_TYPE, SIFT_F1_JSON_VALUE, SIFT_SRC_DICT_ENTRY, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64,
    SVEC_NUM64, SVEC_STRVIEW, SiftAggBatchC, SiftAggGranCountsC, SiftSrcDictC, SiftSrcVecC, SiftStrViewC,
    agg_in_vec_fill, delta_next_try, f8_datum, get_base_type_try, get_typtype_try, numeric_datum_try, rd_read_try,
    rd_split_try, rd_tids_try, rd_vet_needed_try, sift_r3_mcxt_reset, src_put_f8_int_try, src_put_num_match_try,
    src_read_presence_try, src_read_types_try, src_text_pass_try,
};
use crate::common::row_mask;
use crate::common::{pg_alloc_aligned as pg_alloc, unsupported_err};
use crate::core::store_card::SiftSrcLeafC;
use crate::leaf::pg;
use crate::store_run::elem::{SiftF1ElemsC, f1_elems_unit_impl, f1_src_fill_elems_impl};
use crate::store_run::member::{f1_member_put_impl, f1_member_unit_impl, sift_f1_member_batch};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::pg::{BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, NAMEDATALEN, NAMEOID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[inline]
pub(super) fn src_int(v: &SiftSrcVecC, vtype: c_int, r: u32) -> i64 {
    unsafe {
        if vtype == SCV_I32 {
            i64::from(ptr::read_unaligned(v.data.cast::<i32>().add(r as usize)))
        } else {
            ptr::read_unaligned(v.data.cast::<i64>().add(r as usize))
        }
    }
}
fn types_pass(sp: &mut SiftF1SrcC<'_>) -> Result<bool, SiftError> {
    unsafe {
        let (ntypes, lay) = (sp.ntypes as usize, sp.layout());
        let rows = sp.unit.nrow as usize;
        let words = sp.unit_bits().map_or(&mut [][..], |p| opt_slice_mut(p.as_ptr(), sift_abi::bits::mask_words(rows)));
        let mut bits = row_mask(words, rows)?;
        for t in 0..ntypes {
            let tt = sp.types[t];
            let ok = sift_pg_base::pg::pg_try_call(|| {
                if tt.key {
                    crate::engine::pg::src_jsonb::sift_f1_src_filter_key(sp, &tt, &mut bits)
                } else {
                    let leaf = &lay.leaves()[tt.leaf as usize];
                    crate::engine::pg::src_docs::sift_f1_src_filter_types(sp, leaf, tt.types, &mut bits)
                }
            })?;
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn unit_next(sp: &mut SiftF1SrcC<'_>) -> Result<bool, SiftError> {
    unsafe {
        let (unit_cx, cube, rd, src, ncols, nread, nelem) = (
            sp.unit_cx().as_ptr(),
            sp.cube(),
            sp.reader(),
            sp.reader_source()?,
            sp.r#in.ncols as usize,
            sp.nread as usize,
            sp.nelem as usize,
        );
        loop {
            sift_r3_mcxt_reset(unit_cx);
            if !delta_next_try(sp)? {
                return Ok(false);
            }
            if let Some(handle) = cube.as_ptr().as_mut() {
                let unit = crate::engine::stored::UnitReader::new(rd, sp.source(), &sp.unit);
                if crate::engine::sink::offer(Some(crate::engine::sink::from_handle(handle)), &unit)? {
                    continue;
                }
            }
            let unit = sp.unit;
            if unit.nsu > 0 {
                rd_split_try(rd, src, &sp.unit)?;
                continue;
            }
            if !crate::store::eng_tbl::sift_f1_src_bridge_unit(sp)? {
                continue;
            }
            let nw = (unit.nrow as usize).div_ceil(64);
            let bits = pg::delta_changes(ptr::from_mut(sp).cast(), u64::from(unit.sb))? as *mut u64;
            let vet_unit = rd_vet_needed_try(rd, src, &sp.unit)?;
            sp.set_bits(core::ptr::NonNull::new(bits));
            sp.vet_unit = vet_unit;
            if !types_pass(sp)? || !src_text_pass_try(sp)? {
                continue;
            }
            if !opt_slice(bits, nw).iter().any(|&w| w != 0) {
                continue;
            }
            for i in 0..ncols {
                let jk = sp.jkind[i];
                if jk == SIFT_F1_JSON_TYPE {
                    src_read_types_try(sp, i as c_int)?;
                } else if jk == SIFT_F1_JSON_PRESENT {
                    src_read_presence_try(sp, i as c_int)?;
                }
            }
            sp.units_read += 1;
            sp.rows_read += unit.nrow as u64;
            for k in 0..nread {
                rd_read_try(rd, src, &sp.unit, sp.read_leaf[k], &mut sp.read_vec[k])?;
            }
            let read_vec = &sp.read_vec[..nread];
            for i in 0..ncols {
                if let Some(mut m) = sp.member(i) {
                    f1_member_unit_impl(m.as_mut(), read_vec)?;
                }
            }
            for a in 0..nelem {
                let el = sp.elem[a].elems as *mut SiftF1ElemsC<'_>;
                let rows = unit.nrow as usize;
                f1_elems_unit_impl(
                    &mut *el,
                    sp,
                    &row_mask(opt_slice_mut(bits, sift_abi::bits::mask_words(rows)), rows)?,
                )?;
            }
            sp.pos = 0;
            return Ok(true);
        }
    }
}
fn unit_take(sp: &mut SiftF1SrcC<'_>, cap: usize) -> usize {
    let (nrow, pos, bits) = (
        sp.unit.nrow as usize,
        sp.pos as usize,
        sp.unit_bits().map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr),
    );
    let nw = nrow.div_ceil(64);
    let bits_sl = unsafe { opt_slice(bits, nw) };
    let mut k = 0usize;
    let start_w = pos >> 6;
    for (w, &raw_word) in bits_sl.iter().enumerate().skip(start_w) {
        if k >= cap {
            break;
        }
        let mut word = raw_word;
        if w == start_w {
            word &= u64::MAX << (pos & 63);
        }
        while word != 0 && k < cap {
            let bit = word.trailing_zeros() as usize;
            sp.ords[k] = (w * 64 + bit) as u32;
            k += 1;
            word &= word - 1;
        }
    }
    let next_pos = if k == cap { (sp.ords[k - 1] as usize) + 1 } else { nrow };
    sp.pos = next_pos as c_int;
    k
}
#[inline]
pub(crate) fn srcdict_lookup<'a>(
    dict: &'a SiftSrcDictC,
    code: u32,
    buf: &'a mut Option<[c_char; SIFT_SRC_DICT_ENTRY]>,
) -> Result<&'a [u8], SiftError> {
    unsafe {
        if !dict.off.is_null() {
            let offs = opt_slice(dict.off, code as usize + 2);
            let (o0, o1) = (offs[code as usize] as usize, offs[code as usize + 1] as usize);
            return Ok(opt_slice(dict.bytes.wrapping_add(o0).cast(), o1 - o0));
        }
        let mut l = 0u32;
        let buf = buf.insert([0; SIFT_SRC_DICT_ENTRY]).as_mut_ptr();
        let dict = ptr::from_ref(dict).cast();
        let text = pg::dict_get(dict, u64::from(code), (&raw mut l).cast(), buf.cast())?;
        Ok(opt_slice(text as *const u8, l as usize))
    }
}
fn src_vet_batch(sp: &mut SiftF1SrcC<'_>, out: &mut SiftAggBatchC) -> Result<bool, SiftError> {
    unsafe {
        let n = usize::from(out.n);
        let words = n.div_ceil(64);
        if out.mask != sp.mask.as_ptr() {
            sp.mask = crate::engine::misc_orch::first_rows(n);
            for (slot, &word) in sp.mask.iter_mut().zip(opt_slice(out.mask, words)) {
                *slot &= word;
            }
        }
        let mut bits = vec![0u64; sift_abi::bits::mask_words(sp.unit.nrow.max(0) as usize).max(1)];
        let from = sp.vet_from.max(0) as usize;
        for r in from..n {
            if sift_abi::bits::bit_test(&sp.mask, r) {
                let o = sp.ords[r - from] as usize;
                sift_abi::bits::bit_set(&mut bits, o);
            }
        }
        let src_v = sift_pg_base::pg::borrow::PgRef::from_raw(sp.source().as_ptr().cast())
            .ok_or_else(|| SiftError::invariant("missing reader"))?;
        sift_pg_base::pg::pg_try_call(|| {
            (sp.reader().ops().vet)(src_v, &sp.unit, sift_pg_base::pg::borrow::PgRef::from_raw(bits.as_mut_ptr()))
        })?;
        for r in from..n {
            if !sift_abi::bits::bit_test(&bits, sp.ords[r - from] as usize) {
                sift_abi::bits::bit_clear(&mut sp.mask, r);
            }
        }
        out.mask = sp.mask.as_ptr();
        Ok(sp.mask[..words].iter().any(|&word| word != 0))
    }
}
fn bridge_batch(
    sp: &mut SiftF1SrcC<'_>,
    n: usize,
    bridge: &sift_abi::handles::SiftTidBridge,
) -> Result<bool, SiftError> {
    use crate::store::host::StoreColumn;
    let mut roots = [0u64; SIFT_VEC_LEN];
    let live = crate::engine::misc_orch::first_rows(n);
    unsafe {
        let tags = sift_pg_base::pg_leaf!(StoreColumn; n0: 15, p0: ptr::from_mut(sp), p1: sp.tag.as_mut_ptr(), i0: n as i64, p3: roots.as_mut_ptr()).try_run()?;
        let kept = sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_vec(
            bridge.as_ptr().cast(),
            tags.p2.cast(),
            live.as_ptr(),
            n as c_int,
            sp.kept.as_mut_ptr(),
            sp.score.as_mut_ptr(),
        );
        if kept <= 0 {
            return Ok(false);
        }
        if let Ok(col) = usize::try_from(sp.score_col) {
            let dst = sp.column_data(col)?.as_ptr().cast::<f64>();
            for (i, &score) in sp.score[..n].iter().enumerate() {
                dst.add(i).write(f64::from(score));
            }
            for (slot, word) in sp.valid_words(col)?.iter().zip(live) {
                slot.set(word);
            }
        }
        Ok(true)
    }
}
fn code_datum(batch_cx: McxtRef<'_>, typid: u32, v: &SiftSrcVecC, r: u32, image: bool) -> Result<usize, SiftError> {
    unsafe {
        let (code, dict) = (ptr::read_unaligned(v.data.cast::<u32>().add(r as usize)), &*v.dict);
        let mut buf = None;
        let bytes = srcdict_lookup(dict, code, &mut buf)?;
        if image {
            let dst = pg_alloc(batch_cx.as_ptr().as_ref(), bytes.len().max(1), 8, false)?.as_mut_ptr().cast::<u8>();
            sift_pg_base::guard::write_slice(dst.cast(), bytes);
            return Ok(dst as usize);
        }
        if get_base_type_try(typid)? != NAMEOID {
            let (text, len) = (bytes.as_ptr().cast(), bytes.len() as i32);
            return sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::server::cstring_to_text_with_len(text, len) as usize
            });
        }
        let name = pg_alloc(batch_cx.as_ptr().as_ref(), NAMEDATALEN, 8, true)?.as_mut_ptr().cast::<u8>();
        sift_pg_base::guard::write_slice(name.cast(), &bytes[..bytes.len().min(NAMEDATALEN - 1)]);
        Ok(name as usize)
    }
}
fn datum_of(sp: &mut SiftF1SrcC<'_>, i: usize, l: &SiftSrcLeafC, v: &SiftSrcVecC, r: u32) -> Result<usize, SiftError> {
    unsafe {
        let (typid, is_table, batch_cx) = (sp.r#in.col[i].typid, sp.r#in.is_table, sp.batch_cx().as_ptr());
        if l.vtype == SCV_CODE {
            return code_datum(McxtRef::from_raw(batch_cx), typid, v, r, l.wide || l.arrhead);
        }
        if typid == NUMERICOID {
            let is_nan = v.overflow_at(r);
            let val = if is_nan { 0 } else { src_int(v, l.vtype, r) };
            let out = numeric_datum_try(l.scale, val, is_nan)?;
            return Ok(out);
        }
        match typid {
            BOOLOID | INT2OID | INT4OID | DATEOID => Ok(sift_abi::datum::from_int(typid, src_int(v, l.vtype, r))),
            FLOAT4OID => {
                let f = if is_table && v.overflow_at(r) {
                    f64::NAN
                } else {
                    ptr::read_unaligned(v.data.cast::<f64>().add(r as usize))
                };
                Ok(sift_pg_base::pg::float4::datum(f))
            }
            FLOAT8OID => {
                let f = if is_table && v.overflow_at(r) {
                    f64::NAN
                } else {
                    ptr::read_unaligned(v.data.cast::<f64>().add(r as usize))
                };
                Ok(f8_datum(f))
            }
            _ => {
                let tt = get_typtype_try(typid)?;
                let iv = src_int(v, l.vtype, r);
                if tt == PG_ENUM_TYPE_KIND { Ok((iv as u32) as usize) } else { Ok(iv as usize) }
            }
        }
    }
}
fn put_col(sp: &mut SiftF1SrcC<'_>, i: usize, r: u32, n: usize) -> Result<(), SiftError> {
    unsafe {
        let (read_slot, l_ptr, col_type, jkind, is_table, indexoid) = (
            sp.col_read[i] as usize,
            sp.column_leaf(i),
            sp.r#in.col[i].r#type,
            sp.jkind[i],
            sp.r#in.is_table,
            sp.r#in.indexoid,
        );
        if jkind == SIFT_F1_JSON_NUM_MATCH {
            src_put_num_match_try(sp, i as c_int, r, n as c_int)?;
            return Ok(());
        }
        let v = sp.read_vec[read_slot];
        let l = l_ptr.ok_or_else(|| SiftError::invariant("missing column leaf"))?;
        let is_datum = (col_type as u32) == SVEC_DATUM;
        let ovf = v.overflow_at(r);
        let keyed = ovf && jkind != 0;
        let float_nan = ovf && is_table && (l.typid == FLOAT4OID || l.typid == FLOAT8OID);
        let unheld = (keyed && jkind == SIFT_F1_JSON_VALUE) || float_nan;
        let nan = ovf && !keyed && !is_datum && !float_nan;
        let valid =
            (v.isnull.is_null() || opt_slice(v.isnull, r as usize + 1)[r as usize] == 0 || float_nan) && !keyed && !nan;
        if nan && !(l.typid == NUMERICOID && l.kind == SCL_SCALAR) {
            let attname = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_exec::abi::pg_sys::get_attname(indexoid, l.attno as i16, false)
            })?;
            let nm = sift_pg_base::cstr::cstr_lossy(attname);
            return Err(unsupported_err(
                format!("column \"{nm}\" holds a value the stored form cannot hold"),
                "Run the statement with sift.enable_agg = off.",
            ));
        }
        if valid && jkind == SIFT_F1_JSON_VALUE && l.vtype == SCV_F64 && (col_type as u32) == SVEC_I64 {
            let fv = ptr::read_unaligned(v.data.cast::<f64>().add(r as usize));
            src_put_f8_int_try(sp, i as c_int, n as c_int, fv)?;
            return Ok(());
        }

        if unheld {
            sp.mark_unheld(i, n)?;
        }
        if valid {
            sp.set_valid(i, n, true)?;
        }
        if nan {
            sp.mark_nan(i, n)?;
        }
        let dp = sp.column_data(i)?.as_ptr();
        match col_type as u32 {
            SVEC_BOOL => {
                opt_slice_mut(dp.cast::<u8>(), n + 1)[n] = u8::from(valid && src_int(&v, l.vtype, r) != 0);
            }
            SVEC_I32 => {
                let val = if valid { src_int(&v, l.vtype, r) as i32 } else { 0 };
                ptr::write_unaligned(dp.cast::<i32>().add(n), val);
            }
            SVEC_I64 | SVEC_NUM64 => {
                let val = if valid { src_int(&v, l.vtype, r) } else { 0 };
                ptr::write_unaligned(dp.cast::<i64>().add(n), val);
            }
            SVEC_F64 => {
                let val = if float_nan {
                    f64::NAN
                } else if valid {
                    ptr::read_unaligned(v.data.cast::<f64>().add(r as usize))
                } else {
                    0.0
                };
                ptr::write_unaligned(dp.cast::<f64>().add(n), val);
            }
            SVEC_STRVIEW => {
                let sv = (dp as *mut SiftStrViewC).add(n);
                if !valid {
                    sift_pg_base::zero::zero_slice(sv, 1);
                } else if !v.dict.is_null() {
                    let code = ptr::read_unaligned(v.data.cast::<u32>().add(r as usize));
                    sv.write(crate::store_run::elem::f1_strview_impl(
                        McxtRef::from_raw(sp.batch_cx().as_ptr()),
                        &*v.dict,
                        code,
                    )?);
                } else {
                    let s: &[u8] = if src_int(&v, SCV_I32, r) != 0 { b"true" } else { b"false" };
                    *sv = strview_inline(s);
                }
            }
            _ => {
                let val = if valid { datum_of(sp, i, l, &v, r)? } else { 0 };
                ptr::write_unaligned(dp.cast::<usize>().add(n), val);
            }
        }
        Ok(())
    }
}
#[inline]
fn strview_inline(bytes: &[u8]) -> SiftStrViewC {
    let mut prefix = [0u8; 4];
    let mut u = [0u8; 8];
    let pfx = bytes.len().min(4);
    prefix[..pfx].copy_from_slice(&bytes[..pfx]);
    if bytes.len() > 4 {
        u[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
    }
    SiftStrViewC { len: bytes.len() as u32, prefix, u }
}
fn batch_start(sp: &mut SiftF1SrcC<'_>) {
    unsafe {
        let (batch_cx, ncols) = (sp.batch_cx().as_ptr(), sp.r#in.ncols as usize);
        sift_r3_mcxt_reset(batch_cx);
        sp.has_raises = false;
        sp.clear_bitmaps();
        for i in 0..ncols {
            sp.has_nan[i] = false;
            sp.has_unheld[i] = false;
            if let Some(mut member) = sp.member(i) {
                sift_f1_member_batch(member.as_mut());
            }
        }
    }
}
fn batch_fill(sp: &mut SiftF1SrcC<'_>) -> Result<usize, SiftError> {
    unsafe {
        batch_start(sp);
        sp.vet_from = -1;
        let (rd, src, batch_cx, ncols, nmasks, nelem, score_col) = (
            sp.reader(),
            sp.reader_source()?,
            McxtRef::from_raw(sp.batch_cx().as_ptr()),
            sp.r#in.ncols as usize,
            sp.r#in.nmasks as usize,
            sp.nelem,
            sp.score_col,
        );
        let mut n = 0usize;
        loop {
            if n >= SIFT_VEC_LEN {
                break;
            }
            if !sp.in_unit {
                sp.in_unit = unit_next(sp)?;
                if !sp.in_unit {
                    break;
                }
            }
            let cap = SIFT_VEC_LEN - n;
            let k = unit_take(sp, cap);
            rd_tids_try(rd, src, &sp.unit, &sp.ords[..k], &mut sp.tids[..k])?;
            for j in 0..k {
                let ord = sp.ords[j];
                let dst_n = n + j;
                for i in 0..ncols {
                    let (mp, jk, lp) = (sp.member(i), sp.jkind[i], sp.column_leaf(i));
                    if mp.is_some() {
                        f1_member_put_impl(sp, i, batch_cx, ord, dst_n)?;
                    } else if jk == SIFT_F1_JSON_TYPE {
                        const JT_NAMES: [Option<&[u8]>; 7] = [
                            Some(b"string"),
                            Some(b"number"),
                            Some(b"boolean"),
                            Some(b"object"),
                            Some(b"array"),
                            None,
                            Some(b"null"),
                        ];
                        let tag = sp.json_tags(i)?[ord as usize] as usize;
                        let sv = (sp.column_data(i)?.as_ptr() as *mut SiftStrViewC).add(dst_n);
                        if let Some(bytes) = JT_NAMES.get(tag).copied().flatten() {
                            sp.set_valid(i, dst_n, true)?;
                            *sv = strview_inline(bytes);
                        } else {
                            sift_pg_base::zero::zero_slice(sv, 1);
                        }
                    } else if jk == SIFT_F1_JSON_PRESENT {
                        sp.set_valid(i, dst_n, true)?;
                        let v = i64::from(sp.json_tags(i)?[ord as usize]);
                        ptr::write_unaligned(sp.column_data(i)?.as_ptr().cast::<i64>().add(dst_n), v);
                    } else if (i as c_int) != score_col && lp.is_some() {
                        put_col(sp, i, ord, dst_n)?;
                    }
                }
                for m in 0..nmasks {
                    let mr = sp.mask_read[m] as usize;
                    let ml = sp.mask_leaf(m)?;
                    let mv = &sp.read_vec[mr];
                    let valid = mv.isnull.is_null() || opt_slice(mv.isnull, ord as usize + 1)[ord as usize] == 0;
                    if valid {
                        sp.set_mask(m, dst_n, src_int(mv, ml.vtype, ord) != 0)?;
                    }
                }
                let tid = sp.tids[j];
                let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
                sp.tag[dst_n] = (blk << 16) | u64::from(tid.ip_posid);
            }
            n += k;
            sp.in_unit = k == cap;
            if k > 0 && sp.vet_unit {
                sp.vet_from = (n - k) as c_int;
                break;
            }
            if n > 0 && nelem > 0 {
                break;
            }
        }
        for i in 0..ncols {
            agg_in_vec_fill(sp, i as c_int, n as u16);
        }
        Ok(n)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_next(
    base: *mut c_void,
    out_ptr: *mut SiftAggBatchC,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let sp = &mut *base.cast::<SiftF1SrcC<'_>>();
            let out = &mut *out_ptr;
            let (ndocs, quals, bridge, tid_range) = (sp.ndocs, sp.quals().is_some(), sp.bridge(), sp.tid_range);
            loop {
                let n = batch_fill(sp)?;
                if n == 0 {
                    *got_out = false;
                    return Ok(());
                }
                let docs_before_quals = ndocs > 0 && quals;
                *out = SiftAggBatchC {
                    n: n as u16,
                    col: sp.vec.as_ptr().cast(),
                    masks: sp.masks.as_ptr().cast(),
                    mask: ptr::null(),
                    tag: sp.tag.as_ptr(),
                    pad_40: 0,
                };
                if let Some(bridge) = bridge {
                    if !bridge_batch(sp, usize::from(out.n), bridge)? {
                        continue;
                    }
                    out.mask = sp.kept.as_ptr();
                }
                let vet_from = sp.vet_from;
                if docs_before_quals {
                    if vet_from >= 0 && !src_vet_batch(sp, out)? {
                        continue;
                    }
                    sift_pg_base::pg::pg_try_call(|| {
                        crate::engine::pg::src_docs::sift_f1_src_fill_docs(Some(sp), Some(out))
                    })?;
                }
                if quals {
                    let kept = pg::agg_vexpr_cover(ptr::from_mut(sp).cast(), ptr::from_mut(out).cast())? as i64;
                    if kept == 0 {
                        continue;
                    }
                    out.mask = sp.mask.as_ptr();
                }
                if tid_range
                    && !sift_pg_base::pg::pg_try_call(|| crate::engine::pg::src_jsonb::sift_f1_src_tid_narrow(sp, out))?
                {
                    continue;
                }
                if !docs_before_quals && vet_from >= 0 && !src_vet_batch(sp, out)? {
                    continue;
                }
                crate::engine::pg::src_jsonb::sift_cpg_src_fill_heap_rows(sp, out, !docs_before_quals)?;
                f1_src_fill_elems_impl(sp, out)?;
                *got_out = true;
                return Ok(());
            }
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub(crate) fn sift_rs_f1_granules(sp: &SiftF1SrcC<'_>, o: &mut SiftAggGranCountsC) -> Result<(), SiftError> {
    unsafe {
        o.read += sp.units_read;
        o.pruned_search += sp.units_search;
        o.bridge_rows += sp.rows_bridge;
        o.rows += sp.rows_read;
        o.reread += sp.rows_reread;
        let src_v = sift_pg_base::pg::borrow::PgRef::from_raw(sp.source().as_ptr().cast())
            .ok_or_else(|| SiftError::invariant("missing reader"))?;
        sift_pg_base::pg::pg_try_call(|| (sp.reader().ops().pruned)(src_v, o))
    }
}
