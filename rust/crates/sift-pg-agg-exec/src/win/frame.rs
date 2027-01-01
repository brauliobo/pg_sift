use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::abi::vec::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use crate::c::sift_host_free;
use crate::common::{pg_alloc_bytes, pg_realloc_bytes};
use crate::views::VecView;
use crate::win::dict::{sift_win_dict_extra_bytes, sift_win_dict_reset};
use crate::win::stream_abi::{CSiftWinBatch, CSiftWinFuncSpec, CSiftWinVal, CSiftWindowSpec, PgSlice, SWIN_NTH_VALUE};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::VARHDRSZ;
use sift_agg_exec::win::frame_math::needs_frame_buf as safe_needs_frame_buf;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, SpillFile, SpillPos, check_interrupts};
/// C-ABI mirror of `SiftWinVarLoc` (`src/agg/win/dict.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarLoc {
    pub off: i64,
    pub len: u32,
}
pub use crate::win::dict::CSiftWinDict;
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct FrameCell {
    pub arg: CSiftWinVal,
    pub nth: i64,
    pub null: bool,
    pub nan: bool,
    pub nth_null: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct FrameFunc {
    pub typlen: i16,
    pub typbyval: bool,
    pub is_varlena: bool,
    pub use_dict: bool,
    pub ntile_null: bool,
    pub full_null: bool,
    pub ntile_n: i64,
    pub ntile_start: u64,
    pub full_val: CSiftWinVal,
    pub dict: CSiftWinDict,
}
sift_pg_base::from_zeros!(FrameFunc);
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct PeerSpan {
    pub start: u64,
    pub end: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftWinFrameBuf {
    pub spec: CSiftWindowSpec,
    pub cxt: *mut HostMemCtx,
    pub part_cx: *mut HostMemCtx,
    pub emit_cx: *mut HostMemCtx,
    pub max_bytes: u64,
    pub(super) func: PgSlice<FrameFunc>,
    pub row_size: usize,
    pub rows: *mut u8,
    pub cur: *mut u8,
    pub scratch: *mut u8,
    pub nrows: u64,
    pub cap: u64,
    peers: *mut PeerSpan,
    pub npeers: u64,
    pub peer_cap: u64,
    pub row_spill: Option<SpillFile>,
    pub var_spill: Option<SpillFile>,
    pub var_off: i64,
    pub mem_bytes: u64,
    pub spilled: bool,
    pub finished: bool,
    pub emit_pos: u64,
}
impl CSiftWinFrameBuf {
    pub(super) fn peers(&self) -> &[PeerSpan] {
        if self.npeers == 0 || self.peers.is_null() {
            &[]
        } else {
            unsafe { crate::guard::opt_slice(self.peers, self.npeers as usize) }
        }
    }
    pub(super) fn peer_at(&self, g: u64) -> PeerSpan {
        self.peers()[g as usize]
    }
}
pub use crate::common::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
pub use crate::leaf::sift_r3_win_var_read;
use crate::leaf::{
    create_allocset, sift_r3_cstring_to_text_in, sift_r3_datum_copy_in, sift_r3_datum_size, sift_r3_get_typlenbyval,
    sift_r3_win_dict_intern, sift_r3_win_var_write,
};
#[inline]
pub fn frame_row_tag(row: &[u8]) -> u64 {
    u64::from_ne_bytes(row[0..8].try_into().unwrap_or([0; 8]))
}
#[inline]
pub fn frame_row_set_tag(row: &mut [u8], tag: u64) {
    row[0..8].copy_from_slice(&tag.to_ne_bytes());
}
#[inline]
pub fn frame_row_peer_grp(row: &[u8]) -> u64 {
    u64::from_ne_bytes(row[8..16].try_into().unwrap_or([0; 8]))
}
#[inline]
pub fn frame_row_set_peer_grp(row: &mut [u8], g: u64) {
    row[8..16].copy_from_slice(&g.to_ne_bytes());
}
#[inline]
pub fn frame_row_cell(row: &[u8], f: usize) -> FrameCell {
    let off = 16 + f * size_of::<FrameCell>();
    debug_assert!(off + size_of::<FrameCell>() <= row.len());
    unsafe { ptr::read_unaligned(row.as_ptr().add(off).cast::<FrameCell>()) }
}
#[inline]
pub fn frame_row_cell_mut(row: &mut [u8], f: usize) -> &mut FrameCell {
    let off = 16 + f * size_of::<FrameCell>();
    debug_assert!(off + size_of::<FrameCell>() <= row.len());
    unsafe { &mut *row.as_mut_ptr().add(off).cast::<FrameCell>() }
}
use crate::common::{vec_int_at, vec_is_valid as vec_valid_at};
pub unsafe fn with_win_func_flags<R>(
    sp: &CSiftWindowSpec,
    flag_of: impl Fn(&CSiftWinFuncSpec) -> bool,
    f: impl FnOnce(&CSiftWindowSpec, &[u32], &[bool]) -> R,
) -> R {
    let funcs = unsafe { crate::guard::opt_slice(sp.funcs, sp.n_funcs.max(0) as usize) };
    let mut kinds = [0u32; 32];
    let mut flags = [false; 32];
    if funcs.len() <= 32 {
        for (i, fs) in funcs.iter().enumerate() {
            kinds[i] = fs.kind;
            flags[i] = flag_of(fs);
        }
        return f(sp, &kinds[..funcs.len()], &flags[..funcs.len()]);
    }
    let kvec: Vec<u32> = funcs.iter().map(|fs| fs.kind).collect();
    let fvec: Vec<bool> = funcs.iter().map(flag_of).collect();
    f(sp, &kvec, &fvec)
}
pub unsafe fn sift_win_needs_frame_buf(spec: &CSiftWindowSpec) -> bool {
    unsafe {
        with_win_func_flags(
            spec,
            |fs| matches!(fs.arg_type, SVEC_I32 | SVEC_I64 | SVEC_F64),
            |sp, kinds, fast| safe_needs_frame_buf(sp.mode, sp.has_frame, kinds, fast),
        )
    }
}
pub unsafe fn sift_rs_win_frame_create(
    cxt: McxtRef<'_>,
    sp: &CSiftWindowSpec,
    max_bytes: u64,
) -> Result<*mut CSiftWinFrameBuf, SiftError> {
    unsafe {
        let fb_ptr = pg_alloc_bytes(cxt.as_ptr(), size_of::<CSiftWinFrameBuf>(), 16, true)?.cast::<CSiftWinFrameBuf>();
        let fb = &mut *fb_ptr;
        fb.spec = *sp;
        fb.cxt = cxt.as_ptr();
        let parent = cxt;
        fb.part_cx = create_allocset(parent, c"sift window frame")?.into_raw();
        fb.emit_cx = PgMemCtx::small(parent, c"sift window frame emit")?.into_raw();
        let nf = sp.n_funcs.max(0) as usize;
        fb.row_size = 16 + nf * size_of::<FrameCell>();
        fb.max_bytes = max_bytes.max(64 * (fb.row_size as u64));
        fb.func = PgSlice::alloc(cxt, nf, 0, 16)?;
        fb.cur = pg_alloc_bytes(cxt.as_ptr(), fb.row_size, 16, false)?.cast();
        fb.scratch = pg_alloc_bytes(cxt.as_ptr(), fb.row_size, 16, false)?.cast();
        for (ff, fn_spec) in fb.func.iter_mut().zip(crate::guard::opt_slice(sp.funcs, nf)) {
            if fn_spec.arg_type == SVEC_DATUM && fn_spec.arg_typid != 0 {
                (ff.typlen, ff.typbyval) = sift_r3_get_typlenbyval(fn_spec.arg_typid)?;
            }
            ff.is_varlena = fn_spec.arg_type == SVEC_STRVIEW || (fn_spec.arg_type == SVEC_DATUM && !ff.typbyval);
            ff.use_dict = fn_spec.arg_type == SVEC_STRVIEW;
        }
        Ok(fb_ptr)
    }
}
pub fn sift_win_frame_reset(fb: &mut CSiftWinFrameBuf) {
    unsafe {
        (fb.row_spill, fb.var_spill, fb.var_off, fb.mem_bytes, fb.spilled) = (None, None, 0, 0, false);
        if !fb.peers.is_null() {
            sift_host_free(fb.peers);
        }
        (fb.rows, fb.peers, fb.nrows, fb.cap, fb.npeers, fb.peer_cap, fb.finished, fb.emit_pos) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0, false, 0);
        for ff in &mut *fb.func {
            sift_win_dict_reset(&mut ff.dict);
        }
        sift_r3_mcxt_reset(fb.emit_cx);
        sift_r3_mcxt_reset(fb.part_cx);
    }
}
pub fn sift_win_frame_dict_stats(fb: &CSiftWinFrameBuf) -> (u64, u64) {
    fb.func.iter().fold((0u64, 0u64), |(h, e), ff| (h + ff.dict.hits, e + ff.dict.entries))
}
pub unsafe fn sift_win_frame_free(fb_ptr: *mut CSiftWinFrameBuf) {
    let Some(fb) = (unsafe { fb_ptr.as_mut() }) else {
        return;
    };
    sift_win_frame_reset(fb);
    unsafe {
        sift_r3_mcxt_delete(fb.emit_cx);
        sift_r3_mcxt_delete(fb.part_cx);
        fb.func.free();
        sift_host_free(fb.cur);
        sift_host_free(fb.scratch);
        sift_host_free(fb_ptr);
    }
}
pub fn sift_win_frame_draining(fb: &CSiftWinFrameBuf) -> bool {
    fb.finished && fb.emit_pos < fb.nrows
}
fn spill_start(fb: &mut CSiftWinFrameBuf) -> Result<(), SiftError> {
    let nf = fb.spec.n_funcs as usize;
    unsafe {
        let dlocs =
            pg_alloc_bytes(fb.cxt, nf * size_of::<*mut CSiftWinVarLoc>(), 8, true)?.cast::<*mut CSiftWinVarLoc>();
        let res = (|| -> Result<(), SiftError> {
            let row_spill = SpillFile::for_query()?;
            let part_cx = McxtRef::from_raw(fb.part_cx);
            for f in 0..nf {
                let ff = &fb.func[f];
                if ff.use_dict && ff.dict.n > 0 {
                    let var_spill = match &mut fb.var_spill {
                        Some(file) => file,
                        none => none.insert(SpillFile::for_query()?),
                    };
                    *dlocs.add(f) =
                        crate::win::dict::sift_rs_win_dict_spill(&ff.dict, part_cx, var_spill, &mut fb.var_off)?;
                }
            }
            for i in 0..fb.nrows {
                let row = sift_pg_base::guard::opt_slice_mut(fb.rows.add((i as usize) * fb.row_size), fb.row_size);
                for f in 0..nf {
                    let ff = &fb.func[f];
                    let cell = frame_row_cell_mut(row, f);
                    if !ff.is_varlena || cell.null || cell.nan {
                        continue;
                    }
                    let loc = if ff.use_dict {
                        *(*dlocs.add(f)).add(cell.arg.as_i64() as u32 as usize)
                    } else {
                        sift_r3_win_var_write(
                            &mut fb.var_spill,
                            &mut fb.var_off,
                            (*fb.spec.funcs.add(f)).arg_type == SVEC_STRVIEW,
                            ff.typbyval,
                            ff.typlen,
                            cell.arg.as_i64() as u64,
                            false,
                        )?
                    };
                    sift_pg_base::guard::copy_opt(
                        (&raw const loc).cast::<u8>(),
                        (&raw mut cell.arg).cast::<u8>(),
                        size_of::<CSiftWinVarLoc>(),
                    );
                }
                row_spill.write(row)?;
            }
            fb.row_spill = Some(row_spill);
            Ok(())
        })();
        sift_host_free(dlocs);
        res?;
        if !fb.rows.is_null() {
            sift_host_free(fb.rows);
        }
        fb.rows = ptr::null_mut();
        fb.cap = 0;
        fb.mem_bytes = 0;
        fb.spilled = true;
        for f in 0..nf {
            sift_win_dict_reset(&mut fb.func[f].dict);
        }
        sift_r3_mcxt_reset(fb.part_cx);
    }
    Ok(())
}
fn read_arg_cell(
    fb: &mut CSiftWinFrameBuf,
    f: usize,
    b: &CSiftWinBatch,
    r: usize,
    fr: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vp = *b.arg.add(f);
        if vp.is_null() {
            return Ok(());
        }
        let v = VecView::with_len(&*vp, r + 1);
        let cell = frame_row_cell_mut(fr, f);
        if v.is_nan(r) {
            if v.ty() == SVEC_F64 {
                cell.arg = CSiftWinVal::from_f64(f64::NAN);
            } else {
                cell.nan = true;
            }
            return Ok(());
        }
        if !v.is_valid(r) {
            cell.null = true;
            return Ok(());
        }
        match v.ty() {
            SVEC_I32 | SVEC_I64 | SVEC_BOOL | SVEC_NUM64 => {
                cell.arg = CSiftWinVal::from_i64(v.int_at(r));
            }
            SVEC_F64 => {
                cell.arg = CSiftWinVal::from_f64(v.f64s()[r]);
            }
            SVEC_NUM128 => {
                let raw = v.wide_raws()[r];
                cell.arg = CSiftWinVal { raw };
            }
            SVEC_STRVIEW => {
                let sv = &v.strviews()[r];
                let p = sv.as_ptr();
                let ff = &mut fb.func[f];
                if !fb.spilled && ff.use_dict {
                    let (added, code) = sift_r3_win_dict_intern(
                        &mut ff.dict,
                        McxtRef::from_raw(fb.part_cx),
                        crate::guard::opt_slice(p, sv.len as usize),
                    )?;
                    cell.arg = CSiftWinVal::from_i64(i64::from(code));
                    fb.mem_bytes += added;
                } else {
                    let dst_cx = McxtRef::from_raw(if fb.spilled { fb.emit_cx } else { fb.part_cx });
                    let d = sift_r3_cstring_to_text_in(dst_cx, crate::guard::opt_slice(p, sv.len as usize))?;
                    cell.arg = CSiftWinVal::from_i64(d as i64);
                    if !fb.spilled {
                        fb.mem_bytes += (VARHDRSZ as u64) + u64::from(sv.len);
                    }
                }
            }
            SVEC_DATUM => {
                let d = v.u64s()[r];
                let ff = &fb.func[f];
                let dst_cx = McxtRef::from_raw(if fb.spilled { fb.emit_cx } else { fb.part_cx });
                let copied = sift_r3_datum_copy_in(dst_cx, d, ff.typbyval, ff.typlen)?;
                cell.arg = CSiftWinVal::from_i64(copied as i64);
                if !fb.spilled && !ff.typbyval {
                    fb.mem_bytes += sift_r3_datum_size(d, ff.typbyval, ff.typlen)? as u64;
                }
            }
            _ => {}
        }
    }
    Ok(())
}
fn arg_cell_bytes(fb: &CSiftWinFrameBuf, f: usize, b: &CSiftWinBatch, r: usize) -> Result<u64, SiftError> {
    unsafe {
        let vp = *b.arg.add(f);
        if vp.is_null() {
            return Ok(0);
        }
        let v = VecView::with_len(&*vp, r + 1);
        if v.is_nan(r) || !v.is_valid(r) {
            return Ok(0);
        }
        let ff = &fb.func[f];
        if v.ty() == SVEC_STRVIEW {
            let sv = &v.strviews()[r];
            return Ok(if ff.use_dict {
                sift_win_dict_extra_bytes(&ff.dict, sv.as_bytes())
            } else {
                (VARHDRSZ as u64) + u64::from(sv.len)
            });
        }
        if v.ty() == SVEC_DATUM && !ff.typbyval {
            return Ok(sift_r3_datum_size(v.u64s()[r], ff.typbyval, ff.typlen)? as u64);
        }
        Ok(0)
    }
}
pub fn sift_rs_win_frame_push(
    fb: &mut CSiftWinFrameBuf,
    b: &CSiftWinBatch,
    orig_r: u32,
    tag: u64,
    peer_start: bool,
) -> Result<(), SiftError> {
    unsafe {
        let fr = sift_pg_base::guard::opt_slice_mut(fb.cur, fb.row_size);
        fr.fill(0);
        frame_row_set_tag(fr, tag);
        if fb.npeers == 0 || peer_start {
            if fb.npeers == fb.peer_cap {
                let cap = (fb.peer_cap * 2).max(64);
                let mut cap32 = fb.peer_cap as u32;
                crate::group::topk::grow_pg_array(fb.cxt, &mut fb.peers, &mut cap32, cap as u32)?;
                fb.peer_cap = u64::from(cap32);
            }
            *fb.peers.add(fb.npeers as usize) = PeerSpan { start: fb.nrows, end: fb.nrows };
            fb.npeers += 1;
        } else {
            (*fb.peers.add((fb.npeers - 1) as usize)).end = fb.nrows;
        }
        frame_row_set_peer_grp(fr, fb.npeers - 1);
        let (nf, r) = (fb.spec.n_funcs as usize, orig_r as usize);
        if !fb.spilled {
            let mut row_bytes = 0u64;
            for f in 0..nf {
                row_bytes += arg_cell_bytes(fb, f, b, r)?;
            }
            let next_mem = fb.mem_bytes + row_bytes;
            let peer_bytes = fb.npeers * (size_of::<PeerSpan>() as u64);
            let next_bytes = next_mem + (fb.nrows + 1) * (fb.row_size as u64) + peer_bytes;
            if next_mem + fb.nrows * (fb.row_size as u64) + peer_bytes > fb.max_bytes || fb.nrows == fb.cap {
                let new_cap = if fb.nrows < fb.cap { fb.cap } else { (fb.cap * 2).max(128) };
                let cap_bytes = new_cap * (fb.row_size as u64);
                if cap_bytes > fb.max_bytes || next_bytes > fb.max_bytes || cap_bytes > PG_MAX_ALLOC_SIZE as u64 {
                    spill_start(fb)?;
                } else if fb.nrows == fb.cap {
                    let ptr = if fb.rows.is_null() {
                        pg_alloc_bytes(fb.part_cx, cap_bytes as usize, 16, false)?
                    } else {
                        pg_realloc_bytes(fb.rows.cast(), cap_bytes as usize)?
                    };
                    fb.rows = ptr.cast();
                    fb.cap = new_cap;
                }
            }
        }
        for (f, fn_spec) in sift_pg_base::guard::opt_slice(fb.spec.funcs, nf).iter().enumerate() {
            if !(*b.arg.add(f)).is_null() {
                read_arg_cell(fb, f, b, r, fr)?;
            }
            if fn_spec.kind == SWIN_NTH_VALUE && !fn_spec.nth_const {
                let v2p = *b.arg2.add(f);
                let cell = frame_row_cell_mut(fr, f);
                if v2p.is_null() || !vec_valid_at(&*v2p, r) {
                    cell.nth_null = true;
                } else {
                    cell.nth = vec_int_at(&*v2p, r);
                }
            }
        }
        if fb.spilled {
            for (f, ff) in fb.func.iter().enumerate() {
                let cell = frame_row_cell_mut(fr, f);
                if ff.is_varlena && !(cell.null || cell.nan) {
                    let loc = sift_r3_win_var_write(
                        &mut fb.var_spill,
                        &mut fb.var_off,
                        (*fb.spec.funcs.add(f)).arg_type == SVEC_STRVIEW,
                        ff.typbyval,
                        ff.typlen,
                        cell.arg.as_i64() as u64,
                        true,
                    )?;
                    cell.arg = CSiftWinVal::default();
                    sift_pg_base::guard::copy_opt(
                        (&raw const loc).cast::<u8>(),
                        (&raw mut cell.arg).cast::<u8>(),
                        size_of::<CSiftWinVarLoc>(),
                    );
                }
            }
            let res = row_file(fb)?.write(fr);
            sift_r3_mcxt_reset(fb.emit_cx);
            res?;
        } else {
            sift_pg_base::guard::copy_opt(fr.as_ptr(), fb.rows.add((fb.nrows as usize) * fb.row_size), fb.row_size);
        }
        fb.nrows += 1;
        if (fb.nrows & 1023) == 0 {
            check_interrupts()?;
        }
    }
    Ok(())
}
fn row_file(fb: &CSiftWinFrameBuf) -> Result<&SpillFile, SiftError> {
    fb.row_spill.as_ref().ok_or_else(|| SiftError::invariant("spilled frame rows have no file"))
}
pub fn load_row_meta(fb: &CSiftWinFrameBuf, idx: u64, out: &mut [u8]) -> Result<(), SiftError> {
    if !fb.spilled {
        let src = unsafe { sift_pg_base::guard::opt_slice(fb.rows.add((idx as usize) * fb.row_size), fb.row_size) };
        out[..fb.row_size].copy_from_slice(src);
        return Ok(());
    }
    let file = row_file(fb)?;
    file.seek(SpillPos::after(idx * fb.row_size as u64))?;
    file.read(&mut out[..fb.row_size])
}
pub fn load_row(fb: &CSiftWinFrameBuf, idx: u64, out: &mut [u8], tmp_cx: McxtRef<'_>) -> Result<(), SiftError> {
    load_row_meta(fb, idx, out)?;
    if !fb.spilled {
        for (f, ff) in fb.func.iter().enumerate() {
            let cell = frame_row_cell_mut(out, f);
            if ff.use_dict && !(cell.null || cell.nan) {
                let code = cell.arg.as_i64() as u32 as usize;
                let p = unsafe { *ff.dict.vals.add(code) };
                cell.arg = CSiftWinVal::from_i64(p as usize as i64);
            }
        }
        return Ok(());
    }
    for (f, ff) in fb.func.iter().enumerate() {
        let cell = frame_row_cell_mut(out, f);
        if !ff.is_varlena || cell.null || cell.nan {
            continue;
        }
        let mut loc = CSiftWinVarLoc::default();
        unsafe {
            sift_pg_base::guard::copy_opt(
                (&raw const cell.arg).cast::<u8>(),
                (&raw mut loc).cast::<u8>(),
                size_of::<CSiftWinVarLoc>(),
            );
            let d = sift_r3_win_var_read(
                fb.var_spill.as_ref(),
                &loc,
                (*fb.spec.funcs.add(f)).arg_type == SVEC_STRVIEW,
                tmp_cx,
            )?;
            cell.arg = CSiftWinVal::from_i64(d as i64);
        }
    }
    Ok(())
}
