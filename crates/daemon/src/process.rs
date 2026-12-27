//! What really runs, from the operating system. A status report never proves that.

use std::io;
pub use sw8_platform::{Process, below};

pub async fn list() -> io::Result<Vec<Process>> {
    tokio::task::spawn_blocking(sw8_platform::processes).await?
}
