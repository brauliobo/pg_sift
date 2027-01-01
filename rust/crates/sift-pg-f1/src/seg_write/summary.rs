use crate::abi::F1SchemaView;
use crate::abi::bm::{
    HLL_MAGIC, LST_MAGIC, LstHeaderC, LstLeafC, PAGG_MAGIC, RUNS_MAGIC, SETS_MAGIC, SIFT_COL_FORMAT_KEYGROUPS,
    SIFT_COL_FORMAT_KINDS, SIFT_SUPER_MAX_FAN, SUPER_KMAGIC, SUPER_MAGIC, SetsHeaderC, SetsLeafC, SiftSectionRefC,
    SuperHeaderC, VERS_MAGIC, VersHeaderC, VersUnitC, ZONES_MAGIC, sift_lst_nsample, sift_lst_sampled,
    sift_r3_mcxt_current, sift_r3_si_init, sift_r3_sw_write,
};
use crate::common::{align8, zero_si};
use crate::core::{SIFT_COLZ_INLINE, SIFT_COLZ_JNULL, SIFT_COLZ_OVERFLOW, SIFT_PAGEMASK_WORDS, SiftCZoneC, f1_limit};
use crate::pagg::super_leaf::{sift_cpagg_super_cube, sift_cpagg_super_leaf};
use crate::pagg::types::{SiftCAggC, SiftCLeafAggC, SiftCSuperLeafC};
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg_write::groups::segw_kg_close;
use crate::seg_write::types::sift_colw_bytes;
use crate::seg_write::{ColSegWriter, LST_MIN_UNITS, MirrorPrio, SetAcc, segw_sw_pad8, segw_write_mirrored};
use crate::table::col::api::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use crate::table::col::gorder::StringInfoDataC;
use crate::table::host_helpers::host_free;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
#[inline]
fn super_leaf_ok(def: &SiftColDef) -> bool {
    def.store == SIFT_COLS_INT || def.store == SIFT_COLS_STR
}
use crate::seg::pagg::lagg_block_size;
use crate::seg::pagg::zone_block_size;
use sift_f1_store::f1_preagg::{pagg_hdr_size, pagg_version_for_minor as pagg_version};
fn unit_agg_of(z: &SiftCZoneC, la: Option<&SiftCLeafAggC>) -> SiftCAggC {
    let mut a = SiftCAggC {
        nvals: z.nvals,
        nnull: z.nnull,
        min: z.min,
        max: z.max,
        zflags: z.flags,
        has_sums: la.is_some(),
        ..Default::default()
    };
    if let Some(la) = la {
        a.sum = la.sum;
        a.sumsq = la.sumsq;
        a.flags = la.flags;
    }
    a
}
unsafe fn extend_pod<T>(out: &mut Vec<u8>, items: &[T]) {
    out.extend_from_slice(unsafe { crate::guard::opt_slice(items.as_ptr().cast::<u8>(), size_of_val(items)) });
}
fn append_super_leaf_aggs(
    w: &ColSegWriter,
    ncols: usize,
    nsu: usize,
    ua: &mut [SiftCAggC],
    require_multi: bool,
    out: &mut Vec<u8>,
    mut group_span: impl FnMut(usize) -> (usize, usize),
) {
    unsafe {
        let schema = w.schema;
        let scols = schema.cols();
        let zones = &w.zones[..(w.nsb as usize) * ncols];
        let laggs = &w.lagg[..(w.nsb as usize) * ncols];
        for (c, def) in scols.iter().enumerate() {
            if !super_leaf_ok(def) {
                continue;
            }
            let sums = def.store == SIFT_COLS_INT;
            for k in 0..nsu {
                let (first, count) = group_span(k);
                for (i, slot) in ua.iter_mut().enumerate().take(count) {
                    let idx = (first + i) * ncols + c;
                    let z = &zones[idx];
                    let la = sums.then(|| &laggs[idx]);
                    *slot = unit_agg_of(z, la);
                }
                let mut sl = SiftCSuperLeafC::default();
                let ok = !(require_multi && count < 2) && sift_cpagg_super_leaf(&ua[..count], sums, &mut sl);
                if !ok {
                    sl = SiftCSuperLeafC::default();
                }
                extend_pod(out, core::slice::from_ref(&sl));
            }
        }
    }
}
unsafe fn write_dir_and_si(
    sw: &mut CStreamWriter,
    dir: &[u64],
    si: &StringInfoDataC,
    pad: bool,
    write_empty_data: bool,
) -> Result<(), SiftError> {
    unsafe {
        if pad {
            segw_sw_pad8(sw)?;
        }
        sift_r3_sw_write(sw, crate::guard::opt_slice(dir.as_ptr().cast(), size_of_val(dir)))?;
        if write_empty_data || si.len > 0 {
            sift_r3_sw_write(sw, crate::guard::opt_slice(si.data.cast(), si.len as usize))?;
        }
        Ok(())
    }
}
fn build_key_super(w: &mut ColSegWriter, out: &mut Vec<u8>) -> Result<bool, SiftError> {
    unsafe {
        segw_kg_close(w)?;
        let Some(ref g) = w.kg else {
            return Ok(false);
        };
        if g.gfirst.is_empty() || w.nsb < 2 {
            return Ok(false);
        }
        let ncols = w.schema.ncols();
        let nleaf = w.schema.cols().iter().filter(|d| super_leaf_ok(d)).count() as u32;
        let (nsu, fan) = (g.gfirst.len() as u32, u32::from(w.pagg.super_fan));
        let cubedir_off = if g.cube.len > 0 {
            (size_of::<SuperHeaderC>()
                + (nsu as usize) * 2 * size_of::<u64>()
                + size_of::<u64>()
                + (w.nsb as usize) * SIFT_PAGEMASK_WORDS * size_of::<u64>()
                + (nleaf as usize) * (nsu as usize) * size_of::<SiftCSuperLeafC>()) as u64
        } else {
            0
        };
        let h = SuperHeaderC { magic: SUPER_KMAGIC, fan, nsu, nleaf, cubedir_off, cube_bytes: g.cube.len as u64 };
        extend_pod(out, core::slice::from_ref(&h));
        extend_pod(out, &g.gfirst);
        extend_pod(out, &g.gn);
        out.extend_from_slice(&u64::from(fan).to_ne_bytes());
        extend_pod(out, &g.xsplit);
        extend_pod(out, &w.pmask[..(w.nsb as usize) * SIFT_PAGEMASK_WORDS]);
        let mut ua = vec![SiftCAggC::default(); SIFT_SUPER_MAX_FAN];
        let gfirst = &g.gfirst;
        let gn = &g.gn;
        append_super_leaf_aggs(w, ncols, nsu as usize, &mut ua, false, out, |k| (gfirst[k] as usize, gn[k] as usize));
        if cubedir_off != 0 {
            extend_pod(out, &g.cubeoff);
            extend_pod(out, opt_slice(g.cube.data.cast::<u8>(), g.cube.len as usize));
        }
        if g.sets.len > 0 {
            extend_pod(out, &g.setsoff);
            extend_pod(out, opt_slice(g.sets.data.cast::<u8>(), g.sets.len as usize));
        }
        w.format = w.format.max(SIFT_COL_FORMAT_KEYGROUPS);
        Ok(true)
    }
}
fn build_super(w: &mut ColSegWriter, out: &mut Vec<u8>) -> Result<bool, SiftError> {
    unsafe {
        if w.kg.is_some() {
            return build_key_super(w, out);
        }
        let nsb = w.nsb;
        let fan = u32::from(w.pagg.super_fan).min(nsb);
        if fan == 0 || nsb < 2 {
            return Ok(false);
        }
        let nsu = nsb.div_ceil(fan);
        let ncols = w.schema.ncols();
        let nleaf = w.schema.cols().iter().filter(|d| super_leaf_ok(d)).count() as u32;
        let cx = crate::common::allocset_create(Some(w.mcxt.as_ref()), c"sift col superunits")?.into_raw();
        let mut cdir = vec![0u64; (nsu as usize) + 1];
        let mut cubes = zero_si();
        let cur = sift_r3_mcxt_current();
        if let Err(error) = sift_r3_si_init(sift_pg_base::pg::context(cur), &mut cubes) {
            pg_mcxt_delete(cx);
            return Err(error);
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let merge_res = (|| -> Result<(), SiftError> {
            let cubeoff = &w.cubeoff[..nsb as usize + 1];
            for k in 0..nsu {
                let n = fan.min(nsb - k * fan);
                let before = cubes.len;
                cdir[k as usize] = before as u64;
                let blobs: Vec<&[u8]> = (0..(n as usize))
                    .map(|i| {
                        let u = (k * fan) as usize + i;
                        let (o0, o1) = (cubeoff[u], cubeoff[u + 1]);
                        opt_slice(w.cube.data.cast::<u8>().add(o0 as usize), (o1 - o0) as usize)
                    })
                    .collect();
                let anycube = blobs.iter().any(|b| !b.is_empty());
                if n >= 2
                    && anycube
                    && !sift_cpagg_super_cube(
                        Some(F1SchemaView::from_ref(&w.schema)),
                        &blobs,
                        &mut *(&raw mut cubes).cast(),
                    )?
                {
                    cubes.len = before;
                }
                host_mcxt_reset(cx)?;
            }
            Ok(())
        })();
        drop(_old_mcxt);
        pg_mcxt_delete(cx);
        if let Err(e) = merge_res {
            host_free(cubes.data);
            return Err(e);
        }
        cdir[nsu as usize] = cubes.len as u64;
        let cubedir_off = if cubes.len > 0 {
            align8(
                size_of::<SuperHeaderC>()
                    + (nsb as usize) * SIFT_PAGEMASK_WORDS * size_of::<u64>()
                    + (nleaf as usize) * (nsu as usize) * size_of::<SiftCSuperLeafC>(),
            ) as u64
        } else {
            0
        };
        let h = SuperHeaderC { magic: SUPER_MAGIC, fan, nsu, nleaf, cubedir_off, cube_bytes: cubes.len as u64 };
        extend_pod(out, core::slice::from_ref(&h));
        extend_pod(out, &w.pmask[..(nsb as usize) * SIFT_PAGEMASK_WORDS]);
        let mut ua = vec![SiftCAggC::default(); fan as usize];
        append_super_leaf_aggs(w, ncols, nsu as usize, &mut ua, true, out, |k| {
            let ku = k as u32;
            ((ku * fan) as usize, fan.min(nsb - ku * fan) as usize)
        });
        if cubedir_off != 0 {
            extend_pod(out, &cdir[..=nsu as usize]);
            extend_pod(out, opt_slice(cubes.data.cast::<u8>(), cubes.len as usize));
        }
        host_free(cubes.data);
        Ok(true)
    }
}
fn layout_blobs(w: &ColSegWriter, acc_sl: &[SetAcc], at_io: &mut usize) -> (Vec<SetsLeafC>, u64, u64) {
    let mut at = *at_io;
    let start = at as u64;
    let count = acc_sl.iter().filter(|a| a.any).count();
    at += size_of::<SetsHeaderC>() + count * size_of::<SetsLeafC>();
    let mut sl = Vec::with_capacity(count);
    for (c, a) in acc_sl.iter().enumerate() {
        if a.any {
            at = align8(at);
            sl.push(SetsLeafC { leaf: c as u32, flags: a.kinds, dir_off: at as u64, bytes: a.blobs.len as u64 });
            at += ((w.nsb as usize) + 1) * size_of::<u64>() + (a.blobs.len as usize);
        }
    }
    let aligned = align8(at);
    *at_io = aligned;
    (sl, start, (aligned as u64) - start)
}
unsafe fn write_blobs(
    w: &mut ColSegWriter,
    acc: fn(&ColSegWriter) -> &[SetAcc],
    magic: u32,
    sl: &[SetsLeafC],
) -> Result<(), SiftError> {
    unsafe {
        let sh = SetsHeaderC { magic, version: 1, nleaves: sl.len() as u32, nsb: w.nsb };
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        segw_write_mirrored(w, MirrorPrio::Sets, opt_slice((&raw const sh).cast::<u8>(), size_of::<SetsHeaderC>()))?;
        segw_write_mirrored(w, MirrorPrio::Sets, opt_slice(sl.as_ptr().cast::<u8>(), size_of_val(sl)))?;
        for rec in sl {
            let a = &acc(w)[rec.leaf as usize];
            let (off, data, len) = (a.off.as_ptr(), a.blobs.data, a.blobs.len);
            segw_sw_pad8(&mut *w.sw.as_ptr())?;
            sift_r3_sw_write(
                &mut *w.sw.as_ptr(),
                crate::guard::opt_slice(off.cast(), ((w.nsb as usize) + 1) * size_of::<u64>()),
            )?;
            if len > 0 {
                sift_r3_sw_write(&mut *w.sw.as_ptr(), crate::guard::opt_slice(data.cast(), len as usize))?;
            }
        }
        segw_sw_pad8(&mut *w.sw.as_ptr())
    }
}
fn write_pagg(w: &mut ColSegWriter) -> Result<(), SiftError> {
    unsafe {
        let (ncols, nsb) = (w.schema.ncols(), w.nsb);
        let ver = pagg_version(w.format);
        let hsz = pagg_hdr_size(ver, ncols);
        let mut at = hsz;
        let mut hbuf = vec![0u8; hsz];
        let mut super_buf: Vec<u8> = Vec::new();
        let has_super = ver > 3 && build_super(w, &mut super_buf)?;
        let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_ne_bytes());
        };
        let put_u64 = |buf: &mut [u8], off: usize, v: u64| {
            buf[off..off + 8].copy_from_slice(&v.to_ne_bytes());
        };
        let lagg_slot = |idx: usize| 32 + idx * 8;
        put_u32(&mut hbuf, 0, PAGG_MAGIC);
        put_u32(&mut hbuf, 4, ver);
        put_u32(&mut hbuf, 8, ncols as u32);
        put_u32(&mut hbuf, 12, nsb);
        let schema = w.schema;
        let scols = schema.cols();
        let mut lagg_offs = vec![0u64; ncols];
        for (c, (slot, def)) in lagg_offs.iter_mut().zip(scols).enumerate() {
            if def.store == SIFT_COLS_INT {
                *slot = at as u64;
                put_u64(&mut hbuf, lagg_slot(c), *slot);
                at += lagg_block_size(nsb);
            }
        }
        if w.cube.len > 0 {
            put_u64(&mut hbuf, 16, at as u64);
            put_u64(&mut hbuf, 24, w.cube.len as u64);
            at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.cube.len as usize));
        }
        if w.ecube.len > 0 {
            put_u64(&mut hbuf, lagg_slot(ncols), at as u64);
            put_u64(&mut hbuf, lagg_slot(ncols + 1), w.ecube.len as u64);
            at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.ecube.len as usize));
        }
        let sets = if ver > 2 && w.anysets {
            let (sl, start, bytes) = layout_blobs(w, &w.set, &mut at);
            put_u64(&mut hbuf, lagg_slot(ncols + 2), start);
            put_u64(&mut hbuf, lagg_slot(ncols + 3), bytes);
            Some(sl)
        } else {
            None
        };
        if has_super {
            put_u64(&mut hbuf, lagg_slot(ncols + 4), at as u64);
            put_u64(&mut hbuf, lagg_slot(ncols + 5), super_buf.len() as u64);
            at = align8(at + super_buf.len());
        }
        let runs = if ver > 4 && w.anyruns {
            let (sl, start, bytes) = layout_blobs(w, &w.run, &mut at);
            put_u64(&mut hbuf, lagg_slot(ncols + 6), start);
            put_u64(&mut hbuf, lagg_slot(ncols + 7), bytes);
            Some(sl)
        } else {
            None
        };
        if ver > 5 && w.anyexc {
            at = align8(at);
            put_u64(&mut hbuf, lagg_slot(ncols + 8), at as u64);
            put_u64(&mut hbuf, lagg_slot(ncols + 9), w.xcube.len as u64);
            at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.xcube.len as usize));
            if w.xecube.len > 0 {
                put_u64(&mut hbuf, lagg_slot(ncols + 10), at as u64);
                put_u64(&mut hbuf, lagg_slot(ncols + 11), w.xecube.len as u64);
                at = align8(at + ((nsb as usize) + 1) * size_of::<u64>() + (w.xecube.len as usize));
            }
        }
        let hlls = if ver > 6 && w.anyhll {
            let (sl, start, bytes) = layout_blobs(w, &w.hll, &mut at);
            put_u64(&mut hbuf, lagg_slot(ncols + 12), start);
            put_u64(&mut hbuf, lagg_slot(ncols + 13), bytes);
            Some(sl)
        } else {
            None
        };
        if ver > 7 && w.ktab.len > 0 {
            put_u64(&mut hbuf, lagg_slot(ncols + 14), align8(at) as u64);
            put_u64(&mut hbuf, lagg_slot(ncols + 15), w.ktab.len as u64);
        }
        segw_write_mirrored(w, MirrorPrio::Pagg, &hbuf)?;
        let laggs = &w.lagg[..(nsb as usize) * ncols];
        let lb_sz = lagg_block_size(nsb);
        let mut blk = vec![0u8; lb_sz];
        for (c, &loff) in lagg_offs.iter().enumerate().take(ncols) {
            if loff == 0 {
                continue;
            }
            blk.fill(0);
            let n = nsb as usize;
            for u in 0..n {
                let a = &laggs[u * ncols + c];
                let slo_off = u * 8;
                let shi_off = (n + u) * 8;
                let qlo_off = (2 * n + u) * 8;
                let qhi_off = (3 * n + u) * 8;
                let fl_off = 4 * n * 8 + u * 4;
                blk[slo_off..slo_off + 8].copy_from_slice(&a.sum.lo.to_ne_bytes());
                blk[shi_off..shi_off + 8].copy_from_slice(&a.sum.hi.to_ne_bytes());
                blk[qlo_off..qlo_off + 8].copy_from_slice(&a.sumsq.lo.to_ne_bytes());
                blk[qhi_off..qhi_off + 8].copy_from_slice(&a.sumsq.hi.to_ne_bytes());
                blk[fl_off..fl_off + 4].copy_from_slice(&a.flags.to_ne_bytes());
            }
            sift_r3_sw_write(&mut *w.sw.as_ptr(), &blk)?;
        }
        let ndir = (nsb as usize) + 1;
        if w.cube.len > 0 {
            write_dir_and_si(&mut *w.sw.as_ptr(), &w.cubeoff[..ndir], &w.cube, false, true)?;
        }
        if w.ecube.len > 0 {
            write_dir_and_si(&mut *w.sw.as_ptr(), &w.ecubeoff[..ndir], &w.ecube, true, true)?;
        }
        if let Some(ref sl) = sets {
            write_blobs(w, |w| &w.set, SETS_MAGIC, sl)?;
        }
        if has_super {
            segw_sw_pad8(&mut *w.sw.as_ptr())?;
            sift_r3_sw_write(&mut *w.sw.as_ptr(), &super_buf)?;
        }
        if let Some(ref sl) = runs {
            write_blobs(w, |w| &w.run, RUNS_MAGIC, sl)?;
        }
        if ver > 5 && w.anyexc {
            write_dir_and_si(&mut *w.sw.as_ptr(), &w.xcubeoff[..ndir], &w.xcube, true, false)?;
            if w.xecube.len > 0 {
                write_dir_and_si(&mut *w.sw.as_ptr(), &w.xecubeoff[..ndir], &w.xecube, true, true)?;
            }
        }
        if let Some(ref sl) = hlls {
            write_blobs(w, |w| &w.hll, HLL_MAGIC, sl)?;
        }
        if ver > 7 && w.ktab.len > 0 {
            segw_sw_pad8(&mut *w.sw.as_ptr())?;
            sift_r3_sw_write(&mut *w.sw.as_ptr(), crate::guard::opt_slice(w.ktab.data.cast(), w.ktab.len as usize))?;
        }
        Ok(())
    }
}
pub(crate) fn segw_write_zones(w: &mut ColSegWriter, sec: &mut SiftSectionRefC) -> Result<(), SiftError> {
    unsafe {
        let ncols = w.schema.ncols();
        let dirsz = 2 * size_of::<u32>() + ncols * size_of::<u64>();
        let dir_aligned = align8(dirsz);
        let mut at = dir_aligned;
        let mut dir = vec![0u8; dir_aligned];
        dir[0..4].copy_from_slice(&ZONES_MAGIC.to_ne_bytes());
        dir[4..8].copy_from_slice(&(ncols as u32).to_ne_bytes());
        let schema = w.schema;
        let scols = schema.cols();
        let min_units = f1_limit(c"lst_min_units", LST_MIN_UNITS) as u32;
        if w.nsb >= min_units {
            let ns = sift_lst_nsample(w.nsb);
            let sampled = scols.iter().filter(|d| sift_lst_sampled(d)).count();
            let len = size_of::<LstHeaderC>()
                + ncols * size_of::<LstLeafC>()
                + sampled * 2 * (ns as usize) * size_of::<i64>();
            w.lst.grow(w.mcxt.as_ref(), len.div_ceil(8))?;
            let lh = LstHeaderC { magic: LST_MAGIC, ncols: ncols as u32, nsb: w.nsb, nsample: ns, len: len as u64 };
            ptr::write_unaligned(w.lst.as_mut_ptr().cast::<LstHeaderC>(), lh);
        }
        for (c, def) in scols.iter().enumerate() {
            let pos = 8 + c * 8;
            dir[pos..pos + 8].copy_from_slice(&(at as u64).to_ne_bytes());
            at += zone_block_size(def, w.nsb);
        }
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        sec.off = sift_colw_bytes(w);
        segw_write_mirrored(w, MirrorPrio::Zones, &dir)?;
        let nsb = w.nsb as usize;
        for (c, def) in scols.iter().enumerate() {
            let sz = zone_block_size(def, w.nsb);
            let mut blk = vec![0u64; sz.div_ceil(8)];
            let blk_ptr = blk.as_mut_ptr();
            let mn_ptr = blk_ptr;
            let mx_ptr = mn_ptr.add(nsb);
            let sum_ptr = mx_ptr.add(nsb);
            let nnull_ptr = sum_ptr.add(nsb).cast::<u32>();
            let nvals_ptr = nnull_ptr.add(nsb);
            let flags_ptr = nvals_ptr.add(nsb);
            let set_byte_off = align8(nsb * (3 * size_of::<u64>() + 3 * size_of::<u32>()));
            let set_ptr = blk_ptr.cast::<u8>().add(set_byte_off).cast::<u64>();
            let (mn, mx, sum) = (opt_slice_mut(mn_ptr, nsb), opt_slice_mut(mx_ptr, nsb), opt_slice_mut(sum_ptr, nsb));
            let (nnull, nvals, flags) =
                (opt_slice_mut(nnull_ptr, nsb), opt_slice_mut(nvals_ptr, nsb), opt_slice_mut(flags_ptr, nsb));
            for u in 0..nsb {
                let z = &w.zones[u * ncols + c];
                mn[u] = z.min as u64;
                mx[u] = z.max as u64;
                sum[u] = if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
                    z.sum_f.to_bits()
                } else {
                    z.sum_i as u64
                };
                nnull[u] = z.nnull;
                nvals[u] = z.nvals;
                flags[u] = if w.format >= SIFT_COL_FORMAT_KINDS as u8 { z.flags } else { z.flags & !SIFT_COLZ_JNULL };
                if def.store == SIFT_COLS_STR {
                    sift_pg_base::guard::copy_opt(z.set.as_ptr(), set_ptr.add(u * 4), 4);
                }
            }
            if !w.lst.is_empty() {
                let lst = w.lst.as_mut_ptr().cast::<u8>();
                let lh = &*lst.cast::<LstHeaderC>();
                let rec = lst.add(size_of::<LstHeaderC>()).cast::<LstLeafC>().add(c);
                let any_ovf = flags.iter().any(|&f| (f & SIFT_COLZ_OVERFLOW) != 0);
                let any_inl = flags.iter().any(|&f| (f & SIFT_COLZ_INLINE) != 0);
                let za = sift_pg_col::host::types::Zones {
                    min: opt_slice(mn.as_ptr().cast(), nsb),
                    max: opt_slice(mx.as_ptr().cast(), nsb),
                    sum: opt_slice(sum.as_ptr().cast(), nsb),
                    nnull,
                    nvals,
                    flags,
                    any_ovf,
                    any_inl,
                    ..Default::default()
                };
                let lo: *mut i64 = if sift_lst_sampled(def) {
                    let prev_sampled = scols[..c].iter().filter(|d| sift_lst_sampled(d)).count();
                    let sat = size_of::<LstHeaderC>()
                        + ncols * size_of::<LstLeafC>()
                        + prev_sampled * 2 * (lh.nsample as usize) * size_of::<i64>();
                    lst.add(sat).cast::<i64>()
                } else {
                    ptr::null_mut()
                };
                let n = if lo.is_null() { 0 } else { lh.nsample as usize };
                let samples = opt_slice_mut(lo, 2 * n).split_at_mut(n);
                rec.write(crate::seg::zone_prune::stats_record(def, c_int::from(w.format), &za, samples));
                if !lo.is_null() {
                    (*rec).sample_off = (lo.cast::<u8>()).offset_from(lst) as u64;
                }
            }
            let blk_bytes = opt_slice(blk_ptr.cast::<u8>(), sz);
            segw_write_mirrored(w, MirrorPrio::ZoneArr, blk_bytes)?;
        }
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        write_pagg(w)?;
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        sec.len = sift_colw_bytes(w) - sec.off;
        Ok(())
    }
}
pub(crate) fn segw_write_vers(w: &ColSegWriter) -> Result<(), SiftError> {
    unsafe {
        let h = VersHeaderC {
            magic: VERS_MAGIC,
            version: 1,
            nsb: w.nsb,
            flags: 0,
            min_xid: w.vmin,
            max_xid: w.vmax,
            blob_bytes: w.vblob.len as u64,
        };
        (sift_r3_sw_write(
            &mut *w.sw.as_ptr(),
            crate::guard::opt_slice((&raw const h).cast(), size_of::<VersHeaderC>()),
        ))?;
        (sift_r3_sw_write(
            &mut *w.sw.as_ptr(),
            crate::guard::opt_slice(w.vunit.as_ptr().cast(), (w.nsb as usize) * size_of::<VersUnitC>()),
        ))?;
        if w.vblob.len > 0 {
            (sift_r3_sw_write(
                &mut *w.sw.as_ptr(),
                crate::guard::opt_slice(w.vblob.data.cast(), w.vblob.len as usize),
            ))?;
        }
        segw_sw_pad8(&mut *w.sw.as_ptr())
    }
}
