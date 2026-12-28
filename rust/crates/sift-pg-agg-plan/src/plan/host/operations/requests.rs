use core::ffi::c_void;
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApStarPlan {
    pub plan: *mut u8,
    pub input: *mut u8,
    pub expression: *mut sift_abi::PgNode,
    pub target: *mut sift_abi::PgNode,
    pub relation: *mut sift_abi::HostRel,
    pub reserved_pointers: [*mut c_void; 3],
    pub action: u64,
    pub value: u64,
    pub flags: u64,
    pub serialize_fn: u64,
    pub deserialize_fn: u64,
    pub transition_type: u64,
    pub reserved_values: [u64; 2],
    pub kind: i64,
    pub attribute: i64,
    pub reserved_indices: [i64; 2],
    pub reserved_costs: [f64; 6],
}
const _: () = assert!(size_of::<ApStarPlan>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApStarBuild {
    pub aggregate: *mut u8,
    pub context: *mut sift_abi::HostMemCtx,
    pub input: *mut u8,
    pub reserved_pointers: [*mut c_void; 5],
    pub action: u64,
    pub final_fn: u64,
    pub combine_fn: u64,
    pub serialize_fn: u64,
    pub deserialize_fn: u64,
    pub transition_type: u64,
    pub final_extra: u64,
    pub owner: u64,
    pub kind: i64,
    pub index: i64,
    pub object_aggregate: i64,
    pub object_function: i64,
    pub reserved_costs: [f64; 6],
}
const _: () = assert!(size_of::<ApStarBuild>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApStarExec {
    pub state: *mut u8,
    pub input: *mut u8,
    pub context: *mut sift_abi::HostMemCtx,
    pub output: *mut u8,
    pub slot: *mut sift_abi::HostSlot,
    pub plan: *mut u8,
    pub keys: *mut u8,
    pub reserved_pointers: [*mut c_void; 1],
    pub action: u64,
    pub value: u64,
    pub flags: u64,
    pub count: u64,
    pub size: u64,
    pub limit: u64,
    pub reserved_values: [u64; 2],
    pub kind: i64,
    pub index: i64,
    pub reserved_indices: [i64; 2],
    pub rows: f64,
    pub reserved_costs: [f64; 5],
}
const _: () = assert!(size_of::<ApStarExec>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApJoinExec {
    pub join: *mut u8,
    pub context: *mut sift_abi::HostMemCtx,
    pub input: *mut u8,
    pub output: *mut u8,
    pub reserved_pointers: [*mut c_void; 4],
    pub action: u64,
    pub tag: u64,
    pub timestamp: u64,
    pub flags: u64,
    pub reserved_values: [u64; 4],
    pub kind: i64,
    pub index: i64,
    pub reserved_indices: [i64; 2],
    pub rows: f64,
    pub cost: f64,
    pub startup: f64,
    pub total: f64,
    pub reserved_costs: [f64; 2],
}
const _: () = assert!(size_of::<ApJoinExec>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApScopeCatalog {
    pub object: *mut c_void,
    pub descriptor: *mut sift_abi::PgTupleDesc,
    pub context: *mut sift_abi::HostMemCtx,
    pub reserved_pointers: [*mut c_void; 5],
    pub action: u64,
    pub lookup: u64,
    pub flags: u64,
    pub type_id: u64,
    pub reserved_values: [u64; 4],
    pub kind: i64,
    pub reserved_indices: [i64; 3],
    pub rows: f64,
    pub reserved_costs: [f64; 5],
}
const _: () = assert!(size_of::<ApScopeCatalog>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApScopeExec {
    pub scope: *mut u8,
    pub state: *mut u8,
    pub context: *mut sift_abi::HostMemCtx,
    pub reserved_pointers: [*mut c_void; 5],
    pub action: u64,
    pub mode: u64,
    pub flags: u64,
    pub count: u64,
    pub reserved_values: [u64; 4],
    pub kind: i64,
    pub reserved_indices: [i64; 3],
    pub reserved_costs: [f64; 6],
}
const _: () = assert!(size_of::<ApScopeExec>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApCtePredicate {
    pub node: *mut sift_abi::PgNode,
    pub context: *mut sift_abi::HostMemCtx,
    pub argument: *mut c_void,
    pub result: *mut u8,
    pub query: *mut core::ffi::c_char,
    pub reserved_pointers: [*mut c_void; 3],
    pub predicate: u64,
    pub type_id: u64,
    pub collation: u64,
    pub reserved_values: [u64; 5],
    pub attribute: i64,
    pub reserved_indices: [i64; 3],
    pub reserved_costs: [f64; 6],
}
const _: () = assert!(size_of::<ApCtePredicate>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApUnnestPlan {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub relation: *mut sift_abi::HostRel,
    pub input: *mut u8,
    pub output: *mut u8,
    pub reserved_pointers: [*mut c_void; 4],
    pub action: u64,
    pub expression: u64,
    pub type_id: u64,
    pub flags: u64,
    pub reserved_values: [u64; 4],
    pub kind: i64,
    pub attribute: i64,
    pub reserved_indices: [i64; 2],
    pub rows: f64,
    pub startup: f64,
    pub total: f64,
    pub reserved_costs: [f64; 3],
}
const _: () = assert!(size_of::<ApUnnestPlan>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApCteColumns {
    pub plan: *mut u8,
    pub column: *mut u8,
    pub expression: *mut sift_abi::PgNode,
    pub path: *mut sift_abi::PgNode,
    pub reserved_pointers: [*mut c_void; 4],
    pub kind: u64,
    pub numeric_paths: u64,
    pub type_id: u64,
    pub reserved_values: [u64; 5],
    pub reserved_indices: [i64; 4],
    pub reserved_costs: [f64; 6],
}
const _: () = assert!(size_of::<ApCteColumns>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApPlanHooks {
    pub query: *mut core::ffi::c_char,
    pub sql: *mut core::ffi::c_char,
    pub statement: *mut c_void,
    pub store: *mut u8,
    pub descriptor: *mut sift_abi::PgTupleDesc,
    pub context: *mut sift_abi::HostMemCtx,
    pub parameters: *mut c_void,
    pub environment: *mut c_void,
    pub action: u64,
    pub hook: u64,
    pub flags: u64,
    pub count: u64,
    pub hash: u64,
    pub reserved_values: [u64; 3],
    pub kind: i64,
    pub index: i64,
    pub reserved_indices: [i64; 2],
    pub cost: f64,
    pub rows: f64,
    pub reserved_costs: [f64; 4],
}
const _: () = assert!(size_of::<ApPlanHooks>() == 208);
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct ApCteHost {
    pub plan: *mut u8,
    pub input: *mut u8,
    pub context: *mut sift_abi::HostMemCtx,
    pub target: *mut sift_abi::PgNode,
    pub expression: *mut sift_abi::PgNode,
    pub reserved_pointers: [*mut c_void; 3],
    pub action: u64,
    pub mode: u64,
    pub flags: u64,
    pub reserved_values: [u64; 5],
    pub kind: i64,
    pub attribute: i64,
    pub reserved_indices: [i64; 2],
    pub reserved_costs: [f64; 6],
}
const _: () = assert!(size_of::<ApCteHost>() == 208);

pub trait ApPtrs {
    fn write_ptrs(self, dst: &mut [*mut sift_abi::PgNode; 8]);
}
macro_rules! impl_ap_ptrs {
    ($(($($idx:tt : $T:ident),+)),+ $(,)?) => {$(
        impl<$($T),+> ApPtrs for ($(*mut $T,)+) {
            #[inline]
            fn write_ptrs(self, dst: &mut [*mut sift_abi::PgNode; 8]) { $(dst[$idx] = self.$idx.cast();)+ }
        }
    )+};
}
impl_ap_ptrs!(
    (0: T0),
    (0: T0, 1: T1),
    (0: T0, 1: T1, 2: T2),
    (0: T0, 1: T1, 2: T2, 3: T3),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6),
    (0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5, 6: T6, 7: T7),
);
pub trait ApAction {
    fn set_action(&mut self, value: u64);
}
macro_rules! impl_ap_builders {
    ($ty:ty; p: [$($pi:literal => $pf:ident $([$pidx:literal])?),*]; u: [$($ui:literal => $uf:ident $([$uidx:literal])?),*]; i: [$($ii:literal => $if_:ident $([$iidx:literal])?),*]; d: [$($di:literal => $df:ident $([$didx:literal])?),*]) => {
        impl ApAction for $ty {
            #[inline]
            fn set_action(&mut self, value: u64) { self.set_u_slice(0, &[value]); }
        }
        impl $ty {
            #[inline]
            pub fn set_p_slice(&mut self, start: usize, vals: &[*mut sift_abi::PgNode]) {
                for (k, v) in vals.iter().enumerate() { match start + k { $($pi => self.$pf $([$pidx])? = (*v).cast(),)* _ => {} } }
            }
            #[inline]
            pub fn set_u_slice(&mut self, start: usize, vals: &[u64]) {
                for (k, v) in vals.iter().enumerate() { match start + k { $($ui => self.$uf $([$uidx])? = *v,)* _ => {} } }
            }
            #[inline]
            pub fn set_i_slice(&mut self, start: usize, vals: &[i64]) {
                for (k, v) in vals.iter().enumerate() { match start + k { $($ii => self.$if_ $([$iidx])? = *v,)* _ => {} } }
            }
            #[inline]
            pub fn set_d_slice(&mut self, start: usize, vals: &[f64]) {
                for (k, v) in vals.iter().enumerate() { match start + k { $($di => self.$df $([$didx])? = *v,)* _ => {} } }
            }
            #[inline] pub fn with_u(mut self, vals: &[u64]) -> Self { self.set_u_slice(0, vals); self }
            #[inline] pub fn with_i(mut self, vals: &[i64]) -> Self { self.set_i_slice(0, vals); self }
            #[inline] pub fn with_d(mut self, vals: &[f64]) -> Self { self.set_d_slice(0, vals); self }
            #[inline] pub fn ptrs<T: ApPtrs>(mut self, t: T) -> Self {
                let mut buf = [core::ptr::null_mut(); 8];
                t.write_ptrs(&mut buf);
                self.set_p_slice(0, &buf);
                self
            }
        }
    };
}
impl_ap_builders!(ApStarPlan; p: [0 => plan, 1 => input, 2 => expression, 3 => target, 4 => relation, 5 => reserved_pointers[0], 6 => reserved_pointers[1], 7 => reserved_pointers[2]]; u: [0 => action, 1 => value, 2 => flags, 3 => serialize_fn, 4 => deserialize_fn, 5 => transition_type, 6 => reserved_values[0], 7 => reserved_values[1]]; i: [0 => kind, 1 => attribute, 2 => reserved_indices[0], 3 => reserved_indices[1]]; d: [0 => reserved_costs[0], 1 => reserved_costs[1], 2 => reserved_costs[2], 3 => reserved_costs[3], 4 => reserved_costs[4], 5 => reserved_costs[5]]);
impl_ap_builders!(ApStarBuild; p: [0 => aggregate, 1 => context, 2 => input, 3 => reserved_pointers[0], 4 => reserved_pointers[1], 5 => reserved_pointers[2], 6 => reserved_pointers[3], 7 => reserved_pointers[4]]; u: [0 => action, 1 => final_fn, 2 => combine_fn, 3 => serialize_fn, 4 => deserialize_fn, 5 => transition_type, 6 => final_extra, 7 => owner]; i: [0 => kind, 1 => index, 2 => object_aggregate, 3 => object_function]; d: [0 => reserved_costs[0], 1 => reserved_costs[1], 2 => reserved_costs[2], 3 => reserved_costs[3], 4 => reserved_costs[4], 5 => reserved_costs[5]]);
impl_ap_builders!(ApStarExec; p: [0 => state, 1 => input, 2 => context, 3 => output, 4 => slot, 5 => plan, 6 => keys, 7 => reserved_pointers[0]]; u: [0 => action, 1 => value, 2 => flags, 3 => count, 4 => size, 5 => limit, 6 => reserved_values[0], 7 => reserved_values[1]]; i: [0 => kind, 1 => index, 2 => reserved_indices[0], 3 => reserved_indices[1]]; d: [0 => rows, 1 => reserved_costs[0], 2 => reserved_costs[1], 3 => reserved_costs[2], 4 => reserved_costs[3], 5 => reserved_costs[4]]);
impl_ap_builders!(ApJoinExec; p: [0 => join, 1 => context, 2 => input, 3 => output, 4 => reserved_pointers[0], 5 => reserved_pointers[1], 6 => reserved_pointers[2], 7 => reserved_pointers[3]]; u: [0 => action, 1 => tag, 2 => timestamp, 3 => flags, 4 => reserved_values[0], 5 => reserved_values[1], 6 => reserved_values[2], 7 => reserved_values[3]]; i: [0 => kind, 1 => index, 2 => reserved_indices[0], 3 => reserved_indices[1]]; d: [0 => rows, 1 => cost, 2 => startup, 3 => total, 4 => reserved_costs[0], 5 => reserved_costs[1]]);
impl_ap_builders!(ApScopeCatalog; p: [0 => object, 1 => descriptor, 2 => context, 3 => reserved_pointers[0], 4 => reserved_pointers[1], 5 => reserved_pointers[2], 6 => reserved_pointers[3], 7 => reserved_pointers[4]]; u: [0 => action, 1 => lookup, 2 => flags, 3 => type_id, 4 => reserved_values[0], 5 => reserved_values[1], 6 => reserved_values[2], 7 => reserved_values[3]]; i: [0 => kind, 1 => reserved_indices[0], 2 => reserved_indices[1], 3 => reserved_indices[2]]; d: [0 => rows, 1 => reserved_costs[0], 2 => reserved_costs[1], 3 => reserved_costs[2], 4 => reserved_costs[3], 5 => reserved_costs[4]]);
impl_ap_builders!(ApScopeExec; p: [0 => scope, 1 => state, 2 => context, 3 => reserved_pointers[0], 4 => reserved_pointers[1], 5 => reserved_pointers[2], 6 => reserved_pointers[3], 7 => reserved_pointers[4]]; u: [0 => action, 1 => mode, 2 => flags, 3 => count, 4 => reserved_values[0], 5 => reserved_values[1], 6 => reserved_values[2], 7 => reserved_values[3]]; i: [0 => kind, 1 => reserved_indices[0], 2 => reserved_indices[1], 3 => reserved_indices[2]]; d: [0 => reserved_costs[0], 1 => reserved_costs[1], 2 => reserved_costs[2], 3 => reserved_costs[3], 4 => reserved_costs[4], 5 => reserved_costs[5]]);
impl_ap_builders!(ApCtePredicate; p: [0 => node, 1 => context, 2 => argument, 3 => result, 4 => query, 5 => reserved_pointers[0], 6 => reserved_pointers[1], 7 => reserved_pointers[2]]; u: [0 => predicate, 1 => type_id, 2 => collation, 3 => reserved_values[0], 4 => reserved_values[1], 5 => reserved_values[2], 6 => reserved_values[3], 7 => reserved_values[4]]; i: [0 => attribute, 1 => reserved_indices[0], 2 => reserved_indices[1], 3 => reserved_indices[2]]; d: [0 => reserved_costs[0], 1 => reserved_costs[1], 2 => reserved_costs[2], 3 => reserved_costs[3], 4 => reserved_costs[4], 5 => reserved_costs[5]]);
impl_ap_builders!(ApUnnestPlan; p: [0 => root, 1 => relation, 2 => input, 3 => output, 4 => reserved_pointers[0], 5 => reserved_pointers[1], 6 => reserved_pointers[2], 7 => reserved_pointers[3]]; u: [0 => action, 1 => expression, 2 => type_id, 3 => flags, 4 => reserved_values[0], 5 => reserved_values[1], 6 => reserved_values[2], 7 => reserved_values[3]]; i: [0 => kind, 1 => attribute, 2 => reserved_indices[0], 3 => reserved_indices[1]]; d: [0 => rows, 1 => startup, 2 => total, 3 => reserved_costs[0], 4 => reserved_costs[1], 5 => reserved_costs[2]]);
impl_ap_builders!(ApCteColumns; p: [0 => plan, 1 => column, 2 => expression, 3 => path, 4 => reserved_pointers[0], 5 => reserved_pointers[1], 6 => reserved_pointers[2], 7 => reserved_pointers[3]]; u: [0 => kind, 1 => numeric_paths, 2 => type_id, 3 => reserved_values[0], 4 => reserved_values[1], 5 => reserved_values[2], 6 => reserved_values[3], 7 => reserved_values[4]]; i: [0 => reserved_indices[0], 1 => reserved_indices[1], 2 => reserved_indices[2], 3 => reserved_indices[3]]; d: [0 => reserved_costs[0], 1 => reserved_costs[1], 2 => reserved_costs[2], 3 => reserved_costs[3], 4 => reserved_costs[4], 5 => reserved_costs[5]]);
impl_ap_builders!(ApPlanHooks; p: [0 => query, 1 => sql, 2 => statement, 3 => store, 4 => descriptor, 5 => context, 6 => parameters, 7 => environment]; u: [0 => action, 1 => hook, 2 => flags, 3 => count, 4 => hash, 5 => reserved_values[0], 6 => reserved_values[1], 7 => reserved_values[2]]; i: [0 => kind, 1 => index, 2 => reserved_indices[0], 3 => reserved_indices[1]]; d: [0 => cost, 1 => rows, 2 => reserved_costs[0], 3 => reserved_costs[1], 4 => reserved_costs[2], 5 => reserved_costs[3]]);
impl_ap_builders!(ApCteHost; p: [0 => plan, 1 => input, 2 => context, 3 => target, 4 => expression, 5 => reserved_pointers[0], 6 => reserved_pointers[1], 7 => reserved_pointers[2]]; u: [0 => action, 1 => mode, 2 => flags, 3 => reserved_values[0], 4 => reserved_values[1], 5 => reserved_values[2], 6 => reserved_values[3], 7 => reserved_values[4]]; i: [0 => kind, 1 => attribute, 2 => reserved_indices[0], 3 => reserved_indices[1]]; d: [0 => reserved_costs[0], 1 => reserved_costs[1], 2 => reserved_costs[2], 3 => reserved_costs[3], 4 => reserved_costs[4], 5 => reserved_costs[5]]);
