use super::{PREAGG_SPAN_BYTES, SIZEOF_SOA_GRAN, sift_r3_chunk_ctx};
use crate::c::sift_host_free;
use crate::f2::storage::common::{pg_alloc_cur, pg_alloc_in};
use crate::f2::storage::preagg::types::{
    SiftPreaggCubeDesc, SiftPreaggReadSpec, read_spec_to_rust,
};
use crate::f2::storage::preagg::v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, CPreaggSpan, SIFT_PAG_WIRE_LEGACY_V2, SIFT_PAG_WIRE_SOA,
    align8, layout_wire_cell_size,
};
#[cfg(feature = "testing")]
use crate::host::sift_preagg_read_stats;
use crate::host::sift_preagg_soa_gran_unpack_projected;
#[cfg(feature = "testing")]
use crate::host::{record_decode_blocks, record_soa_decode_phase};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_f2_preagg::soa::pack::SIFT_SOA_SLICE_ROW;
use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;
use sift_f2_preagg::wire::cube::compact_gran_unpack_into;
use sift_host::SiftError;
pub(super) fn span_unref(span: *mut CPreaggSpan) {
    if span.is_null() {
        return;
    }
    unsafe {
        (*span).refs -= 1;
        if (*span).refs == 0 {
            if !(*span).owned.is_null() {
                sift_host_free((*span).owned);
            }
            sift_host_free(span);
        }
    }
}
pub(super) fn borrow_cell_span(
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    mlen: usize,
    span_out: &mut *mut CPreaggSpan,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let aligned = align8(mlen as u64) as usize;
        if !r.cell_span.is_null() && (*r.cell_span).refs == 1 {
            r.cell_used = 0;
        }
        let need_new = r.cell_span.is_null() || r.cell_used + (aligned as u64) > (*r.cell_span).cap;
        if need_new {
            let cap = (PREAGG_SPAN_BYTES as usize).max(aligned);
            span_unref(r.cell_span);
            let raw =
                pg_alloc_in(read_cx, size_of::<CPreaggSpan>() + cap, false)?.cast::<CPreaggSpan>();
            raw.write(CPreaggSpan {
                refs: 1,
                _pad: 0,
                cap: cap as u64,
                owned: ptr::null_mut(),
            });
            r.cell_span = raw;
            r.cell_used = 0;
        }
        let dst = r
            .cell_span
            .cast::<u8>()
            .add(size_of::<CPreaggSpan>() + r.cell_used as usize);
        r.cell_used += aligned as u64;
        *span_out = r.cell_span;
        Ok(dst)
    }
}
fn unpack_v2_cells(cd: &SiftPreaggCubeDesc, src: &[u8], dst: &mut [u8], ncells: u32) {
    let csize = cd.cell_size();
    let wsize = layout_wire_cell_size(cd, SIFT_PAG_WIRE_LEGACY_V2) as usize;
    for i in 0..(ncells as usize) {
        let s = &src[i * wsize..(i + 1) * wsize];
        let d = &mut dst[i * csize..(i + 1) * csize];
        d[..144].fill(0);
        d[..48].copy_from_slice(&s[..48]);
        if csize > 144 {
            d[144..csize].copy_from_slice(&s[48..wsize]);
        }
    }
}
fn cell_dest<'a>(
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    bytes: usize,
    span_out: &mut *mut CPreaggSpan,
) -> Result<&'a mut [u8], SiftError> {
    let dst = if borrow {
        borrow_cell_span(r, read_cx, bytes, span_out)?
    } else {
        pg_alloc_cur(bytes, false)?
    };
    Ok(unsafe { slice::from_raw_parts_mut(dst, bytes) })
}
fn unpack_soa_only(
    cd: &SiftPreaggCubeDesc,
    raw: &[u8],
    spec: *const c_void,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    unsafe {
        let soa = pg_alloc_cur(SIZEOF_SOA_GRAN, true)?.cast::<c_void>();
        let ok = sift_preagg_soa_gran_unpack_projected(
            cd,
            raw.as_ptr().cast(),
            raw.len() as u64,
            spec.cast(),
            &mut out.cells,
            soa.cast(),
            &mut out.ncells,
            &mut out.pruned_all,
        );
        if ok && out.ncells > 0 && out.cells.is_null() {
            out.soa = soa;
        } else {
            sift_host_free(soa);
        }
        Ok(ok)
    }
}
struct UnpackByteCellsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    cd: &'a0 SiftPreaggCubeDesc,
    layout: u32,
    raw: &'a1 [u8],
    spec: Option<&'a2 SiftPreaggReadSpec>,
    r: &'a3 mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    out: &'a4 mut CPreaggGran,
}
fn unpack_byte_cells(
    UnpackByteCellsArgs {
        cd,
        layout,
        raw,
        spec,
        r,
        read_cx,
        borrow,
        out,
    }: UnpackByteCellsArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    let mut dst: Result<*mut u8, SiftError> = Ok(ptr::null_mut());
    let span = &mut out.span;
    let alloc = |bytes| match cell_dest(r, read_cx, borrow, bytes, span) {
        Ok(buf) => {
            dst = Ok(buf.as_mut_ptr());
            Some(buf)
        }
        Err(e) => {
            dst = Err(e);
            None
        }
    };
    let ncells = if layout == SIFT_PAG_WIRE_SOA {
        unpack_soa_slice(cd, raw, spec, &mut out.pruned_all, alloc)
    } else {
        compact_gran_unpack_into(cd, raw, alloc).ok()
    };
    let dst = dst?;
    let Some(ncells) = ncells else {
        return Ok(false);
    };
    out.ncells = ncells as u32;
    out.cells = if ncells > 0 {
        dst.cast()
    } else {
        ptr::null_mut()
    };
    Ok(true)
}
fn unpack_soa_slice<'a>(
    c_cd: &SiftPreaggCubeDesc,
    raw: &[u8],
    spec: Option<&SiftPreaggReadSpec>,
    pruned_all: &mut bool,
    alloc: impl FnOnce(usize) -> Option<&'a mut [u8]>,
) -> Option<usize> {
    unsafe {
        let budget = spec.map_or(ptr::null_mut(), |s| s.budget_exceeded);
        let rs = spec.map(|s| read_spec_to_rust(s));
        let res = soa_gran_unpack_projected_into(c_cd, raw, rs.as_ref(), alloc).ok()?;
        if !budget.is_null() {
            budget.write(res.budget_exceeded);
        }
        *pruned_all = res.pruned_all;
        #[cfg(feature = "testing")]
        if !res.budget_exceeded {
            record_decode_blocks(
                res.stats.blocks_decoded,
                res.stats.blocks_pruned,
                res.stats.stream_bytes_decoded,
            );
            if let Some(&kind) = raw.first().filter(|_| res.ncells > 0) {
                record_soa_decode_phase(c_cd, kind, res.ncells);
            }
        }
        Some(res.ncells)
    }
}
pub(super) struct UnpackCellsIntoArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) pp: &'a0 CPreaggPart,
    pub(super) cd: &'a1 SiftPreaggCubeDesc,
    pub(super) r: &'a2 mut CPreaggRead,
    pub(super) layout: u32,
    pub(super) byte_dir: bool,
    pub(super) borrow: bool,
    pub(super) raw: &'a3 [u8],
    pub(super) mlen: usize,
    pub(super) spec: *const c_void,
    pub(super) out: &'a4 mut CPreaggGran,
}
pub(super) fn unpack_cells_into(
    UnpackCellsIntoArgs {
        pp,
        cd,
        r,
        layout,
        byte_dir,
        borrow,
        raw,
        mlen,
        spec,
        out,
    }: UnpackCellsIntoArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let read_cx = sift_r3_chunk_ctx(pp.read.cast());
        if !byte_dir {
            let dst = cell_dest(r, read_cx.cast(), borrow, mlen, &mut out.span)?;
            out.cells = dst.as_mut_ptr().cast();
            out.borrowed = borrow;
            #[cfg(feature = "testing")]
            count_cell_dest(borrow);
            if layout == SIFT_PAG_WIRE_LEGACY_V2 {
                unpack_v2_cells(cd, raw, dst, out.ncells);
            } else {
                dst.copy_from_slice(&raw[..mlen]);
            }
            return Ok(true);
        }
        let rspec = spec.cast::<SiftPreaggReadSpec>().as_ref();
        let soa_only = layout == SIFT_PAG_WIRE_SOA
            && rspec.is_some_and(|s| s.soa_only)
            && raw.first() != Some(&SIFT_SOA_SLICE_ROW);
        let ok = if soa_only {
            unpack_soa_only(cd, raw, spec, out)?
        } else {
            unpack_byte_cells(UnpackByteCellsArgs {
                cd,
                layout,
                raw,
                spec: rspec,
                r,
                read_cx: read_cx.cast(),
                borrow,
                out,
            })?
        };
        if !ok {
            return Ok(false);
        }
        out.borrowed = borrow && out.soa.is_null();
        #[cfg(feature = "testing")]
        if !borrow || !out.cells.is_null() {
            count_cell_dest(borrow);
        }
        Ok(true)
    }
}
#[cfg(feature = "testing")]
fn count_cell_dest(borrow: bool) {
    unsafe {
        if borrow {
            sift_preagg_read_stats.cell_borrows += 1;
        } else {
            sift_preagg_read_stats.cell_allocs += 1;
        }
    }
}
