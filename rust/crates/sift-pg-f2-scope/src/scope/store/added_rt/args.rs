use super::*;

pub(crate) struct SiftF2bHookDeltaKeyCtxArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) sc_ptr: *mut CScopeHandle,
    pub(crate) key: i64,
    pub(crate) sh: *mut CSiftScopeShape,
    pub(crate) ue: &'a0 mut bool,
    pub(crate) ch: &'a1 mut *const i64,
    pub(crate) nch: &'a2 mut u32,
    pub(crate) ha: &'a3 mut bool,
    pub(crate) hr: &'a4 mut bool,
    pub(crate) rb: *mut SiftScopeL2RootC,
    pub(crate) err: &'a5 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookDeltaKeyCubeUnchangedArgs<'a0, 'a1, 'a2> {
    pub(crate) ex: &'a0 mut bool,
    pub(crate) have: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookDeltaKeyCubeChangedArgs<'a0, 'a1, 'a2> {
    pub(crate) nch: u32,
    pub(crate) out_ptr: *mut c_void,
    pub(crate) ex: &'a0 mut bool,
    pub(crate) have: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookDeltaSliceCubeArgs<'a0, 'a1> {
    pub(crate) sc_ptr: *mut CScopeHandle,
    pub(crate) key: i64,
    pub(crate) q_ptr: *const CSiftScopeQueryNeeds,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) out_ptr: *mut SiftScopeCubeAccC,
    pub(crate) has: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookDeltaRangeMetaInfoArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
> {
    pub(crate) sc_ptr: *const CScopeHandle,
    pub(crate) ue: &'a0 mut bool,
    pub(crate) tl: &'a1 mut i32,
    pub(crate) hdb: &'a2 mut bool,
    pub(crate) wdd: &'a3 mut bool,
    pub(crate) nch: &'a4 mut u32,
    pub(crate) nse: &'a5 mut bool,
    pub(crate) ad: &'a6 mut bool,
    pub(crate) hly: &'a7 mut bool,
    pub(crate) hex: &'a8 mut bool,
    pub(crate) ha: &'a9 mut bool,
}

pub(crate) struct SiftF2bHookDeltaReadPeriodCubeArgs<'a0, 'a1> {
    pub(crate) sc_ptr: *mut CScopeHandle,
    pub(crate) kind: i32,
    pub(crate) rb: *const SiftScopeL2RootC,
    pub(crate) ord: u32,
    pub(crate) a: i32,
    pub(crate) b: i32,
    pub(crate) need: super::super::hot_cache::CSiftScopeNeedMask,
    pub(crate) ue: bool,
    pub(crate) hex: bool,
    pub(crate) out_ptr: *mut SiftScopeCubeAccC,
    pub(crate) have: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookDeltaEmDayPresenceArgs<'a0, 'a1, 'a2> {
    pub(crate) sc_ptr: *const CScopeHandle,
    pub(crate) eid: i64,
    pub(crate) d0: i32,
    pub(crate) d1: i32,
    pub(crate) ue: bool,
    pub(crate) mm: CSiftMeasMask,
    pub(crate) ar: &'a0 mut bool,
    pub(crate) pr: *mut CSiftMeasMask,
    pub(crate) sk: *mut CSiftMeasMask,
    pub(crate) un: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookAddedKeysetInfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) p_ptr: *const CScopeParts,
    pub(crate) f: *const c_void,
    pub(crate) nk: &'a0 mut i32,
    pub(crate) kc0: &'a1 mut i32,
    pub(crate) tl: &'a2 mut i32,
    pub(crate) tu: &'a3 mut i64,
    pub(crate) ml: &'a4 mut i32,
    pub(crate) sp: &'a5 mut CSiftScopeSpan,
    pub(crate) cmp: &'a6 mut bool,
}

pub(crate) struct SiftF2bHookAddedKeysetTimeArgs<'a0, 'a1> {
    pub(crate) p_ptr: *mut CScopeParts,
    pub(crate) f: *const c_void,
    pub(crate) tl: i32,
    pub(crate) hlo: bool,
    pub(crate) lo: i64,
    pub(crate) hhi: bool,
    pub(crate) hi: i64,
    pub(crate) ks: *mut c_void,
    pub(crate) ok: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookAddedKeysetMemberApplyArgs<'a0, 'a1> {
    pub(crate) p_ptr: *mut CScopeParts,
    pub(crate) f: *const c_void,
    pub(crate) ml: i32,
    pub(crate) use_in: bool,
    pub(crate) vals: *const i64,
    pub(crate) nvals: u32,
    pub(crate) lo: i64,
    pub(crate) hi: i64,
    pub(crate) ks: *mut c_void,
    pub(crate) any: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}

pub(crate) struct SiftF2bHookAddedTopRingInfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) p: &'a0 CScopeParts,
    pub(crate) ring: i32,
    pub(crate) nr: &'a1 mut i32,
    pub(crate) v: &'a2 mut *const i64,
    pub(crate) vn: &'a3 mut *const u8,
    pub(crate) rf: &'a4 mut *const u32,
    pub(crate) src: &'a5 mut *const u32,
    pub(crate) g: &'a6 mut *const u32,
    pub(crate) row: &'a7 mut *const u32,
}

pub(crate) struct SiftF2bHookAddedCellsGroupArgs<'a0> {
    pub(crate) p_ptr: *mut crate::scope::store::structs::CScopeParts,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) out_cx: *mut HostMemCtx,
    pub(crate) grp: *const *const CSiftF2ScopeAdded,
    pub(crate) cnt: i32,
    pub(crate) rows: *const CSiftF2ScopeAdded,
    pub(crate) as_rows: *const CSiftScopeNewest,
    pub(crate) leaves: *const i32,
    pub(crate) nl: i32,
    pub(crate) cells: *mut CSiftF2ScopeCell,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
