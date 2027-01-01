use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::bridges::sift_rs_win_spill_cmp_fixed;
use crate::abi::host_shims::sift_agg_scaled_numeric;
use crate::abi::par::{PG_INT2_LT, PG_INT8_LT, PG_TC_EQ_OPR_FINFO, PG_TC_GT_OPR, PG_TC_LT_OPR};
use crate::abi::pg_leaves::{
    CreateTemplateTupleDesc, DirectFunctionCall1Coll, ExecDropSingleTupleTableSlot, FunctionCall2Coll,
    MakeSingleTupleTableSlot, TTSOpsMinimalTuple, TTSOpsVirtual, TupleDescInitEntry, c_try, check_interrupts,
    cstring_to_text_with_len, datum_copy_try, datumEstimateSpace, datumRestore, datumSerialize, getBaseType,
    int8_numeric, mcxt_alloc, mcxt_create_small, p_u64, palloc, palloc0, pg_type_len_byval, pwt_pg_entry, pwt_type,
    pwt_unpack, sift_alloc_grow, sift_pwt_bytes, sift_tupdesc_finalize, u64_p,
};
use crate::abi::vec::{CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use crate::consts::FMGR_INFO_SIZE;
use crate::consts::{INT2OID, INT8OID};
use crate::host::{
    sift_bsort_begin_raw, sift_bsort_begin_tuple, sift_bsort_end, sift_bsort_finish, sift_bsort_get_slot,
    sift_bsort_next_raw, sift_bsort_put_raw, sift_bsort_put_slot, sift_mem_allocset_create,
};
use crate::pg::externs::{MemoryContextReset, sift_rs_owned_drop};
use crate::win::partsort::{CSiftWinPsSpec, CSiftWinSpillOut, SIFT_CELL_STATE_VALUE, sift_win_ps_elem_size};
use crate::win::stream_abi::CWinI128;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::{BYTEAOID, VARHDRSZ};
use sift_agg_exec::win::regroup::{CELL_VALUE, VEC_STRVIEW};
use sift_agg_exec::win::spill_codec::{
    INLINE_STR_MAX, SpillKeyKind, WinSpillCodec, spill_key_kind, spill_value_op, spill_value_type,
};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::mcxt::pg_own_box;
const VARHDR_BYTES: usize = VARHDRSZ as usize;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftWinSpill {
    cx: *mut HostMemCtx,
    row_cx: *mut HostMemCtx,
    prev_cx: *mut HostMemCtx,
    spec: CSiftWinPsSpec,
    desc: *mut sift_abi::PgTupleDesc,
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
unsafe extern "C" fn compare_fixed_row_cb(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    arg: *mut c_void,
) -> c_int {
    unsafe {
        let codec = &*arg.cast::<WinSpillCodec>();
        sift_rs_win_spill_cmp_fixed(
            a,
            alen,
            ak0,
            b,
            blen,
            bk0,
            codec.ord.len() as i32,
            codec.ord_is_float.as_ptr(),
            codec.ord_desc.as_ptr(),
        )
    }
}
fn bytes_datum(bytes: &[u8]) -> Result<u64, SiftError> {
    // SAFETY: `bytes` is a valid readable slice of `bytes.len()` bytes.
    unsafe { c_try(|| sift_pwt_bytes(bytes.as_ptr(), bytes.len())) }
}
unsafe fn key_datum(t: u32, scale: i16, cell: &[u8]) -> Result<u64, SiftError> {
    unsafe {
        let p = cell.as_ptr();
        match t {
            SVEC_BOOL => Ok(u64::from(cell[0])),
            SVEC_I32 => Ok(i64::from(ptr::read_unaligned(p.cast::<i32>())) as u64),
            SVEC_NUM64 => {
                let v = ptr::read_unaligned(p.cast::<i64>());
                let w = CWinI128 { lo: v as u64, hi: if v < 0 { -1 } else { 0 } };
                c_try(|| sift_agg_scaled_numeric(w, i32::from(scale)))
            }
            SVEC_NUM128 => {
                let w = ptr::read_unaligned(p.cast::<CWinI128>());
                c_try(|| sift_agg_scaled_numeric(w, i32::from(scale)))
            }
            SVEC_STRVIEW => {
                let sv = ptr::read_unaligned(p.cast::<CSiftStrView>());
                c_try(|| cstring_to_text_with_len(sv.as_ptr().cast(), sv.len as i32) as usize as u64)
            }
            _ => Ok(ptr::read_unaligned(p.cast::<u64>())),
        }
    }
}
fn empty_key(kind: SpillKeyKind) -> Result<u64, SiftError> {
    unsafe {
        if kind == SpillKeyKind::Bytea {
            bytes_datum(&[])
        } else if kind == SpillKeyKind::Text {
            c_try(|| cstring_to_text_with_len(c"".as_ptr(), 0) as usize as u64)
        } else if kind == SpillKeyKind::Numeric {
            c_try(|| DirectFunctionCall1Coll(int8_numeric, 0, 0))
        } else {
            Ok(0)
        }
    }
}
pub unsafe fn sift_win_spill_begin(parent: McxtRef<'_>, spec: &CSiftWinPsSpec, bytes: u64) -> *mut CSiftWinSpill {
    unsafe {
        pwt_pg_entry(|| {
            let cx = c_try(|| sift_mem_allocset_create(parent.as_ptr(), c"sift window spill".as_ptr()))?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            let res = (|| -> Result<*mut CSiftWinSpill, SiftError> {
                let sp = &mut *palloc0(size_of::<CSiftWinSpill>())?.cast::<CSiftWinSpill>();
                let n_ord = spec.n_ord.max(0) as usize;
                let nkeys = 2 * n_ord + 1;
                let mut att = vec![0i16; nkeys];
                let mut op = vec![0u32; nkeys];
                let mut coll = vec![0u32; nkeys];
                let nf = vec![false; nkeys];
                let ncols = spec.ncols.max(0) as usize;
                let mut oslots = [0usize; SIFT_AGG_MAX_COLS];
                let mut odesc = [false; SIFT_AGG_MAX_COLS];
                let mut onf = [false; SIFT_AGG_MAX_COLS];
                sp.cx = cx.cast();
                sp.spec = *spec;
                sp.keq = palloc0(n_ord.max(1) * FMGR_INFO_SIZE)?.cast();
                sp.kgt = palloc0(n_ord.max(1) * size_of::<u32>())?.cast();
                sp.klt = palloc0(n_ord.max(1) * size_of::<u32>())?.cast();
                sp.ktype = palloc0(n_ord.max(1) * size_of::<u32>())?.cast();
                sp.row_cx = mcxt_create_small(cx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift window spill row")?;
                sp.prev_cx = mcxt_create_small(cx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift window spill peer")?;
                for c in 0..ncols {
                    sp.esz[c] = sift_win_ps_elem_size(spec.r#type[c]);
                    if spec.r#type[c] == SVEC_DATUM && spec.typid[c] != 0 {
                        let (tl, bv) = pg_type_len_byval(spec.typid[c])?;
                        sp.typlen[c] = tl;
                        sp.typbyval[c] = bv;
                    }
                }
                let (ktypes, klts, kgts) =
                    (opt_slice_mut(sp.ktype, n_ord), opt_slice_mut(sp.klt, n_ord), opt_slice_mut(sp.kgt, n_ord));
                let spec_ords = opt_slice(spec.ord, n_ord);
                for (k, ok) in spec_ords.iter().enumerate() {
                    let kind = spill_key_kind(spec.r#type[ok.slot as usize]);
                    let typid = if kind == SpillKeyKind::Datum {
                        c_try(|| getBaseType(ok.typid))?
                    } else {
                        spill_value_type(kind, 0)
                    };
                    oslots[k] = ok.slot as usize;
                    odesc[k] = ok.desc;
                    onf[k] = ok.nulls_first;
                    ktypes[k] = typid;
                    if matches!(kind, SpillKeyKind::Text | SpillKeyKind::Numeric | SpillKeyKind::Datum) {
                        let fdst = sp.keq.add(k * FMGR_INFO_SIZE);
                        let tc = pwt_type(
                            typid,
                            PG_TC_LT_OPR | PG_TC_GT_OPR | PG_TC_EQ_OPR_FINFO,
                            fdst.cast::<sift_pg_base::sys::pg::FmgrInfo>().as_mut(),
                            cx.cast::<sift_abi::HostMemCtx>().as_ref(),
                            true,
                        )?;
                        klts[k] = tc[2] as u32;
                        kgts[k] = tc[3] as u32;
                    }
                }
                let codec = WinSpillCodec::new(
                    &spec.r#type[..ncols],
                    &sp.esz[..ncols],
                    &sp.typbyval[..ncols],
                    &oslots[..n_ord],
                    &odesc[..n_ord],
                    &onf[..n_ord],
                    true,
                );
                sp.raw_keys = codec.raw_keys;
                let (codec, own) = pg_own_box(cx.cast(), codec)?;
                sp.codec = codec;
                sp.codec_own = own.cast();
                let td = c_try(|| CreateTemplateTupleDesc((2 * n_ord + 2) as i32))?;
                sp.desc = td.cast();
                for (k, ok) in spec_ords.iter().enumerate() {
                    let kind = (&*codec).ord[k].kind;
                    let vtype = spill_value_type(kind, ktypes[k]);
                    c_try(|| {
                        TupleDescInitEntry(td, (2 * k + 1) as i16, ptr::null(), INT2OID, -1, 0);
                        TupleDescInitEntry(td, (2 * k + 2) as i16, ptr::null(), vtype, -1, 0);
                    })?;
                    att[2 * k] = (2 * k + 1) as i16;
                    op[2 * k] = PG_INT2_LT;
                    coll[2 * k] = 0;
                    att[2 * k + 1] = (2 * k + 2) as i16;
                    op[2 * k + 1] = spill_value_op(kind, ok.desc, klts[k], kgts[k]);
                    coll[2 * k + 1] = ok.collid;
                }
                c_try(|| {
                    TupleDescInitEntry(td, (2 * n_ord + 1) as i16, ptr::null(), INT8OID, -1, 0);
                    TupleDescInitEntry(td, (2 * n_ord + 2) as i16, ptr::null(), BYTEAOID, -1, 0);
                    sift_tupdesc_finalize(&mut *td);
                })?;
                att[nkeys - 1] = (2 * n_ord + 1) as i16;
                op[nkeys - 1] = PG_INT8_LT;
                coll[nkeys - 1] = 0;
                let bound = if spec.keep > 0 { spec.keep as i64 } else { -1 };
                let raw_keys = sp.raw_keys;
                let ts = if raw_keys {
                    c_try(|| {
                        sift_bsort_begin_raw(
                            cx.cast(),
                            bytes,
                            bound,
                            false,
                            true,
                            Some(compare_fixed_row_cb),
                            codec.cast(),
                        )
                    })?
                    .cast()
                } else {
                    c_try(|| {
                        sift_bsort_begin_tuple(
                            cx.cast(),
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
                sp.ts = ts;
                sp.slot_in = c_try(|| MakeSingleTupleTableSlot(td, &raw const TTSOpsVirtual))?.cast();
                let out_ops = if raw_keys { &raw const TTSOpsVirtual } else { &raw const TTSOpsMinimalTuple };
                sp.slot_out = c_try(|| MakeSingleTupleTableSlot(td, out_ops))?.cast();
                Ok(ptr::from_mut(sp))
            })();
            drop(_old_mcxt);
            res
        })
    }
}
unsafe fn encode_row<'a>(
    codec: &'a mut WinSpillCodec,
    typlen: &[i16],
    tag: u64,
    st_s: &[u8],
    raw_cells: &[&[u8]],
) -> Result<&'a [u8], SiftError> {
    unsafe {
        let nc = codec.ncols;
        let mut long_strs = [&[][..]; 64];
        for c in 0..nc {
            if st_s[c] != CELL_VALUE {
                continue;
            }
            if codec.types[c] == VEC_STRVIEW {
                let sv = ptr::read_unaligned(raw_cells[c].as_ptr().cast::<CSiftStrView>());
                if (sv.len as usize) > INLINE_STR_MAX {
                    long_strs[c] = opt_slice(sv.as_ptr(), sv.len as usize);
                }
            }
        }
        codec.encode_payload(tag, st_s, &raw_cells[..nc], &long_strs[..nc], |col, d, dst| {
            let tl = i32::from(typlen[col]);
            let est = c_try(|| datumEstimateSpace(d, false, false, tl))?;
            let buf = palloc(est)?.cast::<c_char>();
            let mut end = buf;
            c_try(|| datumSerialize(d, false, false, tl, &raw mut end))?;
            dst.extend_from_slice(crate::guard::opt_slice(buf.cast(), end.offset_from(buf).max(0) as usize));
            Ok(())
        })
    }
}
pub unsafe fn sift_win_spill_put(
    sp: &mut CSiftWinSpill,
    tag: u64,
    states: &[u8],
    cells: &[&[u8]],
) -> Result<(), SiftError> {
    unsafe {
        let n = sp.spec.n_ord.max(0) as usize;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sp.row_cx);
        let res = (|| -> Result<(), SiftError> {
            check_interrupts()?;
            let slot = &*sp.slot_in.cast::<sift_abi::HostSlot>();
            slot.clear()?;
            let (vals, nulls) = crate::abi::pg_leaves::row_cells(slot);
            for null in &nulls[..2 * n + 2] {
                null.set(false);
            }
            for (k, key) in (&*sp.codec).ord.iter().enumerate() {
                let sl = key.slot;
                let st = states[sl];
                vals[2 * k].set(i64::from(sift_agg_exec::win::frame_math::spill_state_code(
                    key.desc,
                    key.nulls_first,
                    st,
                )) as usize);
                if st == SIFT_CELL_STATE_VALUE {
                    vals[2 * k + 1].set((key_datum(sp.spec.r#type[sl], sp.spec.scale[sl], cells[sl])?) as usize);
                } else if key.kind == SpillKeyKind::Datum {
                    vals[2 * k + 1].set(0);
                    nulls[2 * k + 1].set(true);
                } else {
                    vals[2 * k + 1].set(empty_key(key.kind)? as usize);
                }
            }
            let seq = sp.seq;
            sp.seq += 1;
            vals[2 * n].set(seq as usize);
            let payload = encode_row(&mut *sp.codec, &sp.typlen, tag, states, cells)?;
            let (pl_ptr, pl_len) = (payload.as_ptr(), payload.len());
            if sp.raw_keys {
                let key_bytes = 2 * n * size_of::<u64>();
                let len = key_bytes + VARHDR_BYTES + pl_len;
                let grow = c_try(|| sift_alloc_grow(0, len, c"a row of a window that spills".as_ptr()))?;
                let row = palloc(grow)?.cast::<u8>();
                copy_opt(vals.as_ptr().cast::<u8>(), row, key_bytes);
                let hdr = ((VARHDR_BYTES + pl_len) as u32) << 2;
                copy_opt((&raw const hdr).cast::<u8>(), row.add(key_bytes), VARHDR_BYTES);
                if pl_len > 0 {
                    copy_opt(pl_ptr, row.add(key_bytes + VARHDR_BYTES), pl_len);
                }
                c_try(|| sift_bsort_put_raw(sp.ts.cast(), seq as u64, row.cast(), len as u32))?;
            } else {
                let _ = c_try(|| sift_alloc_grow(0, VARHDR_BYTES + pl_len, c"a row of a window that spills".as_ptr()))?;
                vals[2 * n + 1].set(bytes_datum(&payload)? as usize);
                c_try(|| sift_pg_sys::pg::ExecStoreVirtualTuple(slot.as_ptr().cast()))?;
                c_try(|| sift_bsort_put_slot(sp.ts.cast(), sp.slot_in.cast()))?;
            }
            Ok(())
        })();
        drop(_old_mcxt);
        let reset = c_try(|| MemoryContextReset(sp.row_cx));
        res.and(reset)
    }
}
pub unsafe fn sift_win_spill_sort(sp: &mut CSiftWinSpill) {
    unsafe { pwt_pg_entry(|| c_try(|| sift_bsort_finish(sp.ts.cast()))) };
}
struct SpillRowOut<'a> {
    cx: *mut HostMemCtx,
    tag: &'a mut u64,
    cells: Vec<&'a mut [u8]>,
    states: Vec<&'a mut u8>,
}
impl<'a> SpillRowOut<'a> {
    unsafe fn from_raw(out: &'a CSiftWinSpillOut, esz: &[usize], ncols: usize, row: usize) -> Self {
        unsafe {
            Self {
                cx: out.cx,
                tag: &mut *out.tag.add(row),
                cells: out.col.iter().zip(esz).take(ncols).map(|(c, &sz)| opt_slice_mut(c.add(row * sz), sz)).collect(),
                states: out.state.iter().take(ncols).map(|&st| &mut *st.add(row)).collect(),
            }
        }
    }
    fn decode(&mut self, codec: &WinSpillCodec, payload: &[u8]) -> Result<(), SiftError> {
        let (mut states, cx) = ([0u8; SIFT_AGG_MAX_COLS], self.cx);
        *self.tag = codec.decode_payload(
            payload,
            &mut states[..codec.ncols],
            &mut self.cells,
            |_, rem| unsafe {
                let (mut isnull, start) = (false, rem.as_ptr().cast::<c_char>());
                let mut at = start.cast_mut();
                let _old = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let datum = c_try(|| datumRestore(&raw mut at, &raw mut isnull));
                drop(_old);
                Ok((datum?, at.offset_from(start) as usize))
            },
            |_, bytes| -> Result<u64, SiftError> {
                unsafe {
                    let dst = mcxt_alloc(&*cx, bytes.len())?.cast::<u8>();
                    copy_opt(bytes.as_ptr(), dst, bytes.len());
                    Ok(p_u64(dst))
                }
            },
        )?;
        for (dst, st) in self.states.iter_mut().zip(states) {
            **dst = st;
        }
        Ok(())
    }
}
unsafe fn step_peers(
    sp: &CSiftWinSpill,
    row: usize,
    codes: &[i16],
    vals: &[u64],
    nulls: &[bool],
    peers: &mut [Option<&mut [MaybeUninit<i64>]>],
) -> Result<(), SiftError> {
    let mut need = [false; SIFT_AGG_MAX_COLS];
    let mut counts = [0i64; SIFT_AGG_MAX_COLS];
    let n = peers.len();
    for (needed, dst) in need.iter_mut().zip(peers.iter()) {
        *needed = dst.is_some();
    }
    unsafe {
        (*sp.codec).step_peer_changes(
            &need[..n],
            codes,
            vals,
            nulls,
            &mut counts[..n],
            |k, kind, a, b| {
                if matches!(kind, SpillKeyKind::Text | SpillKeyKind::Numeric | SpillKeyKind::Datum) {
                    let fl = sp.keq.add(k * FMGR_INFO_SIZE).cast();
                    let coll = (*sp.spec.ord.add(k)).collid;
                    return Ok(c_try(|| FunctionCall2Coll(fl, coll, a, b))? & 0xff != 0);
                }
                let ra = pwt_unpack(a)?;
                let rb = pwt_unpack(b)?;
                Ok(ra[1] == rb[1]
                    && crate::guard::opt_slice(u64_p::<u8>(ra[0]), ra[1] as usize)
                        == crate::guard::opt_slice(u64_p::<u8>(rb[0]), rb[1] as usize))
            },
            || MemoryContextReset(sp.prev_cx),
            |k, kind, val| {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sp.prev_cx);
                let slot = (*sp.spec.ord.add(k)).slot as usize;
                let (byval, len) = if kind == SpillKeyKind::Datum {
                    (sp.typbyval[slot], i32::from(sp.typlen[slot]))
                } else {
                    (false, -1)
                };
                let res = datum_copy_try(val, byval, len);
                drop(_old_mcxt);
                res
            },
        )?;
        for (dst, count) in peers.iter_mut().zip(counts) {
            if let Some(dst) = dst {
                dst[row].write(count);
            }
        }
    }
    Ok(())
}
struct WindowSpillRow<'a> {
    spill: &'a CSiftWinSpill,
    keys: &'a [u64],
    nulls: &'a [bool],
    payload: &'a [u8],
}
unsafe fn next_row(sp: &mut CSiftWinSpill) -> Result<Option<WindowSpillRow<'_>>, SiftError> {
    unsafe {
        let keys = 2 * sp.spec.n_ord as usize;
        let slot = &*sp.slot_out.cast::<sift_abi::HostSlot>();
        let (values, flags) = crate::abi::pg_leaves::row_cells(slot);
        let vals = values.as_ptr().cast_mut().cast::<u64>();
        let nulls = flags.as_ptr().cast_mut().cast::<bool>();
        let payload = if sp.raw_keys {
            let (mut row, mut len) = (ptr::null(), 0u32);
            if !c_try(|| sift_bsort_next_raw(sp.ts.cast(), &raw mut row, &raw mut len))? {
                return Ok(None);
            }
            let key_bytes = keys * size_of::<u64>();
            let bytes = opt_slice(row, len as usize);
            copy_opt(bytes.as_ptr(), vals.cast::<u8>(), key_bytes);
            opt_slice_mut(nulls, keys).fill(false);
            &bytes[key_bytes + VARHDR_BYTES..]
        } else {
            if !c_try(|| sift_bsort_get_slot(sp.ts.cast(), true, sp.slot_out.cast()))? {
                return Ok(None);
            }
            c_try(|| sift_pg_base::pg::exec::slot_getsomeattrs(sp.slot_out.cast(), slot.column_count() as i32))?;
            let r = pwt_unpack(*vals.add(keys + 1))?;
            opt_slice(u64_p(r[0]), r[1] as usize)
        };
        Ok(Some(WindowSpillRow { spill: sp, keys: opt_slice(vals, keys), nulls: opt_slice(nulls, keys), payload }))
    }
}
pub unsafe fn sift_win_spill_read(sp: &mut CSiftWinSpill, m: u16, out: &CSiftWinSpillOut) -> u16 {
    unsafe {
        pwt_pg_entry(|| {
            let n = sp.spec.n_ord.max(0) as usize;
            let mut peers: [Option<&mut [MaybeUninit<i64>]>; SIFT_AGG_MAX_COLS] = [const { None }; SIFT_AGG_MAX_COLS];
            let outputs = opt_slice(out.peer, n);
            let peers = &mut peers[..outputs.len()];
            for (slot, &dst) in peers.iter_mut().zip(outputs) {
                *slot = (!dst.is_null()).then(|| opt_slice_mut(dst.cast(), usize::from(m)));
            }
            let mut codes = [0i16; SIFT_AGG_MAX_COLS];
            let mut vals = [0u64; SIFT_AGG_MAX_COLS];
            let mut nulls = [false; SIFT_AGG_MAX_COLS];
            for idx in 0..m {
                let Some(row) = next_row(sp)? else { return Ok(idx) };
                for k in 0..n {
                    codes[k] = row.keys[2 * k] as i16;
                    vals[k] = row.keys[2 * k + 1];
                    nulls[k] = row.nulls[2 * k + 1];
                }
                step_peers(row.spill, idx as usize, &codes[..n], &vals[..n], &nulls[..n], peers)?;
                let codec = &*row.spill.codec;
                SpillRowOut::from_raw(out, &codec.esz, codec.ncols, idx as usize).decode(codec, row.payload)?;
            }
            Ok(m)
        })
    }
}
pub unsafe fn sift_win_spill_end(sp: *mut CSiftWinSpill) {
    unsafe {
        pwt_pg_entry(|| {
            let sp = &*sp;
            c_try(|| {
                ExecDropSingleTupleTableSlot(sp.slot_in.cast());
                ExecDropSingleTupleTableSlot(sp.slot_out.cast());
            })?;
            sift_bsort_end(sp.ts.cast());
            c_try(|| {
                sift_rs_owned_drop(sp.codec_own.cast());
                MemoryContextDelete(sp.cx);
            })
        });
    }
}
