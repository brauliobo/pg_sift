//! Rust implementation of partitioned aggregate planning (`part`), replacing
//! `src/host_pg/agg_plan_pl_part.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::client::fd_get;
use crate::plan::host::fields::{FD_SIFTSCOPEOPS_NSCOPES, FD_SIFTSCOPEOPS_READABLE};
use crate::plan::host::invoke;
use core::ffi::{CStr, c_char, c_void};
use core::mem::MaybeUninit;

use sift_host::SiftError;

use crate::hooks::cschema_serialize_vec;

use crate::plan::abi::rewrite::{CAggPlan, CSiftScopeLayout, CSiftScopeLayoutDim};
use crate::plan::abi::scope::CSiftScopeLayoutRollup;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::host::rewrite::node_get;

fn push_bytes(s: &mut Vec<u8>, ptr: *const u8, len: usize) {
    if len == 0 || ptr.is_null() {
        return;
    }
    // SAFETY: caller ensures `ptr` points to `len` readable bytes.
    s.extend_from_slice(unsafe { core::slice::from_raw_parts(ptr, len) });
}

fn push_cstr(s: &mut Vec<u8>, p: *const c_char) {
    if p.is_null() {
        s.extend_from_slice(&(-1i32).to_le_bytes());
        return;
    }
    // SAFETY: valid C string.
    let bytes = unsafe { CStr::from_ptr(p) }.to_bytes();
    s.extend_from_slice(&(bytes.len() as i32).to_le_bytes());
    s.extend_from_slice(bytes);
}

pub fn build_source_sig_rs(p: &CAggPlan, rel: u64) -> Result<Vec<u8>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if p.sch.leaves.is_null() {
            return Ok(Vec::new());
        }
        let sch_info = node_get(54, p2u(p.sch.leaves), 2);
        let ncols = sch_info[0] as usize;
        let connected = sch_info[1] != 0;
        let d0 = node_get(53, rel, 0);
        let natts = d0[0] as i32;
        let has_gen = d0[1] != 0;
        if connected || (p.is_table && has_gen) {
            return Ok(Vec::new());
        }
        let sc = if !p.ops.is_null() {
            node_get(54, p2u(p.ops), 0)[3]
        } else {
            0
        };
        let mut s = Vec::with_capacity(512);
        s.extend_from_slice(&p2u(p.ops).to_le_bytes());
        s.push(u8::from(p.is_table));
        s.extend_from_slice(&natts.to_le_bytes());
        if !p.index.is_null() {
            let ix = p2u(p.index);
            let i0 = node_get(50, ix, 0);
            let i1 = node_get(50, ix, 1);
            let ncolumns = (i0[1] & 0xFFFF) as i32;
            let nkeycolumns = ((i0[1] >> 16) & 0xFFFF) as i32;
            let pred_ok = ((i0[1] >> 32) & 1) as i32;
            let h0 = crate::ile::util::list_hash_impl(i0[2] as *mut _)?;
            let h1 = crate::ile::util::list_hash_impl(i0[3] as *mut _)?;
            for v in [ncolumns, nkeycolumns, pred_ok] {
                s.extend_from_slice(&v.to_le_bytes());
            }
            push_bytes(&mut s, u2p(i1[0]), ncolumns as usize * 4);
            push_bytes(&mut s, u2p(i1[1]), nkeycolumns as usize * 4);
            push_bytes(&mut s, u2p(i1[2]), nkeycolumns as usize * 4);
            push_bytes(&mut s, u2p(i1[3]), nkeycolumns as usize * 4);
            s.extend_from_slice(&h0.to_le_bytes());
            s.extend_from_slice(&h1.to_le_bytes());
        } else {
            let nm: u16 = if !p.tab_att.is_null() {
                p.sch.natts as u16
            } else {
                0
            };
            s.extend_from_slice(&nm.to_le_bytes());
            if nm != 0 {
                push_bytes(&mut s, p.tab_att.cast(), usize::from(nm) * 2);
            }
            if !p.sch.att_opfamily.is_null() && p.sch.natts > 0 {
                push_bytes(
                    &mut s,
                    p.sch.att_opfamily.add(1).cast(),
                    p.sch.natts as usize * 4,
                );
            }
        }
        for i in 0..natts {
            let a = node_get(53, rel, (i + 1) as u64)[0];
            s.extend_from_slice(&a.to_le_bytes());
        }
        s.extend_from_slice(&cschema_serialize_vec(p.sch.leaves.cast()));
        let sc_read = sc != 0 && {
            let rfn = node_get(54, p2u(p.ops), 0)[3];
            let readable_fn: *mut c_void = u2p(fd_get(u2p(rfn), FD_SIFTSCOPEOPS_READABLE));
            !readable_fn.is_null() && invoke::bool_ptr(readable_fn, rel)? != 0
        };
        let fl = [
            u8::from(p.sch.has_jsonb),
            u8::from(!p.sch.att_first.is_null()),
            u8::from(!p.sch.att_nleaves.is_null()),
            u8::from(!p.sch.leaf_kinds.is_null()),
            u8::from(!p.sch.leaf_hints.is_null()),
            u8::from(!p.leaves.schema.is_null()),
            u8::from(sc != 0),
            u8::from(sc_read),
        ];
        s.extend_from_slice(&p.sch.natts.to_le_bytes());
        s.extend_from_slice(&fl);
        for (flag, ptr) in [(fl[1], p.sch.att_first), (fl[2], p.sch.att_nleaves)] {
            if flag != 0 && p.sch.natts > 0 {
                push_bytes(&mut s, ptr.cast(), (p.sch.natts as usize + 1) * 4);
            }
        }
        if fl[3] != 0 {
            push_bytes(&mut s, p.sch.leaf_kinds.cast(), ncols * 4);
        }
        if fl[4] != 0 {
            push_bytes(&mut s, p.sch.leaf_hints, ncols);
        }
        if fl[5] != 0 {
            let n = if !p.colrel.is_null() {
                node_get(54, p2u(p.colrel), 3)[1] as i32
            } else {
                p.sch.natts
            };
            s.extend_from_slice(&n.to_le_bytes());
            if n > 0
                && !p.leaves.first.is_null()
                && !p.leaves.nleaves.is_null()
                && !p.leaves.json.is_null()
            {
                push_bytes(&mut s, p.leaves.first.add(1).cast(), n as usize * 4);
                push_bytes(&mut s, p.leaves.nleaves.add(1).cast(), n as usize * 4);
                push_bytes(&mut s, p.leaves.json.add(1).cast(), n as usize);
            }
        }
        if ncols > 0 && sch_info[2] != 0 {
            let cols = core::slice::from_raw_parts(
                u2p::<sift_pg_base::abi::sift_types::SiftColDef>(sch_info[2]),
                ncols,
            );
            for c in cols {
                push_cstr(&mut s, c.name);
            }
        }
        if sc_read {
            let nscopes_fn = u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_NSCOPES));
            let ns = invoke::int_ptr(nscopes_fn, rel)? as i64 as i32;
            s.extend_from_slice(&ns.to_le_bytes());
            for ord in 0..ns {
                let mut l: CSiftScopeLayout = MaybeUninit::zeroed().assume_init();
                let hl = invoke::scope_layout(sc, rel, ord as u64, p2u(&raw mut l))? as u8;
                s.push(hl);
                if hl == 0 {
                    continue;
                }
                let base = (&raw const l).cast::<u8>();
                let mcol = (&raw const l.member_col).cast::<u8>();
                let mkey = (&raw const l.meas_key).cast::<u8>();
                let hdr_len = mkey.offset_from(mcol) as usize;
                push_bytes(&mut s, mcol, hdr_len);
                for m in 0..l.nmeas as usize {
                    push_cstr(&mut s, l.meas_key[m].as_ptr());
                }
                s.extend_from_slice(&l.ndims.to_le_bytes());
                let dim_hdr = core::mem::offset_of!(CSiftScopeLayoutDim, flags);
                for k in 0..l.ndims as usize {
                    push_bytes(&mut s, (&raw const l.dims[k]).cast(), dim_hdr);
                    for f in 0..l.dims[k].nflags as usize {
                        push_cstr(&mut s, l.dims[k].flags[f].as_ptr());
                    }
                }
                s.extend_from_slice(&l.nrollups.to_le_bytes());
                for r in 0..l.nrollups as usize {
                    let sz = core::mem::size_of_val(&l.rollups[r].nd) + l.rollups[r].nd as usize;
                    let _ = core::mem::size_of::<CSiftScopeLayoutRollup>();
                    push_bytes(&mut s, (&raw const l.rollups[r]).cast(), sz);
                }
                let _ = base;
            }
        }
        if d0[2] != 0 && d0[3] > 0 {
            push_bytes(&mut s, u2p(d0[2]), d0[3] as usize);
        }
        Ok(s)
    }
}
