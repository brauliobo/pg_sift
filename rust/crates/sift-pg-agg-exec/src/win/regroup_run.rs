use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::par::PG_TC_CMP_PROC_FINFO;
use crate::abi::pg_leaves::{
    FunctionCall2Coll, PG_MAX_ALLOC_SIZE, c_try, check_interrupts, datum_copy_try, datumGetSize, getBaseType,
    invariant_check, mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc0, mcxt_create_small, pg_type_len_byval, pwt_pg_entry,
    pwt_type, sift_collate_is_c, varstr_cmp,
};
use crate::abi::vec::{
    CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
    make_strview,
};
use crate::c::sift_host_limit_get;
use crate::consts::{FLOAT8OID, INT8OID, TEXTOID};
use crate::host::{
    sift_agg_input_add_var, sift_agg_native_datum, sift_agg_numeric_nan, sift_genkey_bytes, sift_genkey_free,
    sift_genkey_intern, sift_genkey_new, sift_mem_allocset_create,
};
use crate::pg::externs::{MemoryContextReset, sift_rs_owned_drop};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::shared::plan::abi_unnest::CSiftAggInCol;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::win::partsort::{
    CSiftAggBatch, CSiftAggSource, CSiftWinPsKey, CSiftWinPsSpec, CSiftWinSpillOut, SIFT_CELL_STATE_VALUE,
};
use crate::win::plan_node::window_keep;
use crate::win::regroup::drain_to_spill;
use crate::win::spill_run::{
    CSiftWinSpill, sift_win_spill_begin, sift_win_spill_end, sift_win_spill_put, sift_win_spill_read,
    sift_win_spill_sort,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::NUMERICOID;
use sift_agg_exec::win::regroup::{RegroupOrdKey, WinRegroup, regroup_fits, seal_cell_states};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
const RG_MAX_ROWS: i64 = (PG_MAX_ALLOC_SIZE / 16) as i64;
const RG_MAX_GROUPS: i64 = 33_554_431;
use crate::abi::svec_typed::SvecSlice;
use crate::abi::svec_typed::width;
use crate::common::{vec_is_nan as vec_nan_at, vec_is_valid as vec_valid_at};
use crate::consts::FMGR_INFO_SIZE;
use crate::views::VecView;
use crate::win::partsort_exec::vec_state_at;
#[repr(C)]
#[derive(Copy, Clone)]
struct RegroupSpec {
    ncols: c_int,
    vtype: [u32; SIFT_AGG_MAX_COLS],
    scale: [i16; SIFT_AGG_MAX_COLS],
    typid: [u32; SIFT_AGG_MAX_COLS],
    collid: [u32; SIFT_AGG_MAX_COLS],
    n_part: c_int,
    part_slot: *mut c_int,
    part_collid: *mut u32,
    n_ord: c_int,
    ord: *mut CSiftWinPsKey,
    keep: u64,
    max_bytes: u64,
}
#[repr(C)]
struct Regroup {
    src: CSiftAggSource,
    inp: *mut CSiftAggSource,
    cx: *mut HostMemCtx,
    data_cx: *mut HostMemCtx,
    tmp_cx: *mut HostMemCtx,
    spill_cx: *mut HostMemCtx,
    spec: RegroupSpec,
    rs: *mut WinRegroup,
    own: *mut c_void,
    esz: [usize; SIFT_AGG_MAX_COLS],
    typlen: [i16; SIFT_AGG_MAX_COLS],
    typbyval: [bool; SIFT_AGG_MAX_COLS],
    ord_cmp: *mut u8,
    genkeys: *mut *mut c_void,
    nan_code: *mut u32,
    key: *mut i64,
    nulls: *mut bool,
    sp: *mut CSiftWinSpill,
    ostate: [*mut u8; SIFT_AGG_MAX_COLS],
    opart: [i64; VEC_LEN],
    opeer: *mut [i64; VEC_LEN],
    spill_peer: *mut *mut i64,
    obuf: [*mut u8; SIFT_AGG_MAX_COLS],
    ovalid: [[u64; VEC_WORDS]; SIFT_AGG_MAX_COLS],
    onan: [[u64; VEC_WORDS]; SIFT_AGG_MAX_COLS],
    ovec: *mut CSiftVec,
    otag: [u64; VEC_LEN],
}
pub fn sift_win_regroup_fits(
    input: &CSiftAggInput,
    vars: PgListRef<'_, c_void>,
    n_part: c_int,
    rows: f64,
    groups: f64,
    keep: u64,
    max_bytes: u64,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let mut inp = *input;
            for v in vars.iter().flatten() {
                let _ = c_try(|| sift_agg_input_add_var(&raw mut inp, v.as_ptr().cast()))?;
            }
            if (inp.ncols as usize) >= SIFT_AGG_MAX_COLS {
                return Ok(false);
            }
            let mut types = [0u32; SIFT_AGG_MAX_COLS];
            for i in 0..(inp.ncols as usize) {
                types[i] = inp.col[i].r#type;
            }
            Ok(regroup_fits(&types[..inp.ncols as usize], n_part.max(0) as usize, rows, groups, keep, max_bytes))
        })
    }
}
fn genkey_type(vt: u32, typid: u32) -> Result<u32, SiftError> {
    if vt == SVEC_F64 {
        Ok(FLOAT8OID)
    } else if vt == SVEC_NUM64 || vt == SVEC_NUM128 {
        Ok(NUMERICOID)
    } else if vt == SVEC_STRVIEW {
        Ok(TEXTOID)
    } else {
        unsafe { c_try(|| getBaseType(typid)) }
    }
}
/// A column of a batch with its type resolved once for all rows.
type Col<'a> = (VecView<'a>, Option<SvecSlice<'a>>);
fn scalar_at(col: &Col<'_>, r: usize) -> Result<i64, SiftError> {
    col.1.as_ref().and_then(|s| s.scalar(r)).ok_or_else(|| SiftError::invariant("invalid scalar vector lane"))
}
fn part_key_value(g: &mut Regroup, k: usize, col: &Col<'_>, r: usize, is_null: &mut bool) -> Result<i64, SiftError> {
    unsafe {
        let np = g.spec.n_part.max(0) as usize;
        let v = col.0.raw();
        let gk = opt_slice(g.genkeys, np)[k];
        if gk.is_null() {
            let valid = vec_valid_at(v, r);
            *is_null = !valid;
            return Ok(if valid { scalar_at(col, r)? } else { 0 });
        }
        if vec_nan_at(v, r) {
            *is_null = false;
            let nc = &mut opt_slice_mut(g.nan_code, np)[k];
            if *nc == 0 {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.tmp_cx);
                let res = (|| -> Result<u32, SiftError> {
                    let nan_d = if v.ty() == SVEC_F64 {
                        scalar_at(col, r)? as u64
                    } else {
                        c_try(|| sift_agg_numeric_nan())? as u64
                    };
                    c_try(|| sift_genkey_intern(&mut *gk, nan_d as usize))
                })();
                drop(_old_mcxt);
                *nc = res?;
            }
            return Ok(i64::from(*nc));
        }
        if !vec_valid_at(v, r) {
            *is_null = true;
            return Ok(0);
        }
        *is_null = false;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.tmp_cx);
        let res = (|| -> Result<i64, SiftError> {
            let slot = opt_slice(g.spec.part_slot, np)[k] as usize;
            let gt = genkey_type(v.ty(), g.spec.typid[slot])?;
            let d = c_try(|| sift_agg_native_datum(v, r as u16, gt, i32::from(v.scale)))?;
            let code = c_try(|| sift_genkey_intern(&mut *gk, d))?;
            Ok(i64::from(code))
        })();
        drop(_old_mcxt);
        res
    }
}
fn genkey_total_bytes(g: &Regroup) -> u64 {
    unsafe {
        opt_slice(g.genkeys, g.spec.n_part.max(0) as usize)
            .iter()
            .filter(|gk| !gk.is_null())
            .map(|&gk| sift_genkey_bytes(sift_pg_base::pg::borrow::PgRef::from_raw(gk.cast())))
            .sum()
    }
}
fn ensure_room(g: &mut Regroup, bytes: u64) -> Result<bool, SiftError> {
    unsafe {
        let rg = &mut *g.rs;
        if rg.has_row_room(bytes) {
            return Ok(true);
        }
        let no = g.spec.n_ord.max(0) as usize;
        let ords = opt_slice(g.spec.ord, no);
        let ord_cmp = opt_slice_mut(g.ord_cmp, no * FMGR_INFO_SIZE);
        rg.keep_best(
            bytes,
            |k, a, b| {
                let coll = ords[k].collid;
                let r =
                    c_try(|| varstr_cmp(a.as_ptr().cast(), a.len() as i32, b.as_ptr().cast(), b.len() as i32, coll))?;
                Ok(r.signum())
            },
            |k, a, b| {
                let fl = ord_cmp[k * FMGR_INFO_SIZE..].as_mut_ptr().cast();
                let coll = ords[k].collid;
                Ok((c_try(|| FunctionCall2Coll(fl, coll, a, b))? as i32).signum())
            },
            |col, datum| {
                if g.typbyval[col] {
                    return Ok(0);
                }
                let len = i32::from(g.typlen[col]);
                Ok(c_try(|| datumGetSize(datum, false, len))? as u64)
            },
        )
    }
}
fn free_genkeys(g: &mut Regroup) -> Result<(), SiftError> {
    unsafe {
        for gkp in opt_slice_mut(g.genkeys, g.spec.n_part.max(0) as usize) {
            if !gkp.is_null() {
                let gk = core::mem::replace(gkp, ptr::null_mut());
                c_try(|| sift_genkey_free(gk))?;
            }
        }
    }
    Ok(())
}
fn start_spill(g: &mut Regroup) -> Result<(), SiftError> {
    unsafe {
        let mut ps: CSiftWinPsSpec = FromZeros::new_zeroed();
        ps.ncols = g.spec.ncols;
        ps.n_ord = g.spec.n_part + g.spec.n_ord;
        let np = g.spec.n_part.max(0) as usize;
        let no = g.spec.n_ord.max(0) as usize;
        let ord_arr =
            mcxt_alloc(&*g.cx.cast(), (ps.n_ord as usize) * size_of::<CSiftWinPsKey>())?.cast::<CSiftWinPsKey>();
        ps.r#type = g.spec.vtype;
        ps.scale = g.spec.scale;
        ps.typid = g.spec.typid;
        ps.collid = g.spec.collid;
        let out_ord = opt_slice_mut(ord_arr, np + no);
        let pslots = opt_slice(g.spec.part_slot, np);
        let pcolls = opt_slice(g.spec.part_collid, np);
        for k in 0..np {
            let slot = pslots[k];
            out_ord[k] = CSiftWinPsKey {
                slot,
                desc: false,
                nulls_first: false,
                _pad: [0; 2],
                typid: g.spec.typid[slot as usize],
                collid: pcolls[k],
            };
        }
        for (k, &ok_in) in opt_slice(g.spec.ord, no).iter().enumerate() {
            let mut ok = ok_in;
            ok.typid = g.spec.typid[ok.slot as usize];
            out_ord[np + k] = ok;
        }
        ps.ord = ord_arr;
        let sp = sift_win_spill_begin(McxtRef::from_raw(g.cx), &ps, g.spec.max_bytes)?.into_raw();
        g.sp = sp;
        drain_to_spill(&mut *g.rs, |tag, states, cells| sift_win_spill_put(&mut *sp, tag, states, cells))?;
        free_genkeys(g)?;
        if !g.data_cx.is_null() {
            c_try(|| MemoryContextReset(g.data_cx))?;
        }
    }
    Ok(())
}
fn spill_row(g: &mut Regroup, b: &CSiftAggBatch, cols: &[Col<'_>], r: usize) -> Result<(), SiftError> {
    unsafe {
        let mut state = [0u8; SIFT_AGG_MAX_COLS];
        let mut cell = [&[][..]; SIFT_AGG_MAX_COLS];
        for (c, (view, _)) in cols.iter().enumerate() {
            state[c] = vec_state_at(view, r);
            if state[c] == SIFT_CELL_STATE_VALUE {
                let w = g.esz[c];
                cell[c] = &opt_slice(view.raw().data_mut_ptr().cast::<u8>(), (r + 1) * w)[r * w..];
            }
        }
        let tag = opt_slice(b.tag, r + 1).get(r).copied().unwrap_or(0);
        sift_win_spill_put(&mut *g.sp, tag, &state, &cell)
    }
}
fn append_row(g: &mut Regroup, b: &CSiftAggBatch, cols: &[Col<'_>], r: usize) -> Result<(), SiftError> {
    unsafe {
        let gkb = genkey_total_bytes(g);
        if g.sp.is_null() && !ensure_room(g, gkb)? {
            start_spill(g)?;
        }
        if !g.sp.is_null() {
            return spill_row(g, b, cols, r);
        }
        let np = g.spec.n_part.max(0) as usize;
        let keys = opt_slice_mut(g.key, np);
        let nulls = opt_slice_mut(g.nulls, np);
        for (k, &slot) in opt_slice(g.spec.part_slot, np).iter().enumerate() {
            keys[k] = part_key_value(g, k, &cols[slot as usize], r, &mut nulls[k])?;
        }
        let nc = g.spec.ncols.max(0) as usize;
        let mut states = [0u8; SIFT_AGG_MAX_COLS];
        let mut cells = [&[][..]; SIFT_AGG_MAX_COLS];
        let mut strings = [&[][..]; SIFT_AGG_MAX_COLS];
        let mut copied = [[0u8; size_of::<u64>()]; SIFT_AGG_MAX_COLS];
        let mut extra_datum = 0u64;
        for (c, ((view, _), dst)) in cols.iter().zip(&mut copied).enumerate() {
            let v = view.raw();
            states[c] = vec_state_at(view, r);
            if states[c] != SIFT_CELL_STATE_VALUE {
                continue;
            }
            if g.spec.vtype[c] == SVEC_STRVIEW {
                strings[c] = view.str_at(r);
            } else if g.spec.vtype[c] == SVEC_DATUM && !g.typbyval[c] {
                let d_in = view.u64s()[r];
                let tl = i32::from(g.typlen[c]);
                let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.data_cx);
                let cp = datum_copy_try(d_in, false, tl);
                drop(old_mcxt);
                let datum = cp?;
                *dst = datum.to_ne_bytes();
                cells[c] = dst;
                extra_datum += c_try(|| datumGetSize(datum, false, tl))? as u64;
            } else {
                let w = g.esz[c];
                cells[c] = &opt_slice(v.data_mut_ptr().cast::<u8>(), (r + 1) * w)[r * w..];
            }
        }
        let rg = &mut *g.rs;
        let Some(gid) = rg.group_of(keys, nulls, gkb) else {
            start_spill(g)?;
            return spill_row(g, b, cols, r);
        };
        let tag = opt_slice(b.tag, r + 1).get(r).copied().unwrap_or(0);
        rg.push_row(tag, gid, &states[..nc], &cells[..nc], &strings[..nc], extra_datum);
    }
    Ok(())
}
fn drain_regroup(g: &mut Regroup) -> Result<(), SiftError> {
    unsafe {
        let mut b: CSiftAggBatch = FromZeros::new_zeroed();
        let next_fn = sift_pg_base::guard::require_cb((*g.inp).next, "next")?;
        while c_try(|| next_fn(g.inp, &raw mut b))? {
            check_interrupts()?;
            invariant_check(!b.tag.is_null(), "the rows of a window have no tag")?;
            let cols: Vec<Col<'_>> = opt_slice(b.col, g.spec.ncols.max(0) as usize)
                .iter()
                .map(|v| {
                    let view = VecView::with_len(v, b.n as usize);
                    (view, view.typed())
                })
                .collect();
            let mask = opt_slice(b.mask, usize::from(b.n).div_ceil(64));
            for r in 0..(b.n as usize) {
                if mask.get(r >> 6).is_none_or(|&w| ((w >> (r & 63)) & 1) != 0) {
                    append_row(g, &b, &cols, r)?;
                }
            }
            c_try(|| MemoryContextReset(g.tmp_cx))?;
        }
        if !g.sp.is_null() {
            c_try(|| sift_win_spill_sort(&mut *g.sp))?;
        } else {
            (*g.rs).sort_by_partition();
        }
    }
    Ok(())
}
fn spill_batch(g: &mut Regroup) -> Result<u32, SiftError> {
    unsafe {
        c_try(|| MemoryContextReset(g.spill_cx))?;
        let o = CSiftWinSpillOut {
            cx: g.spill_cx,
            col: g.obuf,
            state: g.ostate,
            tag: g.otag.as_mut_ptr(),
            peer: g.spill_peer,
        };
        let nkeys = (g.spec.n_part + g.spec.n_ord) as usize;
        for (dst, src) in opt_slice_mut(o.peer, nkeys).iter_mut().zip(opt_slice_mut(g.opeer, nkeys)) {
            *dst = src.as_mut_ptr();
        }
        let m = u32::from(c_try(|| sift_win_spill_read(&mut *g.sp, VEC_LEN as u16, &o))?);
        let rg = &mut *g.rs;
        let mut cols = [&[][..]; SIFT_AGG_MAX_COLS];
        for (col, peer) in cols.iter_mut().zip(opt_slice(g.opeer, rg.n_part)) {
            *col = &peer[..m as usize];
        }
        rg.advance_spill_peers(&cols[..rg.n_part], m as usize, &mut g.opart);
        Ok(m)
    }
}
fn memory_batch(g: &mut Regroup) -> u32 {
    unsafe {
        let rg = &mut *g.rs;
        let m = rg.nrows().saturating_sub(rg.pos).min(VEC_LEN);
        let rows = &rg.order[rg.pos..rg.pos + m];
        for c in 0..rg.ncols {
            let states = opt_slice_mut(g.ostate[c], m);
            if rg.types[c] == SVEC_STRVIEW {
                let dst = opt_slice_mut(g.obuf[c].cast::<core::mem::MaybeUninit<CSiftStrView>>(), m);
                for (i, &row) in rows.iter().enumerate() {
                    let row = row as usize;
                    states[i] = rg.valid[c][row];
                    dst[i].write(if states[i] == SIFT_CELL_STATE_VALUE {
                        make_strview(rg.str_bytes_at(c, row))
                    } else {
                        CSiftStrView::empty()
                    });
                }
            } else {
                let w = rg.esz[c];
                let dst = opt_slice_mut(g.obuf[c], m * w);
                for (i, &row) in rows.iter().enumerate() {
                    let row = row as usize;
                    states[i] = rg.valid[c][row];
                    dst[i * w..(i + 1) * w].copy_from_slice(rg.raw_cell_at(c, row));
                }
            }
        }
        for (i, &row) in rows.iter().enumerate() {
            g.opart[i] = i64::from(rg.gids[row as usize]);
            g.otag[i] = rg.tags[row as usize];
        }
        rg.pos += m;
        m as u32
    }
}
unsafe extern "C" fn rg_next_cb(s: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let g = &mut *s.cast::<Regroup>();
            let m = if !g.sp.is_null() { spill_batch(g)? } else { memory_batch(g) };
            if m == 0 {
                return Ok(false);
            }
            let nc = g.spec.ncols as usize;
            let no = g.spec.n_ord.max(0) as usize;
            let ovecs = opt_slice_mut(g.ovec, nc + 1 + no);
            for c in 0..nc {
                let states = opt_slice(g.ostate[c], m as usize);
                let (all_valid, has_nan) = seal_cell_states(states, &mut g.ovalid[c], &mut g.onan[c]);
                ovecs[c] = CSiftVec::from_parts(CSiftVecParts {
                    data: g.obuf[c],
                    valid: if all_valid { ptr::null_mut() } else { g.ovalid[c].as_mut_ptr() },
                    nan: if has_nan { g.onan[c].as_mut_ptr() } else { ptr::null_mut() },
                    len: m as u16,
                    all_valid,
                    dense: true,
                    r#type: g.spec.vtype[c],
                    scale: g.spec.scale[c],
                    ..Default::default()
                })?;
            }
            ovecs[nc] = CSiftVec::from_parts(CSiftVecParts {
                data: g.opart.as_mut_ptr().cast(),
                len: m as u16,
                all_valid: true,
                dense: true,
                r#type: SVEC_I64,
                ..Default::default()
            })?;
            if !g.sp.is_null() {
                let np = g.spec.n_part as usize;
                let opeers = opt_slice_mut(g.opeer, np + no);
                for k in 0..no {
                    ovecs[nc + 1 + k] = CSiftVec::from_parts(CSiftVecParts {
                        data: opeers[np + k].as_mut_ptr().cast(),
                        len: m as u16,
                        all_valid: true,
                        dense: true,
                        r#type: SVEC_I64,
                        ..Default::default()
                    })?;
                }
            }
            *out = CSiftAggBatch {
                n: m as u16,
                col: g.ovec,
                masks: ptr::null(),
                mask: ptr::null(),
                tag: g.otag.as_mut_ptr(),
                raises: ptr::null(),
            };
            Ok(true)
        })
    }
}
unsafe extern "C" fn rg_fetch_cb(
    s: *mut CSiftAggSource,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    sift_pg_base::ffi_catch_keep!(false, unsafe {
        let inp = (*s.cast::<Regroup>()).inp;
        let Some(fetch) = (*inp).fetch else {
            return false;
        };
        fetch(inp, tag, attnos, n, values, isnull)
    })
}
unsafe extern "C" fn rg_close_cb(s: *mut CSiftAggSource) {
    unsafe {
        pwt_pg_entry(|| {
            let g = &mut *s.cast::<Regroup>();
            let close_fn = sift_pg_base::guard::require_cb((*g.inp).close, "close")?;
            c_try(|| close_fn(g.inp))?;
            c_try(|| sift_win_spill_end(sift_pg_base::pg::PgBox::from_raw(g.sp)))?;
            free_genkeys(g)?;
            c_try(|| {
                sift_rs_owned_drop(g.own.cast());
                MemoryContextDelete(g.spill_cx);
                MemoryContextDelete(g.tmp_cx);
                MemoryContextDelete(g.data_cx);
            })
        });
    }
}
pub fn sift_win_regroup_over<'a>(
    cx: McxtRef<'a>,
    src: PgRef<'a, CSiftAggSource>,
    inp: &mut CSiftAggInput,
    spec: &mut CSiftAggWindowSpec,
    max_bytes: u64,
) -> Result<PgRef<'a, CSiftAggSource>, SiftError> {
    let cx = cx.as_ptr();
    let src = src.as_ptr();
    unsafe {
        let (nc, np, no) = (inp.ncols, spec.win.n_part, spec.win.n_ord);
        let (nc_u, np_u, no_u) = (nc.max(0) as usize, np.max(0) as usize, no.max(0) as usize);
        invariant_check(nc_u < SIFT_AGG_MAX_COLS && np >= 1, "window: too many columns or keys to put together")?;
        let mut rg = RegroupSpec {
            ncols: nc,
            vtype: [0; SIFT_AGG_MAX_COLS],
            scale: [0; SIFT_AGG_MAX_COLS],
            typid: [0; SIFT_AGG_MAX_COLS],
            collid: [0; SIFT_AGG_MAX_COLS],
            n_part: np,
            part_slot: mcxt_alloc(&*cx.cast(), np_u * size_of::<c_int>())?.cast(),
            part_collid: spec.part_collid,
            n_ord: no,
            ord: mcxt_alloc(&*cx.cast(), (no.max(1) as usize) * size_of::<CSiftWinPsKey>())?.cast(),
            keep: window_keep(spec),
            max_bytes,
        };
        sift_pg_base::guard::copy_opt(spec.part_slot, rg.part_slot, np_u);
        if no > 0 {
            sift_pg_base::guard::copy_opt(spec.ps.ord, rg.ord, no_u);
        }
        for i in 0..nc_u {
            rg.vtype[i] = inp.col[i].r#type;
            rg.scale[i] = inp.col[i].scale;
            rg.typid[i] = inp.col[i].typid;
        }
        let pslots = opt_slice(rg.part_slot, np_u);
        let pcolls = opt_slice(spec.part_collid, np_u);
        for k in 0..np_u {
            rg.collid[pslots[k] as usize] = pcolls[k];
        }
        let ocolls = opt_slice(spec.ord_collid, no_u);
        for (ok, &coll) in opt_slice_mut(rg.ord, no_u).iter_mut().zip(ocolls) {
            ok.typid = inp.col[ok.slot as usize].typid;
            ok.collid = coll;
            rg.collid[ok.slot as usize] = coll;
        }
        let g = &mut *mcxt_alloc0(&*cx.cast(), size_of::<Regroup>())?.cast::<Regroup>();
        g.inp = src;
        g.cx = cx;
        g.data_cx = c_try(|| sift_mem_allocset_create(cx, c"sift win regroup data".as_ptr()))?.cast();
        g.tmp_cx = mcxt_create_small(cx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift win regroup tmp")?;
        g.spill_cx = mcxt_create_small(cx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift win regroup spill")?;
        g.spec = rg;
        g.key = mcxt_alloc0(&*cx, np_u * size_of::<i64>())?.cast();
        g.nulls = mcxt_alloc0(&*cx, np_u)?.cast();
        g.genkeys = mcxt_alloc0(&*cx, np_u * size_of::<*mut c_void>())?.cast();
        g.nan_code = mcxt_alloc0(&*cx, np_u * size_of::<u32>())?.cast();
        g.ord_cmp = mcxt_alloc0(&*cx, (no.max(1) as usize) * FMGR_INFO_SIZE)?.cast();
        g.spill_peer = mcxt_alloc0(&*cx, (np_u + no_u) * size_of::<*mut i64>())?.cast();
        g.opeer = mcxt_alloc0(&*cx, (np_u + no_u) * size_of::<[i64; VEC_LEN]>())?.cast();
        g.ovec = mcxt_alloc0(&*cx, (nc_u + 1 + no_u) * size_of::<CSiftVec>())?.cast();
        for c in 0..nc_u {
            invariant_check(
                sift_agg_exec::win::regroup::regroup_type_ok(rg.vtype[c]),
                "window: a column of a type the partition regroup does not hold",
            )?;
            g.esz[c] = width(rg.vtype[c]).ok_or_else(|| SiftError::invariant("invalid window vector type"))?;
            if rg.vtype[c] == SVEC_DATUM && rg.typid[c] != 0 {
                let bt = c_try(|| getBaseType(rg.typid[c]))?;
                let (tl, bv) = pg_type_len_byval(bt)?;
                g.typlen[c] = tl;
                g.typbyval[c] = bv;
            }
            g.obuf[c] =
                mcxt_alloc_aligned(&*cx.cast(), g.esz[c] * VEC_LEN + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?.cast();
            g.ostate[c] = mcxt_alloc0(&*cx.cast(), VEC_LEN)?.cast();
        }
        let gkeys = opt_slice_mut(g.genkeys, np_u);
        for k in 0..np_u {
            let slot = pslots[k] as usize;
            let vt = rg.vtype[slot];
            if vt != SVEC_I32 && vt != SVEC_I64 && vt != SVEC_BOOL {
                let gt = genkey_type(vt, rg.typid[slot])?;
                gkeys[k] =
                    c_try(|| sift_genkey_new(sift_pg_base::pg::borrow::PgRef::from_raw(g.data_cx), gt, pcolls[k]))?;
            }
        }
        let mut ords = Vec::with_capacity(no_u);
        for (k, ok) in opt_slice(rg.ord, no_u).iter().enumerate() {
            let non_c = ok.collid != 0 && !c_try(|| sift_collate_is_c(ok.collid))?;
            ords.push(RegroupOrdKey {
                slot: ok.slot as usize,
                desc: ok.desc,
                nulls_first: ok.nulls_first,
                non_c_coll: non_c,
            });
            let sl = ok.slot as usize;
            if rg.vtype[sl] == SVEC_DATUM && rg.typid[sl] != 0 {
                let bt = c_try(|| getBaseType(rg.typid[sl]))?;
                let fdst = g.ord_cmp.add(k * FMGR_INFO_SIZE);
                let _ = pwt_type(
                    bt,
                    PG_TC_CMP_PROC_FINFO,
                    fdst.cast::<sift_pg_base::sys::pg::FmgrInfo>().as_mut(),
                    cx.cast::<sift_abi::HostMemCtx>().as_ref(),
                    false,
                )?;
            }
        }
        let max_r = sift_host_limit_get(c"win_regroup_rows".as_ptr(), RG_MAX_ROWS) as u64;
        let max_g = sift_host_limit_get(c"win_regroup_groups".as_ptr(), RG_MAX_GROUPS) as u64;
        let (rs, own) = pg_own_box(
            cx,
            WinRegroup::new(
                rg.vtype[..nc_u].to_vec(),
                np_u,
                ords,
                rg.keep,
                rg.max_bytes,
                max_r as usize,
                max_g as usize,
            ),
        )?;
        g.rs = rs;
        g.own = own.cast();
        g.src = CSiftAggSource {
            next: Some(rg_next_cb),
            skip: None,
            fetch: Some(rg_fetch_cb),
            close: Some(rg_close_cb),
            _pad: [0; 2],
        };
        drain_regroup(g)?;
        *spec.part_slot = nc;
        spec.win.n_part = 1;
        if !spec.winx.is_null() {
            (*spec.winx).spec.n_part = 1;
        }
        if !g.sp.is_null() {
            spec.partsort = false;
            for (k, dst) in opt_slice_mut(spec.ord_slot, no_u).iter_mut().enumerate() {
                *dst = nc + 1 + (k as i32);
            }
        } else {
            let idx = inp.ncols as usize;
            inp.ncols += 1;
            let mut ic: CSiftAggInCol = FromZeros::new_zeroed();
            ic.typid = INT8OID;
            ic.r#type = SVEC_I64;
            inp.col[idx] = ic;
        }
        sift_pg_base::pg::planner::live(&raw mut g.src)
    }
}
