use super::*;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::payload::{Payload, PayloadSection};
use crate::preagg::api::build_idx::{CubeSections, CubeSource};
use crate::preagg::api::exec_read::read_granule_exec;
use core::ops::Range;
use sift_abi::handles::SiftPart;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::mem::alloc_typed;
pub(crate) unsafe fn sift_preagg_cond_build_from_sec(
    spec: Option<&crate::preagg::api::abi::CPreaggIndexSpec>,
    input: *const c_void,
    dicts: *const *const SiftDictEnc,
    dir: *const CSiftGranuleDesc,
    pag_sec: *const c_void,
    pag_len: u64,
    first_gran: u32,
    ng: u32,
    by_granule: bool,
    len_out: &mut u64,
) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        *len_out = 0;
        let Some(spec) = spec else {
            return Ok(ptr::null_mut());
        };
        if pag_sec.is_null() || pag_len < size_of::<SiftPreaggSecHdr>() as u64 {
            return Ok(ptr::null_mut());
        }
        let cspec = &*spec;
        if cspec.ncond_streams == 0 {
            return Ok(ptr::null_mut());
        }
        let raw = pag_sec.cast::<u8>();
        let mut hdr = SiftPreaggSecHdr::default();
        sift_pg_base::guard::copy_opt(raw, (&raw mut hdr).cast::<u8>(), size_of::<SiftPreaggSecHdr>());
        if hdr.magic != SIFT_PREAGG_MAGIC
            || hdr.version < 5
            || hdr.version > 9
            || hdr.ncubes < 1
            || (hdr.ncubes as usize) > SIFT_PREAGG_MAX_CUBES
        {
            return Ok(ptr::null_mut());
        }
        let ncubes = hdr.ncubes as usize;
        let pag_bytes = sift_pg_base::guard::opt_slice(raw, pag_len as usize);
        let layout = sift_preagg_wire_layout_buf(pag_bytes);
        let mut cubes: [SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES] = sift_pg_base::zero::FromZeros::new_zeroed();
        for k in 0..ncubes {
            let off = hdr.cubes_off as usize + k * size_of::<SiftPreaggCubeDesc>();
            if off < pag_bytes.len() {
                sift_preagg_cube_desc_unpack(hdr.version, &pag_bytes[off..], &mut cubes[k])?;
            }
        }
        let ns = (cspec.ncond_streams.max(0) as usize).min(cspec.cond_streams.len());
        let cb = sift_preagg_cond_build_begin(
            &cspec.plan,
            sift_pg_base::guard::opt_slice(cspec.cond_streams.as_ptr().cast(), ns),
            if by_granule { ng } else { 1 },
        );
        let ncols = cspec.plan.ncols;
        let want = alloc_typed::<bool>(ncols.max(1) as usize, true)?;
        for lf in sift_pg_base::pg::ast::bms_iter(cspec.input_leaves.cast()) {
            *want.add(lf as usize) = true;
        }
        let phys_want =
            sift_preagg_physical_columns(&*input.cast(), sift_pg_base::guard::opt_slice(want, ncols.max(0) as usize));
        let cols = alloc_typed::<SiftColIn>(ncols.max(1) as usize, true)?;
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
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gran_cx.cast());
            for k in 0..ncubes {
                let mut kcells = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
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
            let (none, desc) = (ptr::null(), dir.add(g as usize));
            let is_read = crate::pg_result_val(None, || {
                Ok(guard(|| {
                    let (input, cols) = (input.cast(), cols.cast());
                    let (rows, selected) = (&raw mut nrows, &mut selected);
                    read_granule_exec(
                        input, spec, g, desc, want, phys_want, none, none, dicts, None, cols, selected, rows,
                    )
                })??)
            });
            if is_read && nrows > 0 {
                sift_preagg_cond_build_add_granule(
                    cb.as_mut(),
                    tgt_g,
                    cubes.as_ptr(),
                    ncubes as c_int,
                    cols,
                    nrows,
                    dicts,
                    selected,
                    gran_cells.as_ptr(),
                    gran_ncells.as_ptr(),
                )?;
            }
            drop(_mcxt);
            MemoryContextReset(gran_cx.cast());
        }
        MemoryContextDelete(gran_cx.cast());
        let out_buf = sift_preagg_cond_build_finish(cb.as_mut(), len_out);
        sift_host_free(cols);
        sift_host_free(phys_want);
        sift_host_free(want);
        Ok(out_buf)
    }
}
impl CubeSource<'_> {
    /// Adds what describes the cubes of a summary, and the counts of its conditional streams.
    ///
    /// # Safety
    /// As for `write`.
    pub(in crate::preagg::api) fn push_family(
        &self,
        payload: &mut Payload<'_>,
        made: &CubeSections<'_>,
        link_flags: u32,
        granules: Range<u32>,
    ) -> Result<(), SiftError> {
        let (index, spec) = (self.index.as_ptr(), self.spec);
        let summary = made.summary.filter(|summary| summary.is(SiftSectionTag::SecPreagg)).and_then(|s| s.bytes());
        let Some(summary) = summary else {
            return Ok(());
        };
        // SAFETY: settings of this backend.
        let (ceiling, version) = unsafe { (sift_format_write_ceiling, sift_format_version) };
        let oldest = c_int::from(SIFT_F2_FMT_2_4);
        if ceiling < oldest || (version < oldest && spec.plan.ncubes <= 1 && spec.ncond_streams == 0) {
            return Ok(());
        }
        let own_dicts = if link_flags & SIFT_DERIVED_BASE_DICT_REF != 0 {
            SIFT_CFAM_DICT_BASE_REF
        } else if !spec.dict_leaves.is_null() {
            SIFT_CFAM_DICT_OWN
        } else {
            0
        };
        let dict_domains = own_dicts | if spec.image_leaves.is_null() { 0 } else { SIFT_CFAM_DICT_IMAGE32 };
        // SAFETY: the caller upholds the same contract.
        let family = guard(|| unsafe {
            let mut len = 0;
            let data = sift_preagg_family_meta_serialize(
                summary.as_ptr().cast(),
                summary.len() as u64,
                spec.granularity as u8,
                dict_domains,
                sift_preagg_family_predicate_hash(spec.predicate.as_ref()),
                spec.ncond_streams as u16,
                made.cube_elems.map_or(ptr::null(), |elems| elems.as_ptr()),
                made.member_rows,
                &mut len,
            );
            if !data.is_null() {
                sift_preagg_family_meta_ensure_compat(&*index);
            }
            (data, len)
        })?;
        // SAFETY: as above.
        let streams = guard(|| unsafe {
            let mut len = 0;
            let data = sift_preagg_cond_build_from_sec(
                Some(spec),
                ptr::from_ref(self.input).cast(),
                self.dicts,
                self.granules.as_ptr(),
                summary.as_ptr().cast(),
                summary.len() as u64,
                granules.start,
                granules.len() as u32,
                spec.granularity == SIFT_PREAGG_GRANULE as i32,
                &mut len,
            )?;
            if !data.is_null() {
                sift_preagg_family_meta_ensure_compat(&*index);
            }
            Ok::<_, SiftError>((data, len))
        })??;
        let tags = [SiftSectionTag::SecPreaggFamilyMeta, SiftSectionTag::SecPreaggCondStreams];
        for (tag, (data, len)) in tags.into_iter().zip([family, streams]).filter(|(_, (data, _))| !data.is_null()) {
            // SAFETY: both functions allocate this many bytes in the current context.
            payload.push(PayloadSection::new(tag, unsafe { opt_slice(data.cast::<u8>(), len as usize) }));
        }
        Ok(())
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
            &*rel,
            part.as_ref(),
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
        let cp = host_alloc_array::<SiftPreaggCondPart>(1, true);
        let cp_ref = &mut *cp;
        cp_ref.hdr = hdr;
        let raw_u8 = raw.cast::<u8>();
        if hdr.nstreams > 0 {
            let st = callback_result(alloc_typed::<u8>(s_bytes, false)).cast::<SiftPreaggCondStreamDesc>();
            sift_pg_base::guard::copy_opt(raw_u8.add(size_of::<SiftPreaggCondSecHdr>()), st.cast(), s_bytes);
            cp_ref.streams = st;
        }
        if hdr.nentries > 0 {
            let en = callback_result(alloc_typed::<u8>(e_bytes, false)).cast::<SiftPreaggCondEntry>();
            sift_pg_base::guard::copy_opt(raw_u8.add(size_of::<SiftPreaggCondSecHdr>() + s_bytes), en.cast(), e_bytes);
            cp_ref.entries = en;
        }
        sift_host_free(raw);
        cp
    }
}
