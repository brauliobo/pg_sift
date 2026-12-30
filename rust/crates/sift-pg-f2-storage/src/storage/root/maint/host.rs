use crate::f2::consts::{SIFT_PACKED_MAX_SLOTS, SIFT_PART_PACK_SLOT_SHIFT};
use crate::f2::manifest::common::CSiftExtent;
use crate::f2::manifest::mf::io::{CSiftManifestEdit, sift_owner_stats};
use crate::f2::manifest::mf::rt_parts::read_parts_bounded_inner;
use crate::f2::manifest::mf::rt_read::find_key_ver_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_many_inner;
use crate::f2::manifest::pg_io::{BUFFER_LOCK_SHARE, PgBuf};
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::root::maint::inspect::sift_f2s3_insp_page_cat_rs;
use crate::f2::storage::root::maint::pack::{PackCand, PackGroupC, sift_f2s3_pack_match_swap_rs};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_PACKED_SLOT;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const SIFT_PART_PACK_SLOT_MASK: u16 = 0xF << SIFT_PART_PACK_SLOT_SHIFT;
struct PackLocksGuard {
    rel: *mut HostRel,
    groups: Vec<u64>,
    cl: [bool; SIFT_PACKED_MAX_SLOTS],
    pl: [bool; SIFT_PACKED_MAX_SLOTS],
    sl: bool,
    guard: *mut c_void,
    comm: bool,
}
impl Drop for PackLocksGuard {
    fn drop(&mut self) {
        for g in (0..self.groups.len()).rev() {
            if self.pl[g] {
                unsafe { f2e_pack_unlock(self.rel, self.groups[g], true) };
            }
            if self.cl[g] {
                unsafe { f2e_pack_unlock(self.rel, self.groups[g], false) };
            }
        }
        if self.sl {
            unsafe { f2e_pack_split_unlock(self.rel) };
        }
        if !self.guard.is_null() {
            unsafe { f2e_pack_end(self.guard.cast(), self.comm) };
        }
    }
}
pub(super) unsafe fn pack_commit_batch_rs(
    rel: *mut HostRel,
    cands: &[PackCand],
    groups: &[PackGroupC],
) -> Result<c_int, SiftError> {
    unsafe {
        let nu = cands.len();
        let ngu = groups.len();
        let fp = cands.iter().any(|cand| cand.from != INVALID_BLOCK_NUMBER);
        let mut items: Vec<crate::f2::storage::abi::base::CPackItem> = Vec::with_capacity(nu);
        for cand in cands {
            let mut it: crate::f2::storage::abi::base::CPackItem = FromZeros::new_zeroed();
            crate::f2::storage::part::packed::sift_rs_pack_item(
                rel,
                (&raw const cand.d).cast(),
                cand.part_id as u32,
                &mut it,
            )?;
            items.push(it);
        }
        crate::f2::manifest::mf::rt_owners::require_owners_inner(rel)?;
        let mut guard_ptr = ptr::null_mut();
        let sl = sift_pg_base::guard::host_out(false, |output, eb| {
            f2e_pack_begin(rel, fp, &mut guard_ptr, output, eb)
        })?;
        let mut lg = PackLocksGuard {
            rel,
            groups: groups.iter().map(|g| g.part_id).collect(),
            cl: [false; SIFT_PACKED_MAX_SLOTS],
            pl: [false; SIFT_PACKED_MAX_SLOTS],
            sl,
            guard: guard_ptr,
            comm: false,
        };
        if fp && !sl {
            return Ok(0);
        }
        for g in 0..ngu {
            let acquired_out = sift_pg_base::guard::host_out(false, |output, eb| {
                f2e_pack_lock(rel, lg.groups[g], false, output, eb)
            })?;
            lg.cl[g] = acquired_out;
        }
        for g in 0..ngu {
            if lg.cl[g] {
                let _acquired_out = sift_pg_base::guard::host_out(false, |output, eb| {
                    f2e_pack_lock(rel, lg.groups[g], true, output, eb)
                })?;
                lg.pl[g] = true;
            }
        }
        let mut ents = [SiftPartitionEntry::default(); SIFT_PACKED_MAX_SLOTS];
        let mut upd = [SiftPartDesc::default(); SIFT_PACKED_MAX_SLOTS];
        let mut exp = [SiftPartDesc::default(); SIFT_PACKED_MAX_SLOTS];
        let mut tgts: [Option<usize>; SIFT_PACKED_MAX_SLOTS] = [None; SIFT_PACKED_MAX_SLOTS];
        let mut rext = [CSiftExtent {
            start: 0,
            nblocks: 0,
        }; SIFT_PACKED_MAX_SLOTS];
        let mut eds_meta: Vec<(u64, usize, usize, usize, usize, usize)> = Vec::new();
        let mut nupd = 0usize;
        let mut nrel = 0usize;
        for g in 0..ngu {
            if !lg.pl[g] {
                continue;
            }
            let grp = &groups[g];
            let first_slot = grp.slots[0] as usize;
            let (_ver, ent) = find_key_ver_inner(rel, Some(&cands[first_slot].key_lo), true)?;
            if ent.part_id != grp.part_id || ent.key_lo != cands[first_slot].key_lo {
                continue;
            }
            ents[g] = ent;
            let mut np: c_int = 0;
            let parts =
                read_parts_bounded_inner(rel, &ents[g], &mut np, ptr::null_mut(), ptr::null_mut())?;
            let mut si = [0i32; SIFT_PACKED_MAX_SLOTS];
            let mut li = [0i32; SIFT_PACKED_MAX_SLOTS];
            let mut rb = [INVALID_BLOCK_NUMBER; SIFT_PACKED_MAX_SLOTS];
            let k = sift_f2s3_pack_match_swap_rs(
                cands.as_ptr(),
                grp.slots.as_ptr(),
                grp.n,
                parts.cast(),
                np,
                si.as_mut_ptr(),
                li.as_mut_ptr(),
                rb.as_mut_ptr(),
            ) as usize;
            let r0 = nrel;
            for m in 0..k {
                let pd = sift_pg_base::guard::opt_slice(parts, np as usize)[li[m] as usize];
                exp[nupd + m] = pd;
                upd[nupd + m] = pd;
                tgts[si[m] as usize] = Some(nupd + m);
                if rb[m] != INVALID_BLOCK_NUMBER {
                    rext[nrel] = CSiftExtent {
                        start: rb[m],
                        nblocks: 1,
                    };
                    nrel += 1;
                }
            }
            if !parts.is_null() {
                pg_free(parts);
            }
            if k > 0 {
                eds_meta.push((grp.part_id, g, nupd, k, r0, nrel - r0));
            }
            nupd += k;
        }
        if !eds_meta.is_empty() {
            let before_ret = sift_owner_stats.retired;
            let mut i = 0usize;
            while nu > i {
                let bin = cands[i].bin;
                let end = i + (i..nu).take_while(|&k| cands[k].bin == bin).count();
                let live = tgts[i..end].iter().any(Option::is_some);
                if live {
                    let mut blk = 0u32;
                    crate::f2::storage::part::packed::sift_rs_pack_write(
                        rel,
                        items.as_ptr().add(i),
                        (end - i) as i32,
                        &mut blk,
                    )?;
                    host_result!(f2e_pack_track(guard_ptr, blk))?;
                    for k in i..end {
                        if let Some(ui) = tgts[k] {
                            upd[ui].header_blk = blk;
                            upd[ui].flags = (upd[ui].flags
                                & !(SIFT_PART_FLAG_PACKED_SLOT as u16 | SIFT_PART_PACK_SLOT_MASK))
                                | (SIFT_PART_FLAG_PACKED_SLOT as u16)
                                | (((k - i) as u16) << SIFT_PART_PACK_SLOT_SHIFT);
                        }
                    }
                }
                i = end;
            }
            let mut comm = false;
            let mut eds: Vec<CSiftManifestEdit> = Vec::with_capacity(eds_meta.len());
            for &(pid, gi, uoff, k, r0, nr) in &eds_meta {
                eds.push(CSiftManifestEdit {
                    part_id: pid,
                    key_lo: ents[gi].key_lo.as_ptr(),
                    update_parts: upd.as_ptr().add(uoff),
                    expect_parts: exp.as_ptr().add(uoff),
                    nupdate: k as i32,
                    release: rext.as_ptr().add(r0),
                    nrelease: nr as i32,
                    committed: &raw mut comm,
                    ..CSiftManifestEdit::default()
                });
            }
            manifest_commit_many_inner(rel, eds.as_ptr(), eds.len() as i32)?;
            lg.comm = true;
            host_result!(f2e_pack_publish(
                rel,
                nupd as u64,
                (nrel as u64) + sift_owner_stats.retired.saturating_sub(before_ret)
            ))?;
        }
        Ok(nupd as i32)
    }
}
pub(super) unsafe fn insp_pages_exact_rs(
    rel: *mut HostRel,
    nblocks: u32,
    bytes: &mut [u64],
) -> Result<u64, SiftError> {
    unsafe {
        let mut dp = 0u64;
        for b in 0..nblocks {
            sift_pg_base::host_result!(crate::c::sift_host_check_interrupts())?;
            let pb = PgBuf::read(rel, b, BUFFER_LOCK_SHARE)?;
            let page = &*pb.page.cast::<[u8; BLCKSZ]>();
            let is_new = page[14] == 0 && page[15] == 0;
            if is_new {
                bytes[17] += BLCKSZ as u64;
                continue;
            }
            let Ok(pv) = PageReader::open(page) else {
                bytes[17] += BLCKSZ as u64;
                continue;
            };
            let pt = pv.opaque().page_type;
            if pt == SiftPageType::Free as u16 {
                bytes[17] += BLCKSZ as u64;
            } else if pt == SiftPageType::Data as u16 {
                dp += 1;
            } else {
                let u = (pv.payload().len() + SIFT_PAGE_DATA_OFFSET) as u64;
                let cat = sift_f2s3_insp_page_cat_rs(pt) as usize;
                bytes[cat] += u;
                bytes[18] += (BLCKSZ as u64).saturating_sub(u);
            }
        }
        Ok(dp)
    }
}
pub(super) unsafe fn load_col_stats(
    rel: *mut HostRel,
    part: *const crate::f2::storage::abi::structs::CSiftPart,
) -> Result<Option<crate::f2::storage::meta::stats::SiftColStatsC>, SiftError> {
    let mut cs = crate::f2::storage::meta::stats::SiftColStatsC {
        hdr: ptr::null(),
        recs: ptr::null(),
        nulls: ptr::null(),
    };
    let mut has = false;
    unsafe {
        crate::f2::storage::part::marks::column_stats::sift_rs_part_col_stats(
            rel,
            part,
            (&raw mut cs).cast(),
            &mut has,
        )
    }?;
    Ok(has.then_some(cs))
}
pub(super) unsafe fn maint_leaves_part_stats_rs(
    rel: *mut HostRel,
    part: *const crate::f2::storage::abi::structs::CSiftPart,
    lc: &mut [sift_f2_part::rel_view::LeafCensusC],
) -> Result<bool, SiftError> {
    unsafe {
        let nc = lc.len();
        let ds = crate::f2::storage::granule::part::read::part_dicts_impl(rel, part)?;
        if let Some(ds) = ds.as_ref() {
            for e in sift_pg_base::guard::opt_slice(ds.dir, ds.n.max(0) as usize) {
                let col = usize::from(e.col);
                if col < nc {
                    lc[col].dict_bytes += e.len as i64;
                }
            }
        }
        let cs = load_col_stats(rel, part)?;
        if let Some(cs) = cs {
            let lim = usize::from((&*part).hdr.ncols);
            for (k, row) in lc.iter_mut().take(lim).enumerate() {
                let st = crate::f2::storage::meta::stats::sift_col_stats_get(&cs, k as i32);
                row.nconst += i64::from(st.chunks[0]);
                row.nfor += i64::from(st.chunks[1]);
                row.npack += i64::from(st.chunks[2]);
                row.ninline += i64::from(st.chunks[3]);
                row.ncodec += i64::from(st.chunks[4]);
                row.bytes += st.total_bytes as i64;
            }
            return Ok(true);
        }
        Ok(false)
    }
}
pub(super) unsafe fn insp_gran_exact_rs(
    rel: *mut HostRel,
    part: *const crate::f2::storage::abi::structs::CSiftPart,
    leaf: &mut [u64],
    bytes: &mut [u64],
) -> Result<u64, SiftError> {
    use crate::f2::storage::abi::base::CGranuleDesc;
    use crate::f2::storage::abi::granule::{CChunk, CGranuleView};
    use crate::f2::storage::root::maint::inspect::sift_f2s3_insp_chunk_cat_rs;
    unsafe {
        let mut cov = 0u64;
        for g in 0..(*part).hdr.ngranules {
            sift_pg_base::pg::check_interrupts()?;
            let mut gd = CGranuleDesc::default();
            let mut v: CGranuleView = FromZeros::new_zeroed();
            crate::f2::storage::root::check::prims::read_open_granule_inner(
                rel,
                part,
                g,
                ptr::null(),
                &mut gd,
                &mut v,
            )?;
            let mut chs = 0u64;
            let nchunks = usize::from((*v.hdr).nchunks);
            for i in 0..nchunks {
                let mut ch = CChunk::default();
                crate::f2::storage::granule::dec::exports::sift_r3_chunk_open(
                    (&raw const v),
                    i as i32,
                    (&raw mut ch),
                )?;
                let chunk = &*ch.ref_;
                let clen = u64::from(chunk.len);
                chs += clen;
                if i >= 1 && i <= leaf.len() {
                    leaf[i - 1] += clen;
                } else {
                    let excl = u64::from(ptr::read((&raw const ch._f48).cast::<u32>()));
                    bytes[6] += excl;
                    let cat = sift_f2s3_insp_chunk_cat_rs(chunk.enc) as usize;
                    bytes[cat] += clen.saturating_sub(excl);
                }
            }
            let dlen = u64::from(gd.data_len);
            bytes[0] += dlen.saturating_sub(chs);
            cov += dlen;
        }
        Ok(cov)
    }
}
unsafe extern "C" {
    fn f2e_pack_end(guard: *mut sift_abi::handles::SiftUncommittedGuard, committed: bool);
    fn f2e_pack_split_unlock(rel: *mut HostRel);
    fn f2e_pack_unlock(rel: *mut HostRel, group: u64, change: bool);
}
sift_pg_base::pg_status! {
    fn f2e_pack_publish(rel: *mut HostRel, updated: u64, retired: u64);
    fn f2e_pack_track(guard: *mut c_void, block: u32);
    fn f2e_pack_lock(rel: *mut HostRel, group: u64, change: bool, acquired: *mut bool);
    fn f2e_pack_begin(rel: *mut HostRel, split: bool, guard: *mut *mut c_void, locked: *mut bool);
}
