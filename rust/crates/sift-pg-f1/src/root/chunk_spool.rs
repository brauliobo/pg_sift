use crate::codec_policy::{SiftCcPolicy, sift_cc_policy_parse};
use crate::col::compress::sift_colz_available;
use crate::col::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_disarm_drop, sift_host_buffile_write,
};
use crate::common::host_out;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::batch_unit::{sift_cbatch_reserve, sift_rs_cunit_decode};
use crate::core::enc::{sift_cbatch_str_inline, sift_rs_cunit_encode};
use crate::core::unit_read::sift_cunit_parse;
use crate::core::{SiftCUnitViewC, SiftColBatchC};
use crate::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftCDictC, sift_cdict_create, sift_rs_cdict_intern};
use crate::table::col::dict_parse::sift_rs_cdict_parse;
use crate::table::col::dict_ser::sift_cdict_serialize;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::format::SIFT_CC_ALG_NONE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::spool_driver::{ChunkPlanState, ChunkSpoolIo, ChunkSpoolState, ColSpoolHost};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::BufFileClose;
use sift_pg_base::pg::externs::MemoryContextMemAllocated;
use sift_pg_base::pg::externs::initStringInfo;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::BufFileCreateTemp;
use sift_pg_base::pg::server::BufFileReadExact;
use sift_pg_base::pg::server::BufFileSeek;
use sift_pg_sys::pg::BufFileTell;
use sift_pg_sys::pg::enlargeStringInfo;
use sift_pg_sys::pg::pfree;
const CHUNK_ROWS_MAX: u32 = 16384;
use crate::abi::consts::SEEK_SET;
use crate::consts::SIFT_COL_PAD;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs;
#[derive(Debug)]
pub struct SiftChunkPlanRs {
    sc: NonNull<SiftColSchema>,
    pol: Vec<SiftCcPolicy>,
    str_cols: Vec<bool>,
    chunk_rows: u32,
    mem_cap: usize,
    dict_cap: usize,
    scratch: StringInfoDataC,
    state: ChunkPlanState,
}
impl Drop for SiftChunkPlanRs {
    fn drop(&mut self) {
        if !self.scratch.data.is_null() {
            unsafe { pfree(self.scratch.data.cast()) };
        }
    }
}
#[derive(Debug)]
pub struct SiftChunkSpoolRs {
    cxt: NonNull<HostMemCtx>,
    data: NonNull<HostMemCtx>,
    tmp: Option<NonNull<HostMemCtx>>,
    file: Option<NonNull<c_void>>,
    dict_fileno: c_int,
    dict_off: i64,
    batch: Option<NonNull<SiftColBatchC>>,
    rd: Vec<Option<NonNull<SiftCDictC>>>,
    state: ChunkSpoolState,
    drop_slot: Option<NonNull<sift_abi::handles::SiftRsOwned>>,
}
fn reset_strinfo(s: &mut StringInfoDataC) {
    if !s.data.is_null() {
        unsafe { *s.data = 0 };
    }
    s.len = 0;
    s.cursor = 0;
}
fn put_chunk(file: Option<&sift_abi::HostBufFile>, data: &[u8]) -> Result<(), SiftError> {
    let Some(file) = file else {
        return Ok(());
    };
    let len = data.len() as u32;
    unsafe {
        sift_pg_base::host_result!(sift_host_buffile_write(
            file.as_ptr().cast(),
            (&raw const len).cast(),
            size_of::<u32>()
        ))?;
        sift_pg_base::host_result!(sift_host_buffile_write(file.as_ptr().cast(), data.as_ptr().cast(), data.len()))
    }
}
fn create_spool_inner<'a>(
    parent: &'a HostMemCtx,
    plan: &SiftChunkPlanRs,
    counted: bool,
) -> Result<&'a mut SiftChunkSpoolRs, SiftError> {
    let parent_p = parent.as_ptr();
    unsafe {
        let (mut data, mut file) = (ptr::null_mut(), ptr::null_mut());
        let cxt = host_out(ptr::null_mut(), |cxt, eb| {
            sift_cpg_mcxt_create(parent_p.as_ref(), c"sift_col spool".as_ptr(), true, cxt, eb)
        })?;
        sift_pg_base::host_result!(sift_cpg_mcxt_create(
            cxt.as_ref(),
            c"sift_col spool chunks".as_ptr(),
            false,
            &mut data
        ))?;
        if !counted {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(parent_p);
            let res = guard(|| file = BufFileCreateTemp(false));
            drop(_old_mcxt);
            res?;
        }
        let (chunk_rows, mem_cap) = (plan.chunk_rows, plan.mem_cap);
        let (raw, slot) = crate::pg::mcxt::pg_own_box(
            cxt,
            SiftChunkSpoolRs {
                cxt: NonNull::new(cxt).ok_or_else(|| SiftError::invariant("missing spool context"))?,
                data: NonNull::new(data).ok_or_else(|| SiftError::invariant("missing spool data"))?,
                tmp: None,
                file: NonNull::new(file.cast()),
                dict_fileno: 0,
                dict_off: 0,
                batch: None,
                rd: Vec::new(),
                state: ChunkSpoolState::new(chunk_rows, mem_cap),
                drop_slot: None,
            },
        )?;
        let spool = raw.as_mut().ok_or_else(|| SiftError::invariant("missing spool"))?;
        spool.drop_slot = NonNull::new(slot);
        Ok(spool)
    }
}
pub(crate) fn close_spool_inner(
    s: Option<sift_pg_base::pg::borrow::PgRef<'_, SiftChunkSpoolRs>>,
) -> Result<(), SiftError> {
    let Some(s) = s else {
        return Ok(());
    };
    unsafe {
        let sr = &*s.as_ptr();
        let (file, cxt, slot) = (sr.file, sr.cxt, sr.drop_slot);
        sift_cpg_mcxt_disarm_drop(slot.ok_or_else(|| SiftError::invariant("missing spool slot"))?.as_ptr().cast());
        sift_pg_base::guard::drop_raw_box(s.as_ptr());
        if let Some(file) = file {
            guard(|| BufFileClose(file.as_ptr().cast()))?;
        }
        host_mcxt_delete(cxt.as_ptr())
    }
}
struct SpoolIo<'a>(
    &'a mut SiftChunkSpoolRs,
    &'a [SiftColRowRefC],
    Option<&'a mut SiftColBatchC>,
    &'a mut SiftChunkPlanRs,
);
impl SpoolIo<'_> {
    fn open_batch_raw(&mut self, rows: u32) -> Result<(), SiftError> {
        unsafe {
            let p = &*self.3;
            let ncols = p.str_cols.len();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.0.data.as_ptr());
            let b = sift_cbatch_create(self.0.data.as_ptr(), p.sc.as_ptr());
            (&mut *b).keyed = true;
            sift_cbatch_reserve(b.as_mut(), rows)?;
            self.0.batch = NonNull::new(b);
            self.0.rd = vec![None; ncols];
            for (c, &is_str) in p.str_cols.iter().enumerate() {
                if is_str {
                    self.0.rd[c] = NonNull::new(sift_cdict_create(self.0.data.as_ptr()));
                }
            }
            drop(_old_mcxt);
            Ok(())
        }
    }
}
impl ChunkSpoolIo for SpoolIo<'_> {
    fn open_batch(&mut self, rows: u32) -> Result<(), SiftError> {
        self.open_batch_raw(rows)
    }
    fn batch_nrows(&self) -> u32 {
        unsafe { self.0.batch.map_or(0, |b| b.as_ref().nrows) }
    }
    fn batch_add_rows(&mut self, off: u32, take: u32) -> Result<(), SiftError> {
        unsafe {
            let batch = self.0.batch.ok_or_else(|| SiftError::invariant("missing spool batch"))?.as_ptr();
            sift_pg_base::host_result!(sift_rs_cbatch_add_scoped_rows(
                batch,
                self.1[off as usize..][..take as usize].as_ptr(),
                size_of::<SiftColRowRefC>(),
                take,
                -1,
                0,
                ptr::null()
            ))
        }
    }
    fn flush_chunk(&mut self) -> Result<u32, SiftError> {
        unsafe {
            let Some(b) = self.0.batch.map(NonNull::as_ptr) else { return Ok(0) };
            if (&*b).nrows == 0 {
                return Ok(0);
            }
            let p = &mut *self.3;
            let ncols = p.str_cols.len();
            let mut inl = vec![false; ncols];
            let mut maps: Vec<Vec<u32>> = vec![Vec::new(); ncols];
            let mut map_ptrs: Vec<*mut u32> = vec![ptr::null_mut(); ncols];
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.0.data.as_ptr());
            let mut err_res: Result<(), SiftError> = Ok(());
            let b_dicts = opt_slice((&*b).dict, ncols);
            for (c, &d) in b_dicts.iter().enumerate() {
                if d.is_null() {
                    continue;
                }
                let dict = self.0.rd[c].ok_or_else(|| SiftError::invariant("missing spool dictionary"))?.as_ptr();
                if sift_cbatch_str_inline(b, c as i32, dict, p.dict_cap) {
                    inl[c] = true;
                    continue;
                }
                let dr = &*d;
                let n = dr.n as usize;
                let off_sl = opt_slice(dr.off, n + 1);
                let mut m = vec![0u32; n.max(1)];
                for (i, slot) in m.iter_mut().enumerate().take(n) {
                    let o0 = off_sl[i] as usize;
                    let o1 = off_sl[i + 1] as usize;
                    let (s_ptr, s_len) = (dr.bytes.add(o0), (o1 - o0) as u32);
                    let mut eb = SiftErrBuf::default();
                    let code = sift_rs_cdict_intern(dict, s_ptr.cast(), s_len, &mut eb);
                    if eb.status != SiftStatus::Ok as u32 {
                        err_res = Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
                        break;
                    }
                    *slot = code;
                }
                if err_res.is_err() {
                    break;
                }
                map_ptrs[c] = m.as_mut_ptr();
                maps[c] = m;
            }
            drop(_old_mcxt);
            err_res?;
            reset_strinfo(&mut p.scratch);
            let start = sift_pg_base::guard::host_out(0usize, |output, eb| {
                sift_rs_cunit_encode(
                    b,
                    map_ptrs.as_ptr(),
                    inl.as_ptr(),
                    p.pol.as_ptr().cast(),
                    true,
                    false,
                    ptr::null(),
                    (&raw mut p.scratch).cast(),
                    output,
                    ptr::null_mut(),
                    eb,
                )
            })?;
            let len = (p.scratch.len as usize - start) as u32;
            put_chunk(
                self.0.file.map(|p| p.cast::<sift_abi::HostBufFile>().as_ref()),
                opt_slice(p.scratch.data.cast::<u8>().add(start), len as usize),
            )?;
            sift_cbatch_reset(b, 0);
            (&mut *b).keyed = true;
            Ok(len)
        }
    }
    fn release_batch(&mut self) -> Result<(), SiftError> {
        unsafe {
            let batch = self.0.batch.as_mut().ok_or_else(|| SiftError::invariant("missing spool batch"))?.as_mut();
            sift_cbatch_release(Some(batch))?;
            batch.keyed = true;
        }
        Ok(())
    }
    fn over_share(&self, cap: usize) -> bool {
        #[cfg(feature = "testing")]
        {
            if gucs::SIFT_TEST_COL_SPOOL_UNBOUNDED.load(Ordering::Relaxed) != 0 {
                return false;
            }
        }
        unsafe { MemoryContextMemAllocated(self.0.data.as_ptr(), false) >= cap }
    }
    fn mark_dict_pos(&mut self) -> Result<(), SiftError> {
        if let Some(file) = self.0.file {
            unsafe {
                BufFileTell(file.as_ptr().cast(), &mut self.0.dict_fileno, (&raw mut self.0.dict_off).cast());
            }
        }
        Ok(())
    }
    fn serialize_dicts(&mut self) -> Result<u64, SiftError> {
        unsafe {
            let p = &*self.3;
            let mut tot = 0u64;
            for (c, &d) in self.0.rd.iter().enumerate() {
                let Some(mut d) = d else { continue };
                let mut one = StringInfoDataC { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0 };
                guard(|| initStringInfo((&raw mut one).cast()))?;
                sift_cdict_serialize(d.as_mut(), Some(&*p.pol.as_ptr().add(c).cast()), 0, &mut one)?;
                let put_res = put_chunk(
                    self.0.file.map(|p| p.cast::<sift_abi::HostBufFile>().as_ref()),
                    opt_slice(one.data.cast(), one.len.max(0) as usize),
                );
                pfree(one.data.cast());
                put_res?;
                tot += (size_of::<u32>() + one.len as usize) as u64;
            }
            Ok(tot)
        }
    }
    fn reset_write_cxt(&mut self) {
        unsafe { sift_pg_base::pg::mcxt::pg_mcxt_reset(self.0.data.as_ptr()) };
        self.0.batch = None;
        self.0.rd.clear();
    }
    fn read_setup(&mut self, has_dicts: bool) -> Result<(), SiftError> {
        let file = self.0.file.ok_or_else(|| SiftError::invariant("cannot read a counting spool"))?;
        unsafe {
            let p = &mut *self.3;
            let ncols = p.str_cols.len();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.0.data.as_ptr());
            let res = (|| -> Result<(), SiftError> {
                self.0.rd = vec![None; ncols];
                if has_dicts {
                    let rc =
                        guard(|| BufFileSeek(file.as_ptr().cast(), self.0.dict_fileno, self.0.dict_off, SEEK_SET))?;
                    if rc != 0 {
                        return Err(SiftError::invariant("sift_col spool: cannot seek to the dictionaries"));
                    }
                    for (c, &is_str) in p.str_cols.iter().enumerate() {
                        if !is_str {
                            continue;
                        }
                        let mut len = 0u32;
                        guard(|| BufFileReadExact(file.as_ptr().cast(), (&raw mut len).cast(), size_of::<u32>()))?;
                        let need = (len as usize) + SIFT_COL_PAD;
                        guard(|| enlargeStringInfo((&raw mut p.scratch).cast(), need as i32))?;
                        guard(|| BufFileReadExact(file.as_ptr().cast(), p.scratch.data.cast(), len as usize))?;
                        let mut used = 0usize;
                        let mut eb = SiftErrBuf::uninit_header();
                        let d = sift_rs_cdict_parse(
                            self.0.data.as_ptr(),
                            p.scratch.data.cast(),
                            len as usize,
                            &mut used,
                            eb.as_mut_ptr(),
                        );
                        if d.is_null() {
                            return Err(SiftError::invariant("sift_col spool: a dictionary does not parse"));
                        }
                        self.0.rd[c] = NonNull::new(d);
                    }
                }
                let rc = guard(|| BufFileSeek(file.as_ptr().cast(), 0, 0, SEEK_SET))?;
                if rc != 0 {
                    return Err(SiftError::invariant("sift_col spool: cannot rewind"));
                }
                self.0.tmp = NonNull::new(
                    crate::root::pg_callbacks::mcxt_create(Some(self.0.data.as_ref()), c"sift_col spool chunk", false)?
                        .into_raw(),
                );
                Ok(())
            })();
            drop(_old_mcxt);
            res
        }
    }
    fn read_one_chunk(&mut self) -> Result<u32, SiftError> {
        let file = self.0.file.ok_or_else(|| SiftError::invariant("cannot read a counting spool"))?;
        unsafe {
            let p = &mut *self.3;
            let ncols = p.str_cols.len();
            let tmp = self.0.tmp.ok_or_else(|| SiftError::invariant("missing chunk context"))?.as_ptr();
            host_mcxt_reset(tmp)?;
            let mut len = 0u32;
            guard(|| BufFileReadExact(file.as_ptr().cast(), (&raw mut len).cast(), size_of::<u32>()))?;
            let need = len as i32 + SIFT_COL_PAD as i32;
            guard(|| enlargeStringInfo((&raw mut p.scratch).cast(), need))?;
            guard(|| BufFileReadExact(file.as_ptr().cast(), p.scratch.data.cast(), len as usize))?;
            sift_pg_base::zero::zero_slice(p.scratch.data.add(len as usize), SIFT_COL_PAD);
            let mut view = SiftCUnitViewC::default();
            if !sift_cunit_parse(p.scratch.data.cast(), len, p.sc.as_ptr(), &raw mut view) {
                return Err(SiftError::invariant("sift_col spool: a chunk does not parse"));
            }
            let mut dicts = vec![ptr::null_mut(); ncols];
            for (c, &is_str) in p.str_cols.iter().enumerate() {
                if is_str {
                    dicts[c] = self.0.rd[c].map_or_else(|| sift_cdict_create(tmp), NonNull::as_ptr);
                }
            }
            let dst = self.2.as_deref_mut().ok_or_else(|| SiftError::invariant("missing chunk destination"))?;
            sift_pg_base::host_result!(sift_rs_cunit_decode(
                &raw mut view,
                0,
                dicts.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                ptr::null(),
                dst
            ))?;
            Ok(len)
        }
    }
}
struct PlanHostDirect<'a> {
    plan: &'a mut SiftChunkPlanRs,
    rref: &'a [SiftColRowRefC],
}
impl ColSpoolHost for PlanHostDirect<'_> {
    fn layer_available(&self, alg: i32) -> bool {
        alg == c_int::from(SIFT_CC_ALG_NONE) || sift_colz_available(alg)
    }
    fn policy_set(&mut self, _layer: usize, spec: &str) -> Result<(), SiftError> {
        let mut cbuf = [0u8; 32];
        cbuf[..spec.len()].copy_from_slice(spec.as_bytes());
        let p = &mut *self.plan;
        for pol in &mut p.pol {
            let err = unsafe { sift_cc_policy_parse(cbuf.as_ptr().cast(), pol) };
            if !err.is_null() {
                return Err(SiftError::invariant("sift_col spool: the codec policy does not parse"));
            }
        }
        Ok(())
    }
    fn measure_memory(&mut self, probe_n: u32) -> Result<(usize, f64), SiftError> {
        unsafe {
            let cur = sift_cpg_mcxt_current();
            let sp = create_spool_inner(&*cur, self.plan, true)?;
            let res = (|| -> Result<(usize, f64), SiftError> {
                let s = &mut *sp;
                SpoolIo(s, &[], None, self.plan).open_batch_raw(0)?;
                let base = MemoryContextMemAllocated(s.data.as_ptr(), false);
                let b = s.batch.as_mut().ok_or_else(|| SiftError::invariant("missing probe batch"))?.as_mut();
                sift_cbatch_reserve(Some(b), probe_n)?;
                SpoolIo(s, self.rref, None, self.plan).batch_add_rows(0, probe_n)?;
                let full = MemoryContextMemAllocated(s.data.as_ptr(), false);
                Ok((base, (full - base) as f64 / f64::from(probe_n)))
            })();
            let close_res = close_spool_inner(PgRef::from_raw(sp));
            let out = res?;
            close_res?;
            Ok(out)
        }
    }
    fn price_rows(&mut self, n: u32, chunk_rows: u32, mem_cap: usize, dict_cap: usize) -> Result<u64, SiftError> {
        unsafe {
            let pr = &mut *self.plan;
            pr.chunk_rows = chunk_rows;
            pr.mem_cap = mem_cap;
            pr.dict_cap = dict_cap;
            let cur = sift_cpg_mcxt_current();
            let sp = create_spool_inner(&*cur, self.plan, true)?;
            let res = (|| -> Result<u64, SiftError> {
                let s = &mut *sp;
                sift_rs_chunkspool_add_rows(s, self.plan, &self.rref[..n as usize])?;
                sift_rs_chunkspool_seal(s, self.plan)?;
                Ok(s.state.fbytes)
            })();
            let close_res = close_spool_inner(PgRef::from_raw(sp));
            let bytes = res?;
            close_res?;
            Ok(bytes)
        }
    }
}
pub unsafe fn sift_rs_chunkplan_make(
    sc: &SiftColSchema,
    rref: &[SiftColRowRefC],
    nspools: c_int,
    share: usize,
) -> Result<Option<Box<SiftChunkPlanRs>>, SiftError> {
    let n = rref.len() as u32;
    unsafe {
        let (ncols, caller) = (sc.ncols(), sift_cpg_mcxt_current());
        let tcx = crate::common::allocset_create(caller.as_ref(), c"sift_col spool plan")?.into_raw();
        let shape = sift_cbatch_create(tcx, sc);
        let mut str_cols = vec![false; ncols];
        for (slot, &d) in str_cols.iter_mut().zip(opt_slice((&*shape).dict, ncols)) {
            *slot = !d.is_null();
        }
        let mut scratch = StringInfoDataC { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0 };
        guard(|| initStringInfo((&raw mut scratch).cast()))?;
        #[cfg(feature = "testing")]
        let (share, tlayer, tunb, tchunk) = {
            let kb = gucs::SIFT_TEST_COL_SPOOL_SHARE_KB.load(Ordering::Relaxed);
            (
                if kb > 0 { (kb as usize) * 1024 } else { share },
                gucs::SIFT_TEST_COL_SPOOL_LAYER.load(Ordering::Relaxed),
                gucs::SIFT_TEST_COL_SPOOL_UNBOUNDED.load(Ordering::Relaxed) != 0,
                gucs::SIFT_TEST_COL_SPOOL_CHUNK_ROWS.load(Ordering::Relaxed),
            )
        };
        #[cfg(not(feature = "testing"))]
        let (tlayer, tunb, tchunk) = (0, false, 0);
        let zero_pol = SiftCcPolicy::default();
        let mut plan_box = Box::new(SiftChunkPlanRs {
            sc: NonNull::from(sc),
            pol: vec![zero_pol; ncols],
            str_cols: str_cols.clone(),
            chunk_rows: 0,
            mem_cap: 0,
            dict_cap: 0,
            scratch,
            state: ChunkPlanState {
                ncols: 0,
                str_cols: Vec::new(),
                nstr: 0,
                chunk_rows: 0,
                mem_cap: 0,
                dict_cap: 0,
                row_bytes: 0.0,
                layer: 0,
            },
        });
        let built = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tcx);
            let mut host = PlanHostDirect { plan: &mut plan_box, rref };
            ChunkPlanState::build(&mut host, str_cols, n, nspools, share, CHUNK_ROWS_MAX, tlayer, tunb, tchunk)
        };
        let del_res = host_mcxt_delete(tcx);
        let built = built?;
        del_res?;
        match built {
            Some(st) => {
                plan_box.chunk_rows = st.chunk_rows;
                plan_box.mem_cap = st.mem_cap;
                plan_box.dict_cap = st.dict_cap;
                plan_box.state = st;
                #[cfg(feature = "testing")]
                {
                    gucs::SIFT_TEST_COL_SPOOL_USED_ROWS.store(plan_box.chunk_rows as i32, Ordering::Relaxed);
                }
                Ok(Some(plan_box))
            }
            None => {
                #[cfg(feature = "testing")]
                {
                    gucs::SIFT_TEST_COL_SPOOL_USED_ROWS.store(0, Ordering::Relaxed);
                }
                Ok(None)
            }
        }
    }
}
pub(crate) fn sift_rs_chunkplan_rows(p: &SiftChunkPlanRs) -> u32 {
    p.state.chunk_rows
}
pub fn sift_rs_chunkplan_row_bytes(p: &SiftChunkPlanRs) -> f64 {
    p.state.row_bytes
}
pub(crate) fn sift_rs_chunkplan_layer(p: &SiftChunkPlanRs) -> &'static str {
    match p.state.layer_name() {
        "lz4" => "lz4",
        "zstd" => "zstd",
        "none" => "none",
        _ => "cascade",
    }
}
pub(crate) fn sift_rs_chunkspool_create<'a>(
    parent: &'a HostMemCtx,
    plan: &SiftChunkPlanRs,
) -> Result<&'a mut SiftChunkSpoolRs, SiftError> {
    create_spool_inner(parent, plan, false)
}
pub(crate) fn sift_rs_chunkspool_add_rows(
    sp: &mut SiftChunkSpoolRs,
    plan: &mut SiftChunkPlanRs,
    rref: &[SiftColRowRefC],
) -> Result<(), SiftError> {
    let mut st = core::mem::replace(&mut sp.state, ChunkSpoolState::new(1, 0));
    let res = st.add_rows(&mut SpoolIo(sp, rref, None, plan), rref.len() as u32);
    sp.state = st;
    res
}
pub(crate) fn sift_rs_chunkspool_seal(sp: &mut SiftChunkSpoolRs, plan: &mut SiftChunkPlanRs) -> Result<(), SiftError> {
    let mut st = core::mem::replace(&mut sp.state, ChunkSpoolState::new(1, 0));
    let res = st.seal(&mut SpoolIo(sp, &[], None, plan));
    sp.state = st;
    res
}
#[cfg(feature = "testing")]
pub(crate) fn sift_rs_chunkspool_bytes(s: &SiftChunkSpoolRs) -> u64 {
    s.state.fbytes
}
pub(crate) fn sift_rs_chunkspool_read_into(
    sp: &mut SiftChunkSpoolRs,
    plan: &mut SiftChunkPlanRs,
    dst: &mut SiftColBatchC,
) -> Result<bool, SiftError> {
    let mut st = core::mem::replace(&mut sp.state, ChunkSpoolState::new(1, 0));
    let res = st.read_into(&mut SpoolIo(sp, &[], Some(dst), plan));
    sp.state = st;
    res
}
