mod capacity;
mod inventory;
mod provision;

pub use capacity::{Capacity, VmSize, capacity};
pub use inventory::{Instance, instances};
pub use provision::{PowerAction, create, create_with_size, delete, power};
