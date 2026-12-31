pub mod backend_bridge;
pub mod config;
pub mod drivers;
pub mod executor;
pub mod protocol;
pub mod session;
pub mod visual_ring;

use std::sync::Arc;

pub use config::State;

pub fn new_state(data_root: &std::path::Path) -> Arc<State> {
    State::new(data_root)
}
