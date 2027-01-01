use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::inlines;
use crate::plan::host::{inspect, operations, pg};
use sift_abi::{HostMemCtx, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type CxOpt<'a> = Option<PgRef<'a, HostMemCtx>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

pub(crate) struct FuseArmInfo<'a> {
    pub(crate) quals_a: PgListRef<'a, sys::Node>,
    pub(crate) quals_b: PgListRef<'a, sys::Node>,
    pub(crate) flags: u64,
    pub(crate) lead_a: i64,
    pub(crate) lead_b: i64,
    pub(crate) keys_a: i64,
    pub(crate) keys_b: i64,
}
pub(crate) fn fuse_arm<'a>(arm: NodeOpt<'a>, spec: NodeOpt<'a>) -> FuseArmInfo<'a> {
    let (arm, spec) = (ptr_of(arm), ptr_of(spec));
    let s0 = fd_ptr(arm, FD_SIFTAGGFUSEARM_SPEC);
    let s1 = fd_ptr(spec, FD_SIFTAGGFUSEARM_SPEC);
    let p0 = u64::from(inlines::sift_agg_ext_piped(fd_ptr(s0, FD_SIFTAGGSPEC_EXT)));
    let p1 = u64::from(inlines::sift_agg_ext_piped(fd_ptr(s1, FD_SIFTAGGSPEC_EXT)));
    // SAFETY: `FD_SIFTAGGSPEC_INDEXQUAL` holds NIL or a live PG `List`.
    let (quals_a, quals_b) = unsafe {
        (
            PgListRef::from_raw(fd_ptr(s0, FD_SIFTAGGSPEC_INDEXQUAL).cast()),
            PgListRef::from_raw(fd_ptr(s1, FD_SIFTAGGSPEC_INDEXQUAL).cast()),
        )
    };
    FuseArmInfo {
        quals_a,
        quals_b,
        flags: p0 | (p1 << 1),
        lead_a: fd_get(arm, FD_SIFTAGGFUSEARM_LEAD_ATT) as i64,
        lead_b: fd_get(spec, FD_SIFTAGGFUSEARM_LEAD_ATT) as i64,
        keys_a: fd_get(arm, FD_SIFTAGGFUSEARM_KEY_SET_N) as i64,
        keys_b: fd_get(spec, FD_SIFTAGGFUSEARM_KEY_SET_N) as i64,
    }
}
pub(crate) fn arm_keys<'a>(
    ar: NodeOpt<'a>,
    rl: NodeOpt<'a>,
    sp: NodeOpt<'a>,
    tb: bool,
) -> Result<(i32, PgListRef<'a, sys::Node>, u32), SiftError> {
    let (ar, rl, sp) = (ptr_of(ar), ptr_of(rl), ptr_of(sp));
    let rid = inspect::relation_info(rl).oid;
    let ops = store_ops_for_oid(rid as u32, tb)?.cast_mut().cast::<PgNode>();
    let iq_list = unsafe { PgListRef::from_raw(fd_ptr(sp, FD_SIFTAGGSPEC_INDEXQUAL).cast()) };
    let np = fd_get(sp, FD_SIFTAGGSPEC_NPARTS);
    let iq: *mut PgNode = iq_list.as_ptr().cast();
    let jq = fd_ptr(sp, FD_SIFTAGGSPEC_JSONQUAL);
    let la = if np > 0 {
        0
    } else if (inspect::features(ops).order & (1 << 10)) != 0 {
        let ins = [rid, u64::from(tb)];
        let mut la_a = crate::plan::host::operations::ApScopeExec {
            action: 7,
            mode: 12,
            scope: ops.cast(),
            context: ins.as_ptr() as *mut _,
            ..Default::default()
        };
        operations::scope_exec(&mut la_a)?;
        la_a.action as i64
    } else {
        0
    };
    let opf = if la > 0 { rel_opf(rl, tb, la, inspect::relation_attr(rl, la).ty)? } else { 0 };
    fd_set_ptr(ar, FD_SIFTAGGFUSEARM_SPEC, sp);
    fd_set(ar, FD_SIFTAGGFUSEARM_LEAD_ATT, la as u64);
    fd_set_ptr(ar, FD_SIFTAGGFUSEARM_QUALS, iq);
    fd_set_ptr(ar, FD_SIFTAGGFUSEARM_JSONQUAL, jq);
    fd_set_ptr(ar, FD_SIFTAGGFUSEARM_MAY_UNION, pb_cb(11));
    fd_set(ar, FD_SIFTAGGFUSEARM_KEY_SET_N, 0);
    Ok((la as i32, iq_list, opf as u32))
}
pub(crate) fn zone_text_is_utc(constant: PgRef<'_, sys::Const>) -> Result<bool, SiftError> {
    let ta = pg::text_cstring(constant.constvalue() as u64)?;
    unsafe {
        let tz = pg_try_call(|| (sift_agg_resolve_tz(ta.cast())).cast::<PgNode>())?;
        Ok(!tz.is_null() && pg_try_call(|| u64::from(zone_is_utc(tz.cast())))? != 0)
    }
}
pub(crate) fn calendar_step(zone: CxOpt<'_>, step: NodeOpt<'_>, micros: i64, local: bool) -> Result<(), SiftError> {
    let step = ptr_of(step);
    fd_set(step, FD_SIFTAGGSTEP_US, micros as u64);
    let z = if micros > 0 && local { pg::session_zone(ptr_of(zone).cast())? } else { ptr::null_mut::<PgNode>() };
    fd_set_ptr(step, FD_SIFTAGGSTEP_ZONE, z);
    Ok(())
}
pub(crate) fn gate_context<'a>(cohort: NodeOpt<'a>) -> Result<(CxOpt<'a>, bool, usize, usize), SiftError> {
    let cohort = ptr_of(cohort);
    let cx = pg::small_context(ptr::null_mut(), c"sift fuse gate check".as_ptr().cast())?;
    let same_keys = (fd_get(cohort, FD_SIFTAGGFUSECOHORT_SAME_KEYS) & 1) != 0;
    let narms = fd_get(cohort, FD_SIFTAGGFUSECOHORT_NARMS) as usize;
    let union_n = fd_get(cohort, FD_SIFTAGGFUSECOHORT_UNION_KEYS_N) as usize;
    // SAFETY: `cx` is a newly created live PostgreSQL memory context.
    Ok((unsafe { PgRef::from_raw(cx.cast()) }, same_keys, narms, union_n))
}
pub(crate) fn cohort_arm<'a>(cohort: NodeOpt<'a>, index: usize) -> (NodeOpt<'a>, PgListRef<'a, sys::Node>, bool) {
    let ar = u2p(arr_rw(fd_addr(ptr_of(cohort), FD_SIFTAGGFUSECOHORT_ARMS), 8, index as u64, false, 0));
    let sp = field_pointer(ar, FD_SIFTAGGFUSEARM_SPEC);
    let iq = fd_ptr(sp, FD_SIFTAGGSPEC_INDEXQUAL);
    let pp = inlines::sift_agg_ext_piped(fd_ptr(sp, FD_SIFTAGGSPEC_EXT));
    // SAFETY: `sp` and `iq` are live fields of the cohort arm.
    unsafe { (PgRef::from_raw(sp), PgListRef::from_raw(iq.cast()), pp) }
}
pub(crate) fn cohort_info(cohort: NodeOpt<'_>) -> (usize, bool) {
    let cohort = ptr_of(cohort);
    let narms = fd_get(cohort, FD_SIFTAGGFUSECOHORT_NARMS) as usize;
    let same_keys = (fd_get(cohort, FD_SIFTAGGFUSECOHORT_SAME_KEYS) & 1) != 0;
    (narms, same_keys)
}
pub(crate) fn fuse_scan_arm<'a>(
    arm: NodeOpt<'a>,
    spec: NodeOpt<'a>,
    index: usize,
    is_part: bool,
) -> PgListRef<'a, sys::Node> {
    unsafe {
        let sp = if is_part {
            let a = ptr_of(spec).cast::<u8>().add(index * 40).cast::<PgNode>();
            field_pointer(a, FD_SIFTAGGSCANARM_SPEC)
        } else {
            let ar = u2p(arr_rw(fd_addr(ptr_of(arm), FD_SIFTAGGFUSECOHORT_ARMS), 8, index as u64, false, 0));
            field_pointer(ar, FD_SIFTAGGFUSEARM_SPEC)
        };
        PgListRef::from_raw(field_pointer(sp, FD_SIFTAGGSPEC_INDEXQUAL).cast())
    }
}
pub(crate) fn arm_quals<'a>(
    c: NodeOpt<'a>,
    sr: NodeOpt<'a>,
    base_q: PgListRef<'a, sys::Node>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let (c, sr) = (ptr_of(c), ptr_of(sr));
    let ld = u2p(arr_rw(fd_addr(c, FD_SIFTAGGFUSECOHORT_ARMS), 8, 0, false, 0));
    let un = fd_get(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_N) as usize;
    let la = fd_get(ld, FD_SIFTAGGFUSEARM_LEAD_ATT) as i64;
    if un == 0 || la <= 0 {
        return Ok(base_q);
    }
    let s_ix = fd_ptr(sr, FD_SIFTAGGSCANSRC_INDEX);
    let s_hp = fd_ptr(sr, FD_SIFTAGGSCANSRC_HEAP);
    let rl = if !s_ix.is_null() { s_ix } else { s_hp };
    let ty = inspect::relation_attr(rl, la).ty;
    let spans = fd_addr(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_SPAN);
    let mut el = [0u64; 64];
    for (i, slot) in el.iter_mut().enumerate().take(un.min(64)) {
        let lo = arr_rw(spans, 8, (2 * i) as u64, false, 0) as i64;
        let hi = arr_rw(spans, 8, (2 * i + 1) as u64, false, 0) as i64;
        if hi - 1 != lo {
            return Ok(base_q);
        }
        *slot = sift_abi::datum::from_int(ty as u32, lo) as u64;
    }
    let opf = rel_opf(rl, s_ix.is_null(), la, ty)?;
    let ono = if opf != 0 { pg::family_member(opf, ty, ty, 3)? } else { 0 };
    if ono == 0 {
        return Ok(base_q);
    }
    let ti = pg::type_layout(ty as u32)?;
    let ca = pg::construct_array(
        el.as_mut_ptr().cast(),
        ptr::null_mut(),
        ty,
        ti.byval | (ti.align << 8),
        un as i64,
        ti.len,
    )?;
    let mv = pg::make_var(sift_pg_sys::pg_layout().index_var as u32 as u64, la, ty, -1, 0, 0)?;
    let aty = pg::type_array(ty as u32)?;
    let arr_c = pg::make_const(aty, -1, 0, -1, ca as usize as u64, 0, 0)?;
    let oa = pg::operator_info(ono)?;
    let sa = pg::make_or_copy(18, ptr::null_mut())?;
    fd_set(sa, FD_SCALARARRAYOPEXPR_OPNO, ono);
    fd_set(sa, FD_SCALARARRAYOPEXPR_OPFUNCID, oa.function);
    fd_set(sa, FD_SCALARARRAYOPEXPR_USEOR, 1);
    fd_set_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS, pg::list2(mv, arr_c)?);
    fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
    let cp = pg::copy_list(base_q.as_ptr().cast())?;
    let out = pg::append(cp, sa)?;
    // SAFETY: `pg::append` returns a live PG `List`.
    Ok(unsafe { PgListRef::from_raw(out.cast()) })
}
