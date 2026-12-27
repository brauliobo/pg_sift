//! Window external spill sort (`SiftWinSpill`: begin, put, sort, read, end)
//! (replaces Part 1 of `src/host_pg/agg_exec_win_spill.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_abi::pg::{BYTEAOID, VARHDRSZ};
use sift_agg_exec::win::regroup::{CELL_VALUE, VEC_STRVIEW};
use sift_agg_exec::win::spill_codec::{INLINE_STR_MAX, WinSpillCodec};
use sift_host::SiftError;

use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::bridges::sift_rs_win_spill_state_code;
use crate::abi::vec::{
    CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};
use crate::consts::{INT2OID, INT8OID};
use crate::host::sift_bsort_end;
use crate::win::partsort::{
    CSiftWinPsSpec, CSiftWinSpillOut, SIFT_CELL_STATE_VALUE, sift_win_ps_elem_size,
};
use crate::win::spill::{
    sift_rs_win_spill_codec_cmp, sift_rs_win_spill_codec_drop, sift_rs_win_spill_codec_new,
    sift_rs_win_spill_key_kind, sift_rs_win_spill_value_op, sift_rs_win_spill_value_type,
};
use crate::win::stream_abi::CWinI128;

use crate::abi::host_shims::sift_agg_scaled_numeric;
use crate::abi::par::{PG_INT2_LT, PG_INT8_LT, PG_TC_EQ_OPR_FINFO, PG_TC_GT_OPR, PG_TC_LT_OPR};
use crate::abi::pg_leaves::{
    CreateTemplateTupleDesc, DirectFunctionCall1Coll, ExecDropSingleTupleTableSlot,
    FunctionCall2Coll, MakeSingleTupleTableSlot, TTSOpsMinimalTuple, TTSOpsVirtual,
    TupleDescInitEntry, c_try, check_interrupts, cstring_to_text_with_len, datumCopy,
    datumEstimateSpace, datumRestore, datumSerialize, fast, getBaseType, int8_numeric, mcxt_alloc,
    mcxt_create_small, mcxt_switch, p_u64, palloc, palloc0, pg_op, pg_type_len_byval, pwt_pg_entry,
    sift_alloc_grow, sift_rs_own, sift_tupdesc_finalize, u64_p,
};
use crate::host::{
    sift_bsort_begin_raw, sift_bsort_begin_tuple, sift_bsort_finish, sift_bsort_get_slot,
    sift_bsort_next_raw, sift_bsort_put_raw, sift_bsort_put_slot, sift_mem_allocset_create,
};
use crate::pg::externs::{MemoryContextReset, sift_rs_owned_drop};
use sift_pg_base::abi::externs::MemoryContextDelete;

const INLINE_STR: u32 = 12;
const KEY_TEXT: u8 = 2;
const KEY_NUMERIC: u8 = 3;
const KEY_DATUM: u8 = 4;
const KEY_BYTEA: u8 = 5;
use crate::consts::FMGR_INFO_SIZE;
const VARHDR_BYTES: usize = VARHDRSZ as usize;

#[repr(C)]
pub struct CSiftWinSpill {
    cx: *mut HostMemCtx,
    row_cx: *mut HostMemCtx,
    prev_cx: *mut HostMemCtx,
    spec: CSiftWinPsSpec,
    desc: *mut c_void,
    ts: *mut c_void,
    raw_keys: bool,
    slot_in: *mut c_void,
    slot_out: *mut c_void,
    seq: i64,
    esz: [usize; SIFT_AGG_MAX_COLS],
    typlen: [i16; SIFT_AGG_MAX_COLS],
    typbyval: [bool; SIFT_AGG_MAX_COLS],
    ktype: *mut u32,
    klt: *mut u32,
    kgt: *mut u32,
    keq: *mut u8,
    codec: *mut WinSpillCodec,
    codec_own: *mut c_void,
}

#[inline]
unsafe fn ord_kind(sp: *const CSiftWinSpill, k: usize) -> u8 {
    // SAFETY: reads `spec.r#type[spec.ord[k].slot]`.
    unsafe {
        let slot = (*(*sp).spec.ord.add(k)).slot as usize;
        sift_rs_win_spill_key_kind((*sp).spec.r#type[slot])
    }
}

unsafe extern "C" fn compare_fixed_row_cb(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: delegates to `sift_rs_win_spill_codec_cmp`.
    unsafe {
        sift_rs_win_spill_codec_cmp(
            &*(*arg.cast::<CSiftWinSpill>()).codec,
            a,
            alen,
            ak0,
            b,
            blen,
            bk0,
        )
    }
}

unsafe fn bytes_datum(p: *const u8, len: usize) -> Result<u64, SiftError> {
    let r = pg_op(5, &[0, p_u64(p), len as u64])?;
    Ok(r[0])
}

unsafe fn key_datum(t: u32, scale: i16, cell: *const c_char) -> Result<u64, SiftError> {
    // SAFETY: converts typed cell bytes into a PG Datum.
    unsafe {
        match t {
            SVEC_BOOL => Ok(u64::from(*cell.cast::<u8>())),
            SVEC_I32 => {
                let mut v = 0i32;
                ptr::copy_nonoverlapping(cell.cast::<u8>(), (&raw mut v).cast(), size_of::<i32>());
                Ok(i64::from(v) as u64)
            }
            SVEC_F64 => {
                let mut v = 0u64;
                ptr::copy_nonoverlapping(cell.cast::<u8>(), (&raw mut v).cast(), size_of::<u64>());
                Ok(v)
            }
            SVEC_NUM64 => {
                let mut v = 0i64;
                ptr::copy_nonoverlapping(cell.cast::<u8>(), (&raw mut v).cast(), size_of::<i64>());
                let w = CWinI128 {
                    lo: v as u64,
                    hi: if v < 0 { -1 } else { 0 },
                };
                c_try(|| sift_agg_scaled_numeric(w, i32::from(scale)))
            }
            SVEC_NUM128 => {
                let mut w = CWinI128::default();
                ptr::copy_nonoverlapping(
                    cell.cast::<u8>(),
                    (&raw mut w).cast(),
                    size_of::<CWinI128>(),
                );
                c_try(|| sift_agg_scaled_numeric(w, i32::from(scale)))
            }
            SVEC_STRVIEW => {
                let mut sv: CSiftStrView = core::mem::zeroed();
                ptr::copy_nonoverlapping(
                    cell.cast::<u8>(),
                    (&raw mut sv).cast(),
                    size_of::<CSiftStrView>(),
                );
                let ptr_s = if sv.len > INLINE_STR {
                    sv.u.ptr
                } else {
                    sv.prefix.as_ptr().cast::<c_char>()
                };
                let len = sv.len as i32;
                c_try(|| cstring_to_text_with_len(ptr_s, len) as usize as u64)
            }
            SVEC_DATUM => {
                let mut d = 0u64;
                ptr::copy_nonoverlapping(cell.cast::<u8>(), (&raw mut d).cast(), size_of::<u64>());
                Ok(d)
            }
            _ => {
                let mut v = 0i64;
                ptr::copy_nonoverlapping(cell.cast::<u8>(), (&raw mut v).cast(), size_of::<i64>());
                Ok(v as u64)
            }
        }
    }
}

unsafe fn empty_key(kind: u8) -> Result<u64, SiftError> {
    // SAFETY: produces non-null dummy key Datum for NULL/NaN sort rows.
    unsafe {
        if kind == KEY_BYTEA {
            bytes_datum(c"".as_ptr().cast(), 0)
        } else if kind == KEY_TEXT {
            c_try(|| cstring_to_text_with_len(c"".as_ptr(), 0) as usize as u64)
        } else if kind == KEY_NUMERIC {
            c_try(|| DirectFunctionCall1Coll(int8_numeric, 0, 0))
        } else {
            Ok(0)
        }
    }
}

pub unsafe fn sift_win_spill_begin(
    parent: *mut HostMemCtx,
    spec: *const CSiftWinPsSpec,
    bytes: u64,
) -> *mut CSiftWinSpill {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let cx = c_try(|| sift_mem_allocset_create(parent, c"sift window spill".as_ptr()))?;
            let old = mcxt_switch(cx.cast());
            let res = (|| -> Result<*mut CSiftWinSpill, SiftError> {
                let sp = palloc0(size_of::<CSiftWinSpill>())?.cast::<CSiftWinSpill>();
                let n_ord = (*spec).n_ord as usize;
                let nkeys = 2 * n_ord + 1;
                let mut att = vec![0i16; nkeys];
                let mut op = vec![0u32; nkeys];
                let mut coll = vec![0u32; nkeys];
                let nf = vec![false; nkeys];
                let mut types = [0u32; SIFT_AGG_MAX_COLS];
                let mut oslots = [0i32; SIFT_AGG_MAX_COLS];
                let mut odesc = [false; SIFT_AGG_MAX_COLS];
                let mut onf = [false; SIFT_AGG_MAX_COLS];
                (*sp).cx = cx.cast();
                (*sp).spec = *spec;
                (*sp).keq = palloc0(n_ord.max(1) * FMGR_INFO_SIZE)?.cast();
                (*sp).kgt = palloc0(n_ord.max(1) * size_of::<u32>())?.cast();
                (*sp).klt = palloc0(n_ord.max(1) * size_of::<u32>())?.cast();
                (*sp).ktype = palloc0(n_ord.max(1) * size_of::<u32>())?.cast();
                (*sp).row_cx = mcxt_create_small(cx.cast(), c"sift window spill row")?;
                (*sp).prev_cx = mcxt_create_small(cx.cast(), c"sift window spill peer")?;
                for c in 0..((*spec).ncols as usize) {
                    types[c] = (*spec).r#type[c];
                    (*sp).esz[c] = sift_win_ps_elem_size((*spec).r#type[c]);
                    if (*spec).r#type[c] == SVEC_DATUM && (*spec).typid[c] != 0 {
                        let (tl, bv) = pg_type_len_byval((*spec).typid[c])?;
                        (*sp).typlen[c] = tl;
                        (*sp).typbyval[c] = bv;
                    }
                }
                for k in 0..n_ord {
                    let ok = &*(*spec).ord.add(k);
                    let kind = sift_rs_win_spill_key_kind((*spec).r#type[ok.slot as usize]);
                    let typid = if kind == KEY_DATUM {
                        c_try(|| getBaseType(ok.typid))?
                    } else {
                        sift_rs_win_spill_value_type(kind, 0)
                    };
                    oslots[k] = ok.slot;
                    odesc[k] = ok.desc;
                    onf[k] = ok.nulls_first;
                    *(*sp).ktype.add(k) = typid;
                    if kind == KEY_TEXT || kind == KEY_NUMERIC || kind == KEY_DATUM {
                        let fdst = (*sp).keq.add(k * FMGR_INFO_SIZE);
                        let tc = pg_op(
                            4,
                            &[
                                u64::from(typid),
                                (PG_TC_LT_OPR | PG_TC_GT_OPR | PG_TC_EQ_OPR_FINFO) as u64,
                                p_u64(fdst),
                                p_u64(cx),
                                1,
                            ],
                        )?;
                        *(*sp).klt.add(k) = tc[2] as u32;
                        *(*sp).kgt.add(k) = tc[3] as u32;
                    }
                }
                (*sp).codec = sift_rs_win_spill_codec_new(
                    (*spec).ncols,
                    types.as_ptr(),
                    (*sp).esz.as_ptr(),
                    (*sp).typbyval.as_ptr(),
                    (*spec).n_ord,
                    oslots.as_ptr(),
                    odesc.as_ptr(),
                    onf.as_ptr(),
                    true,
                    &raw mut (*sp).raw_keys,
                );
                let cp = (*sp).codec;
                (*sp).codec_own =
                    c_try(|| sift_rs_own(cx.cast(), cp.cast(), sift_rs_win_spill_codec_drop))?;
                let td = c_try(|| CreateTemplateTupleDesc((2 * n_ord + 2) as i32))?;
                (*sp).desc = td.cast();
                for k in 0..n_ord {
                    let kind = ord_kind(sp, k);
                    let ok = &*(*spec).ord.add(k);
                    let vtype = sift_rs_win_spill_value_type(kind, *(*sp).ktype.add(k));
                    c_try(|| {
                        TupleDescInitEntry(td, (2 * k + 1) as i16, ptr::null(), INT2OID, -1, 0);
                        TupleDescInitEntry(td, (2 * k + 2) as i16, ptr::null(), vtype, -1, 0);
                    })?;
                    att[2 * k] = (2 * k + 1) as i16;
                    op[2 * k] = PG_INT2_LT;
                    coll[2 * k] = 0;
                    att[2 * k + 1] = (2 * k + 2) as i16;
                    op[2 * k + 1] = sift_rs_win_spill_value_op(
                        kind,
                        ok.desc,
                        *(*sp).klt.add(k),
                        *(*sp).kgt.add(k),
                    );
                    coll[2 * k + 1] = ok.collid;
                }
                c_try(|| {
                    TupleDescInitEntry(td, (2 * n_ord + 1) as i16, ptr::null(), INT8OID, -1, 0);
                    TupleDescInitEntry(td, (2 * n_ord + 2) as i16, ptr::null(), BYTEAOID, -1, 0);
                    sift_tupdesc_finalize(td);
                })?;
                att[nkeys - 1] = (2 * n_ord + 1) as i16;
                op[nkeys - 1] = PG_INT8_LT;
                coll[nkeys - 1] = 0;
                let bound = if (*spec).keep > 0 {
                    (*spec).keep as i64
                } else {
                    -1
                };
                (*sp).ts = if (*sp).raw_keys {
                    c_try(|| {
                        sift_bsort_begin_raw(
                            cx,
                            bytes,
                            bound,
                            false,
                            true,
                            Some(compare_fixed_row_cb),
                            sp.cast(),
                        )
                    })?
                    .cast()
                } else {
                    c_try(|| {
                        sift_bsort_begin_tuple(
                            cx,
                            td.cast(),
                            nkeys as i32,
                            att.as_ptr(),
                            op.as_ptr(),
                            coll.as_ptr(),
                            nf.as_ptr(),
                            bytes,
                            bound,
                            false,
                        )
                    })?
                    .cast()
                };
                (*sp).slot_in =
                    c_try(|| MakeSingleTupleTableSlot(td, &raw const TTSOpsVirtual))?.cast();
                let out_ops = if (*sp).raw_keys {
                    &raw const TTSOpsVirtual
                } else {
                    &raw const TTSOpsMinimalTuple
                };
                (*sp).slot_out = c_try(|| MakeSingleTupleTableSlot(td, out_ops))?.cast();
                Ok(sp)
            })();
            mcxt_switch(old);
            res
        })
    }
}

unsafe fn encode_row<'a>(
    codec: &'a mut WinSpillCodec,
    typlen: &[i16],
    tag: u64,
    states: *const u8,
    cells: *const *const c_char,
) -> Result<&'a [u8], SiftError> {
    let nc = codec.ncols;
    // SAFETY: The input batch supplies one state and cell per codec column.
    let (st_s, cell_ptrs) = unsafe {
        (
            slice::from_raw_parts(states, nc),
            slice::from_raw_parts(cells, nc),
        )
    };
    let mut raw_cells = [&[][..]; 64];
    let mut long_strs = [&[][..]; 64];
    // SAFETY: cell pointers cover `esz[c]` bytes when `st_s[c] == CELL_VALUE`.
    unsafe {
        for c in 0..nc {
            if st_s[c] != CELL_VALUE {
                continue;
            }
            let esz = codec.esz[c];
            raw_cells[c] = slice::from_raw_parts(cell_ptrs[c].cast::<u8>(), esz);
            if codec.types[c] == VEC_STRVIEW {
                let sv = &*cell_ptrs[c].cast::<CSiftStrView>();
                if (sv.len as usize) > INLINE_STR_MAX {
                    long_strs[c] = sv.as_bytes();
                }
            }
        }
    }
    codec.encode_payload(
        tag,
        st_s,
        &raw_cells[..nc],
        &long_strs[..nc],
        |col, d, dst| {
            // SAFETY: PostgreSQL sizes and serializes the same datum in the current row context.
            unsafe {
                let tl = i32::from(typlen[col]);
                let est = c_try(|| datumEstimateSpace(d, false, false, tl))?;
                let buf = palloc(est)?.cast::<c_char>();
                let mut end = buf;
                c_try(|| datumSerialize(d, false, false, tl, &raw mut end))?;
                dst.extend_from_slice(slice::from_raw_parts(
                    buf.cast(),
                    end.offset_from(buf) as usize,
                ));
            }
            Ok(())
        },
    )
}

pub unsafe fn sift_win_spill_put(
    sp: *mut CSiftWinSpill,
    tag: u64,
    state: *const u8,
    cell: *const *const c_char,
) -> Result<(), SiftError> {
    // SAFETY: The source row and sort slot are live until the row context is reset.
    unsafe {
        let n = (*sp).spec.n_ord as usize;
        let old = mcxt_switch((*sp).row_cx);
        let res = (|| -> Result<(), SiftError> {
            check_interrupts()?;
            let sl_in = (*sp).slot_in;
            fast(6, p_u64(sl_in), 0, 0);
            let mut tsf = [0u64; 4];
            fast(17, p_u64(sl_in), p_u64(tsf.as_mut_ptr()), 0);
            let vals: *mut u64 = u64_p(tsf[0]);
            let nulls: *mut bool = u64_p(tsf[1]);
            ptr::write_bytes(nulls, 0, 2 * n + 2);
            for k in 0..n {
                let key = &*(*sp).spec.ord.add(k);
                let sl = key.slot as usize;
                let st = *state.add(sl);
                *vals.add(2 * k) =
                    i64::from(sift_rs_win_spill_state_code(key.desc, key.nulls_first, st)) as u64;
                if st == SIFT_CELL_STATE_VALUE {
                    *vals.add(2 * k + 1) =
                        key_datum((*sp).spec.r#type[sl], (*sp).spec.scale[sl], *cell.add(sl))?;
                } else if ord_kind(sp, k) == KEY_DATUM {
                    *vals.add(2 * k + 1) = 0;
                    *nulls.add(2 * k + 1) = true;
                } else {
                    *vals.add(2 * k + 1) = empty_key(ord_kind(sp, k))?;
                }
            }
            let seq = (*sp).seq;
            (*sp).seq += 1;
            *vals.add(2 * n) = seq as u64;
            let payload = encode_row(&mut *(*sp).codec, &(*sp).typlen, tag, state, cell)?;
            let (pl_ptr, pl_len) = (payload.as_ptr(), payload.len());
            if (*sp).raw_keys {
                let key_bytes = 2 * n * size_of::<u64>();
                let len = key_bytes + VARHDR_BYTES + pl_len;
                let grow =
                    c_try(|| sift_alloc_grow(0, len, c"a row of a window that spills".as_ptr()))?;
                let row = palloc(grow)?.cast::<u8>();
                ptr::copy_nonoverlapping(vals.cast::<u8>(), row, key_bytes);
                let hdr = ((VARHDR_BYTES + pl_len) as u32) << 2;
                ptr::copy_nonoverlapping(
                    (&raw const hdr).cast::<u8>(),
                    row.add(key_bytes),
                    VARHDR_BYTES,
                );
                if pl_len > 0 {
                    ptr::copy_nonoverlapping(pl_ptr, row.add(key_bytes + VARHDR_BYTES), pl_len);
                }
                let ts = (*sp).ts;
                c_try(|| sift_bsort_put_raw(ts.cast(), seq as u64, row.cast(), len as u32))?;
            } else {
                let _ = c_try(|| {
                    sift_alloc_grow(
                        0,
                        VARHDR_BYTES + pl_len,
                        c"a row of a window that spills".as_ptr(),
                    )
                })?;
                let b = bytes_datum(pl_ptr, pl_len)?;
                *vals.add(2 * n + 1) = b;
                fast(6, p_u64(sl_in), 1, 0);
                let ts = (*sp).ts;
                c_try(|| sift_bsort_put_slot(ts.cast(), sl_in.cast()))?;
            }
            Ok(())
        })();
        mcxt_switch(old);
        let reset = c_try(|| MemoryContextReset((*sp).row_cx));
        res.and(reset)
    }
}

pub unsafe fn sift_win_spill_sort(sp: *mut CSiftWinSpill) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| c_try(|| sift_bsort_finish(((*sp).ts).cast())));
    }
}

unsafe fn decode_row(
    codec: &WinSpillCodec,
    payload: &[u8],
    out: &CSiftWinSpillOut,
    row: usize,
) -> Result<(), SiftError> {
    let mut states = [0u8; SIFT_AGG_MAX_COLS];
    let mut cells = Vec::with_capacity(codec.ncols);
    // SAFETY: Each output column owns disjoint storage through the current row.
    unsafe {
        for (col, &size) in out.col.iter().zip(&codec.esz).take(codec.ncols) {
            cells.push(slice::from_raw_parts_mut(col.add(row * size), size));
        }
        codec.decode_payload(
            payload,
            &mut *out.tag.add(row),
            &mut states[..codec.ncols],
            &mut cells,
            |_, rem| {
                let mut isnull = false;
                let start = rem.as_ptr().cast::<c_char>();
                let mut at = start.cast_mut();
                let old = mcxt_switch(out.cx);
                let datum = c_try(|| datumRestore(&raw mut at, &raw mut isnull));
                mcxt_switch(old);
                Ok((datum?, at.offset_from(start) as usize))
            },
            |_, bytes| -> Result<u64, SiftError> {
                let dst = mcxt_alloc(out.cx, bytes.len())?.cast::<u8>();
                ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                Ok(p_u64(dst))
            },
        )?;
        for (dst, state) in out.state.iter().zip(states).take(codec.ncols) {
            *dst.add(row) = state;
        }
    }
    Ok(())
}

unsafe fn step_peers(
    sp: &CSiftWinSpill,
    row: usize,
    codes: &[i16],
    vals: &[u64],
    nulls: &[bool],
    peers: &[*mut i64],
) -> Result<(), SiftError> {
    let mut need = [false; SIFT_AGG_MAX_COLS];
    let mut counts = [0i64; SIFT_AGG_MAX_COLS];
    let n = peers.len();
    for (needed, dst) in need.iter_mut().zip(peers) {
        *needed = !dst.is_null();
    }
    // SAFETY: Each ordering key has a comparator and a writable peer column when requested.
    unsafe {
        (*sp.codec).step_peer_changes(
            &need[..n],
            codes,
            vals,
            nulls,
            &mut counts[..n],
            |k, kind, a, b| {
                if matches!(kind as u8, KEY_TEXT | KEY_NUMERIC | KEY_DATUM) {
                    let fl = sp.keq.add(k * FMGR_INFO_SIZE).cast();
                    let coll = (*sp.spec.ord.add(k)).collid;
                    return Ok(c_try(|| FunctionCall2Coll(fl, coll, a, b))? & 0xff != 0);
                }
                let ra = pg_op(5, &[1, a])?;
                let rb = pg_op(5, &[1, b])?;
                Ok(ra[1] == rb[1]
                    && slice::from_raw_parts(u64_p::<u8>(ra[0]), ra[1] as usize)
                        == slice::from_raw_parts(u64_p::<u8>(rb[0]), rb[1] as usize))
            },
            || MemoryContextReset(sp.prev_cx),
            |k, kind, val| {
                let old = mcxt_switch(sp.prev_cx);
                let slot = (*sp.spec.ord.add(k)).slot as usize;
                let (byval, len) = if kind as u8 == KEY_DATUM {
                    (sp.typbyval[slot], i32::from(sp.typlen[slot]))
                } else {
                    (false, -1)
                };
                let res = c_try(|| datumCopy(val, byval, len));
                mcxt_switch(old);
                res
            },
        )?;
        for (&dst, count) in peers.iter().zip(counts) {
            if !dst.is_null() {
                *dst.add(row) = count;
            }
        }
    }
    Ok(())
}

unsafe fn next_payload(
    sp: *mut CSiftWinSpill,
    len_out: &mut usize,
) -> Result<*const u8, SiftError> {
    // SAFETY: reads next sorted row from `sp->ts` and returns pointer to serialized payload.
    unsafe {
        let keys = 2 * ((*sp).spec.n_ord as usize);
        let sl_out = (*sp).slot_out;
        let mut tsf = [0u64; 4];
        fast(17, p_u64(sl_out), p_u64(tsf.as_mut_ptr()), 0);
        let vals: *mut u64 = u64_p(tsf[0]);
        let nulls: *mut bool = u64_p(tsf[1]);
        if (*sp).raw_keys {
            let mut row = ptr::null();
            let mut len = 0u32;
            let ts = (*sp).ts;
            if !c_try(|| sift_bsort_next_raw(ts.cast(), &raw mut row, &raw mut len))? {
                return Ok(ptr::null());
            }
            let key_bytes = keys * size_of::<u64>();
            ptr::copy_nonoverlapping(row, vals.cast::<u8>(), key_bytes);
            ptr::write_bytes(nulls, 0, keys);
            *len_out = (len as usize) - key_bytes - VARHDR_BYTES;
            return Ok(row.add(key_bytes + VARHDR_BYTES));
        }
        let ts = (*sp).ts;
        if !c_try(|| sift_bsort_get_slot(ts.cast(), true, sl_out.cast()))? {
            return Ok(ptr::null());
        }
        let _ = pg_op(6, &[3, p_u64(sl_out)])?;
        let d = *vals.add(keys + 1);
        let r = pg_op(5, &[1, d])?;
        *len_out = r[1] as usize;
        Ok(u64_p(r[0]))
    }
}

pub unsafe fn sift_win_spill_read(
    sp: *mut CSiftWinSpill,
    m: u16,
    out: *mut CSiftWinSpillOut,
) -> u16 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let n = (*sp).spec.n_ord as usize;
            let peers = crate::common::opt_slice((*out).peer, n);
            let mut codes = [0i16; SIFT_AGG_MAX_COLS];
            let mut vals = [0u64; SIFT_AGG_MAX_COLS];
            let mut nulls = [false; SIFT_AGG_MAX_COLS];
            let mut i = 0u16;
            let mut plen = 0usize;
            let mut tsf = [0u64; 4];
            fast(17, p_u64((*sp).slot_out), p_u64(tsf.as_mut_ptr()), 0);
            let out_vals: *const u64 = u64_p(tsf[0]);
            let out_nulls: *const bool = u64_p(tsf[1]);
            while i < m {
                let payload = next_payload(sp, &mut plen)?;
                if payload.is_null() {
                    break;
                }
                for k in 0..n {
                    codes[k] = *out_vals.add(2 * k) as i16;
                    vals[k] = *out_vals.add(2 * k + 1);
                    nulls[k] = *out_nulls.add(2 * k + 1);
                }
                step_peers(
                    &*sp,
                    i as usize,
                    &codes[..n],
                    &vals[..n],
                    &nulls[..n],
                    peers,
                )?;
                decode_row(
                    &*(*sp).codec,
                    slice::from_raw_parts(payload, plen),
                    &*out,
                    i as usize,
                )?;
                i += 1;
            }
            Ok(i)
        })
    }
}

pub unsafe fn sift_win_spill_end(sp: *mut CSiftWinSpill) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| {
                ExecDropSingleTupleTableSlot((*sp).slot_in.cast());
                ExecDropSingleTupleTableSlot((*sp).slot_out.cast());
            })?;
            sift_bsort_end((*sp).ts.cast());
            c_try(|| {
                sift_rs_owned_drop((*sp).codec_own);
                MemoryContextDelete((*sp).cx);
            })
        });
    }
}
