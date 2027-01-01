use crate::win::datebin::CSiftWinxSpec;
use crate::win::stream_abi::CSiftWinFrame;
use core::ffi::c_int;
use sift_agg_exec::topn::tourn::TOURN_MAX_KEYS;
use sift_agg_exec::win::plan::{
    WinZoneEntry, win_parse_frame_options, win_tail_tie_first, winx_arg_oid_ok, winx_order_free, winx_value_oid_ok,
};
pub use sift_agg_exec::win_plan_exports_wire_types::{CSiftTournBound, CSiftWinZone};
/// C-ABI mirror of `SiftTopNWinRow` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTopNWinRow {
    pub key: [i64; TOURN_MAX_KEYS],
    pub tid: u64,
    pub part_slot: u32,
    pub local_g: u16,
    pub row_ord: u16,
    pub nulls: u8,
}
pub fn sift_win_tail_tie_first(raw: &[CSiftWinZone]) -> u32 {
    let entries: Vec<WinZoneEntry> = raw.iter().map(|z| WinZoneEntry { max: z.max, has_null: z.has_null }).collect();
    win_tail_tie_first(&entries)
}
pub fn sift_agg_winx_order_free(spec: &CSiftWinxSpec) -> bool {
    let kinds: Vec<u32> = spec.funcs.iter().map(|f| f.kind).collect();
    kinds.is_empty() || winx_order_free(spec.range_frame, &kinds)
}
pub use sift_agg_exec::win::plan::win_prefix_func_ok as sift_rs_win_prefix_func_ok;
pub fn sift_rs_winx_arg_oid_ok(oid: u32) -> bool {
    winx_arg_oid_ok(oid)
}
pub fn sift_rs_winx_value_oid_ok(oid: u32) -> bool {
    winx_value_oid_ok(oid)
}
pub fn sift_rs_win_parse_frame(
    opts: c_int,
    has_start_node: bool,
    start_const_ok: bool,
    start_const_val: i64,
    has_end_node: bool,
    end_const_ok: bool,
    end_const_val: i64,
) -> Option<(c_int, bool, CSiftWinFrame)> {
    let (range, has_frame, desc) = win_parse_frame_options(
        opts,
        has_start_node,
        start_const_ok,
        start_const_val,
        has_end_node,
        end_const_ok,
        end_const_val,
    )?;
    Some((
        range,
        has_frame,
        CSiftWinFrame {
            mode: desc.mode,
            start_kind: desc.start_kind,
            end_kind: desc.end_kind,
            start_off: desc.start_off,
            end_off: desc.end_off,
            exclude: desc.exclude,
        },
    ))
}
