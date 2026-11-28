//! The wait loop of `run watch` and `pr checks --watch`.

use std::thread;
use std::time::{Duration, Instant};

use crate::error::Error;

/// Consecutive transient errors that a watch retries. One more in a row ends
/// the watch with that error.
pub(crate) const TRANSIENT_RETRIES: u8 = 3;

/// Calls `step` every `poll` seconds until it returns a value. The first call
/// always runs; no call starts after `wait` seconds, and then the result is
/// `None`. `step` must only send GET requests: a transient error (connection
/// error, HTTP 502, 503 or 504) is retried at the next poll, up to
/// [`TRANSIENT_RETRIES`] in a row. Any other error ends the watch.
pub(crate) fn poll_until<T>(
    poll: u64,
    wait: u64,
    mut step: impl FnMut() -> Result<Option<T>, Error>,
) -> Result<Option<T>, Error> {
    let start = Instant::now();
    let deadline = Duration::from_secs(wait);
    let mut failures = 0_u8;
    let mut first = true;
    loop {
        if !first && start.elapsed() >= deadline {
            return Ok(None);
        }
        first = false;
        match step() {
            Ok(Some(value)) => return Ok(Some(value)),
            Ok(None) => failures = 0,
            Err(error) if error.is_transient() && failures < TRANSIENT_RETRIES => failures += 1,
            Err(error) => return Err(error),
        }
        let elapsed = start.elapsed();
        if elapsed >= deadline {
            return Ok(None);
        }
        thread::sleep(Duration::from_secs(poll).min(deadline.saturating_sub(elapsed)));
    }
}
