#[cfg(feature = "host-pg")]
use crate::dml::store_ks::CSiftDirPart;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::table::col::live::SiftSegEntryC;
use crate::table::host_helpers::{host_alloc, host_free, host_realloc};
use core::cell::Cell;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
#[cfg(feature = "host-pg")]
use sift_f1_store::dirchain::ChainRef;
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
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDirPartsC {
    of: *mut SiftPartOfC,
    n: c_int,
    max: c_int,
}
impl SiftDirPartsC {
    pub(crate) fn is_empty(&self) -> bool {
        self.n == 0
    }
}
sift_pg_base::pg_backend_local! {
    static CUR_PARTS: Cell<*mut SiftDirPartsC> = const { Cell::new(ptr::null_mut()) };
}
pub fn sift_rs_dirpart_set_cur(e: Option<&mut SiftDirPartsC>) {
    CUR_PARTS.with(|c| c.set(e.map_or(ptr::null_mut(), core::ptr::from_mut)));
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Debug)]
pub struct SiftDirChangeHead {
    pub func: Option<unsafe extern "C-unwind" fn(*mut u8, *mut u8, *mut u8, *mut u8)>,
    pub arg: *mut u8,
}
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_dirpart_mutate(
    e: Option<&mut SiftDirPartsC>,
    chg: *const SiftDirChangeHead,
    meta: *mut u8,
    dir: *mut u8,
    extra: *mut u8,
) {
    sift_rs_dirpart_set_cur(e);
    let res = sift_pg_base::pg::guard(|| unsafe {
        if let Some(func) = (*chg).func {
            func(meta, dir, extra, (*chg).arg);
        }
    });
    sift_rs_dirpart_set_cur(None);
    sift_pg_base::pg::error::callback_result(res.map_err(sift_host::SiftError::from));
}
fn part_add(e: &mut SiftDirPartsC, generation: u64, lineage: u64, lo: Option<&[u8; SIFT_BOUND_BYTES]>) {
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
        let mut entry = SiftPartOfC { r#gen: generation, lineage, lo: [0u8; SIFT_BOUND_BYTES] };
        if let Some(b) = lo {
            entry.lo = *b;
        }
        crate::guard::opt_slice_mut(e.of, idx + 1)[idx] = entry;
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
#[cfg(feature = "host-pg")]
pub(crate) fn sift_dirpart_open(er: &mut SiftDirPartsC, leaves: &[ChainRef], old_sl: &[SiftSegEntryC]) {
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
        let (e, old_s, neu_s) =
            (&mut *e_ptr, opt_slice(old, nold.max(0) as usize), opt_slice(neu, nneu.max(0) as usize));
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
        while !e.is_empty() {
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
            let lo_ref = if lo_sl.is_empty() { None } else { Some(&lo_sl[j]) };
            part_add(e, ne.r#gen, id, lo_ref);
        }
        part_sort(e);
    }
}
pub fn sift_dir_part_inherit(old_s: &[u64], neu_s: &[SiftSegEntryC]) {
    unsafe {
        let Some(e) = CUR_PARTS.with(Cell::get).as_mut() else { return };
        if old_s.is_empty() || neu_s.is_empty() {
            return;
        }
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
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_dirpart_arrange(
    er: &SiftDirPartsC,
    segs: &mut [SiftSegEntryC],
    leaf_cap: u32,
) -> Result<Vec<CSiftDirPart>, usize> {
    unsafe {
        let nu = segs.len();
        let of_sl = opt_slice(er.of, er.n.max(0) as usize);
        let seg_slice = segs;
        let mut refs: Vec<(u64, [u8; SIFT_BOUND_BYTES], usize)> = Vec::new();
        for (i, s) in seg_slice.iter().enumerate() {
            if let Some(idx) = part_find_idx(er, s.r#gen) {
                let p = of_sl[idx];
                refs.push((p.lineage, p.lo, i));
            }
        }
        sift_host::sort::sort_unstable_by(&mut refs[..], &mut |a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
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
                groups.push(Group { lineage: lin, lo, first: at, from: r, len: 1 });
            } else if let Some(last) = groups.last_mut() {
                last.len += 1;
            }
        }
        for g in &groups {
            if (g.len as u32) > leaf_cap {
                return Err(g.len);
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
        let mut parts = Vec::with_capacity(groups.len());
        for g in &groups {
            parts.push(CSiftDirPart { lineage: g.lineage, first: out.len() as u32, n: g.len as u32, lo: g.lo });
            for &(_, _, at) in &refs[g.from..g.from + g.len] {
                out.push(seg_slice[at]);
            }
        }
        seg_slice.copy_from_slice(&out);
        Ok(parts)
    }
}
pub extern "C" fn sift_dirpart_leave(e: Option<&mut SiftDirPartsC>) {
    unsafe {
        if let Some(er) = e
            && !er.of.is_null()
        {
            host_free(er.of);
        }
    }
}
