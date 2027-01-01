//! High-level net pre-aggregate operations on `Segment`.
use crate::abi::bm::{sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_si_init};
use crate::common::zero_si;
use crate::core::SIFT_COL_UNIT_MAX_ROWS;
use crate::pagg::read::sift_cpagg_elem_cube;
use crate::pagg::types::SiftCAggC;
use crate::seg::net::{
    NET_MAGIC, NET_NONE, NET_TRAILER, NetAggC, NetHeaderC, NetUnitC, col_nwords, live_dead, net_agg, net_blob, net_has,
    net_schema_ok, net_unit, put_agg, seg_net,
};
use crate::seg::segment::Segment;
use crate::seg::{SEGMENT_PAGE_PAYLOAD_BYTES, payload_bytes, payload_pages, seg_corrupt, sift_r3_make_stringinfo};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::host_helpers::{host_free, si_append, si_reset};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
pub(crate) fn net_rollup(seg: Segment<'_>, u: u32, list: c_int) -> Result<(*const u8, u32), SiftError> {
    let (e, elen) = net_blob(seg, u, 1)?;
    if e.is_null() {
        return Ok((ptr::null(), 0));
    }
    let mut len = 0u32;
    // SAFETY: `e` holds `elen` bytes in `seg.mcxt`, and `seg.schema` is valid.
    let r = unsafe { sift_cpagg_elem_cube(seg.schema, opt_slice(e, elen as usize), elen, list, &mut len) };
    if len == u32::MAX {
        return Err(seg_corrupt(format!("The net rollups of unit {u} do not decode.")));
    }
    Ok((r, len))
}
pub(crate) fn net_uncovered(seg: Segment<'_>) -> Result<u32, SiftError> {
    let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
    let mut d = 0u32;
    for u in 0..seg.nsb {
        let ndead = live_dead(seg, u, &mut live)?;
        if ndead > 0 && !net_has(seg, u, ndead)? {
            d += 1;
        }
    }
    Ok(d)
}
pub(crate) fn net_due(seg: Segment<'_>) -> Result<bool, SiftError> {
    if !net_schema_ok(seg) {
        return Ok(false);
    }
    let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
    for u in 0..seg.nsb {
        let ndead = live_dead(seg, u, &mut live)?;
        if ndead > 0 {
            let n = seg_net(seg)?;
            // SAFETY: `n` is null or allocated in `seg.mcxt` with `seg.nsb` units.
            if n.is_null() || unsafe { opt_slice((*n).unit, seg.nsb as usize)[u as usize].ndead } != ndead {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(crate) fn net_build(seg: Segment<'_>) -> Result<*mut StringInfoDataC, SiftError> {
    let (ncols, nsb) = (seg.columns().len(), seg.nsb as usize);
    let mut units = vec![NetUnitC::default(); nsb];
    let mut aggs = vec![NetAggC::default(); ncols * nsb];
    let mut ua = vec![SiftCAggC::default(); ncols];
    let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
    let mut blobs: Vec<u8> = Vec::new();
    let mut cube = zero_si();
    let mut ecube = zero_si();
    // SAFETY: backend thread allocates scratch context and StringInfos, cleaned up on every exit.
    unsafe {
        let cur = sift_r3_mcxt_current();
        let cx = sift_r3_mcxt_create(cur, c"sift_col net unit", false)?;
        let init_res = (|| -> Result<(), SiftError> {
            sift_r3_si_init(cur, &mut cube)?;
            sift_r3_si_init(cur, &mut ecube)?;
            Ok(())
        })();
        if let Err(e) = init_res {
            pg_mcxt_delete(cx);
            host_free(cube.data);
            host_free(ecube.data);
            return Err(e);
        }
        let loop_res = (|| -> Result<(), SiftError> {
            for u in 0..nsb {
                let ndead = live_dead(seg, u as u32, &mut live)?;
                units[u].ndead = if ndead == 0 { NET_NONE } else { ndead };
                for c in 0..ncols {
                    aggs[c * nsb + u].nvals = u32::MAX;
                }
                if ndead == 0 {
                    continue;
                }
                si_reset((&raw mut cube).cast());
                si_reset((&raw mut ecube).cast());
                let ok_res = {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                    net_unit(seg, u as u32, &live, ndead, &mut cube, &mut ecube, &mut ua)
                };
                let reset_res = sift_pg_base::pg::mcxt::host_mcxt_reset(cx);
                let ok = ok_res?;
                reset_res?;
                if !ok {
                    continue;
                }
                units[u].off = blobs.len() as u64;
                units[u].len[0] = cube.len as u32;
                units[u].len[1] = ecube.len as u32;
                if cube.len > 0 {
                    blobs.extend_from_slice(crate::guard::opt_slice(cube.data.cast::<u8>(), cube.len.max(0) as usize));
                }
                if ecube.len > 0 {
                    blobs
                        .extend_from_slice(crate::guard::opt_slice(ecube.data.cast::<u8>(), ecube.len.max(0) as usize));
                }
                for (c, uac) in ua.iter().enumerate().take(ncols) {
                    aggs[c * nsb + u] = put_agg(uac);
                }
                sift_pg_base::pg::check_interrupts()?;
            }
            Ok(())
        })();
        pg_mcxt_delete(cx);
        host_free(cube.data);
        host_free(ecube.data);
        loop_res?;
        if blobs.is_empty() {
            return Ok(ptr::null_mut());
        }
        let units_off = size_of::<NetHeaderC>() as u64;
        let agg_off = units_off + (nsb as u64) * (size_of::<NetUnitC>() as u64);
        let blob_off = agg_off + (ncols as u64) * (nsb as u64) * (size_of::<NetAggC>() as u64);
        let h = NetHeaderC {
            magic: NET_MAGIC,
            nsb: nsb as u32,
            ncols: ncols as u32,
            pad: 0,
            units_off,
            agg_off,
            blob_off,
            len: blob_off + (blobs.len() as u64),
        };
        let res_si = sift_r3_make_stringinfo()?;
        for bytes in [
            crate::guard::opt_slice((&raw const h).cast::<u8>(), size_of::<NetHeaderC>()),
            crate::guard::opt_slice(units.as_ptr().cast(), size_of_val(units.as_slice())),
            crate::guard::opt_slice(aggs.as_ptr().cast(), size_of_val(aggs.as_slice())),
            &blobs,
        ] {
            si_append(res_si.cast(), bytes)?;
        }
        Ok(res_si)
    }
}
pub(crate) unsafe fn net_finish(net: *mut StringInfoDataC, at: u64) -> Result<(), SiftError> {
    unsafe {
        let cur_len = (*net).len as u64;
        let total = payload_bytes(payload_pages(cur_len + NET_TRAILER));
        let pad = (total - (cur_len + NET_TRAILER)) as usize;
        si_append(net.cast(), &vec![0u8; pad])?;
        let mut trailer = [0u8; 16];
        trailer[0..8].copy_from_slice(&u64::from(NET_MAGIC).to_ne_bytes());
        trailer[8..16].copy_from_slice(&at.to_ne_bytes());
        si_append(net.cast(), &trailer)
    }
}
pub(crate) fn net_pages(seg: Segment<'_>) -> Result<(u64, u32), SiftError> {
    let n = seg_net(seg)?;
    let npages = seg.npages();
    // SAFETY: `n` is null or allocated in `seg.mcxt`.
    let Some(nr) = (unsafe { n.as_ref() }) else {
        return Ok((payload_bytes(npages), 0));
    };
    Ok((nr.at, npages - ((nr.at / SEGMENT_PAGE_PAYLOAD_BYTES) as u32)))
}
pub(crate) fn net_verify(seg: Segment<'_>) -> Result<(), SiftError> {
    let n = seg_net(seg)?;
    if n.is_null() {
        return Ok(());
    }
    let ncols = seg.columns().len();
    let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
    let mut ua = vec![SiftCAggC::default(); ncols];
    let mut cube = zero_si();
    let mut ecube = zero_si();
    // SAFETY: backend thread initializes and frees scratch StringInfos.
    unsafe {
        let cur = sift_r3_mcxt_current();
        sift_r3_si_init(cur, &mut cube)?;
        if let Err(error) = sift_r3_si_init(cur, &mut ecube) {
            host_free(cube.data);
            return Err(error);
        }
        let res = (|| -> Result<(), SiftError> {
            for u in 0..seg.nsb {
                let ndead = live_dead(seg, u, &mut live)?;
                if !net_has(seg, u, ndead)? {
                    continue;
                }
                si_reset((&raw mut cube).cast());
                si_reset((&raw mut ecube).cast());
                if !net_unit(seg, u, &live, ndead, &mut cube, &mut ecube, &mut ua)? {
                    return Err(seg_corrupt(format!(
                        "The net pre-aggregates of unit {u} are for a unit that has none."
                    )));
                }
                for (kind, si, what) in [(0, &cube, "cube"), (1, &ecube, "rollups")] {
                    let (b, blen) = net_blob(seg, u, kind)?;
                    let same = blen == (si.len as u32)
                        && (blen == 0
                            || crate::guard::opt_slice(b, blen as usize)
                                == crate::guard::opt_slice(si.data.cast::<u8>(), blen as usize));
                    if !same {
                        return Err(seg_corrupt(format!("The net {what} of unit {u} differs from its live rows.")));
                    }
                }
                for (c, uac) in ua.iter().enumerate().take(ncols) {
                    let have = net_agg(seg, c as i32, u)?;
                    if uac.nvals == u32::MAX {
                        if have.is_some() {
                            return Err(seg_corrupt(format!(
                                "The net sums of leaf {c} in unit {u} are for a leaf that has none."
                            )));
                        }
                        continue;
                    }
                    if have.is_none_or(|h| !put_agg(&h).same_sums(&put_agg(uac))) {
                        return Err(seg_corrupt(format!(
                            "The net sums of leaf {c} in unit {u} differ from its live rows."
                        )));
                    }
                }
            }
            Ok(())
        })();
        host_free(cube.data);
        host_free(ecube.data);
        res
    }
}
