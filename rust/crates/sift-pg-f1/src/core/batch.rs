use crate::core::{
    MAX_HEAP_TUPLES_PER_PAGE, SIFT_COL_DICT_MAX_ENTRY, SIFT_SB_PAGES, SiftCValsC, SiftColBatchC,
    f1_limit, f1_log_string_overflow, words_of,
};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::{
    SiftCDictC, SiftColValueC, cdict_release, cdict_reset, sift_cdict_create, sift_cdict_find,
    sift_cleaf_label, sift_rs_cdict_intern,
};
use crate::table::host_helpers::{cstr_bytes, host_alloc, host_realloc};
use core::ffi::{c_char, c_int};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_col_api::format::{SIFT_COL_DICT_MAX_BYTES, SIFT_COL_MAX_VALUE};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
/// C-ABI mirror of `SiftColRow` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColRowC {
    pub tid: CItemPointerData,
    pub ncols: c_int,
    pub val: *mut SiftColValueC,
    pub elem: *mut *mut SiftColValueC,
}
sift_pg_base::from_zeros!(SiftColRowC);
const _: () = assert!(size_of::<SiftColRowC>() == 32);
const _: () = assert!(offset_of!(SiftColRowC, ncols) == 8);
const _: () = assert!(offset_of!(SiftColRowC, val) == 16);
const _: () = assert!(offset_of!(SiftColRowC, elem) == 24);
/// C-ABI mirror of `SiftColRowRef` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColRowRefC {
    pub b: *const SiftColBatchC,
    pub row: u32,
}
#[repr(C)]
pub(crate) struct ElemBlockHeader {
    pub(crate) cap: usize,
}
#[inline]
pub(crate) fn tid_to_key(tid: CItemPointerData) -> u64 {
    let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
    (u64::from(blk) << 16) | u64::from(tid.ip_posid)
}
pub(crate) use crate::common::key_to_tid;
#[inline]
pub(crate) fn leaf_is_str(d: &SiftColDef) -> bool {
    d.store == SIFT_COLS_STR && d.kind == SIFT_COLK_SCALAR
}
#[inline]
fn block_sb(blk: u32) -> u32 {
    blk / (SIFT_SB_PAGES as u32)
}
#[inline]
fn regrow_in(mcxt: *mut HostMemCtx, ptr: *mut u8, bytes: usize) -> *mut u8 {
    unsafe {
        if ptr.is_null() {
            host_alloc(mcxt, bytes, 8, false).cast::<u8>()
        } else {
            host_realloc(ptr.cast(), bytes).cast::<u8>()
        }
    }
}
pub unsafe extern "C" fn sift_cbatch_create(
    mcxt: *mut HostMemCtx,
    schema: *const SiftColSchema,
) -> *mut SiftColBatchC {
    unsafe {
        if schema.is_null() {
            return ptr::null_mut();
        }
        let sr = &*schema;
        let ncols = sr.ncols.max(0) as usize;
        let b = host_alloc(mcxt, size_of::<SiftColBatchC>(), 8, true).cast::<SiftColBatchC>();
        if b.is_null() {
            return ptr::null_mut();
        }
        let br = &mut *b;
        br.mcxt = mcxt;
        br.schema = schema;
        br.rowcap = 256;
        br.keys = host_alloc(mcxt, (br.rowcap as usize) * size_of::<u64>(), 8, false).cast::<u64>();
        br.col =
            host_alloc(mcxt, ncols.max(1) * size_of::<SiftCValsC>(), 8, true).cast::<SiftCValsC>();
        br.dict = host_alloc(mcxt, ncols.max(1) * size_of::<*mut SiftCDictC>(), 8, true)
            .cast::<*mut SiftCDictC>();
        let cols = opt_slice(sr.cols, ncols);
        let dicts = opt_slice_mut(br.dict, ncols);
        let bcols = opt_slice_mut(br.col, ncols);
        for (i, cdef) in cols.iter().enumerate() {
            if leaf_is_str(cdef) {
                let d = sift_cdict_create(mcxt);
                (*d).leaf = &cols[i];
                dicts[i] = d;
            }
            if cdef.kind == SIFT_COLK_GROUP {
                bcols[i].eoff =
                    host_alloc(mcxt, ((br.rowcap as usize) + 1) * size_of::<u32>(), 4, true)
                        .cast::<u32>();
            }
        }
        b
    }
}
pub unsafe extern "C" fn sift_cbatch_reset(b: *mut SiftColBatchC, sb: u32) {
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        br.sb = sb;
        br.nrows = 0;
        br.keyed = false;
        br.unsorted = false;
        br.hasver = false;
        if br.ndead > 0 && !br.dead.is_null() {
            sift_pg_base::zero::zero_slice(br.dead, (br.deadrows / 64) as usize);
        }
        br.ndead = 0;
        let ncols = (*br.schema).ncols.max(0) as usize;
        for (v, &d) in opt_slice_mut(br.col, ncols)
            .iter_mut()
            .zip(opt_slice(br.dict, ncols))
        {
            let vn = v.n;
            super::reset_cvals_bitmaps(v, vn, true, false);
            if !d.is_null() {
                cdict_reset(d);
            }
        }
    }
}
pub(crate) fn batch_resize_rows_inner(b: &mut SiftColBatchC, rowcap: u32) {
    unsafe {
        b.rowcap = rowcap;
        let rc = rowcap as usize;
        b.keys = regrow_in(b.mcxt, b.keys.cast(), rc * size_of::<u64>()).cast::<u64>();
        if !b.xmin.is_null() {
            b.xmin = regrow_in(b.mcxt, b.xmin.cast(), rc * size_of::<u32>()).cast::<u32>();
            b.cmin = regrow_in(b.mcxt, b.cmin.cast(), rc * size_of::<u32>()).cast::<u32>();
        }
        let ncols = ((*b.schema).ncols).max(0) as usize;
        for v in opt_slice_mut(b.col, ncols) {
            if !v.eoff.is_null() {
                v.eoff =
                    regrow_in(b.mcxt, v.eoff.cast(), (rc + 1) * size_of::<u32>()).cast::<u32>();
            }
        }
    }
}
fn cvals_shrink(v: &mut SiftCValsC, cap: u32, vcap: usize) {
    let c = cap as usize;
    unsafe {
        v.key = host_realloc(v.key.cast(), c * size_of::<i64>()).cast::<i64>();
        if !v.nulls.is_null() {
            v.nulls = host_realloc(v.nulls.cast(), words_of(cap) * size_of::<u64>()).cast::<u64>();
        }
        if !v.ovf.is_null() {
            v.ovf = host_realloc(v.ovf.cast(), words_of(cap) * size_of::<u64>()).cast::<u64>();
        }
        if !v.otag.is_null() {
            v.otag = host_realloc(v.otag.cast(), c).cast::<u8>();
        }
        if !v.voff.is_null() {
            v.voff = host_realloc(v.voff.cast(), (c + 1) * size_of::<u32>()).cast::<u32>();
            v.vcap = vcap;
            v.vb = host_realloc(v.vb.cast(), vcap.max(1)).cast::<c_char>();
        }
    }
    v.cap = cap;
}
pub unsafe fn sift_cbatch_release(b: *mut SiftColBatchC) {
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        sift_cbatch_reset(b, br.sb);
        if br.rowcap > 256 {
            batch_resize_rows_inner(br, 256);
        }
        let ncols = (*br.schema).ncols.max(0) as usize;
        for (&d, v) in opt_slice(br.dict, ncols)
            .iter()
            .zip(opt_slice_mut(br.col, ncols))
        {
            if !d.is_null() {
                cdict_release(d);
            }
            if !v.key.is_null() && v.cap > 64 {
                cvals_shrink(v, 64, 1024);
            }
        }
    }
}
pub unsafe fn sift_cbatch_bytes(b: *const SiftColBatchC) -> usize {
    unsafe {
        if b.is_null() {
            return 0;
        }
        let br = &*b;
        let ver_sz = if !br.xmin.is_null() {
            2 * size_of::<u32>()
        } else {
            0
        };
        let mut m = (br.rowcap as usize) * (size_of::<u64>() + ver_sz);
        let ncols = ((*br.schema).ncols).max(0) as usize;
        for v in sift_pg_base::guard::opt_slice(br.col, ncols) {
            m += (v.cap as usize) * (size_of::<i64>() + usize::from(!v.otag.is_null()))
                + usize::from(!v.nulls.is_null()) * words_of(v.cap) * size_of::<u64>()
                + usize::from(!v.ovf.is_null()) * words_of(v.cap) * size_of::<u64>()
                + if !v.eoff.is_null() {
                    ((br.rowcap as usize) + 1) * size_of::<u32>()
                } else {
                    0
                }
                + if !v.voff.is_null() {
                    v.vcap + ((v.cap as usize) + 1) * size_of::<u32>()
                } else {
                    0
                };
        }
        m
    }
}
pub unsafe fn sift_cbatch_trim(b: *mut SiftColBatchC) {
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        if br.nrows == 0 {
            return;
        }
        if br.rowcap > br.nrows {
            batch_resize_rows_inner(br, br.nrows);
        }
        let ncols = (*br.schema).ncols.max(0) as usize;
        for v in opt_slice_mut(br.col, ncols) {
            if v.n == 0 || v.cap <= v.n {
                continue;
            }
            let vcap = if !v.voff.is_null() {
                (opt_slice(v.voff, v.n as usize + 1)[v.n as usize] as usize).max(1)
            } else {
                0
            };
            cvals_shrink(v, v.n, vcap);
        }
    }
}
pub(crate) fn bitmap_set_inner(mcxt: *mut HostMemCtx, bits: &mut *mut u64, cap: u32, i: u32) {
    unsafe {
        if bits.is_null() {
            *bits = host_alloc(mcxt, words_of(cap) * size_of::<u64>(), 8, true).cast::<u64>();
        }
        opt_slice_mut(*bits, words_of(cap))[(i >> 6) as usize] |= 1u64 << (i & 63);
    }
}
pub(crate) fn bitmap_set_range(
    mcxt: *mut HostMemCtx,
    bits: &mut *mut u64,
    cap: u32,
    i: u32,
    n: u32,
) {
    unsafe {
        if bits.is_null() {
            *bits = host_alloc(mcxt, words_of(cap) * size_of::<u64>(), 8, true).cast::<u64>();
        }
        let words = opt_slice_mut(*bits, words_of(cap));
        let end = i + n;
        for word in (i >> 6)..end.div_ceil(64) {
            let lo = i.max(word << 6);
            let hi = end.min((word + 1) << 6);
            let len = hi - lo;
            let mask = (if len == 64 {
                u64::MAX
            } else {
                (1u64 << len) - 1
            }) << (lo & 63);
            words[word as usize] |= mask;
        }
    }
}
pub(crate) fn vals_resize_inner(mcxt: *mut HostMemCtx, v: &mut SiftCValsC, cap: u32) {
    unsafe {
        let (old_cap, c) = (v.cap, cap as usize);
        v.key = regrow_in(mcxt, v.key.cast(), c * size_of::<i64>()).cast::<i64>();
        if !v.nulls.is_null() {
            let old_w = words_of(old_cap);
            let new_w = words_of(cap);
            v.nulls = host_realloc(v.nulls.cast(), new_w * size_of::<u64>()).cast::<u64>();
            if new_w > old_w {
                sift_pg_base::zero::zero_slice(v.nulls.add(old_w), new_w - old_w);
            }
        }
        if !v.ovf.is_null() {
            let old_w = words_of(old_cap);
            let new_w = words_of(cap);
            v.ovf = host_realloc(v.ovf.cast(), new_w * size_of::<u64>()).cast::<u64>();
            if new_w > old_w {
                sift_pg_base::zero::zero_slice(v.ovf.add(old_w), new_w - old_w);
            }
        }
        if !v.otag.is_null() {
            v.otag = host_realloc(v.otag.cast(), c).cast::<u8>();
            if cap > old_cap {
                sift_pg_base::zero::zero_slice(
                    v.otag.add(old_cap as usize),
                    (cap - old_cap) as usize,
                );
            }
        }
        if !v.voff.is_null() {
            v.voff = host_realloc(v.voff.cast(), (c + 1) * size_of::<u32>()).cast::<u32>();
        }
        v.cap = cap;
    }
}
pub(crate) fn vals_reserve_inner(mcxt: *mut HostMemCtx, v: &mut SiftCValsC, extra: u32) {
    let mut cap = v.cap;
    if v.n + extra <= cap {
        return;
    }
    while v.n + extra > cap {
        cap = (cap * 2).max(64);
    }
    vals_resize_inner(mcxt, v, cap);
}
pub(crate) fn vals_put_inner(
    mcxt: *mut HostMemCtx,
    v: &mut SiftCValsC,
    key: i64,
    isnull: bool,
    ovf: bool,
    tag: u8,
) {
    unsafe {
        if v.n == v.cap {
            vals_reserve_inner(mcxt, v, 1);
        }
        let idx = v.n;
        opt_slice_mut(v.key, v.cap as usize)[idx as usize] = if isnull { 0 } else { key };
        if isnull {
            bitmap_set_inner(mcxt, &mut v.nulls, v.cap, idx);
        }
        if ovf {
            bitmap_set_inner(mcxt, &mut v.ovf, v.cap, idx);
        }
        if tag != SIFT_COLTAG_UNKNOWN {
            if v.otag.is_null() {
                v.otag = host_alloc(mcxt, v.cap as usize, 1, true).cast::<u8>();
            }
            opt_slice_mut(v.otag, v.cap as usize)[idx as usize] = tag;
        }
        v.n += 1;
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn vals_put_var_inner(
    mcxt: *mut HostMemCtx,
    v: &mut SiftCValsC,
    leaf: *const SiftColDef,
    s: *const u8,
    mut len: u32,
    isnull: bool,
    ovf: bool,
    tag: u8,
) -> Result<(), SiftError> {
    unsafe {
        let start = if v.n == 0 {
            0
        } else {
            opt_slice(v.voff, v.n as usize + 1)[v.n as usize]
        };
        if isnull {
            len = 0;
        }
        if u64::from(start) + u64::from(len) > (i32::MAX as u64) {
            let label = String::from_utf8_lossy(cstr_bytes(sift_cleaf_label(leaf)));
            return Err(SiftError::limit(
                format!("the variable-length values of one unit of {label} exceed 2 GB"),
                "Leave the column out of the index, or index left(column, N) or a hash of it.",
            ));
        }
        if v.voff.is_null() {
            v.voff =
                host_alloc(mcxt, ((v.cap as usize) + 1) * size_of::<u32>(), 4, false).cast::<u32>();
            *v.voff = 0;
        }
        if v.n == v.cap {
            let next_cap = (v.cap * 2).max(64);
            v.voff = host_realloc(v.voff.cast(), ((next_cap as usize) + 1) * size_of::<u32>())
                .cast::<u32>();
        }
        vals_put_inner(mcxt, v, i64::from(len), isnull, ovf, tag);
        let need = (start as usize) + (len as usize);
        if v.vb.is_null() || need > v.vcap {
            v.vcap = (v.vcap * 2).max(1024).max(need);
            v.vb = regrow_in(mcxt, v.vb.cast(), v.vcap).cast::<c_char>();
        }
        if len > 0 && !s.is_null() {
            sift_pg_base::guard::copy_opt(s, v.vb.cast::<u8>().add(start as usize), len as usize);
        }
        opt_slice_mut(v.voff, v.cap as usize + 1)[v.n as usize] = start + len;
        Ok(())
    }
}
pub(crate) fn batch_check_key_inner(
    b: &SiftColBatchC,
    key: u64,
    first: bool,
    prev: u64,
) -> Result<(), SiftError> {
    let blk = (key >> 16) as u32;
    let off = (key & 0xFFFF) as u32;
    if !b.keyed && block_sb(blk) != b.sb {
        return Err(SiftError::invalid(format!(
            "sift_col: row {blk}/{off} is outside superblock {}",
            b.sb
        )));
    }
    if !(1..=MAX_HEAP_TUPLES_PER_PAGE).contains(&off) {
        return Err(SiftError::invalid(format!(
            "sift_col: row offset {off} is not a heap offset"
        )));
    }
    if !b.unsorted && !first && key <= prev {
        return Err(SiftError::invalid(
            "sift_col: rows must be added in ascending TID order",
        ));
    }
    Ok(())
}
pub(crate) fn batch_check_keys_inner(
    b: &SiftColBatchC,
    n: u32,
    checked: bool,
) -> Result<(), SiftError> {
    unsafe {
        let k = opt_slice(b.keys.add(b.nrows as usize), n as usize);
        let prev = opt_slice(b.keys, b.nrows as usize).last().copied().unwrap_or(0);
        let mut last = prev;
        let mut mn = u64::MAX;
        let (mut mx, mut wrongsb, mut unordered) = (0u64, 0u64, false);
        if !checked {
            for &kv in k {
                mn = mn.min(kv & 0xFFFF);
                mx = mx.max(kv & 0xFFFF);
                wrongsb |= u64::from(block_sb((kv >> 16) as u32) ^ b.sb);
            }
        }
        if !b.unsorted {
            for &kv in k {
                if kv <= last {
                    unordered = true;
                }
                last = kv;
            }
        }
        if (!checked
            && (mn < 1 || mx > u64::from(MAX_HEAP_TUPLES_PER_PAGE) || (!b.keyed && wrongsb != 0)))
            || unordered
        {
            for (i, &kv) in k.iter().enumerate() {
                batch_check_key_inner(
                    b,
                    kv,
                    b.nrows + (i as u32) == 0,
                    if i > 0 { k[i - 1] } else { prev },
                )?;
            }
        }
        Ok(())
    }
}
pub(crate) fn batch_reserve_rows_inner(b: &mut SiftColBatchC, extra: u32) {
    let mut cap = b.rowcap;
    if b.nrows + extra <= cap {
        return;
    }
    while b.nrows + extra > cap {
        cap *= 2;
    }
    batch_resize_rows_inner(b, cap);
}
pub(crate) fn batch_row_begin_inner(b: &mut SiftColBatchC, key: u64) -> Result<(), SiftError> {
    unsafe {
        let prev = opt_slice(b.keys, b.nrows as usize).last().copied().unwrap_or(0);
        batch_check_key_inner(b, key, b.nrows == 0, prev)?;
        if b.nrows == b.rowcap {
            batch_reserve_rows_inner(b, 1);
        }
        opt_slice_mut(b.keys, b.rowcap as usize)[b.nrows as usize] = key;
        Ok(())
    }
}
pub unsafe fn sift_cbatch_set_ver(b: *mut SiftColBatchC, r: u32, xmin: u32, cmin: u32) {
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        let rc = br.rowcap as usize;
        if !br.hasver {
            if xmin == 0 {
                return;
            }
            if br.xmin.is_null() {
                br.xmin = host_alloc(br.mcxt, rc * size_of::<u32>(), 4, true).cast::<u32>();
                br.cmin = host_alloc(br.mcxt, rc * size_of::<u32>(), 4, true).cast::<u32>();
            } else {
                sift_pg_base::zero::zero_slice(br.xmin, rc);
                sift_pg_base::zero::zero_slice(br.cmin, rc);
            }
            br.hasver = true;
        }
        opt_slice_mut(br.xmin, rc)[r as usize] = xmin;
        opt_slice_mut(br.cmin, rc)[r as usize] = if xmin != 0 { cmin } else { 0 };
    }
}
pub(crate) fn batch_group_end_inner(b: &mut SiftColBatchC, group: usize, count: u32) {
    unsafe {
        let eoff = opt_slice_mut(opt_slice(b.col, group + 1)[group].eoff, b.nrows as usize + 2);
        eoff[b.nrows as usize + 1] = eoff[b.nrows as usize] + count;
    }
}
fn inline_fits(b: &SiftColBatchC, id: usize, len: u32) -> bool {
    unsafe {
        let cap = (SIFT_COL_MAX_VALUE as u64).saturating_sub(32 << 20);
        let (mut total, sr) = (u64::from(len), &*b.schema);
        let ncols = sr.ncols.max(0) as usize;
        let dict_lim = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES as i64).max(0) as u64;
        let scols = opt_slice(sr.cols, ncols);
        let dicts = opt_slice(b.dict, ncols);
        for (c, cv) in opt_slice(b.col, ncols).iter().enumerate() {
            let (store, d) = (scols[c].store, dicts[c]);
            if store == SIFT_COLS_VAR {
                if cv.n > 0 && !cv.voff.is_null() {
                    total += u64::from(opt_slice(cv.voff, cv.n as usize + 1)[cv.n as usize]);
                }
            } else if !d.is_null() {
                let dnbytes = (*d).nbytes as u64;
                if cv.str_long || c == id || dnbytes > dict_lim {
                    total += cv.str_bytes;
                }
            }
        }
        total <= cap
    }
}
pub(crate) fn leaf_fits_inner(b: &mut SiftColBatchC, id: usize, s: *const u8, len: u32) -> bool {
    unsafe {
        let (d, v) = (
            opt_slice(b.dict, id + 1)[id],
            &opt_slice(b.col, id + 1)[id],
        );
        let budget = f1_limit(c"unit_bytes", SIFT_COL_MAX_VALUE as i64);
        let dict_entry_lim =
            f1_limit(c"dict_entry", i64::from(SIFT_COL_DICT_MAX_ENTRY)).max(0) as u32;
        let dict_bytes_lim = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES as i64).max(0) as u64;
        let used = if !d.is_null() {
            (*d).nbytes as u64
        } else if v.n == 0 || v.voff.is_null() {
            0
        } else {
            u64::from(opt_slice(v.voff, v.n as usize + 1)[v.n as usize])
        };
        let in_dict =
            !d.is_null() && (s.is_null() || { sift_cdict_find(d, s.cast::<c_char>(), len) >= 0 });
        let be_inline = d.is_null()
            || v.str_long
            || len > dict_entry_lim
            || (!in_dict && used + u64::from(len) > dict_bytes_lim);
        if (in_dict || used + u64::from(len) <= (budget.max(0) as u64))
            && (!be_inline || inline_fits(b, id, len))
        {
            return true;
        }
        let vm = &mut opt_slice_mut(b.col, id + 1)[id];
        if !vm.noted {
            vm.noted = true;
            let def = &opt_slice((*b.schema).cols, id + 1)[id];
            f1_log_string_overflow(id as i32, c_int::from(def.attno), def.path, budget);
        }
        false
    }
}
pub(crate) fn str_record_inner(b: &mut SiftColBatchC, id: usize, len: u32) {
    let v = unsafe { &mut opt_slice_mut(b.col, id + 1)[id] };
    v.str_bytes += u64::from(len);
    let lim = f1_limit(c"dict_entry", i64::from(SIFT_COL_DICT_MAX_ENTRY)).max(0) as u32;
    if len > lim {
        v.str_long = true;
    }
}
pub(crate) fn intern_checked(d: *mut SiftCDictC, s: *const u8, len: u32) -> Result<u32, SiftError> {
    let mut eb = SiftErrBuf::default();
    let code = unsafe { sift_rs_cdict_intern(d, s.cast::<c_char>(), len, &mut eb) };
    if code == u32::MAX && eb.status != SiftStatus::Ok as u32 {
        return Err(SiftError::from_err_buf(
            SiftStatus::from_u32(eb.status),
            &eb,
        ));
    }
    Ok(code)
}
pub(crate) fn put_value_inner(
    b: &mut SiftColBatchC,
    id: usize,
    v_in: &SiftColValueC,
) -> Result<(), SiftError> {
    unsafe {
        let def = &opt_slice((*b.schema).cols, id + 1)[id];
        let (store, dict) = (def.store, opt_slice(b.dict, id + 1)[id]);
        let mut v = *v_in;
        let mut isnull = v.isnull || v.overflow;
        if (store == SIFT_COLS_VAR || !dict.is_null())
            && !isnull
            && !leaf_fits_inner(b, id, v.as_str_ptr(), v.len)
        {
            v = SiftColValueC {
                v: 0,
                len: 0,
                lo: 0,
                isnull: true,
                overflow: true,
                xp: ptr::null(),
                xplen: 0,
                tag: SIFT_COLTAG_UNKNOWN,
            };
            isnull = true;
        }
        let mcxt = b.mcxt;
        if store == SIFT_COLS_VAR {
            let cv = &mut opt_slice_mut(b.col, id + 1)[id];
            return vals_put_var_inner(
                mcxt,
                cv,
                def,
                v.as_str_ptr(),
                v.len,
                isnull,
                v.overflow,
                v.tag,
            );
        }
        let key = if isnull {
            0i64
        } else {
            match store {
                SIFT_COLS_INT => v.v as i64,
                SIFT_COLS_STR => {
                    let code = intern_checked(dict, v.as_str_ptr(), v.len)?;
                    str_record_inner(b, id, v.len);
                    i64::from(code)
                }
                _ => f8_key(f64::from_bits(v.v as u64)),
            }
        };
        let cv = &mut opt_slice_mut(b.col, id + 1)[id];
        vals_put_inner(mcxt, cv, key, isnull, v.overflow, v.tag);
        Ok(())
    }
}
