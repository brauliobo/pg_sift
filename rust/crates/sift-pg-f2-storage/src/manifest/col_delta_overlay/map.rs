pub(super) use super::super::col_delta_idx::patch_next;
use super::super::{
    err_from_buf, page_get_used, sift_r3_current_mcxt, sift_r3_pfree, try_alloc, try_realloc,
};
use super::*;
use crate::c::sift_host_check_interrupts;
use crate::f2::manifest::col_delta_types::CSiftColDeltaPatch;
use crate::manifest::col_delta::{CSiftColDeltaChain, cd_att_bit, sift_col_delta_chain_free};
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
fn latest_only(v: &mut [Collected]) -> usize {
    let n = v.len();
    if n == 0 {
        return 0;
    }
    let cmp = |a: &Collected, b: &Collected| {
        cell_cmp(a.granule, &a.p, b.granule, &b.p).then_with(|| a.seq.cmp(&b.seq))
    };
    let mut sorted = true;
    for i in 1..n {
        if cmp(&v[i - 1], &v[i]) == Ordering::Greater {
            sorted = false;
            break;
        }
    }
    if !sorted {
        sift_host::sort::sort_unstable_by(&mut v[..], &mut |a, b| cmp(a, b));
    }
    let mut kept = 0usize;
    for i in 0..n {
        if kept > 0
            && cell_cmp(v[kept - 1].granule, &v[kept - 1].p, v[i].granule, &v[i].p)
                == Ordering::Equal
        {
            v[kept - 1] = v[i];
        } else {
            v[kept] = v[i];
            kept += 1;
        }
    }
    kept
}
unsafe fn own_strings(m: &mut CSiftColDeltaPartMap) -> Result<(), SiftError> {
    unsafe {
        if m.npatches == 0 {
            return Ok(());
        }
        let patches = sift_pg_base::guard::opt_slice_mut(m.patch_pool, m.npatches as usize);
        let total: usize = patches
            .iter()
            .filter(|p| is_string(p))
            .map(|p| p.vlen as usize)
            .sum();
        if total == 0 {
            return Ok(());
        }
        m.strpool = try_alloc(sift_r3_current_mcxt(), total, false, true)?;
        let dst_pool =
            sift_pg_base::guard::opt_slice_mut(m.strpool.cast::<MaybeUninit<u8>>(), total);
        let mut at = 0usize;
        for p in patches {
            if !is_string(p) {
                continue;
            }
            let len = p.vlen as usize;
            if len > 0 {
                let src = sift_pg_base::guard::opt_slice(p.val_bits as usize as *const u8, len);
                dst_pool[at..at + len].write_copy_of_slice(src);
            }
            p.val_bits = dst_pool[at..].as_ptr() as usize as u64;
            at += len;
        }
        Ok(())
    }
}
fn retarget_granules(grans: &mut [CSiftColDeltaGranMap], mut patches: &mut [CSiftColDeltaPatch]) {
    for g in grans {
        let (own, rest) = patches.split_at_mut(g.npatches as usize);
        g.patches = own.as_mut_ptr();
        patches = rest;
    }
}
pub(super) fn first_not_before(patches: &[CSiftColDeltaPatch], attnum: i16, row: u16) -> usize {
    patches.partition_point(|p| (p.attnum, p.row_ordinal) < (attnum, row))
}
unsafe fn map_put(
    m: &mut CSiftColDeltaPartMap,
    granule: u32,
    p: *const CSiftColDeltaPatch,
    n: usize,
    bloom: u64,
    cut: u64,
) {
    unsafe {
        let g = if m.ndirty_granules == 0
            || (*m.grans.add((m.ndirty_granules - 1) as usize)).granule_id != granule
        {
            let idx = m.ndirty_granules as usize;
            m.ndirty_granules += 1;
            let gm = m.grans.add(idx);
            gm.write(CSiftColDeltaGranMap {
                granule_id: granule,
                npatches: 0,
                attnum_bloom: 0,
                delta_cut: 0,
                patches: m.patch_pool.add(m.npatches as usize),
                under: ptr::null(),
            });
            *m.granule_dirty_bits.add((granule / 64) as usize) |= 1u64 << (granule % 64);
            &mut *gm
        } else {
            &mut *m.grans.add((m.ndirty_granules - 1) as usize)
        };
        if n > 0 {
            ptr::copy(p, m.patch_pool.add(m.npatches as usize), n);
        }
        m.npatches += n as u64;
        g.npatches += n as u32;
        g.attnum_bloom |= bloom;
        if cut > g.delta_cut {
            g.delta_cut = cut;
        }
    }
    m.dirty_attnum_bloom |= bloom;
    if cut > m.delta_cut {
        m.delta_cut = cut;
    }
}
pub(super) unsafe fn iter_init(
    it: &mut CSiftColDeltaPatchIter,
    gm: *const CSiftColDeltaGranMap,
    mut nlayers: usize,
    attnum: i16,
    all: bool,
) {
    unsafe {
        it.n = 0;
        if !gm.is_null() && !all && ((*gm).attnum_bloom & cd_att_bit(attnum)) == 0 {
            return;
        }
        let mut cur = gm;
        while !cur.is_null() && nlayers > 0 {
            nlayers -= 1;
            let g = &*cur;
            let patches = sift_pg_base::guard::opt_slice(g.patches, g.npatches as usize);
            let selected = if all {
                patches
            } else {
                let tail = &patches[first_not_before(patches, attnum, 0)..];
                &tail[..tail.partition_point(|p| p.attnum == attnum)]
            };
            if !selected.is_empty() {
                let idx = it.n as usize;
                let range = selected.as_ptr_range();
                it.at[idx] = range.start;
                it.end[idx] = range.end;
                it.n += 1;
            }
            cur = g.under;
        }
    }
}
struct OldCells {
    m: *const CSiftColDeltaPartMap,
    nlayers: usize,
    g: u32,
    it: CSiftColDeltaPatchIter,
    p: *const CSiftColDeltaPatch,
}
impl OldCells {
    unsafe fn begin(m: *const CSiftColDeltaPartMap, nlayers: usize) -> Self {
        unsafe {
            let mut o = Self {
                m,
                nlayers,
                g: 0,
                it: CSiftColDeltaPatchIter {
                    n: 0,
                    at: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
                    end: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
                },
                p: ptr::null(),
            };
            if m.is_null() || nlayers == 0 || { (*m).ndirty_granules } == 0 {
                return o;
            }
            {
                iter_init(&mut o.it, (*m).grans, nlayers, 0, true);
                o.next();
            }
            o
        }
    }
    unsafe fn next(&mut self) {
        unsafe {
            loop {
                self.p = patch_next(&mut self.it);
                if !self.p.is_null() {
                    return;
                }
                self.g += 1;
                if self.g >= (*self.m).ndirty_granules {
                    return;
                }
                iter_init(
                    &mut self.it,
                    (*self.m).grans.add(self.g as usize),
                    self.nlayers,
                    0,
                    true,
                );
            }
        }
    }
}
unsafe fn put_old_before(m: &mut CSiftColDeltaPartMap, o: &mut OldCells, next: Option<&Collected>) {
    unsafe {
        let g = &*(*o.m).grans.add(o.g as usize);
        let mut end = o.p.add(1);
        let mut bloom = cd_att_bit((*o.p).attnum);
        if o.it.n == 1 {
            end = o.it.end[0];
            if let Some(nx) = next
                && nx.granule == g.granule_id
            {
                let patches = sift_pg_base::guard::opt_slice(o.p, end.offset_from(o.p) as usize);
                end =
                    o.p.add(first_not_before(patches, nx.p.attnum, nx.p.row_ordinal));
            }
            o.it.at[0] = end;
            bloom = g.attnum_bloom;
        }
        let cnt = end.offset_from(o.p) as usize;
        map_put(m, g.granule_id, o.p, cnt, bloom, g.delta_cut);
        o.next();
    }
}
unsafe fn map_of(
    old: *const CSiftColDeltaPartMap,
    nlayers: usize,
    v: *mut Collected,
    nv: usize,
    part_gen: u64,
    ngranules: u32,
    tid_bloom: u64,
    merge_capacity: Option<usize>,
    strings: bool,
) -> Result<*mut CSiftColDeltaPartMap, SiftError> {
    unsafe {
        let m_ptr = {
            let cx = sift_r3_current_mcxt();
            let m_ptr: *mut CSiftColDeltaPartMap =
                try_alloc(cx, size_of::<CSiftColDeltaPartMap>(), true, false)?.cast();
            let m = &mut *m_ptr;
            let v_slice = if nv == 0 {
                &[]
            } else {
                sift_pg_base::guard::opt_slice(v, nv)
            };
            let mut ngran_max = u32::from(nv > 0);
            for w in v_slice.windows(2) {
                if w[1].granule != w[0].granule {
                    ngran_max += 1;
                }
            }
            if merge_capacity.is_some_and(|cap| cap > nv) {
                ngran_max += (*old).ndirty_granules;
            }
            m.nlayers = 1;
            m.part_gen = part_gen;
            m.ngranules = ngranules;
            m.dirty_tid_bloom = tid_bloom | old.as_ref().map_or(0, |o| o.dirty_tid_bloom);
            let nwords = (ngranules as usize).div_ceil(64);
            m.granule_dirty_bits =
                try_alloc(cx, nwords.max(1) * size_of::<u64>(), true, false)?.cast();
            m.patch_pool = if let Some(cap) = merge_capacity {
                let bytes = cap.max(1) * size_of::<CSiftColDeltaPatch>();
                try_alloc(cx, bytes, false, true)?.cast()
            } else {
                v.cast()
            };
            m.grans = try_alloc(
                cx,
                (ngran_max.max(1) as usize) * size_of::<CSiftColDeltaGranMap>(),
                false,
                false,
            )?
            .cast();
            m_ptr
        };
        {
            let m = &mut *m_ptr;
            let mut o = OldCells::begin(old, nlayers);
            let mut incoming = (0..nv).map(|i| v.add(i).read()).peekable();
            while !o.p.is_null() || incoming.peek().is_some() {
                let cmp = match (o.p.as_ref(), incoming.peek()) {
                    (Some(p), Some(vn)) => {
                        let old_g = (*(*old).grans.add(o.g as usize)).granule_id;
                        cell_cmp(old_g, p, vn.granule, &vn.p)
                    }
                    (Some(_), None) => Ordering::Less,
                    (None, _) => Ordering::Greater,
                };
                if cmp == Ordering::Less {
                    put_old_before(m, &mut o, incoming.peek());
                } else if let Some(vn) = incoming.next() {
                    map_put(m, vn.granule, &vn.p, 1, cd_att_bit(vn.p.attnum), vn.cut);
                    if cmp == Ordering::Equal {
                        o.next();
                    }
                }
            }
            if strings {
                own_strings(m)?;
            }
            if merge_capacity.is_none() {
                let bytes = (m.npatches as usize) * size_of::<CSiftColDeltaPatch>();
                m.patch_pool = try_realloc(m.patch_pool.cast(), bytes, true)?.cast();
                retarget_granules(
                    sift_pg_base::guard::opt_slice_mut(m.grans, m.ndirty_granules as usize),
                    sift_pg_base::guard::opt_slice_mut(m.patch_pool, m.npatches as usize),
                );
            }
        }
        Ok(m_ptr)
    }
}
pub(super) unsafe fn part_map_ref(map: *mut CSiftColDeltaPartMap) -> *mut CSiftColDeltaPartMap {
    unsafe {
        sift_r3_phase_visit_pm_ref();
        if !map.is_null() {
            let m = &mut *map;
            let prev = m.refcnt;
            m.refcnt = prev + 1;
            if prev == 1 {
                for owner in m.owners {
                    if !owner.is_null() {
                        sift_r3_lru_hold(owner);
                    }
                }
            }
        }
        map
    }
}
unsafe fn lay_over(
    m: &mut CSiftColDeltaPartMap,
    under: *mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    unsafe {
        let u_ref = &*under;
        let total_cap = (m.ndirty_granules + u_ref.ndirty_granules).max(1) as usize;
        let cap_bytes = total_cap * size_of::<CSiftColDeltaGranMap>();
        let g: *mut CSiftColDeltaGranMap =
            try_alloc(sift_r3_current_mcxt(), cap_bytes, false, false)?.cast();
        let (m_grans, u_grans, out_grans) = (
            if m.ndirty_granules == 0 {
                &[]
            } else {
                sift_pg_base::guard::opt_slice(m.grans, m.ndirty_granules as usize)
            },
            if u_ref.ndirty_granules == 0 {
                &[]
            } else {
                sift_pg_base::guard::opt_slice(u_ref.grans, u_ref.ndirty_granules as usize)
            },
            sift_pg_base::guard::opt_slice_mut(
                g.cast::<MaybeUninit<CSiftColDeltaGranMap>>(),
                total_cap,
            ),
        );
        let (mut ms, mut us, mut n) = (m_grans, u_grans, 0usize);
        while !ms.is_empty() || !us.is_empty() {
            let u = us.first();
            let own = !ms.is_empty() && u.is_none_or(|ur| ms[0].granule_id <= ur.granule_id);
            let mut entry = if own {
                let e = ms[0];
                ms = &ms[1..];
                e
            } else {
                CSiftColDeltaGranMap {
                    granule_id: us[0].granule_id,
                    npatches: 0,
                    attnum_bloom: 0,
                    delta_cut: 0,
                    patches: ptr::null_mut(),
                    under: ptr::null(),
                }
            };
            if let Some(ur) = u
                && entry.granule_id == ur.granule_id
            {
                entry.under = ptr::from_ref(ur);
                entry.attnum_bloom |= ur.attnum_bloom;
                entry.delta_cut = entry.delta_cut.max(ur.delta_cut);
                us = &us[1..];
            }
            out_grans[n].write(entry);
            n += 1;
        }
        let nwords = (m.ngranules.min(u_ref.ngranules) as usize).div_ceil(64);
        sift_r3_pfree(m.grans);
        if nwords > 0 {
            let dst_bits = sift_pg_base::guard::opt_slice_mut(m.granule_dirty_bits, nwords);
            let src_bits = sift_pg_base::guard::opt_slice(u_ref.granule_dirty_bits, nwords);
            for (d, &s) in dst_bits.iter_mut().zip(src_bits) {
                *d |= s;
            }
        }
        m.grans = g;
        m.ndirty_granules = n as u32;
        m.dirty_attnum_bloom |= u_ref.dirty_attnum_bloom;
        m.dirty_tid_bloom |= u_ref.dirty_tid_bloom;
        m.delta_cut = m.delta_cut.max(u_ref.delta_cut);
        m.nlayers = u_ref.nlayers + 1;
        m.under = part_map_ref(under);
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_part_map_merge(
    old: *mut CSiftColDeltaPartMap,
    old_goes: bool,
    col: &mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
    out: &mut *mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    unsafe {
        let v_slice = if col.n == 0 {
            &mut []
        } else {
            sift_pg_base::guard::opt_slice_mut(col.v, col.n as usize)
        };
        let n = latest_only(v_slice);
        let (mut under, mut size, mut taken) = (old, n as u64, 0usize);
        let mut strings = !col.strs.is_null();
        let mut frees = old_goes;
        while !under.is_null() {
            let ur = &*under;
            frees = frees && ur.refcnt == 1;
            if !(frees && size >= ur.npatches) && (ur.nlayers as usize) < SIFT_COL_DELTA_MAP_LAYERS
            {
                break;
            }
            size += ur.npatches;
            strings |= !ur.strpool.is_null();
            under = ur.under;
            taken += 1;
        }
        let m = map_of(
            old,
            taken,
            col.v,
            n,
            part_gen,
            ngranules,
            col.tid_bloom,
            Some(size as usize),
            strings,
        )?;
        if !under.is_null() {
            lay_over(&mut *m, under)?;
        }
        *out = m;
        Ok(())
    }
}
unsafe fn part_map_take_inner(
    col: &mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> Result<*mut CSiftColDeltaPartMap, SiftError> {
    unsafe {
        if col.n == 0 {
            return Ok(ptr::null_mut());
        }
        let v_slice = sift_pg_base::guard::opt_slice_mut(col.v, col.n as usize);
        let n = latest_only(v_slice);
        let m = map_of(
            ptr::null(),
            0,
            col.v,
            n,
            part_gen,
            ngranules,
            col.tid_bloom,
            None,
            !col.strs.is_null(),
        )?;
        col.v = ptr::null_mut();
        col.n = 0;
        col.cap = 0;
        Ok(m)
    }
}
pub unsafe fn sift_rs_col_delta_part_map_take(
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
    out: *mut *mut CSiftColDeltaPartMap,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let m = part_map_take_inner(&mut *c, part_gen, ngranules)?;
        *out = m;
        Ok(())
    }
}
unsafe fn build_map(
    chain: &mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    max_cut: u64,
    visible: impl Fn(u32, u32) -> Result<bool, SiftError>,
    notify: impl FnOnce(i32) -> Result<(), SiftError>,
) -> Result<(*mut CSiftColDeltaPartMap, *const c_char), SiftError> {
    unsafe {
        let c = alloc_collector_in_current_cx()?;
        let result = (|| {
            let mut why = ptr::null();
            let mut eb = SiftErrBuf::default();
            let pages = sift_pg_base::guard::opt_slice(
                chain.arena.cast::<[u8; BLCKSZ]>(),
                chain.npages as usize,
            );
            for page in pages {
                let status = sift_host_check_interrupts(&mut eb);
                if status != SiftStatus::Ok {
                    return Err(err_from_buf(status, &eb));
                }
                if let Some(reason) = collect_page_inner(
                    &mut *c,
                    page,
                    0,
                    page_get_used(page),
                    part_gen,
                    ngranules,
                    granule,
                    max_cut,
                    &visible,
                )? {
                    why = reason.as_ptr();
                    break;
                }
            }
            let map = if why.is_null() {
                part_map_take_inner(&mut *c, part_gen, ngranules)?
            } else {
                ptr::null_mut()
            };
            notify(chain.npages)?;
            Ok((map, why))
        })();
        sift_col_delta_chain_free(chain);
        sift_col_delta_collector_free(c);
        result
    }
}
pub unsafe fn sift_rs_col_delta_build_part_map(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    ops: *const c_void,
    why: *mut *const c_char,
    observer: *const c_void,
    out: &mut *mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    unsafe {
        (*out, *why) = build_map(
            &mut *chain,
            part_gen,
            ngranules,
            u32::MAX,
            u64::MAX,
            |xmin, cid| sift_r3_cd_ops_visible_try(ops, xmin, cid),
            |npages| {
                if !observer.is_null() {
                    sift_r3_cd_observer_notify_try(observer, npages)?;
                }
                Ok(())
            },
        )?;
        Ok(())
    }
}

pub unsafe fn sift_rs_col_delta_build_gran_map_at_cut(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    max_cut: u64,
    ops: *const c_void,
    why: *mut *const c_char,
    out: &mut *mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    unsafe {
        (*out, *why) = build_map(
            &mut *chain,
            part_gen,
            ngranules,
            granule,
            max_cut,
            |xmin, cid| sift_r3_cd_ops_visible_try(ops, xmin, cid),
            |_| Ok(()),
        )?;
        Ok(())
    }
}
