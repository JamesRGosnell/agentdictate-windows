//! Meeting copilot settings, the engine/UI message contract, and the
//! platform-independent prompt and transcript logic behind live assistance.

mod events;
mod hints;
mod insights;
mod notes;
mod plan;
mod prompts;
mod settings;
mod speakers;
mod turns;

pub use events::*;
pub use hints::*;
pub use insights::*;
pub use notes::*;
pub use plan::*;
pub use prompts::*;
pub use settings::*;
pub use speakers::*;
pub use turns::*;
