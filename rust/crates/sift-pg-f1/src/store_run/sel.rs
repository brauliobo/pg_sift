use crate::abi::ws::{
    SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_COL_IDXPAD, SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I32,
    SIFT_COLL_I64, SIFT_SRC_JT_ALL, SIFT_SRC_PAD, SiftColLaneInfoC, SiftColSelC, SiftColUnitC, SiftColVecC,
    SiftSrcBufC, SiftSrcDictC, SiftSrcLeafBufC, SiftSrcSelC, SiftSrcVecC, col_filter_types_try, col_nwords,
    col_vet_try, dict_full_cb, sift_col_sel_count, sift_col_sel_idx, sift_rs_col_filter_tids,
    sift_rs_col_group_offsets, sift_rs_col_point_narrow, sift_rs_col_read, sift_rs_col_read_idx, sift_rs_col_read_lane,
    sift_rs_col_sel_all, sift_rs_col_sel_alloc, sift_rs_col_unit_allvisible, sift_rs_cwbuf_invalidate_plans,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{err_from_buf, host_out};
use crate::common::{pg_free, unsupported_err};
use crate::core::store_card::SiftSrcLeafC;
use crate::table::col::dict::SiftColDictC;
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::col::{SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING};
use sift_abi::pg::{BOOLOID, NUMERICOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_slice};
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
use sift_pg_base::zero::FromZeros;
const SEL_SPARSE: u64 = 8;
#[unsafe(no_mangle)]
pub static sift_src_vtype_size: [usize; 4] = [size_of::<i32>(), size_of::<i64>(), size_of::<f64>(), size_of::<u32>()];
const VTYPE_LANE: [c_int; 4] = [SIFT_COLL_I32, SIFT_COLL_I64, SIFT_COLL_F64, SIFT_COLL_CODE];
#[inline]
fn src_nan_leaf(l: &SiftSrcLeafC) -> bool {
    l.typid == NUMERICOID && l.kind == SCL_SCALAR
}
#[inline]
fn src_dict_from_col(d: &SiftColDictC) -> SiftSrcDictC {
    if d.off.is_null() {
        SiftSrcDictC {
            id: core::ptr::with_exposed_provenance(d.id as usize),
            n: d.n,
            off: ptr::null(),
            bytes: ptr::null(),
            order: None,
            octx: ptr::null(),
            get: d.get,
            full: Some(dict_full_cb()),
            gctx: d.gctx,
        }
    } else {
        SiftSrcDictC {
            id: core::ptr::with_exposed_provenance(d.id as usize),
            n: d.n,
            off: d.off,
            bytes: d.bytes,
            order: d.order,
            octx: d.octx,
            get: None,
            full: None,
            gctx: ptr::null(),
        }
    }
}
unsafe fn nan_values(l: &SiftSrcLeafC, buf: &SiftSrcBufC, vec: &SiftSrcVecC) {
    if vec.ovf.is_null() || !src_nan_leaf(l) {
        return;
    }
    let n = vec.n as usize;
    let data = unsafe { opt_slice_mut(buf.data.cast::<MaybeUninit<i64>>(), n) };
    let flags = unsafe { opt_slice_mut(buf.isnull.cast::<MaybeUninit<u8>>(), n) };
    for (w, &word) in unsafe { opt_slice(vec.ovf, n.div_ceil(64)) }.iter().enumerate() {
        let mut b = word;
        while b != 0 {
            let i = w * 64 + b.trailing_zeros() as usize;
            data[i].write(i64::MAX);
            flags[i].write(0);
            b &= b - 1;
        }
    }
}
fn overflow_error(heapoid: u32) -> SiftError {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_cwbuf_invalidate_plans(heapoid, &mut eb) };
    if !st.is_ok() {
        return err_from_buf(st, &eb);
    }
    unsupported_err(
        "sift: a column of the aggregate scan holds values its index cannot store",
        "The plan was made before the value was written: run the statement again, it is planned afresh. Or set sift.enable_agg to off for this query.",
    )
}
pub unsafe fn sift_srcsel_init(a: &mut SiftSrcSelC, mcxt: McxtRef<'_>, heapoid: u32) {
    unsafe {
        sift_pg_base::zero::zero_slice(a, 1);
        a.mcxt = mcxt.as_ptr();
        a.heapoid = heapoid;
    }
}
pub unsafe fn sift_srcsel_rows_left(bits: *const u64, nrow: u32) -> bool {
    let nw = (nrow as usize).div_ceil(64);
    unsafe { opt_slice(bits, nw) }.iter().any(|&word| word != 0)
}
fn compact_idx(a: &mut SiftSrcSelC) -> Result<(), SiftError> {
    unsafe {
        let need = a.sel.count + (SIFT_COL_IDXPAD as u32);
        if a.idxcap < need {
            pg_free(a.idx);
            a.idx = ptr::null_mut();
            a.idxcap = 0;
            let new_cap = need.max(1024);
            a.idx = alloc_typed_in::<u32>(a.mcxt, new_cap as usize, false)?;
            a.idxcap = new_cap;
        }
        sift_col_sel_idx(&a.sel, a.idx);
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_unit_impl(a: &mut SiftSrcSelC, cu: &SiftColUnitC) -> Result<Option<u32>, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_rs_col_sel_all(cu, &mut a.sel))?;
        a.nrow = a.sel.n;
        let kept = host_out(false, |output, err| sift_rs_col_filter_tids(cu, a.keep, &mut a.sel, output, err))?;
        if !kept {
            a.units_skipped += 1;
            return Ok(None);
        }
        a.compact = u64::from(a.sel.count) * SEL_SPARSE <= u64::from(a.nrow);
        if a.compact {
            compact_idx(a)?;
        }
        Ok(Some(if a.compact { a.sel.count } else { a.nrow }))
    }
}
pub(crate) unsafe fn srcsel_read_impl(
    a: &SiftSrcSelC,
    cu: &SiftColUnitC,
    col: c_int,
    vec: &mut SiftColVecC,
) -> Result<(), SiftError> {
    unsafe {
        if a.compact {
            sift_pg_base::host_result!(sift_rs_col_read_idx(cu, col, a.idx, a.sel.count, vec))
        } else {
            sift_pg_base::host_result!(sift_rs_col_read(cu, col, ptr::null(), vec))
        }
    }
}
fn stored_rows(a: &SiftSrcSelC, cu: &SiftColUnitC) -> u32 {
    if a.compact || !a.keep.is_null() { a.nrow } else { cu.nrows }
}
pub(crate) fn selection_len(a: &SiftSrcSelC, cu: &SiftColUnitC) -> usize {
    if a.compact { (a.sel.count as usize).div_ceil(64) } else { col_nwords(stored_rows(a, cu) as usize) }
}
fn compact_live(bits: &mut [MaybeUninit<u64>], count: usize) {
    let words = &mut bits[..count.div_ceil(64)];
    words.fill(MaybeUninit::new(u64::MAX));
    if let Some(last) = words.last_mut() {
        last.write(u64::MAX >> (count.wrapping_neg() & 63));
    }
}
pub(crate) unsafe fn srcsel_live_impl(
    a: &SiftSrcSelC,
    cu: &SiftColUnitC,
    bits: &mut [MaybeUninit<u64>],
) -> Result<(), SiftError> {
    if a.compact {
        compact_live(bits, a.sel.count as usize);
        return Ok(());
    }
    unsafe {
        let mut all = SiftColSelC::default();
        let sel = if a.keep.is_null() {
            sift_pg_base::host_result!(sift_rs_col_sel_all(cu, &mut all))?;
            sift_rs_col_point_narrow(cu, &mut all)?;
            &all
        } else {
            &a.sel
        };
        let nw = sel.nwords as usize;
        bits[..nw].write_copy_of_slice(opt_slice(sel.bits, nw));
        Ok(())
    }
}
fn expand(bits: &[u64], idx: &[u32], stored: &mut [u64]) {
    for (i, &ord) in idx.iter().enumerate() {
        if bits[i / 64] & (1 << (i % 64)) != 0 {
            stored[ord as usize / 64] |= 1 << (ord % 64);
        }
    }
}
fn retain(bits: &mut [u64], idx: &[u32], stored: &[u64]) {
    for (i, &ord) in idx.iter().enumerate() {
        if stored[ord as usize / 64] & (1 << (ord % 64)) == 0 {
            bits[i / 64] &= !(1 << (i % 64));
        }
    }
}
unsafe fn srcsel_stored(
    a: &SiftSrcSelC,
    cu: &SiftColUnitC,
    bits: &mut [u64],
    op: impl FnOnce(&mut SiftColSelC) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut vs = SiftColSelC::default();
        let n = stored_rows(a, cu);
        sift_pg_base::host_result!(sift_rs_col_sel_alloc(&*cu.src.cast(), n, &mut vs))?;
        let nw = vs.nwords as usize;
        let stored = opt_slice_mut(vs.bits, nw);
        let idx = a.compact.then(|| opt_slice(a.idx, a.sel.count as usize));
        if let Some(idx) = idx {
            expand(bits, idx, stored);
        } else {
            stored.copy_from_slice(&bits[..nw]);
        }
        sift_col_sel_count(&mut vs);
        op(&mut vs)?;
        let filtered = opt_slice(vs.bits, nw);
        if let Some(idx) = idx {
            retain(bits, idx, filtered);
        } else {
            bits[..nw].copy_from_slice(filtered);
        }
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_vet_needed_impl(cu: &SiftColUnitC) -> Result<bool, SiftError> {
    let av = host_out(false, |output, err| unsafe { sift_rs_col_unit_allvisible(cu, output, err) })?;
    Ok(!av)
}
pub(crate) unsafe fn srcsel_vet_impl(a: &SiftSrcSelC, cu: &SiftColUnitC, bits: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        if srcsel_vet_needed_impl(cu)? {
            srcsel_stored(a, cu, bits, |vs| sift_pg_base::host_result!(col_vet_try(cu, vs)))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_leaf_buf_impl(
    cxt: McxtRef<'_>,
    b: &mut SiftSrcLeafBufC,
    n: usize,
) -> Result<(), SiftError> {
    unsafe {
        let need = n + SIFT_SRC_PAD;
        if b.cap >= need {
            return Ok(());
        }
        pg_free(b.data);
        pg_free(b.isnull);
        pg_free(b.ovf);
        b.data = ptr::null_mut();
        b.isnull = ptr::null_mut();
        b.ovf = ptr::null_mut();
        b.cap = 0;
        let new_cap = need.max(4096);
        b.data = pg_alloc(cxt.as_ptr(), new_cap * 8, 8, false)?.cast();
        b.isnull = pg_alloc(cxt.as_ptr(), new_cap, 8, false)?.cast();
        b.ovf = alloc_typed_in::<u64>(cxt.as_ptr(), col_nwords(new_cap), false)?;
        b.cap = new_cap;
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_fill_impl(
    a: &SiftSrcSelC,
    l: &SiftSrcLeafC,
    v: &SiftColVecC,
    buf: &SiftSrcBufC,
    dict: &mut SiftSrcDictC,
    vec: &mut SiftSrcVecC,
) -> Result<(), SiftError> {
    unsafe {
        let n = v.n as usize;
        vec.ovf = ptr::null();
        vec.eoff = ptr::null();
        if !v.ovf.is_null() && buf.ovf.is_null() {
            return Err(overflow_error(a.heapoid));
        }
        match l.vtype {
            SCV_I32 => {
                let (dst, src) = (opt_slice_mut(buf.data.cast::<MaybeUninit<i32>>(), n), opt_slice(v.i, n));
                for (slot, &value) in dst.iter_mut().zip(src) {
                    slot.write(value as i32);
                }
            }
            SCV_I64 => {
                write_slice(buf.data.cast(), opt_slice(v.i, n));
            }
            SCV_F64 => {
                write_slice(buf.data.cast(), opt_slice(v.f, n));
            }
            SCV_CODE => {
                write_slice(buf.data.cast(), opt_slice(v.codes, n));
                *dict = src_dict_from_col(&*v.dict);
            }
            _ => {}
        }
        let esz = sift_src_vtype_size[l.vtype as usize];
        sift_pg_base::zero::zero_slice((buf.data as *mut u8).add(n * esz), SIFT_SRC_PAD * esz);
        vec.data = buf.data;
        vec.dict = if l.vtype == SCV_CODE { dict } else { ptr::null() };
        vec.n = n as i64;
        vec.isnull = ptr::null();
        if !v.ovf.is_null() {
            let nw = col_nwords(n);
            write_slice(buf.ovf, opt_slice(v.ovf, nw));
            vec.ovf = buf.ovf;
        }
        if !v.nulls.is_null() {
            let (words, flags) =
                (opt_slice(v.nulls, n.div_ceil(64)), opt_slice_mut(buf.isnull.cast::<MaybeUninit<u8>>(), n));
            for (&word, chunk) in words.iter().zip(flags.chunks_mut(64)) {
                for (bit, flag) in chunk.iter_mut().enumerate() {
                    flag.write(((word >> bit) & 1) as u8);
                }
            }
            vec.isnull = buf.isnull;
        }
        nan_values(l, buf, vec);
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_ords<'a>(a: &'a SiftSrcSelC, rows: &[u32]) -> Result<PgSlice<'a, u32>, SiftError> {
    let memory = unsafe { McxtRef::from_raw(a.mcxt) };
    let mut ords = memory.zeroed_slice::<u32>(rows.len() + SIFT_COL_IDXPAD)?;
    if a.compact {
        let idx = unsafe { opt_slice(a.idx, a.sel.count as usize) };
        for (slot, &row) in ords.iter_mut().zip(rows) {
            *slot = idx[row as usize];
        }
    } else {
        ords[..rows.len()].copy_from_slice(rows);
    }
    Ok(ords)
}
pub(crate) unsafe fn srcsel_read_lane_impl(
    a: &SiftSrcSelC,
    cu: &SiftColUnitC,
    col: c_int,
    l: &SiftSrcLeafC,
    buf: &SiftSrcBufC,
    dict: &mut SiftSrcDictC,
    vec: &mut SiftSrcVecC,
) -> Result<(), SiftError> {
    unsafe {
        let mut info = SiftColLaneInfoC {
            n: 0,
            nulls: false,
            ovf: false,
            dict: SiftColDictC {
                n: 0,
                off: ptr::null(),
                bytes: ptr::null(),
                id: 0,
                order: None,
                octx: ptr::null(),
                get: None,
                gctx: ptr::null(),
            },
        };
        sift_pg_base::host_result!(sift_rs_col_read_lane(
            cu,
            col,
            VTYPE_LANE[l.vtype as usize],
            buf.data,
            buf.isnull,
            &mut info
        ))?;
        vec.ovf = ptr::null();
        if info.ovf && !buf.ovf.is_null() {
            let v: SiftColVecC =
                host_out(FromZeros::new_zeroed(), |output, eb| sift_rs_col_read(cu, col, ptr::null(), output, eb))?;
            let nw = col_nwords(info.n as usize);
            write_slice(buf.ovf, opt_slice(v.ovf, nw));
            vec.ovf = buf.ovf;
        } else if info.ovf {
            return Err(overflow_error(a.heapoid));
        }
        let n = info.n as usize;
        let esz = sift_src_vtype_size[l.vtype as usize];
        sift_pg_base::zero::zero_slice((buf.data as *mut u8).add(n * esz), SIFT_SRC_PAD * esz);
        vec.data = buf.data;
        vec.n = n as i64;
        vec.isnull = if info.nulls { buf.isnull } else { ptr::null() };
        vec.dict = ptr::null();
        vec.eoff = if a.compact {
            ptr::null()
        } else {
            let eoff = host_out(ptr::null(), |output, err| sift_rs_col_group_offsets(cu, col, output, err))?;
            eoff
        };
        nan_values(l, buf, vec);
        if l.vtype == SCV_CODE {
            *dict = src_dict_from_col(&info.dict);
            vec.dict = dict;
        }
        Ok(())
    }
}
#[inline]
const fn stored_tag(typid: u32) -> u8 {
    if typid == BOOLOID {
        SIFT_COLTAG_BOOLEAN
    } else if typid == TEXTOID {
        SIFT_COLTAG_STRING
    } else {
        SIFT_COLTAG_NUMBER
    }
}
pub(crate) unsafe fn srcsel_filter_types_impl(
    a: &SiftSrcSelC,
    cu: &SiftColUnitC,
    col: c_int,
    typid: u32,
    astext: bool,
    types: u32,
    bits: &mut [u64],
) -> Result<bool, SiftError> {
    let mask = (types & SIFT_SRC_JT_ALL) << 1;
    let deftag = stored_tag(typid);
    let mut known = true;
    unsafe {
        srcsel_stored(a, cu, bits, |vs| {
            sift_pg_base::guard::call_host(|__err| {
                col_filter_types_try(cu, col, mask, deftag, astext, vs, &mut known, __err)
            })
        })?;
    }
    Ok(known)
}
