use super::*;
use crate::plan::dim::keyed_open::keyed_next;
use crate::plan::host::client::slot_has_row;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch;
pub fn star_build_dim(r_u64: u64, d: usize, pass: u32) -> Result<(), SiftError> {
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let x = unsafe { &*r.x };
    let old = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?[0];
    let budget = star_dim_budget_impl(r_u64, d)?;
    let pres = star_shape_preserves_dim(x.dim[d].mode);
    let (mut gm_all, mut gm_any) = (0u32, 0u32);
    for i in 0..(x.ndims as usize) {
        gm_all |= x.dim[i].guard_dims;
        gm_any |= x.dim[i].guard_any_row;
    }
    star_free_dim(r, d)?;
    r.dc[d] = ptr::null_mut();
    if pass == 0 && !r.radix[d].is_null() {
        let _ = s1_exec_6(23, [r.radix[d] as usize as u64, 0, 0, 0, 0, 0], 4, 1)?;
        r.radix[d] = ptr::null_mut();
    }
    if pass == 0 && (gm_all & (1u32 << d)) == 0 && star_try_scope_probe(r_u64, d as i32, budget)? {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    if pass == 0
        && !r.fact.ops.is_null()
        && !(x.ntests > 0 && !x.quals_first)
        && (gm_all & (1u32 << d)) == 0
    {
        r.found[d] = s1_exec_6(
            23,
            [
                (&raw const r.fact) as usize as u64,
                r.x as usize as u64,
                d as u64,
                r.ps[d] as usize as u64,
                r.cx as usize as u64,
                (&raw mut r.fstats) as usize as u64,
            ],
            5,
            1,
        )?[0] as usize as *mut c_void;
    }
    if !r.found[d].is_null() {
        r.pass[d].dirty = false;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    if !r.radix[d].is_null()
        && s1_exec_6(23, [r.radix[d] as usize as u64, 0, 0, 0, 0, 0], 4, 7)?[1] != 0
    {
        star_load_radix(r_u64, d, budget, pass)?;
        r.dim[d].nnull = r.nulls[d];
        r.pass[d].any_row = true;
        r.have[d] = true;
        r.pass[d].dirty = false;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    if pass == 0 && r.leaves[d].is_null() {
        r.keyed_read = s1_exec_6(
            23,
            [r.ps[d] as usize as u64, r.qcx as usize as u64, 0, 0, 0, 0],
            5,
            4,
        )?[0] as usize as *mut c_void;
    }
    if pass == 0
        && r.keyed_read.is_null()
        && (gm_any & (1u32 << d)) == 0
        && star_lazy_try(
            r.ps[d] as usize as u64,
            r.x as usize as u64,
            d as i32,
            budget,
            r.unfiltered_fact_rows,
            r.fact_src as usize as u64,
            r.cx as usize as u64,
            (&raw mut r.dim[d]) as usize as u64,
        )?
    {
        if !r.dim[d].lazy.is_null()
            && (s1_exec_6(22, [r.dim[d].lazy as usize as u64, 0, 0, 0, 0, 0], 3, 8)?[0] >> 32) != 0
        {
            r.nshared += 1;
        }
        r.have[d] = true;
        r.pass[d].dirty = false;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(());
    }
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    if pass == 0 {
        let _ = s1_exec_6(
            23,
            [
                r.x as usize as u64,
                d as u64,
                budget,
                (&raw mut sh) as usize as u64,
                0,
                0,
            ],
            3,
            0,
        )?;
        r.dc[d] = s1_exec_6(
            23,
            [
                r.ps[d] as usize as u64,
                (&raw const x.dim[d]) as usize as u64,
                (&raw const sh) as usize as u64,
                r.cx as usize as u64,
                0,
                0,
            ],
            5,
            7,
        )?[0] as usize as *mut c_void;
        if !r.dc[d].is_null()
            && s1_exec_6(
                23,
                [
                    r.dc[d] as usize as u64,
                    budget,
                    (&raw mut r.dim[d]) as usize as u64,
                    0,
                    0,
                    0,
                ],
                5,
                8,
            )?[0]
                != 0
        {
            return finish_cached_dim_hit(r, d, old, false);
        }
        if !r.dc[d].is_null()
            && s1_exec_6(23, [r.dc[d] as usize as u64, 0, 0, 0, 0, 0], 5, 9)?[0] == 0
        {
            r.dc[d] = ptr::null_mut();
        }
    }
    let mut keep = pass == 0 && !r.dc[d].is_null();
    let mut share = 0u64;
    let mut hit = false;
    if pass == 0 && (gm_any & (1u32 << d)) == 0 {
        sh = unsafe { star_fill_shape(r.x, d, budget) }?;
        let so = s1_exec_6(
            23,
            [
                r.ps[d] as usize as u64,
                (&raw const x.dim[d]) as usize as u64,
                (&raw const sh) as usize as u64,
                (&raw mut r.dim[d]) as usize as u64,
                0,
                0,
            ],
            6,
            0,
        )?;
        share = so[0];
        hit = so[1] != 0;
        if keep && !hit && share != 0 {
            let _ = s1_exec_6(23, [share, 0, 0, 0, 0, 0], 6, 1)?;
            share = 0;
        }
    }
    if hit {
        return finish_cached_dim_hit(r, d, old, true);
    }
    if r.read[d] {
        if !r.leaves[d].is_null() {
            dim_leaves_close(r.leaves[d] as usize as u64)?;
        } else {
            let o2 = s1_exec_q(1, r.qcx as usize as u64, 0, 0, 0, 7)?[0];
            let _ = s1_exec_q(3, r.ps[d] as usize as u64, 0, 0, 0, 14)?;
            let _ = s1_exec_q(1, o2, 0, 0, 0, 7)?;
        }
    }
    r.read[d] = true;
    r.pass[d].any_row = false;
    r.nulls[d] = 0;
    if r.leaves[d].is_null() && r.keyed_read.is_null() {
        r.keyed_read = s1_exec_6(
            23,
            [r.ps[d] as usize as u64, r.qcx as usize as u64, 0, 0, 0, 0],
            5,
            4,
        )?[0] as usize as *mut c_void;
    }
    let mut rd_buf = [0u64; 256];
    let _ = s1_exec_6(
        22,
        [
            r.x as usize as u64,
            budget,
            rd_buf.as_mut_ptr() as usize as u64,
            0,
            0,
            0,
        ],
        13,
        d as i64,
    )?;
    let rd_shape = unsafe { &*(rd_buf.as_ptr().cast::<CSiftStarShape>()) };
    let dim_cx = if keep {
        s1_exec_6(23, [r.dc[d] as usize as u64, 0, 0, 0, 0, 0], 5, 10)?[0]
    } else if share != 0 {
        s1_exec_6(23, [share, 0, 0, 0, 0, 0], 6, 2)?[0]
    } else {
        r.cx as usize as u64
    };
    let _ = s1_exec_q(1, dim_cx, 0, 0, 0, 7)?;
    unsafe { sift_star_dim_init(&mut r.dim[d], rd_shape) };
    let dedup = star_filters(rd_shape.mode)
        && !rd_shape.on
        && !star_period(rd_shape.mode)
        && rd_shape.npay == 0;
    let mut spilled = false;
    loop {
        let old_cx = unsafe { sift_cpg_mcxt_switch(r.qcx.cast()) };
        let next = if !r.keyed_read.is_null() {
            unsafe { keyed_next(r.keyed_read.cast()) }.map(|slot| slot as usize as u64)
        } else if !r.leaves[d].is_null() {
            dim_leaves_next(r.leaves[d] as usize as u64)
        } else {
            s1_exec_q(3, r.ps[d] as usize as u64, 0, 0, 0, 13).map(|out| out[0])
        };
        unsafe { sift_cpg_mcxt_switch(old_cx) };
        let slot = next?;
        if !slot_has_row(slot as usize as *const sift_abi::HostSlot) {
            break;
        }
        r.pass[d].any_row = true;
        let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
        let _ = s1_exec_q(1, r.rowcx as usize as u64, 0, 0, 0, 2)?;
        let o4 = s1_exec_q(1, r.rowcx as usize as u64, 0, 0, 0, 7)?[0];
        let mut row: CSiftStarRow = unsafe { core::mem::zeroed() };
        let anynull = s1_exec_6(
            23,
            [
                r.x as usize as u64,
                d as u64,
                rd_buf.as_ptr() as usize as u64,
                slot,
                u64::from(pres),
                (&raw mut row) as usize as u64,
            ],
            3,
            7,
        )?[0]
            != 0;
        let _ = s1_exec_q(1, o4, 0, 0, 0, 7)?;
        if anynull {
            r.nulls[d] += 1;
            if pres {
                let cur = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?[0];
                if r.radix[d].is_null() {
                    r.radix[d] = s1_exec_6(23, [r.cx as usize as u64, 0, 0, 0, 0, 0], 4, 0)?[0]
                        as usize as *mut c_void;
                }
                star_radix_put_row(r.radix[d], &rd_buf, (&raw const row) as usize as u64, 1)?;
                let _ = s1_exec_q(1, cur, 0, 0, 0, 7)?;
            }
            continue;
        }
        if spilled {
            star_radix_put_row(r.radix[d], &rd_buf, (&raw const row) as usize as u64, 0)?;
            continue;
        }
        let added = s1_exec_6(
            23,
            [
                (&raw mut r.dim[d]) as usize as u64,
                (&raw const row) as usize as u64,
                0,
                0,
                0,
                0,
            ],
            3,
            if dedup { 4 } else { 3 },
        )?[0]
            != 0;
        if !added {
            let mut nparts = 1u32;
            let _ = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?;
            if star_parts_split(rd_shape) && unsafe { sift_star_dim_splits(&r.dim[d], 2) } {
                let pm = s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 5)?;
                let er = f64::from_bits(pm[0]).max(f64::from(r.dim[d].nrows));
                let avs = if r.dim[d].nrows > 0 {
                    (r.dim[d].bytes as f64) / f64::from(r.dim[d].nrows)
                } else {
                    pm[1] as f64
                };
                let maxp = s1_exec_6(23, [0; 6], 6, 11)?[0] as u32;
                let mut n = 2u32;
                while n < maxp
                    && unsafe { sift_star_table_est(rd_shape, er / f64::from(n), avs) }
                        > (budget as f64)
                {
                    n <<= 1;
                }
                nparts = n;
            }
            if r.radix[d].is_null() {
                r.radix[d] = s1_exec_6(23, [r.cx as usize as u64, 0, 0, 0, 0, 0], 4, 0)?[0] as usize
                    as *mut c_void;
            }
            let _ = s1_exec_6(
                23,
                [
                    r.radix[d] as usize as u64,
                    (&raw const r.dim[d]) as usize as u64,
                    u64::from(nparts),
                    0,
                    0,
                    0,
                ],
                4,
                3,
            )?;
            let _ = s1_exec_6(
                23,
                [(&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0, 0],
                3,
                1,
            )?;
            if share != 0 {
                let _ = s1_exec_6(23, [share, 0, 0, 0, 0, 0], 6, 1)?;
                share = 0;
            }
            keep = false;
            star_radix_put_row(r.radix[d], &rd_buf, (&raw const row) as usize as u64, 0)?;
            r.pass[d].nparts = nparts;
            r.pass[d].part = 0;
            spilled = true;
        } else if dedup && rd_shape.nkeys == 0 {
            break;
        }
    }
    if !r.keyed_read.is_null() {
        let _ = s1_exec_6(23, [r.keyed_read as usize as u64, 0, 0, 0, 0, 0], 5, 6)?;
        r.keyed_read = ptr::null_mut();
    }
    let _ = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?;
    if spilled {
        star_load_radix(r_u64, d, budget, pass)?;
    } else {
        let _ = s1_exec_q(1, dim_cx, 0, 0, 0, 7)?;
        let _ = s1_exec_6(
            23,
            [(&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0, 0],
            3,
            2,
        )?;
        r.dim[d].nnull = r.nulls[d];
        let _ = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 7)?;
        if keep {
            r.built += 1;
            r.kept[d] = s1_exec_6(
                23,
                [
                    r.dc[d] as usize as u64,
                    (&raw mut r.dim[d]) as usize as u64,
                    0,
                    0,
                    0,
                    0,
                ],
                5,
                11,
            )?[0]
                != 0;
        } else if share != 0 {
            let _ = s1_exec_6(
                23,
                [share, (&raw mut r.dim[d]) as usize as u64, 0, 0, 0, 0],
                6,
                3,
            )?;
            r.shared[d] = true;
        }
    }
    r.dim[d].nnull = r.nulls[d];
    r.have[d] = true;
    r.pass[d].dirty = false;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}
pub fn star_record_and_pair(r_u64: u64) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *(r_u64 as usize as *mut CSiftAggStarRun);
        let ndims = ((*r.x).ndims) as usize;
        let (mut live, mut peak) = (0u64, 0u64);
        for d in 0..ndims {
            if r.have[d] {
                live += r.dim[d].bytes;
                peak = peak.max(
                    s1_exec_6(
                        23,
                        [(&raw const r.dim[d]) as usize as u64, 0, 0, 0, 0, 0],
                        3,
                        5,
                    )?[0],
                );
            }
        }
        r.bytes = r.bytes.max(live + peak);
        if peak > 0 {
            let _ = s1_exec_6(
                23,
                [
                    r.exec_budget as usize as u64,
                    (&raw mut r.tracked_dim) as usize as u64,
                    live + peak,
                    0,
                    0,
                    0,
                ],
                6,
                7,
            )?;
        }
        let _ = s1_exec_6(
            23,
            [
                r.exec_budget as usize as u64,
                (&raw mut r.tracked_dim) as usize as u64,
                live,
                0,
                0,
                0,
            ],
            6,
            7,
        )?;
        let mut pushes = [false; SIFT_STAR_MAX_DIMS];
        for (d, slot) in pushes.iter_mut().take(ndims).enumerate() {
            *slot = star_filters_fact_impl(r_u64, d)?;
        }
        star_set_pair_empty(r, &pushes)
    }
}
pub fn star_open_impl(r_u64: u64, pass: u32, scans: u32) -> Result<u64, SiftError> {
    unsafe {
        let r = &mut *(r_u64 as usize as *mut CSiftAggStarRun);
        let x = &*r.x;
        let ndims = x.ndims as usize;
        if pass == 0 {
            for d in 0..ndims {
                r.pass[d] = StarPassDim {
                    part: 0,
                    nparts: r.pass[d].nparts,
                    chunk: 0,
                    chunk_more: false,
                    keyed: false,
                    in_keys: false,
                    dirty: true,
                    any_row: false,
                };
            }
        } else if !star_next_pass(&mut r.pass[..ndims]) {
            return Ok(SSO_DONE);
        }
        r.passes = pass + 1;
        r.scans_left = scans;
        let (mut pres, mut any_raises) = (false, false);
        for d in 0..ndims {
            pres |= star_shape_preserves_dim(x.dim[d].mode);
            if r.pass[d].dirty {
                star_free_dim(r, d)?;
            }
            if (d as i32) != r.deferred
                && x.dim[d].guard_dims == 0
                && r.pass[d].dirty
                && s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 3)?[0] != 0
            {
                any_raises = true;
            }
        }
        if r.deferred >= 0 {
            r.dim[r.deferred as usize] = core::mem::zeroed();
        }
        let (mut gd, mut dt, mut hs, mut md, mut pc) = (
            [0u32; SIFT_STAR_MAX_DIMS],
            [false; SIFT_STAR_MAX_DIMS],
            [false; SIFT_STAR_MAX_DIMS],
            [0u32; SIFT_STAR_MAX_DIMS],
            [0.0f64; SIFT_STAR_MAX_DIMS],
        );
        for d in 0..ndims {
            gd[d] = x.dim[d].guard_dims;
            dt[d] = r.pass[d].dirty;
            hs[d] = x.dim[d].scope_summary_oid != 0;
            md[d] = x.dim[d].mode;
            pc[d] = f64::from_bits(s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 4)?[0]);
        }
        let mut order: [c_int; SIFT_STAR_MAX_DIMS] = [0; SIFT_STAR_MAX_DIMS];
        let norder = star_order_build_dims(
            ndims,
            r.deferred,
            any_raises,
            x.nmain as usize,
            &gd[..ndims],
            &dt[..ndims],
            &hs[..ndims],
            &md[..ndims],
            &pc[..ndims],
            &mut order[..ndims],
        );
        let mut emptied = false;
        for &d_i in &order[..norder] {
            let d = d_i as usize;
            if emptied {
                star_skip_dim(r_u64, d)?;
            } else {
                star_build_dim(r_u64, d, pass)?;
                if !pres
                    && !any_raises
                    && x.probe_empty != SAGG_EMPTY_ALL
                    && d < (x.nmain as usize)
                    && star_shape_emptied_by_dim(x.dim[d].mode)
                    && r.found[d].is_null()
                    && r.dim[d].nrows == 0
                    && r.dim[d].nnull == 0
                {
                    emptied = true;
                }
            }
        }
        for d in 0..ndims {
            if (d as i32) != r.deferred && x.dim[d].guard_dims != 0 {
                if emptied || !star_guards_ok_impl(r, d) {
                    star_skip_dim(r_u64, d)?;
                } else if r.pass[d].dirty {
                    star_build_dim(r_u64, d, pass)?;
                }
            }
        }
        let _ = s1_exec_6(23, [(&raw mut r.mt) as usize as u64, 0, 0, 0, 0, 0], 6, 5)?;
        let mut split = 0u32;
        for d in 0..ndims {
            split += u32::from(star_dim_split(r, d));
        }
        star_record_and_pair(r_u64)?;
        if split > 1 && pres {
            return Err(SiftError::Limit {
                msg: "more than one star join dimension exceeded its work_mem budget".into(),
                detail: String::new(),
                hint: "Increase work_mem or run the statement with sift.enable_agg = off.".into(),
            });
        }
        let ncheck = if x.elem.semi { x.nmain } else { x.td_after } as usize;
        for d in 0..ncheck {
            let pe = x.probe_empty == SAGG_EMPTY_ALL
                || (x.probe_empty == SAGG_EMPTY_ANY && r.dim[d].nnull > 0);
            if star_preserves_only_dim(x.dim[d].mode)
                && r.found[d].is_null()
                && r.dim[d].nrows == 0
                && !star_streams_nulls(r, d)?
                && !pe
            {
                let empty_none = x.probe_empty != SAGG_EMPTY_ALL
                    && ((x.dim_empty_none >> d) & 1) != 0
                    && r.found[d].is_null()
                    && r.dim[d].nrows == 0
                    && r.dim[d].nnull == 0;
                return if empty_none {
                    Ok(SSO_EMPTY)
                } else {
                    first_row_open(r.x as usize as u64, r.first as usize as u64)
                };
            }
        }
        if !pres && star_dim_none_empty_impl(r)? {
            return Ok(SSO_EMPTY);
        }
        if !pres && star_joins_none_impl(r)? {
            return first_row_open(r.x as usize as u64, r.first as usize as u64);
        }
        Ok(SSO_SCAN)
    }
}
