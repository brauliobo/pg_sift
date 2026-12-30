#![cfg(feature = "host-pg")]
use crate::hooks::cschema_serialize_vec;
use crate::ile::util;
use crate::plan::abi::rewrite::{CAggPlan, CSiftScopeLayout, CSiftScopeLayoutDim};
use crate::plan::abi::scope::CSiftScopeLayoutRollup;
use crate::plan::bridge::rewrite::{p2u, u2p};
use crate::plan::host::client::field_pointer;
use crate::plan::host::fields::{FD_SIFTSCOPEOPS_NSCOPES, FD_SIFTSCOPEOPS_READABLE};
use crate::plan::host::{invoke, rewrite as nodes};
use core::ffi::c_char;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
fn push_cstr(s: &mut Vec<u8>, p: *const c_char) {
    if p.is_null() {
        s.extend_from_slice(&(-1i32).to_le_bytes());
        return;
    }
    let bytes = unsafe { sift_pg_base::cstr::cstr_bytes(p) };
    s.extend_from_slice(&(bytes.len() as i32).to_le_bytes());
    s.extend_from_slice(bytes);
}
pub fn build_source_sig_rs(p: &CAggPlan, rel: *mut sift_abi::PgNode) -> Result<Vec<u8>, SiftError> {
    unsafe {
        if p.sch.leaves.is_null() {
            return Ok(Vec::new());
        }
        let sch_info = nodes::schema(p.sch.leaves.cast_mut().cast());
        let ncols = sch_info[0] as usize;
        let connected = sch_info[1] != 0;
        let d0 = nodes::table(rel);
        let natts = d0[0] as i32;
        let has_gen = d0[1] != 0;
        if connected || (p.is_table && has_gen) {
            return Ok(Vec::new());
        }
        let sc = if !p.ops.is_null() {
            nodes::store_ops(p.ops.cast())[3] as usize as *mut sift_abi::PgNode
        } else {
            core::ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        let mut s = Vec::with_capacity(512);
        s.extend_from_slice(&p2u(p.ops).to_le_bytes());
        s.push(u8::from(p.is_table));
        s.extend_from_slice(&natts.to_le_bytes());
        if !p.index.is_null() {
            let ix = p.index.cast::<sift_abi::HostIndexOptInfo>();
            let i0 = nodes::index(ix.cast_const());
            let i1 = nodes::index_columns(ix.cast_const());
            let ncolumns = (i0[1] & 0xFFFF) as i32;
            let nkeycolumns = ((i0[1] >> 16) & 0xFFFF) as i32;
            let pred_ok = ((i0[1] >> 32) & 1) as i32;
            let h0 = util::list_hash_impl(i0[2] as *mut _)?;
            let h1 = util::list_hash_impl(i0[3] as *mut _)?;
            for v in [ncolumns, nkeycolumns, pred_ok] {
                s.extend_from_slice(&v.to_le_bytes());
            }
            s.extend_from_slice(opt_slice(u2p(i1[0]), ncolumns.max(0) as usize * 4));
            s.extend_from_slice(opt_slice(u2p(i1[1]), nkeycolumns.max(0) as usize * 4));
            s.extend_from_slice(opt_slice(u2p(i1[2]), nkeycolumns.max(0) as usize * 4));
            s.extend_from_slice(opt_slice(u2p(i1[3]), nkeycolumns.max(0) as usize * 4));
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
                s.extend_from_slice(opt_slice(p.tab_att.cast(), usize::from(nm) * 2));
            }
            if !p.sch.att_opfamily.is_null() && p.sch.natts > 0 {
                s.extend_from_slice(opt_slice(
                    p.sch.att_opfamily.add(1).cast(),
                    p.sch.natts.max(0) as usize * 4,
                ));
            }
        }
        for i in 0..natts {
            let a = nodes::attribute(rel, (i + 1) as u64);
            s.extend_from_slice(&a.to_le_bytes());
        }
        s.extend_from_slice(&cschema_serialize_vec(p.sch.leaves.cast()));
        let sc_read = !sc.is_null() && {
            let rfn = nodes::store_ops(p.ops.cast())[3] as usize as *mut sift_abi::PgNode;
            let readable_fn: *mut sift_abi::PgNode = field_pointer(rfn, FD_SIFTSCOPEOPS_READABLE);
            !readable_fn.is_null() && invoke::bool_ptr(readable_fn, rel)? != 0
        };
        let fl = [
            u8::from(p.sch.has_jsonb),
            u8::from(!p.sch.att_first.is_null()),
            u8::from(!p.sch.att_nleaves.is_null()),
            u8::from(!p.sch.leaf_kinds.is_null()),
            u8::from(!p.sch.leaf_hints.is_null()),
            u8::from(!p.leaves.schema.is_null()),
            u8::from(!sc.is_null()),
            u8::from(sc_read),
        ];
        s.extend_from_slice(&p.sch.natts.to_le_bytes());
        s.extend_from_slice(&fl);
        for (flag, ptr) in [(fl[1], p.sch.att_first), (fl[2], p.sch.att_nleaves)] {
            if flag != 0 && p.sch.natts > 0 {
                s.extend_from_slice(opt_slice(ptr.cast(), (p.sch.natts.max(0) as usize + 1) * 4));
            }
        }
        if fl[3] != 0 {
            s.extend_from_slice(opt_slice(p.sch.leaf_kinds.cast(), ncols * 4));
        }
        if fl[4] != 0 {
            s.extend_from_slice(opt_slice(p.sch.leaf_hints, ncols));
        }
        if fl[5] != 0 {
            let n = if !p.colrel.is_null() {
                nodes::column_relation(p.colrel.cast_mut().cast())[1] as i32
            } else {
                p.sch.natts
            };
            s.extend_from_slice(&n.to_le_bytes());
            if n > 0
                && !p.leaves.first.is_null()
                && !p.leaves.nleaves.is_null()
                && !p.leaves.json.is_null()
            {
                s.extend_from_slice(opt_slice(
                    p.leaves.first.add(1).cast(),
                    n.max(0) as usize * 4,
                ));
                s.extend_from_slice(opt_slice(
                    p.leaves.nleaves.add(1).cast(),
                    n.max(0) as usize * 4,
                ));
                s.extend_from_slice(opt_slice(p.leaves.json.add(1).cast(), n.max(0) as usize));
            }
        }
        if ncols > 0 && sch_info[2] != 0 {
            let cols = crate::guard::opt_slice(u2p::<sift_types::SiftColDef>(sch_info[2]), ncols);
            for c in cols {
                push_cstr(&mut s, c.name);
            }
        }
        if sc_read {
            let nscopes_fn = field_pointer(sc, FD_SIFTSCOPEOPS_NSCOPES);
            let ns = invoke::int_ptr(nscopes_fn, rel)? as i64 as i32;
            s.extend_from_slice(&ns.to_le_bytes());
            for ord in 0..ns {
                let mut l: CSiftScopeLayout = FromZeros::new_zeroed();
                let hl = invoke::scope_layout(sc, rel, ord as u64, (&raw mut l).cast())? as u8;
                s.push(hl);
                if hl == 0 {
                    continue;
                }
                let base = (&raw const l).cast::<u8>();
                let mcol = (&raw const l.member_col).cast::<u8>();
                let mkey = (&raw const l.meas_key).cast::<u8>();
                let hdr_len = mkey.offset_from(mcol) as usize;
                s.extend_from_slice(opt_slice(mcol, hdr_len));
                for m in 0..l.nmeas as usize {
                    push_cstr(&mut s, l.meas_key[m].as_ptr());
                }
                s.extend_from_slice(&l.ndims.to_le_bytes());
                let dim_hdr = core::mem::offset_of!(CSiftScopeLayoutDim, flags);
                for k in 0..l.ndims as usize {
                    s.extend_from_slice(opt_slice((&raw const l.dims[k]).cast(), dim_hdr));
                    for f in 0..l.dims[k].nflags as usize {
                        push_cstr(&mut s, l.dims[k].flags[f].as_ptr());
                    }
                }
                s.extend_from_slice(&l.nrollups.to_le_bytes());
                for r in 0..l.nrollups as usize {
                    let sz = core::mem::size_of_val(&l.rollups[r].nd) + l.rollups[r].nd as usize;
                    let _ = core::mem::size_of::<CSiftScopeLayoutRollup>();
                    s.extend_from_slice(opt_slice((&raw const l.rollups[r]).cast(), sz));
                }
                let _ = base;
            }
        }
        if d0[2] != 0 && d0[3] > 0 {
            s.extend_from_slice(opt_slice(u2p(d0[2]), d0[3] as usize));
        }
        Ok(s)
    }
}
