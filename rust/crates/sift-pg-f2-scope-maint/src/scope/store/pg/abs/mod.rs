use sift_pg_base::zero::FromZeros;
pub mod rowbuf;
pub mod skip;
pub(crate) use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
use crate::f2::cube::abi::SiftScopeAbsorbedCellC;
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::pg::part_manifest::sift_pg_w5a_part_granule_dir;
use crate::scope::store::pg::phase_stats::{
    sift_pg_manifest_read_parts, sift_pg_scope_njournals, sift_pg_scope_spec_at,
};
use crate::scope::store::pg::{host_try_copy, sift_f2s_phase_visit};
use crate::scope::store::structs::{CScopeDv, CScopeDvGran};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry, CXidHorizonCache};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_f2_storage::host::SiftScopeMetaC;
pub(crate) const MAX_POINT_ROWS: u32 = sift_pg_base::abi::consts_shared::SIFT_POINT_ROWS_MAX as u32;
pub(crate) use crate::f2::consts::{COL_CMP_GE, COL_CMP_IN, COL_CMP_LE};
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct DvXmaxEntry {
    pub(crate) xmax: u32,
    pub(crate) cmax: u32,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct AbsFindCtx {
    pub(crate) gens: *const u64,
    pub(crate) n: u32,
    pub(crate) descs: *mut CSiftPartDesc,
    pub(crate) pids: *mut u32,
    pub(crate) found: *mut bool,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct L0HeapRef {
    pub(crate) ctid_hi: u16,
    pub(crate) ctid_lo: u16,
    pub(crate) ctid_pos: u16,
    pub(crate) _pad: u16,
    pub(crate) xmin: u32,
}
#[repr(C)]
pub(crate) struct RowBufWritable {
    pub(crate) ncols: i32,
    pub(crate) kinds: *mut c_void,
    pub(crate) n: i32,
    pub(crate) max: i32,
    pub(crate) tid: *mut u64,
    pub(crate) xmin: *mut u32,
    pub(crate) cmin: *mut u32,
    pub(crate) subxid: *mut u32,
    pub(crate) keys: *mut c_void,
    pub(crate) i: *mut *mut i64,
    pub(crate) f: *mut *mut f64,
    pub(crate) s: *mut *mut *const c_char,
    pub(crate) slen: *mut *mut u32,
    pub(crate) isnull: *mut *mut bool,
    pub(crate) tag: *mut *mut u8,
    pub(crate) xpay: *mut *mut *const c_char,
    pub(crate) xplen: *mut *mut u32,
    pub(crate) parent: *mut i16,
    pub(crate) ngroups: i16,
    pub(crate) _pad: [u8; 6],
    pub(crate) groups: *mut i16,
    pub(crate) child_off: *mut i16,
    pub(crate) children: *mut i16,
    pub(crate) estart: *mut *mut u32,
    pub(crate) nelem: *mut u32,
}
/* ---- Absorb / Horizon / DV / Col-Delta Orchestration ---- */
pub(crate) unsafe fn sift_pg_xid_horizon_settled_batch(
    hz_u64: u64,
    dg: *const CScopeDvGran,
    settled_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
            crate::host::sift_xid_horizon_init(
                &mut hc,
                sift_pg_core::sys::common::CFullTransactionId { value: hz_u64 },
            );
            let g = &*dg;
            let xmax = g.xmax.cast::<DvXmaxEntry>();
            for i in 0..g.ndead.max(0) as usize {
                let settled = xmax.is_null()
                    || (*xmax.add(i)).xmax == 0
                    || crate::host::sift_xid_horizon_status(&mut hc, (*xmax.add(i)).xmax) == 1;
                *settled_out.add(i) = settled;
            }
        })
    })
}
pub unsafe extern "C" fn sift_rs_f2b_abs_find_cb(
    base: *mut sift_abi::HostRel,
    entry: *const CSiftPartitionEntry,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let c = &*(arg.cast::<AbsFindCtx>());
        let (mut parts, mut np) = (ptr::null_mut(), 0i32);
        {
            sift_pg_base::pg::frame::pg_rs_call(base.cast(), |eb| {
                crate::status_of(
                    eb,
                    sift_pg_manifest_read_parts(base.cast(), entry, &mut parts, &mut np),
                )
            });
            sift_f2s_phase_visit(116);
            let pid = (*entry).part_id as u32;
            for &pj in sift_pg_base::guard::opt_slice(parts, np.max(0) as usize) {
                for i in 0..c.n as usize {
                    if *c.gens.add(i) == pj.part_gen {
                        *c.descs.add(i) = pj;
                        *c.pids.add(i) = pid;
                        *c.found.add(i) = true;
                    }
                }
            }
            sift_pg_base::guard::free_opt(parts);
        }
        false
    }
}
pub(crate) unsafe fn sift_pg_manifest_find_part_descs(
    base: *mut sift_abi::HostRel,
    gens: *const u64,
    ngen: u32,
    descs_out: *mut CSiftPartDesc,
    pids_out: *mut u32,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut ctx = AbsFindCtx {
            gens,
            n: ngen,
            descs: descs_out,
            pids: pids_out,
            found: found_out,
        };
        unsafe {
            crate::scope::store::pg::access::sift_f2s_pg_manifest_any_partition(
                base,
                (&raw mut ctx).cast(),
                err,
            )
        }
    })
}
pub(crate) unsafe fn sift_pg_dv_read_for_part(
    base: *mut sift_abi::HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dv_out: &mut *mut CScopeDv,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *dv_out = ptr::null_mut();
        if (*d).dv_blk == INVALID_BLOCK_NUMBER {
            return SiftStatus::Ok;
        }
        let mut dir = ptr::null();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_w5a_part_granule_dir(base.cast(), part, &mut dir)
        ));
        let ng = ((*(part)).hdr.ngranules) as usize;
        let mut grows = vec![0u16; ng.max(1)];
        for (g, slot) in grows.iter_mut().enumerate().take(ng) {
            *slot = (*dir.add(g)).nrows;
        }
        let grows_ptr = grows.as_ptr();
        let st2 = host_try_copy(err, || {
            *dv_out = crate::host::sift_dv_read(base.cast(), d.cast(), part_id, grows_ptr).cast()
        });
        drop(grows);
        st2
    })
}
pub(crate) unsafe fn sift_pg_gran_counted_check(
    cells: *const SiftScopeAbsorbedCellC,
    nc: u32,
    gm: *const c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        *ok_out = false;
        if nc == 0 {
            return SiftStatus::Ok;
        }
        let mut it = [0u64; 9]; // SiftColDeltaPatchIter (72 bytes)
        crate::try_status!(unsafe {
            crate::status_of(err, crate::scope::store::pg::pg_cd_iter_init(&mut it, gm))
        });
        let mut k = 0u32;
        let mut ok = true;
        while ok {
            let (row, attnum, flags, val) = match unsafe { next_non_remap_patch(&mut it, err) } {
                Ok(Some(patch)) => patch,
                Ok(None) => break,
                Err(st) => return st,
            };
            if k == nc {
                ok = false;
            } else {
                let cell = unsafe { &*cells.add(k as usize) };
                if cell.attnum != attnum
                    || cell.row != row
                    || cell.flags != flags
                    || cell.val != val
                {
                    ok = false;
                } else {
                    k += 1;
                }
            }
        }
        *ok_out = ok && k == nc;
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_deltas_unread_part(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    ver: u64,
    seen_u64: u64,
    hz_u64: u64,
    bloom: u64,
    unread_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *unread_out = false;
        sift_f2s_phase_visit(117);
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        let st = host_try_copy(err, || {
            crate::host::sift_part_tail_read(rel, e.cast(), &raw mut tv);
        });
        if st != SiftStatus::Ok || !tv.has_col_delta {
            return st;
        }
        let pid = (*e).part_id as u32;
        let mut ha_u3: u64 = 0;
        crate::try_status!(
            crate::scope::store::pg::storage::sift_f2s_pg_col_delta_data_head(
                rel.cast(),
                (&raw const tv).cast_mut().cast(),
                u64::from(pid),
                ver,
                &raw mut ha_u3,
                err,
            )
        );
        let mut blk = ha_u3 as u32;
        while blk != INVALID_BLOCK_NUMBER {
            let pa = match {
                let mut result_u4: u64 = 0;
                let mut result_u5: u64 = 0;
                let mut result_u6: u64 = 0;
                let mut result_u7: u64 = 0;
                crate::check_status(
                    crate::scope::store::pg::storage::sift_f2s_pg_col_delta_disk_reader(
                        rel.cast(),
                        u64::from(pid),
                        ver,
                        u64::from(blk),
                        &raw mut result_u4,
                        &raw mut result_u5,
                        &raw mut result_u6,
                        &raw mut result_u7,
                        err,
                    ),
                )
                .map(|()| (result_u4, result_u5, result_u6, result_u7))
            } {
                Ok(a) => a,
                Err(st3) => return st3,
            };
            let min_xid = pa.0;
            let max_xid = pa.1;
            let p_bloom = pa.2;
            let prev_blk = pa.3 as u32;
            if seen_u64 != 0 && max_xid < seen_u64 {
                break;
            }
            if (p_bloom & bloom) != 0 && min_xid < hz_u64 {
                *unread_out = true;
                break;
            }
            blk = prev_blk;
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_cd_settled_part_map(
    rel: *mut HostRel,
    pe: *const CSiftPartitionEntry,
    mr_ver: u64,
    part_gen: u64,
    ng: u32,
    hz_u64: u64,
    map_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *map_out = ptr::null_mut();
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        let mut chain: crate::shared::CSiftColDeltaChain = FromZeros::new_zeroed();
        let mut read_ok = false;
        let st = host_try_copy(err, || {
            crate::host::sift_part_tail_read(rel, pe.cast(), &raw mut tv);
            if tv.has_col_delta {
                let mut prune: crate::shared::CSiftColDeltaPrune = FromZeros::new_zeroed();
                prune.part_gen = part_gen;
                read_ok = crate::host::sift_col_delta_read_captured_chain(
                    rel.cast(),
                    pe.cast(),
                    (&raw const tv).cast(),
                    mr_ver,
                    &prune,
                    &raw mut chain,
                );
            }
        });
        if st != SiftStatus::Ok || !read_ok {
            return st;
        }
        let mut a_p2 = core::ptr::null_mut();
        let st2 = crate::scope::store::pg::storage::sift_f2s_pg_palloc(
            rel.cast(),
            (&raw const chain).cast_mut().cast(),
            part_gen,
            u64::from(ng),
            hz_u64,
            &raw mut a_p2,
            err,
        );
        *map_out = a_p2.cast();
        st2
    })
}
pub(crate) unsafe fn sift_pg_cd_gran_cells(
    map: *const c_void,
    g: u32,
    cells_out: &mut *mut SiftScopeAbsorbedCellC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *cells_out = ptr::null_mut();
        *n_out = 0;
        let mut it = [0u64; 9];
        let st = host_try_copy(err, || {
            let gm = crate::host::sift_col_delta_gran_map(map.cast(), g);
            crate::host::sift_col_delta_patches_all(it.as_mut_ptr().cast(), gm);
        });
        sift_pg_base::try_status!(st);
        let mut tmp = Vec::<SiftScopeAbsorbedCellC>::new();
        while let Some((row, attnum, flags, val)) = match next_non_remap_patch(&mut it, err) {
            Ok(v) => v,
            Err(st) => return st,
        } {
            tmp.push(SiftScopeAbsorbedCellC {
                granule: g,
                row,
                attnum,
                flags,
                pad: [0; 7],
                val,
            });
        }
        crate::status_of(
            err,
            crate::scope::store::pg::pg_copy_slice_out(&tmp, cells_out, n_out),
        )
    })
}
unsafe fn cd_patch_next_raw(
    it: &mut [u64; 9],
    err: *mut SiftErrBuf,
) -> Result<Option<(i64, u64, u64, u64)>, SiftStatus> {
    let (mut a_i0, mut a_p1, mut a_u1, mut a_u2, mut a_u3) =
        (0i64, core::ptr::null_mut(), 0u64, 0u64, 0u64);
    crate::check_status(unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_col_delta_patch_next(
            it.as_mut_ptr().cast(),
            &raw mut a_i0,
            &raw mut a_p1,
            &raw mut a_u1,
            &raw mut a_u2,
            &raw mut a_u3,
            err,
        )
    })?;
    Ok((!a_p1.is_null()).then_some((a_i0, a_u1, a_u2, a_u3)))
}
unsafe fn next_non_remap_patch(
    it: &mut [u64; 9],
    err: &mut SiftErrBuf,
) -> Result<Option<(u16, i16, u8, i64)>, SiftStatus> {
    loop {
        let Some((a_i0, a_u1, a_u2, a_u3)) = (unsafe { cd_patch_next_raw(it, err) })? else {
            return Ok(None);
        };
        if a_i0 as i16 != SIFT_CD_ATT_TID_REMAP {
            return Ok(Some((a_u1 as u16, a_i0 as i16, a_u2 as u8, a_u3 as i64)));
        }
    }
}
pub(crate) unsafe fn sift_pg_pair_edits_count(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            *n_out = u32::MAX;
            let spec = sift_pg_scope_spec_at(rel, ord);
            let nj = sift_pg_scope_njournals(spec.cast()).clamp(0, 3) as usize;
            let mut stamp = [[0u8; 24]; 3];
            let meta = &*m.cast::<crate::f2::cube::abi::SiftScopeMetaC>();
            for j in 0..nj {
                stamp[j] = meta.hdr.stamps[j];
            }
            let mut va_i1: i64 = 0;
            let st = crate::scope::store::pg::storage::sift_f2s_pg_scope_vouch(
                i64::from(ord),
                rel.cast(),
                stamp.as_ptr().cast_mut().cast(),
                snap,
                &raw mut va_i1,
                err,
            );
            if st != SiftStatus::Ok || va_i1 != 0 {
                return st;
            }
            let mut ch: crate::scope::store::twohop_rt::CConnKeysFull = FromZeros::new_zeroed();
            let mut ca_i1: i64 = 0; // SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS
            let st2 = crate::scope::store::pg::storage::sift_f2s_pg_scope_changed(
                i64::from(ord),
                rel.cast(),
                stamp.as_ptr().cast_mut().cast(),
                snap,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                (&raw mut ch).cast(),
                2048,
                0,
                &raw mut ca_i1,
                err,
            );
            if st2 == SiftStatus::Ok && ca_i1 == 0 {
                *n_out = ch.n;
            }
            st2
        }
    })
}
pub(crate) unsafe fn sift_pg_replace_gran_patches(
    gm: *const c_void,
    patts_out: &mut *mut i16,
    prows_out: &mut *mut u32,
    npat_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut it = [0u64; 9];
    unsafe { crate::scope::store::pg::pg_cd_iter_init(&mut it, gm) }?;
    let mut atts = Vec::<i16>::with_capacity(32);
    let mut rows = Vec::<u32>::with_capacity(32);
    loop {
        let mut got = None;
        sift_pg_base::guard::call_host(|err| match unsafe { cd_patch_next_raw(&mut it, err) } {
            Ok(v) => {
                got = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        })?;
        let Some((a_i0, a_u1, _, _)) = got else {
            break;
        };
        atts.push(a_i0 as i16);
        rows.push(a_u1 as u32);
    }
    unsafe {
        crate::scope::store::pg::pg_alloc_pair_copy(&atts, &rows, patts_out, prows_out, npat_out)
    }
}
pub(crate) use crate::scope::store::pg::abs::rowbuf::*;
pub(crate) use crate::scope::store::pg::abs::skip::*;
