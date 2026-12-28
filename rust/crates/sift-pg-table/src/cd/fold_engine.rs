use crate::cd::compact::{
    CSiftColDeltaHorizon, sift_col_delta_pass_begin, sift_col_delta_pass_class,
    sift_col_delta_pass_end,
};
use crate::cd::fold::CFoldDensity;
use crate::cd::fold_idx::{SiftRsFoldIdx, sift_rs_fold_idx_add};
use crate::cd::trail::{
    SiftRsTrailInfoArgs, SiftRsTrailReadPageArgs, TrailReadBlkTryFn, sift_rs_trail_info,
    sift_rs_trail_page_meta, sift_rs_trail_read_page,
};
use crate::common::SIFT_CDC_FOLD;
use crate::common::{host_call, host_err, init_page_recs};
use crate::host::{sift_col_delta_decode_col, sift_col_delta_recs_next};
use crate::host_helpers::host_alloc;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;
use sift_pg_base::abi::consts_shared::SIFT_CDCOL_GROUP_REPLACE;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch as FmPatch;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f2::col_delta::fold_engine::{self, FoldSession, GcPassHost, run_gc_pass};
use sift_table_f2::col_delta::watch_exec::cd_record_cut;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartDensityIn {
    pub part_gen: u64,
    pub nbytes: u64,
    pub is_remote: bool,
}
unsafe fn walk_folded_trail_recs(
    trail: *mut c_void,
    npages: c_int,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: &CSiftColDeltaHorizon,
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
    why_out: &mut *const c_char,
    mut on_page: impl FnMut() -> Result<(), SiftError>,
    mut on_fold: impl FnMut(
        c_int,
        u32,
        &[u8],
        *const u8,
        *const u8,
        &SiftColDeltaEntryHdr,
    ) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let pass = sift_col_delta_pass_begin(gens, ngens, live, nlive, hz, u32::MAX);
        let res: Result<(), SiftError> = (|| {
            for i in 0..npages {
                on_page()?;
                let (mut pg, mut nrec, mut fs, mut why): (*const c_char, u32, u32, *const c_char) =
                    (ptr::null(), 0, 0, ptr::null());
                host_call(|eb| {
                    crate::guard::run_ffi(eb, || {
                        sift_rs_trail_read_page(SiftRsTrailReadPageArgs {
                            ptr: trail.cast(),
                            idx: i,
                            read_fn,
                            read_ctx,
                            page_out: &mut pg,
                            nrec_out: &mut nrec,
                            first_seq_out: &mut fs,
                            why_out: &mut why,
                        })
                    })
                })?;
                if !why.is_null() {
                    *why_out = why;
                    return Ok(());
                }
                let (page_bytes, mut recs) = init_page_recs(pg, false);
                let (mut rec_ptr, mut h) = (ptr::null(), SiftColDeltaEntryHdr::default());
                let (mut left, mut seq) = (nrec, fs);
                while left > 0 && sift_col_delta_recs_next(&mut recs, &mut rec_ptr, &mut h) {
                    left -= 1;
                    let (mut strip, mut fx) = (false, 0u64);
                    let cls =
                        sift_col_delta_pass_class(&mut *pass, rec_ptr, seq, &mut strip, &mut fx);
                    if cls == SIFT_CDC_FOLD {
                        on_fold(i, seq, page_bytes, pg.cast::<u8>(), rec_ptr, &h)?;
                    }
                    seq = seq.wrapping_add(1);
                }
            }
            Ok(())
        })();
        sift_col_delta_pass_end(pass);
        res
    }
}
#[derive(Debug)]
pub struct SiftRsCdfoFoldGensCollectArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub trail: *mut c_void,
    pub parts: &'a0 [CPartDensityIn],
    pub nparts: c_int,
    pub hz: &'a1 CSiftColDeltaHorizon,
    pub read_fn: TrailReadBlkTryFn,
    pub read_ctx: *mut c_void,
    pub rank_out: &'a2 mut *mut CFoldDensity,
    pub nrank_out: &'a3 mut c_int,
    pub why_out: &'a4 mut *const c_char,
}
pub unsafe fn sift_rs_cdfo_fold_gens_collect(
    SiftRsCdfoFoldGensCollectArgs {
        trail,
        parts,
        nparts,
        hz,
        read_fn,
        read_ctx,
        rank_out,
        nrank_out,
        why_out,
    }: SiftRsCdfoFoldGensCollectArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let np = nparts.max(0) as usize;
        let part_in: Vec<(u64, u64, bool)> = {
            *why_out = ptr::null();
            *rank_out = ptr::null_mut();
            *nrank_out = 0;
            parts
                .iter()
                .map(|p| (p.part_gen, p.nbytes, p.is_remote))
                .collect()
        };
        let (live, mut rank) = fold_engine::init_fold_density(&part_in);
        let mut npages: c_int = 0;
        {
            sift_rs_trail_info(SiftRsTrailInfoArgs {
                ptr: trail.cast_const().cast(),
                npages_out: &mut npages,
                ndir_out: ptr::null_mut(),
                from_out: ptr::null_mut(),
                nrecords_out: ptr::null_mut(),
                head_gen_out: ptr::null_mut(),
                min_xid_out: ptr::null_mut(),
                prefix_held_out: ptr::null_mut(),
            });
            walk_folded_trail_recs(
                trail,
                npages,
                live.as_ptr(),
                live.len() as i32,
                live.as_ptr(),
                live.len() as i32,
                hz,
                read_fn,
                read_ctx,
                why_out,
                || Ok(()),
                |_i, _seq, _pg, _base, _rec, h| {
                    let is_remap = (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0 && h.ncols == 1;
                    fold_engine::record_fold_density(
                        &live,
                        &mut rank,
                        h.part_gen,
                        is_remap,
                        u64::from(h.rec_bytes),
                    );
                    Ok(())
                },
            )?;
            if !(*why_out).is_null() {
                return Ok(());
            }
            let buf = host_alloc(
                ptr::null_mut(),
                np.max(1) * size_of::<CFoldDensity>(),
                8,
                true,
            )
            .cast::<CFoldDensity>();
            if buf.is_null() {
                return Err(SiftError::oom(
                    "out of memory allocating fold density array",
                    String::new(),
                ));
            }
            for (d, s) in opt_slice_mut(buf, np).iter_mut().zip(rank.iter().take(np)) {
                *d = CFoldDensity {
                    part_gen: s.part_gen,
                    bytes: s.bytes,
                    patches: s.patches,
                    remaps: s.remaps,
                };
            }
            *rank_out = buf;
            *nrank_out = np as i32;
        }
        Ok(())
    }
}
pub type FoldOpenHookFn = unsafe fn(
    ctx: *mut c_void,
    is_pace: bool,
    patch: *const FmPatch,
    attnum: i16,
    leaf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[derive(Debug)]
pub struct SiftRsFoldOpenScanArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub trail: *mut c_void,
    pub gens: *const u64,
    pub ngens: c_int,
    pub live: *const u64,
    pub nlive: c_int,
    pub hz: &'a0 CSiftColDeltaHorizon,
    pub idx: *mut SiftRsFoldIdx,
    pub folded_leaf: *mut bool,
    pub ncols: c_int,
    pub read_fn: TrailReadBlkTryFn,
    pub read_ctx: *mut c_void,
    pub hook_fn: FoldOpenHookFn,
    pub hook_ctx: *mut c_void,
    pub has_folds_out: &'a1 mut bool,
    pub delta_cut_out: &'a2 mut u64,
    pub nrecords_out: &'a3 mut u32,
    pub why_out: &'a4 mut *const c_char,
}
pub unsafe fn sift_rs_fold_open_scan(
    SiftRsFoldOpenScanArgs {
        trail,
        gens,
        ngens,
        live,
        nlive,
        hz,
        idx,
        folded_leaf,
        ncols,
        read_fn,
        read_ctx,
        hook_fn,
        hook_ctx,
        has_folds_out,
        delta_cut_out,
        nrecords_out,
        why_out,
    }: SiftRsFoldOpenScanArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (gen_slice, leaf_slice) = {
            *why_out = ptr::null();
            (
                opt_slice(gens, ngens.max(0) as usize),
                opt_slice_mut(folded_leaf, ncols.max(0) as usize),
            )
        };
        let mut sess = FoldSession::new(gen_slice, leaf_slice.len());
        let (mut npages, mut total_nrec, mut head_gen): (c_int, u32, u64) = (0, 0, 0);
        {
            sift_rs_trail_info(SiftRsTrailInfoArgs {
                ptr: trail.cast_const().cast(),
                npages_out: &mut npages,
                ndir_out: ptr::null_mut(),
                from_out: ptr::null_mut(),
                nrecords_out: &mut total_nrec,
                head_gen_out: &mut head_gen,
                min_xid_out: ptr::null_mut(),
                prefix_held_out: ptr::null_mut(),
            });
            walk_folded_trail_recs(
                trail,
                npages,
                gens,
                ngens,
                live,
                nlive,
                hz,
                read_fn,
                read_ctx,
                why_out,
                || {
                    let mut dummy_leaf: c_int = -1;
                    let mut eb = SiftErrBuf::default();
                    let st = hook_fn(hook_ctx, true, ptr::null(), 0, &mut dummy_leaf, &mut eb);
                    if st != SiftStatus::Ok {
                        Err(host_err(st, &eb))
                    } else {
                        Ok(())
                    }
                },
                |i, seq, page_bytes, base, rec_ptr, h| {
                    let end = rec_ptr.add(usize::from(h.rec_bytes));
                    let end_off = (end as usize).saturating_sub(base as usize);
                    sess.note_fold_cut(cd_record_cut(page_bytes, end_off));
                    let gidx = sess.gen_index(h.part_gen) as i32;
                    sift_rs_fold_idx_add(idx, gidx, i, seq, h.part_gen, h.granule_id, h.ncols);
                    let mut p = rec_ptr.add(size_of::<SiftColDeltaEntryHdr>());
                    let mut eb = SiftErrBuf::default();
                    for _ in 0..h.ncols {
                        let mut pt = sift_pg_base::abi::sift_types::CSiftColDeltaPatch::default();
                        p = sift_col_delta_decode_col(p, end, &mut pt);
                        if p.is_null() {
                            break;
                        }
                        let mut lf: c_int = -1;
                        let st = if (pt.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                            hook_fn(hook_ctx, false, &pt, pt.attnum, &mut lf, &mut eb)
                        } else {
                            hook_fn(hook_ctx, false, ptr::null(), pt.attnum, &mut lf, &mut eb)
                        };
                        if st != SiftStatus::Ok {
                            return Err(host_err(st, &eb));
                        }
                        if lf >= 0 && (lf as usize) < leaf_slice.len() {
                            leaf_slice[lf as usize] = true;
                        }
                    }
                    Ok(())
                },
            )?;
            if !(*why_out).is_null() {
                return Ok(());
            }
            let mut last_nrec = 0u32;
            if npages > 0 {
                sift_rs_trail_page_meta(trail.cast_const().cast(), npages - 1, &mut last_nrec);
            }
            sess.finalize_open(npages.max(0) as usize, total_nrec, head_gen, last_nrec);
            *has_folds_out = sess.has_folds;
            *delta_cut_out = sess.delta_cut;
            *nrecords_out = sess.nrecords;
        }
        Ok(())
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGcOpArg {
    pub flag: bool,
    pub u32_a: u32,
    pub u32_b: u32,
    pub u64_a: u64,
    pub i32_a: c_int,
    pub i32_b: c_int,
}
pub type GcOpFn =
    unsafe fn(ctx: *mut c_void, op: c_int, arg: *mut CGcOpArg, err: *mut SiftErrBuf) -> SiftStatus;
struct PgGcHost {
    ctx: *mut c_void,
    op_fn: GcOpFn,
}
impl PgGcHost {
    #[inline]
    fn call(&self, op: c_int, arg: &mut CGcOpArg) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        let st = unsafe { (self.op_fn)(self.ctx, op, arg, &mut eb) };
        if st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(host_err(st, &eb))
        }
    }
}
impl GcPassHost for PgGcHost {
    fn try_lock_compact(&mut self) -> Result<bool, SiftError> {
        let mut a = CGcOpArg::default();
        self.call(1, &mut a)?;
        Ok(a.flag)
    }
    fn lock_change(&mut self) -> Result<(), SiftError> {
        self.call(2, &mut CGcOpArg::default())
    }
    fn unlock_both(&mut self) {
        let _ = self.call(3, &mut CGcOpArg::default());
    }
    fn open_trail(&mut self) -> Result<bool, SiftError> {
        let mut a = CGcOpArg::default();
        self.call(4, &mut a)?;
        Ok(a.flag)
    }
    fn close_trail(&mut self) {
        let _ = self.call(5, &mut CGcOpArg::default());
    }
    fn build_plan(&mut self) -> Result<(u32, u64, u32), SiftError> {
        let mut a = CGcOpArg::default();
        self.call(6, &mut a)?;
        Ok((a.u32_a, a.u64_a, a.u32_b))
    }
    fn free_plan(&mut self) {
        let _ = self.call(7, &mut CGcOpArg::default());
    }
    fn commit_drop_chain(&mut self) -> Result<(), SiftError> {
        self.call(8, &mut CGcOpArg::default())
    }
    fn replace_full(&mut self) -> Result<(), SiftError> {
        self.call(9, &mut CGcOpArg::default())
    }
    fn prepare_shrink_segment(&mut self) -> Result<Option<(i32, i32)>, SiftError> {
        let mut a = CGcOpArg::default();
        self.call(10, &mut a)?;
        Ok(if a.flag {
            Some((a.i32_a, a.i32_b))
        } else {
            None
        })
    }
    fn replace_shrunk(&mut self) -> Result<(), SiftError> {
        self.call(11, &mut CGcOpArg::default())
    }
    fn xlog_pages_written(&self) -> u64 {
        let mut a = CGcOpArg::default();
        let _ = self.call(12, &mut a);
        a.u64_a
    }
}
pub unsafe fn sift_rs_cdfo_gc_run(
    ctx: *mut c_void,
    op_fn: GcOpFn,
    gone_out: &mut bool,
    bytes_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut host = PgGcHost { ctx, op_fn };
    let (gone, bytes) = run_gc_pass(&mut host)?;
    *gone_out = gone;
    *bytes_out = bytes;
    Ok(())
}
