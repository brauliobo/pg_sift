//! GPU predicate/expression AST compiler (`GpuQueryBox`), split from `gpu_scan_api.rs`.

use crate::shared::pg_host::VexprHostOp;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SCMP_EQ, SCMP_NE, SVEC_BOOL, SVEC_I64};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_gpu::vk_types::{SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS};

use crate::gpu::scan_api::{
    CSiftGpuDictCmp, CSiftGpuDictQual, CSiftGpuQueryFull, SIFT_GPU_DICT_CMPS, SIFT_GPU_ZONE_TESTS,
    pg_alloc_cx,
};
use crate::host::{sift_agg_input_add_var, sift_vexpr_const_set};
use crate::host::{
    sift_rs_gpu_cmp_op, sift_rs_gpu_compare_type, sift_rs_gpu_in_list_ok, sift_rs_gpu_is_text,
    sift_rs_gpu_slot_of_leaf, sift_rs_gpu_vec_type, sift_rs_gpu_zone_domain,
};
use crate::shared::col_f2_gpu_plan::{CSiftGpuIn, CSiftGpuZoneCmp};
use crate::shared::externs::vector_leaf;
use crate::shared::pg_host::CTgvIo;
use crate::shared::plan_expr_lower::CSiftAggInput;
use crate::vexpr::compile::sift_vexpr_compile;
use crate::vexpr::types::{CSiftVexprNode, CSiftVexprProg};

use crate::consts::SVX_AND;
use crate::consts::SVX_CAST;
use crate::consts::SVX_CMP;
use crate::consts::SVX_COL;
use crate::consts::SVX_CONST;
use crate::consts::SVX_IS_NOT_NULL;
use crate::consts::SVX_IS_NULL;

#[repr(C)]
#[derive(Debug)]
pub struct GpuQueryBox {
    pub q: CSiftGpuQueryFull,
    pub in_arr: [CSiftGpuIn; SIFT_VK_MAXCOLS],
    pub in_attno: [c_int; SIFT_VK_MAXCOLS],
    pub r#where: CSiftVexprProg,
    pub sort: CSiftVexprProg,
    pub filter: [CSiftVexprProg; SIFT_VK_MAXAGGS],
    pub key: [CSiftVexprProg; SIFT_VK_MAXKEYS],
    pub dict: CSiftGpuDictQual,
    pub zones: bool,
    pub cx: *mut HostMemCtx,
    pub index: *mut HostRel,
    pub tin: *mut CSiftAggInput,
}

// ---- Query Compilation (`src/agg/gpu.c`) ----

impl GpuQueryBox {
    pub unsafe fn slot_of_attno(&mut self, attno: c_int) -> c_int {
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

    pub unsafe fn node_new(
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

    pub unsafe fn node_const(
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

    pub unsafe fn node_column(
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
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let opf = if !self.index.is_null() {
                let mut io = CTgvIo::default()
                    .ptrs((self.index,))
                    .integers(&[i64::from(attno)]);
                let st =
                    crate::shared::externs::sift_gpu_pg_family(io.p[0], io.i[0], &raw mut io.u[0]);
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                let [operator_id, ..] = io.u;
                operator_id as u32
            } else {
                *self.q.sch.att_opfamily.add(attno as usize)
            };
            let mut cio = CTgvIo::default().unsigned(&[u64::from(opno), u64::from(opf)]);
            let st = crate::shared::externs::sift_gpu_pg_strategy(
                cio.u[0],
                cio.u[1],
                &raw mut cio.i[0],
                &raw mut cio.i[1],
                eb,
            );
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let [strategy_value, comparison, ..] = cio.i;
            Ok(sift_rs_gpu_cmp_op(
                strategy_value as c_int,
                comparison as c_int,
            ))
        }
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
    ) -> Result<Option<(c_int, CTgvIo)>, SiftStatus> {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let mut vc = CTgvIo::default().integers(&[kind]).ptrs((node.cast_mut(),));
            let st = crate::shared::externs::sift_gpu_pg_predicate(
                vc.p[0],
                &raw mut vc.b[0],
                &raw mut vc.p[1],
                &raw mut vc.i[1],
                &raw mut vc.u[4],
                &raw mut vc.b[1],
                &raw mut vc.u[0],
                &raw mut vc.u[1],
                &raw mut vc.u[2],
                &raw mut vc.u[3],
            );
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let [matched, valid_constant, ..] = vc.b;
            if !matched || (kind == 1 && !valid_constant) {
                return Ok(None);
            }
            let attno = {
                let [_, attribute, ..] = vc.i;
                let [_, variable, ..] = vc.p;
                self.qual_attno(variable, attribute as i16)
            };
            if attno <= 0 {
                return Ok(None);
            }
            Ok(Some((attno, vc)))
        }
    }

    unsafe fn compile_compare(
        &mut self,
        op_node: *const c_void,
        eb: *mut SiftErrBuf,
    ) -> Result<*const CSiftVexprNode, SiftStatus> {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let Some((attno, vc)) = self.inspect_var_const(0, op_node)? else {
                return Ok(ptr::null());
            };
            let [
                operator_id,
                collation_id,
                variable_type,
                constant_type,
                constant_value,
                ..,
            ] = vc.u;
            let opno = operator_id as u32;
            let collid = collation_id as u32;
            let vartype = variable_type as u32;
            let consttype = constant_type as u32;
            let constval = constant_value;
            let cmp = self.cmp_op_of(opno, attno, eb)?;
            if sift_rs_gpu_is_text(vartype) {
                if (cmp != SCMP_EQ && cmp != SCMP_NE)
                    || !self.zones
                    || !sift_rs_gpu_is_text(consttype)
                    || self.dict.n as usize == SIFT_GPU_DICT_CMPS
                {
                    return Ok(ptr::null());
                }
                let mut ci = CTgvIo::default().unsigned(&[u64::from(collid)]);
                let cs = vector_leaf(VexprHostOp::CollInfo as u32, &mut ci, eb);
                if cs != SiftStatus::Ok {
                    return Err(cs);
                }
                let [_, collation_ok, ..] = ci.b;
                if !collation_ok {
                    return Ok(ptr::null());
                }
                let col = self.node_column(attno, vartype, SVEC_I64, eb)?;
                if col.is_null() {
                    return Ok(ptr::null());
                }
                let mut tp = CTgvIo::default().unsigned(&[constval]);
                let ts = vector_leaf(VexprHostOp::TextParts as u32, &mut tp, eb);
                if ts != SiftStatus::Ok {
                    return Err(ts);
                }
                let [_, text_len, ..] = tp.u;
                let slen = text_len as u32;
                let dst = pg_alloc_cx(self.cx, slen as usize, false, eb)?.cast::<u8>();
                if slen > 0 {
                    {
                        let [text_bytes, ..] = tp.p;
                        ptr::copy_nonoverlapping(text_bytes.cast::<u8>(), dst, slen as usize)
                    };
                }
                let code_node = self.node_const(INT8OID, SVEC_I64, 0, eb)?;
                let idx = self.dict.n as usize;
                self.dict.cmp[idx] = CSiftGpuDictCmp {
                    slot: self.slot_of_attno(attno),
                    ne: cmp == SCMP_NE,
                    str_ptr: dst.cast::<c_char>().cast_const(),
                    len: slen,
                    code: code_node,
                };
                self.dict.n += 1;
                let n = self.node_new(SVX_CMP, SVEC_BOOL, col, code_node.cast_const(), eb)?;
                (*n).aux = cmp;
                return Ok(n.cast_const());
            }
            let mut vtype = 0u32;
            if !sift_rs_gpu_compare_type(vartype, consttype, cmp, &mut vtype) {
                return Ok(ptr::null());
            }
            let col = self.node_column(attno, vartype, vtype, eb)?;
            if col.is_null() {
                return Ok(ptr::null());
            }
            let kn = self.node_const(consttype, vtype, constval, eb)?;
            let n = self.node_new(SVX_CMP, SVEC_BOOL, col, kn.cast_const(), eb)?;
            (*n).aux = cmp;
            if self.zones
                && sift_rs_gpu_zone_domain(vartype)
                && cmp != SCMP_NE
                && (self.q.nzone as usize) < SIFT_GPU_ZONE_TESTS
            {
                let zi = self.q.nzone as usize;
                self.q.zone[zi] = CSiftGpuZoneCmp {
                    col: self.slot_of_attno(attno),
                    op: cmp,
                    val: Self::element_value(consttype, constval),
                };
                self.q.nzone += 1;
            }
            Ok(n.cast_const())
        }
    }

    unsafe fn add_in_list(
        &mut self,
        sa_node: *const c_void,
        eb: *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let Some((attno, vc)) = self.inspect_var_const(1, sa_node)? else {
                return Ok(false);
            };
            if {
                let [operator_id, ..] = vc.u;
                self.cmp_op_of(operator_id as u32, attno, eb)
            }? != SCMP_EQ
            {
                return Ok(false);
            }
            let [_, _, count, _, constant_value, ..] = vc.u;
            let mut uio = CTgvIo::default().unsigned(&[constant_value]); // constvalue
            let ust = crate::shared::externs::sift_gpu_pg_elements(
                uio.u[0],
                &raw mut uio.u[1],
                &raw mut uio.p[0],
                &raw mut uio.p[1],
                &raw mut uio.i[0],
                eb,
            );
            if ust != SiftStatus::Ok {
                return Err(ust);
            }
            let [_, variable_type, ..] = uio.u;
            let elemtype = variable_type as u32;
            let [element_type, ..] = uio.i;
            let n = element_type as usize;
            if !sift_rs_gpu_in_list_ok(count as u32, elemtype, self.q.nin) || n == 0 {
                return Ok(false);
            }
            let vals = pg_alloc_cx(self.cx, n * size_of::<i64>(), false, eb)?.cast::<i64>();
            let [elements_value, null_flags, ..] = uio.p;
            let elems = elements_value.cast::<u64>();
            let nulls = null_flags.cast::<bool>();
            for i in 0..n {
                if *nulls.add(i) {
                    return Ok(false);
                }
                let dv = *elems.add(i);
                *vals.add(i) = Self::element_value(elemtype, dv);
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
    }

    pub unsafe fn compile_conj(
        &mut self,
        quals: *const sift_abi::PgList,
        prog: *mut CSiftVexprProg,
        scan: bool,
        has: &mut bool,
        eb: *mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let mut root: *const CSiftVexprNode = ptr::null();
            self.zones = scan;
            let mut li = CTgvIo::default().ptrs((quals.cast_mut(),));
            let lst = vector_leaf(VexprHostOp::ListLen as u32, &mut li, eb);
            if lst != SiftStatus::Ok {
                return Err(lst);
            }
            let [qual_count, ..] = li.i;
            let nq = qual_count as c_int;
            for i in 0..nq {
                let mut ni = CTgvIo::default()
                    .ptrs((quals.cast_mut(),))
                    .integers(&[i64::from(i)]);
                let nst = vector_leaf(VexprHostOp::ListNth as u32, &mut ni, eb);
                if nst != SiftStatus::Ok {
                    return Err(nst);
                }
                let qual = ni.p[1];
                let mut tag = 0;
                crate::shared::externs::sift_gpu_pg_tag(qual, &mut tag);
                let n = if tag == 1 {
                    if !scan || !self.add_in_list(qual, eb)? {
                        return Ok(false);
                    }
                    continue;
                } else if tag == 2 {
                    self.compile_compare(qual, eb)?
                } else if tag == 3 {
                    let (mut valid, mut var, mut att, mut typid, mut is_null) =
                        (false, ptr::null_mut(), 0, 0, false);

                    crate::shared::externs::sift_gpu_pg_null_test(
                        qual,
                        &mut valid,
                        &mut var,
                        &mut att,
                        &mut typid,
                        &mut is_null,
                    );
                    if !valid {
                        ptr::null()
                    } else {
                        let attno = self.qual_attno(var, att as i16);
                        if attno <= 0 {
                            ptr::null()
                        } else {
                            let vt = typid as u32;
                            let col = self.node_column(attno, vt, sift_rs_gpu_vec_type(vt), eb)?;
                            if col.is_null() {
                                ptr::null()
                            } else {
                                let kind = if is_null {
                                    SVX_IS_NULL
                                } else {
                                    SVX_IS_NOT_NULL
                                };
                                self.node_new(kind, SVEC_BOOL, col, ptr::null(), eb)?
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
                    self.node_new(SVX_AND, SVEC_BOOL, root, n, eb)?.cast_const()
                };
            }
            *has = !root.is_null();
            if scan {
                self.dict.r#where = root;
            }
            Ok(if root.is_null() {
                scan
            } else {
                sift_vexpr_compile(root, prog)
            })
        }
    }
}
