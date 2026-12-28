use super::scan::{CF1IndexDelItem, CF1ScanIo, F1ScanOp, PgF1ScanHost, call_io};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_table_f1::scan_engine::{
    F1IndexDelItem, F1ScanEngine, run_build_chain, run_fetch_visible, run_get_latest_tid,
    run_index_delete_tuples,
};
pub(crate) unsafe fn sift_rs_f1_scan_analyze_blk(
    rs: *mut F1ScanEngine,
    scan: *mut sift_abi::HostIndexScan,
) -> Result<(), SiftError> {
    let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
    let mut host = PgF1ScanHost {
        scan: scan.cast(),
        slot: ptr::null_mut(),
        extra: ptr::null_mut(),
    };
    eng.analyze_next_block(&mut host)
}
pub(crate) unsafe fn sift_rs_f1_scan_analyze_tup(
    rs: *mut F1ScanEngine,
    scan: *mut sift_abi::HostIndexScan,
    slot: *mut sift_abi::HostSlot,
    liverows: *mut f64,
    deadrows: *mut f64,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (eng, lv, dd) = (
            &mut *rs.cast::<F1ScanEngine>(),
            &mut *liverows,
            &mut *deadrows,
        );
        let mut host = PgF1ScanHost {
            scan: scan.cast(),
            slot,
            extra: ptr::null_mut(),
        };
        let found = eng.analyze_next_tuple(&mut host, lv, dd)?;
        *found_out = found;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_fetch_visible(
    ctx: *mut c_void,
    start_key: u64,
    chain: bool,
    found_out: &mut bool,
    all_dead_out: *mut bool,
) -> Result<(), SiftError> {
    let (found, dead) = run_fetch_visible::<SiftError>(start_key, chain, |cur, ch| {
        let mut io = CF1ScanIo {
            a: cur,
            b1: ch,
            ..Default::default()
        };
        call_io(ctx, F1ScanOp::FetchVisStep as i32, &mut io)?;
        Ok((io.b0, io.b1, (io.b != 0).then_some(io.b)))
    })?;
    unsafe {
        *found_out = found;
        sift_pg_base::guard::write_opt(all_dead_out, dead);
    }
    Ok(())
}
pub(crate) fn sift_rs_f1_latest_tid(
    ctx: *mut c_void,
    key: u64,
    out_key: &mut u64,
) -> Result<(), SiftError> {
    let latest = run_get_latest_tid::<SiftError>(key, |cur| {
        let mut io = CF1ScanIo {
            a: cur,
            ..Default::default()
        };
        call_io(ctx, F1ScanOp::LatestTidStep as i32, &mut io)?;
        Ok(io.b0.then_some(io.b))
    })?;
    *out_key = latest;
    Ok(())
}
pub(crate) fn sift_rs_f1_index_delete_tuples(
    ctx: *mut c_void,
    bottomup: bool,
    bottomup_freespace: c_int,
    items: &mut [CF1IndexDelItem],

    final_out: &mut c_int,
    horizon_out: &mut u32,
) -> Result<(), SiftError> {
    let slice = items;
    let mut vec: Vec<F1IndexDelItem> = slice
        .iter()
        .map(|d| F1IndexDelItem {
            key: d.key,
            id: d.id,
            freespace: d.freespace,
            knowndeletable: d.knowndeletable,
        })
        .collect();
    let (final_n, horizon) =
        run_index_delete_tuples::<SiftError>(bottomup, bottomup_freespace, &mut vec, |key, bu| {
            let mut io = CF1ScanIo {
                a: key,
                b1: bu,
                ..Default::default()
            };
            call_io(ctx, F1ScanOp::IndexDelCheck as i32, &mut io)?;
            Ok((io.b0, io.u0))
        })?;
    for (dst, src) in slice.iter_mut().zip(&vec) {
        dst.key = src.key;
        dst.id = src.id;
        dst.freespace = src.freespace;
        dst.knowndeletable = src.knowndeletable;
    }
    *final_out = final_n as i32;
    *horizon_out = horizon;
    Ok(())
}
pub(crate) fn sift_rs_f1_build_chain(
    ctx: *mut c_void,
    start_key: u64,
    kind_out: &mut c_int,
    root_out: &mut u64,
    last_out: &mut u64,
    verdict_out: &mut c_int,
    broken_out: &mut bool,
) -> Result<(), SiftError> {
    let (kind, root, last, verdict, broken) = run_build_chain::<SiftError>(
        start_key,
        |k| {
            let mut io = CF1ScanIo {
                a: k,
                ..Default::default()
            };
            call_io(ctx, F1ScanOp::BuildChainRoot as i32, &mut io)?;
            if io.i0 == 0 {
                Ok(Ok(None))
            } else if io.i0 == 1 {
                Ok(Err(()))
            } else {
                Ok(Ok(Some(io.b)))
            }
        },
        |k, is_first| {
            let mut io = CF1ScanIo {
                a: k,
                b1: is_first,
                ..Default::default()
            };
            call_io(ctx, F1ScanOp::BuildChainEval as i32, &mut io)?;
            Ok((io.i0, io.b0.then_some(io.b)))
        },
    )?;
    *kind_out = kind;
    *root_out = root;
    *last_out = last;
    *verdict_out = verdict;
    *broken_out = broken;
    Ok(())
}
