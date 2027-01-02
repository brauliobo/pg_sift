use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::src::SiftVecC;
use crate::abi::ws::SIFT_AGG_MAX_COLS;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::engine::stored::{Groups, VectorColumn};
use crate::engine::{
    SAGG_SRC_ATTR, SCL_SCALAR, SCV_I32, SCV_I64, SF1V_ALL, SF1V_NONE, SF1V_SOME, SVD_PG_EXPR, SVEC_I64,
    sift_agg_key_bin, sift_rs_eng_grain_in,
};
use crate::execution_kernels::agg_abi::CSiftAggSpec;
use crate::store_run::sift_f1_att_leaf;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::handles::SiftAggPgExpr;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::pg::McxtRef;

use sift_pg_base::pg_leaf;
/// C-ABI mirror of `SiftSrcFoldArgs` (`src/col/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcFoldArgsC {
    pub spec: NonNull<CSiftAggSpec>,
    pub group: Option<NonNull<sift_abi::handles::SiftAggGroup>>,
    pub stats: Option<NonNull<crate::execution_kernels::agg_abi::CSiftAggScanStats>>,
    pub star: Option<NonNull<sift_abi::handles::SiftAggStarRun>>,
    pub rows: Option<NonNull<sift_abi::handles::SiftAggRows>>,
    pub gate: Option<NonNull<c_void>>,
    pub emit: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *const *mut c_void, *const *mut c_void)>,
    pub emit_arg: Option<NonNull<c_void>>,
    pub host: NonNull<sift_abi::HostRel>,
    pub is_table: bool,
    pub quals: Option<NonNull<sift_abi::PgList>>,
    pub estate: Option<NonNull<sift_abi::PgExecutorState>>,
}
/// Checked borrowed view of a live `SiftSrcFoldArgsC`.
#[derive(Copy, Clone, Debug)]
pub(crate) struct FoldArgs<'a>(&'a SiftSrcFoldArgsC);
impl<'a> FoldArgs<'a> {
    /// # Safety
    /// All non-null pointers inside `raw` must be valid for `'a`.
    #[inline]
    pub(crate) const unsafe fn from_raw(raw: &'a SiftSrcFoldArgsC) -> Self {
        Self(raw)
    }
    #[inline]
    pub(crate) const fn raw(self) -> &'a SiftSrcFoldArgsC {
        self.0
    }
    #[inline]
    pub(crate) fn spec(self) -> &'a CSiftAggSpec {
        unsafe { self.0.spec.as_ref() }
    }
    #[inline]
    pub(crate) fn host(self) -> &'a sift_abi::HostRel {
        unsafe { self.0.host.as_ref() }
    }
    #[inline]
    pub(crate) const fn is_table(self) -> bool {
        self.0.is_table
    }
    #[inline]
    pub(crate) fn group(self) -> Option<&'a sift_abi::handles::SiftAggGroup> {
        self.0.group.map(|p| unsafe { p.as_ref() })
    }
    #[inline]
    pub(crate) fn quals(self) -> sift_pg_base::pg::borrow::PgListRef<'a, sift_pg_sys::pg::Node> {
        unsafe {
            sift_pg_base::pg::borrow::PgListRef::from_raw(self.0.quals.map_or(ptr::null_mut(), NonNull::as_ptr).cast())
        }
    }
}
#[repr(C)]
#[derive(Debug)]
struct SiftVxOutC {
    vec: SiftVecC,
    data: Option<NonNull<u8>>,
    valid: [u64; SIFT_VEC_WORDS],
    nan: [u64; SIFT_VEC_WORDS],
}
#[repr(C)]
pub(super) struct SiftAggPgItemC {
    pub expr: Option<NonNull<sift_pg_base::sys::pg::Expr>>,
    pub restype: u32,
    pub nin: c_int,
    pub col: [CSiftAggCol; SIFT_AGG_MAX_COLS],
}
/// A calendar expression that a scan tests on stored days, months or years.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CalendarTest {
    expression: NonNull<SiftAggPgExpr>,
    typid: u32,
    cells: c_int,
}
/// A calendar expression that a query groups by, with the values of a batch that it is made of.
#[derive(Debug)]
pub(crate) struct CalendarKey {
    x: Option<NonNull<SiftAggPgExpr>>,
    bin: [u64; 8],
    typid: u32,
    cells: c_int,
    input: Box<[i64]>,
    valid: [u64; SIFT_VEC_WORDS],
    out: Box<SiftVxOutC>,
}
#[inline]
pub(crate) fn leaf_plain(lr: &SiftSrcLeafC) -> bool {
    lr.kind == SCL_SCALAR && lr.parent < 0 && lr.path.is_null() && !lr.wide && !lr.lossy && !lr.scope
}
#[inline]
pub(crate) fn leaf_int(lr: &SiftSrcLeafC) -> bool {
    leaf_plain(lr)
        && (lr.vtype == SCV_I32 || lr.vtype == SCV_I64)
        && matches!(lr.typid, BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
#[inline]
fn cal_group_value(typid: u32, h: &Groups<'_>, group: usize) -> i64 {
    let k = h.key[group];
    if h.grain == 0 || typid == DATEOID { k } else { k.wrapping_mul(USECS_PER_DAY) }
}
impl CalendarKey {
    pub(crate) fn open(
        cx: McxtRef<'_>,
        spec: &CSiftAggSpec,
        lay: &SiftSrcLayoutC,
    ) -> Result<Option<(Self, c_int)>, SiftError> {
        unsafe {
            let spec_p = ptr::from_ref(spec);
            let key = &spec.keys[0];
            let bin = sift_agg_key_bin(spec, 0);
            let d_idx = key.derive;
            let d = (d_idx > 0).then(|| &spec.derive[(d_idx - 1) as usize]);
            if key.src != SAGG_SRC_ATTR || key.jleaf > 0 {
                return Ok(None);
            }
            let cells;
            let mut x = None;
            let l = if let Some(br) = bin {
                cells = sift_f1_col::engine_logic::cal_bin_cells(br.status as c_int, br.stride_us, br.origin);
                if d.is_none() { sift_f1_att_leaf(lay, key.attno) } else { None }
            } else {
                let Some(d) = d.filter(|dr| dr.kind == SVD_PG_EXPR) else { return Ok(None) };
                let d = ptr::from_ref(d).cast_mut();
                let mut it: SiftAggPgItemC = sift_pg_base::zero::FromZeros::new_zeroed();
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 0, p0: spec_p.cast_mut(), p1: d, p2: ptr::from_mut(&mut it)).try_run()?;
                let lp = if it.nin == 1 && it.col[0].src == SAGG_SRC_ATTR {
                    sift_f1_att_leaf(lay, it.col[0].attno)
                } else {
                    None
                };
                if lp.is_none() {
                    return Ok(None);
                }
                let mut rg = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 1, p0: it.expr.map_or(ptr::null_mut(),NonNull::as_ptr));
                rg.try_call()?;
                cells = rg.i32s_3;
                if cells == 0 {
                    return Ok(None);
                }
                let rx = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 2, p0: cx.as_ptr(), p1: spec_p.cast_mut(), p2: d, p3: ptr::from_mut(&mut it), u32s_0: it.col[0].typid, i32s_3: it.col[0].scale).try_run()?;
                x = NonNull::new(rx.p4.cast());
                lp
            };
            let Some(lr) = l.filter(|l| leaf_int(l) && cells != 0) else { return Ok(None) };
            let _in_cx = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
            let mut bin_data = [0u64; 8];
            if let Some(bin) = bin {
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 7, p0: ptr::from_ref(bin).cast_mut(), p1: bin_data.as_mut_ptr(), b0: true).try_run()?;
            }
            let mut out = Box::new(SiftVxOutC {
                vec: SiftVecC::default(),
                data: None,
                valid: [0; SIFT_VEC_WORDS],
                nan: [0; SIFT_VEC_WORDS],
            });
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 7, p0: ptr::from_mut(&mut *out), p1: cx.as_ptr())
                .try_run()?;
            let input = vec![0; SIFT_VEC_LEN + 64 / size_of::<i64>()].into_boxed_slice();
            Ok(Some((Self { x, bin: bin_data, typid: lr.typid, cells, input, valid: [0; SIFT_VEC_WORDS], out }, lr.id)))
        }
    }
    pub(crate) fn fits(&self, h: &Groups<'_>) -> bool {
        h.grain == 0 || sift_rs_eng_grain_in(self.cells, h.grain)
    }
    pub(crate) fn put(&mut self, h: &Groups<'_>, group: usize, row: usize) {
        if h.is_null(group) {
            return;
        }
        self.valid[row >> 6] |= 1u64 << (row & 63);
        self.input[row] = cal_group_value(self.typid, h, group);
    }
    /// The keys of the first `n` rows; the next batch starts empty.
    pub(crate) fn column(&mut self, n: usize) -> Result<VectorColumn<'_>, SiftError> {
        let mut bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
        bs.n_raw = n as u16;
        bs.n_active = n as u16;
        bs.all_active = true;
        bs.mask = crate::engine::misc_orch::first_rows(n);
        let in_v = calendar_input(&self.input, &self.valid, n as u16);
        let inp: [*const SiftVecC; 1] = [&in_v];
        if let Some(x) = self.x {
            unsafe {
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 6, p0: x.as_ptr(), p1: inp.as_ptr().cast_mut(), p2: ptr::from_ref(&bs).cast_mut(), p3: ptr::from_mut(&mut *self.out), b0: true).try_run()?
            };
        } else {
            let data = self.out.data.ok_or_else(|| SiftError::invariant("missing calendar bin output"))?.as_ptr();
            unsafe {
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 7, p0: self.bin.as_mut_ptr(), p1: ptr::from_ref(&bs).cast_mut(), p2: ptr::from_ref(&in_v).cast_mut(), p3: data, b1: true).try_run()?
            };
            self.out.valid = self.valid;
            self.out.vec = SiftVecC {
                data,
                valid: self.out.valid.as_mut_ptr(),
                len: bs.n_raw,
                dense: true,
                r#type: SVEC_I64 as c_int,
                ..SiftVecC::default()
            };
        }
        self.valid = [0; SIFT_VEC_WORDS];
        Ok(unsafe { VectorColumn::new(self.out.vec) })
    }
}
fn cal_test_at(t: &CalendarTest, v: i64, isnull: bool) -> Result<bool, SiftError> {
    unsafe {
        let mut bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
        bs.mask[0] = 1;
        bs.n_raw = 1;
        bs.n_active = 1;
        bs.all_active = true;
        let valid = u64::from(!isnull);
        let in_v = calendar_input(core::slice::from_ref(&v), core::slice::from_ref(&valid), 1);
        let inp: [*const SiftVecC; 1] = [&in_v];
        pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 6, p0: t.expression.as_ptr(), p1: inp.as_ptr().cast_mut(), p2: ptr::from_ref(&bs).cast_mut(), b0: false).try_run()?;
        let rb = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 8, p0: t.expression.as_ptr()).try_run()?;
        Ok(rb.b0)
    }
}
impl CalendarTest {
    /// # Safety
    /// `expression` is a compiled test of one value of type `typid`, in a context that outlives the value.
    pub(crate) unsafe fn new(expression: &SiftAggPgExpr, typid: u32, cells: c_int) -> Self {
        Self { expression: NonNull::from(expression), typid, cells }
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
fn calendar_input(data: &[i64], valid: &[u64], len: u16) -> SiftVecC {
    SiftVecC {
        data: data.as_ptr().cast_mut().cast(),
        valid: valid.as_ptr().cast_mut(),
        len,
        dense: true,
        r#type: SVEC_I64 as c_int,
        ..SiftVecC::default()
    }
}

sift_pg_base::from_zeros!(SiftAggPgItemC);
