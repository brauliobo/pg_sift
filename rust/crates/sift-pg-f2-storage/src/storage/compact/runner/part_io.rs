use crate::storage::compact::runner::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
/* ---- 5. compact/outputs.c ---- */
pub unsafe fn sift_compact_output_row_cap(mem: *const u8) -> c_int {
    unsafe { sift_f2d_compact_output_row_cap(mem.cast()) }
}
pub unsafe fn sift_compact_open_input(
    p_0: *mut sift_abi::HostRel,
    p_1: *const c_void,
    p_2: u32,
    p_3: &mut *mut sift_abi::HostMemCtx,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        pg_result_out(p_0, core::ptr::null_mut(), |out| {
            sift_rs_compact_open_input(p_0, p_1, p_2, p_3, out)
        })
    }
}
pub unsafe fn sift_rs_compact_open_input(
    rel: *mut sift_abi::HostRel,
    d: *const c_void,
    part_id: u32,
    cx: &mut *mut sift_abi::HostMemCtx,
    part_out: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_f2d_compact_open_input_raw_try(rel, d.cast(), part_id, cx, part_out, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(crate::storage::common::err_from_buf(st, &eb));
    }
    Ok(())
}
pub unsafe fn sift_compact_adopt_part_dicts(
    p_0: *mut sift_abi::HostRel,
    p_1: *const c_void,
    p_2: u32,
    p_3: *mut sift_abi::HostMemCtx,
    p_4: &mut *mut sift_abi::HostMemCtx,
) -> *const c_void {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            sift_rs_compact_adopt_part_dicts(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}
pub unsafe fn sift_rs_compact_adopt_part_dicts(
    rel: *mut sift_abi::HostRel,
    d: *const c_void,
    part_id: u32,
    parent: *mut sift_abi::HostMemCtx,
    cx: &mut *mut sift_abi::HostMemCtx,
    out_ds: *mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_adopt_dicts_try(rel, d, part_id, parent, cx, out_ds, eb)
        })
    }
}
pub unsafe fn sift_compact_release_part(
    p_0: *const sift_pg_col::host::types::CSiftPart,
    p_1: *mut *mut CExtent,
    p_2: *mut c_int,
) {
    unsafe { pg_global::call(|eb| sift_rs_compact_release_part(p_0, p_1, p_2, eb)) };
}
pub unsafe fn sift_rs_compact_release_part(
    part: *const sift_pg_col::host::types::CSiftPart,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_release_part_try(part, rel_ext, nrel, eb)
        })
    }
}
pub unsafe fn sift_compact_preagg_slack(
    parts: *const u8,
    nparts: c_int,
    gens: &[u64],
    _ngens: c_int,
) -> u64 {
    unsafe {
        let gslice = gens;
        let (mut mine, mut all) = (0u64, 0u64);
        let parts_p = parts.cast::<CSiftPartDesc>();
        for p in opt_slice(parts_p, nparts.max(0) as usize) {
            let live = p.nrows.saturating_sub(p.ndead);
            all += live;
            for &g in gslice {
                if p.part_gen == g {
                    mine += live;
                }
            }
        }
        SIFT_PAG_BUDGET_SLACK
            .saturating_mul(mine)
            .checked_div(all)
            .unwrap_or(SIFT_PAG_BUDGET_SLACK)
    }
}
pub unsafe fn sift_compact_release_outputs_dv(p_0: *mut sift_abi::HostRel, p_1: *const c_void) {
    unsafe {
        crate::f2::storage::common::pg_rs_call(p_0, |eb| {
            sift_rs_compact_release_outputs_dv(p_0, p_1, eb)
        })
    };
}
pub unsafe fn sift_rs_compact_release_outputs_dv(
    rel: *mut sift_abi::HostRel,
    out: *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| sift_f2d_dv_release_try(rel, out, eb)) }
}
pub unsafe fn sift_compact_release_outputs(
    p_0: *mut sift_abi::HostRel,
    p_1: u64,
    p_2: *mut u8,
    p_3: c_int,
) {
    unsafe {
        crate::f2::storage::common::pg_rs_call(p_0, |eb| {
            sift_rs_compact_release_outputs(p_0, p_1, p_2, p_3, eb)
        })
    };
}
pub unsafe fn sift_rs_compact_release_outputs(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    out: *mut u8,
    nout: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_release_outputs_try(rel, part_id, out, nout, eb)
        })
    }
}
pub unsafe fn sift_compact_release_outputs_quiet(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    out: *mut u8,
    nout: c_int,
) {
    if out.is_null() || nout <= 0 {
        return;
    }
    unsafe { sift_f2d_compact_release_outputs_quiet(rel, part_id, out, nout) };
}
pub unsafe fn sift_compact_join_outputs(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    out: *mut u8,
    slots: *const c_int,
    n: c_int,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    res: *mut u8,
) {
    unsafe {
        crate::f2::storage::common::pg_rs_call(rel, |eb| {
            sift_rs_compact_join_outputs(SiftRsCompactJoinOutputsArgs {
                rel,
                part_id,
                out,
                slots,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                res,
                err: eb,
            })
        });
    }
}
#[derive(Debug)]
pub struct SiftRsCompactJoinOutputsArgs<'a0> {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u64,
    pub out: *mut u8,
    pub slots: *const c_int,
    pub n: c_int,
    pub spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub cut: *const c_void,
    pub bounds_hold: bool,
    pub horizon: u64,
    pub res: *mut u8,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_compact_join_outputs(
    SiftRsCompactJoinOutputsArgs {
        rel,
        part_id,
        out,
        slots,
        n,
        spec,
        cut,
        bounds_hold,
        horizon,
        res,
        err,
    }: SiftRsCompactJoinOutputsArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_join_outputs_try(SiftF2dCompactJoinOutputsTryArgs {
                rel,
                part_id,
                out,
                slots,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                res,
                err: eb,
            })
        })
    }
}
pub unsafe fn sift_compact_drop_dead_outputs(
    out: *mut u8,
    nout: *mut c_int,
    from: c_int,
    es: *mut CSiftEpochSink,
) {
    unsafe {
        let (n, esr) = (*nout, &*es.cast::<CSiftEpochSink>());
        let (nbuckets, mut live) = (esr.nbuckets, from);
        let mut map = if nbuckets > 1 {
            vec![0i32; (n - from).max(0) as usize]
        } else {
            Vec::new()
        };
        let out_p = out.cast::<CSiftPartDesc>();
        for i in from..n {
            let nr = (*out_p.add(i as usize)).nrows;
            if nr == 0 {
                continue;
            }
            if !map.is_empty() {
                map[(i - from) as usize] = live;
            }
            if live != i {
                ptr::copy_nonoverlapping(out_p.add(i as usize), out_p.add(live as usize), 1);
            }
            live += 1;
        }
        if !map.is_empty() {
            let items = esr.items;
            for k in 0..(nbuckets as usize) {
                let ok = &mut *items.add(k);
                let jc = ok.join_count.max(0) as usize;
                for s in ok.join_slots.iter_mut().take(jc) {
                    if *s >= from {
                        *s = map[(*s - from) as usize];
                    }
                }
            }
        }
        *nout = live;
    }
}
/* ---- 6. compact/neighbours.c ---- */
unsafe fn can_join_entries(a: *const u8, b: *const u8) -> bool {
    unsafe {
        if !sift_f2d_partentry_idle(a.cast()) || !sift_f2d_partentry_idle(b.cast()) {
            return false;
        }
        let (ar, br) = (
            &*a.cast::<CSiftPartitionEntry>(),
            &*b.cast::<CSiftPartitionEntry>(),
        );
        if ar.total_bytes.saturating_add(br.total_bytes) >= SIFT_PARTITION_MERGE_BYTES {
            return false;
        }
        ar.key_hi == br.key_lo
    }
}
pub unsafe fn sift_compact_neighbours_due(mr: *const CSiftManifestRead) -> bool {
    unsafe {
        let mrr = &*mr.cast::<CSiftManifestRead>();
        let (ents, n) = (mrr.entries, mrr.n);
        for i in 0..(n - 1).max(0) as usize {
            let a = ents.add(i).cast::<u8>();
            let b = ents.add(i + 1).cast::<u8>();
            if can_join_entries(a, b) {
                return true;
            }
        }
        false
    }
}
pub unsafe fn sift_compact_merge_due(p_0: *mut sift_abi::HostRel, p_1: *const u8) -> bool {
    unsafe { pg_result_out(p_0, false, |out| sift_rs_compact_merge_due(p_0, p_1, out)) }
}
pub unsafe fn sift_rs_compact_merge_due(
    rel: *mut sift_abi::HostRel,
    e: *const u8,
    due_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *due_out = false;
        let er = &*e.cast::<CSiftPartitionEntry>();
        if !sift_f2d_partentry_idle(e.cast()) || er.total_bytes >= SIFT_PARTITION_MERGE_BYTES {
            return Ok(());
        }
        let mut neighbour = [0u8; PART_ENTRY_SIZE];
        let ehi = e.add(48);
        if *ehi != 0 {
            host_result!(sift_f2d_mf_find_key_try(rel, ehi, neighbour.as_mut_ptr()))?;
            if can_join_entries(e, neighbour.as_ptr()) {
                *due_out = true;
                return Ok(());
            }
        }
        let elo = e.add(8);
        if *elo == 0 {
            return Ok(());
        }
        let mut left = [0u8; SIFT_BOUND_BYTES];
        ptr::copy_nonoverlapping(elo, left.as_mut_ptr(), SIFT_BOUND_BYTES);
        for b in left.iter_mut().rev() {
            let prev = *b;
            *b = prev.wrapping_sub(1);
            if prev != 0 {
                break;
            }
        }
        sift_pg_base::host_result!(sift_f2d_mf_find_key_try(
            rel,
            left.as_ptr(),
            neighbour.as_mut_ptr()
        ))?;
        *due_out = can_join_entries(neighbour.as_ptr(), e);
        Ok(())
    }
}
pub unsafe fn sift_compact_merge_neighbours(p_0: *mut sift_abi::HostRel) -> c_int {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_rs_compact_merge_neighbours(p_0, out, eb)
        })
    }
}
pub unsafe fn sift_rs_compact_merge_neighbours(
    rel: *mut sift_abi::HostRel,
    merged_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_merge_neighbours_try(rel, merged_out, eb)
        })
    }
}
/* ---- 7. compact/join.c ---- */
pub unsafe fn sift_compact_part_follows(a: *const u8, b: *const u8) -> bool {
    let (ar, br) = unsafe { (&*a.cast::<CSiftPartDesc>(), &*b.cast::<CSiftPartDesc>()) };
    if (ar.flags & br.flags & (SIFT_PART_FLAG_UNKEYED as u16)) != 0 {
        return true;
    }
    ar.key_hi < br.key_lo
}
pub unsafe fn sift_compact_parts_joinable(
    p_0: *mut sift_abi::HostRel,
    p_1: *const *mut sift_pg_col::host::types::CSiftPart,
    p_2: *const *const c_void,
    p_3: c_int,
    p_4: bool,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, false, |out| {
            sift_rs_compact_parts_joinable(p_0, p_1, p_2, p_3, p_4, false, out)
        })
    }
}
pub(crate) unsafe fn sift_rs_compact_parts_joinable(
    rel: *mut sift_abi::HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    at: *const *const c_void,
    n: c_int,
    freeze: bool,
    allow_micro: bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut total_rows, mut total_granules) = (0u64, 0u64);
        for (i, &sp) in opt_slice(src, n.max(0) as usize).iter().enumerate() {
            if !sift_f2d_part_section(sp, SEC_DERIVED_LIST).is_null() {
                *ok_out = false;
                return Ok(());
            }
            total_rows += (*(*at.add(i)).cast::<CSiftPartDesc>()).nrows;
            total_granules += u64::from((*sp.cast::<CPartHeaderData>()).ngranules);
        }
        if !allow_micro && n > 1 && total_granules > 0 {
            let gran = sift_f2d_granule_rows();
            let packed = total_rows.div_ceil(gran);
            if total_granules > packed + 1
                && total_rows < total_granules * (gran / SIFT_JOIN_MICRO_GRAN_DIV)
            {
                *ok_out = false;
                return Ok(());
            }
        }
        sift_f2d_parts_joinable_try(rel, src, n, freeze, ok_out)?;
        let _ = (
            sift_host_check_interrupts,
            sift_f2_spec_key_sig,
            sift_rs_f2_part_key_sig,
            SIFT_PART_FLAG_UNFROZEN,
            SIFT_PART_FLAG_TIME_HOT,
            SIFT_PART_FLAG_TIME_COLD,
            SEC_PREAGG,
            SEC_KLL,
            core::mem::size_of::<CGranuleDesc>(),
        );
        Ok(())
    }
}
pub unsafe fn sift_compact_join_parts_at_level(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    at: *const *const c_void,
    n: c_int,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut u8,
    out: *mut u8,
) -> bool {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(rel, false, |j, eb| {
            sift_rs_compact_join_parts(SiftRsCompactJoinPartsArgs {
                rel,
                part_id,
                at,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                keep_level,
                allow_micro: false,
                rel_ext,
                nrel,
                res,
                out,
                joined_out: j,
                err: eb,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftRsCompactJoinPartsArgs<'a0> {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u64,
    pub at: *const *const c_void,
    pub n: c_int,
    pub spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub cut: *const c_void,
    pub bounds_hold: bool,
    pub horizon: u64,
    pub keep_level: bool,
    pub allow_micro: bool,
    pub rel_ext: *mut *mut CExtent,
    pub nrel: *mut c_int,
    pub res: *mut u8,
    pub out: *mut u8,
    pub joined_out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_compact_join_parts(
    SiftRsCompactJoinPartsArgs {
        rel,
        part_id,
        at,
        n,
        spec,
        cut,
        bounds_hold,
        horizon,
        keep_level,
        allow_micro,
        rel_ext,
        nrel,
        res,
        out,
        joined_out,
        err,
    }: SiftRsCompactJoinPartsArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_join_scratch_try(SiftF2dCompactJoinScratchTryArgs {
                rel,
                part_id,
                at_in: at,
                n,
                spec_p: spec,
                cut_p: cut.cast(),
                bounds_hold,
                horizon,
                keep_level,
                allow_micro,
                rel_ext,
                nrel,
                res_p: res,
                out_p: out,
                joined_out,
                err: eb,
            })
        })
    }
}
