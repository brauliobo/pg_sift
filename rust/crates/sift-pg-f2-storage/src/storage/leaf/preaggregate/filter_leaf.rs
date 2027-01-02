use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::preagg_abi_types::CSiftPreaggCubeStats;
use sift_f2_preagg::corr_abi_types::SiftPreaggCostSynopsisCubeC;
use sift_f2_preagg::maint_common_consts::{
    SIFT_F21_PREAGG_GRANULE_DIR, SIFT_F23_DERIVED_DIR_V3, SIFT_F25_DERIVED_EPOCH_TREE,
};
use sift_f2_preagg::meta_abi_types::{SiftPreaggCubeMeta, SiftPreaggFamilyMetaHdr};
use sift_f2_preagg::v2_wire_rules::SIFT_PAG_WIRE_COMPACT;
use sift_f2_wire::abi_consts::preagg_scope::{SIFT_PAG_WIRE_SOA, SIFT_PREAGG_MAX_CUBES};
use sift_f2_wire::caps::SiftDerivedLinkHeader;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_col::host::types::CSiftF2PartPin;
use sift_pg_table::types::{CSiftColDeltaPatchIter, CSiftPlanSnapshot};

#[repr(C)]
struct CostSynopsisHdr {
    magic: u32,
    version: u16,
    ncubes: u16,
    flags: u32,
    crc32c: u32,
    derived_link_gen: u64,
    derived_link_blk: u32,
    nderived_links: u32,
    link_hdr: SiftDerivedLinkHeader,
    sample_part_bytes: u64,
    fm_total_stream_bytes: u64,
    fm_grain: u8,
    pad0: u8,
    fm_ncond_preds: u16,
    fm_flags: u32,
}

#[repr(C)]
struct CostSynopsis {
    hdr: CostSynopsisHdr,
    cube: [SiftPreaggCostSynopsisCubeC; SIFT_PREAGG_MAX_CUBES],
}

#[inline]
fn col_delta_cell_cmp(a: &CSiftColDeltaPatch, b: &CSiftColDeltaPatch) -> i32 {
    if a.attnum != b.attnum {
        if a.attnum < b.attnum { -1 } else { 1 }
    } else if a.row_ordinal < b.row_ordinal {
        -1
    } else if a.row_ordinal > b.row_ordinal {
        1
    } else {
        0
    }
}

leaf_try!(Partitions, |r| {
    let sp = &*r.arg0.cast::<CSiftPlanSnapshot>();
    r.arg0 = sp.raw_partitions().cast();
    r.arg1 = sp.raw_partlists();
    r.value0 = sp.manifest_version;
    r.value1 = sp.total_rows;
    r.value2 = sp.total_dead;
    r.value3 = sp.total_bytes;
    r.index0 = sp.npartitions() as i32;
    r.flag0 = sp.slabs_in_memory;
});

leaf_try!(PlanPartAnchor, |r| {
    let sp = &*r.arg0.cast::<CSiftPlanSnapshot>();
    let mut total_parts = 0u32;
    let mut first_gen = 0u64;
    let mut first_blk = u32::MAX;
    let lists = sift_pg_base::guard::opt_slice(sp.raw_partlists(), sp.npartitions());
    for pl in lists {
        let np = pl.nparts.max(0) as u32;
        if np > 0 && first_blk == u32::MAX && !pl.parts.is_null() {
            let p0 = &*pl.parts;
            first_gen = p0.part_gen;
            first_blk = p0.header_blk;
        }
        total_parts = total_parts.wrapping_add(np);
    }
    r.arg0 = ptr::null_mut();
    r.value0 = first_gen;
    r.oid0 = first_blk;
    r.oid1 = total_parts;
});

leaf_try!(PartDictLoad, |r| {
    let rel = r.arg0;
    r.arg0 = sift_pg_col::gran::chunk_api::sift_part_dict_load(rel, r.arg1.cast(), r.index0, r.oid1 as i32)
        .cast::<sift_abi::HostRel>()
        .cast_mut();
});

leaf_try!(F2PinRangeZone, |r| {
    let rz =
        crate::storage::root::trampolines::sift_f2_pin_range_zone(&*r.arg0, &mut *r.arg1, r.oid1, r.index0, r.oid2);
    if let Some(rz) = rz.as_ref() {
        r.flag0 = true;
        r.number0 = rz.min[0];
        r.number1 = rz.min[1];
        r.number2 = rz.max[0];
        r.number3 = rz.max[1];
        r.oid0 = rz.nvalues;
    } else {
        r.flag0 = false;
        r.number0 = 0;
        r.number1 = 0;
        r.number2 = 0;
        r.number3 = 0;
        r.oid0 = 0;
    }
    r.arg0 = ptr::null_mut();
    r.arg1 = ptr::null_mut();
    r.index0 = 0;
    r.oid1 = 0;
    r.oid2 = 0;
});

leaf_try!(F2PinHold, |r| {
    let rel = r.arg0;
    let raw_pin = crate::storage::root::trampolines::sift_f2_scan_pin(rel, r.arg1.cast(), r.oid1);
    let pin = crate::storage::root::stor::gbuf::sift_f2_pin_hold(&*raw_pin);
    let mut nexc = 0i32;
    r.arg3 = if r.flag0 {
        crate::storage::root::trampolines::sift_f2_pin_exc(rel, pin, &mut nexc).cast_mut().cast()
    } else {
        ptr::null_mut()
    };
    let cp = &*pin.cast::<CSiftF2PartPin>();
    r.flag0 = !cp.col_map.is_null();
    r.arg0 = pin.cast();
    r.arg1 = cp.part_ptr().cast();
    r.arg2 = cp.gdir_ptr().cast();
    r.index0 = nexc;
    r.oid1 = 0;
});

leaf_try!(LazyGranuleOpenDesc, |r| {
    let rel = r.arg0;
    let part = r.arg1.cast::<sift_abi::handles::SiftPart>();
    let mut lg = MaybeUninit::<crate::storage::part::pull_prune::abi::CSiftLazyGranule>::zeroed();
    sift_pg_col::gran::tramps::sift_lazy_granule_open_desc(rel, part, r.oid1, r.arg2.cast(), lg.as_mut_ptr().cast());
    let lg = lg.assume_init();
    let opened = sift_pg_col::gran::chunk_api::sift_granule_open_part(
        rel,
        part,
        lg.rec.cast(),
        lg.gd.data_len,
        ptr::from_ref(&lg.gd).cast(),
    );
    r.arg0 = lg.rec.cast();
    r.arg1 = opened.hdr.cast::<c_void>().cast_mut();
    r.arg2 = ptr::null_mut();
    r.oid1 = 0;
});

leaf_try!(LazyGranuleLoad, |r| {
    let ch = if r.arg2.is_null() { ptr::from_ref(&r.index0) } else { r.arg2.cast_const() };
    r.value0 = sift_pg_col::gran::tramps::sift_lazy_granule_load(r.arg0, r.arg1.cast(), ch, r.index1) as u64;
});

leaf_try!(ColDeltaPatchNext, |r| {
    let it = &mut *r.arg0.cast::<CSiftColDeltaPatchIter>();
    let n = it.n.max(0) as usize;
    let p: *const CSiftColDeltaPatch = if n == 1 {
        if it.at[0] == it.end[0] {
            ptr::null()
        } else {
            let cur = it.at[0];
            it.at[0] = cur.add(1);
            cur
        }
    } else {
        let mut best: *const CSiftColDeltaPatch = ptr::null();
        for i in 0..n {
            if it.at[i] != it.end[i] && (best.is_null() || col_delta_cell_cmp(&*it.at[i], &*best) < 0) {
                best = it.at[i];
            }
        }
        if !best.is_null() {
            for i in 0..n {
                if it.at[i] != it.end[i] && col_delta_cell_cmp(&*it.at[i], &*best) == 0 {
                    it.at[i] = it.at[i].add(1);
                }
            }
        }
        best
    };
    r.arg0 = p.cast_mut().cast();
});

leaf_try!(Next, |r| {
    let rd = r.arg0;
    r.arg0 = (crate::storage::col_delta::delta_reader::sift_f2_delta_ops.next)(rd.cast()).cast_mut().cast();
});

leaf_try!(Close, |r| {
    (crate::storage::col_delta::delta_reader::sift_f2_delta_ops.close)(r.arg0.cast());
});

leaf_try!(F2ViewPartOpen, |r| {
    let rel = r.arg0;
    let d = &*r.arg2;
    let part_id = r.index0 as u32;
    let out = if (d.ext_flags & SIFT_PART_EXT_SLAB) != 0 {
        crate::storage::root::scan::slab_view::sift_f2_slab_part(
            rel.as_ref(),
            r.arg1.cast::<sift_pg_table::types::CSiftF2Store>().as_ref(),
            Some(d),
            part_id,
        )
    } else {
        crate::storage::part::base::api::sift_part_open_desc(rel, r.arg2.cast(), part_id)
    };
    r.arg0 = out.cast();
});

leaf_try!(LinkInfo, |r| {
    let m = &*r.metadata.cast::<sift_f2_manifest::wire::SiftColMetaPageData>();
    r.header_size = size_of::<SiftDerivedLinkHeader>() as u64;
    r.family_size =
        (size_of::<SiftPreaggFamilyMetaHdr>() + size_of::<SiftPreaggCubeMeta>() * SIFT_PREAGG_MAX_CUBES) as u64;
    r.generation = m.derived_link_gen;
    r.block = m.derived_link_blk;
    r.links = m.nderived_links;
    r.metadata = ptr::null_mut();
});

leaf_try!(HasDirectory, |r| {
    let m = &*r.metadata.cast::<sift_f2_manifest::wire::SiftColMetaPageData>();
    r.present = (m.common.compat_flags
        & (SIFT_F21_PREAGG_GRANULE_DIR | SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE))
        != 0;
});

leaf_try!(Hdr, |r| {
    let syn = &*r.arg0.cast::<CostSynopsis>();
    ptr::copy_nonoverlapping(
        ptr::from_ref(&syn.hdr.link_hdr).cast::<u8>(),
        r.arg1.cast::<u8>(),
        size_of::<SiftDerivedLinkHeader>(),
    );
    r.oid0 = syn.hdr.flags;
    r.oid1 = u32::from(syn.hdr.ncubes);
    r.value0 = syn.hdr.sample_part_bytes;
});

leaf_try!(Cube, |r| {
    let syn = &*r.arg0.cast::<CostSynopsis>();
    let c = &syn.cube[r.oid1 as usize];
    r.value0 = c.cube_bytes;
    r.value1 = c.cube_cells;
    r.oid0 = c.soa_blocks;
    r.oid2 = c.lead_keys;
});

leaf_try!(DerivedPartShare, |r| {
    let rec = &*r.arg0.cast::<crate::host::SiftDerivedRecord>();
    r.cost0 = f64::from(rec.granule_span()) / f64::from(rec.part.ngranules.max(1));
});

leaf_try!(PreaggPartCubeStats, |r| {
    let pp = &*r.arg0.cast::<crate::storage::preagg::v2_wire::CPreaggPart>();
    let k = r.index1 as usize;
    let cd = &pp.cube[k];
    let start = cd.cells_off;
    let end = if k + 1 < usize::from(pp.hdr.ncubes) {
        u64::from(pp.cube[k + 1].gran_dir_off)
    } else if pp.hdr.dist_off > 0 {
        pp.hdr.dist_off
    } else {
        pp.sec_len
    };
    let bytes = end.saturating_sub(start);
    let mem_cell = cd.cell_size() as u32;
    let is_byte_dir = pp.wire_layout == SIFT_PAG_WIRE_COMPACT || pp.wire_layout == SIFT_PAG_WIRE_SOA;
    let est_cells = if is_byte_dir {
        let wire_est = (f64::from(mem_cell) * 0.5).max(16.0);
        if bytes > 0 { (bytes as f64 / wire_est).max(1.0) } else { 0.0 }
    } else {
        let wsize = crate::storage::preagg::v2_wire::layout_wire_cell_size(cd, pp.wire_layout);
        if wsize > 0 { bytes as f64 / f64::from(wsize) } else { 0.0 }
    };
    let stats = CSiftPreaggCubeStats { bytes, est_cells, cell_size: mem_cell, ndims: cd.ndims, _pad0: [0; 3] };
    *r.arg1.cast::<CSiftPreaggCubeStats>() = stats;
});
