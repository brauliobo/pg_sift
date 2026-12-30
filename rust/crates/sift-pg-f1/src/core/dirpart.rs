use crate::dml::store_ks::{CSiftChainRef, CSiftDirPart};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::table::col::live::SiftSegEntryC;
use crate::table::host_helpers::{host_alloc, host_free, host_realloc};
use core::cell::Cell;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
/// C-ABI mirror of `SiftPartOf` in `src/core/f1/lane.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartOfC {
    pub r#gen: u64,
    pub lineage: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}
/// C-ABI mirror of `SiftDirParts` in `src/core/f1/lane.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirPartsC {
    pub of: *mut SiftPartOfC,
    pub n: c_int,
    pub max: c_int,
}
/// C-ABI mirror of `SiftDirChain` in `src/core/f1/dirchain/dirchain.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirChainC {
    pub root: u32,
    pub nall: u32,
    pub ninner: u32,
    pub inner: *mut core::ffi::c_void,
    pub nleaves: u32,
    pub leaf: *mut CSiftChainRef,
    pub blocks: *mut u32,
    pub nblocks: c_int,
    pub maxblocks: c_int,
}
sift_pg_base::pg_backend_local! {
    static CUR_PARTS: Cell<*mut SiftDirPartsC> = const { Cell::new(ptr::null_mut()) };
}
pub unsafe extern "C" fn sift_rs_dirpart_set_cur(e: *mut SiftDirPartsC) {
    CUR_PARTS.with(|c| c.set(e));
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dirpart_get_cur() -> *mut SiftDirPartsC {
    CUR_PARTS.with(Cell::get)
}
fn part_add(
    e: &mut SiftDirPartsC,
    generation: u64,
    lineage: u64,
    lo: Option<&[u8; SIFT_BOUND_BYTES]>,
) {
    unsafe {
        if e.n == e.max {
            e.max = (e.max * 2).max(16);
            let bytes = (e.max as usize) * size_of::<SiftPartOfC>();
            e.of = if e.of.is_null() {
                host_alloc(ptr::null_mut(), bytes, 8, false).cast::<SiftPartOfC>()
            } else {
                host_realloc(e.of.cast(), bytes).cast::<SiftPartOfC>()
            };
        }
        let idx = e.n as usize;
        let mut entry = SiftPartOfC {
            r#gen: generation,
            lineage,
            lo: [0u8; SIFT_BOUND_BYTES],
        };
        if let Some(b) = lo {
            entry.lo = *b;
        }
        opt_slice_mut(e.of, e.max as usize)[idx] = entry;
        e.n += 1;
    }
}
fn part_sort(e: &mut SiftDirPartsC) {
    let n = e.n.max(0) as usize;
    if n > 1 && !e.of.is_null() {
        let s = unsafe { crate::guard::opt_slice_mut(e.of, n) };
        sift_host::sort::sort_unstable_by_key(&mut s[..], |p| p.r#gen);
    }
}
fn part_find_idx(e: &SiftDirPartsC, generation: u64) -> Option<usize> {
    let n = e.n.max(0) as usize;
    if n == 0 || e.of.is_null() {
        return None;
    }
    let s = unsafe { crate::guard::opt_slice(e.of, n) };
    s.binary_search_by_key(&generation, |p| p.r#gen).ok()
}
pub unsafe fn sift_dirpart_open(
    e: *mut SiftDirPartsC,
    chain: *const SiftDirChainC,
    old: *const SiftSegEntryC,
) {
    unsafe {
        if e.is_null() || chain.is_null() || old.is_null() {
            return;
        }
        let (er, cr) = (&mut *e, &*chain);
        let nleaves = cr.nleaves as usize;
        if nleaves == 0 || cr.leaf.is_null() {
            return;
        }
        let leaves = opt_slice(cr.leaf, nleaves);
        let total_old: usize = leaves.iter().map(|lf| usize::from(lf.n)).sum();
        let old_sl = opt_slice(old, total_old);
        let mut at = 0usize;
        for lf in leaves {
            let cnt = usize::from(lf.n);
            if lf.lineage != 0 {
                for seg in &old_sl[at..at + cnt] {
                    part_add(er, seg.r#gen, lf.lineage, Some(&lf.lo));
                }
            }
            at += cnt;
        }
        part_sort(er);
    }
}
pub unsafe extern "C" fn sift_dir_part_replace(
    old: *const u64,
    nold: c_int,
    neu: *const SiftSegEntryC,
    nneu: c_int,
    lo: *const [u8; SIFT_BOUND_BYTES],
) {
    unsafe {
        let e_ptr = CUR_PARTS.with(Cell::get);
        if e_ptr.is_null() {
            return;
        }
        let (e, old_s, neu_s) = (
            &mut *e_ptr,
            opt_slice(old, nold.max(0) as usize),
            opt_slice(neu, nneu.max(0) as usize),
        );
        let mut lin: Vec<u64> = Vec::with_capacity(old_s.len());
        let en = e.n.max(0) as usize;
        for &g in old_s {
            if let Some(idx) = part_find_idx(e, g) {
                let l = opt_slice(e.of, en)[idx].lineage;
                if !lin.contains(&l) {
                    lin.push(l);
                }
            }
        }
        for &g in old_s {
            if let Some(idx) = part_find_idx(e, g) {
                opt_slice_mut(e.of, en)[idx].r#gen = u64::MAX;
            }
        }
        part_sort(e);
        let of_sl = opt_slice(e.of, e.n.max(0) as usize);
        while e.n > 0 {
            if of_sl[(e.n - 1) as usize].r#gen == u64::MAX {
                e.n -= 1;
            } else {
                break;
            }
        }
        let (m, nn) = (lin.len(), neu_s.len());
        let lo_sl = opt_slice(lo, nn);
        for (j, ne) in neu_s.iter().enumerate() {
            let mut id = ne.r#gen;
            if m > 0 && nn == 1 {
                id = lin.iter().copied().min().unwrap_or(id);
            } else if m > 0 && nn < m {
                let k0 = (j * m) / nn;
                let k1 = ((j + 1) * m) / nn;
                id = lin[k0];
                for &lk in &lin[k0..k1] {
                    id = id.min(lk);
                }
            } else if m > 0 && (nn - 1 - j) < m {
                id = lin[m - 1 - (nn - 1 - j)];
            }
            let lo_ref = if lo_sl.is_empty() {
                None
            } else {
                Some(&lo_sl[j])
            };
            part_add(e, ne.r#gen, id, lo_ref);
        }
        part_sort(e);
    }
}
pub unsafe extern "C" fn sift_dir_part_inherit(
    old: *const u64,
    nold: c_int,
    neu: *const SiftSegEntryC,
    nneu: c_int,
) {
    unsafe {
        let e_ptr = CUR_PARTS.with(Cell::get);
        if e_ptr.is_null() || nold <= 0 || old.is_null() || nneu <= 0 || neu.is_null() {
            return;
        }
        let (e, old_s, neu_s) = (
            &mut *e_ptr,
            opt_slice(old, nold.max(0) as usize),
            opt_slice(neu, nneu.max(0) as usize),
        );
        let of_sl = opt_slice(e.of, e.n.max(0) as usize);
        let mut home: Option<SiftPartOfC> = None;
        for &g in old_s {
            let Some(idx) = part_find_idx(e, g) else {
                return;
            };
            let p = of_sl[idx];
            if let Some(h) = home
                && h.lineage != p.lineage
            {
                return;
            }
            home = Some(p);
        }
        let Some(h) = home else {
            return;
        };
        for ne in neu_s {
            part_add(e, ne.r#gen, h.lineage, Some(&h.lo));
        }
        part_sort(e);
    }
}
pub unsafe fn sift_rs_dirpart_arrange(
    e: *const SiftDirPartsC,
    segs: &mut [SiftSegEntryC],
    n: c_int,
    leaf_cap: u32,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    unsafe {
        if e.is_null() || parts.is_null() || n < 0 {
            return 0;
        }
        let (er, nu) = (&*e, n as usize);
        let of_sl = opt_slice(er.of, er.n.max(0) as usize);
        let seg_slice = segs;
        let mut refs: Vec<(u64, [u8; SIFT_BOUND_BYTES], usize)> = Vec::new();
        for (i, s) in seg_slice.iter().enumerate() {
            if let Some(idx) = part_find_idx(er, s.r#gen) {
                let p = of_sl[idx];
                refs.push((p.lineage, p.lo, i));
            }
        }
        sift_host::sort::sort_unstable_by(&mut refs[..], &mut |a, b| {
            a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2))
        });
        struct Group {
            lineage: u64,
            lo: [u8; SIFT_BOUND_BYTES],
            first: usize,
            from: usize,
            len: usize,
        }
        let mut groups: Vec<Group> = Vec::new();
        for (r, &(lin, lo, at)) in refs.iter().enumerate() {
            if r == 0 || lin != refs[r - 1].0 {
                groups.push(Group {
                    lineage: lin,
                    lo,
                    first: at,
                    from: r,
                    len: 1,
                });
            } else if let Some(last) = groups.last_mut() {
                last.len += 1;
            }
        }
        for g in &groups {
            if (g.len as u32) > leaf_cap {
                return -(g.len as i32);
            }
        }
        sift_host::sort::sort_unstable_by(&mut groups[..], &mut |a, b| {
            a.lo.cmp(&b.lo).then_with(|| a.first.cmp(&b.first))
        });
        let mut out = Vec::with_capacity(nu);
        for s in seg_slice.iter() {
            if part_find_idx(er, s.r#gen).is_none() {
                out.push(*s);
            }
        }
        let ng = groups.len();
        let parts_ptr = host_alloc(
            ptr::null_mut(),
            ng.max(1) * size_of::<CSiftDirPart>(),
            8,
            false,
        )
        .cast::<CSiftDirPart>();
        let parts_sl = opt_slice_mut(parts_ptr, ng);
        for (slot, g) in parts_sl.iter_mut().zip(&groups) {
            *slot = CSiftDirPart {
                lineage: g.lineage,
                first: out.len() as u32,
                n: g.len as u32,
                lo: g.lo,
            };
            for &(_, _, at) in &refs[g.from..g.from + g.len] {
                out.push(seg_slice[at]);
            }
        }
        seg_slice.copy_from_slice(&out);
        *parts = parts_ptr;
        ng as i32
    }
}
pub unsafe extern "C" fn sift_dirpart_leave(e: *mut SiftDirPartsC) {
    unsafe {
        if let Some(er) = e.as_ref()
            && !er.of.is_null()
        {
            host_free(er.of);
        }
    }
}
