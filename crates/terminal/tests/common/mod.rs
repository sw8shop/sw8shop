use std::{
    thread,
    time::{Duration, Instant},
};
use sw8_protocol::Size;

pub const SIZE: Size = Size { cols: 80, rows: 24 };

pub fn until(what: &str, mut ok: impl FnMut() -> bool) {
    // Long, because a computer that builds at the same time is slow.
    let end = Instant::now() + Duration::from_secs(30);
    while !ok() {
        assert!(Instant::now() < end, "timeout: waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}
