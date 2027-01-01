use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::common::{corrupt_err, invalid_err, raw_slice, raw_slice_mut, scope_alloc, scope_free};
use crate::f2::storage::l0::delvec::dv_delta::{dvd_gran_union_impl, dvd_read_granule_impl, dvd_read_tail_impl};
use crate::f2::storage::l0::delvec::{
    CDv, CDvGran, CDvGranuleEntry, CDvHeaderData, CDvMark, CDvWalk, CDvXmaxEntry, CXidCacheBuf, CXidHorizonCacheBuf,
    INVALID_BLOCK_NUMBER, SIFT_DV_ALL_DEAD, SIFT_DV_BITMAP, SIFT_DV_MAX_EXTENTS, SIFT_DVG_KIND_MASK,
    SIFT_FSM_MAX_EXTENT, SIFT_H_ABORTED, SIFT_PAGE_PAYLOAD, SiftR3DvdDeserializeArgs, dv_entries_off, dv_horizon_open,
    fxid_follows, fxid_is_valid, payload_bytes, read_dv_page, sift_r3_dv_horizon_status_try,
    sift_r3_dv_vis_deleted_cached_try, sift_r3_dv_xid_fxid_at, sift_r3_dvd_deserialize, xid_is_normal, xid_is_valid,
};
use crate::f2::storage::l0::delvec_wire::sift_dvd_check_stream;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::xid::fxid_older;
use sift_f2_l0::delvec_algo::dv_gran_merge_union;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
#[derive(Copy, Clone)]
pub(super) struct Tup {
    pub(super) granule: u32,
    pub(super) row: u16,
    pub(super) x: CDvXmaxEntry,
    pub(super) seq: c_int,
}
#[derive(Debug)]
pub(super) enum ImageGran {
    Base(CDvGranuleEntry),
    Patch(CDvGran),
}
impl ImageGran {
    pub(super) fn id(&self) -> u32 {
        match self {
            Self::Base(entry) => entry.granule_id,
            Self::Patch(g) => g.granule_id,
        }
    }
}
#[derive(Debug)]
pub struct CDvImage {
    bytes: *const [u8],
    slots: *const [ImageGran],
}
impl CDvImage {
    pub(super) unsafe fn new(bytes: &[u8], slots: &[ImageGran]) -> Self {
        Self { bytes, slots }
    }
    pub(super) fn bytes(&self) -> &[u8] {
        unsafe { &*self.bytes }
    }
    pub(super) fn slots(&self) -> &[ImageGran] {
        unsafe { &*self.slots }
    }
    pub(crate) fn header(&self) -> &CDvHeaderData {
        unsafe { &*self.bytes().as_ptr().cast() }
    }
    pub(crate) fn dead(&self, granule: u32, row: u16) -> bool {
        let slots = self.slots();
        let Ok(idx) = slots.binary_search_by_key(&granule, ImageGran::id) else { return false };
        match &slots[idx] {
            ImageGran::Base(entry) => raw_dead(entry, self.bytes(), row),
            ImageGran::Patch(g) => unsafe { raw_slice(g.rows, g.ndead as usize) }.binary_search(&row).is_ok(),
        }
    }
}
pub(super) use crate::f2::storage::l0::del::pend::alloc_huge;
pub(super) fn xmax_bounds(g: &CDvGran, next: u64) -> (u64, u64) {
    let mut lo = 0u64;
    let mut hi = 0u64;
    for r in 0..g.ndead as usize {
        let xm = unsafe { (*g.xmax.add(r)).xmax };
        if xid_is_valid(xm) {
            let f = sift_r3_dv_xid_fxid_at(next, xm);
            lo = fxid_older(lo, f);
            if !fxid_is_valid(hi) || fxid_follows(f, hi) {
                hi = f;
            }
        }
    }
    (lo, hi)
}
pub(super) fn merge_rows(g: &mut CDvGran, base: Option<&CDvGran>, m: &[Tup]) -> Result<(), SiftError> {
    let bnd = base.map_or(0, |b| b.ndead.max(0) as usize);
    let cap = (bnd + m.len()).max(1);
    g.rows = scope_alloc(cap * 2, false)?.cast();
    g.xmax = scope_alloc(cap * core::mem::size_of::<CDvXmaxEntry>(), false)?.cast();
    let (br, bx_raw, out_r, out_x_raw) = unsafe {
        let (br, bx) = match base {
            Some(b) => (raw_slice(b.rows, bnd), raw_slice(b.xmax, bnd)),
            None => (&[][..], &[][..]),
        };
        (br, bx, raw_slice_mut(g.rows, cap), raw_slice_mut(g.xmax, cap))
    };
    let bx: Vec<(u32, u32)> = bx_raw.iter().map(|e| (e.xmax, e.cmax)).collect();
    let mr: Vec<u16> = m.iter().map(|t| t.row).collect();
    let mx: Vec<(u32, u32)> = m.iter().map(|t| (t.x.xmax, t.x.cmax)).collect();
    let mut ox = vec![(0u32, 0u32); cap];
    let k = dv_gran_merge_union(br, &bx, &mr, &mx, out_r, &mut ox);
    for (dst, &(xmax, cmax)) in out_x_raw.iter_mut().take(k).zip(ox.iter()) {
        *dst = CDvXmaxEntry { xmax, cmax };
    }
    g.ndead = k as i32;
    Ok(())
}
pub(super) fn marks_sorted(ms: &[CDvMark], grows: &[u16]) -> Result<Vec<Tup>, SiftError> {
    let mut v = Vec::with_capacity(ms.len());
    for (k, mk) in ms.iter().enumerate() {
        if (mk.granule as usize) >= grows.len() || mk.row >= grows[mk.granule as usize] {
            return Err(invalid_err(format!("sift: row {} of granule {} is not in the part", mk.row, mk.granule)));
        }
        v.push(Tup {
            granule: mk.granule,
            row: mk.row,
            x: CDvXmaxEntry { xmax: mk.xmax, cmax: mk.cmax },
            seq: k as i32,
        });
    }
    sift_host::sort::sort_unstable_by(&mut v[..], &mut |a, b| {
        a.granule.cmp(&b.granule).then_with(|| a.row.cmp(&b.row)).then_with(|| a.seq.cmp(&b.seq))
    });
    Ok(v)
}
pub(super) fn marks_run(t: &mut [Tup], i: &mut usize, gid: u32) -> (usize, usize) {
    let start = *i;
    let cnt = t[start..].iter().take_while(|x| x.granule == gid).count();
    let mut m = 0usize;
    for j in start..start + cnt {
        if j == start || t[j].row != t[j - 1].row {
            t[start + m] = t[j];
            m += 1;
        }
    }
    *i = start + cnt;
    (start, m)
}
pub(super) fn dv_row_seen(
    g: &CDvGran,
    i: usize,
    snap: *mut sift_abi::HostSnap,
    xc: &mut CXidCacheBuf,
) -> Result<bool, SiftError> {
    if snap.is_null() || g.xmax.is_null() {
        return Ok(true);
    }
    let x = unsafe { *g.xmax.add(i) };
    sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        sift_r3_dv_vis_deleted_cached_try(xc, x.xmax, x.cmax, output, eb)
    })
}
pub(crate) fn read_stream_impl(
    rel: &HostRel,
    desc: &CSiftPartDesc,
    len_out: &mut u32,
) -> Result<*mut c_char, SiftError> {
    let (dv_blk, dv_nblocks, dv_gen) = (desc.dv_blk, desc.dv_nblocks, desc.dv_gen);
    let (d_ngran, part_gen) = (desc.ngranules, desc.part_gen);
    let mut page0 = [0u8; SIFT_PAGE_PAYLOAD];
    let used = read_dv_page(rel, dv_blk, dv_gen, &mut page0)?.0;
    let hsz = core::mem::size_of::<CDvHeaderData>();
    if (used as usize) < hsz {
        return Err(corrupt_err(format!("The deletion vector at block {dv_blk} is shorter than its header.")));
    }
    let mut h = CDvHeaderData::default();
    unsafe { sift_pg_base::guard::copy_opt(page0.as_ptr(), (&raw mut h).cast(), hsz) };
    if d_ngran != 0 && h.ngranules != d_ngran {
        return Err(corrupt_err(format!(
            "The deletion vector at block {dv_blk} covers {} granules, its part has {d_ngran}.",
            h.ngranules
        )));
    }
    *len_out = h.stream_len;
    let slen = h.stream_len as u64;
    let nextents = h.nextents;
    let ngranules = h.ngranules;
    if nextents > 1 {
        let exts = extent_directory(&page0[..used as usize], nextents).ok_or_else(|| {
            corrupt_err(format!("The deletion vector at block {dv_blk} has an invalid extent count {nextents}."))
        })?;
        let data_blocks: u64 = exts.clone().map(|e| e.nblocks as u64).sum();
        if (slen as usize) < hsz || data_blocks + 1 != dv_nblocks as u64 || slen > payload_bytes(data_blocks) {
            return Err(corrupt_err(format!(
                "The deletion vector at block {dv_blk} claims {} bytes in {dv_nblocks} blocks.",
                h.stream_len
            )));
        }
        let bytes = alloc_huge(slen as usize, false)?.cast::<u8>();
        let mut from = 0u64;
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        for ext in exts {
            if from >= slen {
                break;
            }
            for p in 0..ext.nblocks {
                if from >= slen {
                    break;
                }
                let blk = (ext.start as u64 + p as u64) as u32;
                if let Err(e) = read_dv_page(rel, blk, dv_gen, &mut page_buf) {
                    unsafe { scope_free(bytes) };
                    return Err(e);
                }
                let take = (slen - from).min(SIFT_PAGE_PAYLOAD as u64) as usize;
                unsafe { sift_pg_base::guard::copy_opt(page_buf.as_ptr(), bytes.add(from as usize), take) };
                from += SIFT_PAGE_PAYLOAD as u64;
            }
        }
        let mut sh = CDvHeaderData::default();
        unsafe { sift_pg_base::guard::copy_opt(bytes, (&raw mut sh).cast(), hsz) };
        if sh.ngranules != ngranules {
            unsafe { scope_free(bytes) };
            return Err(corrupt_err(format!(
                "The deletion vector at block {dv_blk} covers {} granules in its stream, {ngranules} in its header.",
                sh.ngranules
            )));
        }
        return Ok(bytes.cast());
    }
    if (slen as usize) < hsz || slen > payload_bytes(dv_nblocks as u64) {
        return Err(corrupt_err(format!(
            "The deletion vector at block {dv_blk} claims {} bytes in {dv_nblocks} blocks.",
            h.stream_len
        )));
    }
    let _ = part_gen;
    let bytes = alloc_huge(slen as usize, false)?.cast::<u8>();
    let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
    for (p, from) in (0..slen).step_by(SIFT_PAGE_PAYLOAD).enumerate() {
        let src = if p == 0 {
            page0.as_ptr()
        } else {
            let blk = (dv_blk as u64 + p as u64) as u32;
            if let Err(e) = read_dv_page(rel, blk, dv_gen, &mut page_buf) {
                unsafe { scope_free(bytes) };
                return Err(e);
            }
            page_buf.as_ptr()
        };
        let take = (slen - from).min(SIFT_PAGE_PAYLOAD as u64) as usize;
        unsafe { sift_pg_base::guard::copy_opt(src, bytes.add(from as usize), take) };
    }
    Ok(bytes.cast())
}
pub(super) fn gran_unabort(g: &mut CDvGran, hc: &mut CXidHorizonCacheBuf) -> Result<bool, SiftError> {
    unsafe {
        let mut k = 0usize;
        for r in 0..g.ndead as usize {
            let xm = (*g.xmax.add(r)).xmax;
            if xid_is_normal(xm) && sift_r3_dv_horizon_status_try(hc, xm) == SIFT_H_ABORTED {
                continue;
            }
            *g.rows.add(k) = *g.rows.add(r);
            *g.xmax.add(k) = *g.xmax.add(r);
            k += 1;
        }
        if k == g.ndead as usize {
            return Ok(false);
        }
        g.ndead = k as i32;
        let (_, hi) = xmax_bounds(g, hc.next_fxid());
        g.xid_max = hi;
        Ok(true)
    }
}
pub unsafe fn sift_r3_dv_walk_begin(
    w: &mut CDvWalk,
    rel: &HostRel,
    desc: &CSiftPartDesc,
    granule_rows: *const u16,
) -> Result<(), SiftError> {
    unsafe {
        let (part_gen, dv_gen) = (desc.part_gen, desc.dv_gen);
        let tail = scope_alloc(core::mem::size_of::<CDv>(), true)?.cast::<CDv>();
        *w = CDvWalk {
            rel: rel.as_ptr(),
            dv_gen,
            granule_rows,
            bytes: ptr::null(),
            len: 0,
            base_len: 0,
            e: 0,
            t: 0,
            tail,
            ent: ptr::null(),
            patched: false,
            _pad: [0; 7],
        };
        let mut slen = 0u32;
        let bytes = read_stream_impl(rel, desc, &mut slen)?;
        w.bytes = bytes;
        w.len = slen;
        (*tail).gran = scope_alloc(core::mem::size_of::<CDvGran>(), true)?.cast();
        let mut why = sift_dvd_check_stream(w.bytes, w.len, part_gen, dv_gen, &mut w.base_len);
        if why.is_null() && w.base_len < w.len {
            let hz = dv_horizon_open()?;
            let ngranules = (*w.bytes.cast::<CDvHeaderData>()).ngranules;
            why = dvd_read_tail_impl(
                &mut *w.tail,
                &raw_slice(w.bytes.cast(), w.len as usize)[w.base_len as usize..],
                raw_slice(granule_rows, ngranules as usize),
                &hz.ops,
            )?;
        }
        if !why.is_null() {
            let msg = CStr::from_ptr(why).to_string_lossy();
            return Err(corrupt_err(format!("The deletion vector {dv_gen} is damaged: {msg}.")));
        }
        Ok(())
    }
}
pub(crate) unsafe fn dv_walk_next_impl(w: &mut CDvWalk, g: &mut CDvGran) -> Result<bool, SiftError> {
    unsafe {
        let h = &*w.bytes.cast::<CDvHeaderData>();
        let ent_off = dv_entries_off(h, raw_slice(w.bytes.cast(), w.base_len as usize))?;
        let (ent, tail) = (w.bytes.add(ent_off).cast::<CDvGranuleEntry>(), &*w.tail);
        let e = w.e;
        let t = w.t;
        if e == h.ndirty_granules && t == tail.ndirty {
            return Ok(false);
        }
        let gid = if e == h.ndirty_granules {
            (*tail.gran.add(t as usize)).granule_id
        } else if t == tail.ndirty {
            (*ent.add(e as usize)).granule_id
        } else {
            let (eg, tg) = ((*ent.add(e as usize)).granule_id, (*tail.gran.add(t as usize)).granule_id);
            eg.min(tg)
        };
        let dv_gen = w.dv_gen;
        if gid >= h.ngranules {
            return Err(corrupt_err(format!("The deletion vector {dv_gen} names granule {gid} of {}.", h.ngranules)));
        }
        w.ent = if e < h.ndirty_granules && (*ent.add(e as usize)).granule_id == gid {
            w.e += 1;
            ent.add(e as usize)
        } else {
            ptr::null()
        };
        w.patched = t < tail.ndirty && (*tail.gran.add(t as usize)).granule_id == gid;
        *g = CDvGran {
            granule_id: gid,
            granule_rows: *w.granule_rows.add(gid as usize),
            _pad0: 0,
            ndead: 0,
            _pad1: 0,
            rows: scope_alloc(1, false)?.cast(),
            xmax: scope_alloc(1, false)?.cast(),
            xid_max: 0,
        };
        let mut why: *const c_char = ptr::null();
        if !w.ent.is_null() {
            scope_free(g.rows);
            scope_free(g.xmax);
            let prev = (w.ent > ent).then(|| &*w.ent.sub(1));
            why = dvd_read_granule_impl(
                g,
                &*w.ent,
                prev,
                h,
                raw_slice(w.bytes.cast(), w.base_len as usize),
                raw_slice(w.granule_rows, h.ngranules as usize),
            )?;
        }
        if !why.is_null() {
            let msg = CStr::from_ptr(why).to_string_lossy();
            return Err(corrupt_err(format!("The deletion vector {dv_gen} is damaged: {msg}.")));
        }
        if w.patched {
            let ti = w.t as usize;
            w.t += 1;
            dvd_gran_union_impl(g, &*tail.gran.add(ti))?;
        }
        Ok(true)
    }
}
fn extent_directory(page: &[u8], count: u32) -> Option<impl ExactSizeIterator<Item = CExtent> + Clone + '_> {
    let n = count as usize;
    if n > SIFT_DV_MAX_EXTENTS {
        return None;
    }
    let start = size_of::<CDvHeaderData>();
    let bytes = page.get(start..start + n * size_of::<CExtent>())?;
    Some(
        bytes
            .chunks_exact(size_of::<CExtent>())
            .map(|b| CExtent { start: sift_abi::bytes::u32_at(b, 0), nblocks: sift_abi::bytes::u32_at(b, 4) }),
    )
}
pub(super) fn with_dv_extents<T>(
    rel: &HostRel,
    d: &CSiftPartDesc,
    f: impl FnOnce(&[CExtent]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let (start, nblocks) = (d.dv_blk, d.dv_nblocks);
    if start == INVALID_BLOCK_NUMBER {
        return f(&[]);
    }
    if nblocks > SIFT_FSM_MAX_EXTENT as u32 {
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let (used, _) = read_dv_page(rel, start, d.dv_gen, &mut page)?;
        let n = sift_abi::bytes::u32_at(&page, core::mem::offset_of!(CDvHeaderData, nextents));
        if n > 1
            && let Some(dir) = extent_directory(&page[..used as usize], n)
        {
            let mut extents = Vec::with_capacity(dir.len() + 1);
            extents.push(CExtent { start, nblocks: 1 });
            extents.extend(dir);
            return f(&extents);
        }
    }
    f(&[CExtent { start, nblocks }])
}
pub(crate) unsafe fn dv_read_stream_impl(
    rel: &HostRel,
    desc: &CSiftPartDesc,
    granule_rows: *const u16,
    stream_len: *mut u32,
) -> Result<*mut CDv, SiftError> {
    unsafe {
        let mut len = 0u32;
        let bytes = read_stream_impl(rel, desc, &mut len)?;
        *stream_len = len;
        let (part_gen, dv_gen) = (desc.part_gen, desc.dv_gen);
        let hz = dv_horizon_open().inspect_err(|_| scope_free(bytes))?;
        let mut why = ptr::null();
        let mut dv = ptr::null_mut();
        let res = sift_r3_dvd_deserialize(SiftR3DvdDeserializeArgs {
            bytes,
            len,
            part_gen,
            dv_gen,
            granule_rows,
            ops: &hz.ops,
            why: &mut why,
            out: &mut dv,
        });
        scope_free(bytes);
        res?;
        if dv.is_null() {
            let msg = if why.is_null() { "unknown" } else { CStr::from_ptr(why).to_str().unwrap_or("damaged") };
            return Err(corrupt_err(format!("The deletion vector {dv_gen} is damaged: {msg}.")));
        }
        Ok(dv)
    }
}
pub(super) fn raw_dead(e: &CDvGranuleEntry, bytes: &[u8], row: u16) -> bool {
    let offset = e.payload_off as usize;
    match e.kind & SIFT_DVG_KIND_MASK {
        SIFT_DV_ALL_DEAD => true,
        SIFT_DV_BITMAP => ((bytes[offset + (row >> 3) as usize] >> (row & 7)) & 1) != 0,
        _ => {
            let (rows, _) = bytes[offset..offset + usize::from(e.ndead) * 2].as_chunks::<2>();
            rows.binary_search_by_key(&row, |&b| u16::from_ne_bytes(b)).is_ok()
        }
    }
}
