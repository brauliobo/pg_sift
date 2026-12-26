//! Rust-owned pack batch commit, page/granule census, and maint SQL helpers
//! (replaces `op 54`, `op 69`, and heavy C orchestration in `f2_root_pg_ext.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::mf_io::{CSiftManifestEdit, sift_owner_stats};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::read_parts_bounded_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_read::find_key_ver_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::manifest_commit_many_inner;
use crate::f2_fsm_manifest_ffi::pg_io::{BUFFER_LOCK_SHARE, PgBuf};
use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_maint_ffi::inspect::sift_f2s3_insp_page_cat_rs;
use crate::f2d_storage_ffi::f2_root_maint_ffi::pack::{
    PackCand, PackGroupC, sift_f2s3_pack_match_swap_rs,
};
use crate::guard::{host_try, run_ffi};

use sift_abi::format::SIFT_PART_FLAG_PACKED_SLOT;

const SIFT_PACKED_MAX_SLOTS: usize = 16;
const SIFT_PART_PACK_SLOT_SHIFT: u16 = 12;
const SIFT_PART_PACK_SLOT_MASK: u16 = 0xF << SIFT_PART_PACK_SLOT_SHIFT;

struct PackLocksGuard {
    rel: *mut c_void,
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
                let mut c = F2rCall::new();
                c.i[0] = 3;
                c.p[0] = self.rel;
                c.u[0] = self.groups[g];
                c.b[0] = true;
                unsafe { c.e_void(54) };
            }
            if self.cl[g] {
                let mut c = F2rCall::new();
                c.i[0] = 3;
                c.p[0] = self.rel;
                c.u[0] = self.groups[g];
                c.b[0] = false;
                unsafe { c.e_void(54) };
            }
        }
        if self.sl {
            let mut c = F2rCall::new();
            c.i[0] = 4;
            c.p[0] = self.rel;
            unsafe { c.e_void(54) };
        }
        if !self.guard.is_null() {
            let mut c = F2rCall::new();
            c.i[0] = 5;
            c.p[0] = self.guard;
            c.b[0] = self.comm;
            unsafe { c.e_void(54) };
        }
    }
}

pub(super) unsafe fn pack_commit_batch_rs(
    rel: *mut c_void,
    cands: *const PackCand,
    n: c_int,
    groups: *const PackGroupC,
    ng: c_int,
    swapped_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *swapped_out = 0;
            let nu = n.max(0) as usize;
            let ngu = ng.max(0) as usize;
            let mut fp = false;
            for i in 0..nu {
                if (*cands.add(i)).from != INVALID_BLOCK_NUMBER {
                    fp = true;
                }
            }
            // Collect pack items and require owners in Rust, then init guard + optional split lock
            let mut items: Vec<crate::f2d_storage_ffi::abi::CPackItem> = Vec::with_capacity(nu);
            for i in 0..nu {
                let mut it: crate::f2d_storage_ffi::abi::CPackItem = core::mem::zeroed();
                let cand = &*cands.add(i);
                host_try(|eb| {
                    crate::f2d_storage_ffi::part_packed_ffi::sift_rs_pack_item(
                        rel,
                        (&raw const cand.d).cast(),
                        cand.part_id as u32,
                        &mut it,
                        eb,
                    )
                })?;
                items.push(it);
            }
            crate::f2_fsm_manifest_ffi::mf_rt_owners::require_owners_inner(rel)?;
            let mut init_c = F2rCall::new();
            init_c.i[0] = 0;
            init_c.p[0] = rel;
            init_c.b[0] = fp;
            host_try(|eb| init_c.e(54, eb))?;
            let guard_ptr = init_c.p[2];
            let sl = init_c.b[1];

            let mut lg = PackLocksGuard {
                rel,
                groups: (0..ngu).map(|g| (*groups.add(g)).part_id).collect(),
                cl: [false; SIFT_PACKED_MAX_SLOTS],
                pl: [false; SIFT_PACKED_MAX_SLOTS],
                sl,
                guard: guard_ptr,
                comm: false,
            };

            if fp && !sl {
                return Ok(());
            }

            // Acquire compact then change locks in group order
            for g in 0..ngu {
                let mut lc = F2rCall::new();
                lc.i[0] = 1;
                lc.p[0] = rel;
                lc.u[0] = lg.groups[g];
                lc.b[0] = false;
                host_try(|eb| lc.e(54, eb))?;
                lg.cl[g] = lc.b[1];
            }
            for g in 0..ngu {
                if lg.cl[g] {
                    let mut lc = F2rCall::new();
                    lc.i[0] = 1;
                    lc.p[0] = rel;
                    lc.u[0] = lg.groups[g];
                    lc.b[0] = true;
                    host_try(|eb| lc.e(54, eb))?;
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
                let grp = &*groups.add(g);
                let first_slot = grp.slots[0] as usize;
                let (_ver, ent) =
                    find_key_ver_inner(rel, Some(&(*cands.add(first_slot)).key_lo), true)?;
                if ent.part_id != grp.part_id || ent.key_lo != (*cands.add(first_slot)).key_lo {
                    continue;
                }
                ents[g] = ent;
                let mut np: c_int = 0;
                let parts = read_parts_bounded_inner(
                    rel,
                    &ents[g],
                    &mut np,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
                let mut si = [0i32; SIFT_PACKED_MAX_SLOTS];
                let mut li = [0i32; SIFT_PACKED_MAX_SLOTS];
                let mut rb = [INVALID_BLOCK_NUMBER; SIFT_PACKED_MAX_SLOTS];
                let k = sift_f2s3_pack_match_swap_rs(
                    cands,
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
                    let pd = *parts.add(li[m] as usize);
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
                    pg_free(parts.cast());
                }
                if k > 0 {
                    eds_meta.push((grp.part_id, g, nupd, k, r0, nrel - r0));
                }
                nupd += k;
            }

            if !eds_meta.is_empty() {
                let before_ret = sift_owner_stats.retired;
                let mut i = 0usize;
                while i < nu {
                    let bin = (*cands.add(i)).bin;
                    let mut end = i;
                    let mut live = false;
                    while end < nu && (*cands.add(end)).bin == bin {
                        if tgts[end].is_some() {
                            live = true;
                        }
                        end += 1;
                    }
                    if live {
                        let mut blk = 0u32;
                        host_try(|eb| {
                            crate::f2d_storage_ffi::part_packed_ffi::sift_rs_pack_write(
                                rel,
                                items.as_ptr().add(i),
                                (end - i) as c_int,
                                &mut blk,
                                eb,
                            )
                        })?;
                        let mut wc = F2rCall::new();
                        wc.i[0] = 2;
                        wc.p[2] = guard_ptr;
                        wc.u[0] = u64::from(blk);
                        host_try(|eb| wc.e(54, eb))?;
                        for k in i..end {
                            if let Some(ui) = tgts[k] {
                                upd[ui].header_blk = blk;
                                upd[ui].flags = (upd[ui].flags
                                    & !(SIFT_PART_FLAG_PACKED_SLOT as u16
                                        | SIFT_PART_PACK_SLOT_MASK))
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
                        nupdate: k as c_int,
                        release: rext.as_ptr().add(r0),
                        nrelease: nr as c_int,
                        committed: &raw mut comm,
                        ..CSiftManifestEdit::default()
                    });
                }
                manifest_commit_many_inner(rel, eds.as_ptr(), eds.len() as c_int)?;
                lg.comm = true;
                let mut dc = F2rCall::new();
                dc.i[0] = 6;
                dc.p[0] = rel;
                dc.u[0] = nupd as u64;
                dc.u[1] = (nrel as u64) + sift_owner_stats.retired.saturating_sub(before_ret);
                host_try(|eb| dc.e(54, eb))?;
            }
            *swapped_out = nupd as c_int;
            Ok(())
        })
    }
}

pub(super) unsafe fn insp_pages_exact_rs(
    rel: *mut c_void,
    nblocks: u32,
    bytes: *mut u64,
    data_pages_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut dp = 0u64;
            for b in 0..nblocks {
                let mut ic = SiftErrBuf::zeroed();
                let st = crate::c_host::sift_host_check_interrupts(&mut ic);
                if st != SiftStatus::Ok {
                    return Err(crate::f2d_storage_ffi::err_from_buf(st, &ic));
                }
                let pb = PgBuf::read(rel, b, BUFFER_LOCK_SHARE)?;
                let page = &*pb.page.cast::<[u8; BLCKSZ]>();
                let is_new = page[14] == 0 && page[15] == 0;
                if is_new {
                    *bytes.add(17) += BLCKSZ as u64;
                    continue;
                }
                let Ok(pv) = PageReader::open(page) else {
                    *bytes.add(17) += BLCKSZ as u64;
                    continue;
                };
                let pt = pv.opaque().page_type;
                if pt == SiftPageType::Free as u16 {
                    *bytes.add(17) += BLCKSZ as u64;
                } else if pt == SiftPageType::Data as u16 {
                    dp += 1;
                } else {
                    let u = (pv.payload().len() + SIFT_PAGE_DATA_OFFSET) as u64;
                    let cat = sift_f2s3_insp_page_cat_rs(pt) as usize;
                    *bytes.add(cat) += u;
                    *bytes.add(18) += (BLCKSZ as u64).saturating_sub(u);
                }
            }
            *data_pages_out = dp;
            Ok(())
        })
    }
}

unsafe fn load_col_stats(
    rel: *mut c_void,
    part: *const crate::f2d_storage_ffi::abi_structs::CSiftPart,
) -> Result<Option<crate::f2_storage::stats::SiftColStatsC>, SiftError> {
    let mut cs = crate::f2_storage::stats::SiftColStatsC {
        hdr: ptr::null(),
        recs: ptr::null(),
        nulls: ptr::null(),
    };
    let mut has = false;
    host_try(|eb| unsafe {
        crate::f2d_storage_ffi::marks_ffi::ext::sift_rs_part_col_stats(
            rel,
            part.cast(),
            (&raw mut cs).cast(),
            &mut has,
            eb,
        )
    })?;
    Ok(has.then_some(cs))
}

pub(super) unsafe fn maint_leaves_part_stats_rs(
    rel: *mut c_void,
    part: *const crate::f2d_storage_ffi::abi_structs::CSiftPart,
    lc: *mut sift_f2_part::rel_view::LeafCensusC,
    ncols: c_int,
    has_cs_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let nc = ncols.max(0) as usize;
            let ds =
                crate::r3_f2_gp_ffi::granule_part_ffi::read::part_dicts_impl(rel, part.cast())?;
            if !ds.is_null() {
                for k in 0..((*ds).n.max(0) as usize) {
                    let e = &*(*ds).dir.add(k);
                    let col = usize::from(e.col);
                    if col < nc {
                        (*lc.add(col)).dict_bytes += e.len as i64;
                    }
                }
            }
            let cs = load_col_stats(rel, part)?;
            *has_cs_out = cs.is_some();
            if let Some(cs) = cs {
                let lim = usize::from((*part).hdr.ncols).min(nc);
                for k in 0..lim {
                    let st = crate::f2_storage::stats::sift_col_stats_get(&cs, k as i32);
                    let row = &mut *lc.add(k);
                    row.nconst += i64::from(st.chunks[0]);
                    row.nfor += i64::from(st.chunks[1]);
                    row.npack += i64::from(st.chunks[2]);
                    row.ninline += i64::from(st.chunks[3]);
                    row.ncodec += i64::from(st.chunks[4]);
                    row.bytes += st.total_bytes as i64;
                }
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn insp_gran_exact_rs(
    rel: *mut c_void,
    part: *const crate::f2d_storage_ffi::abi_structs::CSiftPart,
    leaf: *mut u64,
    nleaf: c_int,
    bytes: *mut u64,
    covered_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2d_storage_ffi::abi::CGranuleDesc;
    use crate::f2d_storage_ffi::f2_root_maint_ffi::inspect::sift_f2s3_insp_chunk_cat_rs;
    use crate::f2d_storage_ffi::granule_abi::{CChunk, CGranuleView};
    unsafe {
        run_ffi(err, || {
            let mut cov = 0u64;
            for g in 0..(*part).hdr.ngranules {
                host_try(|eb| crate::c_host::sift_host_check_interrupts(eb))?;
                let mut gd: CGranuleDesc = core::mem::zeroed();
                let mut v: CGranuleView = core::mem::zeroed();
                crate::f2d_storage_ffi::f2_check_ffi::prims::read_open_granule_inner(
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
                    let mut ch: CChunk = core::mem::zeroed();
                    host_try(|eb| {
                        crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_r3_chunk_open(
                            (&raw const v).cast(),
                            i as c_int,
                            (&raw mut ch).cast(),
                            eb,
                        )
                    })?;
                    let clen = u64::from((*ch.ref_).len);
                    chs += clen;
                    if i >= 1 && (i as c_int) <= nleaf {
                        *leaf.add(i - 1) += clen;
                    } else {
                        let excl = u64::from(ptr::read((&raw const ch._f48).cast::<u32>()));
                        *bytes.add(6) += excl;
                        let cat = sift_f2s3_insp_chunk_cat_rs((*ch.ref_).enc) as usize;
                        *bytes.add(cat) += clen.saturating_sub(excl);
                    }
                }
                let dlen = u64::from(gd.data_len);
                *bytes.add(0) += dlen.saturating_sub(chs);
                cov += dlen;
            }
            *covered_out = cov;
            Ok(())
        })
    }
}

pub(super) unsafe fn insp_col_stats_rs(
    rel: *mut c_void,
    part: *const crate::f2d_storage_ffi::abi_structs::CSiftPart,
    has_out: *mut bool,
    encs_out: *mut u16,
    lens_out: *mut u64,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let cs = load_col_stats(rel, part)?;
            *has_out = cs.is_some();
            if let Some(cs) = cs {
                for k in 0..(ncols.max(0) as usize) {
                    let st = crate::f2_storage::stats::sift_col_stats_get(&cs, k as i32);
                    *encs_out.add(k) = st.dominant_enc;
                    *lens_out.add(k) = st.total_bytes;
                }
            }
            Ok(())
        })
    }
}
