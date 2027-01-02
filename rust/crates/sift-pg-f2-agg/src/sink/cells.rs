use crate::common::call_eb;
use crate::leaf::pg::{
    key_row_present, sift_f2as_pg_gran_exc_payload, sift_f2as_pg_gran_read, sift_f2as_pg_vec_cursor_decode,
    sift_f2as_pg_vec_cursor_key_present, sift_f2as_pg_vec_cursor_open,
};
use crate::sink::pull::{Pull, PullMaskIn};
use crate::source::pred::CColView;
use crate::source::small::CSiftVexprMaskIn;
use core::ffi::{c_char, c_int};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_f2_agg::scan::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING, fill_jtype_slice, jtype_name,
    pull_holds_payload, pull_vec_cell_size,
};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
use sift_pg_agg_exec::{
    CSiftStrView, CSiftStrViewTail, CSiftVec, CSiftVecParts, SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64,
    SVEC_STRVIEW,
};
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_f2_storage::storage::abi::structs::CSiftRowBuf;
use sift_vec::{VEC_PAD, VEC_WORDS};

pub(crate) const EMPTY_STRVIEW: CSiftStrView =
    CSiftStrView { len: 0, prefix: [0; 4], u: CSiftStrViewTail { offset: 0 } };

pub(crate) const fn vec_cell_size(t: u32) -> usize {
    pull_vec_cell_size(t)
}

#[inline]
pub fn make_strview(ptr_bytes: *const c_char, len: u32) -> CSiftStrView {
    sift_pg_f2_scope::shared::make_str_view(ptr_bytes.cast(), len)
}

#[inline]
pub(crate) fn bool_text(b: i64) -> CSiftStrView {
    if b != 0 { make_strview(c"true".as_ptr(), 4) } else { make_strview(c"false".as_ptr(), 5) }
}

pub(crate) fn jtype_view(tag: u8, isnull: bool, jbase: u8, ok: &mut bool) -> CSiftStrView {
    if let Some(name) = jtype_name(tag, isnull, jbase, SIFT_COLTAG_NUMBER, SIFT_COLTAG_BOOLEAN) {
        *ok = true;
        make_strview(name.as_ptr().cast::<c_char>(), name.len() as u32)
    } else {
        *ok = false;
        EMPTY_STRVIEW
    }
}

/// Builds a `CColView` pointing at column `leaf` of a slab `CSiftRowBuf`.
pub(crate) fn rowbuf_col_view(rb: &CSiftRowBuf, leaf: usize) -> CColView {
    // SAFETY: `leaf` is a valid column index in `rb`; optional column arrays may be null.
    unsafe {
        let pick = |arr: *const *mut u8| -> *const u8 {
            if arr.is_null() { ptr::null() } else { (*arr.add(leaf)).cast_const() }
        };
        let kind = if rb.kinds.is_null() { 0 } else { *rb.kinds.add(leaf) as u32 };
        let i = if rb.i.is_null() { ptr::null() } else { (*rb.i.add(leaf)).cast_const() };
        let f = if rb.f.is_null() { ptr::null() } else { (*rb.f.add(leaf)).cast_const() };
        let s = if rb.s.is_null() { ptr::null() } else { (*rb.s.add(leaf)).cast_const() };
        let slen = if rb.slen.is_null() { ptr::null() } else { (*rb.slen.add(leaf)).cast_const() };
        let isnull = if rb.isnull.is_null() { ptr::null() } else { (*rb.isnull.add(leaf)).cast_const() };
        let tag = pick(rb.tag);
        let xpay = if rb.xpay.is_null() { ptr::null() } else { (*rb.xpay.add(leaf)).cast_const() };
        let xplen = if rb.xplen.is_null() { ptr::null() } else { (*rb.xplen.add(leaf)).cast_const() };
        CColView {
            kind,
            i,
            f,
            s,
            slen,
            isnull,
            tag,
            keyp: ptr::null(),
            xpay,
            xplen,
            dcode: ptr::null(),
            dict: ptr::null(),
        }
    }
}

/// Checked reader over a `CColView` shared by slab and table granules.
#[derive(Debug)]
pub(crate) struct ColViewReader<'a> {
    isnull: &'a [bool],
    tag: &'a [u8],
    values: ColValues<'a>,
}

#[derive(Debug)]
enum ColValues<'a> {
    Int(&'a [i64]),
    Float(&'a [f64]),
    Str(&'a [*const c_char], &'a [u32]),
}

impl<'a> ColViewReader<'a> {
    /// # Safety
    /// All non-null pointers in `cv` must be valid for `len` entries for `'a`.
    pub(crate) fn new(cv: &'a CColView, len: usize) -> Self {
        // SAFETY: caller guarantees `cv` arrays cover `len` rows.
        unsafe {
            let isnull = opt_slice(cv.isnull, len);
            let tag = opt_slice(cv.tag, len);
            let values = match cv.kind {
                SIFT_CELL_INT => ColValues::Int(opt_slice(cv.i, len)),
                SIFT_CELL_F8 => ColValues::Float(opt_slice(cv.f, len)),
                _ => ColValues::Str(opt_slice(cv.s, len), opt_slice(cv.slen, len)),
            };
            Self { isnull, tag, values }
        }
    }

    #[inline]
    pub(crate) fn is_null(&self, at: usize) -> bool {
        self.isnull[at]
    }

    #[inline]
    pub(crate) fn tag(&self, at: usize) -> u8 {
        self.tag.get(at).copied().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn cell(&self, at: usize) -> CSiftCell {
        let isnull = self.isnull[at];
        let tag = self.tag(at);
        let mut cell = CSiftCell { isnull, tag, i: 0, f: 0.0, s: ptr::null(), slen: 0, xp: ptr::null(), xplen: 0 };
        if !isnull {
            match self.values {
                ColValues::Int(iv) => {
                    cell.i = iv[at];
                    cell.f = iv[at] as f64;
                }
                ColValues::Float(fv) => cell.f = fv[at],
                ColValues::Str(sv, slen) => {
                    cell.s = sv[at];
                    cell.slen = slen[at];
                }
            }
        }
        cell
    }
}

impl Pull {
    pub(crate) fn raw_jtype_vec_type(&self, leaf: c_int) -> u32 {
        if self.kinds.is_null() || leaf < 0 {
            return SVEC_STRVIEW;
        }
        // SAFETY: `self.kinds` covers every leaf of the relation.
        let k = unsafe { opt_slice(self.kinds, (leaf as usize) + 1) }[leaf as usize];
        if k == SIFT_CELL_F8 {
            SVEC_F64
        } else if k == SIFT_CELL_INT {
            SVEC_I64
        } else {
            SVEC_STRVIEW
        }
    }

    pub(crate) unsafe fn put_cell(
        &mut self,
        vtype: u32,
        data: *mut u8,
        j: u32,
        cell: &CSiftCell,
        bools: bool,
    ) -> Result<(), SiftError> {
        let iv = if cell.isnull { 0 } else { cell.i };
        let idx = j as usize;
        // SAFETY: `data` has room for at least `idx + 1` elements of `vtype`.
        unsafe {
            match vtype {
                SVEC_BOOL => {
                    opt_slice_mut(data, idx + 1)[idx] = u8::from(iv != 0);
                }
                SVEC_I32 => {
                    ptr::write_unaligned(data.cast::<i32>().add(idx), iv as i32);
                }
                SVEC_I64 | SVEC_NUM64 => {
                    ptr::write_unaligned(data.cast::<i64>().add(idx), iv);
                }
                SVEC_F64 => {
                    ptr::write_unaligned(data.cast::<f64>().add(idx), if cell.isnull { 0.0 } else { cell.f });
                }
                SVEC_STRVIEW => {
                    let sv = if cell.isnull {
                        EMPTY_STRVIEW
                    } else if bools {
                        bool_text(iv)
                    } else {
                        make_strview(cell.s, cell.slen)
                    };
                    let sv_ptr: *mut MaybeUninit<CSiftStrView> = data.cast();
                    opt_slice_mut(sv_ptr, idx + 1)[idx].write(sv);
                }
                _ => {
                    self.unholdable()?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn granule_tags(&mut self, idx: usize) -> Result<*const u8, SiftError> {
        if self.columns[idx].xtag.is_null() {
            let n = self.granule.n.max(1) as usize;
            let buf = self.gran_cx.alloc_aligned(n, 1, false)?;
            let leaf = self.columns[idx].spec.leaf;
            // SAFETY: `self.granule.view` is open and `buf` has `n` bytes.
            unsafe {
                call_eb(|eb| {
                    sift_f2as_pg_gran_read(
                        ptr::from_mut(&mut self.granule.view).cast(),
                        leaf,
                        2,
                        buf.cast(),
                        ptr::null_mut(),
                        0,
                        eb,
                    )
                })?;
            }
            self.columns[idx].xtag = buf;
        }
        Ok(self.columns[idx].xtag.cast_const())
    }

    fn granule_nans(&mut self, idx: usize, off: u16, cnt: u16) -> Result<(), SiftError> {
        self.nan_reset(idx);
        let has_nan = !self.columns[idx].nan.is_null();
        let (all_valid, v_valid) = (self.vec[idx].all_valid, self.vec[idx].valid_mut_ptr());
        if !has_nan || all_valid {
            return Ok(());
        }
        let tags = self.granule_tags(idx)?;
        if tags.is_null() {
            return Ok(());
        }
        // SAFETY: `v_valid` covers `cnt` rows and `tags` covers `off + cnt` rows.
        let (valid_sl, tags_sl) = unsafe {
            (
                opt_slice(v_valid.cast_const(), usize::from(cnt).div_ceil(64)),
                opt_slice(tags, usize::from(off) + usize::from(cnt)),
            )
        };
        for j in 0..u32::from(cnt) {
            let ju = j as usize;
            if ((valid_sl[ju >> 6] >> (ju & 63)) & 1) == 0 {
                let tg = tags_sl[usize::from(off) + ju];
                self.put_nan(idx, j, true, tg)?;
            }
        }
        Ok(())
    }

    fn fill_jtype(&mut self, idx: usize, tags: &[u8], off: u16, cnt: u16) -> Result<(), SiftError> {
        let p_valid = self.columns[idx].valid;
        let jbase = self.columns[idx].spec.jbase;
        let v = &mut self.vec[idx];
        let mut valid = [0u64; VEC_WORDS];
        let dst_ptr: *mut CSiftStrView = v.data_mut_ptr().cast();
        // SAFETY: `v.valid` covers `VEC_WORDS`, `dst_ptr` covers `cnt`, `p_valid` holds `VEC_WORDS`.
        let all = unsafe {
            let src_valid_sl = if v.all_valid { &[][..] } else { opt_slice(v.valid_mut_ptr().cast_const(), VEC_WORDS) };
            let dst_sl = opt_slice_mut(dst_ptr, usize::from(cnt));
            let all = fill_jtype_slice(tags, src_valid_sl, v.all_valid, off, cnt, jbase, &mut valid, |j, name| {
                dst_sl[j] = match name {
                    Some(nm) => make_strview(nm.as_ptr().cast::<c_char>(), nm.len() as u32),
                    None => EMPTY_STRVIEW,
                };
            });
            copy_opt(valid.as_ptr(), p_valid, VEC_WORDS);
            all
        };
        // SAFETY: `p_valid` and `v.data` live in `cx` for `cnt` rows.
        *v = unsafe {
            CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_STRVIEW,
                dict: ptr::null(),
                valid: if all { ptr::null_mut() } else { p_valid },
                all_valid: all,
                len: cnt,
                dense: true,
                sel: ptr::null_mut(),
                ..v.parts()
            })
        }?;
        Ok(())
    }

    pub(crate) fn fill_col_from_view(
        &mut self,
        idx: usize,
        cv: &CColView,
        off: u16,
        cnt: u16,
    ) -> Result<(), SiftError> {
        unsafe {
            let col_spec = self.columns[idx].spec;
            let p_valid = self.columns[idx].valid;
            let is_bools = !self.columns[idx].bools.is_null();
            let (v_type, v_data) = (self.vec[idx].ty(), self.vec[idx].data_mut_ptr());
            let end = usize::from(off) + usize::from(cnt);
            // SAFETY: `p_valid` holds `VEC_WORDS` u64s; `cv` covers `end` rows.
            let valid_words = opt_slice_mut(p_valid, VEC_WORDS);
            valid_words.fill(0);
            self.nan_reset(idx);
            // SAFETY: `cv` arrays cover `end` rows.
            let reader = ColViewReader::new(cv, end);
            let sv_ptr: *mut MaybeUninit<CSiftStrView> = v_data.cast();
            let mut nulls = false;
            for j in 0..u32::from(cnt) {
                let ju = j as usize;
                let row_at = usize::from(off) + ju;
                let isnull = reader.is_null(row_at);
                let tag = reader.tag(row_at);
                if col_spec.jtype {
                    let mut ok = false;
                    let sv = jtype_view(tag, isnull, col_spec.jbase, &mut ok);
                    // SAFETY: `sv_ptr` holds `VEC_LEN` `CSiftStrView` slots.

                    opt_slice_mut(sv_ptr, usize::from(cnt))[ju].write(sv);

                    if ok {
                        valid_words[ju >> 6] |= 1u64 << (ju & 63);
                    } else {
                        nulls = true;
                    }
                    continue;
                }
                if !isnull {
                    valid_words[ju >> 6] |= 1u64 << (ju & 63);
                } else {
                    nulls = true;
                }
                self.put_nan(idx, j, isnull, tag)?;
                if !isnull || self.granule.is_slab() {
                    let cell = reader.cell(row_at);
                    // SAFETY: `v_data` holds `VEC_LEN` cells of `v_type`.
                    self.put_cell(v_type, v_data, j, &cell, is_bools)?;
                }
            }
            let v = &mut self.vec[idx];
            // SAFETY: `v` buffers live in `cx` and cover `cnt` rows.
            *v = CSiftVec::from_parts(CSiftVecParts {
                valid: if nulls { p_valid } else { ptr::null_mut() },
                all_valid: !nulls,
                len: cnt,
                dense: true,
                sel: ptr::null_mut(),
                ..v.parts()
            })?;
            Ok(())
        }
    }

    pub(crate) fn index_fill_slice(&mut self, off: u16, cnt: u16) -> Result<(), SiftError> {
        unsafe {
            let is_slab = self.granule.is_slab();
            let gcx = self.gran_cx.raw();
            let gcx_gen = self.granule.gcx_gen;
            for idx in 0..self.columns.len() {
                if is_slab {
                    let leaf = self.columns[idx].spec.leaf as usize;
                    // SAFETY: `self.granule.rb` is non-null when `is_slab`.
                    let cv = rowbuf_col_view(&*self.granule.rb, leaf);
                    self.fill_col_from_view(idx, &cv, off, cnt)?;
                    continue;
                }
                let col_spec = self.columns[idx].spec;
                let bool_buf = self.columns[idx].bools;
                let valid_buf = self.columns[idx].valid;
                let mut has_exc = false;
                let v_ty = self.vec[idx].ty();
                let v_parts = self.vec[idx].parts();
                // SAFETY: `valid_buf` lives in `cx`.
                self.vec[idx] = CSiftVec::from_parts(CSiftVecParts { valid: valid_buf, ..v_parts })?;
                if !self.columns[idx].cursor_open {
                    let ct = if col_spec.jtype {
                        self.raw_jtype_vec_type(col_spec.leaf)
                    } else if !bool_buf.is_null() {
                        SVEC_I64
                    } else {
                        v_ty
                    };
                    // SAFETY: `granule.view` is open and `columns[idx].cursor` is in `cx`.

                    call_eb(|eb| {
                        sift_f2as_pg_vec_cursor_open(
                            ptr::from_mut(&mut self.granule.view).cast(),
                            gcx,
                            col_spec.leaf,
                            ct,
                            ptr::from_mut(&mut self.columns[idx].cursor).cast(),
                            false,
                            eb,
                        );
                    })?;

                    self.columns[idx].cursor_open = true;
                }
                let cur_ptr = ptr::from_mut(&mut self.columns[idx].cursor);
                let mut decode_into = |dst: &mut CSiftVec| -> Result<(), SiftError> {
                    // SAFETY: `cur_ptr` is an open cursor for this granule.

                    call_eb(|eb| {
                        sift_f2as_pg_vec_cursor_decode(
                            cur_ptr.cast(),
                            u32::from(off),
                            cnt,
                            dst,
                            ptr::null_mut(),
                            &mut has_exc,
                            eb,
                        );
                    })?;
                    (*cur_ptr).dict.gcx_gen = gcx_gen;

                    Ok(())
                };
                if col_spec.jtype {
                    // SAFETY: `self.vec[idx]` buffers live in `cx`.
                    let mut b = CSiftVec::from_parts(CSiftVecParts {
                        r#type: self.raw_jtype_vec_type(col_spec.leaf),
                        ..self.vec[idx].parts()
                    })?;
                    decode_into(&mut b)?;
                    // SAFETY: `b.valid` lives in `cx` or `gran_cx`.
                    self.vec[idx] = CSiftVec::from_parts(CSiftVecParts {
                        valid: b.valid_mut_ptr(),
                        all_valid: b.all_valid,
                        ..self.vec[idx].parts()
                    })?;
                    has_exc = false;
                } else if bool_buf.is_null() {
                    decode_into(&mut self.vec[idx])?;
                } else {
                    // SAFETY: `bool_buf` holds `VEC_LEN` `i64`s in `cx`.
                    let mut b = CSiftVec::from_parts(CSiftVecParts {
                        r#type: SVEC_I64,
                        data: bool_buf.cast(),
                        ..self.vec[idx].parts()
                    })?;
                    decode_into(&mut b)?;
                    let cnt_u = usize::from(cnt);
                    // SAFETY: `bool_buf`, `b.valid`, and `self.vec[idx].data` cover `cnt_u` entries plus `VEC_PAD`.
                    {
                        let b_valid_sl = if b.all_valid {
                            &[][..]
                        } else {
                            opt_slice(b.valid_mut_ptr().cast_const(), cnt_u.div_ceil(64))
                        };
                        let bool_sl = opt_slice(bool_buf.cast_const(), cnt_u);
                        let sv_ptr: *mut MaybeUninit<CSiftStrView> = self.vec[idx].data_mut_ptr().cast();
                        let sv_sl = opt_slice_mut(sv_ptr, cnt_u);
                        for j in 0..cnt_u {
                            let valid_j = b.all_valid || ((b_valid_sl[j >> 6] >> (j & 63)) & 1) != 0;
                            sv_sl[j].write(if valid_j { bool_text(bool_sl[j]) } else { EMPTY_STRVIEW });
                        }
                        opt_slice_mut(self.vec[idx].data_mut_ptr().add(cnt_u * size_of::<CSiftStrView>()), VEC_PAD)
                            .fill(0);
                    }
                    // SAFETY: `self.vec[idx].data` and `b.valid` live in `cx` / `gran_cx`.
                    self.vec[idx] = CSiftVec::from_parts(CSiftVecParts {
                        r#type: self.vec[idx].ty(),
                        data: self.vec[idx].data_mut_ptr(),
                        ..b.parts()
                    })?;
                }
                if has_exc {
                    self.unholdable()?;
                }
                self.granule_nans(idx, off, cnt)?;
                self.patch_col(idx, off, cnt)?;
                if col_spec.jtype {
                    let tags = self.granule_tags(idx)?;
                    if tags.is_null() {
                        return Ok(());
                    }
                    // SAFETY: `tags` covers `off + cnt` rows in `gran_cx`.
                    let tags_sl = opt_slice(tags, usize::from(off) + usize::from(cnt));
                    self.fill_jtype(idx, tags_sl, off, cnt)?;
                }
            }
            for midx in 0..self.masks.len() {
                let mb = self.masks[midx].bits;
                let leaf = self.masks[midx].spec.leaf;
                if is_slab {
                    // SAFETY: `mb` holds `VEC_WORDS` u64s; `rb` is non-null when `is_slab`.
                    {
                        let mb_sl = opt_slice_mut(mb, VEC_WORDS);
                        mb_sl.fill(0);
                        let cv = rowbuf_col_view(&*self.granule.rb, leaf as usize);
                        let reader = ColViewReader::new(&cv, usize::from(off) + usize::from(cnt));
                        for j in 0..usize::from(cnt) {
                            let row_at = usize::from(off) + j;
                            if key_row_present(reader.is_null(row_at), reader.tag(row_at)) {
                                mb_sl[j >> 6] |= 1u64 << (j & 63);
                            }
                        }
                    }
                } else {
                    if !self.masks[midx].cursor_open {
                        // SAFETY: `granule.view` is open and `masks[midx].cursor` is in `cx`.

                        call_eb(|eb| {
                            sift_f2as_pg_vec_cursor_open(
                                ptr::from_mut(&mut self.granule.view).cast(),
                                gcx,
                                leaf,
                                0,
                                ptr::from_mut(&mut self.masks[midx].cursor).cast(),
                                true,
                                eb,
                            );
                        })?;

                        self.masks[midx].cursor_open = true;
                    }
                    // SAFETY: `masks[midx].cursor` is open for key-present decoding.

                    call_eb(|eb| {
                        sift_f2as_pg_vec_cursor_key_present(
                            ptr::from_mut(&mut self.masks[midx].cursor).cast(),
                            off,
                            cnt,
                            mb,
                            eb,
                        )
                    })?;

                    self.patch_mask(midx, off, cnt)?;
                }
                self.mask_in[midx] = PullMaskIn(CSiftVexprMaskIn { bits: mb, valid: ptr::null() });
            }
            Ok(())
        }
    }

    pub(crate) fn index_payload(&mut self, idx: usize, at: u32, len: &mut u32) -> Result<*const c_char, SiftError> {
        unsafe {
            let leaf = self.columns[idx].spec.leaf;
            if self.granule.is_slab() {
                // SAFETY: `granule.rb` is non-null when `is_slab`; `at < granule.n`.
                {
                    let cv = rowbuf_col_view(&*self.granule.rb, leaf as usize);
                    if cv.tag.is_null() || cv.xpay.is_null() {
                        return Ok(ptr::null());
                    }
                    let au = at as usize;
                    let tg = opt_slice(cv.tag, au + 1)[au];
                    if !pull_holds_payload(tg, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
                        return Ok(ptr::null());
                    }
                    *len = opt_slice(cv.xplen, au + 1)[au];
                    return Ok(opt_slice(cv.xpay, au + 1)[au]);
                }
            }
            let tags = self.granule_tags(idx)?;
            if tags.is_null() {
                return Ok(ptr::null());
            }
            // SAFETY: `tags` covers `at + 1` rows.
            let tag = opt_slice(tags, (at as usize) + 1)[at as usize];
            if !pull_holds_payload(tag, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
                return Ok(ptr::null());
            }
            // SAFETY: `granule.view` is open and `gran_cx` is live.

            call_eb(|eb| {
                sift_f2as_pg_gran_exc_payload(
                    ptr::from_mut(&mut self.granule.view).cast(),
                    self.gran_cx.raw(),
                    leaf,
                    at as i32,
                    len,
                    eb,
                )
            })
        }
    }

    pub(crate) fn index_tag(&mut self, idx: usize, at: u32) -> Result<u8, SiftError> {
        let leaf = self.columns[idx].spec.leaf;
        if self.granule.is_slab() {
            // SAFETY: `granule.rb` is non-null when `is_slab`; `at < granule.n`.
            unsafe {
                let cv = rowbuf_col_view(&*self.granule.rb, leaf as usize);
                return Ok(opt_slice(cv.tag, (at as usize) + 1).get(at as usize).copied().unwrap_or(0));
            }
        }
        if !self.granule.changes.is_null() {
            return Ok(SIFT_COLTAG_UNSURE);
        }
        let tags = self.granule_tags(idx)?;
        if tags.is_null() {
            return Ok(SIFT_COLTAG_UNSURE);
        }
        // SAFETY: `tags` covers `at + 1` rows.
        Ok(unsafe { opt_slice(tags, (at as usize) + 1) }[at as usize])
    }
}
