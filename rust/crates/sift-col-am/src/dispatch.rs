#![forbid(unsafe_code)]

//! Format-agnostic `sift_col` Index AM router, quarantine guard, `format1_only()`
//! auto-routing, and PG18+ CompareType / Strategy translation tables
//! (`src/col/am/{am.c,format_ops.h}`).

use sift_abi::SiftStatus;
use sift_col_api::{COL_STRAT_ARRAY_OVERLAP, HostRelId, SIFT_COL_MAX_COLS, SIFT_F2_MAX_COLS};
use sift_f2_wire::caps::SIFT_FORMAT2_MAJOR;
use sift_host::SiftError;
use sift_quarantine::{QuarGuardDecision, QuarKey, QuarSkip, evaluate_guard};

/// Format major 1 constant (`SIFT_FORMAT_MAJOR`).
pub const SIFT_FORMAT1_MAJOR: u16 = 1;
/// Re-export of Format major 2 constant (`SIFT_FORMAT2_MAJOR`).
pub const SIFT_FORMAT2_MAJOR_ID: u16 = SIFT_FORMAT2_MAJOR;

/// Supported on-disk format majors for `sift_col` indexes.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum FormatMajor {
    F1 = 1,
    #[default]
    F2 = 2,
}

impl FormatMajor {
    #[inline]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Resolves a numeric format major or raises `ERRCODE_FEATURE_NOT_SUPPORTED`
    /// (`sift_col_ops_of_major` in `src/col/am/am.c`).
    pub fn from_u16(major: u16) -> Result<Self, SiftError> {
        match major {
            1 => Ok(Self::F1),
            2 => Ok(Self::F2),
            _ => Err(SiftError::unsupported(
                format!("sift_col has no engine for format major {major}"),
                "Install the pg_sift release that wrote the index, or REINDEX it.",
            )),
        }
    }

    #[inline]
    pub const fn name(self) -> &'static str {
        match self {
            Self::F1 => "format1",
            Self::F2 => "format2",
        }
    }

    #[inline]
    pub const fn max_leaves(self) -> usize {
        match self {
            Self::F1 => SIFT_COL_MAX_COLS,
            Self::F2 => SIFT_F2_MAX_COLS,
        }
    }

    /// Format 2 tracks row addresses directly via one trigger for UPDATE/DELETE;
    /// Format 1 tracks by row key column or `ctid` (`SiftColFormatOps.tracks_addresses`).
    #[inline]
    pub const fn tracks_addresses(self) -> bool {
        matches!(self, Self::F2)
    }

    /// Format 2 infers JSONB paths on build when `paths` is unset/bare `auto`.
    #[inline]
    pub const fn infer_paths(self) -> bool {
        matches!(self, Self::F2)
    }
}

/// PostgreSQL 18+ `CompareType` values mapped to btree strategy numbers 1..=5.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CompareType {
    Invalid = 0,
    Lt = 1,
    Le = 2,
    Eq = 3,
    Ge = 4,
    Gt = 5,
}

/// Translates a `sift_col` btree strategy number (`1..=5`) to PG18+ `CompareType`
/// (`col_translatestrategy` in `src/col/am/am.c`).
#[inline]
pub const fn translate_strategy(strategy: u16) -> CompareType {
    match strategy {
        1 => CompareType::Lt,
        2 => CompareType::Le,
        3 => CompareType::Eq,
        4 => CompareType::Ge,
        5 => CompareType::Gt,
        _ => CompareType::Invalid,
    }
}

/// Translates a PG18+ `CompareType` back to a `sift_col` btree strategy number
/// (`col_translatecmptype` in `src/col/am/am.c`).
#[inline]
pub const fn translate_cmptype(cmptype: CompareType) -> Option<u16> {
    match cmptype {
        CompareType::Lt => Some(1),
        CompareType::Le => Some(2),
        CompareType::Eq => Some(3),
        CompareType::Ge => Some(4),
        CompareType::Gt => Some(5),
        CompareType::Invalid => None,
    }
}

/// Returns whether `sift_col` advertises `amcanorder` (`offers_order` in `am.c`).
#[inline]
pub const fn offers_order(creating_extension: bool, has_default_opclass: bool) -> bool {
    !creating_extension && has_default_opclass
}

/// Static capabilities advertised by `sift_col_handler`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AmCapabilities {
    pub amstrategies: u16,
    pub amsupport: u16,
    pub amsearcharray: bool,
    pub amsearchnulls: bool,
    pub amcaninclude: bool,
    pub amcanunique: bool,
    pub amcanorder: bool,
    pub amconsistentordering: bool,
    pub amcanbackward: bool,
}

impl AmCapabilities {
    pub const fn for_handler(creating_extension: bool, has_default_opclass: bool) -> Self {
        let can_order = offers_order(creating_extension, has_default_opclass);
        Self {
            amstrategies: COL_STRAT_ARRAY_OVERLAP,
            amsupport: 1,
            amsearcharray: true,
            amsearchnulls: true,
            amcaninclude: true,
            amcanunique: true,
            amcanorder: can_order,
            amconsistentordering: can_order,
            amcanbackward: false,
        }
    }
}

/// ACL level required by a `SIFT_SQL_*` index function (`require_acl` in `sql_dispatch.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SqlAcl {
    Inspect,
    Maintain,
}

/// Inspection and maintenance SQL functions routed by index format (`SiftColSqlFn`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftColSqlFn {
    Space = 0,
    Extents = 1,
    ShrinkHistory = 2,
    IndexInfo = 3,
    Segments = 4,
    Leaves = 5,
    Sections = 6,
    Verify = 7,
    Maintain = 8,
    MaintenanceDue = 9,
    MaintenanceStatus = 10,
    Tracking = 11,
    WorkerState = 12,
    WorkerHistory = 13,
    Refresh = 14,
    Clustering = 15,
    Choices = 16,
}

impl SiftColSqlFn {
    #[inline]
    pub const fn required_acl(self) -> SqlAcl {
        match self {
            Self::Verify | Self::Maintain | Self::Refresh => SqlAcl::Maintain,
            _ => SqlAcl::Inspect,
        }
    }

    #[inline]
    pub const fn uses_stored_dispatch(self) -> bool {
        matches!(self, Self::Choices | Self::WorkerHistory)
    }

    #[inline]
    pub const fn conditional_lock(self) -> bool {
        matches!(self, Self::WorkerHistory)
    }
}

/// Summary of an index build result (`IndexBuildResult`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct IndexBuildStats {
    pub heap_tuples: f64,
    pub index_tuples: f64,
    pub format_major: FormatMajor,
}

/// Summary of a bulk-delete / vacuum-cleanup pass (`IndexBulkDeleteResult`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct VacuumStats {
    pub num_pages: u32,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
    pub skipped_quarantine: bool,
}

/// Planner cost estimate output (`amcostestimate`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CostEstimate {
    pub startup: f64,
    pub total: f64,
    pub selectivity: f64,
    pub correlation: f64,
    pub pages: f64,
    pub quarantined: bool,
}

/// Inputs to `amcostestimate`.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CostRequest {
    pub index_pages: u32,
    pub loop_count: f64,
    pub has_pathkeys: bool,
}

/// Opaque scan handle tagged with its owning format major (`SiftColScanHeader`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ScanHandle {
    pub major: FormatMajor,
    pub scan_id: u64,
}

/// Descriptor identifying an open `sift_col` index passed to the router.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct IndexTarget {
    pub index_oid: HostRelId,
    pub heap_oid: HostRelId,
    pub file_key: QuarKey,
    pub cached_major: Option<FormatMajor>,
}

/// Inputs governing `format1_only()` build auto-routing (`am.c` + `conn_route.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BuildRoutingContext {
    /// Explicit `format` reloption if set.
    pub requested_format: Option<FormatMajor>,
    /// True when `track_changes = 'ctid'` and `connect = 'off'` (scope journal).
    pub is_scope_journal: bool,
    /// True when a connected child index uses Format 1.
    pub has_f1_child: bool,
    /// True when the origin index being replaced has Format 1 scope users.
    pub has_f1_scope_users: bool,
    /// True when any parent index named in `connect` uses Format 1.
    pub has_f1_parent: bool,
    /// True during `REINDEX CONCURRENTLY` of an existing origin index.
    pub is_concurrent_reindex: bool,
}

/// Returns `true` when a new `sift_col` index build must stay in Format 1
/// (`format1_only` in `src/col/am/am.c`).
#[inline]
pub const fn format1_only(ctx: &BuildRoutingContext) -> bool {
    if let Some(FormatMajor::F1) = ctx.requested_format {
        return true;
    }
    ctx.is_scope_journal || ctx.has_f1_child || ctx.has_f1_scope_users || ctx.has_f1_parent
}

/// Quarantine lookup + Block 0 format resolver abstraction used by [`ColAmRouter`].
pub trait IndexFormatSource {
    /// Checks quarantine status purely from in-memory registry/cache WITHOUT reading Block 0.
    fn is_quarantined(&self, target: &IndexTarget) -> bool;

    /// Reads Block 0 metapage to resolve the on-disk format major.
    /// Must NEVER be called for an index where `is_quarantined()` is true.
    fn peek_block0_major(&self, target: &IndexTarget) -> Result<FormatMajor, SiftError>;
}

/// Format-specific AM provider trait (`SiftColFormatOps` in `src/col/am/format_ops.h`).
pub trait ColFormatOps {
    fn major(&self) -> FormatMajor;
    fn first_build_phase(&self) -> i64;
    fn build(
        &mut self,
        target: &IndexTarget,
        concurrent: bool,
    ) -> Result<IndexBuildStats, SiftError>;
    fn build_empty(&mut self, target: &IndexTarget) -> Result<(), SiftError>;
    fn build_phase_name(&self, phase: i64) -> &'static str;
    fn insert(&mut self, target: &IndexTarget, tid: u64) -> Result<bool, SiftError>;
    fn bulk_delete(
        &mut self,
        target: &IndexTarget,
        stats: Option<VacuumStats>,
    ) -> Result<VacuumStats, SiftError>;
    fn vacuum_cleanup(
        &mut self,
        target: &IndexTarget,
        stats: Option<VacuumStats>,
    ) -> Result<VacuumStats, SiftError>;
    fn cost_estimate(&self, target: &IndexTarget, req: &CostRequest) -> CostEstimate;
    fn begin_scan(
        &mut self,
        target: &IndexTarget,
        nkeys: usize,
        norderbys: usize,
    ) -> Result<ScanHandle, SiftError>;
    fn rescan(&mut self, scan: ScanHandle, nkeys: usize, norderbys: usize)
    -> Result<(), SiftError>;
    fn get_bitmap(&mut self, scan: ScanHandle) -> Result<i64, SiftError>;
    fn get_tuple(&mut self, scan: ScanHandle, forward: bool) -> Result<Option<u64>, SiftError>;
    fn end_scan(&mut self, scan: ScanHandle) -> Result<(), SiftError>;
    fn can_return(&self, target: &IndexTarget, attno: i16) -> bool;
    fn flush_held(&mut self);
    fn sql_dispatch(
        &mut self,
        target: &IndexTarget,
        sql_fn: SiftColSqlFn,
    ) -> Result<String, SiftError>;
}

/// Format-agnostic `sift_col` Index AM router dispatching Format 1 and Format 2
/// providers with quarantine short-circuiting prior to Block 0 reads.
#[derive(Debug)]
pub struct ColAmRouter<F1, F2> {
    f1: F1,
    f2: F2,
    default_new_major: FormatMajor,
    format_override: Vec<FormatMajor>,
}

impl<F1: ColFormatOps, F2: ColFormatOps> ColAmRouter<F1, F2> {
    pub const fn new(f1: F1, f2: F2, default_new_major: FormatMajor) -> Self {
        Self {
            f1,
            f2,
            default_new_major,
            format_override: Vec::new(),
        }
    }

    pub const fn f1(&self) -> &F1 {
        &self.f1
    }

    pub const fn f2(&self) -> &F2 {
        &self.f2
    }

    pub fn f1_mut(&mut self) -> &mut F1 {
        &mut self.f1
    }

    pub fn f2_mut(&mut self) -> &mut F2 {
        &mut self.f2
    }

    pub fn push_new_format(&mut self, major: FormatMajor) {
        self.format_override.push(major);
    }

    pub fn pop_new_format(&mut self) {
        let _ = self.format_override.pop();
    }

    /// Format major used for newly built indexes (`sift_col_ops_for_build`).
    pub fn build_major(&self) -> FormatMajor {
        self.format_override
            .last()
            .copied()
            .unwrap_or(self.default_new_major)
    }

    /// Resolves the format major for an existing non-quarantined index.
    pub fn resolve_major<S: IndexFormatSource>(
        &self,
        src: &S,
        target: &IndexTarget,
    ) -> Result<FormatMajor, SiftError> {
        if let Some(major) = target.cached_major {
            return Ok(major);
        }
        src.peek_block0_major(target)
    }

    /// Evaluates the quarantine guard BEFORE any Block 0 read.
    fn check_quarantine<S: IndexFormatSource>(
        src: &S,
        target: &IndexTarget,
        kind: QuarSkip,
    ) -> QuarGuardDecision {
        let known_out = src.is_quarantined(target);
        evaluate_guard(known_out, false, kind)
    }

    fn with_build_major<T>(
        &mut self,
        ctx: &BuildRoutingContext,
        f: impl FnOnce(&mut Self, FormatMajor) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let forced = if format1_only(ctx) {
            Some(FormatMajor::F1)
        } else {
            ctx.requested_format
        };
        if let Some(m) = forced {
            self.push_new_format(m);
        }
        let major = self.build_major();
        let res = f(self, major);
        if forced.is_some() {
            self.pop_new_format();
        }
        res
    }

    /// Routes `ambuild` with `format1_only()` auto-routing (`route_ambuild`).
    pub fn build(
        &mut self,
        target: &IndexTarget,
        ctx: &BuildRoutingContext,
    ) -> Result<IndexBuildStats, SiftError> {
        self.with_build_major(ctx, |this, major| match major {
            FormatMajor::F1 => this.f1.build(target, ctx.is_concurrent_reindex),
            FormatMajor::F2 => this.f2.build(target, ctx.is_concurrent_reindex),
        })
    }

    /// Routes `ambuildempty` with `format1_only()` auto-routing (`route_ambuildempty`).
    pub fn build_empty(
        &mut self,
        target: &IndexTarget,
        ctx: &BuildRoutingContext,
    ) -> Result<(), SiftError> {
        self.with_build_major(ctx, |this, major| match major {
            FormatMajor::F1 => this.f1.build_empty(target),
            FormatMajor::F2 => this.f2.build_empty(target),
        })
    }

    /// Routes `aminsert`, short-circuiting quarantined indexes BEFORE Block 0 read.
    pub fn insert<S: IndexFormatSource>(
        &mut self,
        src: &S,
        target: &IndexTarget,
        tid: u64,
    ) -> Result<bool, SiftError> {
        if Self::check_quarantine(src, target, QuarSkip::Write) != QuarGuardDecision::Proceed {
            return Ok(false);
        }
        match self.resolve_major(src, target)? {
            FormatMajor::F1 => self.f1.insert(target, tid),
            FormatMajor::F2 => self.f2.insert(target, tid),
        }
    }

    /// Routes `ambulkdelete`, short-circuiting quarantined indexes BEFORE Block 0 read.
    pub fn bulk_delete<S: IndexFormatSource>(
        &mut self,
        src: &S,
        target: &IndexTarget,
        stats: Option<VacuumStats>,
    ) -> Result<VacuumStats, SiftError> {
        if Self::check_quarantine(src, target, QuarSkip::Vacuum) != QuarGuardDecision::Proceed {
            let mut st = stats.unwrap_or_default();
            st.skipped_quarantine = true;
            return Ok(st);
        }
        match self.resolve_major(src, target)? {
            FormatMajor::F1 => self.f1.bulk_delete(target, stats),
            FormatMajor::F2 => self.f2.bulk_delete(target, stats),
        }
    }

    /// Routes `amvacuumcleanup`, short-circuiting quarantined indexes BEFORE Block 0 read.
    pub fn vacuum_cleanup<S: IndexFormatSource>(
        &mut self,
        src: &S,
        target: &IndexTarget,
        stats: Option<VacuumStats>,
    ) -> Result<VacuumStats, SiftError> {
        if Self::check_quarantine(src, target, QuarSkip::Vacuum) != QuarGuardDecision::Proceed {
            let mut st = stats.unwrap_or_default();
            st.skipped_quarantine = true;
            return Ok(st);
        }
        match self.resolve_major(src, target)? {
            FormatMajor::F1 => self.f1.vacuum_cleanup(target, stats),
            FormatMajor::F2 => self.f2.vacuum_cleanup(target, stats),
        }
    }

    /// Routes `amcostestimate`, returning infinite penalty cost when quarantined
    /// (without reading Block 0) and zeroing `correlation` for unordered scans.
    pub fn cost_estimate<S: IndexFormatSource>(
        &self,
        src: &S,
        target: &IndexTarget,
        req: &CostRequest,
    ) -> Result<CostEstimate, SiftError> {
        if src.is_quarantined(target) {
            return Ok(CostEstimate {
                startup: 1.0e10,
                total: 1.0e10,
                selectivity: 1.0,
                correlation: 0.0,
                pages: f64::from(req.index_pages),
                quarantined: true,
            });
        }
        let mut est = match self.resolve_major(src, target)? {
            FormatMajor::F1 => self.f1.cost_estimate(target, req),
            FormatMajor::F2 => self.f2.cost_estimate(target, req),
        };
        if !req.has_pathkeys {
            est.correlation = 0.0;
        }
        Ok(est)
    }

    /// Routes `ambeginscan`, refusing quarantined indexes with serialization retry
    /// (SQLSTATE `40001`) BEFORE reading Block 0.
    pub fn begin_scan<S: IndexFormatSource>(
        &mut self,
        src: &S,
        target: &IndexTarget,
        nkeys: usize,
        norderbys: usize,
    ) -> Result<ScanHandle, SiftError> {
        if Self::check_quarantine(src, target, QuarSkip::Scan)
            == QuarGuardDecision::RefuseScanRetry40001
        {
            return Err(SiftError::Serialization {
                msg: format!(
                    "sift_col index {} is quarantined; retry statement to replan without it (status {:?})",
                    target.index_oid.0,
                    SiftStatus::ErrSerialization
                ),
            });
        }
        match self.resolve_major(src, target)? {
            FormatMajor::F1 => self.f1.begin_scan(target, nkeys, norderbys),
            FormatMajor::F2 => self.f2.begin_scan(target, nkeys, norderbys),
        }
    }

    pub fn rescan(
        &mut self,
        scan: ScanHandle,
        nkeys: usize,
        norderbys: usize,
    ) -> Result<(), SiftError> {
        match scan.major {
            FormatMajor::F1 => self.f1.rescan(scan, nkeys, norderbys),
            FormatMajor::F2 => self.f2.rescan(scan, nkeys, norderbys),
        }
    }

    pub fn get_bitmap(&mut self, scan: ScanHandle) -> Result<i64, SiftError> {
        match scan.major {
            FormatMajor::F1 => self.f1.get_bitmap(scan),
            FormatMajor::F2 => self.f2.get_bitmap(scan),
        }
    }

    pub fn get_tuple(&mut self, scan: ScanHandle, forward: bool) -> Result<Option<u64>, SiftError> {
        match scan.major {
            FormatMajor::F1 => self.f1.get_tuple(scan, forward),
            FormatMajor::F2 => self.f2.get_tuple(scan, forward),
        }
    }

    pub fn end_scan(&mut self, scan: ScanHandle) -> Result<(), SiftError> {
        match scan.major {
            FormatMajor::F1 => self.f1.end_scan(scan),
            FormatMajor::F2 => self.f2.end_scan(scan),
        }
    }

    /// Routes `amcanreturn`, returning `false` for quarantined indexes BEFORE Block 0 read.
    pub fn can_return<S: IndexFormatSource>(
        &self,
        src: &S,
        target: &IndexTarget,
        attno: i16,
    ) -> Result<bool, SiftError> {
        if src.is_quarantined(target) {
            return Ok(false);
        }
        Ok(match self.resolve_major(src, target)? {
            FormatMajor::F1 => self.f1.can_return(target, attno),
            FormatMajor::F2 => self.f2.can_return(target, attno),
        })
    }

    /// Resolves `ambuildphasename` from highest format major downward (`route_ambuildphasename`).
    pub fn build_phase_name(&self, phase: i64) -> Result<&'static str, SiftError> {
        if phase >= self.f2.first_build_phase() {
            Ok(self.f2.build_phase_name(phase))
        } else if phase >= self.f1.first_build_phase() {
            Ok(self.f1.build_phase_name(phase))
        } else {
            Err(SiftError::InvalidParam {
                msg: format!("unknown sift_col build phase {phase}"),
            })
        }
    }

    /// Flushes held rows across every registered format (`sift_col_flush_held`).
    pub fn flush_held(&mut self) {
        self.f1.flush_held();
        self.f2.flush_held();
    }

    /// Dispatches a `SIFT_SQL_*` inspection/maintenance call to the owning format.
    pub fn dispatch_sql(
        &mut self,
        major: FormatMajor,
        target: &IndexTarget,
        sql_fn: SiftColSqlFn,
    ) -> Result<String, SiftError> {
        match major {
            FormatMajor::F1 => self.f1.sql_dispatch(target, sql_fn),
            FormatMajor::F2 => self.f2.sql_dispatch(target, sql_fn),
        }
    }
}
