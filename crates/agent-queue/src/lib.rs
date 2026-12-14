//! The task queue of one machine (design 4.6).
//!
//! [`Queue`] is the durable list in SQLite; [`Dispatcher`] takes tasks from it and runs each through an [`Attempt`].
//!
//! A running task is held by a lease its dispatcher keeps renewing. A lease that runs out means the process is gone:
//! the task goes back to the queue and the attempt counts.

mod action;
mod dispatch;
mod scope;
mod store;

pub use action::{action, Action, Counts};
pub use dispatch::{Attempt, AttemptRequest, Config, Dispatcher, Placement, Progress, Slots};
pub use scope::overlaps;
pub use store::{Blocked, Entry, Queue, QueueError};
