//! Pure-Rust Vulkan compute bytecode operand table, register/slot renaming,
//! and 8-word instruction packing (`#![forbid(unsafe_code)]`).

use crate::vk_consts::{SIFT_VK_T_F64, SIFT_VK_T_I32, SIFT_VK_T_I64};
use crate::vk_types::SIFT_VK_ACT_WORDS;

pub const GPU_EMIT_MAX_OPS: usize = 64;
pub const GPU_EMIT_MAX_REGS: u32 = 16;
pub const GPU_EMIT_MAX_SLOTS: u32 = 32;
pub const GPU_EMIT_POOL_WORDS: usize = 16_384;

pub const SIFT_VK_ACT_MASK_NOT: u32 = 14;
pub const SIFT_VK_ACT_ACT_AND: u32 = 21;
pub const SIFT_VK_ACT_IN_SET: u32 = 40;
pub const SIFT_VK_T_NUM: u32 = 2;
pub const SIFT_VK_AK_COUNT: u8 = 1;
pub const SIFT_VK_AK_SUM_I: u8 = 2;

pub const EMIT_OPERANDS: [&[u8; 4]; 33] = [
    b"RC--", b"R---", b"R---", b"RR--", b"RRR-", b"RRR-", b"RRR-", b"RRR-", b"RR--", b"RR--",
    b"SRR-", b"SR--", b"SSS-", b"SSS-", b"SS--", b"SC--", b"S---", b"R---", b"RR--", b"RR-S",
    b"SA--", b"SAS-", b"SAS-", b"SAS-", b"SAR-", b"A---", b"RR--", b"RR--", b"RR--", b"SS-S",
    b"S---", b"SS--", b"SAS-",
];

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EmitRename {
    pub roff: u32,
    pub soff: u32,
    pub act: u32,
}

#[inline]
pub const fn rename_field(kind: u8, v: u32, m: &EmitRename) -> u32 {
    match kind {
        b'R' => m.roff + v,
        b'S' => {
            if v == 0 {
                0
            } else {
                m.soff + v
            }
        }
        b'A' => {
            if v == 0 {
                m.act
            } else {
                m.soff + v
            }
        }
        _ => v,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn encode_vk_op(
    ops: &mut [u32],
    nops: &mut u32,
    op: u32,
    ty: u32,
    tt: u32,
    fl: u32,
    dst: u32,
    a: u32,
    bb: u32,
    c: u32,
    act: u32,
    scale: i32,
    aux: i32,
    imm: i64,
) -> Option<usize> {
    if (*nops as usize) >= GPU_EMIT_MAX_OPS {
        return None;
    }
    let idx = (*nops as usize) * SIFT_VK_ACT_WORDS;
    *nops += 1;
    ops[idx] = op | (ty << 8) | (tt << 16) | (fl << 24);
    ops[idx + 1] = dst | (a << 8) | (bb << 16) | (c << 24);
    ops[idx + 2] = act | (((scale as u32) & 0xFFFF) << 8);
    ops[idx + 3] = aux as u32;
    ops[idx + 4] = imm as u64 as u32;
    ops[idx + 5] = ((imm as u64) >> 32) as u32;
    ops[idx + 6] = 0;
    ops[idx + 7] = 0;
    Some(idx)
}

#[inline]
pub const fn svec_type_to_vk(
    t: u32,
    svec_bool: u32,
    svec_i32: u32,
    svec_i64: u32,
    svec_num64: u32,
    svec_f64: u32,
) -> Option<u32> {
    if t == svec_bool || t == svec_i32 {
        Some(SIFT_VK_T_I32)
    } else if t == svec_i64 {
        Some(SIFT_VK_T_I64)
    } else if t == svec_num64 {
        Some(SIFT_VK_T_NUM)
    } else if t == svec_f64 {
        Some(SIFT_VK_T_F64)
    } else {
        None
    }
}
