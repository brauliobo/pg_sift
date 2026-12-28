use crate::abi::ws::{
    ColFilterTypesTryArgs, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_COL_IDXPAD,
    SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I32, SIFT_COLL_I64, SIFT_SRC_JT_ALL, SIFT_SRC_PAD,
    SiftColLaneInfoC, SiftColSelC, SiftColUnitC, SiftColVecC, SiftSrcBufC, SiftSrcDictC,
    SiftSrcLeafBufC, SiftSrcSelC, SiftSrcVecC, col_filter_types_try, col_nwords, col_vet_try,
    dict_full_cb, sift_col_sel_count, sift_col_sel_idx, sift_rs_col_filter_tids,
    sift_rs_col_group_offsets, sift_rs_col_point_narrow, sift_rs_col_read, sift_rs_col_read_idx,
    sift_rs_col_read_lane, sift_rs_col_sel_all, sift_rs_col_sel_alloc, sift_rs_col_unit_allvisible,
    sift_rs_cwbuf_invalidate_plans,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{err_from_buf, host_out};
use crate::common::{pg_free, unsupported_err};
use crate::core::store_card::SiftSrcLeafC;
use crate::table::col::dict::SiftColDictC;
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::col::{SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING};
use sift_abi::pg::{BOOLOID, NUMERICOID, TEXTOID};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_slice};
use sift_pg_base::zero::FromZeros;
const SEL_SPARSE: u64 = 8;
#[unsafe(no_mangle)]
pub static sift_src_vtype_size: [usize; 4] = [
    size_of::<i32>(),
    size_of::<i64>(),
    size_of::<f64>(),
    size_of::<u32>(),
];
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
unsafe fn nan_values(l: &SiftSrcLeafC, data: *mut u8, isnull: *mut u8, vec: &SiftSrcVecC) {
    if vec.ovf.is_null() || !src_nan_leaf(l) {
        return;
    }
    let n = vec.n as usize;
    let i64_data = data as *mut i64;
    let mut w = 0usize;
    while w * 64 < n {
        let mut b = unsafe { *vec.ovf.add(w) };
        while b != 0 {
            let tz = b.trailing_zeros() as usize;
            let i = w * 64 + tz;
            unsafe {
                *i64_data.add(i) = i64::MAX;
                *isnull.add(i) = 0;
            }
            b &= b - 1;
        }
        w += 1;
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
pub unsafe fn sift_srcsel_init(a: *mut SiftSrcSelC, mcxt: *mut HostMemCtx, heapoid: u32) {
    unsafe {
        ptr::write_bytes(a, 0, 1);
        (*a).mcxt = mcxt;
        (*a).heapoid = heapoid;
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
            a.idxcap = need.max(1024);
            a.idx = pg_alloc(a.mcxt, (a.idxcap as usize) * size_of::<u32>(), 8, false)?.cast();
        }
        sift_col_sel_idx(&a.sel, a.idx);
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_unit_impl(
    a: &mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    nrow: &mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_rs_col_sel_all(cu, &mut a.sel))?;
        a.nrow = a.sel.n;
        let kept = host_out(false, |output, err| {
            sift_rs_col_filter_tids(cu, a.keep, &mut a.sel, output, err)
        })?;
        if !kept {
            a.units_skipped += 1;
            return Ok(false);
        }
        a.compact = u64::from(a.sel.count) * SEL_SPARSE <= u64::from(a.nrow);
        *nrow = if a.compact { a.sel.count } else { a.nrow };
        if a.compact {
            compact_idx(a)?;
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_srcsel_unit(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    nrow: &mut u32,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = srcsel_unit_impl(&mut *a, cu, nrow)?;
        *out = r;
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_read_impl(
    a: &SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    vec: *mut SiftColVecC,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = if a.compact {
            sift_rs_col_read_idx(cu, col, a.idx, a.sel.count, vec, &mut eb)
        } else {
            sift_rs_col_read(cu, col, ptr::null(), vec, &mut eb)
        };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_srcsel_read(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    vec: *mut SiftColVecC,
) -> Result<(), SiftError> {
    unsafe { srcsel_read_impl(&*a, cu, col, vec) }
}
pub(crate) unsafe fn srcsel_live_impl(
    a: &SiftSrcSelC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if a.compact {
            let count = a.sel.count as usize;
            let words = opt_slice_mut(bits.cast::<MaybeUninit<u64>>(), count.div_ceil(64));
            words.fill(MaybeUninit::new(u64::MAX));
            if let Some(last) = words.last_mut() {
                last.write(u64::MAX >> (count.wrapping_neg() & 63));
            }
            return Ok(());
        }
        if !a.keep.is_null() {
            write_slice(bits, opt_slice(a.sel.bits, a.sel.nwords as usize));
            return Ok(());
        }
        let mut all = SiftColSelC {
            n: 0,
            nwords: 0,
            count: 0,
            bits: ptr::null_mut(),
        };
        sift_pg_base::host_result!(sift_rs_col_sel_all(cu, &mut all))?;
        sift_rs_col_point_narrow(cu, &mut all)?;
        write_slice(bits, opt_slice(all.bits, all.nwords as usize));
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_srcsel_live(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    unsafe { srcsel_live_impl(&*a, cu, bits) }
}
unsafe fn srcsel_stored<F>(
    a: &SiftSrcSelC,
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
    mut op: F,
) -> Result<(), SiftError>
where
    F: FnMut(*const SiftColUnitC, &mut SiftColSelC) -> Result<(), SiftError>,
{
    unsafe {
        let mut vs = SiftColSelC {
            n: 0,
            nwords: 0,
            count: 0,
            bits: ptr::null_mut(),
        };
        if a.compact {
            sift_pg_base::host_result!(sift_rs_col_sel_alloc(src, a.nrow, &mut vs))?;
            for i in 0..(a.sel.count as usize) {
                if ((*bits.add(i >> 6)) >> (i & 63)) & 1 != 0 {
                    let ord = *a.idx.add(i) as usize;
                    *vs.bits.add(ord >> 6) |= 1u64 << (ord & 63);
                }
            }
            sift_col_sel_count(&mut vs);
            op(cu, &mut vs)?;
            for i in 0..(a.sel.count as usize) {
                {
                    let ord = *a.idx.add(i) as usize;
                    if ((*vs.bits.add(ord >> 6)) >> (ord & 63)) & 1 == 0 {
                        *bits.add(i >> 6) &= !(1u64 << (i & 63));
                    }
                }
            }
            return Ok(());
        }
        let n = if !a.keep.is_null() {
            a.nrow
        } else {
            (*cu).nrows
        };
        sift_pg_base::host_result!(sift_rs_col_sel_alloc(src, n, &mut vs))?;
        ptr::copy_nonoverlapping(bits, vs.bits, vs.nwords as usize);
        sift_col_sel_count(&mut vs);
        op(cu, &mut vs)?;
        ptr::copy_nonoverlapping(vs.bits, bits, vs.nwords as usize);
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_vet_needed_impl(cu: *const SiftColUnitC) -> Result<bool, SiftError> {
    let av = host_out(false, |output, err| unsafe {
        sift_rs_col_unit_allvisible(cu, output, err)
    })?;
    Ok(!av)
}
pub unsafe fn sift_rs_srcsel_vet_needed(
    cu: *const SiftColUnitC,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = srcsel_vet_needed_impl(cu)?;
        *out = r;
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_vet_impl(
    a: &SiftSrcSelC,
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if srcsel_vet_needed_impl(cu)? {
            srcsel_stored(a, src, cu, bits, |u, vs| {
                sift_pg_base::host_result!(col_vet_try(u, vs))
            })?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_srcsel_vet(
    a: *mut SiftSrcSelC,
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    unsafe { srcsel_vet_impl(&*a, src, cu, bits) }
}
pub(crate) unsafe fn srcsel_leaf_buf_impl(
    cxt: *mut HostMemCtx,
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
        b.cap = need.max(4096);
        b.data = pg_alloc(cxt, b.cap * 8, 8, false)?.cast();
        b.isnull = pg_alloc(cxt, b.cap, 8, false)?.cast();
        b.ovf = pg_alloc(cxt, col_nwords(b.cap) * size_of::<u64>(), 8, false)?.cast();
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_srcsel_leaf_buf(
    cxt: *mut HostMemCtx,
    b: *mut SiftSrcLeafBufC,
    n: usize,
) -> Result<(), SiftError> {
    unsafe { srcsel_leaf_buf_impl(cxt, &mut *b, n) }
}
pub(crate) unsafe fn srcsel_fill_impl(
    a: &SiftSrcSelC,
    l: &SiftSrcLeafC,
    v: &SiftColVecC,
    buf: &SiftSrcBufC,
    dict: *mut SiftSrcDictC,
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
                let (dst, src) = (
                    opt_slice_mut(buf.data.cast::<MaybeUninit<i32>>(), n),
                    opt_slice(v.i, n),
                );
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
        ptr::write_bytes((buf.data as *mut u8).add(n * esz), 0, SIFT_SRC_PAD * esz);
        vec.data = buf.data;
        vec.dict = if l.vtype == SCV_CODE {
            dict
        } else {
            ptr::null()
        };
        vec.n = n as i64;
        vec.isnull = ptr::null();
        if !v.ovf.is_null() {
            let nw = col_nwords(n);
            write_slice(buf.ovf, opt_slice(v.ovf, nw));
            vec.ovf = buf.ovf;
        }
        if !v.nulls.is_null() {
            let (words, flags) = (
                opt_slice(v.nulls, n.div_ceil(64)),
                opt_slice_mut(buf.isnull.cast::<MaybeUninit<u8>>(), n),
            );
            for (&word, chunk) in words.iter().zip(flags.chunks_mut(64)) {
                for (bit, flag) in chunk.iter_mut().enumerate() {
                    flag.write(((word >> bit) & 1) as u8);
                }
            }
            vec.isnull = buf.isnull;
        }
        nan_values(l, buf.data, buf.isnull, vec);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_srcsel_fill(
    a: *mut SiftSrcSelC,
    l: *const SiftSrcLeafC,
    v: *const SiftColVecC,
    buf: *const SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: *mut SiftSrcVecC,
) -> Result<(), SiftError> {
    unsafe { srcsel_fill_impl(&*a, &*l, &*v, &*buf, dict, &mut *vec) }
}
pub(crate) unsafe fn sift_rs_srcsel_ords(
    a: *const SiftSrcSelC,
    rows: *const u32,
    n: c_int,
    out: &mut *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let a_ref = &*a;
        let count = n.max(0) as usize;
        let alloc_n = count.max(1) + SIFT_COL_IDXPAD;
        let ords = pg_alloc(ptr::null_mut(), alloc_n * size_of::<u32>(), 8, false)?.cast::<u32>();
        let (rows, slots) = (
            opt_slice(rows, count),
            opt_slice_mut(ords.cast::<MaybeUninit<u32>>(), count + SIFT_COL_IDXPAD),
        );
        let (values, pad) = slots.split_at_mut(count);
        for (slot, &row) in values.iter_mut().zip(rows) {
            slot.write(if a_ref.compact {
                *a_ref.idx.add(row as usize)
            } else {
                row
            });
        }
        pad.fill(MaybeUninit::new(0));
        *out = ords;
        Ok(())
    }
}
pub(crate) unsafe fn srcsel_read_lane_impl(
    a: &SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    l: &SiftSrcLeafC,
    buf: &SiftSrcBufC,
    dict: *mut SiftSrcDictC,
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
            let v: SiftColVecC = host_out(FromZeros::new_zeroed(), |output, eb| {
                sift_rs_col_read(cu, col, ptr::null(), output, eb)
            })?;
            let nw = col_nwords(info.n as usize);
            write_slice(buf.ovf, opt_slice(v.ovf, nw));
            vec.ovf = buf.ovf;
        } else if info.ovf {
            return Err(overflow_error(a.heapoid));
        }
        let n = info.n as usize;
        let esz = sift_src_vtype_size[l.vtype as usize];
        ptr::write_bytes((buf.data as *mut u8).add(n * esz), 0, SIFT_SRC_PAD * esz);
        vec.data = buf.data;
        vec.n = n as i64;
        vec.isnull = if info.nulls { buf.isnull } else { ptr::null() };
        vec.dict = ptr::null();
        vec.eoff = if a.compact {
            ptr::null()
        } else {
            let eoff = host_out(ptr::null(), |output, err| {
                sift_rs_col_group_offsets(cu, col, output, err)
            })?;
            eoff
        };
        nan_values(l, buf.data, buf.isnull, vec);
        if l.vtype == SCV_CODE {
            *dict = src_dict_from_col(&info.dict);
            vec.dict = dict;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_srcsel_read_lane(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    l: *const SiftSrcLeafC,
    buf: *const SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: *mut SiftSrcVecC,
) -> Result<(), SiftError> {
    unsafe { srcsel_read_lane_impl(&*a, cu, col, &*l, &*buf, dict, &mut *vec) }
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
pub(crate) struct SrcselFilterTypesImplArgs<'a0> {
    pub(crate) a: &'a0 SiftSrcSelC,
    pub(crate) cs: *mut crate::abi::src::SiftColSourceC,
    pub(crate) cu: *const SiftColUnitC,
    pub(crate) col: c_int,
    pub(crate) typid: u32,
    pub(crate) astext: bool,
    pub(crate) types: u32,
    pub(crate) bits: *mut u64,
}
pub(crate) unsafe fn srcsel_filter_types_impl(
    SrcselFilterTypesImplArgs {
        a,
        cs,
        cu,
        col,
        typid,
        astext,
        types,
        bits,
    }: SrcselFilterTypesImplArgs<'_>,
) -> Result<bool, SiftError> {
    let mask = (types & SIFT_SRC_JT_ALL) << 1;
    let deftag = stored_tag(typid);
    let mut known = true;
    unsafe {
        srcsel_stored(a, cs, cu, bits, |u, vs| {
            sift_pg_base::guard::call_host(|__err| {
                col_filter_types_try(ColFilterTypesTryArgs {
                    cu: u,
                    col,
                    tagmask: mask,
                    deftag,
                    astext,
                    sel: vs,
                    known: &mut known,
                    err: __err,
                })
            })
        })?;
    }
    Ok(known)
}
pub(crate) struct SiftRsSrcselFilterTypesArgs<'a0> {
    pub(crate) a: *mut SiftSrcSelC,
    pub(crate) cs: *mut crate::abi::src::SiftColSourceC,
    pub(crate) cu: *const SiftColUnitC,
    pub(crate) col: c_int,
    pub(crate) typid: u32,
    pub(crate) astext: bool,
    pub(crate) types: u32,
    pub(crate) bits: *mut u64,
    pub(crate) out: &'a0 mut bool,
}
pub(crate) unsafe fn sift_rs_srcsel_filter_types(
    SiftRsSrcselFilterTypesArgs {
        a,
        cs,
        cu,
        col,
        typid,
        astext,
        types,
        bits,
        out,
    }: SiftRsSrcselFilterTypesArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let known = srcsel_filter_types_impl(SrcselFilterTypesImplArgs {
            a: &*a,
            cs,
            cu,
            col,
            typid,
            astext,
            types,
            bits,
        })?;
        *out = known;
        Ok(())
    }
}
