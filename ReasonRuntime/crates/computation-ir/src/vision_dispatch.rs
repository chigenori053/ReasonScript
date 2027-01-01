//! Only the full host opts into the native Vision adapter.
#[cfg(feature = "vision")]
#[path = "vision_native.rs"]
mod adapter;
#[cfg(not(feature = "vision"))]
#[path = "vision_unavailable.rs"]
mod adapter;
pub use adapter::call;
