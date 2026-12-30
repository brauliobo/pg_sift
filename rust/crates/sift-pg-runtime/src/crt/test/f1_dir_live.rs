use crate::crt::test::TestRelation;
use crate::crt::test::f1_dir::prelude::*;
use crate::crt::test::f1_dir::{
    BuildState, PublishArg, SIFT_WRITE_BULK, SIFT_WRITE_INIT, SIFT_WRITE_SHARED,
};
use core::ffi::c_void;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;
pub(super) fn legacy_dirty_bit_rs(l: &CSiftLiveBridge, sbidx: u32) -> CtResult<()> {
    unsafe {
        let b = 8u64 + u64::from(sbidx / 8);
        let image = SIFT_PAGE_DATA_OFFSET as u64 + b;
        let live_start = sift_abi::align::align8_u64(8 + u64::from(l.nsb).div_ceil(8));
        let row = live_start + u64::from(sbidx / 8);
        if image >= (SIFT_BLCKSZ + SIFT_PAGE_DATA_OFFSET) as u64 {
            return Ok(());
        }
        let (first, fp) = read_buf_mode_ct(l.index, l.first, 0, 0)?;
        let rblk = l.first + (b / SIFT_PAGE_PAYLOAD as u64) as u32;
        let (right, rp) = match read_buf_mode_ct(l.index, rblk, 0, PG_BUF_EXCL) {
            Ok(v) => v,
            Err(e) => {
                ReleaseBuffer(first);
                return Err(e);
            }
        };
        *rp.add(SIFT_PAGE_DATA_OFFSET + (b % SIFT_PAGE_PAYLOAD as u64) as usize) &=
            !(1u8 << (sbidx % 8));
        MarkBufferDirty(right);
        UnlockReleaseBuffer(right);
        let (hit, hp) = if image < SIFT_BLCKSZ as u64 {
            let mut cond = false;
            if let Err(e) = sift_pg_base::host_result!(crate::f1::store::host::lock_buf_op(
                first,
                PG_BUF_EXCL,
                &mut cond,
            )) {
                ReleaseBuffer(first);
                return Err(e);
            }
            (first, fp)
        } else {
            let hblk = l.first + (row / SIFT_PAGE_PAYLOAD as u64) as u32;
            match read_buf_mode_ct(l.index, hblk, 0, PG_BUF_EXCL) {
                Ok(v) => v,
                Err(e) => {
                    ReleaseBuffer(first);
                    return Err(e);
                }
            }
        };
        let off = if image < SIFT_BLCKSZ as u64 {
            image as usize
        } else {
            (image - SIFT_BLCKSZ as u64) as usize
        };
        *hp.add(off) |= 1u8 << (sbidx % 8);
        MarkBufferDirty(hit);
        UnlockReleaseBuffer(hit);
        if hit != first {
            ReleaseBuffer(first);
        }
        Ok(())
    }
}
pub(super) fn run_live_repair(fc: *mut c_void) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
        let nsb = fc_i32(fc.cast(), 1)? as u32;
        let (sb_raw, nsbs) = fc_array_raw(fc.cast(), 2)?;
        let sbs: Vec<u32> = (0..nsbs)
            .map(|i| sb_raw.cast::<i32>().add(i).read_unaligned() as u32)
            .collect();
        srf_init(fc.cast())?;
        maint_lock(idx.cast(), true)?;
        let mut l = CSiftLiveBridge {
            index: idx.cast(),
            generation: 0,
            first: 0,
            npages: 0,
            nsb,
            _pad: 0,
            nbits: u64::from(nsb),
        };
        if let Err(e) =
            sift_pg_base::host_result!(sift_rs_f1_store_new_gen(idx.cast(), &mut l.generation,))
        {
            maint_unlock(idx.cast(), true);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
        let wt = match wt_open_ct(idx.cast(), SIFT_WRITE_SHARED as u32) {
            Ok(v) => v,
            Err(e) => {
                maint_unlock(idx.cast(), true);
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
                return Err(e);
            }
        };
        sift_live_write(
            wt.cast(),
            l.generation,
            nsb,
            l.nbits,
            &mut l.first,
            &mut l.npages,
        );
        if let Err(e) = wt_finish_ct(wt) {
            maint_unlock(idx.cast(), true);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
            return Err(e);
        }
        let units: Vec<CSiftLiveUnit> = (0..nsb)
            .map(|i| CSiftLiveUnit {
                sbidx: i,
                nrows: 1,
                rank_base: u64::from(i),
            })
            .collect();
        for &sb in &sbs {
            let rank = u64::from(sb);
            sift_live_clear(&l, sb, &rank, 1);
        }
        for &sb in &sbs {
            legacy_dirty_bit_rs(&l, sb)?;
        }
        let put_stage = |name: &str, a: &CSiftLiveAudit, dr: i32| -> CtResult<()> {
            let v = [
                text_datum(name)?,
                u64::from(a.pages_damaged),
                u64::from(a.units_lost),
                a.ndead_header,
                a.cleared,
                u64::from(a.pages_written),
                dr as u64,
            ];
            let n = [false, false, false, false, false, false, dr < 0];
            srf_put(fc.cast(), &v, &n)
        };
        let lp = ptr::from_ref(&l).cast();
        let mut aud = CSiftLiveAudit::default();
        let run_pass =
            |repair: bool, stage: &str, dr: i32, aud: &mut CSiftLiveAudit| -> CtResult<()> {
                let r = if repair {
                    sift_rs_f1_live_repair(lp, opt_slice(units.as_ptr(), nsb as usize), aud)
                } else {
                    sift_rs_f1_live_audit(lp, opt_slice(units.as_ptr(), nsb as usize), aud)
                };
                if let Err(e) = r {
                    maint_unlock(idx.cast(), true);
                    let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK);
                    return Err(e);
                }
                if dr >= -1 {
                    put_stage(stage, aud, dr)?;
                }
                Ok(())
            };
        run_pass(false, "damaged", -1, &mut aud)?;
        run_pass(true, "repaired", -1, &mut aud)?;
        run_pass(false, "audit", -1, &mut aud)?;
        run_pass(true, "", -2, &mut aud)?;
        let mut dirty = vec![0u8; (nsb as usize).div_ceil(8)];
        sift_live_dirty(&l, dirty.as_mut_ptr());
        let nread: i32 = sbs
            .iter()
            .map(|&sb| i32::from((dirty[sb as usize / 8] >> (sb % 8)) & 1))
            .sum();
        put_stage("again", &aud, nread)?;
        maint_unlock(idx.cast(), true);
        close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK)
    }
}
pub(crate) fn build_cb_push(arg: *mut BuildState, val: i32) {
    unsafe { (*(arg)).vals.push(val) };
}
pub(super) unsafe extern "C" fn publish_all_cb(
    meta: *mut sift_abi::handles::SiftMetaPageData,
    dir: *mut sift_abi::handles::SiftDirectoryData,
    _extra: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let p = &*(arg.cast::<PublishArg>());
        ptr::addr_of_mut!((*meta.cast::<crate::maint::core::CMetaPageHead>()).next_gen)
            .write_unaligned(p.n as u64 + 1);
        let dir_head = dir.cast::<crate::maint::core::CDirectoryHead>();
        if p.n > 0 {
            sift_pg_base::guard::copy_opt(
                p.entries,
                ptr::addr_of_mut!((*dir_head).segs).cast::<CSiftSegEntry>(),
                p.n as usize,
            );
        }
        ptr::addr_of_mut!((*dir_head).nsegs).write_unaligned(p.n as u16);
    }
}
pub(super) fn wt_begin_meta_finish<F>(
    index: *mut sift_abi::HostRel,
    mode: u32,
    f: F,
) -> CtResult<()>
where
    F: FnOnce(*mut c_void) -> CtResult<()>,
{
    let wt = wt_open_ct(index, mode)?;
    f(wt)?;
    unsafe { pg_leaf!(TestRelation; n0: 11, p1: index, p0: wt).try_call()? };
    wt_finish_ct(wt)
}
pub(crate) fn run_test_ambuild(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *mut sift_abi::PgIndexInfo,
) -> CtResult<*mut c_void> {
    let mut bs = BuildState { vals: Vec::new() };
    let mut heap_tuples = 0.0f64;
    let mut entries = Vec::new();
    wt_begin_meta_finish(index, SIFT_WRITE_BULK as u32, |wt| {
        let ba = unsafe {
            pg_leaf!(TestRelation; n0: 17, p3: ptr::from_mut(&mut bs), p2: info, p1: index, p0: heap).try_run()?
        };
        heap_tuples = ba.i0 as f64;
        let n = bs.vals.len().min(SIFT_DIR_WIDE_MAX);
        entries.resize(n, CSiftSegEntry::default());
        for i in 0..n {
            let v = bs.vals[i];
            write_test_segment_rs(
                wt,
                (i + 1) as u64,
                i64::from(v).unsigned_abs(),
                if v < 0 { 0 } else { v as u64 + 1 },
                0,
                0,
                &mut entries[i],
            )?;
        }
        Ok(())
    })?;
    let n = entries.len();
    if n > 0 {
        let mut pub_arg = PublishArg {
            n: n as i32,
            entries: entries.as_ptr(),
        };
        let chg = CSiftDirChange {
            fn_cb: Some(publish_all_cb),
            arg: ptr::from_mut(&mut pub_arg).cast(),
            nadd: n as i32,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        sift_pg_base::host_result!(dir_update_rs(index, &chg))?;
    }
    let mut eb = SiftErrBuf::default();
    let res = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), 16, 8, true, &mut eb) }
        .cast::<f64>();
    if res.is_null() {
        return Err(sift_host::SiftError::oom("out of memory", ""));
    }
    unsafe {
        *res = heap_tuples;
        *res.add(1) = n as f64;
    }
    Ok(res.cast())
}
pub(crate) fn run_test_ambuildempty(index: *mut sift_abi::HostRel) -> CtResult<()> {
    wt_begin_meta_finish(index, SIFT_WRITE_INIT as u32, |_| Ok(()))
}
