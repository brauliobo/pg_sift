use core::ffi::c_int;
const EXEC_FLAG_REWIND: c_int = 0x0004;
const EXEC_FLAG_BACKWARD: c_int = 0x0008;
const EXEC_FLAG_MARK: c_int = 0x0010;
const SAFE_AGG_FNS: [u32; 78] = [
    2803, 2147, 2517, 2518, 2519, 3100, 3101, 3102, 3103, 3104, 2109, 2108, 2107, 2102, 2101, 2100, 2156, 2155, 2154,
    2714, 2713, 2712, 2726, 2725, 2724, 2150, 2149, 2148, 2643, 2642, 2641, 2720, 2719, 2718, 2335, 3538, 3545, 3984,
    2133, 2132, 2131, 2134, 2135, 2136, 2146, 2138, 2139, 2140, 2142, 2143, 2144, 2141, 2145, 2245, 2798, 3565, 4190,
    5100, 2117, 2116, 2115, 2118, 2119, 2120, 2130, 2122, 2123, 2124, 2126, 2127, 2128, 2125, 2129, 2244, 2797, 3564,
    4189, 5099,
];
const SAFE_WINFNS: [u32; 8] = [3106, 3107, 3108, 3109, 3110, 3111, 3112, 3113];
const WIDEN_F8_FNS: [u32; 4] = [235, 316, 482, 311];
pub extern "C" fn agg_eflags_rescannable(eflags: c_int) -> bool {
    (eflags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0
}
pub fn agg_fn_raises(fid: u32) -> bool {
    !SAFE_AGG_FNS.contains(&fid)
}
pub fn sift_rs_agg_winfunc_always_safe(fid: u32) -> bool {
    SAFE_WINFNS.contains(&fid)
}
pub fn sift_rs_agg_float8_widened_fn(fid: u32) -> bool {
    WIDEN_F8_FNS.contains(&fid)
}
