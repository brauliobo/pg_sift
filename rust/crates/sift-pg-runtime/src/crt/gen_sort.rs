//! Full Rust `AggGenSort` (`RustGenSort`) implementation replacing `agg_plan_gen_sort.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_col_am::gen_sort` and flat PG C-API leaves.

use core::ffi::{c_int, c_void};
use core::mem::size_of;

use sift_abi::pg::{INT4OID, INT8OID};
use sift_agg_group::osa::tdigest::TDigest;
use sift_col_am::gen_sort::{GenSortHost, GenSortState, PctF8Rec, assign_vcols};
use sift_host::SiftError;

use crate::crt::host_cb::pg_op;
use sift_pg_agg_exec::compat::execution_kernels::pct::{
    sift_agg_pct_disc_pos, sift_agg_pct_interpolate, sift_agg_pct_positions,
};
use sift_pg_agg_exec::gen_agg::gen_cmp_pct_f8;
use sift_pg_agg_exec::s1_gen::{
    CAggAcc, CAggGen, CAggGenAggHead, gen_advance, gen_final, gen_keep_result,
};
use sift_pg_agg_plan::plan::s1::host::{s1_ast_q, s1_exec_6, s1_exec_q};

const INT4_LESS_OPERATOR: u32 = 97;
const SIFT_CUT_RANK_INT: i32 = sift_pg_base::abi::consts::SIFT_CUT_RANK as i32;
const SIFT_CUT_DENSE: i32 = 3;

/// Full Rust owner of `AggGenSort` (returned as opaque `AggGenSort *` to C callers).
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
    raw_file: u64,
    ts: u64,
    put: u64,
    get: u64,
    vcol: Vec<c_int>,
    dcol: Vec<c_int>,
    dcoll: Vec<u32>,
    deq: Vec<u64>,
    dlen: Vec<i16>,
    dbyval: Vec<bool>,
    prevnull: Vec<bool>,
    prev: Vec<u64>,
    cx: u64,
    pcx: u64,
    tcx: u64,
    own: u64,
    state: GenSortState,
    tds: Vec<Option<TDigest>>,
}

struct SortRunHost<'a> {
    ag: u64,
    s: &'a mut RustGenSort,
    each_fn: u64,
    each_arg: u64,
    accs: *const *mut CAggAcc,
    nsid: u32,
    args: Vec<u64>,
    nulls: Vec<bool>,
}

impl SortRunHost<'_> {
    fn acc_ptr(&self, sid: u32) -> *mut CAggAcc {
        // SAFETY: caller guarantees `sid < self.nsid`.
        unsafe { *self.accs.add(sid as usize) }
    }

    fn raw_file_io(&self, ptr: u64, count: usize, subop: i64) -> Result<(), SiftError> {
        let bytes = (count * size_of::<PctF8Rec>()) as u64;
        let _ = s1_exec_q(4, self.s.raw_file, ptr, bytes, 0, subop)?;
        Ok(())
    }

    fn fetch_dcol(&self, i: usize) -> Result<(u64, bool), SiftError> {
        let att = (self.s.base + 1 + self.s.dcol[i]) as u64;
        let out = s1_exec_q(2, self.s.get, att, 0, 0, 8)?;
        Ok((out[0], out[1] != 0))
    }
}

impl GenSortHost for SortRunHost<'_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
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
        if self.s.raw_file != 0 {
            let _ = s1_exec_q(4, self.s.raw_file, 0, 0, 0, 1)?;
            self.s.raw_file = 0;
        }
        Ok(())
    }
    fn raw_file_write(&mut self, recs: &[PctF8Rec]) -> Result<(), SiftError> {
        if self.s.raw_file == 0 {
            let old = s1_exec_q(1, self.s.cx, 0, 0, 0, 7)?[0];
            self.s.raw_file = s1_exec_q(4, 0, 0, 0, 0, 0)?[0];
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        }
        self.raw_file_io(recs.as_ptr() as usize as u64, recs.len(), 4)
    }
    fn raw_file_rewind(&mut self) -> Result<(), SiftError> {
        if s1_exec_q(4, self.s.raw_file, 0, 0, 0, 3)?[0] != 0 {
            return Err(SiftError::prereq(
                "could not rewind percentile spill file",
                "",
            ));
        }
        Ok(())
    }
    fn raw_file_read_chunk(&mut self, buf: &mut [PctF8Rec]) -> Result<usize, SiftError> {
        self.raw_file_io(buf.as_mut_ptr() as usize as u64, buf.len(), 5)?;
        Ok(buf.len())
    }
    fn bsort_begin_raw(&mut self) -> Result<(), SiftError> {
        let cmp = gen_cmp_pct_f8 as *const () as usize as u64;
        let desc_ptr = (&*self.s.pct_desc as *const bool) as usize as u64;
        self.s.ts = s1_exec_6(6, [self.s.cx, self.s.mem_bytes, cmp, desc_ptr, 0, 0], 0, 0)?[0];
        Ok(())
    }
    fn bsort_put_raw(&mut self, rec: PctF8Rec) -> Result<(), SiftError> {
        let _ = s1_exec_6(
            6,
            [
                self.s.ts,
                u64::from(rec.sid),
                (&rec as *const PctF8Rec) as usize as u64,
                size_of::<PctF8Rec>() as u64,
                0,
                0,
            ],
            1,
            0,
        )?;
        Ok(())
    }
    fn bsort_finish(&mut self) -> Result<(), SiftError> {
        let _ = s1_exec_q(6, self.s.ts, 0, 0, 0, 2)?;
        Ok(())
    }
    fn bsort_next_raw(&mut self) -> Result<Option<PctF8Rec>, SiftError> {
        let out = s1_exec_q(6, self.s.ts, 0, 0, 0, 3)?;
        if out[0] == 0 {
            return Ok(None);
        }
        // SAFETY: `out[1]` points to a readable 16-byte `PctF8Rec` in bsort buffer.
        let rec = unsafe { core::ptr::read_unaligned(out[1] as usize as *const PctF8Rec) };
        Ok(Some(rec))
    }
    fn bsort_skip(&mut self, n: i64) -> Result<(), SiftError> {
        let _ = s1_exec_6(6, [self.s.ts, 0, 0, 0, 0, 0], 4, n)?;
        Ok(())
    }
    fn acc_aux(&mut self, sid: u32) -> Result<Option<i64>, SiftError> {
        if self.accs.is_null() || sid >= self.nsid {
            return Ok(None);
        }
        let p = self.acc_ptr(sid);
        // SAFETY: non-null entry points to a valid `CAggAcc`.
        Ok(unsafe { p.as_ref() }.map(|a| a.aux))
    }
    fn pct_disc_pos(&mut self, frac: f64, n: i64) -> Result<i64, SiftError> {
        Ok(sift_agg_pct_disc_pos(frac, n))
    }
    fn pct_positions(&mut self, frac: f64, n: i64) -> Result<(i64, i64), SiftError> {
        let (mut lo, mut hi) = (0i64, 0i64);
        // SAFETY: valid writable stack pointers.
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
        let d = s1_exec_q(5, val.to_bits(), 0, 0, 0, 13)?[0];
        gen_keep_result(self.ag, self.s.ga, self.acc_ptr(sid), d, false)
    }
    fn bsort_next_slot(&mut self) -> Result<Option<u32>, SiftError> {
        if s1_exec_q(6, self.s.ts, self.s.get, 0, 0, 7)?[0] == 0 {
            return Ok(None);
        }
        let sid = s1_exec_q(2, self.s.get, 1, 0, 0, 8)?[0] as u32;
        Ok(Some(sid))
    }
    fn slot_weighted_pair(&mut self) -> Result<(i64, u64), SiftError> {
        let cnt = s1_exec_q(2, self.s.get, 2, 0, 0, 8)?[0] as i64;
        let val = s1_exec_q(2, self.s.get, (self.s.base + 1) as u64, 0, 0, 8)?[0];
        Ok((cnt, val))
    }
    fn datum_eq(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        let old = s1_exec_q(1, self.s.tcx, 0, 0, 0, 7)?[0];
        let eq = s1_exec_6(
            5,
            [self.s.deq[0], u64::from(self.s.dcoll[0]), a, b, 0, 0],
            1,
            0,
        )?[0];
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        let _ = s1_exec_q(1, self.s.tcx, 0, 0, 0, 2)?;
        Ok(eq != 0)
    }
    fn datum_copy_r(&mut self, v: u64) -> Result<u64, SiftError> {
        Ok(s1_exec_q(
            3,
            v,
            u64::from(self.s.rbyval),
            self.s.rlen as u16 as u64,
            0,
            8,
        )?[0])
    }
    fn datum_free_r(&mut self, v: u64) -> Result<(), SiftError> {
        let _ = s1_exec_q(1, v, 0, 0, 0, 9)?;
        Ok(())
    }
    fn keep_datum_result(&mut self, sid: u32, val: u64, isnull: bool) -> Result<(), SiftError> {
        gen_keep_result(self.ag, self.s.ga, self.acc_ptr(sid), val, isnull)
    }
    fn slot_disc_val(&mut self) -> Result<(u64, bool), SiftError> {
        let out = s1_exec_q(2, self.s.get, (self.s.base + 1) as u64, 0, 0, 8)?;
        Ok((out[0], out[1] != 0))
    }
    fn slot_load_args(&mut self) -> Result<(), SiftError> {
        for k in 0..self.s.ntrans {
            let vc = self.s.vcol[k];
            if vc >= 0 {
                let out = s1_exec_q(2, self.s.get, (self.s.base + 1 + vc) as u64, 0, 0, 8)?;
                self.args[k] = out[0];
                self.nulls[k] = out[1] != 0;
            }
        }
        Ok(())
    }
    fn finish_group(&mut self, sid: u32) -> Result<(), SiftError> {
        gen_final(self.ag, self.s.ga, self.acc_ptr(sid))?;
        // SAFETY: `self.s.ga` is a valid `CAggGenAggHead`.
        let ga_cx = unsafe { (*(self.s.ga as usize as *const CAggGenAggHead)).cx } as usize as u64;
        let _ = s1_exec_q(3, ga_cx, 0, 0, 0, 2)?;
        Ok(())
    }
    fn same_input(&mut self, same_group: bool) -> Result<bool, SiftError> {
        let mut same = same_group;
        let ndcol = self.s.dcol.len();
        if same && ndcol > 0 {
            let old = s1_exec_q(1, self.s.tcx, 0, 0, 0, 7)?[0];
            for i in 0..ndcol {
                let (val, n) = self.fetch_dcol(i)?;
                same = n == self.s.prevnull[i]
                    && (n
                        || s1_exec_6(
                            5,
                            [
                                self.s.deq[i],
                                u64::from(self.s.dcoll[i]),
                                self.s.prev[i],
                                val,
                                0,
                                0,
                            ],
                            1,
                            0,
                        )?[0]
                            != 0);
                if !same {
                    break;
                }
            }
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            let _ = s1_exec_q(1, self.s.tcx, 0, 0, 0, 2)?;
        }
        if same {
            return Ok(true);
        }
        let _ = s1_exec_q(1, self.s.pcx, 0, 0, 0, 2)?;
        let old = s1_exec_q(1, self.s.pcx, 0, 0, 0, 7)?[0];
        for i in 0..ndcol {
            let (val, isnull) = self.fetch_dcol(i)?;
            self.s.prevnull[i] = isnull;
            self.s.prev[i] = if isnull {
                0
            } else {
                s1_exec_q(
                    3,
                    val,
                    u64::from(self.s.dbyval[i]),
                    self.s.dlen[i] as u16 as u64,
                    0,
                    8,
                )?[0]
            };
        }
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        Ok(false)
    }
    fn advance_current(&mut self, sid: u32) -> Result<(), SiftError> {
        gen_advance(
            self.ag,
            self.s.ga,
            self.acc_ptr(sid),
            self.args.as_ptr(),
            self.nulls.as_ptr(),
        )?;
        // SAFETY: `self.ag` is a valid `CAggGen`.
        let tmp = unsafe { (*(self.ag as usize as *const CAggGen)).tmp } as usize as u64;
        let _ = s1_exec_q(3, tmp, 0, 0, 0, 1)?;
        Ok(())
    }
    fn emit_each_f8(&mut self, sid: u32, val: f64) -> Result<(), SiftError> {
        let d = s1_exec_q(5, val.to_bits(), 0, 0, 0, 13)?[0];
        let _ = s1_exec_6(
            6,
            [self.each_fn, self.each_arg, u64::from(sid), d, 1, 0],
            9,
            0,
        )?;
        Ok(())
    }
    fn emit_each_slot(&mut self, sid: u32) -> Result<(), SiftError> {
        let cnt = if self.s.weighted {
            s1_exec_q(2, self.s.get, 2, 0, 0, 8)?[0]
        } else {
            1
        };
        let v = if self.s.vcol[0] < 0 {
            self.s.arg0_k
        } else {
            s1_exec_q(2, self.s.get, (self.s.base + 1) as u64, 0, 0, 8)?[0]
        };
        let _ = s1_exec_6(
            6,
            [self.each_fn, self.each_arg, u64::from(sid), v, cnt, 0],
            9,
            0,
        )?;
        Ok(())
    }
}

/// Drop callback passed to `sift_rs_own`.
///
/// # Safety
/// `ptr` must be null or returned by `Box::into_raw(Box::new(RustGenSort))`, freed once.
unsafe extern "C" fn rust_gensort_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: created by `Box::into_raw` in `gensort_begin`.
        let _ = unsafe { Box::from_raw(ptr.cast::<RustGenSort>()) };
    }
}

pub fn gensort_begin(ga: u64, cx: u64, mem_kb: c_int) -> Result<u64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let scx = s1_exec_q(1, cx, c"sift agg sort".as_ptr() as usize as u64, 0, 0, 6)?[0];
        let old = s1_exec_q(1, scx, 0, 0, 0, 7)?[0];
        let info = s1_exec_q(7, ga, 0, 0, 0, 5)?;
        let flags = info[0] as u32;
        let frac = f64::from_bits(info[1]);
        let cut_kind = (info[2] & 0xffff_ffff) as i32;
        let cut_n = (info[2] >> 32) as i32;
        let sl = info[3];
        let f4 = s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 0)?[1];
        let gah = &*(ga as usize as *const CAggGenAggHead);
        let nargs = gah.nargs as usize;
        let ntrans = gah.ntrans as usize;
        let rbyval = (f4 & 1) != 0;
        let rlen = ((f4 >> 16) & 0xffff) as u16 as i16;
        let aref = gah.r#ref as usize as u64;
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
            raw_file: 0,
            ts: 0,
            put: 0,
            get: 0,
            vcol: Vec::new(),
            dcol: Vec::new(),
            dcoll: Vec::new(),
            deq: Vec::new(),
            dlen: Vec::new(),
            dbyval: Vec::new(),
            prevnull: Vec::new(),
            prev: Vec::new(),
            cx: scx,
            pcx: 0,
            tcx: 0,
            own: 0,
            state: GenSortState::new(
                weighted,
                (flags & 2) != 0,
                (flags & 4) != 0,
                pct_desc,
                raw_f8,
                distinct,
                rbyval,
                frac,
                mem_bytes,
                cut_kind,
                cut_n,
            ),
            tds: Vec::new(),
        });
        if !raw_f8 {
            let mut varies = vec![false; nargs.max(1)];
            let mut fixed = vec![false; nargs.max(1)];
            let mut typids = vec![0u32; nargs.max(1)];
            let mut vcol = vec![-1i32; nargs.max(1)];
            for (k, a) in sift_pg_base::guard::opt_slice(gah.arg, nargs)
                .iter()
                .enumerate()
            {
                varies[k] = a.varies;
                typids[k] = a.typid;
                fixed[k] = (pg_op(25, u64::from(typids[k]), 0, 5)? as i64) > 0;
            }
            let nv = assign_vcols(&varies[..nargs], &fixed[..nargs], &mut vcol[..nargs]);
            let desc = s1_exec_q(2, (base + nv) as u64, 0, 0, 0, 0)?[0];
            let _ = s1_exec_6(
                2,
                [
                    desc,
                    1,
                    c"sid".as_ptr() as usize as u64,
                    u64::from(INT4OID),
                    0,
                    0,
                ],
                1,
                -1,
            )?;
            if weighted {
                let _ = s1_exec_6(
                    2,
                    [
                        desc,
                        2,
                        c"count".as_ptr() as usize as u64,
                        u64::from(INT8OID),
                        0,
                        0,
                    ],
                    1,
                    -1,
                )?;
            }
            for k in 0..nargs {
                if vcol[k] >= 0 {
                    let _ = s1_exec_6(
                        2,
                        [
                            desc,
                            (base + 1 + vcol[k]) as u64,
                            c"a".as_ptr() as usize as u64,
                            u64::from(typids[k]),
                            0,
                            0,
                        ],
                        1,
                        -1,
                    )?;
                }
            }
            let ns = pg_op(1, sl, 0, 0)? as usize;
            let mut att = vec![0i16; ns + 1];
            let mut ops = vec![0u32; ns + 1];
            let mut coll = vec![0u32; ns + 1];
            let mut nf = vec![false; ns + 1];
            att[0] = 1;
            ops[0] = INT4_LESS_OPERATOR;
            let mut nk = 1usize;
            let rargs = pg_op(16, aref, 0, 1)?;
            for si in 0..ns {
                let sc = pg_op(2, sl, 0, si as i64)?;
                let sci = s1_exec_q(7, sc, rargs, 0, 0, 6)?;
                let te_ptr = sci[0];
                let mut k = 0usize;
                while pg_op(2, rargs, 0, k as i64)? != te_ptr {
                    k += 1;
                }
                let sortop = sci[1] as u32;
                let eqop = (sci[1] >> 32) as u32;
                let te_expr = sci[2];
                let nulls_first = sci[3] != 0;
                if vcol[k] < 0 {
                    continue;
                }
                att[nk] = (base + 1 + vcol[k]) as i16;
                ops[nk] = sortop;
                coll[nk] = pg_op(6, te_expr, 0, 2)? as u32;
                nf[nk] = nulls_first;
                nk += 1;
                if weighted
                    || distinct
                    || cut_kind == SIFT_CUT_RANK_INT
                    || cut_kind == SIFT_CUT_DENSE
                {
                    let op_proc = s1_exec_q(7, u64::from(eqop), 0, 0, 0, 22)?[0];
                    let fi = s1_exec_q(5, scx, op_proc, 0, 0, 0)?[0];
                    let tb = s1_ast_q(21, u64::from(typids[k]), 0, 0, 0, 1)?[0];
                    gs.deq.push(fi);
                    gs.dlen.push((tb & 0xffff) as u16 as i16);
                    gs.dbyval.push(((tb >> 16) & 1) != 0);
                    gs.dcoll.push(coll[nk - 1]);
                    gs.dcol.push(vcol[k]);
                    gs.prev.push(0);
                    gs.prevnull.push(false);
                }
            }
            let _ = s1_exec_q(2, desc, 0, 0, 0, 3)?;
            gs.pcx = s1_exec_q(
                1,
                scx,
                c"sift agg distinct".as_ptr() as usize as u64,
                0,
                0,
                6,
            )?[0];
            gs.tcx = s1_exec_q(
                1,
                scx,
                c"sift agg sort cmp".as_ptr() as usize as u64,
                0,
                0,
                6,
            )?[0];
            gs.put = s1_exec_q(2, desc, 0, 0, 0, 4)?[0];
            gs.get = s1_exec_q(2, desc, 1, 0, 0, 4)?[0];
            gs.ts = s1_exec_6(
                6,
                [
                    scx,
                    desc,
                    att.as_ptr() as usize as u64,
                    ops.as_ptr() as usize as u64,
                    coll.as_ptr() as usize as u64,
                    nf.as_ptr() as usize as u64,
                ],
                5,
                (nk as i64) | ((mem_bytes as i64) << 16),
            )?[0];
            gs.vcol = vcol;
        }
        let raw = Box::into_raw(gs) as usize as u64;
        let drop_cb = rust_gensort_drop as *const () as usize as u64;
        let own = s1_exec_q(6, scx, raw, drop_cb, 0, 10)?[0];
        (*(raw as usize as *mut RustGenSort)).own = own;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        Ok(raw)
    }
}

pub fn gensort_put_weighted(
    s_u64: u64,
    sid: u32,
    args: *const u64,
    nulls: *const bool,
    count: i64,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let s = &mut *(s_u64 as usize as *mut RustGenSort);
        if s.raw_f8 {
            let val = f64::from_bits(*args);
            let mut st = core::mem::replace(
                &mut s.state,
                GenSortState::new(
                    false, false, false, false, false, false, false, 0.0, 0, 0, 0,
                ),
            );
            let mut host = SortRunHost {
                ag: 0,
                s,
                each_fn: 0,
                each_arg: 0,
                accs: core::ptr::null(),
                nsid: 0,
                args: Vec::new(),
                nulls: Vec::new(),
            };
            let res = st.put_raw_f8(&mut host, sid, val);
            host.s.state = st;
            return res;
        }
        let _ = s1_exec_q(2, s.put, 0, 0, 0, 6)?;
        let _ = s1_exec_6(2, [s.put, 0, u64::from(sid), 0, 0, 0], 9, 0)?;
        if s.weighted {
            let _ = s1_exec_6(2, [s.put, 1, count as u64, 0, 0, 0], 9, 0)?;
        }
        for k in 0..s.nargs {
            if s.vcol[k] >= 0 {
                let (av, nv) = (*args.add(k), *nulls.add(k));
                let _ = s1_exec_6(
                    2,
                    [s.put, (s.base + s.vcol[k]) as u64, av, u64::from(nv), 0, 0],
                    9,
                    0,
                )?;
            }
        }
        let _ = s1_exec_q(2, s.put, 0, 0, 0, 7)?;
        let _ = s1_exec_q(6, s.ts, s.put, 0, 0, 6)?;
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
    // SAFETY: `s_u64` is a valid `RustGenSort` pointer.
    let s = unsafe { &mut *(s_u64 as usize as *mut RustGenSort) };
    let mut init_args = vec![0u64; s.nargs.max(1)];
    let mut init_nulls = vec![false; s.nargs.max(1)];
    // SAFETY: `ga` is a valid `CAggGenAggHead`.
    let gah = unsafe { &*(ga as usize as *const CAggGenAggHead) };
    for (k, a) in unsafe { sift_pg_base::guard::opt_slice(gah.arg, s.nargs) }
        .iter()
        .enumerate()
    {
        init_args[k] = a.k;
        init_nulls[k] = a.knull;
    }
    let mut st = core::mem::replace(
        &mut s.state,
        GenSortState::new(
            false, false, false, false, false, false, false, 0.0, 0, 0, 0,
        ),
    );
    let mut host = SortRunHost {
        ag,
        s,
        each_fn: 0,
        each_arg: 0,
        accs,
        nsid,
        args: init_args,
        nulls: init_nulls,
    };
    let res = st.drain(&mut host, nsid);
    host.s.state = st;
    res
}

pub fn gensort_each(s_u64: u64, each_fn: u64, each_arg: u64) -> Result<(), SiftError> {
    // SAFETY: `s_u64` is a valid `RustGenSort` pointer.
    let s = unsafe { &mut *(s_u64 as usize as *mut RustGenSort) };
    let mut st = core::mem::replace(
        &mut s.state,
        GenSortState::new(
            false, false, false, false, false, false, false, 0.0, 0, 0, 0,
        ),
    );
    let mut host = SortRunHost {
        ag: 0,
        s,
        each_fn,
        each_arg,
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
    if s_u64 == 0 {
        return Ok(());
    }
    // SAFETY: `s_u64` is owned by `s->own` (which we detach before dropping).
    let s = unsafe { &mut *(s_u64 as usize as *mut RustGenSort) };
    let (rf, own, ts, put, get, cx) = (s.raw_file, s.own, s.ts, s.put, s.get, s.cx);
    if rf != 0 {
        let _ = s1_exec_q(4, rf, 0, 0, 0, 1)?;
    }
    if own != 0 {
        let _ = s1_exec_q(6, own, 0, 0, 0, 11)?;
    }
    // SAFETY: detached from `s->own`, dropping once.
    unsafe { rust_gensort_drop(s_u64 as usize as *mut c_void) };
    if ts != 0 {
        let _ = s1_exec_q(6, ts, 0, 0, 0, 8)?;
    }
    if put != 0 {
        let _ = s1_exec_q(2, put, 0, 0, 0, 5)?;
    }
    if get != 0 {
        let _ = s1_exec_q(2, get, 0, 0, 0, 5)?;
    }
    let _ = s1_exec_q(1, cx, 0, 0, 0, 3)?;
    Ok(())
}
