#![cfg(feature = "host-pg")]
use crate::hooks::cschema_serialize_vec;
use crate::ile::util;
use crate::plan::abi::rewrite::{CAggPlan, CSiftScopeLayout, CSiftScopeLayoutDim};
use crate::plan::abi::scope::CSiftScopeLayoutRollup;
use crate::plan::bridge::rewrite::{p2u, u2p};
use crate::plan::host::rewrite as nodes;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
fn push_cstr(s: &mut Vec<u8>, bytes: Option<&[u8]>) {
    let Some(bytes) = bytes else {
        s.extend_from_slice(&(-1i32).to_le_bytes());
        return;
    };
    s.extend_from_slice(&(bytes.len() as i32).to_le_bytes());
    s.extend_from_slice(bytes);
}
pub fn build_source_sig_rs(p: &CAggPlan, rel_ref: PgRef<'_, sys::RelationData>) -> Result<Vec<u8>, SiftError> {
    let rel = rel_ref.as_ptr().cast::<PgNode>();
    unsafe {
        if p.sch.leaves.is_null() {
            return Ok(Vec::new());
        }
        let sch_info = nodes::schema(PgRef::from_raw((p.sch.leaves as *mut PgNode).cast()));
        let ncols = sch_info[0] as usize;
        let connected = sch_info[1] != 0;
        let d0 = nodes::table(rel_ref);
        let natts = d0[0] as i32;
        let has_gen = d0[1] != 0;
        if connected || (p.is_table && has_gen) {
            return Ok(Vec::new());
        }
        let inputs = p.inputs();
        let store = inputs.store.as_ptr().cast::<PgNode>();
        let sc = inputs.store.map_or(core::ptr::null_mut(), |ops| {
            crate::pg::node_ptr(
                nodes::store_ops(crate::plan::host::invoke::live!(
                    ops.as_ptr().cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()
                ))[3],
            )
        });
        let mut s = Vec::with_capacity(512);
        s.extend_from_slice(&p2u(store).to_le_bytes());
        s.push(u8::from(p.is_table));
        s.extend_from_slice(&natts.to_le_bytes());
        if let Some(ix) = inputs.source_index {
            let h0 = util::list_hash_impl(ix.indexprs())?;
            let h1 = util::list_hash_impl(ix.indpred())?;
            for v in [ix.ncolumns(), ix.nkeycolumns(), i32::from(ix.pred_ok())] {
                s.extend_from_slice(&v.to_le_bytes());
            }
            for key in ix.key_columns().iter() {
                s.extend_from_slice(&key.to_le_bytes());
            }
            for keys in [ix.key_opfamilies(), ix.key_input_types(), ix.key_collations()] {
                for key in keys.iter() {
                    s.extend_from_slice(&key.to_le_bytes());
                }
            }
            s.extend_from_slice(&h0.to_le_bytes());
            s.extend_from_slice(&h1.to_le_bytes());
        } else {
            let attrs = p.table_attributes();
            s.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
            for att in attrs {
                s.extend_from_slice(&att.to_le_bytes());
            }
            if !p.sch.att_opfamily.is_null() && p.sch.natts > 0 {
                let bytes = opt_slice(p.sch.att_opfamily.cast::<u8>(), (p.sch.natts as usize + 1) * 4);
                s.extend_from_slice(&bytes[4..]);
            }
        }
        for i in 0..natts {
            let a = nodes::attribute(rel_ref, (i + 1) as u64);
            s.extend_from_slice(&a.to_le_bytes());
        }
        s.extend_from_slice(&cschema_serialize_vec(Some(&*p.sch.leaves.cast())));
        let sc_read = !sc.is_null() && crate::plan::host::pg::scope_readable(sc, rel)?;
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
            let n = p.column_count();
            s.extend_from_slice(&n.to_le_bytes());
            if n > 0 && !p.leaves.first.is_null() && !p.leaves.nleaves.is_null() && !p.leaves.json.is_null() {
                let nu = n as usize + 1;
                s.extend_from_slice(&opt_slice(p.leaves.first.cast::<u8>(), nu * 4)[4..]);
                s.extend_from_slice(&opt_slice(p.leaves.nleaves.cast::<u8>(), nu * 4)[4..]);
                s.extend_from_slice(&opt_slice(p.leaves.json.cast::<u8>(), nu)[1..]);
            }
        }
        if ncols > 0 && sch_info[2] != 0 {
            let cols = crate::guard::opt_slice(u2p::<sift_types::SiftColDef>(sch_info[2]), ncols);
            for c in cols {
                push_cstr(&mut s, c.has_name().then(|| c.name_bytes()));
            }
        }
        if sc_read {
            let ns = crate::plan::host::pg::scope_count(sc, rel)?;
            s.extend_from_slice(&ns.to_le_bytes());
            for ord in 0..ns {
                let mut l: CSiftScopeLayout = FromZeros::new_zeroed();
                let hl = crate::plan::host::pg::scope_layout(sc, rel, ord as i32, (&raw mut l).cast())? as u8;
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
                    push_cstr(&mut s, Some(sift_pg_base::cstr::cstr_bytes(l.meas_key[m].as_ptr())));
                }
                s.extend_from_slice(&l.ndims.to_le_bytes());
                let dim_hdr = core::mem::offset_of!(CSiftScopeLayoutDim, flags);
                for k in 0..l.ndims as usize {
                    s.extend_from_slice(opt_slice((&raw const l.dims[k]).cast(), dim_hdr));
                    for f in 0..l.dims[k].nflags as usize {
                        push_cstr(&mut s, Some(sift_pg_base::cstr::cstr_bytes(l.dims[k].flags[f].as_ptr())));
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
