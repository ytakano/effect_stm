//! Standard-library waiting and the segmented storage API.
#![forbid(unsafe_code)]

mod wait;

pub use stm_alloc::*;
pub use wait::{HostWait, HostWaitPort, WaitTicket};
