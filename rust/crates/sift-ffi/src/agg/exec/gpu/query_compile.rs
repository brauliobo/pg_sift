//! GPU predicate/expression AST compiler (`GpuQueryBox`), split from `gpu_scan_api.rs`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SCMP_EQ, SCMP_NE, SVEC_BOOL, SVEC_I64};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_gpu::vk_types::{SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS};

use crate::agg::exec::gpu::scan_api::{
    CSiftGpuDictCmp, CSiftGpuDictQual, CSiftGpuQueryFull, SIFT_GPU_DICT_CMPS, SIFT_GPU_ZONE_TESTS,
    pg_alloc_cx,
};
use crate::agg::exec::vexpr::compile::sift_vexpr_compile;
use crate::agg::exec::vexpr::types::{CSiftVexprNode, CSiftVexprProg};
use crate::r3_apv_ffi::gpu_ffi::{
    sift_rs_gpu_cmp_op, sift_rs_gpu_compare_type, sift_rs_gpu_in_list_ok, sift_rs_gpu_is_text,
    sift_rs_gpu_slot_of_leaf, sift_rs_gpu_vec_type, sift_rs_gpu_zone_domain,
};
use crate::r3_apv_ffi::vexpr_plan_ffi::{
    CSiftAggInput, sift_agg_input_add_var, sift_vexpr_const_set,
};
use crate::r3_col_ffi::gpu_plan::{CSiftGpuIn, CSiftGpuZoneCmp};
use crate::tgv_host::{
    CTgvIo, GPU_OP_CMP_STRAT, GPU_OP_INDEX_OPFAMILY, GPU_OP_INLIST_UNPACK, GPU_OP_NODE_TAG_GPU,
    GPU_OP_NULLTEST_VAR, GPU_OP_VAR_CONST, VX_OP_COLL_INFO, VX_OP_LIST_LEN, VX_OP_LIST_NTH,
    VX_OP_TEXT_PARTS, sift_tgv_gpu_op, sift_tgv_vx_op,
};

use crate::agg::exec::consts::SVX_AND;
use crate::agg::exec::consts::SVX_CAST;
use crate::agg::exec::consts::SVX_CMP;
use crate::agg::exec::consts::SVX_COL;
use crate::agg::exec::consts::SVX_CONST;
use crate::agg::exec::consts::SVX_IS_NOT_NULL;
use crate::agg::exec::consts::SVX_IS_NULL;

#[repr(C)]
pub(crate) struct GpuQueryBox {
    pub(crate) q: CSiftGpuQueryFull,
    pub(crate) in_arr: [CSiftGpuIn; SIFT_VK_MAXCOLS],
    pub(crate) in_attno: [c_int; SIFT_VK_MAXCOLS],
    pub(crate) r#where: CSiftVexprProg,
    pub(crate) sort: CSiftVexprProg,
    pub(crate) filter: [CSiftVexprProg; SIFT_VK_MAXAGGS],
    pub(crate) key: [CSiftVexprProg; SIFT_VK_MAXKEYS],
    pub(crate) dict: CSiftGpuDictQual,
    pub(crate) zones: bool,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) index: *mut c_void,
    pub(crate) tin: *mut CSiftAggInput,
}

// ---- Query Compilation (`src/agg/gpu.c`) ----

impl GpuQueryBox {
    pub(crate) unsafe fn slot_of_attno(&mut self, attno: c_int) -> c_int {
        // SAFETY: `attno` indexes `self.q.sch.att_first`.
        let leaf = unsafe { *self.q.sch.att_first.add(attno as usize) };
        unsafe {
            sift_rs_gpu_slot_of_leaf(
                self.q.leaf.as_mut_ptr(),
                &mut self.q.ncols,
                SIFT_VK_MAXCOLS as c_int,
                leaf,
            )
        }
    }

    pub(crate) unsafe fn node_new(
        &self,
        kind: u32,
        ty: u32,
        a: *const CSiftVexprNode,
        b: *const CSiftVexprNode,
        eb: *mut SiftErrBuf,
    ) -> Result<*mut CSiftVexprNode, SiftStatus> {
        let n = unsafe { pg_alloc_cx(self.cx, size_of::<CSiftVexprNode>(), true, eb) }?
            .cast::<CSiftVexprNode>();
        // SAFETY: `n` was freshly allocated.
        unsafe {
            (*n).kind = kind;
            (*n).r#type = ty;
            if !a.is_null() {
                (*n).args[(*n).nargs as usize] = a;
                (*n).nargs += 1;
            }
            if !b.is_null() {
                (*n).args[(*n).nargs as usize] = b;
                (*n).nargs += 1;
            }
        }
        Ok(n)
    }

    pub(crate) unsafe fn node_const(
        &self,
        typid: u32,
        ty: u32,
        d: u64,
        eb: *mut SiftErrBuf,
    ) -> Result<*mut CSiftVexprNode, SiftStatus> {
        let n = unsafe { self.node_new(SVX_CONST, ty, ptr::null(), ptr::null(), eb) }?;
        // SAFETY: sets constant value in `n`.
        unsafe { sift_vexpr_const_set(n, typid, d) };
        Ok(n)
    }

    pub(crate) unsafe fn node_column(
        &mut self,
        attno: c_int,
        typid: u32,
        as_ty: u32,
        eb: *mut SiftErrBuf,
    ) -> Result<*const CSiftVexprNode, SiftStatus> {
        let slot = unsafe { self.slot_of_attno(attno) };
        if slot < 0 {
            return Ok(ptr::null());
        }
        let vt = sift_rs_gpu_vec_type(typid);
        let c = unsafe { self.node_new(SVX_COL, vt, ptr::null(), ptr::null(), eb) }?;
        // SAFETY: `c` is freshly allocated.
        unsafe { (*c).aux = slot };
        if vt == as_ty {
            Ok(c.cast_const())
        } else {
            Ok(
                unsafe { self.node_new(SVX_CAST, as_ty, c.cast_const(), ptr::null(), eb) }?
                    .cast_const(),
            )
        }
    }

    unsafe fn cmp_op_of(
        &self,
        opno: u32,
        attno: c_int,
        eb: *mut SiftErrBuf,
    ) -> Result<c_int, SiftStatus> {
        let opf = if !self.index.is_null() {
            let mut io = CTgvIo::default();
            io.p[0] = self.index;
            io.i[0] = i64::from(attno);
            // SAFETY: reads `index->rd_opfamily[attno - 1]`.
            let st = unsafe { sift_tgv_gpu_op(GPU_OP_INDEX_OPFAMILY, &mut io, eb) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            io.u[0] as u32
        } else {
            // SAFETY: `attno` indexes `att_opfamily`.
            unsafe { *self.q.sch.att_opfamily.add(attno as usize) }
        };
        let mut cio = CTgvIo::default();
        cio.u[0] = u64::from(opno);
        cio.u[1] = u64::from(opf);
        // SAFETY: queries `get_op_opfamily_strategy(opno, opf)` and negator strategy.
        let st = unsafe { sift_tgv_gpu_op(GPU_OP_CMP_STRAT, &mut cio, eb) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        Ok(sift_rs_gpu_cmp_op(cio.i[0] as c_int, cio.i[1] as c_int))
    }

    #[inline]
    fn element_value(elemtype: u32, d: u64) -> i64 {
        if elemtype == INT2OID {
            i64::from(d as i16)
        } else if elemtype == INT4OID || elemtype == DATEOID {
            i64::from(d as i32)
        } else {
            d as i64
        }
    }

    unsafe fn qual_attno(&mut self, var_node: *const c_void, varattno: i16) -> c_int {
        if self.tin.is_null() {
            return c_int::from(varattno);
        }
        // SAFETY: adds variable to `self.tin`.
        let slot = unsafe { sift_agg_input_add_var(self.tin, var_node) };
        if slot < 0 {
            0
        } else {
            // SAFETY: `slot` is valid in `self.tin`.
            unsafe { c_int::from((*self.tin).col[slot as usize].attno) }
        }
    }

    unsafe fn inspect_var_const(
        &mut self,
        kind: i64,
        node: *const c_void,
        eb: *mut SiftErrBuf,
    ) -> Result<Option<(c_int, CTgvIo)>, SiftStatus> {
        let mut vc = CTgvIo::default();
        vc.i[0] = kind;
        vc.p[0] = node.cast_mut();
        // SAFETY: inspects OpExpr/ScalarArrayOpExpr(Var, non-null Const).
        let st = unsafe { sift_tgv_gpu_op(GPU_OP_VAR_CONST, &mut vc, eb) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !vc.b[0] || (kind == 1 && !vc.b[1]) {
            return Ok(None);
        }
        let attno = unsafe { self.qual_attno(vc.p[1], vc.i[1] as i16) };
        if attno <= 0 {
            return Ok(None);
        }
        Ok(Some((attno, vc)))
    }

    unsafe fn compile_compare(
        &mut self,
        op_node: *const c_void,
        eb: *mut SiftErrBuf,
    ) -> Result<*const CSiftVexprNode, SiftStatus> {
        let Some((attno, vc)) = unsafe { self.inspect_var_const(0, op_node, eb) }? else {
            return Ok(ptr::null());
        };
        let opno = vc.u[0] as u32;
        let collid = vc.u[1] as u32;
        let vartype = vc.u[2] as u32;
        let consttype = vc.u[3] as u32;
        let constval = vc.u[4];
        let cmp = unsafe { self.cmp_op_of(opno, attno, eb) }?;
        if sift_rs_gpu_is_text(vartype) {
            if (cmp != SCMP_EQ && cmp != SCMP_NE)
                || !self.zones
                || !sift_rs_gpu_is_text(consttype)
                || self.dict.n as usize == SIFT_GPU_DICT_CMPS
            {
                return Ok(ptr::null());
            }
            let mut ci = CTgvIo::default();
            ci.u[0] = u64::from(collid);
            // SAFETY: checks `get_collation_isdeterministic(collid)`.
            let cs = unsafe { sift_tgv_vx_op(VX_OP_COLL_INFO, &mut ci, eb) };
            if cs != SiftStatus::Ok {
                return Err(cs);
            }
            if !ci.b[1] {
                return Ok(ptr::null());
            }
            let col = unsafe { self.node_column(attno, vartype, SVEC_I64, eb) }?;
            if col.is_null() {
                return Ok(ptr::null());
            }
            let mut tp = CTgvIo::default();
            tp.u[0] = constval;
            // SAFETY: detoasts text constant.
            let ts = unsafe { sift_tgv_vx_op(VX_OP_TEXT_PARTS, &mut tp, eb) };
            if ts != SiftStatus::Ok {
                return Err(ts);
            }
            let slen = tp.u[1] as u32;
            let dst = unsafe { pg_alloc_cx(self.cx, slen as usize, false, eb) }?.cast::<u8>();
            if slen > 0 {
                // SAFETY: copies text bytes into `self.cx`.
                unsafe { ptr::copy_nonoverlapping(tp.p[0].cast::<u8>(), dst, slen as usize) };
            }
            let code_node = unsafe { self.node_const(INT8OID, SVEC_I64, 0, eb) }?;
            let idx = self.dict.n as usize;
            self.dict.cmp[idx] = CSiftGpuDictCmp {
                slot: unsafe { self.slot_of_attno(attno) },
                ne: cmp == SCMP_NE,
                str_ptr: dst.cast::<c_char>().cast_const(),
                len: slen,
                code: code_node,
            };
            self.dict.n += 1;
            let n = unsafe { self.node_new(SVX_CMP, SVEC_BOOL, col, code_node.cast_const(), eb) }?;
            // SAFETY: `n` is freshly allocated.
            unsafe { (*n).aux = cmp };
            return Ok(n.cast_const());
        }
        let mut vtype = 0u32;
        if !unsafe { sift_rs_gpu_compare_type(vartype, consttype, cmp, &mut vtype) } {
            return Ok(ptr::null());
        }
        let col = unsafe { self.node_column(attno, vartype, vtype, eb) }?;
        if col.is_null() {
            return Ok(ptr::null());
        }
        let kn = unsafe { self.node_const(consttype, vtype, constval, eb) }?;
        let n = unsafe { self.node_new(SVX_CMP, SVEC_BOOL, col, kn.cast_const(), eb) }?;
        // SAFETY: `n` is freshly allocated.
        unsafe { (*n).aux = cmp };
        if self.zones
            && sift_rs_gpu_zone_domain(vartype)
            && cmp != SCMP_NE
            && (self.q.nzone as usize) < SIFT_GPU_ZONE_TESTS
        {
            let zi = self.q.nzone as usize;
            self.q.zone[zi] = CSiftGpuZoneCmp {
                col: unsafe { self.slot_of_attno(attno) },
                op: cmp,
                val: Self::element_value(consttype, constval),
            };
            self.q.nzone += 1;
        }
        Ok(n.cast_const())
    }

    unsafe fn add_in_list(
        &mut self,
        sa_node: *const c_void,
        eb: *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        let Some((attno, vc)) = unsafe { self.inspect_var_const(1, sa_node, eb) }? else {
            return Ok(false);
        };
        if unsafe { self.cmp_op_of(vc.u[0] as u32, attno, eb) }? != SCMP_EQ {
            return Ok(false);
        }
        let mut uio = CTgvIo::default();
        uio.u[0] = vc.u[4]; // constvalue
        // SAFETY: unpacks array elements.
        let ust = unsafe { sift_tgv_gpu_op(GPU_OP_INLIST_UNPACK, &mut uio, eb) };
        if ust != SiftStatus::Ok {
            return Err(ust);
        }
        let elemtype = uio.u[1] as u32;
        let n = uio.i[0] as usize;
        if !sift_rs_gpu_in_list_ok(vc.u[2] as u32, elemtype, self.q.nin) || n == 0 {
            return Ok(false);
        }
        let vals = unsafe { pg_alloc_cx(self.cx, n * size_of::<i64>(), false, eb) }?.cast::<i64>();
        let elems = uio.p[0].cast::<u64>();
        let nulls = uio.p[1].cast::<bool>();
        for i in 0..n {
            // SAFETY: `elems` and `nulls` cover `n` elements.
            if unsafe { *nulls.add(i) } {
                return Ok(false);
            }
            let dv = unsafe { *elems.add(i) };
            // SAFETY: `vals` covers `n` writable `i64`s.
            unsafe { *vals.add(i) = Self::element_value(elemtype, dv) };
        }
        let idx = self.q.nin as usize;
        self.in_attno[idx] = attno;
        self.in_arr[idx] = CSiftGpuIn {
            col: 0,
            negate: false,
            n: n as u32,
            vals: vals.cast_const(),
        };
        self.q.nin += 1;
        Ok(true)
    }

    pub(crate) unsafe fn compile_conj(
        &mut self,
        quals: *const c_void,
        prog: *mut CSiftVexprProg,
        scan: bool,
        has: &mut bool,
        eb: *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        let mut root: *const CSiftVexprNode = ptr::null();
        self.zones = scan;
        let mut li = CTgvIo::default();
        li.p[0] = quals.cast_mut();
        // SAFETY: queries `list_length(quals)`.
        let lst = unsafe { sift_tgv_vx_op(VX_OP_LIST_LEN, &mut li, eb) };
        if lst != SiftStatus::Ok {
            return Err(lst);
        }
        let nq = li.i[0] as c_int;
        for i in 0..nq {
            let mut ni = CTgvIo::default();
            ni.p[0] = quals.cast_mut();
            ni.i[0] = i64::from(i);
            // SAFETY: fetches `list_nth(quals, i)`.
            let nst = unsafe { sift_tgv_vx_op(VX_OP_LIST_NTH, &mut ni, eb) };
            if nst != SiftStatus::Ok {
                return Err(nst);
            }
            let qual = ni.p[1];
            let mut ti = CTgvIo::default();
            ti.p[0] = qual;
            // SAFETY: classifies node tag (1=ScalarArrayOpExpr, 2=OpExpr, 3=NullTest).
            let tst = unsafe { sift_tgv_gpu_op(GPU_OP_NODE_TAG_GPU, &mut ti, eb) };
            if tst != SiftStatus::Ok {
                return Err(tst);
            }
            let n = if ti.i[0] == 1 {
                if !scan || !unsafe { self.add_in_list(qual, eb) }? {
                    return Ok(false);
                }
                continue;
            } else if ti.i[0] == 2 {
                unsafe { self.compile_compare(qual, eb) }?
            } else if ti.i[0] == 3 {
                let mut nti = CTgvIo::default();
                nti.p[0] = qual;
                // SAFETY: inspects NullTest(Var).
                let nt_st = unsafe { sift_tgv_gpu_op(GPU_OP_NULLTEST_VAR, &mut nti, eb) };
                if nt_st != SiftStatus::Ok {
                    return Err(nt_st);
                }
                if !nti.b[0] {
                    ptr::null()
                } else {
                    let attno = unsafe { self.qual_attno(nti.p[1], nti.i[0] as i16) };
                    if attno <= 0 {
                        ptr::null()
                    } else {
                        let vt = nti.u[0] as u32;
                        let col =
                            unsafe { self.node_column(attno, vt, sift_rs_gpu_vec_type(vt), eb) }?;
                        if col.is_null() {
                            ptr::null()
                        } else {
                            let kind = if nti.b[1] {
                                SVX_IS_NULL
                            } else {
                                SVX_IS_NOT_NULL
                            };
                            unsafe { self.node_new(kind, SVEC_BOOL, col, ptr::null(), eb) }?
                                .cast_const()
                        }
                    }
                }
            } else {
                ptr::null()
            };
            if n.is_null() {
                return Ok(false);
            }
            root = if root.is_null() {
                n
            } else {
                unsafe { self.node_new(SVX_AND, SVEC_BOOL, root, n, eb) }?.cast_const()
            };
        }
        *has = !root.is_null();
        if scan {
            self.dict.r#where = root;
        }
        Ok(if root.is_null() {
            scan
        } else {
            // SAFETY: compiles AST into `prog` directly in Rust.
            unsafe { sift_vexpr_compile(root, prog) }
        })
    }
}
