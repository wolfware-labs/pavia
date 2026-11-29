//! What the integration test binaries share.

use std::time::Duration;

/// How long a test waits for something the server should do at once.
pub const EXPECT_WITHIN: Duration = Duration::from_secs(5);
