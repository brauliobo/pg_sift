use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::src::SiftVecC;
use crate::abi::ws::SIFT_AGG_MAX_COLS;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::engine::stored::{Groups, VectorColumn};
use crate::engine::{
    SAGG_SRC_ATTR, SCL_SCALAR, SCV_I32, SCV_I64, SF1V_ALL, SF1V_NONE, SF1V_SOME, SVD_PG_EXPR, SVEC_I64,
    sift_agg_key_bin_ptr, sift_rs_eng_grain_in,
};
use crate::execution_kernels::agg_abi::CSiftAggSpec;
use crate::root::pg_callbacks::palloc_cur;
use crate::store_run::sift_f1_att_leaf;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg_leaf;
/// C-ABI mirror of `SiftSrcFoldArgs` (`src/col/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcFoldArgsC {
    pub spec: *const c_void,
    pub group: *mut c_void,
    pub stats: *mut c_void,
    pub star: *mut c_void,
    pub rows: *mut c_void,
    pub gate: *const c_void,
    pub emit: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *const *mut c_void, *const *mut c_void)>,
    pub emit_arg: *mut c_void,
    pub host: *mut sift_abi::HostRel,
    pub is_table: bool,
    pub quals: *mut sift_abi::PgList,
    pub estate: *mut sift_abi::PgExecutorState,
}
#[repr(C)]
struct SiftVxOutC {
    vec: SiftVecC,
    data: *mut u8,
    valid: [u64; SIFT_VEC_WORDS],
    nan: [u64; SIFT_VEC_WORDS],
}
#[repr(C)]
pub(super) struct SiftAggPgItemC {
    pub expr: *const sift_pg_base::sys::pg::Expr,
    pub restype: u32,
    pub nin: c_int,
    pub col: [CSiftAggCol; SIFT_AGG_MAX_COLS],
}
#[repr(C)]
pub(crate) struct SiftF1CalKeyC {
    pub x: *mut c_void,
    bin: [u8; 64],
    pub typid: u32,
    pub cells: c_int,
    in_buf: *mut i64,
    valid: [u64; SIFT_VEC_WORDS],
    out: SiftVxOutC,
}
/// A calendar expression that a scan tests on stored days, months or years.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CalendarTest {
    expression: *mut c_void,
    typid: u32,
    cells: c_int,
}
/// A calendar expression that a query groups by, with the values of a batch that it is made of.
#[derive(Debug)]
pub(crate) struct CalendarKey(*mut SiftF1CalKeyC);
#[inline]
pub(crate) fn leaf_plain(l: *const SiftSrcLeafC) -> bool {
    if l.is_null() {
        return false;
    }
    let lr = unsafe { &*l };
    lr.kind == SCL_SCALAR && lr.parent < 0 && lr.path.is_null() && !lr.wide && !lr.lossy && !lr.scope
}
#[inline]
pub(crate) fn leaf_int(l: *const SiftSrcLeafC) -> bool {
    if !leaf_plain(l) {
        return false;
    }
    let lr = unsafe { &*l };
    (lr.vtype == SCV_I32 || lr.vtype == SCV_I64)
        && matches!(lr.typid, BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
#[inline]
fn cal_group_value(typid: u32, h: &Groups<'_>, group: usize) -> i64 {
    let k = h.key[group];
    if h.grain == 0 || typid == DATEOID { k } else { k.wrapping_mul(USECS_PER_DAY) }
}
unsafe fn cal_key_open_impl(
    cx: *mut HostMemCtx,
    spec_p: *const CSiftAggSpec,
    lay: *const SiftSrcLayoutC,
    leaf_out: &mut c_int,
) -> Result<*mut SiftF1CalKeyC, SiftError> {
    unsafe {
        let spec = &*spec_p;
        let key = &spec.keys[0];
        let bin = sift_agg_key_bin_ptr(spec, 0);
        let d_idx = key.derive;
        let d = if d_idx > 0 { ptr::from_ref(&spec.derive[(d_idx - 1) as usize]) } else { ptr::null() };
        if key.src != SAGG_SRC_ATTR || key.jleaf > 0 {
            return Ok(ptr::null_mut());
        }
        let cells;
        let mut x: *mut c_void = ptr::null_mut();
        let l: *const SiftSrcLeafC = if !bin.is_null() {
            let br = &*bin;
            cells = sift_f1_col::engine_logic::cal_bin_cells(br.status as c_int, br.stride_us, br.origin);
            if d.is_null() { sift_f1_att_leaf(lay, key.attno) } else { ptr::null() }
        } else {
            if d.as_ref().is_none_or(|dr| dr.kind != SVD_PG_EXPR) {
                return Ok(ptr::null_mut());
            }
            let mut it: SiftAggPgItemC = sift_pg_base::zero::FromZeros::new_zeroed();
            let _ri =
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 0, p0: spec_p.cast_mut(), p1: d.cast_mut(), p2: ptr::from_mut(&mut it)).try_run()?
        ;
            let lp = if it.nin == 1 && it.col[0].src == SAGG_SRC_ATTR {
                sift_f1_att_leaf(lay, it.col[0].attno)
            } else {
                ptr::null()
            };
            if lp.is_null() {
                return Ok(ptr::null_mut());
            }
            let mut rg = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 1, p0: it.expr.cast_mut());
            rg.try_call()?;
            cells = rg.i32s_3;
            if cells == 0 {
                return Ok(ptr::null_mut());
            }
            let rx =
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 2, p0: cx, p1: spec_p.cast_mut(), p2: d.cast_mut(), p3: ptr::from_mut(&mut it), u32s_0: it.col[0].typid, i32s_3: it.col[0].scale).try_run()?
        ;
            x = rx.p4;
            lp
        };
        if !leaf_int(l) || cells == 0 {
            return Ok(ptr::null_mut());
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let k_res = (|| -> Result<*mut SiftF1CalKeyC, SiftError> {
            let k = (palloc_cur(size_of::<SiftF1CalKeyC>(), true)?).cast::<SiftF1CalKeyC>();
            let in_buf = (palloc_cur(SIFT_VEC_LEN * size_of::<i64>() + 64, true)?).cast::<i64>();
            {
                let kr = &mut *k;
                let lr = &*l;
                kr.x = x;
                if !bin.is_null() {
                    let _rdb = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 7, p0: bin.cast_mut(), p1: kr.bin.as_mut_ptr(), b0: true).try_run()?;
                }
                kr.typid = lr.typid;
                kr.cells = cells;
                kr.in_buf = in_buf;
                let _rvo =
                    pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 7, p0: ptr::addr_of_mut!(kr.out), p1: cx)
                        .try_run()?;
                *leaf_out = lr.id;
            }
            Ok(k)
        })();
        drop(_old_mcxt);
        k_res
    }
}
impl CalendarKey {
    /// The key of `spec` with its leaf, or none when stored groups cannot make it.
    ///
    /// # Safety
    /// `spec` has a key, `lay` is the layout of its relation, and `cx` outlives the value.
    pub(crate) unsafe fn open(
        cx: *mut HostMemCtx,
        spec: *const CSiftAggSpec,
        lay: *const SiftSrcLayoutC,
    ) -> Result<Option<(Self, c_int)>, SiftError> {
        let mut leaf = -1;
        let key = unsafe { cal_key_open_impl(cx, spec, lay, &mut leaf) }?;
        Ok((!key.is_null()).then_some((Self(key), leaf)))
    }
    pub(crate) fn fits(&self, h: &Groups<'_>) -> bool {
        h.grain == 0 || sift_rs_eng_grain_in(unsafe { (*self.0).cells }, h.grain)
    }
    pub(crate) fn put(&mut self, h: &Groups<'_>, group: usize, row: usize) {
        if h.is_null(group) {
            return;
        }
        let k = unsafe { &mut *self.0 };
        k.valid[row >> 6] |= 1u64 << (row & 63);
        unsafe { opt_slice_mut(k.in_buf, SIFT_VEC_LEN)[row] = cal_group_value(k.typid, h, group) };
    }
    /// The keys of the first `n` rows; the next batch starts empty.
    pub(crate) fn column(&mut self, n: usize) -> Result<VectorColumn<'_>, SiftError> {
        unsafe { Ok(VectorColumn::new(*cal_key_vec(self.0, n as c_int)?)) }
    }
}
unsafe fn cal_key_vec(ck: *mut SiftF1CalKeyC, n: c_int) -> Result<*mut SiftVecC, SiftError> {
    let k = unsafe { &mut *ck };
    let mut bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
    bs.n_raw = n as u16;
    bs.n_active = n as u16;
    bs.all_active = true;
    for i in 0..n as usize {
        bs.mask[i >> 6] |= 1u64 << (i & 63);
    }
    let in_v = calendar_input(k.in_buf.cast(), k.valid.as_mut_ptr(), n as u16);
    let inp: [*const SiftVecC; 1] = [&in_v];
    if !k.x.is_null() {
        let _rd = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 6, p0: k.x, p1: inp.as_ptr().cast_mut(), p2: ptr::from_ref(&bs).cast_mut(), p3: ptr::addr_of_mut!(k.out), b0: true).try_run()?
        };
    } else {
        let _rdb = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 7, p0: k.bin.as_mut_ptr(), p1: ptr::from_ref(&bs).cast_mut(), p2: ptr::from_ref(&in_v).cast_mut(), p3: k.out.data, b1: true).try_run()?
        };
        k.out.valid = k.valid;
        k.out.vec = SiftVecC {
            data: k.out.data,
            valid: k.out.valid.as_mut_ptr(),
            sel: ptr::null_mut(),
            len: bs.n_raw,
            all_valid: false,
            dense: true,
            r#type: SVEC_I64 as c_int,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
    }
    k.valid = [0; SIFT_VEC_WORDS];
    Ok(ptr::addr_of_mut!(k.out.vec))
}
fn cal_test_at(t: &CalendarTest, v: i64, isnull: bool) -> Result<bool, SiftError> {
    unsafe {
        let mut bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
        bs.mask[0] = 1;
        bs.n_raw = 1;
        bs.n_active = 1;
        bs.all_active = true;
        let mut valid = u64::from(!isnull);
        let in_v = calendar_input(ptr::from_ref(&v).cast::<u8>().cast_mut(), &mut valid, 1);
        let inp: [*const SiftVecC; 1] = [&in_v];
        let _re =
        pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 6, p0: t.expression, p1: inp.as_ptr().cast_mut(), p2: ptr::from_ref(&bs).cast_mut(), b0: false).try_run()?
    ;
        let rb = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 8, p0: t.expression).try_run()?;
        Ok(rb.b0)
    }
}
impl CalendarTest {
    /// # Safety
    /// `expression` is a compiled test of one value of type `typid`, in a context that outlives the value.
    pub(crate) const unsafe fn new(expression: *mut c_void, typid: u32, cells: c_int) -> Self {
        Self { expression, typid, cells }
    }
    pub(crate) fn passes(&self, h: &Groups<'_>, group: usize) -> Result<bool, SiftError> {
        let isnull = h.is_null(group);
        if h.grain != 0 && !isnull {
            return Err(SiftError::invariant(
                "a calendar test is made on a cell by its verdict, not as a group of values",
            ));
        }
        cal_test_at(self, if isnull { 0 } else { h.key[group] }, isnull)
    }
    pub(crate) fn cell(&self, h: &Groups<'_>, group: usize) -> Result<c_int, SiftError> {
        if !sift_rs_eng_grain_in(self.cells, h.grain) {
            return Ok(SF1V_SOME);
        }
        Ok(if cal_test_at(self, cal_group_value(self.typid, h, group), false)? { SF1V_ALL } else { SF1V_NONE })
    }
}
/// The order of two texts in a collation.
pub(crate) fn compare_texts(a: &[u8], b: &[u8], collation: u32) -> Result<c_int, SiftError> {
    let (left, right) = (a.as_ptr().cast_mut(), b.as_ptr().cast_mut());
    let (left_len, right_len) = (a.len() as c_int, b.len() as c_int);
    let mut r = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 6, p0: left, p1: right, i32s_2: left_len, i32s_3: right_len, u32s_0: collation);
    unsafe { r.try_call() }?;
    Ok(r.i32s_2)
}
fn calendar_input(data: *mut u8, valid: *mut u64, len: u16) -> SiftVecC {
    SiftVecC {
        data,
        valid,
        len,
        sel: ptr::null_mut(),
        all_valid: false,
        dense: true,
        r#type: SVEC_I64 as c_int,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    }
}

sift_pg_base::from_zeros!(SiftAggPgItemC);
