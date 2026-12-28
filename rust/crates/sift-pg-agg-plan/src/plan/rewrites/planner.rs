use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::bridge::support::host_alloc_in;
use crate::plan::expr::numeric::sift_vn_derive_restore;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggRowOut, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
use sift_planner::plan_rewrites::{
    rewrite::SIFT_AGG_ELSE_BYTES,
    rewrite_derive::{
        DeriveCol, DeriveEntry, DerivePackSpec, SortItemSpec, decode_derive_spec,
        encode_derive_spec,
    },
};
fn col_to_rs(c: &CSiftAggCol) -> DeriveCol {
    let jflags = i32::from(c.jtype)
        | (i32::from(c.jsonb_cast) << 1)
        | (i32::from(c.jint) << 2)
        | (c.jmember << 3);
    DeriveCol {
        attno: c.attno,
        typid: c.typid,
        src: c.src as i32,
        slot: c.slot,
        scale: c.scale,
        jleaf: c.jleaf,
        jflags,
    }
}
fn col_from_rs(c: DeriveCol) -> CSiftAggCol {
    CSiftAggCol {
        attno: c.attno,
        typid: c.typid,
        scale: c.scale,
        jleaf: c.jleaf,
        jmember: c.jflags >> 3,
        jtype: (c.jflags & 1) != 0,
        jsonb_cast: (c.jflags & 2) != 0,
        jint: (c.jflags & 4) != 0,
        src: c.src as u32,
        dim: 0,
        slot: c.slot,
        derive: 0,
        collid: 0,
    }
}
fn item_to_rs(it: &CSiftAggTopKItem) -> SortItemSpec {
    SortItemSpec {
        pos: it.pos,
        sortop: it.sortop,
        collid: it.collid,
        nulls_first: i32::from(it.nulls_first),
    }
}
fn item_from_rs(it: SortItemSpec) -> CSiftAggTopKItem {
    CSiftAggTopKItem {
        pos: it.pos,
        sortop: it.sortop,
        collid: it.collid,
        nulls_first: it.nulls_first != 0,
    }
}
pub unsafe fn derive_pack_rs(s: *const CSiftAggSpec) -> Result<Vec<i32>, SiftError> {
    unsafe {
        if s.is_null() {
            return Ok(Vec::new());
        }
        let sp = &*s;
        let nderive = usize::try_from(sp.nderive)
            .unwrap_or(0)
            .min(sp.derive.len());
        let nkeys = usize::try_from(sp.nkeys).unwrap_or(0);
        let naggs = usize::try_from(sp.naggs).unwrap_or(0);
        let nfcols = usize::try_from(sp.nfcols).unwrap_or(0).min(sp.fcol.len());
        let ntopk = usize::try_from(sp.ntopk)
            .unwrap_or(0)
            .min(sp.topk_item.len());
        let nout = usize::try_from(sp.nout).unwrap_or(0);
        let nord = usize::try_from(sp.nord).unwrap_or(0).min(sp.ord.len());
        let (keys, aggs, outs_c) = (
            opt_slice(sp.key, nkeys),
            opt_slice(sp.agg, naggs),
            opt_slice(sp.out, nout),
        );
        let mut dps = DerivePackSpec {
            affine: i32::from(sp.affine),
            aff_type: sp.aff_type,
            aff_lo: sp.aff_lo,
            aff_hi: sp.aff_hi,
            rows: i32::from(sp.rows),
            groups_est: sp.groups_est,
            topk: sp.topk,
            topk_ties: i32::from(sp.topk_ties),
            rows_unbounded: i32::from(sp.rows_unbounded),
            lock_k: sp.lock_k,
            having: i32::from(sp.having),
            ..DerivePackSpec::default()
        };
        for d in &sp.derive[..nderive] {
            let nc = usize::try_from(d.ncond).unwrap_or(0).min(d.cond.len());
            let mut eb = [0u8; SIFT_AGG_ELSE_BYTES];
            eb.copy_from_slice(&d.else_bytes);
            dps.derives.push(DeriveEntry {
                kind: d.kind as i32,
                src: col_to_rs(&d.src),
                ncond: nc as i32,
                else_len: d.else_len,
                utf8: i32::from(d.utf8),
                aux: d.aux,
                cond: d.cond[..nc].iter().map(col_to_rs).collect(),
                cval: d.cval[..nc].to_vec(),
                else_bytes: eb,
            });
        }
        dps.key_derives = keys.iter().map(|k| k.derive).collect();
        dps.agg_derives = aggs.iter().map(|a| a.arg.derive).collect();
        dps.fcol_derives = sp.fcol[..nfcols].iter().map(|f| f.derive).collect();
        dps.topk_items = sp.topk_item[..ntopk].iter().map(item_to_rs).collect();
        dps.outs = outs_c.iter().map(|o| (o.from as i32, o.at)).collect();
        dps.ord_items = sp.ord[..nord].iter().map(item_to_rs).collect();
        Ok(encode_derive_spec(&dps))
    }
}
pub unsafe fn derive_unpack_rs(s: *mut CSiftAggSpec, slice: &[i32]) -> Result<(), SiftError> {
    unsafe {
        if s.is_null() {
            return Ok(());
        }
        let sp = &mut *s;
        let nkeys = usize::try_from(sp.nkeys).unwrap_or(0);
        let naggs = usize::try_from(sp.naggs).unwrap_or(0);
        let nfcols = usize::try_from(sp.nfcols).unwrap_or(0).min(sp.fcol.len());
        let dps = decode_derive_spec(slice, 0, nkeys, naggs, nfcols);
        let nd = dps.derives.len().min(sp.derive.len());
        sp.nderive = nd as i32;
        for (i, d) in dps.derives.iter().take(nd).enumerate() {
            let dst = &mut sp.derive[i];
            dst.kind = d.kind as u32;
            dst.src = col_from_rs(d.src);
            dst.ncond = d.ncond;
            dst.else_len = d.else_len;
            dst.utf8 = d.utf8 != 0;
            dst.aux = d.aux;
            for (c, cc) in d.cond.iter().take(dst.cond.len()).enumerate() {
                dst.cond[c] = col_from_rs(*cc);
                dst.cval[c] = d.cval[c];
            }
            dst.else_bytes = d.else_bytes;
            sift_vn_derive_restore(&mut *dst);
        }
        let keys = opt_slice_mut(sp.key, nkeys);
        for (k, &v) in keys.iter_mut().zip(dps.key_derives.iter()) {
            k.derive = v;
        }
        let aggs = opt_slice_mut(sp.agg, naggs);
        for (a, &v) in aggs.iter_mut().zip(dps.agg_derives.iter()) {
            a.arg.derive = v;
        }
        for (f, &v) in sp.fcol[..nfcols].iter_mut().zip(dps.fcol_derives.iter()) {
            f.derive = v;
        }
        sp.affine = dps.affine != 0;
        sp.aff_type = dps.aff_type;
        sp.aff_lo = dps.aff_lo;
        sp.aff_hi = dps.aff_hi;
        sp.rows = dps.rows != 0;
        sp.groups_est = dps.groups_est;
        sp.topk = dps.topk;
        sp.topk_ties = dps.topk_ties != 0;
        sp.rows_unbounded = dps.rows_unbounded != 0;
        let nt = dps.topk_items.len().min(sp.topk_item.len());
        sp.ntopk = nt as i32;
        for (dst, &src) in sp.topk_item[..nt].iter_mut().zip(dps.topk_items.iter()) {
            *dst = item_from_rs(src);
        }
        sp.nout = dps.outs.len() as i32;
        let out_bytes = dps.outs.len().max(1) * core::mem::size_of::<CSiftAggRowOut>();
        let out_ptr = host_alloc_in(ptr::null_mut(), out_bytes, false) as *mut CSiftAggRowOut;
        sp.out = out_ptr;
        if !out_ptr.is_null() {
            let outs = opt_slice_mut(out_ptr, dps.outs.len());
            for (dst, &(from, at)) in outs.iter_mut().zip(dps.outs.iter()) {
                *dst = CSiftAggRowOut {
                    from: from as u32,
                    at,
                };
            }
        }
        sp.lock_k = dps.lock_k;
        sp.having = dps.having != 0;
        let no = dps.ord_items.len().min(sp.ord.len());
        sp.nord = no as i32;
        for (dst, &src) in sp.ord[..no].iter_mut().zip(dps.ord_items.iter()) {
            *dst = item_from_rs(src);
        }
        Ok(())
    }
}
pub unsafe fn add_derive_rs(
    s: *mut CSiftAggSpec,
    d: *const CSiftAggDerive,
    max_derive: c_int,
) -> c_int {
    if s.is_null() || d.is_null() {
        return 0;
    }
    let (sp, dv) = unsafe { (&mut *s, &*d) };
    let n = usize::try_from(sp.nderive)
        .unwrap_or(0)
        .min(sp.derive.len());
    let limit = usize::try_from(max_derive)
        .unwrap_or(0)
        .min(sp.derive.len());
    for i in 0..n {
        let e = &sp.derive[i];
        let same = e.kind == dv.kind
            && e.aux == dv.aux
            && e.ncond == dv.ncond
            && e.else_len == dv.else_len
            && e.utf8 == dv.utf8
            && e.else_bytes == dv.else_bytes
            && e.cval == dv.cval
            && col_to_rs(&e.src) == col_to_rs(&dv.src)
            && e.src.dim == dv.src.dim
            && e.src.derive == dv.src.derive
            && e.src.collid == dv.src.collid
            && e.cond.iter().zip(dv.cond.iter()).all(|(a, b)| {
                col_to_rs(a) == col_to_rs(b)
                    && a.dim == b.dim
                    && a.derive == b.derive
                    && a.collid == b.collid
            });
        if same {
            return (i + 1) as i32;
        }
    }
    if n >= limit {
        return 0;
    }
    sp.derive[n] = *dv;
    sp.nderive = (n + 1) as i32;
    sp.nderive
}
#[derive(Debug)]
pub struct RemapParentSchemaRsArgs<'a0, 'a1, 'a2> {
    pub natts: c_int,
    pub own_natts: c_int,
    pub tab_att: *const i16,
    pub own_first: *const c_int,
    pub own_nleaves: *const c_int,
    pub own_opfamily: *const u32,
    pub out_first: &'a0 mut *mut c_int,
    pub out_nleaves: &'a1 mut *mut c_int,
    pub out_opfamily: &'a2 mut *mut u32,
}
pub unsafe fn remap_parent_schema_rs(
    RemapParentSchemaRsArgs {
        natts,
        own_natts,
        tab_att,
        own_first,
        own_nleaves,
        own_opfamily,
        out_first,
        out_nleaves,
        out_opfamily,
    }: RemapParentSchemaRsArgs<'_, '_, '_>,
) {
    unsafe {
        let n = usize::try_from(natts).unwrap_or(0);
        let own_n = usize::try_from(own_natts).unwrap_or(0);
        let (map, src_f, src_nl, src_of) = (
            opt_slice(tab_att, n),
            opt_slice(own_first, own_n + 1),
            opt_slice(own_nleaves, own_n + 1),
            opt_slice(own_opfamily, own_n + 1),
        );
        let pf = host_alloc_in(
            ptr::null_mut(),
            (n + 1) * core::mem::size_of::<c_int>(),
            false,
        ) as *mut c_int;
        let pnl = host_alloc_in(
            ptr::null_mut(),
            (n + 1) * core::mem::size_of::<c_int>(),
            true,
        ) as *mut c_int;
        let pof =
            host_alloc_in(ptr::null_mut(), (n + 1) * core::mem::size_of::<u32>(), true) as *mut u32;
        if !pf.is_null() && !pnl.is_null() && !pof.is_null() {
            let (dst_f, dst_nl, dst_of) = (
                opt_slice_mut(pf, n + 1),
                opt_slice_mut(pnl, n + 1),
                opt_slice_mut(pof, n + 1),
            );
            dst_f[0] = -1;
            for a in 1..=n {
                let s = i32::from(map[a - 1]);
                if s > 0 && (s as usize) <= own_n {
                    let su = s as usize;
                    dst_f[a] = src_f[su];
                    dst_nl[a] = src_nl[su];
                    dst_of[a] = src_of[su];
                } else {
                    dst_f[a] = -1;
                }
            }
        }
        *out_first = pf;
        *out_nleaves = pnl;
        *out_opfamily = pof;
    }
}
pub unsafe fn write_derive_rs(d: *mut CSiftAggDerive, u: &[u64], else_bytes: &[u8], n_cond: c_int) {
    if d.is_null() || u.len() < 7 {
        return;
    }
    let dst = unsafe { &mut *d };
    let nc = usize::try_from(n_cond).unwrap_or(0).min(dst.cond.len());
    dst.kind = u[0] as u32;
    dst.src = col_from_rs(DeriveCol {
        attno: u[1] as i32,
        typid: (u[1] >> 32) as u32,
        src: u[2] as i32,
        slot: (u[2] >> 32) as i32,
        scale: (u[3] as i16) as i32,
        jleaf: ((u[3] >> 16) as i16) as i32,
        jflags: (u[3] >> 32) as i32,
    });
    dst.ncond = u[4] as i32;
    dst.else_len = (u[4] >> 32) as i32;
    dst.utf8 = u[5] != 0;
    dst.aux = u[6] as i64;
    for i in 0..nc {
        let k = 7 + i * 4;
        if k + 3 >= u.len() {
            break;
        }
        dst.cond[i] = col_from_rs(DeriveCol {
            attno: u[k] as i32,
            typid: (u[k] >> 32) as u32,
            src: u[k + 1] as i32,
            slot: (u[k + 1] >> 32) as i32,
            scale: 0,
            jleaf: (u[k + 2] as i16) as i32,
            jflags: (u[k + 2] >> 32) as i32,
        });
        dst.cval[i] = u[k + 3] as i64;
    }
    if else_bytes.len() >= SIFT_AGG_ELSE_BYTES {
        dst.else_bytes
            .copy_from_slice(&else_bytes[..SIFT_AGG_ELSE_BYTES]);
    }
}
