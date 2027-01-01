use super::init::{stream_topk_append_raw, stream_topk_flush_block};
use super::*;
use crate::cube::abi::Section;
use crate::cube::ring_io::pack_block_vec;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::record_bytes;
unsafe fn stream_topk_key(
    s: &mut SiftEmitStreamState,
    rec: &SiftKeyRecC,
    out_root: &mut SiftScopeL2RootC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.mcxt);
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        if s.shard_mode || s.raw_topk {
            if (rec.root.flags & SIFT_L2_HAS_TOPK) != 0 {
                let off = s.topk_pool.len;
                let bytes = sift_rings_bytes(&rec.root, s.nrings, s.wide);
                if !rec.from.is_null() && rec.topk_wide == s.wide {
                    let fm = &*rec.from;
                    status = sift_rs_f2a_scope_stream_range(
                        &mut s.topk_pool,
                        fm.topk.get(),
                        scope_ring_offset(&rec.root),
                        u64::from(bytes),
                    );
                } else {
                    s.topk_blk.clear();
                    status = stream_topk_append_raw(s, rec, bytes);
                    if status.is_ok() {
                        status = s.topk_pool.append(&s.topk_blk);
                    }
                }
                out_root.topk_off = off as u32;
                out_root.reserved0 = (off >> 32) as u32;
            }
            drop(_mcxt);
            return status;
        }
        if s.topk_blk_keys == SIFT_SCOPE_KEY_BLOCK {
            status = stream_topk_flush_block(s);
        }
        if status.is_ok() && (rec.root.flags & SIFT_L2_HAS_TOPK) != 0 {
            let off = s.topk_raw + (s.topk_blk.len() as u64);
            let bytes = sift_rings_bytes(&rec.root, s.nrings, s.wide);
            status = stream_topk_append_raw(s, rec, bytes);
            out_root.topk_off = off as u32;
            out_root.reserved0 = (off >> 32) as u32;
        }
        s.topk_blk_keys += 1;
        drop(_mcxt);
        status
    }
}
unsafe fn ensure_l1_hi_pool(s: &mut SiftEmitStreamState, mut zeros_before: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        if s.has_l1_hi_pool {
            return Ok(());
        }
        init_pool(&mut s.l1_hi_pool, &mut s.has_l1_hi_pool, sift_pg_base::pg::context(s.mcxt), s.desc_limit)?;
        if !s.pool_budget.is_null() {
            sift_scpool_attach_budget(&mut s.l1_hi_pool, s.pool_budget);
        }
        let zbuf = [0u32; 256];
        while zeros_before > 0 {
            let n = zeros_before.min(zbuf.len() as u32);
            s.l1_hi_pool.append(record_bytes(&zbuf[..n as usize]))?;
            zeros_before -= n;
        }
        Ok(())
    }
}
pub fn sift_rs_f2a_emit_stream_key_begin(st: &mut SiftEmitStreamState) -> Result<(), sift_host::SiftError> {
    let s = &mut *st;
    if s.in_key {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope emit stream: nested key_begin"));
    }
    s.in_key = true;
    s.key_l1_first = s.nnodes;
    s.key_l1_count = 0;
    Ok(())
}
unsafe fn stitch_l1_desc_with_dayindex(
    st: *mut SiftEmitStreamState,
    d: &SiftScopeL1NodeC,
    hi: u32,
    need_off64: bool,
    dayindex_entry: sift_f2_cube::l1_dayindex::L1DayIndexEntry,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *st;
        s.l1_desc_pool.append(record_bytes(core::slice::from_ref(&*d)))?;
        if need_off64 {
            s.l1_off64 = true;
        }
        if s.l1_off64 {
            if !s.has_l1_hi_pool {
                ensure_l1_hi_pool(s, s.nnodes)?;
            }
            s.l1_hi_pool.append(&hi.to_ne_bytes())?;
        }
        if !s.shard_mode {
            s.l1_dayindex.push(dayindex_entry);
        }
        s.nnodes += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_emit_stream_stitch_l1_desc(
    st: &mut SiftEmitStreamState,
    d: &SiftScopeL1NodeC,
    hi: u32,
    need_off64: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dr = &*d;
        let entry = sift_f2_cube::l1_dayindex::l1_dayindex_conservative_entry(dr.day_len > 0, dr.excl_len > 0);
        stitch_l1_desc_with_dayindex(st, d, hi, need_off64, entry)
    }
}
pub unsafe fn sift_rs_f2a_emit_stream_l1_node(
    st: *mut SiftEmitStreamState,
    nr: *const SiftKeyNodeRecC,
    pool: Section<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *st;
        if !s.in_key {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope emit stream: l1_node without key_begin"));
        }
        let (mut d, mut hi) = (SiftScopeL1NodeC::default(), 0u32);
        sift_rs_f2a_emit_l1_node(
            s.out.required()?,
            s.l1_start,
            s.nnodes,
            s.nkeys,
            &*nr,
            pool,
            &mut d,
            &mut hi,
            &mut s.l1_off64,
        )?;
        let entry = if !s.shard_mode {
            let mut cache = (s.l1_dayindex_src_meta, s.l1_dayindex_src_sec);
            let e = compute_l1_dayindex_entry(&*nr, Some(&mut cache))?;
            s.l1_dayindex_src_meta = cache.0;
            s.l1_dayindex_src_sec = cache.1;
            e
        } else {
            sift_f2_cube::l1_dayindex::L1DayIndexEntry::empty()
        };
        stitch_l1_desc_with_dayindex(st, &d, hi, s.l1_off64, entry)?;
        s.key_l1_count += 1;
        if (s.key_l1_count & 15) == 0 || s.key_l1_count == 1 {
            s.sample_peak();
        }
        Ok(())
    }
}
pub(super) unsafe fn stream_record_root(
    s: &mut SiftEmitStreamState,
    root: &SiftScopeL2RootC,
) -> Result<(), sift_host::SiftError> {
    let key_ord = s.nkeys;
    s.root_pool.append(record_bytes(core::slice::from_ref(root)))?;
    s.nkeys += 1;
    if !s.shard_mode && key_ord.is_multiple_of(SIFT_SCOPE_KEY_BLOCK) {
        s.keydir.push(root.scope_key);
    }
    Ok(())
}
pub unsafe fn sift_rs_f2a_emit_stream_key_finish(
    st: &mut SiftEmitStreamState,
    rec: &mut SiftKeyRecC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (s, rr) = (&mut *st, &*rec);
        if !s.in_key {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope emit stream: key_finish without key_begin"));
        }
        let (key_ord, mut root) = (s.nkeys, rr.root);
        s.in_key = false;
        root.l1_first = s.key_l1_first;
        root.l1_count = s.key_l1_count;
        stream_topk_key(s, rr, &mut root)?;
        if (rr.root.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
            let off = s.mm_pool.len;
            if !rr.from.is_null() {
                let fm = &*rr.from;
                let src_off = scope_monthmap_offset(fm, &rr.root);
                let copy_len = align8_u64(u64::from(rr.root.monthmap_len)).min(fm.monthmap.len() - src_off);
                sift_rs_f2a_scope_stream_range(&mut s.mm_pool, fm.monthmap.get(), src_off, copy_len)?;
            } else {
                s.mm_pool.append(opt_slice(rr.monthmap.cast(), rr.root.monthmap_len as usize))?;
            }
            root.monthmap_off = off as u32;
            root.reserved1[1] = (root.reserved1[1] & !0xFFFF_FFFF) | (off >> 32);
            if off > u64::from(u32::MAX) {
                s.off64 = true;
            }
            (&mut s.mm_pool as &mut dyn ScopeOut).pad()?;
        }
        sift_rs_f2a_emit_l2_root(&mut s.l2_pool, 0, rec, &mut root, &mut s.off64, s.opt.as_mut())?;
        let append_desc = |pool: &mut SiftScopePoolC,
                           ptr_raw: *const c_void,
                           n: u32,
                           rec_sz: usize,
                           total: &mut u32|
         -> Result<(), sift_host::SiftError> {
            if n == 0 {
                return Ok(());
            }
            (*pool)
                .append(sift_pg_base::guard::opt_slice(ptr_raw.cast(), (u64::from(n) * (rec_sz as u64)) as usize))?;
            *total += n;
            Ok(())
        };
        if s.has_time {
            let mut ny = 0u32;
            sift_rs_f2a_emit_years_key(
                key_ord,
                rec,
                &mut s.year_pool,
                0,
                &mut s.tmp_years,
                &mut ny,
                &mut s.cap_tmp_years,
                sift_pg_base::pg::context(s.mcxt),
                s.opt.as_mut(),
            )?;
            append_desc(&mut s.year_desc_pool, s.tmp_years.cast(), ny, size_of::<SiftScopeYearCellC>(), &mut s.nyears)?;
            let mut nd = 0u32;
            sift_rs_f2a_emit_dayblocks_key(
                key_ord,
                rec,
                &mut s.day_pool,
                0,
                &mut s.tmp_days,
                &mut nd,
                &mut s.cap_tmp_days,
                sift_pg_base::pg::context(s.mcxt),
            )?;
            append_desc(
                &mut s.day_desc_pool,
                s.tmp_days.cast(),
                nd,
                size_of::<SiftScopeDayBlockEntryC>(),
                &mut s.ndays,
            )?;
        }
        if s.has_excl {
            let (mut nk, mut ny, mut nm, mut ndb) = (0u32, 0u32, 0u32, 0u32);
            sift_rs_f2a_emit_excl_key(
                key_ord,
                rec,
                &mut s.excl_pool,
                0,
                &mut s.tmp_ekeys,
                &mut nk,
                &mut s.cap_tmp_ekeys,
                &mut s.tmp_eyears,
                &mut ny,
                &mut s.cap_tmp_eyears,
                &mut s.tmp_emonths,
                &mut nm,
                &mut s.cap_tmp_emonths,
                &mut s.tmp_edbs,
                &mut ndb,
                &mut s.cap_tmp_edbs,
                sift_pg_base::pg::context(s.mcxt),
                s.opt.as_mut(),
            )?;
            let tmp_ekeys_s = sift_pg_base::guard::opt_slice_mut(s.tmp_ekeys, (nk) as usize);
            for i in 0..nk {
                tmp_ekeys_s[i as usize].year_dir_off += s.nexcl_years;
                tmp_ekeys_s[i as usize].month_dir_off += s.nexcl_months;
            }
            macro_rules! push_excl {
            ($(($pool:ident, $tmp:ident, $cnt:expr, $ty:ty, $tot:ident)),+ $(,)?) => {
                $(
                    append_desc(
                        &mut s.$pool,
                        s.$tmp.cast(),
                        $cnt,
                        size_of::<$ty>(),
                        &mut s.$tot,
                    )?;
                )+
            };
        }
            push_excl!(
                (excl_key_pool, tmp_ekeys, nk, SiftScopeExclKeyC, nexcl_keys),
                (excl_year_pool, tmp_eyears, ny, SiftScopeYearCellC, nexcl_years),
                (excl_month_pool, tmp_emonths, nm, SiftScopeExclMonthCellC, nexcl_months),
                (excl_db_pool, tmp_edbs, ndb, SiftScopeDayBlockEntryC, nexcl_dbs),
            );
        }
        stream_record_root(s, &root)?;
        if s.sharing_room {
            stream_share_room(s);
        }
        if (key_ord & 63) == 0 {
            s.sample_peak();
        }
        Ok(())
    }
}
pub(super) unsafe fn finish_topk_section(
    out: &mut dyn ScopeOut,
    s: &mut SiftEmitStreamState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let start = super::finish::begin_sec(out, s, SEC_SCOPE_TOPK)?;
        let flags: u32;
        if s.raw_topk {
            stream_and_close_pool(out, &mut s.topk_pool, &mut s.has_topk_pool)?;
            flags = 0;
        } else if s.topk_dir.is_empty() {
            flags = if pack_block_vec(&mut s.topk_blk, true)? { SIFT_SEC_LZ4 } else { 0 };
            out.append(&s.topk_blk)?;
            if s.has_topk_pool {
                s.has_topk_pool = false;
                sift_scpool_close(&mut s.topk_pool);
            }
        } else {
            if s.topk_blk_keys > 0 {
                stream_topk_flush_block(s)?;
            }
            let stored_end = s.topk_pool.len;
            s.topk_dir.push(SiftScopeTopKBlock64C { raw_off: s.topk_raw, stored_off: stored_end });
            stream_and_close_pool(out, &mut s.topk_pool, &mut s.has_topk_pool)?;
            if s.topk_raw <= u64::from(u32::MAX) && stored_end <= u64::from(u32::MAX) {
                let small: Vec<SiftScopeTopKBlockC> = s
                    .topk_dir
                    .iter()
                    .map(|b| SiftScopeTopKBlockC { raw_off: b.raw_off as u32, stored_off: b.stored_off as u32 })
                    .collect();
                out.put_all(&small)?;
                flags = SIFT_SEC_TOPK_BLOCKS;
            } else {
                out.put_all(&s.topk_dir)?;
                flags = SIFT_SEC_TOPK_BLOCKS64;
            }
        }
        s.dir[s.nsec as usize].flags = flags as u16;
        sift_emit_end_section(
            out,
            sift_pg_base::guard::opt_slice_mut(s.dir.as_mut_ptr(), (*(&mut s.nsec) as usize) + 1),
            &mut s.nsec,
            start,
        );
        s.topk_blk = Vec::new();
        s.topk_dir.clear();
        Ok(())
    }
}
