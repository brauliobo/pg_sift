#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggPgIn {
    pub typid: u32,
    pub scale: i32,
}
