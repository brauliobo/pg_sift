use crate::crt::test::TestRelation;
use crate::crt::test::f1_dir::prelude::*;
use crate::crt::test::f1_dir::{
    BuildState, PublishArg, SIFT_WRITE_BULK, SIFT_WRITE_INIT, SIFT_WRITE_SHARED,
};
use crate::f1::store::host::StoreLock;
use core::ffi::c_void;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;
pub(super) fn legacy_dirty_bit_rs(
    l: &CSiftLiveBridge,
    sbidx: u32,
    err: &mut SiftErrBuf,
) -> CtResult<()> {
    unsafe {
        let b = 8u64 + u64::from(sbidx / 8);
        let image = SIFT_PAGE_DATA_OFFSET as u64 + b;
        let live_start = sift_abi::align::align8_u64(8 + u64::from(l.nsb).div_ceil(8));
        let row = live_start + u64::from(sbidx / 8);
        if image >= (SIFT_BLCKSZ + SIFT_PAGE_DATA_OFFSET) as u64 {
            return Ok(());
        }
        let mut first = INVALID_BUFFER;
        let (mut fp, mut cond) = (ptr::null_mut(), false);
        let st = read_buf_op(ReadBufOpArgs {
            rel: l.index,
            blk: l.first,
            read_kind: 0,
            old_buf: INVALID_BUFFER,
            lock_mode: 0,
            buf_out: &mut first,
            page_out: &mut fp,
            cond_ok: &mut cond,
            err,
        });
        st.into_result()?;
        let rblk = l.first + (b / SIFT_PAGE_PAYLOAD as u64) as u32;
        let (right, rp) =
            match crate::f1::store::host::read_buf_mode(l.index, rblk, 0, PG_BUF_EXCL, err) {
                Ok(v) => v,
                Err(st) => {
                    ReleaseBuffer(first);
                    return Err(st);
                }
            };
        *rp.add(SIFT_PAGE_DATA_OFFSET + (b % SIFT_PAGE_PAYLOAD as u64) as usize) &=
            !(1u8 << (sbidx % 8));
        MarkBufferDirty(right);
        UnlockReleaseBuffer(right);
        let (hit, hp) = if image < SIFT_BLCKSZ as u64 {
            let st = crate::f1::store::host::lock_buf_op(first, PG_BUF_EXCL, &mut cond, err);
            if !st.is_ok() {
                ReleaseBuffer(first);
                return Err(st);
            }
            (first, fp)
        } else {
            let hblk = l.first + (row / SIFT_PAGE_PAYLOAD as u64) as u32;
            match crate::f1::store::host::read_buf_mode(l.index, hblk, 0, PG_BUF_EXCL, err) {
                Ok(v) => v,
                Err(st) => {
                    ReleaseBuffer(first);
                    return Err(st);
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
pub(super) fn run_live_repair(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
        let nsb = fc_i32(fc.cast(), 1, err)? as u32;
        let (sb_raw, nsbs) = fc_array_raw(fc.cast(), 2, err)?;
        let sbs: Vec<u32> = (0..nsbs)
            .map(|i| sb_raw.cast::<i32>().add(i).read_unaligned() as u32)
            .collect();
        srf_init(fc.cast(), err)?;
        maint_lock(idx.cast(), true, err)?;
        let mut l = CSiftLiveBridge {
            index: idx.cast(),
            generation: 0,
            first: 0,
            npages: 0,
            nsb,
            _pad: 0,
            nbits: u64::from(nsb),
        };
        let st = sift_rs_f1_store_new_gen(idx.cast(), &mut l.generation, &mut *err);
        if !st.is_ok() {
            maint_unlock(idx.cast(), true);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
            return Err(st);
        }
        let wt = match crate::f1::store::host::wt_open_op(idx.cast(), SIFT_WRITE_SHARED as u32, err)
        {
            Ok(v) => v,
            Err(st) => {
                maint_unlock(idx.cast(), true);
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
                return Err(st);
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
        let st = crate::f1::store::host::wt_finish_op(wt, &mut *err);
        if !st.is_ok() {
            maint_unlock(idx.cast(), true);
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
            return Err(st);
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
            legacy_dirty_bit_rs(&l, sb, &mut *err)?;
        }
        let put_stage =
            |name: &str, a: &CSiftLiveAudit, dr: i32, eb: *mut SiftErrBuf| -> CtResult<()> {
                let v = [
                    text_datum(name, eb)?,
                    u64::from(a.pages_damaged),
                    u64::from(a.units_lost),
                    a.ndead_header,
                    a.cleared,
                    u64::from(a.pages_written),
                    dr as u64,
                ];
                let n = [false, false, false, false, false, false, dr < 0];
                srf_put(fc.cast(), &v, &n, eb)
            };
        let lp = ptr::from_ref(&l).cast();
        let mut aud = CSiftLiveAudit::default();
        let run_pass = |repair: bool,
                        stage: &str,
                        dr: i32,
                        aud: &mut CSiftLiveAudit,
                        eb: *mut SiftErrBuf|
         -> CtResult<()> {
            let st = if repair {
                crate::guard::run_ffi(eb, || {
                    sift_rs_f1_live_repair(lp, opt_slice(units.as_ptr(), nsb as usize), aud)
                })
            } else {
                crate::guard::run_ffi(eb, || {
                    sift_rs_f1_live_audit(lp, opt_slice(units.as_ptr(), nsb as usize), aud)
                })
            };
            if !st.is_ok() {
                maint_unlock(idx.cast(), true);
                let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, eb);
                return Err(st);
            }
            if dr >= -1 {
                put_stage(stage, aud, dr, eb)?;
            }
            Ok(())
        };
        run_pass(false, "damaged", -1, &mut aud, err)?;
        run_pass(true, "repaired", -1, &mut aud, err)?;
        run_pass(false, "audit", -1, &mut aud, err)?;
        run_pass(true, "", -2, &mut aud, err)?;
        let mut dirty = vec![0u8; (nsb as usize).div_ceil(8)];
        sift_live_dirty(&l, dirty.as_mut_ptr());
        let nread: i32 = sbs
            .iter()
            .map(|&sb| i32::from((dirty[sb as usize / 8] >> (sb % 8)) & 1))
            .sum();
        put_stage("again", &aud, nread, err)?;
        maint_unlock(idx.cast(), true);
        close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)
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
    err: *mut SiftErrBuf,
    f: F,
) -> CtResult<()>
where
    F: FnOnce(*mut c_void, &mut SiftErrBuf) -> CtResult<()>,
{
    let mut wa = StoreLock::default();
    wa.n0 = 11;
    wa.p0 = index.cast();
    wa.n1 = mode;
    let st = unsafe { wa.call(err) };
    st.into_result()?;
    let wt = wa.p1;
    f(wt, unsafe { &mut *err })?;
    unsafe { pg_leaf!(TestRelation; n0: 11, p1: index, p0: wt).call_checked(err)? };
    let mut fa = StoreLock::default();
    fa.n0 = 9;
    fa.p0 = wt;
    let st = unsafe { fa.call(err) };
    if st.is_ok() { Ok(()) } else { Err(st) }
}
pub(crate) fn run_test_ambuild(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *mut sift_abi::PgIndexInfo,
    err: *mut SiftErrBuf,
) -> CtResult<*mut c_void> {
    let mut bs = BuildState { vals: Vec::new() };
    let mut heap_tuples = 0.0f64;
    let mut entries = Vec::new();
    wt_begin_meta_finish(index, SIFT_WRITE_BULK as u32, err, |wt, eb| {
        let ba = unsafe {
            pg_leaf!(TestRelation; n0: 17, p3: ptr::from_mut(&mut bs), p2: info, p1: index, p0: heap).call_checked(eb)?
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
                eb,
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
        let st = dir_update_rs(index, &chg, err);
        st.into_result()?;
    }
    let res = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), 16, 8, true, err) }
        .cast::<f64>();
    if res.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    unsafe {
        *res = heap_tuples;
        *res.add(1) = n as f64;
    }
    Ok(res.cast())
}
pub(crate) fn run_test_ambuildempty(
    index: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> CtResult<()> {
    wt_begin_meta_finish(index, SIFT_WRITE_INIT as u32, err, |_, _| Ok(()))
}
