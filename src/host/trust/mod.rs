//! What must hold against plugins: asking before something risky, and what they may change in mpv.

pub mod guard;
pub mod held;
pub mod loads;
pub mod net;
pub mod paths;
pub mod permission;
pub mod scope;
