use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_abi::PgNode;
use sift_abi::pg::{INT4OID, INT8OID};
use sift_agg_group::osa::tdigest::TDigest;
use sift_col_am::gen_sort::{GenSortHost, GenSortState, PctF8Rec, assign_vcols};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::pct::{
    sift_agg_pct_disc_pos, sift_agg_pct_interpolate, sift_agg_pct_positions,
};
use sift_pg_agg_exec::gen_agg::gen_cmp_pct_f8;
use sift_pg_agg_exec::s1_gen::{
    CAggAcc, CAggGen, CAggGenAggHead, gen_advance, gen_final, gen_keep_result,
};
use sift_pg_agg_plan::plan::s1::ast;
use sift_pg_agg_plan::plan::s1::exec;
use sift_pg_agg_plan::plan::s1::exec::executor;
use sift_pg_base::abi::consts;
use sift_pg_base::guard;
use sift_pg_core::sys::crt::host_cb as native_ast;
const INT4_LESS_OPERATOR: u32 = 97;
const SIFT_CUT_RANK_INT: i32 = consts::SIFT_CUT_RANK as i32;
const SIFT_CUT_DENSE: i32 = 3;
pub(crate) struct RustGenSort {
    ga: u64,
    weighted: bool,
    pct_desc: Box<bool>,
    raw_f8: bool,
    base: c_int,
    nargs: usize,
    ntrans: usize,
    rbyval: bool,
    rlen: i16,
    arg0_k: u64,
    mem_bytes: u64,
    raw_file: *mut u8,
    ts: *mut u8,
    put: *mut u8,
    get: *mut u8,
    vcol: Vec<c_int>,
    dcol: Vec<c_int>,
    dcoll: Vec<u32>,
    deq: Vec<*mut u8>,
    dlen: Vec<i16>,
    dbyval: Vec<bool>,
    prevnull: Vec<bool>,
    prev: Vec<u64>,
    cx: *mut u8,
    pcx: *mut u8,
    tcx: *mut u8,
    own: *mut u8,
    state: GenSortState,
    tds: Vec<Option<TDigest>>,
}
struct SortRunHost<'a> {
    ag: u64,
    s: &'a mut RustGenSort,
    each_fn: *mut u8,
    each_arg: *mut u8,
    accs: *const *mut CAggAcc,
    nsid: u32,
    args: Vec<u64>,
    nulls: Vec<bool>,
}
impl SortRunHost<'_> {
    fn acc_ptr(&self, sid: u32) -> *mut CAggAcc {
        unsafe { *self.accs.add(sid as usize) }
    }
    fn write_samples(&self, ptr: *mut u8, count: usize) -> Result<(), SiftError> {
        let bytes = (count * size_of::<PctF8Rec>()) as u64;
        let _ = executor::spill_write(self.s.raw_file.cast(), ptr.cast(), bytes)?;
        Ok(())
    }
    fn read_samples(&self, ptr: *mut u8, count: usize) -> Result<(), SiftError> {
        let bytes = (count * size_of::<PctF8Rec>()) as u64;
        let _ = executor::spill_read(self.s.raw_file.cast(), ptr.cast(), bytes)?;
        Ok(())
    }
    fn fetch_dcol(&self, i: usize) -> Result<(u64, bool), SiftError> {
        let att = (self.s.base + 1 + self.s.dcol[i]) as u64;
        let out = executor::slot_value(self.s.get.cast(), att as i64)?;
        Ok((out.0, out.1 != 0))
    }
}
impl GenSortHost for SortRunHost<'_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let _ = executor::ast_check_stack()?;
        Ok(())
    }
    fn td_ensure_init(&mut self, sid: u32, new_cap: u32) -> Result<(), SiftError> {
        let cap = new_cap as usize;
        if self.s.tds.len() < cap {
            self.s.tds.resize_with(cap, || None);
        }
        let slot = &mut self.s.tds[sid as usize];
        if slot.is_none() {
            *slot = Some(TDigest::new(100.0));
        }
        Ok(())
    }
    fn td_add(&mut self, sid: u32, val: f64) -> Result<(), SiftError> {
        if let Some(Some(td)) = self.s.tds.get_mut(sid as usize) {
            td.add(val);
        }
        Ok(())
    }
    fn td_quantile(&mut self, sid: u32, q: f64) -> Result<f64, SiftError> {
        Ok(self
            .s
            .tds
            .get_mut(sid as usize)
            .and_then(|o| o.as_mut())
            .and_then(|td| td.quantile(q))
            .unwrap_or(f64::NAN))
    }
    fn td_free_host(&mut self) -> Result<(), SiftError> {
        self.s.tds.clear();
        self.s.tds.shrink_to_fit();
        if !self.s.raw_file.is_null() {
            let _ = executor::spill_close(self.s.raw_file.cast())?;
            self.s.raw_file = core::ptr::null_mut();
        }
        Ok(())
    }
    fn raw_file_write(&mut self, recs: &[PctF8Rec]) -> Result<(), SiftError> {
        if self.s.raw_file.is_null() {
            let old = executor::switch(self.s.cx.cast());
            self.s.raw_file = executor::spill_create()?.cast();
            let _ = executor::switch(old);
        }
        self.write_samples(recs.as_ptr().cast_mut().cast::<c_void>().cast(), recs.len())
    }
    fn raw_file_rewind(&mut self) -> Result<(), SiftError> {
        if u64::from(executor::spill_seek(self.s.raw_file.cast(), 0, 0)?) != 0 {
            return Err(SiftError::prereq(
                "could not rewind percentile spill file",
                "Check the temporary file storage of the server.",
            ));
        }
        Ok(())
    }
    fn raw_file_read_chunk(&mut self, buf: &mut [PctF8Rec]) -> Result<usize, SiftError> {
        self.read_samples(buf.as_mut_ptr().cast::<c_void>().cast(), buf.len())?;
        Ok(buf.len())
    }
    fn bsort_begin_raw(&mut self) -> Result<(), SiftError> {
        let cmp = (gen_cmp_pct_f8 as *const ()).cast_mut().cast::<c_void>();
        let desc_ptr = (&*self.s.pct_desc as *const bool)
            .cast_mut()
            .cast::<c_void>();
        self.s.ts = executor::begin_raw_sort(
            self.s.cx.cast(),
            self.s.mem_bytes,
            cmp.cast(),
            desc_ptr.cast(),
        )?
        .cast();
        Ok(())
    }
    fn bsort_put_raw(&mut self, rec: PctF8Rec) -> Result<(), SiftError> {
        let _ = executor::sort_put_raw(
            self.s.ts.cast(),
            u64::from(rec.sid),
            ((&rec as *const PctF8Rec).cast_mut().cast::<c_void>()).cast(),
            size_of::<PctF8Rec>() as u64,
        )?;
        Ok(())
    }
    fn bsort_finish(&mut self) -> Result<(), SiftError> {
        let _ = executor::sort_finish(self.s.ts.cast())?;
        Ok(())
    }
    fn bsort_next_raw(&mut self) -> Result<Option<PctF8Rec>, SiftError> {
        let out = executor::sort_next_raw(self.s.ts.cast())?;
        if out.0 == 0 {
            return Ok(None);
        }
        let rec = unsafe { core::ptr::read_unaligned((out.1).cast::<PctF8Rec>()) };
        Ok(Some(rec))
    }
    fn bsort_skip(&mut self, n: i64) -> Result<(), SiftError> {
        let _ = executor::sort_skip(self.s.ts.cast(), n)?;
        Ok(())
    }
    fn acc_aux(&mut self, sid: u32) -> Result<Option<i64>, SiftError> {
        if self.accs.is_null() || sid >= self.nsid {
            return Ok(None);
        }
        let p = self.acc_ptr(sid);
        Ok(unsafe { p.as_ref() }.map(|a| a.aux))
    }
    fn pct_disc_pos(&mut self, frac: f64, n: i64) -> Result<i64, SiftError> {
        Ok(sift_agg_pct_disc_pos(frac, n))
    }
    fn pct_positions(&mut self, frac: f64, n: i64) -> Result<(i64, i64), SiftError> {
        let (mut lo, mut hi) = (0i64, 0i64);
        unsafe { sift_agg_pct_positions(frac, n, &mut lo, &mut hi) };
        Ok((lo, hi))
    }
    fn pct_interpolate(
        &mut self,
        frac: f64,
        n: i64,
        lo: i64,
        hi: i64,
        a: f64,
        b: f64,
    ) -> Result<f64, SiftError> {
        Ok(sift_agg_pct_interpolate(frac, n, lo, hi, a, b))
    }
    fn keep_f8_result(&mut self, sid: u32, val: f64) -> Result<(), SiftError> {
        let d = executor::float8(f64::from_bits(val.to_bits()))?;
        gen_keep_result(
            self.ag as usize as *mut c_void,
            self.s.ga as usize as *mut c_void,
            self.acc_ptr(sid),
            d,
            false,
        )
    }
    fn bsort_next_slot(&mut self) -> Result<Option<u32>, SiftError> {
        if executor::sort_get_slot(self.s.ts.cast(), self.s.get.cast())? == 0 {
            return Ok(None);
        }
        let sid = executor::slot_value(self.s.get.cast(), 1)?.0 as u32;
        Ok(Some(sid))
    }
    fn slot_weighted_pair(&mut self) -> Result<(i64, u64), SiftError> {
        let cnt = executor::slot_value(self.s.get.cast(), 2)?.0 as i64;
        let val = executor::slot_value(self.s.get.cast(), (self.s.base + 1) as u64 as i64)?.0;
        Ok((cnt, val))
    }
    fn datum_eq(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        let old = executor::switch(self.s.tcx.cast());
        let eq = u64::from(executor::values_equal(
            self.s.deq[0].cast(),
            u64::from(self.s.dcoll[0]),
            a,
            b,
        )?);
        let _ = executor::switch(old);
        let _ = executor::reset_context(self.s.tcx.cast())?;
        Ok(eq != 0)
    }
    fn datum_copy_r(&mut self, v: u64) -> Result<u64, SiftError> {
        Ok(executor::copy_datum(
            v,
            i64::from(u64::from(self.s.rbyval) != 0),
            i64::from(self.s.rlen as u16 as u64 as i16),
        )?)
    }
    fn datum_free_r(&mut self, v: u64) -> Result<(), SiftError> {
        let _ = executor::free((v as usize as *mut c_void).cast())?;
        Ok(())
    }
    fn keep_datum_result(&mut self, sid: u32, val: u64, isnull: bool) -> Result<(), SiftError> {
        gen_keep_result(
            self.ag as usize as *mut c_void,
            self.s.ga as usize as *mut c_void,
            self.acc_ptr(sid),
            val,
            isnull,
        )
    }
    fn slot_disc_val(&mut self) -> Result<(u64, bool), SiftError> {
        let out = executor::slot_value(self.s.get.cast(), (self.s.base + 1) as u64 as i64)?;
        Ok((out.0, out.1 != 0))
    }
    fn slot_load_args(&mut self) -> Result<(), SiftError> {
        for k in 0..self.s.ntrans {
            let vc = self.s.vcol[k];
            if vc >= 0 {
                let out =
                    executor::slot_value(self.s.get.cast(), (self.s.base + 1 + vc) as u64 as i64)?;
                self.args[k] = out.0;
                self.nulls[k] = out.1 != 0;
            }
        }
        Ok(())
    }
    fn finish_group(&mut self, sid: u32) -> Result<(), SiftError> {
        gen_final(
            self.ag as usize as *mut c_void,
            self.s.ga as usize as *mut c_void,
            self.acc_ptr(sid),
        )?;
        let ga_cx = unsafe { (*(self.s.ga as usize as *const CAggGenAggHead)).cx };
        let _ = executor::rescan_expression_context(ga_cx.cast())?;
        Ok(())
    }
    fn same_input(&mut self, same_group: bool) -> Result<bool, SiftError> {
        let mut same = same_group;
        let ndcol = self.s.dcol.len();
        if same && ndcol > 0 {
            let old = executor::switch(self.s.tcx.cast());
            for i in 0..ndcol {
                let (val, n) = self.fetch_dcol(i)?;
                same = n == self.s.prevnull[i]
                    && (n
                        || u64::from(executor::values_equal(
                            self.s.deq[i].cast(),
                            u64::from(self.s.dcoll[i]),
                            self.s.prev[i],
                            val,
                        )?) != 0);
                if !same {
                    break;
                }
            }
            let _ = executor::switch(old);
            let _ = executor::reset_context(self.s.tcx.cast())?;
        }
        if same {
            return Ok(true);
        }
        let _ = executor::reset_context(self.s.pcx.cast())?;
        let old = executor::switch(self.s.pcx.cast());
        for i in 0..ndcol {
            let (val, isnull) = self.fetch_dcol(i)?;
            self.s.prevnull[i] = isnull;
            self.s.prev[i] = if isnull {
                0
            } else {
                executor::copy_datum(
                    val,
                    i64::from(u64::from(self.s.dbyval[i]) != 0),
                    i64::from(self.s.dlen[i] as u16 as u64 as i16),
                )?
            };
        }
        let _ = executor::switch(old);
        Ok(false)
    }
    fn advance_current(&mut self, sid: u32) -> Result<(), SiftError> {
        gen_advance(
            self.ag as usize as *mut c_void,
            self.s.ga as usize as *mut c_void,
            self.acc_ptr(sid),
            self.args.as_ptr(),
            self.nulls.as_ptr(),
        )?;
        let tmp = unsafe { (*(self.ag as usize as *const CAggGen)).tmp };
        let _ = executor::reset_expression_context(tmp.cast())?;
        Ok(())
    }
    fn emit_each_f8(&mut self, sid: u32, val: f64) -> Result<(), SiftError> {
        let d = executor::float8(f64::from_bits(val.to_bits()))?;
        let _ = executor::emit_group(
            self.each_fn.cast(),
            self.each_arg.cast(),
            u64::from(sid),
            d,
            1,
        )?;
        Ok(())
    }
    fn emit_each_slot(&mut self, sid: u32) -> Result<(), SiftError> {
        let cnt = if self.s.weighted {
            executor::slot_value(self.s.get.cast(), 2)?.0
        } else {
            1
        };
        let v = if self.s.vcol[0] < 0 {
            self.s.arg0_k
        } else {
            executor::slot_value(self.s.get.cast(), (self.s.base + 1) as u64 as i64)?.0
        };
        let _ = executor::emit_group(
            self.each_fn.cast(),
            self.each_arg.cast(),
            u64::from(sid),
            v,
            cnt as i64,
        )?;
        Ok(())
    }
}
unsafe extern "C" fn rust_gensort_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<RustGenSort>()) };
    }
}
pub fn gensort_begin(ga: u64, cx: u64, mem_kb: c_int) -> Result<u64, SiftError> {
    unsafe {
        let scx = executor::small_context(
            (cx as usize as *mut c_void).cast(),
            c"sift agg sort".as_ptr().cast_mut().cast::<c_void>().cast(),
        )?;
        let old = executor::switch(scx);
        let info = exec::sort_properties((ga as usize as *mut c_void).cast())?;
        let flags = info.0 as u32;
        let frac = f64::from_bits(info.1);
        let cut_kind = (info.2 & 0xffff_ffff) as i32;
        let cut_n = (info.2 >> 32) as i32;
        let sl = info.3 as usize as *mut sift_abi::PgList;
        let f4 = exec::aggregate_properties((ga as usize as *mut c_void).cast())?.1;
        let gah = &*(ga as usize as *const CAggGenAggHead);
        let (nargs, ntrans) = (gah.nargs as usize, gah.ntrans as usize);
        let rbyval = (f4 & 1) != 0;
        let rlen = ((f4 >> 16) & 0xffff) as u16 as i16;
        let aref = (gah.r#ref).cast::<PgNode>();
        let arg0_k = if nargs > 0 { (*gah.arg).k } else { 0 };
        let weighted = (flags & 1) != 0;
        let pct_desc = (flags & 8) != 0;
        let raw_f8 = (flags & 16) != 0;
        let distinct = (flags & 32) != 0;
        let base = 1 + c_int::from(weighted);
        let mem_bytes = (i64::from(mem_kb).max(64) as u64) * 1024;
        let mut gs = Box::new(RustGenSort {
            ga,
            weighted,
            pct_desc: Box::new(pct_desc),
            raw_f8,
            base,
            nargs,
            ntrans,
            rbyval,
            rlen,
            arg0_k,
            mem_bytes,
            raw_file: core::ptr::null_mut(),
            ts: core::ptr::null_mut(),
            put: core::ptr::null_mut(),
            get: core::ptr::null_mut(),
            vcol: Vec::new(),
            dcol: Vec::new(),
            dcoll: Vec::new(),
            deq: Vec::new(),
            dlen: Vec::new(),
            dbyval: Vec::new(),
            prevnull: Vec::new(),
            prev: Vec::new(),
            cx: scx.cast(),
            pcx: core::ptr::null_mut(),
            tcx: core::ptr::null_mut(),
            own: core::ptr::null_mut(),
            state: GenSortState::new(sift_col_am::gen_sort::NewArgs {
                weighted,
                pct_cont: (flags & 2) != 0,
                pct_disc: (flags & 4) != 0,
                pct_desc,
                raw_f8,
                distinct,
                rbyval,
                fraction: frac,
                mem_bytes,
                cut_kind,
                cut_n,
            }),
            tds: Vec::new(),
        });
        if !raw_f8 {
            let mut varies = vec![false; nargs.max(1)];
            let mut fixed = vec![false; nargs.max(1)];
            let mut typids = vec![0u32; nargs.max(1)];
            let mut vcol = vec![-1i32; nargs.max(1)];
            for (k, a) in guard::opt_slice(gah.arg, nargs).iter().enumerate() {
                varies[k] = a.varies;
                typids[k] = a.typid;
                fixed[k] = (native_ast::typlen((u64::from(typids[k])) as u32)? as i64) > 0;
            }
            let nv = assign_vcols(&varies[..nargs], &fixed[..nargs], &mut vcol[..nargs]);
            let desc = executor::template_desc((base + nv) as u64 as i64)?;
            let _ = executor::init_attribute(
                desc,
                1,
                c"sid".as_ptr().cast_mut().cast::<c_void>().cast(),
                u64::from(INT4OID),
                -1,
            )?;
            if weighted {
                let _ = executor::init_attribute(
                    desc,
                    2,
                    c"count".as_ptr().cast_mut().cast::<c_void>().cast(),
                    u64::from(INT8OID),
                    -1,
                )?;
            }
            for k in 0..nargs {
                if vcol[k] >= 0 {
                    let _ = executor::init_attribute(
                        desc,
                        (base + 1 + vcol[k]) as u64,
                        c"a".as_ptr().cast_mut().cast::<c_void>().cast(),
                        u64::from(typids[k]),
                        -1,
                    )?;
                }
            }
            let ns = native_ast::length(sl.cast_const()) as usize;
            let mut att = vec![0i16; ns + 1];
            let mut ops = vec![0u32; ns + 1];
            let mut coll = vec![0u32; ns + 1];
            let mut nf = vec![false; ns + 1];
            att[0] = 1;
            ops[0] = INT4_LESS_OPERATOR;
            let mut nk = 1usize;
            let rargs = native_ast::agg_args(aref.cast_const()) as usize as *mut sift_abi::PgList;
            for si in 0..ns {
                let sc = native_ast::nth(sl.cast_const(), si as i64) as usize as *mut c_void;
                let sci = exec::sort_key(sc.cast(), rargs.cast())?;
                let te_ptr = sci.0;
                let mut k = 0usize;
                while native_ast::nth(rargs.cast_const(), k as i64) != te_ptr {
                    k += 1;
                }
                let sortop = sci.1 as u32;
                let eqop = (sci.1 >> 32) as u32;
                let te_expr = sci.2 as usize as *mut PgNode;
                let nulls_first = sci.3 != 0;
                if vcol[k] < 0 {
                    continue;
                }
                att[nk] = (base + 1 + vcol[k]) as i16;
                ops[nk] = sortop;
                coll[nk] = native_ast::collation(te_expr.cast_const())? as u32;
                nf[nk] = nulls_first;
                nk += 1;
                if weighted
                    || distinct
                    || cut_kind == SIFT_CUT_RANK_INT
                    || cut_kind == SIFT_CUT_DENSE
                {
                    let op_proc =
                        exec::operator_info((u64::from(eqop) as usize as *mut c_void).cast())?;
                    let fi = executor::function_info(scx, op_proc)?;
                    let tb = ast::ast_type_layout(u64::from(typids[k]))?;
                    gs.deq.push(fi.cast());
                    gs.dlen.push((tb & 0xffff) as u16 as i16);
                    gs.dbyval.push(((tb >> 16) & 1) != 0);
                    gs.dcoll.push(coll[nk - 1]);
                    gs.dcol.push(vcol[k]);
                    gs.prev.push(0);
                    gs.prevnull.push(false);
                }
            }
            let _ = executor::finish_tuple_desc(desc)?;
            gs.pcx = executor::small_context(
                scx,
                c"sift agg distinct"
                    .as_ptr()
                    .cast_mut()
                    .cast::<c_void>()
                    .cast(),
            )?
            .cast();
            gs.tcx = executor::small_context(
                scx,
                c"sift agg sort cmp"
                    .as_ptr()
                    .cast_mut()
                    .cast::<c_void>()
                    .cast(),
            )?
            .cast();
            gs.put = executor::single_slot(desc, 0)?.cast();
            gs.get = executor::single_slot(desc, 1)?.cast();
            gs.ts = (executor::begin_tuple_sort(
                scx,
                desc,
                (nk as i64) | ((mem_bytes as i64) << 16),
                att.as_ptr().cast_mut().cast::<c_void>().cast(),
                ops.as_ptr().cast_mut().cast::<c_void>().cast(),
                coll.as_ptr().cast_mut().cast::<c_void>().cast(),
                nf.as_ptr().cast_mut().cast::<c_void>().cast(),
            )?)
            .cast();
            gs.vcol = vcol;
        }
        let raw = Box::into_raw(gs).cast::<c_void>();
        let drop_cb = (rust_gensort_drop as *const ()).cast_mut().cast::<c_void>();
        let own = executor::own(scx, raw.cast(), drop_cb.cast())?;
        (*raw.cast::<RustGenSort>()).own = own.cast();
        let _ = executor::switch(old);
        Ok((raw) as usize as u64)
    }
}
pub fn gensort_put_weighted(
    s_u64: u64,
    sid: u32,
    args: *const u64,
    nulls: *const bool,
    count: i64,
) -> Result<(), SiftError> {
    unsafe {
        let s = &mut *(s_u64 as usize as *mut RustGenSort);
        if s.raw_f8 {
            let val = f64::from_bits(*args);
            let mut st = core::mem::replace(
                &mut s.state,
                GenSortState::new(sift_col_am::gen_sort::NewArgs::default()),
            );
            let mut host = SortRunHost {
                ag: 0,
                s,
                each_fn: core::ptr::null_mut(),
                each_arg: core::ptr::null_mut(),
                accs: core::ptr::null(),
                nsid: 0,
                args: Vec::new(),
                nulls: Vec::new(),
            };
            let res = st.put_raw_f8(&mut host, sid, val);
            host.s.state = st;
            return res;
        }
        let _ = executor::clear_tuple(s.put.cast())?;
        let _ = executor::set_slot_value(s.put.cast(), 0, u64::from(sid), false)?;
        if s.weighted {
            let _ = executor::set_slot_value(s.put.cast(), 1, count as u64, false)?;
        }
        for k in 0..s.nargs {
            if s.vcol[k] >= 0 {
                let (av, nv) = (*args.add(k), *nulls.add(k));
                let _ = executor::set_slot_value(
                    s.put.cast(),
                    (s.base + s.vcol[k]) as u64,
                    av,
                    u64::from(nv) != 0,
                )?;
            }
        }
        let _ = executor::store_virtual(s.put.cast())?;
        let _ = executor::sort_put_slot(s.ts.cast(), s.put.cast())?;
        Ok(())
    }
}
pub fn gensort_drain(
    ag: u64,
    ga: u64,
    s_u64: u64,
    accs: *const *mut CAggAcc,
    nsid: u32,
) -> Result<(), SiftError> {
    unsafe {
        let s = &mut *(s_u64 as usize as *mut RustGenSort);
        let mut init_args = vec![0u64; s.nargs.max(1)];
        let mut init_nulls = vec![false; s.nargs.max(1)];
        let gah = &*(ga as usize as *const CAggGenAggHead);
        for (k, a) in guard::opt_slice(gah.arg, s.nargs).iter().enumerate() {
            init_args[k] = a.k;
            init_nulls[k] = a.knull;
        }
        let mut st = core::mem::replace(
            &mut s.state,
            GenSortState::new(sift_col_am::gen_sort::NewArgs::default()),
        );
        let mut host = SortRunHost {
            ag,
            s,
            each_fn: core::ptr::null_mut(),
            each_arg: core::ptr::null_mut(),
            accs,
            nsid,
            args: init_args,
            nulls: init_nulls,
        };
        let res = st.drain(&mut host, nsid);
        host.s.state = st;
        res
    }
}
pub fn gensort_each(s_u64: u64, each_fn: u64, each_arg: u64) -> Result<(), SiftError> {
    let s = unsafe { &mut *(s_u64 as usize as *mut RustGenSort) };
    let mut st = core::mem::replace(
        &mut s.state,
        GenSortState::new(sift_col_am::gen_sort::NewArgs::default()),
    );
    let mut host = SortRunHost {
        ag: 0,
        s,
        each_fn: (each_fn as usize as *mut c_void).cast(),
        each_arg: (each_arg as usize as *mut c_void).cast(),
        accs: core::ptr::null(),
        nsid: 0,
        args: Vec::new(),
        nulls: Vec::new(),
    };
    let res = st.each(&mut host);
    host.s.state = st;
    res
}
pub fn gensort_end(s_u64: u64) -> Result<(), SiftError> {
    unsafe {
        if s_u64 == 0 {
            return Ok(());
        }
        let s = &mut *(s_u64 as usize as *mut RustGenSort);
        let (rf, own, ts, put, get, cx) = (s.raw_file, s.own, s.ts, s.put, s.get, s.cx);
        if !rf.is_null() {
            let _ = executor::spill_close(rf.cast())?;
        }
        if !own.is_null() {
            let _ = executor::disown(own.cast());
        }
        rust_gensort_drop(s_u64 as usize as *mut c_void);
        if !ts.is_null() {
            let _ = executor::sort_end(ts.cast())?;
        }
        if !put.is_null() {
            let _ = executor::drop_slot(put.cast())?;
        }
        if !get.is_null() {
            let _ = executor::drop_slot(get.cast())?;
        }
        let _ = executor::delete_context(cx.cast())?;
        Ok(())
    }
}
