use crate::bm25::{sift_par_end, sift_par_enter, sift_par_launch, sift_par_setup};
use crate::entry::build_plan::SiftBuildParLayoutC;
use crate::entry::misc_api::sift_estimate_cached_src;
use crate::host::unwrap_or_raise;
use crate::index_access::requests::Request;
use crate::index_access::safe_requests::{index_info, indexes_of, partition_size};
use crate::index_access::shared_build::BuildShare;
use crate::index_access::sqlstate::INTERNAL_ERROR;
use crate::index_access::{guarded_call, requests};
use crate::pg::server::{makeFuncExpr, shm_mq_receive, shm_mq_send};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ChangeVarNodes, OutputFunctionCall, RELKIND_HAS_STORAGE_I, cstring_to_text, find_all_inheritors,
    fmgr_info_cxt, get_rel_relkind, lappend, list_copy, make_opclause, pg_detoast_datum_packed, pull_vars_of_level,
    set_opfuncid, shm_mq_attach, shm_mq_create, shm_mq_set_receiver, shm_mq_set_sender, sift_spool_arena_init,
    tuplestore_putvalues,
};
use crate::planner_maintenance::plan::ast::{PlanList, PlanNode, PlanQuery, PlanRoot, node_inspect, plan_live};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::handles::DsmSegment;
use sift_abi::{HostRel, HostWriteTarget, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::ast::{list_iter_oid, list_iter_ptr, list_len};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{LockMode, McxtRef, OpenRel, PgError, RelFields};
use sift_pg_sys::pg::getTypeOutputInfo;
pub(crate) fn type_outfn_setup_rs(typid: u32, mcxt: McxtRef<'_>) -> Result<sift_pg_sys::pg::FmgrInfo, SiftError> {
    guarded_call(|| unsafe {
        let mut fi = core::mem::MaybeUninit::<sift_pg_sys::pg::FmgrInfo>::zeroed();
        let (mut of, mut iv) = (0u32, false);
        getTypeOutputInfo(typid, &mut of, &mut iv);
        fmgr_info_cxt(of, fi.as_mut_ptr().cast(), mcxt.as_ptr().cast());
        fi.assume_init()
    })
}
pub(crate) unsafe fn outfn_call_rs(
    finfo: &mut sift_pg_sys::pg::FmgrInfo,
    val: u64,
) -> Result<&core::ffi::CStr, SiftError> {
    guarded_call(|| unsafe { core::ffi::CStr::from_ptr(OutputFunctionCall(ptr::from_mut(finfo).cast(), val as usize)) })
}
/// Tells if one of the indexes answers queries of `analyzer`.
fn serves_any(indexes: &[u32], analyzer: u32) -> Result<bool, SiftError> {
    guarded_call(|| indexes.iter().any(|&index| crate::index_access::funcs::sift_index_serves(index, analyzer)))
}
pub(crate) fn match_selectivity_rs(
    root: PlanRoot<'_>,
    stats: crate::index_access::host::funcs::MatchStats<'_>,
    named_oid: Option<u32>,
) -> Result<f64, SiftError> {
    let mut oids = [0u32; 64];
    let a = unsafe {
        requests::Selectivity::run_ok(|r| {
            r.capacity = oids.len() as i64;
            r.root = root.as_ptr().cast();
            r.relation = stats.rel.as_ptr().cast();
            r.indexes = stats.expr.as_ptr().cast::<sift_abi::PgNode>().cast();
            r.output = oids.as_mut_ptr().cast();
        })
    }?;
    let n = (a.count.max(0) as usize).min(oids.len());
    let rel_tuples = a.tuples;
    let mut sel = crate::index_access::funcs::DEFAULT_MATCH_SEL;
    if n > 0 {
        oids[..n].sort_unstable();
        let analyzer = match named_oid {
            Some(analyzer) => analyzer,
            None if serves_any(&oids[..n], 0)? => 0,
            None => oids[0],
        };
        for &oid in &oids[..n] {
            if !serves_any(&[oid], analyzer)? {
                continue;
            }
            let index = OpenRel::<sift_pg_base::pg::IndexRel>::open(oid, LockMode::ACCESS_SHARE)?;
            if index.kind() != RELKIND_HAS_STORAGE_I as u8 {
                continue;
            }
            let estimate =
                unsafe { sift_estimate_cached_src(&index, &[crate::eval_api::QuerySource::One(stats.query)]) }?;
            sel = estimate.docs / if rel_tuples > 0.0 { rel_tuples } else { estimate.ndocs }.max(1.0);
            break;
        }
    }
    Ok(sel.clamp(0.0, 1.0))
}
pub(crate) fn build_info_srf_rs(fcinfo: &sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let a = unsafe { requests::BuildInfoRows::run_ok(|r| r.call = fcinfo.as_ptr().cast()) }?;
    let (res, desc, ver, pg, lz4, zstd, asserts) = (
        a.store,
        a.descriptor,
        a.context.cast::<c_char>(),
        a.values.cast::<c_char>(),
        a.nulls.cast::<c_char>(),
        a.data.cast::<c_char>(),
        a.result.cast::<c_char>(),
    );
    let rows: [(&CStr, *const c_char); 5] =
        [(c"version", ver), (c"postgres", pg), (c"lz4", lz4), (c"zstd", zstd), (c"assertions", asserts)];
    guarded_call(|| unsafe {
        for (k, v) in rows {
            let mut vs = [cstring_to_text(k.as_ptr()) as usize, cstring_to_text(v) as usize];
            let mut ns = [false, false];
            tuplestore_putvalues(res.cast(), desc.cast(), vs.as_mut_ptr(), ns.as_mut_ptr());
        }
    })
}
pub(super) enum QueueEndpoint<'a> {
    Receiver { context: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::ParallelContext>, worker: c_int },
    Sender { segment: &'a DsmSegment },
}
#[derive(Debug)]
pub(super) struct RangeQueue {
    handle: ptr::NonNull<sift_abi::handles::ShmMqHandle>,
    message: Option<ptr::NonNull<[u8]>>,
}
pub(super) unsafe fn attach_queue(shared: &BuildShare, endpoint: QueueEndpoint<'_>) -> Result<RangeQueue, SiftError> {
    unsafe {
        let args = requests::AttachQueue::run_ok(|r| {
            r.shared = core::ptr::from_ref(shared).cast_mut().cast();
            match endpoint {
                QueueEndpoint::Receiver { context, worker } => {
                    r.action = 0;
                    r.worker = i64::from(worker);
                    r.leader = context.as_ptr().cast();
                }
                QueueEndpoint::Sender { segment } => {
                    r.action = 1;
                    r.leader = ptr::from_ref(segment).cast_mut().cast();
                }
            }
        })?;
        let requests::AttachQueue { queue, process, segment, handle, .. } = args;
        let mq = match endpoint {
            QueueEndpoint::Receiver { .. } => {
                let mq = shm_mq_create(queue, args.size as usize);
                shm_mq_set_receiver(mq, process);
                mq
            }
            QueueEndpoint::Sender { .. } => {
                let queue = queue.cast();
                shm_mq_set_sender(queue, process);
                queue
            }
        };
        let handle = ptr::NonNull::new(shm_mq_attach(mq, segment, handle))
            .ok_or_else(|| SiftError::invariant("missing range queue"))?;
        Ok(RangeQueue { handle, message: None })
    }
}
impl RangeQueue {
    pub(super) fn detach(self) -> Result<(), SiftError> {
        guarded_call(|| unsafe { crate::planner_maintenance::pg_syms::shm_mq_detach(self.handle.as_ptr()) })
    }
    pub(super) fn send(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        if guarded_call(|| unsafe { shm_mq_send(self.handle.as_ptr(), bytes.len(), bytes.as_ptr(), false, true) })? != 0
        {
            return Err(PgError::new(INTERNAL_ERROR, "posting range receiver detached").into());
        }
        Ok(())
    }
    pub(super) fn read(&mut self, mut out: &mut [u8]) -> Result<(), SiftError> {
        while !out.is_empty() {
            let bytes = if let Some(message) = self.message.take() {
                unsafe { message.as_ref() }
            } else {
                crate::host::check_interrupts_err()?;
                let (mut len, mut data) = (0, ptr::null_mut());
                if guarded_call(|| unsafe { shm_mq_receive(self.handle.as_ptr(), &mut len, &mut data, false) })? != 0 {
                    return Err(PgError::new(INTERNAL_ERROR, "posting range sender detached").into());
                }
                unsafe { crate::guard::opt_slice(data, len) }
            };
            let n = out.len().min(bytes.len());
            out[..n].copy_from_slice(&bytes[..n]);
            if n < bytes.len() {
                self.message = Some(ptr::NonNull::from(&bytes[n..]));
            }
            out = &mut out[n..];
        }
        Ok(())
    }
}
pub(crate) unsafe fn build_wt_begin_rs<'a>(
    index: &'a HostRel,
    init_only: bool,
    bulk_pages_bytes: usize,
    analyzer: &crate::SiftAnalyzerConfig,
) -> Result<&'a HostWriteTarget, SiftError> {
    unsafe {
        guarded_call(|| {
            let opts = requests::BuildOptions::run_checked(|r| r.index = index.as_ptr().cast()).options;
            let wt = crate::bm25::sift_wt_begin(index.as_ptr(), if init_only { 2 } else { 0 });
            if !init_only {
                crate::bm25::sift_wt_bulk_pages(&*wt, bulk_pages_bytes);
            }
            crate::bm25::sift_store_init_meta(wt, opts.cast(), analyzer.hash, analyzer.tsconfig.as_ptr());
            &*wt
        })
    }
}
pub(crate) fn support_make_match_idx_rs<'a>(req: PlanNode<'a>, analyzer_oid: u32) -> Result<PlanNode<'a>, SiftError> {
    let out = guarded_call(|| unsafe {
        let a = requests::Simplify::run_checked(|r| r.request = req.as_ptr().cast());
        let (match_idx_fn, args, inputcollid) = (a.function as u32, a.args, a.collation as u32);
        let cnst =
            crate::planner_maintenance::pg_syms::make_const(26, -1, 0, 4, analyzer_oid as usize, false, true).as_ptr();
        let new_args = lappend(list_copy(args.cast()), cnst.cast());
        makeFuncExpr(match_idx_fn, 16, new_args.cast(), 0, inputcollid, 0)
    })?;
    // SAFETY: `makeFuncExpr` returns a live `FuncExpr` node.
    unsafe { plan_live(out) }
}
pub(crate) fn support_make_index_cond_rs<'a>(req: PlanNode<'a>) -> Result<PlanNode<'a>, SiftError> {
    let out = guarded_call(|| unsafe {
        let a = requests::IndexCondition::run_checked(|r| r.request = req.as_ptr().cast());
        let op = make_opclause(a.operator as u32, 16, false, a.args.cast(), a.query.cast(), 0, a.collation as u32);
        lappend(ptr::null_mut(), op.cast())
    })?;
    // SAFETY: `lappend` returns a live `List` node.
    unsafe { plan_live(out) }
}
pub(crate) fn keyed_indexes_rs(
    root: PlanRoot<'_>,
    expr: Option<PlanNode<'_>>,
    oids_out: &mut [u32],
) -> Result<usize, SiftError> {
    let expr_p = expr.as_ptr().cast::<sift_abi::PgNode>();
    // SAFETY: `root` and `expr` are live nodes of the query being planned.
    let relation = guarded_call(|| unsafe {
        requests::KeyedRelation::run_checked(|r| {
            r.root = root.as_ptr().cast();
            r.expression = expr_p.cast();
        })
    })?;
    if !relation.valid {
        return Ok(0);
    }
    let table = OpenRel::open(relation.oid as u32, LockMode::ACCESS_SHARE)?;
    let mut count = 0;
    for oid in indexes_of(&table)? {
        let Some(index) = OpenRel::existing(oid, LockMode::ACCESS_SHARE)? else { continue };
        let info = index_info(&index)?;
        if !info.is_sift_am || !info.is_valid || info.has_pred {
            continue;
        }
        // SAFETY: the index is open, and has at most as many keys as there is room for.
        let is_key = guarded_call(|| unsafe {
            let mut keys = [0i32; 32];
            let expressions = requests::IndexKeys::run_checked(|r| {
                r.index = index.as_ptr().cast();
                r.keys = keys.as_mut_ptr().cast();
            });
            ChangeVarNodes(expressions.descriptor.cast(), 1, relation.relid as c_int, 0);
            crate::planner_maintenance::exports_plan::sift_key_is_whole(
                info.nkeyatts,
                keys.as_ptr(),
                expressions.descriptor.cast(),
                relation.relid as u32,
                expr_p,
            )
        })?;
        if is_key && count < oids_out.len() {
            oids_out[count] = oid;
            count += 1;
        }
    }
    Ok(count)
}
fn conjunct_matches_rs(n: Option<PlanNode<'_>>, varno: i64, functions: [sift_pg_base::sys::pg::Oid; 2]) -> bool {
    let Some(n) = n else {
        return false;
    };
    let n_p = n.as_ptr().cast();
    let mut a = unsafe { requests::Conjunction::run_checked(|r| r.node = n_p) };
    match a.kind {
        1 => unsafe { list_iter_ptr::<PgNode>(a.args.cast()) }
            .any(|elem| conjunct_matches_rs(unsafe { PlanNode::from_raw(elem.cast()) }, varno, functions)),
        2 => {
            if a.count == 1 {
                unsafe { set_opfuncid(n_p.cast()) };
                a.oid = unsafe { requests::Conjunction::run_checked(|r| r.node = n_p) }.oid;
            }
            if !functions.contains(&(a.oid as u32)) {
                return false;
            }
            let arg0 = unsafe { list_iter_ptr::<PgNode>(a.args.cast()) }.next().unwrap_or(ptr::null_mut());
            let vars = unsafe { pull_vars_of_level(arg0, 0) };
            let nv = unsafe { list_len(vars.cast()) };
            nv > 0 && unsafe { list_iter_ptr::<PgNode>(vars.cast()) }.all(|v| node_inspect(v).kind == varno)
        }
        _ => false,
    }
}
pub(crate) enum QuietCheck<'a> {
    Known(bool),
    Query(&'a [u8], u32),
}
pub(crate) fn call_quiet_check_rs<'a>(
    fid: u32,
    args: PlanList<'a>,
    query: Option<PlanQuery<'a>>,
) -> Result<QuietCheck<'a>, SiftError> {
    unsafe {
        guarded_call(|| {
            let a = requests::QuietCheck::run_checked(|r| {
                r.function = u64::from(fid);
                r.args = args.as_ptr().cast();
                r.query = query.map_or(ptr::null_mut(), |q| q.as_ptr().cast());
            });
            if a.kind == 1 {
                let (relid, inh, is_max, varno) = (a.function as u32, a.valid, a.flag, a.count);
                let quals = a.result;
                let functions = [a.oid as u32, a.value as u32];
                let mut ok = true;
                if inh {
                    let rels = find_all_inheritors(relid, ACCESS_SHARE_LOCK, ptr::null_mut());
                    if is_max && list_len(rels.cast()) > 1 {
                        ok = false;
                    }
                    for oid in list_iter_oid(rels.cast()) {
                        let rk = get_rel_relkind(oid) as u8;
                        if rk != b'r' && rk != b'm' && rk != b'p' {
                            ok = false;
                        }
                    }
                } else {
                    let rk = get_rel_relkind(relid) as u8;
                    if rk != b'r' && rk != b'm' && rk != b'p' {
                        ok = false;
                    }
                }
                return QuietCheck::Known(
                    ok && conjunct_matches_rs(PlanNode::from_raw(quals.cast()), varno, functions),
                );
            }
            if a.kind == 2 && !a.valid {
                let text = pg_detoast_datum_packed(sift_pg_sys::pg::DatumGetPointer(a.function as usize));
                return QuietCheck::Query(crate::dispatch::pos_text_slice(&*text.cast()), a.oid as u32);
            }
            QuietCheck::Known(a.kind == 2)
        })
    }
}
pub(crate) struct ParallelBuild<'a> {
    pub leader: &'a sift_abi::HostParallelLeader,
    pub shared: &'a BuildShare,
    pub context: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::ParallelContext>,
}
pub(crate) unsafe fn build_par_enter_setup_rs<'a>(
    heap: &'a HostRel,
    index: &HostRel,
    info: &sift_abi::PgIndexInfo,
    nworkers: c_int,
    scan_budget: usize,
    f21: bool,
    lay: &SiftBuildParLayoutC,
) -> Result<Option<ParallelBuild<'a>>, SiftError> {
    unsafe {
        guarded_call(|| {
            let concurrent = crate::index_access::host::build::bm25a_build_index_info_concurrent(info);
            let ldr = sift_par_enter(concurrent);
            let part_sz = unwrap_or_raise(partition_size());
            if !sift_par_setup(
                ldr,
                c"sift_build_worker".as_ptr(),
                nworkers,
                lay.shared_size,
                part_sz * (nworkers.max(0) as usize),
                ptr::null_mut(),
            ) {
                return None;
            }
            let init_a = requests::InitParallel::run_checked(|r| {
                r.heap = heap.as_ptr().cast();
                r.index = index.as_ptr().cast();
                r.leader = ldr.cast();
                r.layout = core::ptr::from_ref(lay).cast_mut().cast();
                r.budget = scan_budget as u64;
                r.concurrent = f21;
                r.leader_participates = concurrent;
            });
            sift_spool_arena_init(init_a.fileset.cast(), lay.spool_budget);
            unwrap_or_raise(requests::ParallelScan { heap: heap.as_ptr().cast(), scan: ldr.cast() }.invoke());
            if sift_par_launch(ldr, c"sift".as_ptr(), index.as_ptr(), nworkers, ptr::null_mut()) {
                Some(ParallelBuild {
                    leader: &*ldr,
                    shared: unwrap_or_raise(BuildShare::joined(init_a.shared.cast::<BuildShare>().as_ref())),
                    context: unwrap_or_raise(plan_live(init_a.scan)),
                })
            } else {
                None
            }
        })
    }
}
pub(crate) fn build_par_scan_end_rs(heap: &HostRel, concurrent: bool) -> Result<(usize, usize), SiftError> {
    unsafe {
        guarded_call(|| {
            let ldr = sift_par_enter(concurrent);
            let a = requests::ParallelSize::run_checked(|r| {
                r.heap = heap.as_ptr().cast();
                r.leader = ldr.cast();
            });
            sift_par_end(ldr);
            (a.size as usize, a.offset as usize)
        })
    }
}
