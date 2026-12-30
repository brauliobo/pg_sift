use crate::c::{sift_host_buffile_close, sift_host_free};
use crate::group::abi::CSiftAggGroup;
use crate::spill::group::sift_rs_group_reset_state;
use crate::spill::rows::{rows_unlock, stage_flush};
use crate::spill::rows_abi::*;
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
unsafe fn head_read(mut p: *const u8, h: &mut RowHead) -> *const u8 {
    unsafe {
        let header = *p;
        p = p.add(1);
        *h = RowHead {
            tag: header >> ROW_TAG_SHIFT,
            flags: header & ROW_FLAGS,
            scale: 0,
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
        if h.tag == 0 {
            return p;
        }
        sift_pg_base::guard::copy_opt(p, (&raw mut h.scale).cast::<u8>(), 2);
        p = p.add(2);
        if (h.tag as i32) - 1 == (SVEC_DATUM as i32) {
            sift_pg_base::guard::copy_opt(p, (&raw mut h.typid).cast::<u8>(), 4);
            p = p.add(4);
            sift_pg_base::guard::copy_opt(p, (&raw mut h.typlen).cast::<u8>(), 2);
            p = p.add(2);
            h.typbyval = *p != 0;
            p = p.add(1);
        }
        p
    }
}
unsafe fn row_input(mut p: *const u8, inp: &mut RowInput) -> *const u8 {
    unsafe {
        p = head_read(p, &mut inp.head);
        inp.len = 0;
        if (inp.head.flags & ROW_VALID) != 0 {
            let t = (inp.head.tag as i32) - 1;
            if t == (SVEC_STRVIEW as i32) || t == (SVEC_DATUM as i32) {
                sift_pg_base::guard::copy_opt(p, (&raw mut inp.len).cast::<u8>(), 4);
                p = p.add(4);
            } else {
                inp.len = vec_cell_size(t) as u32;
            }
        }
        inp.payload = p;
        p.add(inp.len as usize)
    }
}
fn slot_is(sl: &RowSlot, h: &RowHead) -> bool {
    h.tag == sl.tag
        && (h.tag == 0
            || (h.scale == sl.vec.scale
                && h.typid == sl.typid
                && h.typlen == sl.typlen
                && h.typbyval == sl.typbyval))
}
fn slot_begin(sl: &mut RowSlot, h: &RowHead) {
    sl.tag = h.tag;
    sl.typid = h.typid;
    sl.typlen = h.typlen;
    sl.typbyval = h.typbyval;
    sl.vec = SiftVec {
        data: sl.data.cast(),
        dense: true,
        vtype: (h.tag as i32) - 1,
        scale: h.scale,
        typid: h.typid,
        typlen: h.typlen,
        typbyval: h.typbyval,
        ..SiftVec::default()
    };
    sl.valid = [0; SIFT_VEC_WORDS];
    sl.nan = [0; SIFT_VEC_WORDS];
    sl.bytes.len = 0;
    sl.all_valid = true;
    sl.any_nan = false;
}
unsafe fn slot_add(sl: &mut RowSlot, r: u16, inp: &RowInput) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (flags, p, len) = (inp.head.flags, inp.payload, inp.len);
        let t = (sl.tag as i32) - 1;
        let width = vec_cell_size(t);
        if (flags & ROW_VALID) != 0 {
            sl.valid[(r >> 6) as usize] |= 1u64 << (r & 63);
            if t == (SVEC_STRVIEW as i32) {
                let s = &mut *sl.data.cast::<SiftStrView>().add(r as usize);
                sift_pg_base::guard::opt_slice_mut(core::ptr::from_mut(s).cast::<u8>(), 16).fill(0);
                s.len = len;
                if len <= 12 {
                    sift_pg_base::guard::copy_opt(
                        p,
                        core::ptr::from_mut(s).cast::<u8>().add(4),
                        len as usize,
                    );
                } else {
                    sift_pg_base::guard::copy_opt(p, s.prefix.as_mut_ptr(), 4);
                    s.u = sl.bytes.len as u64;
                    (sift_r3_sp_hbytes_put((&raw mut sl.bytes).cast(), p.cast(), len as usize))?;
                }
            } else if t == (SVEC_DATUM as i32) {
                let dst = sl.data.cast::<usize>().add(r as usize);
                if sl.typbyval {
                    sift_pg_base::guard::copy_opt(
                        p,
                        dst.cast::<u8>(),
                        core::mem::size_of::<usize>(),
                    );
                } else {
                    (sift_r3_rw_hbytes_align((&raw mut sl.bytes).cast()))?;
                    *dst = sl.bytes.len;
                    (sift_r3_sp_hbytes_put((&raw mut sl.bytes).cast(), p.cast(), len as usize))?;
                }
            } else {
                sift_pg_base::guard::copy_opt(p, sl.data.add((r as usize) * width), width);
            }
        } else {
            sl.all_valid = false;
            sift_pg_base::guard::opt_slice_mut(sl.data.add((r as usize) * width), width).fill(0);
        }
        if (flags & ROW_NAN) != 0 {
            sl.nan[(r >> 6) as usize] |= 1u64 << (r & 63);
            sl.any_nan = true;
        }
        Ok(())
    }
}
fn slot_end(sl: &mut RowSlot, n: u16) {
    unsafe {
        sl.vec.len = n;
        sl.vec.all_valid = sl.all_valid;
        sl.vec.valid = if sl.all_valid {
            ptr::null_mut()
        } else {
            sl.valid.as_mut_ptr()
        };
        sl.vec.nan = if sl.any_nan {
            sl.nan.as_ptr()
        } else {
            ptr::null()
        };
        for r in 0..n {
            if !vec_is_valid(&raw const sl.vec, r) {
                continue;
            }
            if sl.vec.vtype == (SVEC_STRVIEW as i32) {
                let sv = &mut *sl.vec.data.cast::<SiftStrView>().add(r as usize);
                if sv.len > 12 {
                    sv.u = sl.bytes.buf.add(sv.u as usize) as usize as u64;
                }
            } else if sl.vec.vtype == (SVEC_DATUM as i32) && !sl.vec.typbyval {
                let dp = sl.vec.data.cast::<usize>().add(r as usize);
                *dp = sl.bytes.buf.add(*dp) as usize;
            }
        }
    }
}
unsafe fn batch_run(g: *mut CSiftAggGroup, rs: &mut AggRows) -> Result<(), sift_host::SiftError> {
    unsafe {
        if rs.n == 0 {
            return Ok(());
        }
        let nkeys = (*(*g).spec).nkeys.max(0) as usize;
        let nslots = rs.nslots.max(0) as usize;
        let slots = opt_slice_mut(rs.slot, nslots);
        let keyvec = opt_slice_mut(rs.keyvec, nkeys);
        let argvec = opt_slice_mut(rs.argvec, nslots.saturating_sub(nkeys));
        for (i, sl) in slots.iter_mut().enumerate() {
            let v = if sl.tag != 0 {
                slot_end(sl, rs.n);
                (&raw mut sl.vec).cast()
            } else {
                ptr::null_mut()
            };
            if i < nkeys {
                keyvec[i] = v;
            } else {
                argvec[i - nkeys] = v;
            }
        }
        sift_r3_rw_update_set(
            g.cast(),
            rs.set,
            rs.n,
            rs.keyvec.cast_const().cast(),
            rs.argvec.cast_const().cast(),
        )?;
        rs.n = 0;
        Ok(())
    }
}
unsafe fn batch_add(
    g: *mut CSiftAggGroup,
    rs: &mut AggRows,
    row: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut p = row.add(ROW_FIXED);
        let mut set = 0u16;
        sift_pg_base::guard::copy_opt(row.add(4), (&raw mut set).cast::<u8>(), 2);
        let nslots = rs.nslots.max(0) as usize;
        let mut same = (set as i32) == rs.set;
        let inputs = opt_slice_mut(rs.input, nslots);
        let slots = opt_slice_mut(rs.slot, nslots);
        for i in 0..nslots {
            p = row_input(p, &mut inputs[i]);
            same &= slot_is(&slots[i], &inputs[i].head);
        }
        let budget = (*g).budget;
        let replay_cap = if budget == u64::MAX {
            256 * 1024
        } else {
            (budget / 4).clamp(16 * 1024, 256 * 1024)
        };
        if rs.n > 0
            && (rs.n as usize == SIFT_VEC_LEN || rs.batch_bytes + len as u64 > replay_cap || !same)
        {
            batch_run(g, rs)?;
            rs.batch_bytes = 0;
        }
        let inputs = opt_slice(rs.input, nslots);
        let slots = opt_slice_mut(rs.slot, nslots);
        if rs.n == 0 {
            rs.set = set as i32;
            for i in 0..nslots {
                slot_begin(&mut slots[i], &inputs[i].head);
            }
        }
        for i in 0..nslots {
            if inputs[i].head.tag != 0 {
                slot_add(&mut slots[i], rs.n, &inputs[i])?;
            }
        }
        rs.n += 1;
        rs.batch_bytes += len as u64;
        Ok(())
    }
}
unsafe fn rewind_and_walk_recs(
    rs: &mut AggRows,
    f: *mut c_void,
    mut on_rec: impl FnMut(&mut AggRows, *mut u8, u32) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::buffile_seek(f.cast(), 0, 0, 0)?;
        while let Some(len) = sift_r3_rw_buffile_read_rec(f.cast(), (&raw mut rs.in_buf).cast())? {
            let buf = rs.in_buf.buf;
            on_rec(rs, buf, len)?;
        }
    }
    Ok(())
}
unsafe fn file_replay(
    g: *mut CSiftAggGroup,
    rs: &mut AggRows,
    f: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        rewind_and_walk_recs(rs, f, |rs, buf, len| {
            batch_add(g, rs, buf, len)?;
            sift_pg_base::pg::check_interrupts()
        })?;
        batch_run(g, rs)?;
        rs.batch_bytes = 0;
        Ok(())
    }
}
unsafe fn row_sort_begin(
    g: &mut CSiftAggGroup,
    rs: &mut AggRows,
    f: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let work_kb = (g.budget / 1024).max(64) as i32;
        rs.sort = sift_r3_rw_sort_begin(rs.cx, work_kb)?.cast();
        let mut ord = 0u64;
        rewind_and_walk_recs(rs, f, |rs, buf, len| {
            let mut hash = 0u64;
            sift_pg_base::guard::copy_opt(buf.add(ROW_HASH), (&raw mut hash).cast::<u8>(), 8);
            let header = [hash.to_be(), ord.to_be()];
            ord += 1;
            let rec = &mut rs.rec;
            rec.len = 0;
            sift_r3_sp_hbytes_room_zero(ptr::from_mut(rec).cast(), 4)?;
            rec.len = 4;
            sift_r3_sp_hbytes_put(ptr::from_mut(rec).cast(), header.as_ptr().cast(), 16)?;
            sift_r3_sp_hbytes_put(ptr::from_mut(rec).cast(), buf.cast(), len as usize)?;
            if rec.len > MAX_ALLOC_SIZE {
                return Err(sift_host::SiftError::limit(
                    format!("a spilled row of {} bytes is over 1 GB", rec.len),
                    "Use shorter or fewer key and value columns.",
                ));
            }
            sift_r3_rw_sort_put_bytea(rs.sort.cast(), rec.buf, rec.len as u32)?;
            sift_pg_base::pg::check_interrupts()
        })?;
        sift_r3_rw_sort_perform(rs.sort.cast())
    }
}
unsafe fn row_sort_replay(
    g: *mut CSiftAggGroup,
    rs: &mut AggRows,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut row = rs.next_sorted;
        if row.is_null() {
            row = sift_r3_rw_sort_get_bytea(rs.sort.cast())?;
        }
        if row.is_null() {
            return Ok(());
        }
        let mut hash = 0u64;
        sift_pg_base::guard::copy_opt(row, (&raw mut hash).cast::<u8>(), 8);
        loop {
            let mut len = 0u32;
            sift_pg_base::guard::copy_opt(row.add(SORT_HEAD), (&raw mut len).cast::<u8>(), 4);
            batch_add(g, rs, row.add(SORT_HEAD), len)?;
            sift_pg_base::pg::check_interrupts()?;
            row = sift_r3_rw_sort_get_bytea(rs.sort.cast())?;
            if row.is_null() {
                break;
            }
            let mut nh = 0u64;
            sift_pg_base::guard::copy_opt(row, (&raw mut nh).cast::<u8>(), 8);
            if nh != hash {
                break;
            }
        }
        rs.next_sorted = row;
        batch_run(g, rs)?;
        rs.batch_bytes = 0;
        Ok(())
    }
}
pub unsafe fn group_rows_sorting(g: *const CSiftAggGroup) -> bool {
    unsafe {
        let rs: *const AggRows = (*g).rows.cast();
        !rs.is_null() && !(*rs).sort.is_null()
    }
}
unsafe fn pending_push(rs: &mut AggRows, file: RowFile) -> Result<(), sift_host::SiftError> {
    unsafe {
        if rs.npending == rs.cap {
            let new_cap = (rs.cap * 2).max(32);
            let bytes = (new_cap as usize) * core::mem::size_of::<RowFile>();
            let np = if rs.pending.is_null() {
                crate::common::pg_alloc_bytes(rs.cx.cast(), bytes, 0, false)?
            } else {
                crate::common::pg_realloc_bytes(rs.pending.cast(), bytes)?
            };
            rs.cap = new_cap;
            rs.pending = np.cast();
        }
        *rs.pending.add(rs.npending as usize) = file;
        rs.npending += 1;
        Ok(())
    }
}
unsafe fn out_seal(rs: &mut AggRows) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nparts = rs.nparts as usize;
        let input_rows = if rs.input_rows == 0 {
            rs.out[..nparts].iter().map(|o| o.rows).sum()
        } else {
            rs.input_rows
        };
        for p in (0..nparts).rev() {
            if !rs.out[p].file.is_null() {
                let mut file = rs.out[p];
                stage_flush(rs, p)?;
                sift_host_free(rs.stage[p]);
                rs.stage[p] = ptr::null_mut();
                file.level = rs.level + 1;
                file.sort = file.level >= ROW_MAX_LEVEL || file.rows >= input_rows - input_rows / 4;
                pending_push(rs, file)?;
                rs.out[p] = RowFile::default();
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_group_rows_drain(g: *mut c_void) -> Result<(), sift_host::SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let rs_ptr: *mut AggRows = (*g).rows.cast();
        if !(*g).spilled || rs_ptr.is_null() {
            return Ok(());
        }
        let rs = &mut *rs_ptr;
        out_seal(rs)?;
        while rs.npending > 0 {
            rs.npending -= 1;
            let f = (*rs.pending.add(rs.npending as usize)).file;
            file_replay(g, rs, f.cast())?;
            sift_host_buffile_close(f.cast());
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_group_rows_replay(g: *mut c_void) -> Result<bool, sift_host::SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let rs_ptr: *mut AggRows = (*g).rows.cast();
        let Some(rs) = rs_ptr.as_mut() else {
            return Ok(false);
        };
        out_seal(rs)?;
        if !rs.sort.is_null() && rs.next_sorted.is_null() {
            sift_r3_rw_sort_end(rs.sort.cast())?;
            rs.sort = ptr::null_mut();
        }
        if rs.sort.is_null() && rs.npending == 0 {
            return Ok(false);
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*g).cx);
        let res = (|| -> Result<(), sift_host::SiftError> {
            sift_rs_group_reset_state(g.cast(), AGG_RESET_RECYCLE as i32)?;
            rows_unlock(g);
            if rs.sort.is_null() {
                rs.npending -= 1;
                let next = *rs.pending.add(rs.npending as usize);
                rs.level = next.level;
                rs.input_rows = next.rows;
                if next.sort {
                    row_sort_begin(&mut *g, rs, next.file.cast())?;
                } else {
                    file_replay(g, rs, next.file.cast())?;
                }
                sift_host_buffile_close(next.file.cast());
            }
            if !rs.sort.is_null() {
                row_sort_replay(g, rs)?;
            }
            sift_r3_rw_group_finish(g.cast())
        })();
        drop(_old_mcxt);
        res?;
        Ok(true)
    }
}
fn rows_deferred(rs: &AggRows) -> bool {
    rs.out[..rs.nparts as usize]
        .iter()
        .any(|o| !o.file.is_null())
        || rs.npending > 0
        || !rs.sort.is_null()
}
pub unsafe fn sift_rs_group_rows_hold(
    g: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let g_r = &*g;
        let Some(rs) = g_r.rows.cast::<AggRows>().as_mut() else {
            return Ok(false);
        };
        if rs.hold == 0 {
            let need =
                (!g_r.r#gen.is_null() || g_r.may_overflow || g_r.merge_raises) && rows_deferred(rs);
            rs.hold = if need { 1 } else { -1 };
            if rs.hold > 0 {
                let slot = sift_r3_rw_hold_groups(
                    g.cast(),
                    rs.cx.cast(),
                    (&raw mut rs.held).cast(),
                    values,
                    isnull,
                )?;
                rs.held_slot = slot.cast();
            }
        }
        Ok(rs.hold > 0)
    }
}
pub unsafe fn sift_rs_group_rows_held_next(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let rs = &mut *(*g).rows.cast::<AggRows>();
        sift_r3_rw_held_next(
            (&raw mut rs.held).cast(),
            rs.held_slot.cast(),
            values,
            isnull,
        )
    }
}
pub unsafe fn sift_rs_group_rows_free(g: *mut c_void) -> Result<(), sift_host::SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let g = &mut *g;
        let Some(rs) = g.rows.cast::<AggRows>().as_mut() else {
            return Ok(());
        };
        for o in &rs.out[..rs.nparts as usize] {
            if !o.file.is_null() {
                sift_host_buffile_close(o.file.cast());
            }
        }
        for p in opt_slice(rs.pending, rs.npending.max(0) as usize) {
            sift_host_buffile_close(p.file.cast());
        }
        if !rs.sort.is_null() {
            sift_r3_rw_sort_end(rs.sort.cast())?;
        }
        sift_r3_rw_free_resources(rs.held_slot.cast(), (&raw mut rs.held).cast(), rs.cx.cast())?;
        g.rows = ptr::null_mut();
        Ok(())
    }
}
