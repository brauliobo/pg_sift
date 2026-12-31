use core::borrow::Borrow;
use core::ffi::c_char;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::zero::FromZeros;

use sift_alloc::{BudgetVec, Full};
use sift_f2_l0::rows::{Rows, Values};
use sift_host::SiftError;

use sift_pg_table::rows::kind_code;

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::granule_gp::{SIFT_CHINT_AUTO, SIFT_CHINT_LIST};
use crate::f2::storage::abi::structs::CColView;
use crate::f2::storage::l0::rowbuf::{CRowBuf, CRows, SIFT_CHINT_ASTEXT};

/// The addresses and lengths of texts, as the part writer takes them. A text that is not there has a null address.
#[derive(Debug)]
pub(super) struct TextArrays {
    pub at: BudgetVec<*const c_char>,
    pub len: BudgetVec<u32>,
}

impl TextArrays {
    pub fn collect<'a>(rows: &Rows, count: usize, texts: impl Iterator<Item = Option<&'a [u8]>>) -> Result<Self, Full> {
        let mut to = Self { at: BudgetVec::new(rows.budget())?, len: BudgetVec::new(rows.budget())? };
        to.at.reserve_exact(count)?;
        to.len.reserve_exact(count)?;
        texts.into_iter().try_for_each(|text| {
            to.at.push(text.map_or(ptr::null(), |text| text.as_ptr().cast()))?;
            to.len.push(text.map_or(0, |text| text.len() as u32))
        })?;
        Ok(to)
    }
}

/// What a spec says about column `col`, in the form the part writer takes.
pub(super) fn describe(spec: &CSiftPartSpec, col: usize, kind: i32) -> CColIn {
    // SAFETY: each array a spec has holds a value per column.
    let (hint, key_leaf, scale) = unsafe {
        (
            spec.hints.as_ref().map_or(SIFT_CHINT_AUTO, |hints| *ptr::from_ref(hints).add(col)),
            spec.key_leaf.as_ref().is_some_and(|leaf| *ptr::from_ref(leaf).add(col)),
            spec.scales.as_ref().map_or(0, |scales| *ptr::from_ref(scales).add(col)),
        )
    };
    CColIn {
        kind,
        hint: hint & !SIFT_CHINT_ASTEXT,
        _pad1: key_leaf.into(),
        scale: scale as i8,
        astext: !spec.hints.is_null() && hint & SIFT_CHINT_ASTEXT != 0,
        ..CColIn::new_zeroed()
    }
}

/// Rows with the arrays the part writer reads them through.
#[derive(Debug)]
pub struct LentRows<'a, R = &'a Rows> {
    pub cols: Vec<CColIn>,
    rows: CRows,
    _texts: Vec<TextArrays>,
    _from: R,
    spec: PhantomData<&'a CSiftPartSpec>,
}

impl<R> Deref for LentRows<'_, R> {
    type Target = CRows;
    #[inline]
    fn deref(&self) -> &CRows {
        &self.rows
    }
}

impl<R> DerefMut for LentRows<'_, R> {
    #[inline]
    fn deref_mut(&mut self) -> &mut CRows {
        &mut self.rows
    }
}

impl<R> LentRows<'_, R> {
    /// Column `col` as a scan reads it.
    pub fn view(&self, col: usize) -> CColView {
        let from = &self.cols[col];
        CColView {
            kind: from.kind as u32,
            i: from.i,
            f: from.f,
            s: from.s,
            slen: from.slen,
            isnull: from.isnull,
            tag: from.tag,
            keyp: ptr::null(),
            xpay: from._res0.cast(),
            xplen: from._res1.cast(),
            dcode: ptr::null(),
            dict: ptr::null(),
        }
    }
}

pub fn lend<R: Borrow<Rows>>(owner: R, spec: &CSiftPartSpec) -> Result<LentRows<'_, R>, SiftError> {
    let from = owner.borrow();
    let layout = from.layout();
    let mut held = Vec::new();
    let mut cols = Vec::with_capacity(layout.ncols());
    for (col, &kind) in layout.kinds().iter().enumerate() {
        let column = from.column(col);
        let mut to = describe(spec, col, kind_code(kind));
        (to.isnull, to.tag) = (column.nulls().as_ptr(), column.tags().as_ptr());
        match column.values() {
            Values::Int(values) => to.i = values.as_ptr(),
            Values::Float(values) => to.f = values.as_ptr(),
            Values::Text(spans) => {
                let texts = spans.iter().zip(column.nulls()).map(|(&span, &null)| (!null).then(|| from.bytes(span)));
                let arrays = TextArrays::collect(from, spans.len(), texts)?;
                (to.s, to.slen) = (arrays.at.as_ptr(), arrays.len.as_ptr());
                held.push(arrays);
            }
        }
        if !column.payloads().is_empty() {
            let payloads =
                column.payloads().iter().map(|&span| Some(from.bytes(span)).filter(|bytes| !bytes.is_empty()));
            let arrays = TextArrays::collect(from, column.len(), payloads)?;
            (to._res0, to._res1) = (arrays.at.as_ptr().cast(), arrays.len.as_ptr().cast());
            held.push(arrays);
        }
        if let Some(at) = layout.groups().iter().position(|group| group.col == col) {
            (to.hint, to.eoff) = (SIFT_CHINT_LIST, from.starts(at).as_ptr());
        }
        to.group1 = layout.parent(col).map_or(0, |group| group as u16 + 1);
        cols.push(to);
    }
    let rows = CRows {
        nrows: from.len() as i32,
        ncols: layout.ncols() as i32,
        tid: from.tids().as_ptr(),
        xmin: from.xmins().as_ptr(),
        cmin: from.cmins().as_ptr(),
        cols: cols.as_ptr(),
        keys: from.keys().as_ptr(),
        sort_cols: spec.sort_cols,
        sort_flags: spec.sort_flags.as_ptr(),
        nsort: spec.nsort,
        preagg: spec.preagg,
        preagg_decl: spec.preagg_decl,
        map_key: spec.map_key,
        time_col: spec.time_col,
        time_cols: spec.time_cols,
        compress_alg: spec.compress_alg,
        kll: spec.kll,
        skip_decl: spec.skip_decl,
        col_ids: spec.col_ids,
        ncol_ids: spec.ncol_ids,
        defaults: spec.defaults,
        defaults_len: spec.defaults_len,
        defaults_stamp: spec.defaults_stamp,
        ..CRows::new_zeroed()
    };
    Ok(LentRows { cols, rows, _texts: held, _from: owner, spec: PhantomData })
}

/// Makes the empty buffer `to`, which was made for `spec`, show `rows` without copying them. The rows stay until its
/// memory is given back.
///
/// # Safety
/// `to` must be a live buffer that nobody appends to or changes from now on, and `spec` must outlive it.
pub unsafe fn show_rows(to: *mut CRowBuf, rows: Rows, spec: &CSiftPartSpec) -> Result<(), SiftError> {
    // SAFETY: the arrays of the buffer have a place per column, and those of the rows live in the context of the buffer.
    unsafe {
        let lent = lend(rows, spec)?;
        let (lent, _) = pg_own_box((&*to).cx, lent)?;
        let (to, from) = ((&mut *to).arrays_mut(), &*lent);
        let rows = &from._from;
        for (col, view) in (0..from.cols.len()).map(|col| (col, from.view(col))) {
            *to.i.add(col) = view.i.cast_mut();
            *to.f.add(col) = view.f.cast_mut();
            *to.s.add(col) = view.s.cast_mut();
            *to.slen.add(col) = view.slen.cast_mut();
            *to.isnull.add(col) = view.isnull.cast_mut();
            *to.tag.add(col) = view.tag.cast_mut();
            *to.xpay.add(col) = view.xpay.cast_mut();
            *to.xplen.add(col) = view.xplen.cast_mut();
        }
        for (at, group) in rows.layout().groups().iter().enumerate() {
            let elems = rows.elem_count(at) as u32;
            *to.estart.add(group.col) = rows.starts(at).as_ptr().cast_mut();
            *to.nelem.add(group.col) = elems;
            if !to.ecap.is_null() {
                for &member in &group.members {
                    *to.ecap.add(member) = elems;
                }
            }
        }
        (to.n, to.max, to.mem_bytes) = (from.nrows, from.nrows, rows.mem_bytes() as u64);
        (to.tid, to.xmin, to.cmin) = (from.tid.cast_mut(), from.xmin.cast_mut(), from.cmin.cast_mut());
        (to.subxid, to.keys) = (rows.subxids().as_ptr().cast_mut(), rows.keys().as_ptr().cast_mut());
        Ok(())
    }
}
