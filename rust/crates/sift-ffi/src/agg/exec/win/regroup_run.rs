//! Window partition regroup source (`sift_win_regroup_fits`, `sift_win_regroup_over`)
//! (replaces Part 1 of `src/host_pg/agg_exec_win_par.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::NUMERICOID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::agg::SIFT_AGG_MAX_COLS;
use crate::agg::exec::abi::vec::{
    CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128,
    SVEC_STRVIEW,
};
use crate::agg::exec::consts::{FLOAT8OID, INT8OID, TEXTOID};
use crate::agg::exec::spill::rows_abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::agg::exec::unnest::leaf::CSiftAggWindowSpec;
use crate::agg::exec::win::partsort::{
    CSiftAggBatch, CSiftAggSource, CSiftWinPsKey, CSiftWinPsSpec, CSiftWinSpillOut,
    SIFT_CELL_STATE_NAN, SIFT_CELL_STATE_NULL, SIFT_CELL_STATE_VALUE,
};
use crate::agg::exec::win::regroup::{
    CRegroupOrdKey, sift_rs_win_rg_drain_to_spill, sift_rs_win_rg_drop, sift_rs_win_rg_ensure_room,
    sift_rs_win_rg_fits, sift_rs_win_rg_memory_batch, sift_rs_win_rg_new, sift_rs_win_rg_push_row,
    sift_rs_win_rg_seal_vec, sift_rs_win_rg_sort_rows, sift_rs_win_rg_spill_peers,
    sift_rs_win_rg_type_ok,
};
use crate::c_host::sift_host_limit_get;
use crate::guard::host_try;
use crate::r3_apv_ffi::ht_generic::sift_genkey_bytes;

use crate::agg::exec::abi::{
    par::PG_TC_CMP_PROC_FINFO,
    win_topn::{CSiftAggInCol, CSiftAggInput},
};
use crate::agg::exec::win::plan_node::window_keep;
use crate::agg::exec::win::spill_run::{
    CSiftWinSpill, sift_win_spill_begin, sift_win_spill_end, sift_win_spill_put,
    sift_win_spill_read, sift_win_spill_sort,
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::pg_leaves::{
        FunctionCall2Coll, PG_MAX_ALLOC_SIZE, c_try, check_interrupts, datumCopy, datumGetSize,
        getBaseType, invariant_check, list_len, list_nth_ptr, mcxt_alloc, mcxt_alloc_aligned,
        mcxt_alloc0, mcxt_create_small, mcxt_switch, p_u64, pg_op, pg_type_len_byval, pwt_pg_entry,
        sift_collate_is_c, sift_rs_own, varstr_cmp,
    },
    pg::externs::{MemoryContextReset, sift_rs_owned_drop},
    r3_apv_ffi::{
        core_a::{
            datum::{sift_agg_native_datum, sift_agg_numeric_nan},
            ht_pg::{sift_genkey_free, sift_genkey_intern, sift_genkey_new},
        },
        vexpr_plan_ffi::sift_agg_input_add_var,
    },
    sys::crt::host::runtime_ext::sift_mem_allocset_create,
};

const RG_MAX_ROWS: i64 = (PG_MAX_ALLOC_SIZE / 16) as i64;
const RG_MAX_GROUPS: i64 = 33_554_431;
use crate::agg::exec::consts::FMGR_INFO_SIZE;

#[inline]
const fn vec_cell_size(vt: u32) -> usize {
    match vt {
        SVEC_BOOL => 1,
        SVEC_I32 => 4,
        SVEC_NUM128 | SVEC_STRVIEW => 16,
        _ => 8,
    }
}

#[inline]
unsafe fn vec_valid_at(v: &CSiftVec, r: usize) -> bool {
    // SAFETY: reads validity bitmap at `r`.
    v.all_valid || ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
}

#[inline]
unsafe fn vec_nan_at(v: &CSiftVec, r: usize) -> bool {
    // SAFETY: reads NaN bitmap at `r`.
    !v.nan.is_null() && ((unsafe { *v.nan.add(r >> 6) } >> (r & 63)) & 1) != 0
}

#[inline]
unsafe fn vec_state_at(v: &CSiftVec, r: usize) -> u8 {
    // SAFETY: checks NaN then valid bitmaps.
    unsafe {
        if vec_nan_at(v, r) {
            SIFT_CELL_STATE_NAN
        } else if !vec_valid_at(v, r) {
            SIFT_CELL_STATE_NULL
        } else {
            SIFT_CELL_STATE_VALUE
        }
    }
}

#[inline]
unsafe fn vec_int_at(v: &CSiftVec, r: usize) -> i64 {
    // SAFETY: reads integer lane according to `v.r#type`.
    unsafe {
        if v.r#type == SVEC_BOOL {
            i64::from(*v.data.cast::<u8>().add(r))
        } else if v.r#type == SVEC_I32 {
            i64::from(*v.data.cast::<i32>().add(r))
        } else {
            *v.data.cast::<i64>().add(r)
        }
    }
}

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
    rs: *mut c_void,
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
    otag: *mut u64,
}

pub(crate) unsafe fn sift_win_regroup_fits(
    input: *const CSiftAggInput,
    vars: *const c_void,
    n_part: c_int,
    rows: f64,
    groups: f64,
    keep: u64,
    max_bytes: u64,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut inp = *input;
            let nv = list_len(vars);
            for i in 0..nv {
                let v = list_nth_ptr(vars, i);
                let _ = c_try(|| sift_agg_input_add_var(&raw mut inp, v))?;
            }
            if (inp.ncols as usize) >= SIFT_AGG_MAX_COLS {
                return Ok(false);
            }
            let mut types = [0u32; SIFT_AGG_MAX_COLS];
            for i in 0..(inp.ncols as usize) {
                types[i] = inp.col[i].r#type;
            }
            Ok(sift_rs_win_rg_fits(
                types.as_ptr(),
                inp.ncols,
                n_part,
                rows,
                groups,
                keep,
                max_bytes,
            ))
        })
    }
}

unsafe fn genkey_type(vt: u32, typid: u32) -> Result<u32, SiftError> {
    if vt == SVEC_F64 {
        Ok(FLOAT8OID)
    } else if vt == SVEC_NUM64 || vt == SVEC_NUM128 {
        Ok(NUMERICOID)
    } else if vt == SVEC_STRVIEW {
        Ok(TEXTOID)
    } else {
        // SAFETY: `getBaseType` runs under `c_try`.
        unsafe { c_try(|| getBaseType(typid)) }
    }
}

unsafe fn part_key_value(
    g: *mut Regroup,
    k: usize,
    v: &CSiftVec,
    r: usize,
    is_null: *mut bool,
) -> Result<i64, SiftError> {
    // SAFETY: extracts integer or genkey-interned partition key value at `r`.
    unsafe {
        let gk = *(*g).genkeys.add(k);
        if gk.is_null() {
            let valid = vec_valid_at(v, r);
            *is_null = !valid;
            return Ok(if valid { vec_int_at(v, r) } else { 0 });
        }
        if vec_nan_at(v, r) {
            *is_null = false;
            let nc = (*g).nan_code.add(k);
            if *nc == 0 {
                let old = mcxt_switch((*g).tmp_cx);
                let res = (|| -> Result<u32, SiftError> {
                    let nan_d = if v.r#type == SVEC_F64 {
                        (*v.data.cast::<f64>().add(r)).to_bits()
                    } else {
                        c_try(|| sift_agg_numeric_nan())? as u64
                    };
                    c_try(|| sift_genkey_intern(gk, nan_d as usize))
                })();
                mcxt_switch(old);
                *nc = res?;
            }
            return Ok(i64::from(*nc));
        }
        if !vec_valid_at(v, r) {
            *is_null = true;
            return Ok(0);
        }
        *is_null = false;
        let old = mcxt_switch((*g).tmp_cx);
        let res = (|| -> Result<i64, SiftError> {
            let slot = *(*g).spec.part_slot.add(k) as usize;
            let gt = genkey_type(v.r#type, (*g).spec.typid[slot])?;
            let d = c_try(|| sift_agg_native_datum(v, r as u16, gt, i32::from(v.scale)))?;
            let code = c_try(|| sift_genkey_intern(gk, d))?;
            Ok(i64::from(code))
        })();
        mcxt_switch(old);
        res
    }
}

unsafe fn genkey_total_bytes(g: *const Regroup) -> u64 {
    // SAFETY: sums bytes of active `SiftGenKey` tables.
    unsafe {
        let mut b = 0u64;
        for k in 0..((*g).spec.n_part as usize) {
            let gk = *(*g).genkeys.add(k);
            if !gk.is_null() {
                b += sift_genkey_bytes(gk);
            }
        }
        b
    }
}

unsafe extern "C" fn rg_cmp_str_cb(
    arg: *mut c_void,
    ord_k: c_int,
    a: *const u8,
    alen: u32,
    b: *const u8,
    blen: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        crate::guard::run_ffi(err, || {
            let g = &*arg.cast::<Regroup>();
            let coll = (*g.spec.ord.add(ord_k as usize)).collid;
            let r = c_try(|| varstr_cmp(a.cast(), alen as i32, b.cast(), blen as i32, coll))?;
            *out = if r < 0 { -1 } else { i32::from(r > 0) };
            Ok(())
        })
    }
}

unsafe extern "C" fn rg_cmp_datum_cb(
    arg: *mut c_void,
    ord_k: c_int,
    a: u64,
    b: u64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        crate::guard::run_ffi(err, || {
            let g = &*arg.cast::<Regroup>();
            let fl = g
                .ord_cmp
                .add((ord_k as usize) * FMGR_INFO_SIZE)
                .cast::<c_void>();
            let coll = (*g.spec.ord.add(ord_k as usize)).collid;
            let r = c_try(|| FunctionCall2Coll(fl, coll, a, b))? as i32;
            *out = if r < 0 { -1 } else { i32::from(r > 0) };
            Ok(())
        })
    }
}

unsafe extern "C" fn rg_datum_size_cb(
    arg: *mut c_void,
    col: c_int,
    d: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        crate::guard::run_ffi(err, || {
            let g = &*arg.cast::<Regroup>();
            let c = col as usize;
            *out = if g.typbyval[c] {
                0
            } else {
                let tl = i32::from(g.typlen[c]);
                c_try(|| datumGetSize(d, false, tl))? as u64
            };
            Ok(())
        })
    }
}

unsafe extern "C" fn rg_spill_put_cb(
    ctx: *mut c_void,
    tag: u64,
    states: *const u8,
    cells: *const *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        crate::guard::run_ffi(err, || {
            c_try(|| sift_win_spill_put(ctx.cast(), tag, states, cells))
        })
    }
}

unsafe fn free_genkeys(g: *mut Regroup) -> Result<(), SiftError> {
    // SAFETY: frees all `SiftGenKey` handles.
    unsafe {
        for k in 0..((*g).spec.n_part as usize) {
            let gkp = (*g).genkeys.add(k);
            if !(*gkp).is_null() {
                let gk = *gkp;
                *gkp = ptr::null_mut();
                c_try(|| sift_genkey_free(gk))?;
            }
        }
    }
    Ok(())
}

unsafe fn start_spill(g: *mut Regroup) -> Result<(), SiftError> {
    // SAFETY: switches `Regroup` to external `SiftWinSpill` and drains in-memory rows.
    unsafe {
        let mut ps: CSiftWinPsSpec = core::mem::zeroed();
        ps.ncols = (*g).spec.ncols;
        ps.n_ord = (*g).spec.n_part + (*g).spec.n_ord;
        let ord_arr = mcxt_alloc((*g).cx, (ps.n_ord as usize) * size_of::<CSiftWinPsKey>())?
            .cast::<CSiftWinPsKey>();
        ps.r#type = (*g).spec.vtype;
        ps.scale = (*g).spec.scale;
        ps.typid = (*g).spec.typid;
        ps.collid = (*g).spec.collid;
        for k in 0..((*g).spec.n_part as usize) {
            let slot = *(*g).spec.part_slot.add(k);
            *ord_arr.add(k) = CSiftWinPsKey {
                slot,
                desc: false,
                nulls_first: false,
                _pad: [0; 2],
                typid: (*g).spec.typid[slot as usize],
                collid: *(*g).spec.part_collid.add(k),
            };
        }
        let np = (*g).spec.n_part as usize;
        for k in 0..((*g).spec.n_ord as usize) {
            let mut ok = *(*g).spec.ord.add(k);
            ok.typid = (*g).spec.typid[ok.slot as usize];
            *ord_arr.add(np + k) = ok;
        }
        ps.ord = ord_arr;
        let cx = (*g).cx;
        let max_b = (*g).spec.max_bytes;
        (*g).sp = c_try(|| sift_win_spill_begin(cx, &raw const ps, max_b))?;
        let sp = (*g).sp.cast::<c_void>();
        host_try(|eb| sift_rs_win_rg_drain_to_spill((*g).rs, sp, rg_spill_put_cb, eb))?;
        free_genkeys(g)?;
        if !(*g).data_cx.is_null() {
            c_try(|| MemoryContextReset(((*g).data_cx).cast()))?;
        }
    }
    Ok(())
}

unsafe fn spill_row(g: *mut Regroup, b: &CSiftAggBatch, r: usize) -> Result<(), SiftError> {
    // SAFETY: extracts row `r` cells and writes to `g->sp`.
    unsafe {
        let mut state = [0u8; SIFT_AGG_MAX_COLS];
        let mut cell = [ptr::null::<c_char>(); SIFT_AGG_MAX_COLS];
        for c in 0..((*g).spec.ncols as usize) {
            let v = &*b.col.add(c);
            state[c] = vec_state_at(v, r);
            cell[c] = v.data.cast::<c_char>().add(r * (*g).esz[c]);
        }
        let sp = (*g).sp;
        let tag = *b.tag.add(r);
        c_try(|| sift_win_spill_put(sp, tag, state.as_ptr(), cell.as_ptr()))
    }
}

unsafe fn append_row(g: *mut Regroup, b: &CSiftAggBatch, r: usize) -> Result<(), SiftError> {
    // SAFETY: appends row `r` to in-memory regroup or spills when over budget.
    unsafe {
        let gkb = genkey_total_bytes(g);
        if (*g).sp.is_null() {
            let mut fits = false;
            host_try(|eb| {
                sift_rs_win_rg_ensure_room(
                    (*g).rs,
                    gkb,
                    g.cast(),
                    Some(rg_cmp_str_cb),
                    Some(rg_cmp_datum_cb),
                    Some(rg_datum_size_cb),
                    &raw mut fits,
                    eb,
                )
            })?;
            if !fits {
                start_spill(g)?;
            }
        }
        if !(*g).sp.is_null() {
            return spill_row(g, b, r);
        }
        for k in 0..((*g).spec.n_part as usize) {
            let sl = *(*g).spec.part_slot.add(k) as usize;
            *(*g).key.add(k) = part_key_value(g, k, &*b.col.add(sl), r, (*g).nulls.add(k))?;
        }
        let mut states = [0u8; SIFT_AGG_MAX_COLS];
        let mut cells = [ptr::null::<u8>(); SIFT_AGG_MAX_COLS];
        let mut copied = [0u64; SIFT_AGG_MAX_COLS];
        let mut extra_datum = 0u64;
        for c in 0..((*g).spec.ncols as usize) {
            let v = &*b.col.add(c);
            states[c] = vec_state_at(v, r);
            if states[c] == SIFT_CELL_STATE_VALUE
                && (*g).spec.vtype[c] == SVEC_DATUM
                && !(*g).typbyval[c]
            {
                let d_in = *v.data.cast::<u64>().add(r);
                let tl = i32::from((*g).typlen[c]);
                let old = mcxt_switch((*g).data_cx);
                let cp = c_try(|| datumCopy(d_in, false, tl));
                mcxt_switch(old);
                copied[c] = cp?;
                cells[c] = (&raw const copied[c]).cast();
                let dc = copied[c];
                extra_datum += c_try(|| datumGetSize(dc, false, tl))? as u64;
            } else {
                cells[c] = v.data.cast::<u8>().add(r * (*g).esz[c]);
            }
        }
        if !sift_rs_win_rg_push_row(
            (*g).rs,
            *b.tag.add(r),
            (*g).key,
            (*g).nulls,
            gkb,
            states.as_ptr(),
            cells.as_ptr(),
            extra_datum,
        ) {
            start_spill(g)?;
            spill_row(g, b, r)?;
        }
    }
    Ok(())
}

unsafe fn drain_regroup(g: *mut Regroup) -> Result<(), SiftError> {
    // SAFETY: drains all batches from `g->inp` and sorts in-memory or spill.
    unsafe {
        let mut b: CSiftAggBatch = core::mem::zeroed();
        let next_fn = (*(*g).inp).next.unwrap_or_else(|| unreachable!());
        let inp = (*g).inp;
        while c_try(|| next_fn(inp, &raw mut b))? {
            check_interrupts()?;
            invariant_check(!b.tag.is_null(), "the rows of a window have no tag")?;
            for r in 0..(b.n as usize) {
                let act = b.mask.is_null() || ((*b.mask.add(r >> 6) >> (r & 63)) & 1) != 0;
                if act {
                    append_row(g, &b, r)?;
                }
            }
            c_try(|| MemoryContextReset(((*g).tmp_cx).cast()))?;
        }
        if !(*g).sp.is_null() {
            let sp = (*g).sp;
            c_try(|| sift_win_spill_sort(sp))?;
        } else {
            sift_rs_win_rg_sort_rows((*g).rs);
        }
    }
    Ok(())
}

unsafe fn spill_batch(g: *mut Regroup) -> Result<u32, SiftError> {
    // SAFETY: reads next batch from spill and computes partition peer numbers.
    unsafe {
        c_try(|| MemoryContextReset(((*g).spill_cx).cast()))?;
        let mut o = CSiftWinSpillOut {
            cx: (*g).spill_cx,
            col: (*g).obuf,
            state: (*g).ostate,
            tag: (*g).otag,
            peer: (*g).spill_peer,
        };
        let nkeys = ((*g).spec.n_part + (*g).spec.n_ord) as usize;
        for k in 0..nkeys {
            *o.peer.add(k) = (*(*g).opeer.add(k)).as_mut_ptr();
        }
        let sp = (*g).sp;
        let m = u32::from(c_try(|| {
            sift_win_spill_read(sp, VEC_LEN as u16, &raw mut o)
        })?);
        sift_rs_win_rg_spill_peers((*g).rs, o.peer.cast(), m, (*g).opart.as_mut_ptr());
        Ok(m)
    }
}

unsafe extern "C" fn rg_next_cb(s: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let g = s.cast::<Regroup>();
            let m = if !(*g).sp.is_null() {
                spill_batch(g)?
            } else {
                sift_rs_win_rg_memory_batch(
                    (*g).rs,
                    (*g).obuf.as_ptr().cast(),
                    (*g).ostate.as_ptr(),
                    (*g).opart.as_mut_ptr(),
                    (*g).otag,
                )
            };
            if m == 0 {
                return Ok(false);
            }
            let nc = (*g).spec.ncols as usize;
            for c in 0..nc {
                sift_rs_win_rg_seal_vec(
                    (*g).obuf[c].cast(),
                    (*g).ostate[c],
                    m,
                    (*g).spec.vtype[c],
                    (*g).spec.scale[c],
                    (*g).ovalid[c].as_mut_ptr(),
                    (*g).onan[c].as_mut_ptr(),
                    (*g).ovec.add(c),
                );
            }
            *(*g).ovec.add(nc) = CSiftVec {
                data: (*g).opart.as_mut_ptr().cast(),
                len: m as u16,
                all_valid: true,
                dense: true,
                r#type: SVEC_I64,
                ..core::mem::zeroed()
            };
            if !(*g).sp.is_null() {
                let np = (*g).spec.n_part as usize;
                for k in 0..((*g).spec.n_ord as usize) {
                    *(*g).ovec.add(nc + 1 + k) = CSiftVec {
                        data: (*(*g).opeer.add(np + k)).as_mut_ptr().cast(),
                        len: m as u16,
                        all_valid: true,
                        dense: true,
                        r#type: SVEC_I64,
                        ..core::mem::zeroed()
                    };
                }
            }
            *out = CSiftAggBatch {
                n: m as u16,
                col: (*g).ovec,
                masks: ptr::null(),
                mask: ptr::null(),
                tag: (*g).otag,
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
    // SAFETY: delegates to wrapped source `fetch`.
    unsafe {
        let inp = (*s.cast::<Regroup>()).inp;
        ((*inp).fetch.unwrap_or_else(|| unreachable!()))(inp, tag, attnos, n, values, isnull)
    }
}

unsafe extern "C" fn rg_close_cb(s: *mut CSiftAggSource) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let g = s.cast::<Regroup>();
            let inp = (*g).inp;
            let close_fn = (*inp).close.unwrap_or_else(|| unreachable!());
            c_try(|| close_fn(inp))?;
            if !(*g).sp.is_null() {
                let sp = (*g).sp;
                c_try(|| sift_win_spill_end(sp))?;
            }
            free_genkeys(g)?;
            c_try(|| {
                sift_rs_owned_drop((*g).own);
                MemoryContextDelete(((*g).spill_cx).cast());
                MemoryContextDelete(((*g).tmp_cx).cast());
                MemoryContextDelete(((*g).data_cx).cast());
            })
        });
    }
}

pub(crate) unsafe fn sift_win_regroup_over(
    cx: *mut HostMemCtx,
    src: *mut CSiftAggSource,
    inp: *mut CSiftAggInput,
    spec: *mut CSiftAggWindowSpec,
    max_bytes: u64,
) -> *mut CSiftAggSource {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let nc = (*inp).ncols;
            let np = (*spec).win.n_part;
            let no = (*spec).win.n_ord;
            invariant_check(
                (nc as usize) < SIFT_AGG_MAX_COLS && np >= 1,
                "window: too many columns or keys to put together",
            )?;
            let mut rg = RegroupSpec {
                ncols: nc,
                vtype: [0; SIFT_AGG_MAX_COLS],
                scale: [0; SIFT_AGG_MAX_COLS],
                typid: [0; SIFT_AGG_MAX_COLS],
                collid: [0; SIFT_AGG_MAX_COLS],
                n_part: np,
                part_slot: mcxt_alloc(cx, (np as usize) * size_of::<c_int>())?.cast(),
                part_collid: (*spec).part_collid,
                n_ord: no,
                ord: mcxt_alloc(cx, (no.max(1) as usize) * size_of::<CSiftWinPsKey>())?.cast(),
                keep: window_keep(&*spec),
                max_bytes,
            };
            ptr::copy_nonoverlapping((*spec).part_slot, rg.part_slot, np as usize);
            if no > 0 {
                ptr::copy_nonoverlapping((*spec).ps.ord, rg.ord, no as usize);
            }
            for i in 0..(nc as usize) {
                rg.vtype[i] = (*inp).col[i].r#type;
                rg.scale[i] = (*inp).col[i].scale;
                rg.typid[i] = (*inp).col[i].typid;
            }
            for k in 0..(np as usize) {
                rg.collid[*rg.part_slot.add(k) as usize] = *(*spec).part_collid.add(k);
            }
            for k in 0..(no as usize) {
                let ok = &mut *rg.ord.add(k);
                ok.typid = (*inp).col[ok.slot as usize].typid;
                ok.collid = *(*spec).ord_collid.add(k);
                rg.collid[ok.slot as usize] = *(*spec).ord_collid.add(k);
            }
            let g = mcxt_alloc0(cx, size_of::<Regroup>())?.cast::<Regroup>();
            (*g).inp = src;
            (*g).cx = cx;
            (*g).data_cx =
                c_try(|| sift_mem_allocset_create(cx.cast(), c"sift win regroup data".as_ptr()))?
                    .cast();
            (*g).tmp_cx = mcxt_create_small(cx, c"sift win regroup tmp")?;
            (*g).spill_cx = mcxt_create_small(cx, c"sift win regroup spill")?;
            (*g).spec = rg;
            (*g).key = mcxt_alloc(cx, (np as usize) * size_of::<i64>())?.cast();
            (*g).nulls = mcxt_alloc(cx, np as usize)?.cast();
            (*g).genkeys = mcxt_alloc0(cx, (np as usize) * size_of::<*mut c_void>())?.cast();
            (*g).nan_code = mcxt_alloc0(cx, (np as usize) * size_of::<u32>())?.cast();
            (*g).ord_cmp = mcxt_alloc0(cx, (no.max(1) as usize) * FMGR_INFO_SIZE)?.cast();
            (*g).spill_peer = mcxt_alloc(cx, ((np + no) as usize) * size_of::<*mut i64>())?.cast();
            (*g).opeer = mcxt_alloc(cx, ((np + no) as usize) * size_of::<[i64; VEC_LEN]>())?.cast();
            (*g).ovec = mcxt_alloc(cx, ((nc + 1 + no) as usize) * size_of::<CSiftVec>())?.cast();
            (*g).otag = mcxt_alloc(cx, VEC_LEN * size_of::<u64>())?.cast();
            let mut types = [0u32; SIFT_AGG_MAX_COLS];
            for c in 0..(nc as usize) {
                invariant_check(
                    sift_rs_win_rg_type_ok(rg.vtype[c]),
                    "window: a column of a type the partition regroup does not hold",
                )?;
                types[c] = rg.vtype[c];
                (*g).esz[c] = vec_cell_size(rg.vtype[c]);
                if rg.vtype[c] == SVEC_DATUM && rg.typid[c] != 0 {
                    let bt = c_try(|| getBaseType(rg.typid[c]))?;
                    let (tl, bv) = pg_type_len_byval(bt)?;
                    (*g).typlen[c] = tl;
                    (*g).typbyval[c] = bv;
                }
                (*g).obuf[c] = mcxt_alloc_aligned(
                    cx,
                    (*g).esz[c] * VEC_LEN + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    false,
                )?
                .cast();
                (*g).ostate[c] = mcxt_alloc0(cx, VEC_LEN)?.cast();
            }
            for k in 0..(np as usize) {
                let slot = *rg.part_slot.add(k) as usize;
                let vt = rg.vtype[slot];
                if vt != SVEC_I32 && vt != SVEC_I64 && vt != SVEC_BOOL {
                    let gt = genkey_type(vt, rg.typid[slot])?;
                    let dcx = (*g).data_cx;
                    let coll = *rg.part_collid.add(k);
                    *(*g).genkeys.add(k) = c_try(|| sift_genkey_new(dcx.cast(), gt, coll))?;
                }
            }
            let mut ords = Vec::with_capacity(no.max(0) as usize);
            for k in 0..(no as usize) {
                let ok = &*rg.ord.add(k);
                let non_c = ok.collid != 0 && !c_try(|| sift_collate_is_c(ok.collid))?;
                ords.push(CRegroupOrdKey {
                    slot: ok.slot,
                    desc: ok.desc,
                    nulls_first: ok.nulls_first,
                    non_c_coll: non_c,
                });
                let sl = ok.slot as usize;
                if rg.vtype[sl] == SVEC_DATUM && rg.typid[sl] != 0 {
                    let bt = c_try(|| getBaseType(rg.typid[sl]))?;
                    let fdst = (*g).ord_cmp.add(k * FMGR_INFO_SIZE);
                    let _ = pg_op(
                        4,
                        &[
                            u64::from(bt),
                            PG_TC_CMP_PROC_FINFO as u64,
                            p_u64(fdst),
                            p_u64(cx),
                            0,
                        ],
                    )?;
                }
            }
            let max_r = sift_host_limit_get(c"win_regroup_rows".as_ptr(), RG_MAX_ROWS) as u64;
            let max_g = sift_host_limit_get(c"win_regroup_groups".as_ptr(), RG_MAX_GROUPS) as u64;
            (*g).rs = sift_rs_win_rg_new(
                types.as_ptr(),
                nc,
                np,
                if ords.is_empty() {
                    ptr::null()
                } else {
                    ords.as_ptr()
                },
                no,
                rg.keep,
                rg.max_bytes,
                max_r,
                max_g,
            );
            let rs_p = (*g).rs;
            (*g).own = c_try(|| sift_rs_own(cx, rs_p, sift_rs_win_rg_drop))?;
            (*g).src = CSiftAggSource {
                next: Some(rg_next_cb),
                skip: None,
                fetch: Some(rg_fetch_cb),
                close: Some(rg_close_cb),
                _pad: [0; 2],
            };
            drain_regroup(g)?;
            *(*spec).part_slot = nc;
            (*spec).win.n_part = 1;
            if !(*spec).winx.is_null() {
                (*(*spec).winx).spec.n_part = 1;
            }
            if !(*g).sp.is_null() {
                (*spec).partsort = false;
                for k in 0..(no as usize) {
                    *(*spec).ord_slot.add(k) = nc + 1 + (k as i32);
                }
            } else {
                let idx = (*inp).ncols as usize;
                (*inp).ncols += 1;
                let mut ic: CSiftAggInCol = core::mem::zeroed();
                ic.typid = INT8OID;
                ic.r#type = SVEC_I64;
                (*inp).col[idx] = ic;
            }
            Ok(&raw mut (*g).src)
        })
    }
}
