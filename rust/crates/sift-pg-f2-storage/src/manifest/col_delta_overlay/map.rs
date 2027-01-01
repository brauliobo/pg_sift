pub(super) use super::super::col_delta_idx::patch_next;
use super::super::{err_from_buf, page_used, sift_r3_pfree, try_alloc, try_realloc};
use super::*;
use crate::c::sift_host_check_interrupts;
use crate::f2::manifest::col_delta_types::CSiftColDeltaPatch;
use crate::manifest::col_delta::{CSiftColDeltaChain, cd_att_bit, sift_col_delta_chain_free};
use core::cmp::Ordering;
use core::ffi::CStr;
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::pg::xact;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgBox};
fn latest_only(v: &mut [Collected]) -> usize {
    let n = v.len();
    if n == 0 {
        return 0;
    }
    let cmp = |a: &Collected, b: &Collected| cell_cmp(a.granule, &a.p, b.granule, &b.p).then_with(|| a.seq.cmp(&b.seq));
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
        if kept > 0 && cell_cmp(v[kept - 1].granule, &v[kept - 1].p, v[i].granule, &v[i].p) == Ordering::Equal {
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
        let total: usize = patches.iter().filter(|p| is_string(p)).map(|p| p.vlen as usize).sum();
        if total == 0 {
            return Ok(());
        }
        m.strpool = try_alloc(McxtRef::from_raw(xact::current_context()), total, false, true)?;
        let dst_pool = sift_pg_base::guard::opt_slice_mut(m.strpool.cast::<MaybeUninit<u8>>(), total);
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
unsafe fn map_put(m: &mut CSiftColDeltaPartMap, granule: u32, patches: &[CSiftColDeltaPatch], bloom: u64, cut: u64) {
    unsafe {
        let g = if m.ndirty_granules == 0 || (*m.grans.add((m.ndirty_granules - 1) as usize)).granule_id != granule {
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
        let n = patches.len();
        if n > 0 {
            ptr::copy(patches.as_ptr(), m.patch_pool.add(m.npatches as usize), n);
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
    gm: Option<&CSiftColDeltaGranMap>,
    mut nlayers: usize,
    attnum: i16,
    all: bool,
) {
    unsafe {
        it.n = 0;
        if !all && gm.is_some_and(|g| g.attnum_bloom & cd_att_bit(attnum) == 0) {
            return;
        }
        let mut cur = gm;
        while let Some(g) = cur
            && nlayers > 0
        {
            nlayers -= 1;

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
            cur = g.under.as_ref();
        }
    }
}
struct OldCells<'a> {
    grans: &'a [CSiftColDeltaGranMap],
    nlayers: usize,
    g: u32,
    it: CSiftColDeltaPatchIter,
    p: *const CSiftColDeltaPatch,
}
impl<'a> OldCells<'a> {
    unsafe fn begin(grans: &'a [CSiftColDeltaGranMap], nlayers: usize) -> Self {
        unsafe {
            let mut o = Self {
                grans,
                nlayers,
                g: 0,
                it: CSiftColDeltaPatchIter {
                    n: 0,
                    at: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
                    end: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
                },
                p: ptr::null(),
            };
            if nlayers == 0 || grans.is_empty() {
                return o;
            }
            {
                iter_init(&mut o.it, grans.first(), nlayers, 0, true);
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
                if self.g as usize >= self.grans.len() {
                    return;
                }
                iter_init(&mut self.it, self.grans.get(self.g as usize), self.nlayers, 0, true);
            }
        }
    }
}
unsafe fn put_old_before(m: &mut CSiftColDeltaPartMap, o: &mut OldCells<'_>, next: Option<&Collected>) {
    unsafe {
        let g = &o.grans[o.g as usize];
        let mut end = o.p.add(1);
        let mut bloom = cd_att_bit((*o.p).attnum);
        if o.it.n == 1 {
            end = o.it.end[0];
            if let Some(nx) = next
                && nx.granule == g.granule_id
            {
                let patches = sift_pg_base::guard::opt_slice(o.p, end.offset_from(o.p) as usize);
                end = o.p.add(first_not_before(patches, nx.p.attnum, nx.p.row_ordinal));
            }
            o.it.at[0] = end;
            bloom = g.attnum_bloom;
        }
        let cnt = end.offset_from(o.p) as usize;
        map_put(m, g.granule_id, sift_pg_base::guard::opt_slice(o.p, cnt), bloom, g.delta_cut);
        o.next();
    }
}
unsafe fn map_of<'a>(
    cx: McxtRef<'a>,
    old: Option<&CSiftColDeltaPartMap>,
    nlayers: usize,
    col: &mut CSiftColDeltaCollector,
    nv: usize,
    part_gen: u64,
    ngranules: u32,
    merge_capacity: Option<usize>,
    strings: bool,
) -> Result<PgBox<'a, CSiftColDeltaPartMap>, SiftError> {
    unsafe {
        let mut map = cx.boxed(CSiftColDeltaPartMap {
            part_gen,
            ngranules,
            nlayers: 1,
            dirty_tid_bloom: col.tid_bloom | old.map_or(0, |o| o.dirty_tid_bloom),
            dirty_attnum_bloom: 0,
            delta_cut: 0,
            ndirty_granules: 0,
            granule_dirty_bits: ptr::null_mut(),
            grans: ptr::null_mut(),
            patch_pool: ptr::null_mut(),
            npatches: 0,
            strpool: ptr::null_mut(),
            cx: ptr::null_mut(),
            owners: [ptr::null_mut(); 2],
            refcnt: 0,
            under: ptr::null_mut(),
            bytes: 0,
        })?;
        let m = &mut *map;
        let v = col.v;
        {
            let v_slice = if nv == 0 { &[] } else { sift_pg_base::guard::opt_slice(v, nv) };
            let mut ngran_max = u32::from(nv > 0);
            for w in v_slice.windows(2) {
                if w[1].granule != w[0].granule {
                    ngran_max += 1;
                }
            }
            if merge_capacity.is_some_and(|cap| cap > nv) {
                ngran_max += old.map_or(0, |m| m.ndirty_granules);
            }
            let nwords = (ngranules as usize).div_ceil(64);
            m.granule_dirty_bits = try_alloc(cx, nwords.max(1) * size_of::<u64>(), true, false)?.cast();
            m.patch_pool = if let Some(cap) = merge_capacity {
                let bytes = cap.max(1) * size_of::<CSiftColDeltaPatch>();
                try_alloc(cx, bytes, false, true)?.cast()
            } else {
                v.cast()
            };
            m.grans =
                try_alloc(cx, (ngran_max.max(1) as usize) * size_of::<CSiftColDeltaGranMap>(), false, false)?.cast();
        }
        {
            let mut o = OldCells::begin(
                old.map_or(&[][..], |m| sift_pg_base::guard::opt_slice(m.grans, m.ndirty_granules as usize)),
                nlayers,
            );
            let mut incoming = (0..nv).map(|i| v.add(i).read()).peekable();
            while !o.p.is_null() || incoming.peek().is_some() {
                let cmp = match (o.p.as_ref(), incoming.peek()) {
                    (Some(p), Some(vn)) => {
                        let old_g = o.grans[o.g as usize].granule_id;
                        cell_cmp(old_g, p, vn.granule, &vn.p)
                    }
                    (Some(_), None) => Ordering::Less,
                    (None, _) => Ordering::Greater,
                };
                if cmp == Ordering::Less {
                    put_old_before(m, &mut o, incoming.peek());
                } else if let Some(vn) = incoming.next() {
                    map_put(m, vn.granule, core::slice::from_ref(&vn.p), cd_att_bit(vn.p.attnum), vn.cut);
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
        Ok(map)
    }
}
pub(super) unsafe fn part_map_ref(mut map: Option<&mut CSiftColDeltaPartMap>) -> Option<&mut CSiftColDeltaPartMap> {
    unsafe {
        sift_r3_phase_visit_pm_ref();
        if let Some(m) = map.as_deref_mut() {
            let prev = m.refcnt;
            m.refcnt = prev + 1;
            if prev == 1 {
                for owner in m.owners {
                    if !owner.is_null() {
                        crate::manifest::core_f2::sift_lru_hold(&*owner.cast(), true);
                    }
                }
            }
        }
        map
    }
}
unsafe fn lay_over(m: &mut CSiftColDeltaPartMap, under: &mut CSiftColDeltaPartMap) -> Result<(), SiftError> {
    unsafe {
        let u_ref = &*under;
        let total_cap = (m.ndirty_granules + u_ref.ndirty_granules).max(1) as usize;
        let cap_bytes = total_cap * size_of::<CSiftColDeltaGranMap>();
        let g: *mut CSiftColDeltaGranMap =
            try_alloc(McxtRef::from_raw(xact::current_context()), cap_bytes, false, false)?.cast();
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
            sift_pg_base::guard::opt_slice_mut(g.cast::<MaybeUninit<CSiftColDeltaGranMap>>(), total_cap),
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
        m.under = part_map_ref(Some(under)).map_or(ptr::null_mut(), ptr::from_mut);
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_part_map_merge<'a>(
    cx: McxtRef<'a>,
    old: Option<&mut CSiftColDeltaPartMap>,
    old_goes: bool,
    col: &mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> Result<PgBox<'a, CSiftColDeltaPartMap>, SiftError> {
    unsafe {
        let v_slice = if col.n == 0 { &mut [] } else { sift_pg_base::guard::opt_slice_mut(col.v, col.n as usize) };
        let n = latest_only(v_slice);
        let (mut under, mut size, mut taken) = (old.as_deref(), n as u64, 0usize);
        let mut strings = !col.strs.is_null();
        let mut frees = old_goes;
        while let Some(ur) = under {
            frees = frees && ur.refcnt == 1;
            if !(frees && size >= ur.npatches) && (ur.nlayers as usize) < SIFT_COL_DELTA_MAP_LAYERS {
                break;
            }
            size += ur.npatches;
            strings |= !ur.strpool.is_null();
            under = ur.under.as_ref();
            taken += 1;
        }
        let mut map = map_of(cx, old.as_deref(), taken, col, n, part_gen, ngranules, Some(size as usize), strings)?;
        if under.is_some() {
            let mut base = old;
            for _ in 0..taken {
                base = base.and_then(|layer| layer.under.as_mut());
            }
            if let Some(layer) = base {
                lay_over(&mut map, layer)?;
            }
        }
        Ok(map)
    }
}
pub unsafe fn sift_rs_col_delta_part_map_take<'a>(
    cx: McxtRef<'a>,
    col: &mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> Result<Option<PgBox<'a, CSiftColDeltaPartMap>>, SiftError> {
    unsafe {
        if col.n == 0 {
            return Ok(None);
        }
        let v_slice = sift_pg_base::guard::opt_slice_mut(col.v, col.n as usize);
        let n = latest_only(v_slice);
        let m = map_of(cx, None, 0, col, n, part_gen, ngranules, None, !col.strs.is_null())?;
        col.v = ptr::null_mut();
        col.n = 0;
        col.cap = 0;
        Ok(Some(m))
    }
}
pub unsafe fn build_map<'a>(
    cx: McxtRef<'a>,
    chain: &mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    max_cut: u64,
    visible: impl Fn(u32, u32) -> Result<bool, SiftError>,
    notify: impl FnOnce(i32) -> Result<(), SiftError>,
) -> Result<(Option<PgBox<'a, CSiftColDeltaPartMap>>, Option<&'static CStr>), SiftError> {
    unsafe {
        let mut c = sift_rs_col_delta_collector_new(cx)?;
        let result = (|| {
            let mut why = None;
            let mut eb = SiftErrBuf::default();
            let pages = sift_pg_base::guard::opt_slice(chain.arena.cast::<[u8; BLCKSZ]>(), chain.npages as usize);
            for page in pages {
                let status = sift_host_check_interrupts(&mut eb);
                if status != SiftStatus::Ok {
                    return Err(err_from_buf(status, &eb));
                }
                if let Some(reason) = collect_page_inner(
                    &mut c,
                    page,
                    0,
                    page_used(page) as u32,
                    part_gen,
                    ngranules,
                    granule,
                    max_cut,
                    &visible,
                )? {
                    why = Some(reason);
                    break;
                }
            }
            let map =
                if why.is_none() { sift_rs_col_delta_part_map_take(cx, &mut c, part_gen, ngranules)? } else { None };
            notify(chain.npages)?;
            Ok((map, why))
        })();
        sift_col_delta_chain_free(chain);
        sift_col_delta_collector_free(c);
        result
    }
}
