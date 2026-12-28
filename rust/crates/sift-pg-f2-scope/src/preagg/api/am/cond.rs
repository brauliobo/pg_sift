use super::*;
use sift_abi::handles::SiftPart;
pub(crate) struct SiftPreaggCondBuildFromSecArgs<'a0> {
    pub(crate) spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    pub(crate) input: *const c_void,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) dir: *const CSiftGranuleDesc,
    pub(crate) pag_sec: *const c_void,
    pub(crate) pag_len: u64,
    pub(crate) first_gran: u32,
    pub(crate) ng: u32,
    pub(crate) by_granule: bool,
    pub(crate) len_out: &'a0 mut u64,
}
pub(crate) unsafe fn sift_preagg_cond_build_from_sec(
    SiftPreaggCondBuildFromSecArgs {
        spec,
        input,
        dicts,
        dir,
        pag_sec,
        pag_len,
        first_gran,
        ng,
        by_granule,
        len_out,
    }: SiftPreaggCondBuildFromSecArgs<'_>,
) -> *mut c_void {
    unsafe {
        *len_out = 0;
        if spec.is_null() || pag_sec.is_null() || pag_len < size_of::<SiftPreaggSecHdr>() as u64 {
            return ptr::null_mut();
        }
        let cspec = spec;
        if (*cspec).ncond_streams == 0 {
            return ptr::null_mut();
        }
        let raw = pag_sec.cast::<u8>();
        let mut hdr = SiftPreaggSecHdr::default();
        ptr::copy_nonoverlapping(
            raw,
            (&raw mut hdr).cast::<u8>(),
            size_of::<SiftPreaggSecHdr>(),
        );
        if hdr.magic != SIFT_PREAGG_MAGIC
            || hdr.version < 5
            || hdr.version > 9
            || hdr.ncubes < 1
            || (hdr.ncubes as usize) > SIFT_PREAGG_MAX_CUBES
        {
            return ptr::null_mut();
        }
        let ncubes = hdr.ncubes as usize;
        let layout = sift_preagg_wire_layout_buf(pag_sec.cast(), pag_len);
        let mut cubes =
            MaybeUninit::<[SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES]>::zeroed().assume_init();
        for k in 0..ncubes {
            sift_preagg_cube_desc_unpack(
                hdr.version,
                raw.add(hdr.cubes_off as usize + k * size_of::<SiftPreaggCubeDesc>())
                    .cast(),
                &mut cubes[k],
            );
        }
        let cb = sift_preagg_cond_build_begin(
            &(*cspec).plan as *const crate::preagg::plan::SiftPreaggPlan,
            (*cspec).cond_streams.as_ptr().cast(),
            (*cspec).ncond_streams,
            if by_granule { ng } else { 1 },
        );
        let ncols = (*cspec).plan.ncols;
        let want = host_alloc_bytes(ncols.max(1) as usize, true).cast::<bool>();
        let mut lf = -1;
        loop {
            lf = bms_next_member((*cspec).input_leaves, lf);
            if lf < 0 {
                break;
            }
            *want.add(lf as usize) = true;
        }
        let phys_want = sift_preagg_physical_columns(input, want);
        let cols = host_alloc_bytes((ncols.max(1) as usize) * size_of::<SiftColIn>(), true)
            .cast::<SiftColIn>();
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let gran_cx = sift_mem_allocset_create(outer.cast(), c"sift preagg cond build".as_ptr());
        for slot in 0..ng {
            let g = first_gran + slot;
            let tgt_g = if by_granule { slot } else { 0 };
            if tgt_g >= hdr.ngranules {
                continue;
            }
            let mut gran_cells = [ptr::null(); SIFT_PREAGG_MAX_CUBES];
            let mut gran_ncells = [0u32; SIFT_PREAGG_MAX_CUBES];
            let mut selected = ptr::null();
            let mut nrows: c_int = 0;
            MemoryContextSwitchTo(gran_cx.cast());
            for k in 0..ncubes {
                let mut kcells = SiftPartBuf {
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                let mut nc = 0u32;
                if sift_preagg_sec_gran_cells(SiftPreaggSecGranCellsArgs {
                    sec: pag_sec.cast(),
                    slen: pag_len,
                    layout,
                    cubes: cubes.as_ptr(),
                    k: k as c_int,
                    g: tgt_g,
                    cells: &mut kcells,
                    ncells_ref: &mut nc,
                }) && nc > 0
                {
                    gran_cells[k] = kcells.data.cast();
                    gran_ncells[k] = nc;
                }
            }
            if sift_preagg_read_granule(SiftPreaggReadGranuleArgs {
                input,
                spec: spec.cast(),
                g,
                gd: dir.add(g as usize),
                want,
                phys_want,
                pred_want: ptr::null(),
                pred_phys: ptr::null(),
                dicts,
                images: ptr::null_mut(),
                cols,
                selection: &mut selected,
                nrows_out: &mut nrows,
            }) && nrows > 0
            {
                sift_preagg_cond_build_add_granule(SiftPreaggCondBuildAddGranuleArgs {
                    cb,
                    g: tgt_g,
                    cubes: cubes.as_ptr(),
                    ncubes: ncubes as c_int,
                    cols,
                    nrows,
                    dicts,
                    selected,
                    gran_cells: gran_cells.as_ptr(),
                    gran_ncells: gran_ncells.as_ptr(),
                });
            }
            MemoryContextSwitchTo(outer.cast());
            MemoryContextReset(gran_cx.cast());
        }
        MemoryContextDelete(gran_cx.cast());
        let out_buf = sift_preagg_cond_build_finish(cb, len_out);
        sift_host_free(cols);
        sift_host_free(phys_want);
        sift_host_free(want);
        out_buf
    }
}
pub(crate) struct SiftPreaggF24AppendSectionsArgs<'a0, 'a1> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    pub(crate) input: *const c_void,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) dir: *const CSiftGranuleDesc,
    pub(crate) pag_sec: &'a0 CSecInput,
    pub(crate) link_flags: u32,
    pub(crate) first_gran: u32,
    pub(crate) ng: u32,
    pub(crate) cube_elems: *const u64,
    pub(crate) member_rows: u64,
    pub(crate) sections: *mut CSecInput,
    pub(crate) nsections: &'a1 mut c_int,
    pub(crate) max_sections: c_int,
}
pub(crate) unsafe fn sift_preagg_f24_append_sections(
    SiftPreaggF24AppendSectionsArgs {
        index,
        spec,
        input,
        dicts,
        dir,
        pag_sec,
        link_flags,
        first_gran,
        ng,
        cube_elems,
        member_rows,
        sections,
        nsections,
        max_sections,
    }: SiftPreaggF24AppendSectionsArgs<'_, '_>,
) {
    unsafe {
        if pag_sec.data.is_null()
            || pag_sec.tag != sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16
        {
            return;
        }
        if sift_format_write_ceiling < c_int::from(SIFT_F2_FMT_2_4) {
            return;
        }
        let cspec = spec;
        if sift_format_version < c_int::from(SIFT_F2_FMT_2_4)
            && (*cspec).plan.ncubes <= 1
            && (*cspec).ncond_streams == 0
        {
            return;
        }
        let mut dict_domains = 0u16;
        if (link_flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
            dict_domains |= SIFT_CFAM_DICT_BASE_REF;
        } else if !(*cspec).dict_leaves.is_null() {
            dict_domains |= SIFT_CFAM_DICT_OWN;
        }
        if !(*cspec).image_leaves.is_null() {
            dict_domains |= SIFT_CFAM_DICT_IMAGE32;
        }
        let pred_hash = sift_preagg_family_predicate_hash((*cspec).predicate);
        let mut fm_len = 0u64;
        let fm_data = sift_preagg_family_meta_serialize(SiftPreaggFamilyMetaSerializeArgs {
            pag_sec: pag_sec.data.cast(),
            pag_len: pag_sec.len,
            grain: (*cspec).granularity as u8,
            dict_domains,
            predicate_hash: pred_hash,
            ncond_preds: (*cspec).ncond_streams as u16,
            cube_elems,
            member_rows,
            len_out: &mut fm_len,
        });
        if !fm_data.is_null() && *nsections < max_sections {
            sift_preagg_family_meta_ensure_compat(index);
            let idx = *nsections as usize;
            *sections.add(idx) = CSecInput {
                tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggFamilyMeta as u16,
                data: fm_data.cast(),
                len: fm_len,
                ..CSecInput::default()
            };
            *nsections += 1;
        }
        if (*cspec).ncond_streams > 0
            && !input.is_null()
            && !dir.is_null()
            && *nsections < max_sections
        {
            let mut cs_len = 0u64;
            let cs_data = sift_preagg_cond_build_from_sec(SiftPreaggCondBuildFromSecArgs {
                spec,
                input,
                dicts,
                dir,
                pag_sec: pag_sec.data.cast(),
                pag_len: pag_sec.len,
                first_gran,
                ng,
                by_granule: (*cspec).granularity == SIFT_PREAGG_GRANULE as i32,
                len_out: &mut cs_len,
            });
            if !cs_data.is_null() {
                sift_preagg_family_meta_ensure_compat(index);
                let idx = *nsections as usize;
                *sections.add(idx) = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggCondStreams as u16,
                    data: cs_data.cast(),
                    len: cs_len,
                    ..CSecInput::default()
                };
                *nsections += 1;
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cond_open(
    rel: *mut sift_abi::HostRel,
    part: *const SiftPart,
) -> *mut SiftPreaggCondPart {
    unsafe {
        let mut len = 0u64;
        let raw = read_optional_sec(
            rel,
            part.cast(),
            sift_f2_wire::tags::SiftSectionTag::SecPreaggCondStreams as u16,
            &mut len,
        );
        if raw.is_null() || len < size_of::<SiftPreaggCondSecHdr>() as u64 {
            sift_pg_base::guard::free_opt(raw);
            return ptr::null_mut();
        }
        let hdr = ptr::read_unaligned(raw.cast::<SiftPreaggCondSecHdr>());
        if hdr.magic != SIFT_PAG_COND_MAGIC
            || hdr.version != SIFT_PAG_COND_VERSION
            || hdr.nstreams > SIFT_PREAGG_COND_MAX_STREAMS as u16
        {
            sift_host_free(raw);
            return ptr::null_mut();
        }
        let s_bytes = (usize::from(hdr.nstreams)) * size_of::<SiftPreaggCondStreamDesc>();
        let e_bytes = (hdr.nentries as usize) * size_of::<SiftPreaggCondEntry>();
        let need = size_of::<SiftPreaggCondSecHdr>() as u64 + s_bytes as u64 + e_bytes as u64;
        if len < need {
            sift_host_free(raw);
            return ptr::null_mut();
        }
        let cp =
            host_alloc_bytes(size_of::<SiftPreaggCondPart>(), true).cast::<SiftPreaggCondPart>();
        (*cp).hdr = hdr;
        let raw_u8 = raw.cast::<u8>();
        if hdr.nstreams > 0 {
            let st = host_alloc_bytes(s_bytes, false).cast::<SiftPreaggCondStreamDesc>();
            ptr::copy_nonoverlapping(
                raw_u8.add(size_of::<SiftPreaggCondSecHdr>()),
                st.cast(),
                s_bytes,
            );
            (*cp).streams = st;
        }
        if hdr.nentries > 0 {
            let en = host_alloc_bytes(e_bytes, false).cast::<SiftPreaggCondEntry>();
            ptr::copy_nonoverlapping(
                raw_u8.add(size_of::<SiftPreaggCondSecHdr>() + s_bytes),
                en.cast(),
                e_bytes,
            );
            (*cp).entries = en;
        }
        sift_host_free(raw);
        cp
    }
}
