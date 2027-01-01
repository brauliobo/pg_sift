//! "Sift Scope Scan": aggregates the rows of the members that the scope keys of a query have.
mod index_rows;
use super::*;
use crate::plan::fuse::show::{sift_agg_scope_show, sift_agg_scope_show_scan};
use crate::plan::group::driver::lifecycle::{group_finish_run, group_free_run, group_new_run, group_next_run};
use sift_abi::{HostRel, HostSnap, handles::SiftScopeRouter};
use sift_pg_agg_exec::abi::win_topn::{CSiftAggScanSrc, CSiftStoreOps};
use sift_pg_base::pg::{LockMode, OpenRel, RelFields, TableRel};

use crate::plan::node::misc::exec_reset_res;
use crate::plan::node::misc::sift_agg_exec_begin;
use crate::plan::qual::batch::qual_scankeys;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::exec;
use crate::plan::scope::pg::store;
use crate::plan::scope::plan_path::emit::parts_kept;
use core::ffi::CStr;
use core::ptr::NonNull;
use index_rows::GroupInput;
use sift_abi::{HostMemCtx, HostSlot, PgCustomScanState, PgExplainState, PgNode};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::custom_scan::{CustomNode, NodeScanMethods};
use sift_pg_base::pg::executor::{Child, Executor, ExprScope, ScanNode, Slot};
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_sys::pg::{self, TupleTableSlot};
use std::ffi::CString;

#[unsafe(no_mangle)]
pub static sift_agg_scope_scan_methods: NodeScanMethods = NodeScanMethods::new::<ScopeScan>();

const MULTI_PARTITION: &CStr = c"a scope scan of more than one partition runs in one process";
const NO_WORKERS: &CStr =
    c"PostgreSQL plans no workers for the statement or its table, or an expression it computes is not parallel safe";

/// The prices that the planner packed for one source.
#[derive(Clone, Copy, Debug)]
struct Prices {
    open: f64,
    body: f64,
    out: f64,
    pairs: f64,
    join: f64,
    parts: f64,
    part: f64,
}

impl Prices {
    fn read(prices: u64) -> Result<Self, SiftError> {
        let [open, body, out, pairs, join, parts, part] = [0, 1, 2, 3, 4, 5, 6].map(|at| price(prices, at));
        Ok(Self { open: open?, body: body?, out: out?, pairs: pairs?, join: join?, parts: parts?, part: part? })
    }
}

fn price(prices: u64, at: i32) -> Result<f64, SiftError> {
    let text = nodes::string_value(list_nth(prices, at)?)?;
    // SAFETY: the plan keeps the strings of its private data.
    let text = unsafe { crate::guard::cstr_or_empty(text.cast::<c_char>()) };
    Ok(text.parse().unwrap_or(0.0))
}

unsafe extern "C" {
    safe fn sift_ap_member_pairs_visit(err: &mut SiftErrBuf) -> SiftStatus;
}

/// What the plan says of a scope for `EXPLAIN`: `ScopeShow` of the C side.
#[repr(C)]
#[derive(Debug)]
struct ScopeShow {
    rel: *mut PgNode,
    spec: *const CScopeSpec,
    key: *mut PgNode,
    nkeys: i64,
    fallback: *const c_char,
}

/// What the plan says about one table or index with a scope, before it is opened.
#[derive(Clone, Copy, Debug)]
struct SourcePlan {
    spec: CScopeSpec,
    scan: NonNull<CSiftAggSpec>,
    prices: Prices,
    ops: &'static CSiftStoreOps,
}

impl SourcePlan {
    fn read(
        node: &PgCustomScanState,
        packed: PgListRef<'_, pg::Node>,
        scan: u64,
        prices: u64,
    ) -> Result<Self, SiftError> {
        let state = node.as_ptr().cast::<PgNode>();
        let missing = || SiftError::invariant("a scope scan has no source");
        let spec = crate::plan::pb::range_win::scope_spec_unpack_rs(packed)?;
        let params = crate::pg::node_ptr(exec::parameters(state)?);
        let scan: *mut CSiftAggSpec = crate::ile::host_spec::unpack_spec(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(crate::pg::node_ptr(scan).cast()) },
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(params.cast()) },
        )?
        .as_ptr()
        .cast();
        let scan = NonNull::new(scan).ok_or_else(missing)?;
        unsafe { pg_try_call(|| sift_agg_exec_begin(scan.as_ptr(), state.cast())) }?;
        let prices = Prices::read(prices)?;
        let ops = crate::plan::host::pg::store_ops(spec.relid.into(), spec.is_table)?;
        // SAFETY: the registered store owns its static operation table.
        let ops = unsafe { ops.cast::<CSiftStoreOps>().as_ref() }.ok_or_else(missing)?;
        Ok(Self { spec, scan, prices, ops })
    }

    fn scan(&self) -> &CSiftAggSpec {
        unsafe { self.scan.as_ref() }
    }

    fn unnests(&self) -> bool {
        unsafe { self.scan().ext.as_ref() }.is_some_and(|ext| ext.unnest)
    }

    /// The parts that a router keeps, all its parts, and the parts it reads.
    fn router_counts(&self, router: NonNull<SiftScopeRouter>) -> Result<store::RouterCounts, SiftError> {
        store::router_counts(ptr::from_ref(self.ops).cast(), router.as_ptr().cast())
    }
}

/// A source with its relations open and the conditions of the query on it.
#[derive(Debug)]
struct ScopeScanSource {
    plan: SourcePlan,
    scan: CSiftAggScanSrc,
}

impl ScopeScanSource {
    fn open(node: &PgCustomScanState, plan: SourcePlan) -> Result<Self, SiftError> {
        let spec = &plan.spec;
        let rel = OpenRel::<HostRel>::open(spec.relid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let mut scan = CSiftAggScanSrc::default();
        scan.spec = plan.scan.as_ptr().cast();
        scan.ops = plan.ops;
        // SAFETY: the unpacked plan and the scan keys live until the node ends.
        let (json, quals) = (plan.scan().jsonqual, plan.scan().indexqual);
        if spec.is_table {
            let memory = node.executor()?.memory().as_ptr();
            scan.quals = store::compile_quals_in(
                ptr::from_ref(plan.ops).cast(),
                rel.as_ptr().cast(),
                quals.cast(),
                json.cast(),
                memory.cast(),
            )?
            .cast();
            scan.heap = rel.into_raw();
        } else {
            let oid = rel.indexed_table().ok_or_else(|| SiftError::invariant("scope source is not an index"))?;
            let heap = OpenRel::<TableRel>::open(oid, LockMode::ACCESS_SHARE)?;
            let (keys, nkeys, runtime, nrt) = unsafe {
                qual_scankeys(
                    PgRef::from_raw(node.as_ptr().cast()),
                    PgListRef::from_raw(json.cast()),
                    PgRef::from_raw(rel.as_ptr().cast()),
                    PgListRef::from_raw(quals.cast()),
                    1,
                )
            }?;
            scan.keys = keys.as_ptr().cast();
            scan.nkeys = nkeys;
            scan.rtkeys = runtime.as_ptr().cast();
            scan.nrt = nrt;
            scan.heap = heap.into_raw();
            scan.index = rel.into_raw();
        }
        Ok(Self { plan, scan })
    }

    fn relation(&self) -> &HostRel {
        // SAFETY: open transfers each relation to the executor until end.
        unsafe { self.scan.index.as_ref().unwrap_or_else(|| &*self.scan.heap) }
    }

    fn enter(&self, node: &PgCustomScanState) -> Result<(), SiftError> {
        let is_table = self.plan.spec.is_table;
        let expressions = node.expressions()?.as_ptr().cast::<PgNode>();
        let rel = self.relation().as_ptr();
        crate::ile::keys_src::source_enter_impl(self.relation(), is_table, snapshot(node)?)?;
        if is_table {
            store::bind_quals(self.scan.ops.cast(), rel.cast(), self.scan.quals.cast(), expressions)?;
        } else if self.scan.nrt > 0 {
            exec::runtime_keys(expressions, self.scan.rtkeys.cast(), self.scan.nrt as u64)?;
        }
        Ok(())
    }

    fn close(self) {
        // SAFETY: end takes back exactly the opens given to this node. On abort PostgreSQL releases them.
        unsafe {
            drop(OpenRel::from_open(self.scan.heap));
            drop(OpenRel::from_open(self.scan.index));
        }
    }

    fn member_type(&self) -> Result<MemberType, SiftError> {
        let (oid, len, flags, _) =
            tail::relation_attr(self.relation().as_ptr().cast(), self.plan.spec.member_col as u64)?;
        Ok(MemberType { oid: oid as u32, len: len as i16, by_value: flags & 1 != 0, align: (flags >> 8) as u8 })
    }

    /// The number of distinct members in the table, or zero when nothing tells it.
    fn distinct_members(&self, heap_column: i16) -> Result<f64, SiftError> {
        let spec = &self.plan.spec;
        let [found, _, rows, distinct] =
            crate::plan::scope::pg::cat_ops::rel_card_view(spec.relid.into(), false, spec.member_col as u64, true)?;
        let distinct = f64::from_bits(distinct);
        if found != 0 && distinct > 0.0 {
            return Ok(distinct);
        }
        let heap = u64::from(unsafe { &*self.scan.heap }.oid());
        let (known, distinct, table_rows) =
            tail::column_statistics(heap, heap_column as u64, unsafe { PgRef::from_raw(self.scan.heap.cast()) })?;
        if known == 0 {
            return Ok(0.0);
        }
        let distinct = f64::from_bits(distinct);
        let rows = if found != 0 && rows > 0 { rows as f64 } else { f64::from_bits(table_rows) };
        Ok(if distinct < 0.0 { -distinct * rows.max(1.0) } else { distinct })
    }
}

#[derive(Clone, Copy, Debug)]
struct MemberType {
    oid: u32,
    len: i16,
    by_value: bool,
    align: u8,
}

/// The members of one key in one source, in the memory of the run.
#[derive(Clone, Copy, Debug)]
struct Members {
    arrays: CSiftScopeMembers,
    router: Option<NonNull<SiftScopeRouter>>,
}

impl Members {
    fn len(&self) -> usize {
        self.arrays.n as usize
    }

    /// Whether the members took more memory than a query may use, so only their number is known.
    const fn dropped(&self) -> bool {
        self.arrays.n > 0 && self.arrays.member.is_null()
    }

    fn values(&self) -> &[usize] {
        // SAFETY: the store filled both arrays with `n` values, in the memory of the run.
        unsafe { crate::guard::opt_slice(self.arrays.member, self.len()) }
    }

    /// How many keys each member has, or `None` when each has one.
    fn weights(&self) -> Option<&[u32]> {
        // SAFETY: as in `values`.
        (!self.arrays.nkeys.is_null()).then(|| unsafe { crate::guard::opt_slice(self.arrays.nkeys, self.len()) })
    }

    fn pairs(&self) -> i64 {
        member_pairs_count(self.arrays.n, self.weights())
    }

    fn array_bytes(&self, source: &ScopeScanSource) -> Result<usize, SiftError> {
        if self.arrays.member.is_null() {
            return Ok(0);
        }
        let column = source.plan.spec.member_col as u64;
        Ok(tail::member_array_bytes(
            source.relation().as_ptr().cast(),
            self.arrays.member.cast(),
            self.arrays.n.into(),
            column,
        )? as usize)
    }

    fn hash_filter(&self, source: &ScopeScanSource) -> Result<bool, SiftError> {
        let (is_table, held) = (source.plan.spec.is_table, !self.arrays.member.is_null());
        let max_bytes = exec::setup_costs()?.2 as usize;
        Ok(scan_use_hash_filter(is_table, source.plan.unnests(), held, self.array_bytes(source)?, max_bytes))
    }

    /// The slots of the hash table that weighs the rows, or zero when every row counts once.
    fn weight_slots(&self, source: &ScopeScanSource) -> Result<usize, SiftError> {
        let (spec, unnests) = (&source.plan.spec, source.plan.unnests());
        let slots =
            scan_weight_cap(self.arrays.n, spec.is_table, unnests, spec.once, self.hash_filter(source)?, self.pairs());
        Ok(slots as usize)
    }

    fn bytes(&self, source: &ScopeScanSource) -> Result<usize, SiftError> {
        let pairs = self.len() * (size_of::<u64>() + size_of::<u32>());
        if self.dropped() {
            return Ok(pairs);
        }
        let array = if source.member_type()?.by_value { 0 } else { self.array_bytes(source)? };
        Ok(pairs + array + self.weight_slots(source)? * size_of::<CSiftScopeMemberWeight>())
    }

    fn scan_price(&self, source: &ScopeScanSource, workers: i32, with_out: bool) -> Result<f64, SiftError> {
        let (plan, spec) = (&source.plan, &source.plan.spec);
        let (mut kept, mut total, mut routed_parts, mut distinct) = (0, 0, 0, 0.0);
        if let Some(router) = self.router {
            let counts = plan.router_counts(router)?;
            (kept, total, routed_parts) = (counts.kept, counts.total, counts.parts);
            if total > 0
                && !spec.is_table
                && store::lead_att(source.scan.ops.cast(), spec.relid.into(), false)? as i32 == spec.member_col
            {
                let column = source.relation().index_attno((spec.member_col - 1) as usize).unwrap_or(0);
                distinct = source.distinct_members(column)?;
            }
        }
        let flags = guc_snapshot()?.0;
        let Prices { open, body, out, parts, part, .. } = plan.prices;
        Ok(source_scan_price(
            self.arrays.n,
            self.router.is_some(),
            kept,
            total,
            routed_parts,
            parts,
            distinct,
            open,
            body,
            part,
            out,
            with_out,
            workers,
            spec.is_table,
            flags & 32 != 0,
            flags & 64 != 0,
            cost_snapshot()?.5,
        ))
    }
}

/// What the executions since the last rescan did.
#[derive(Debug)]
struct ScopeScanRun {
    memory: NonNull<HostMemCtx>,
    keys: Vec<u64>,
    /// One group per key, or a single one when the keys are counted together.
    groups: Vec<NonNull<CSiftAggGroup>>,
    at: usize,
    /// Why the join of the plan answers instead.
    join: Option<CString>,
    members: i64,
    /// The router of the first source, for the last key.
    router: Option<NonNull<SiftScopeRouter>>,
    workers: i32,
    serial_because: Option<CString>,
    stats: CSiftAggScanStats,
}

#[derive(Debug)]
pub(crate) struct ScopeScan {
    /// The partitions that the start of the query kept.
    sources: Vec<ScopeScanSource>,
    first: SourcePlan,
    key: exec::ScopeKey,
    key_type: u32,
    child: Child,
    workers: i32,
    serial_why: Option<&'static CStr>,
    run: Option<ScopeScanRun>,
}

fn snapshot(node: &PgCustomScanState) -> Result<&HostSnap, SiftError> {
    node.executor()?.snapshot().ok_or_else(|| SiftError::invariant("scope scan has no snapshot"))
}

impl ScopeScan {
    /// The distinct scope keys of the query, in order when they come from an array.
    fn keys(&self, node: &PgCustomScanState) -> Result<Vec<u64>, SiftError> {
        let (value, is_null, _) = self.key.evaluate(node.expressions()?)?;
        if is_null != 0 {
            return Ok(Vec::new());
        }
        if !self.first.spec.key_array {
            return Ok(vec![value]);
        }
        let key_type = u64::from(self.key_type);
        let data = unsafe { sift_pg_base::pg::planner::array_values(value as usize)? };
        let (values, nulls) = unsafe {
            (
                crate::guard::opt_slice(data.values, data.count as usize),
                crate::guard::opt_slice(data.nulls, data.count as usize),
            )
        };
        let mut keys: Vec<u64> =
            values.iter().zip(nulls).filter(|(_, null)| !**null).map(|(value, _)| *value as u64).collect();
        let compare = tail::type_operators(key_type, 0x40)?.2;
        let mut failed = None;
        sift_host::sort::sort_by(&mut keys[..], &mut |&a, &b| {
            if failed.is_some() {
                return core::cmp::Ordering::Equal;
            }
            scope_cmp(compare, a, b).map_or_else(
                |error| {
                    failed = Some(error);
                    core::cmp::Ordering::Equal
                },
                |order| order.cmp(&0),
            )
        });
        if let Some(error) = failed {
            return Err(error);
        }
        let mut distinct = Vec::with_capacity(keys.len());
        for key in keys {
            let repeats = match distinct.last() {
                Some(&last) => scope_cmp(compare, last, key)? == 0,
                None => false,
            };
            if !repeats {
                distinct.push(key);
            }
        }
        Ok(distinct)
    }

    fn start(&self, node: &PgCustomScanState) -> Result<ScopeScanRun, SiftError> {
        let query = node.executor()?.memory();
        query.switch(|| {
            let memory = query.child(c"sift agg scope groups")?;
            let mut run = ScopeScanRun {
                memory: NonNull::from(memory),
                keys: self.keys(node)?,
                groups: Vec::new(),
                at: 0,
                join: None,
                members: 0,
                router: None,
                workers: 0,
                serial_because: None,
                stats: FromZeros::new_zeroed(),
            };
            memory.switch(|| {
                self.sources.iter().try_for_each(|source| source.enter(node))?;
                let by_key = self.first.spec.by_key;
                if by_key && run.keys.len() > SCOPE_TOPK_MAX_KEYS as usize {
                    run.join = Some(c"the statement names too many scope keys".to_owned());
                } else if !by_key || !run.keys.is_empty() {
                    self.aggregate(node, &mut run, memory)?;
                }
                Ok(run)
            })
        })
    }

    /// The members of every key: all keys of the first source, then those of the next.
    fn members(&self, node: &PgCustomScanState, run: &ScopeScanRun, ngroups: usize) -> Result<Vec<Members>, SiftError> {
        let (cells, by_key) = (ngroups * self.sources.len(), self.first.spec.by_key);
        let mut arrays = vec![EMPTY_MEMBERS; cells];
        let mut routers = vec![ptr::null::<sift_abi::handles::SiftScopeRouter>(); cells];
        if !run.keys.is_empty() {
            let outputs = arrays.chunks_mut(ngroups).zip(routers.chunks_mut(ngroups));
            for (source, (arrays, routers)) in self.sources.iter().zip(outputs) {
                let scan = &source.scan;
                let spec = &source.plan.spec;
                let member = source.member_type()?.oid;
                let snap = snapshot(node)?.as_ptr();
                let read = store::scope_ops(Some(source.plan.ops))?
                    .key_members
                    .ok_or_else(|| SiftError::invariant("scope has no member reader"))?;
                // SAFETY: the two output chunks each have a cell per group, and the node holds the inputs open.
                guard(|| unsafe {
                    read(
                        scan.heap,
                        source.relation().as_ptr(),
                        spec.ord,
                        snap,
                        self.key_type,
                        run.keys.as_ptr().cast(),
                        run.keys.len() as i32,
                        member,
                        scan.keys,
                        scan.nkeys,
                        run.memory.as_ptr(),
                        by_key,
                        arrays.as_mut_ptr(),
                        routers.as_mut_ptr().cast(),
                    )
                })?;
            }
        }
        Ok(arrays
            .into_iter()
            .zip(routers)
            .map(|(arrays, router)| Members { arrays, router: NonNull::new(router.cast_mut()) })
            .collect())
    }

    /// Reads the members of the keys, then their rows, unless the join of the plan is cheaper.
    fn aggregate(
        &self,
        node: &PgCustomScanState,
        run: &mut ScopeScanRun,
        memory: McxtRef<'_>,
    ) -> Result<(), SiftError> {
        let by_key = self.first.spec.by_key;
        let (nkeys, ngroups) = (run.keys.len(), if by_key { run.keys.len() } else { 1 });
        let members = self.members(node, run, ngroups)?;
        let cell = |(at, members): (usize, &Members)| {
            let source = &self.sources[at / ngroups];
            call_host(|err| sift_ap_member_pairs_visit(err))?;
            Ok(ScanGroupCell {
                pairs: members.pairs(),
                bytes: members.bytes(source)?,
                price: members.scan_price(source, self.workers, !by_key)?,
                members_n: members.arrays.n,
                over_mem: members.dropped(),
            })
        };
        let cells = members.iter().enumerate().map(cell).collect::<Result<Vec<_>, SiftError>>()?;
        let work_mem = guc_snapshot()?.1.max(0) as usize * 1024;
        let Prices { join, pairs, out, .. } = self.first.prices;
        let (total, verdict) =
            eval_scan_groups(by_key, nkeys as i32, SCOPE_TOPK_MAX_KEYS, work_mem, join, pairs, out, &cells);
        run.members = total;
        run.router = members.get(ngroups - 1).and_then(|members| members.router);
        run.join = match verdict {
            ScanRunVerdict::ExceedsWorkMem => Some(c"the members of the scope keys exceed work_mem".to_owned()),
            ScanRunVerdict::JoinCheaper => {
                let plural = if nkeys == 1 { "" } else { "s" };
                CString::new(format!("join is cheaper for {nkeys} key{plural}")).ok()
            }
            ScanRunVerdict::RunScan | ScanRunVerdict::TooManyKeys => None,
        };
        if run.join.is_some() {
            return Ok(());
        }
        let columns = exec::slot_desc(node.slot()?.as_ptr().cast())?;
        for at in 0..ngroups {
            // SAFETY: the plan of the first source lives in the memory of the query, and the group in that of the run.
            let group =
                unsafe { group_new_run(&*self.first.scan.as_ptr().cast(), memory, PgRef::from_raw(columns), 0, true) }?;
            let group = NonNull::from_mut(unsafe { &mut *group.as_ptr() });
            run.groups.push(group);
            for (source, members) in self.sources.iter().zip(members.iter().skip(at).step_by(ngroups)) {
                if members.arrays.n > 0 {
                    self.fold(node, source, members, group, run)?;
                }
            }
            // SAFETY: the group was just made.
            node.executor()?.memory().switch(|| unsafe { group_finish_run(&mut *group.as_ptr()) })?;
        }
        Ok(())
    }

    /// Adds the rows of `members` in one source to `group`.
    fn fold(
        &self,
        node: &PgCustomScanState,
        source: &ScopeScanSource,
        members: &Members,
        group: NonNull<CSiftAggGroup>,
        run: &mut ScopeScanRun,
    ) -> Result<(), SiftError> {
        let (plan, spec, member) = (&source.plan, &source.plan.spec, source.member_type()?);
        let scale = if nodes::type_native(member.oid.into())? == 0 { SIFT_AGG_SCALE_DATUM } else { 0 };
        let mut weights = CSiftScopeWeights {
            col: plain_agg_col(spec.member_col, member.oid, scale),
            cmp: ptr::null_mut(),
            hash: ptr::null_mut(),
            entries: ptr::null_mut(),
            mask: 0,
            typlen: member.len,
            byval: member.by_value,
            sorted: ptr::null(),
            nsorted: 0,
        };
        let mut scan = plan.scan.as_ptr();
        let slots = members.weight_slots(source)?;
        if slots > 0 {
            if !member.by_value {
                let operators = tail::type_operators(member.oid.into(), 0xC0)?;
                (weights.cmp, weights.hash) = (u2p(operators.2), u2p(operators.3));
            }
            let bytes = slots * size_of::<CSiftScopeMemberWeight>();
            weights.entries =
                exec::huge_zero(unsafe { PgRef::from_raw(exec::current_context()?) }, bytes as u64)?.cast();
            weights.mask = (slots - 1) as u32;
            let entries = unsafe { sift_pg_base::guard::opt_slice_mut(weights.entries, slots) };
            let hash = unsafe { PgRef::from_raw(weights.hash.cast()) };
            let counts = members.weights().filter(|_| !spec.once);
            for (at, &value) in members.values().iter().enumerate() {
                let count = counts.map_or(1, |counts| counts[at]);
                let slot = weight_slot(hash, weights.cmp as u64, entries, value as u64)?;
                entries[slot] = CSiftScopeMemberWeight { member: value as u64, count, _pad: 0 };
            }
            let weighted = pg_alloc_typed::<CSiftAggSpec>(1, false)?;
            unsafe { weighted.write(CSiftAggSpec { scope_weights: &weights, ..*scan }) };
            scan = weighted;
        }
        let mut input = source.scan;
        input.spec = scan.cast();
        input.router = members.router.map_or(ptr::null(), |r| r.as_ptr());
        let snapshot = snapshot(node)?;
        let unnest = if plan.unnests() {
            Some(
                unsafe { plan.ops.jsonb.as_ref() }
                    .and_then(|ops| ops.unnest_run)
                    .ok_or_else(|| SiftError::invariant("scope source has no unnest operation"))?,
            )
        } else {
            None
        };
        let input = GroupInput { source: input, group, snapshot, unnest };
        if !spec.is_table {
            return source.add_index_rows(input, members, self.serial_why, run);
        }
        input.read(&mut run.stats)
    }

    fn stop(&mut self) -> Result<(), SiftError> {
        if let Some(run) = self.run.take() {
            for group in run.groups {
                // SAFETY: the run made the group, and only it holds it.
                unsafe { group_free_run(&mut *group.as_ptr()) }?;
            }
            // SAFETY: the run was the only user of its memory.
            unsafe { host_mcxt_delete(run.memory.as_ptr()) }?;
        }
        self.sources.iter().try_for_each(|source| exec_reset_res(Some(source.plan.scan())))
    }

    /// The next row of the join.
    fn next_of_join<'n>(&self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, SiftError> {
        let Some(row) = self.child.next()? else {
            return Ok(None);
        };
        let slot = node.slot()?;
        slot.copy_from(row)?;
        Ok(Some(slot))
    }
}

impl ScopeScanRun {
    /// The next row of the groups, with its scope key in the last column when the query groups by it.
    fn next<'n>(&mut self, node: &'n PgCustomScanState, by_key: bool) -> Result<Option<&'n HostSlot>, SiftError> {
        let slot = node.slot()?;
        slot.clear()?;
        node.expressions()?.row_memory().switch(|| {
            while let Some(&group) = self.groups.get(self.at) {
                let row = slot.as_ptr().cast::<TupleTableSlot>();
                // SAFETY: the slot has a cell for every column of the group, and the scope key is one more.
                let found = unsafe {
                    let (values, nulls) = ((*row).tts_values, (*row).tts_isnull);
                    let found = group_next_run(
                        &mut *group.as_ptr(),
                        crate::guard::opt_slice_mut(values.cast(), slot.column_count()),
                        crate::guard::opt_slice_mut(nulls, slot.column_count()),
                    )?;
                    if found && by_key {
                        let last = slot.column_count() - 1;
                        *values.add(last) = self.keys[self.at] as _;
                        *nulls.add(last) = false;
                    }
                    found
                };
                if found {
                    // SAFETY: every cell of the slot is filled, and the guard catches an error.
                    guard(|| unsafe { pg::ExecStoreVirtualTuple(row) })?;
                    return Ok(Some(slot));
                }
                self.at += 1;
            }
            Ok(None)
        })
    }
}

impl CustomNode for ScopeScan {
    const NODE_NAME: &'static CStr = c"Sift Scope Scan";

    fn begin(node: &PgCustomScanState, flags: i32) -> Result<Self, PgError> {
        let state = node.as_ptr().cast::<PgNode>();
        let private = p2u(node.plan().custom_private);
        let (scans, prices) = (list_nth(private, 1)?, list_nth(private, 2)?);
        let scopes = unsafe { PgListRef::<pg::Node>::from_raw(node.plan().custom_private) }
            .get(0)
            .and_then(|node| node.list())
            .unwrap_or_default();
        let packed =
            |at| scopes.get(at).and_then(|node| node.list()).ok_or_else(|| SiftError::invariant("missing scope spec"));
        let first_price = list_first(prices)?;
        let kept = unsafe { PgSet::from_raw(parts_kept(node.plan(), PgRef::from_raw(state.cast()), flags)?.cast()) };
        let mut sources = Vec::new();
        for at in 0..scopes.len() as i32 {
            if !kept.contains(at as u32) {
                continue;
            }
            let plan = SourcePlan::read(node, packed(at as usize)?, list_nth(scans, at)?, list_nth(prices, at)?)?;
            sources.push(ScopeScanSource::open(node, plan)?);
        }
        let first = match sources.first() {
            Some(source) => source.plan,
            None => SourcePlan::read(node, packed(0)?, list_first(scans)?, first_price)?,
        };
        let parallel_safe = nodes::integer_value(list_nth(first_price, 7)?)? != 0;
        let planned =
            if list_len(first_price)? > 8 { nodes::integer_value(list_nth(first_price, 8)?)? as i32 } else { 0 };
        let (reason, workers) = scan_begin_parallel_cfg(scopes.len() as i32, parallel_safe, planned);
        let serial_why = match reason {
            ScanSerialReason::ParallelOk => None,
            ScanSerialReason::MultiPartition => Some(MULTI_PARTITION),
            ScanSerialReason::NoWorkersPlanned => Some(NO_WORKERS),
        };
        let child = node.start_child(0, flags)?;
        (1..list_len(p2u(node.plan().custom_plans))? as usize)
            .try_for_each(|at| node.start_child(at, flags).map(drop))?;
        let key = unsafe { sift_pg_base::pg::borrow::PgListRef::<pg::Node>::from_raw(node.plan().custom_exprs) }
            .get(0)
            .ok_or_else(|| SiftError::invariant("scope scan has no key"))?;
        let key_type = expr_type_mod_coll(p2u(key.as_ptr()))?.0;
        let array = first.spec.key_array;
        Ok(Self {
            first,
            sources,
            key: exec::ScopeKey::init(key, node)?,
            key_type: if array { nodes::type_element(key_type.into())? as u32 } else { key_type },
            child,
            workers,
            serial_why,
            run: None,
        })
    }

    fn next<'n>(&'n mut self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, PgError> {
        if self.run.is_none() {
            self.run = Some(self.start(node)?);
        }
        let by_key = self.first.spec.by_key;
        Ok(match &mut self.run {
            Some(run) if run.join.is_none() => run.next(node, by_key)?,
            _ => self.next_of_join(node)?,
        })
    }

    fn rescan(&mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        Ok(self.stop()?)
    }

    fn end(mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        self.stop()?;
        self.sources.into_iter().for_each(ScopeScanSource::close);
        Ok(())
    }

    fn explain(
        &mut self,
        node: &PgCustomScanState,
        ancestors: Option<&pg::List>,
        out: &PgExplainState,
    ) -> Result<(), PgError> {
        let (spec, run) = (&self.first.spec, self.run.as_ref());
        let name = tail::relation_name(spec.relid.into())?.cast::<c_char>();
        // SAFETY: PostgreSQL returned null or the name as a string in the current memory.
        let name = if name.is_null() { c"" } else { unsafe { CStr::from_ptr(name) } };
        out.text(if spec.is_table { c"Table" } else { c"Index" }, name)?;
        if self.sources.len() != 1 {
            out.integer(c"Partitions Considered", self.sources.len() as i64)?;
        }
        let join = run.and_then(|run| run.join.as_deref());
        if let Some(source) = self.sources.first() {
            let show = ScopeShow {
                rel: source.relation().as_ptr().cast(),
                spec: &self.first.spec,
                key: crate::pg::node_ptr(list_first(p2u(node.plan().custom_exprs))?),
                nkeys: run.map_or(-1, |run| run.keys.len() as i64),
                fallback: join.map_or(ptr::null(), CStr::as_ptr),
            };
            let ancestors = ancestors.map_or(ptr::null(), ptr::from_ref);
            // SAFETY: the node, its ancestors and the state belong to the running EXPLAIN.
            unsafe {
                pg_try_call(|| {
                    sift_agg_scope_show(
                        (&raw const show).cast(),
                        node.as_ptr().cast(),
                        ancestors.cast(),
                        out.as_ptr().cast(),
                    )
                })
            }?;
        }
        out.text(c"Scope Source", if join.is_some() { c"Join" } else { c"Member scan" })?;
        let Some(run) = run.filter(|_| join.is_none()) else {
            return Ok(());
        };
        out.integer(c"Scope Members", run.members)?;
        if let Some(router) = run.router.filter(|_| self.sources.len() == 1) {
            let counts = self.first.router_counts(router)?;
            out.integer(c"Scope Granules Kept", counts.kept)?;
            out.integer(c"Scope Granules Total", counts.total)?;
        }
        let reason = run.serial_because.as_deref();
        Ok(sift_agg_scope_show_scan(&run.stats, run.workers, reason, self.first.unnests(), out)?)
    }
}
