//! Thin C-ABI FFI bridge for `sift_planner::plan_rewrites` backing
//! `src/agg/plan/{cols,qual,left_partials,pk_strip,rewrite,part,lateral_union,union_partial}.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_planner::plan_rewrites::{
    PlanHost, dispatch_entry,
    rewrite::SIFT_AGG_ELSE_BYTES,
    rewrite_derive::{
        DeriveCol, DeriveEntry, DerivePackSpec, SortItemSpec, decode_derive_spec,
        encode_derive_spec,
    },
};

use crate::agg::plan::bridge::pg_common::host_alloc_in;
use crate::agg::plan::expr::numeric::sift_vn_derive_restore;
use crate::agg_core::exec::expr_str::{CSiftAggCol, CSiftAggDerive};
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_aex_ffi::agg_abi::{CSiftAggRowOut, CSiftAggSpec};
use crate::r3_aex_ffi::group_topk::CSiftAggTopKItem;
use crate::tbc_rest_ffi::agg_join_ffi::{PgCb, PgExtCb, invoke_ext};

struct BridgeHost {
    ctx: *mut c_void,
    pg_cb: PgCb,
    br_cb: Option<PgExtCb>,
    ext_cb: Option<PgExtCb>,
}

impl BridgeHost {
    #[allow(clippy::too_many_arguments)]
    fn call_ext(
        &self,
        cb: Option<PgExtCb>,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        let Some(cb) = cb else {
            return Ok(out);
        };
        host_try(|eb| {
            // SAFETY: `cb` is the host's extension callback for `self.ctx`.
            unsafe {
                invoke_ext(
                    cb,
                    self.ctx,
                    (op, a, b, c),
                    in_u64,
                    in_i32,
                    io_u8,
                    &mut out,
                    eb,
                )
            }
        })?;
        Ok(out)
    }
}

impl PlanHost for BridgeHost {
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        let mut out = [0u64; 4];
        host_try(|eb| {
            // SAFETY: `self.pg_cb` is a valid `SIFT_HOST_TRY`-wrapped C callback.
            unsafe { (self.pg_cb)(self.ctx, op, a, b, c, out.as_mut_ptr(), eb) }
        })?;
        Ok(out)
    }

    fn br(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        self.call_ext(self.br_cb, op, a, b, c, in_u64, in_i32, io_u8)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        self.call_ext(self.ext_cb, op, a, b, c, in_u64, in_i32, io_u8)
    }
}

/// Unified safe-Rust entry point for `src/agg/plan` rewrite and planning modules.
///
/// # Safety
/// `pg_cb` and optional `br_cb`/`ext_cb` must be valid `SIFT_HOST_TRY`-wrapped C
/// callbacks; `args`/`n_args` and `out_vals`/`out_cap` must refer to valid memory
/// for the call duration; `err` must be null or a valid writable `SiftErrBuf`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_plan_rewrite_run(
    entry: u32,
    ctx: *mut c_void,
    pg_cb: PgCb,
    br_cb: Option<PgExtCb>,
    ext_cb: Option<PgExtCb>,
    args: *const u64,
    n_args: c_int,
    out_vals: *mut u64,
    out_cap: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n_in = usize::try_from(n_args).unwrap_or(0);
        let n_out = usize::try_from(out_cap).unwrap_or(0);
        // SAFETY: caller upholds pointer/length contract for `args`.
        let arg_slice = unsafe { opt_slice(args, n_in) };
        // SAFETY: caller upholds pointer/length contract for `out_vals`.
        let out_slice = unsafe { opt_slice_mut(out_vals, n_out) };
        let host = BridgeHost {
            ctx,
            pg_cb,
            br_cb,
            ext_cb,
        };
        dispatch_entry(entry, &host, arg_slice, out_slice)
    })
}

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

/// Encodes `SiftAggSpec` derivations and tail fields into a Rust `Vec<i32>`.
///
/// # Safety
/// `s` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn derive_pack_rs(s: *const CSiftAggSpec) -> Result<Vec<i32>, SiftError> {
    if s.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: caller guarantees `s` is a valid `CSiftAggSpec`.
    let sp = unsafe { &*s };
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
    // SAFETY: `sp.key`, `sp.agg`, `sp.out` cover their respective counts when non-null.
    let keys = unsafe { opt_slice(sp.key, nkeys) };
    let aggs = unsafe { opt_slice(sp.agg, naggs) };
    let outs_c = unsafe { opt_slice(sp.out, nout) };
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

/// Decodes `slice` into `SiftAggSpec` derivations and tail fields.
///
/// # Safety
/// `s` must point to a valid writable `SiftAggSpec`.
pub(crate) unsafe fn derive_unpack_rs(
    s: *mut CSiftAggSpec,
    slice: &[i32],
) -> Result<(), SiftError> {
    if s.is_null() {
        return Ok(());
    }
    // SAFETY: caller guarantees `s` is a valid writable `CSiftAggSpec`.
    let sp = unsafe { &mut *s };
    let nkeys = usize::try_from(sp.nkeys).unwrap_or(0);
    let naggs = usize::try_from(sp.naggs).unwrap_or(0);
    let nfcols = usize::try_from(sp.nfcols).unwrap_or(0).min(sp.fcol.len());
    let dps = decode_derive_spec(slice, 0, nkeys, naggs, nfcols);
    let nd = dps.derives.len().min(sp.derive.len());
    sp.nderive = nd as c_int;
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
        // SAFETY: `dst` is a valid initialized `CSiftAggDerive`.
        unsafe { sift_vn_derive_restore(dst) };
    }
    // SAFETY: `sp.key` and `sp.agg` cover `nkeys` and `naggs` writable entries when non-null.
    let keys = unsafe { opt_slice_mut(sp.key, nkeys) };
    for (k, &v) in keys.iter_mut().zip(dps.key_derives.iter()) {
        k.derive = v;
    }
    let aggs = unsafe { opt_slice_mut(sp.agg, naggs) };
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
    sp.ntopk = nt as c_int;
    for (dst, &src) in sp.topk_item[..nt].iter_mut().zip(dps.topk_items.iter()) {
        *dst = item_from_rs(src);
    }
    sp.nout = dps.outs.len() as c_int;
    let out_bytes = dps.outs.len().max(1) * core::mem::size_of::<CSiftAggRowOut>();
    // SAFETY: allocates in CurrentMemoryContext via PG_TRY-guarded `sift_host_alloc`.
    let out_ptr =
        unsafe { host_alloc_in(ptr::null_mut(), out_bytes, false) } as *mut CSiftAggRowOut;
    sp.out = out_ptr;
    if !out_ptr.is_null() {
        // SAFETY: `out_ptr` has room for `dps.outs.len()` `CSiftAggRowOut` entries.
        let outs = unsafe { opt_slice_mut(out_ptr, dps.outs.len()) };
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
    sp.nord = no as c_int;
    for (dst, &src) in sp.ord[..no].iter_mut().zip(dps.ord_items.iter()) {
        *dst = item_from_rs(src);
    }
    Ok(())
}

/// Deduplicates and appends a `SiftAggDerive` into `SiftAggSpec.derive`, returning 1-based index (0 if full).
///
/// # Safety
/// `s` and `d` must be valid pointers to `SiftAggSpec` and `SiftAggDerive`.
pub(crate) unsafe fn add_derive_rs(
    s: *mut CSiftAggSpec,
    d: *const CSiftAggDerive,
    max_derive: c_int,
) -> c_int {
    if s.is_null() || d.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `s` is writable and `d` is readable.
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
            return (i + 1) as c_int;
        }
    }
    if n >= limit {
        return 0;
    }
    sp.derive[n] = *dv;
    sp.nderive = (n + 1) as c_int;
    sp.nderive
}

/// Remaps a partition table's `att_first`/`att_nleaves`/`att_opfamily` arrays to parent attributes.
///
/// # Safety
/// Input pointers must be valid for their counts; output pointers must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn remap_parent_schema_rs(
    natts: c_int,
    own_natts: c_int,
    tab_att: *const i16,
    own_first: *const c_int,
    own_nleaves: *const c_int,
    own_opfamily: *const u32,
    out_first: *mut *mut c_int,
    out_nleaves: *mut *mut c_int,
    out_opfamily: *mut *mut u32,
) {
    let n = usize::try_from(natts).unwrap_or(0);
    let own_n = usize::try_from(own_natts).unwrap_or(0);
    // SAFETY: caller guarantees `tab_att` covers `n` entries.
    let map = unsafe { opt_slice(tab_att, n) };
    // SAFETY: caller guarantees `own_first` covers `own_n + 1` entries.
    let src_f = unsafe { opt_slice(own_first, own_n + 1) };
    // SAFETY: caller guarantees `own_nleaves` covers `own_n + 1` entries.
    let src_nl = unsafe { opt_slice(own_nleaves, own_n + 1) };
    // SAFETY: caller guarantees `own_opfamily` covers `own_n + 1` entries.
    let src_of = unsafe { opt_slice(own_opfamily, own_n + 1) };
    // SAFETY: allocates in CurrentMemoryContext via PG_TRY-guarded `sift_host_alloc`.
    let pf = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (n + 1) * core::mem::size_of::<c_int>(),
            false,
        )
    } as *mut c_int;
    // SAFETY: allocates in CurrentMemoryContext via PG_TRY-guarded `sift_host_alloc`.
    let pnl = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (n + 1) * core::mem::size_of::<c_int>(),
            true,
        )
    } as *mut c_int;
    // SAFETY: allocates in CurrentMemoryContext via PG_TRY-guarded `sift_host_alloc`.
    let pof = unsafe { host_alloc_in(ptr::null_mut(), (n + 1) * core::mem::size_of::<u32>(), true) }
        as *mut u32;
    if !pf.is_null() && !pnl.is_null() && !pof.is_null() {
        // SAFETY: `pf` has `n + 1` writable elements.
        let dst_f = unsafe { opt_slice_mut(pf, n + 1) };
        // SAFETY: `pnl` has `n + 1` writable elements.
        let dst_nl = unsafe { opt_slice_mut(pnl, n + 1) };
        // SAFETY: `pof` has `n + 1` writable elements.
        let dst_of = unsafe { opt_slice_mut(pof, n + 1) };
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
    if !out_first.is_null() {
        // SAFETY: caller guarantees `out_first` is writable.
        unsafe { *out_first = pf };
    }
    if !out_nleaves.is_null() {
        // SAFETY: caller guarantees `out_nleaves` is writable.
        unsafe { *out_nleaves = pnl };
    }
    if !out_opfamily.is_null() {
        // SAFETY: caller guarantees `out_opfamily` is writable.
        unsafe { *out_opfamily = pof };
    }
}

/// Populates a `SiftAggDerive` directly from the packed `u64` + `else_bytes` representation.
///
/// # Safety
/// `d` must be a valid writable pointer to `CSiftAggDerive`.
pub(crate) unsafe fn write_derive_rs(
    d: *mut CSiftAggDerive,
    u: &[u64],
    else_bytes: &[u8],
    n_cond: c_int,
) {
    if d.is_null() || u.len() < 7 {
        return;
    }
    // SAFETY: caller guarantees `d` is a valid writable `CSiftAggDerive`.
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
