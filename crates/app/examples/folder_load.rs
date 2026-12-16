//! Measure folder enumeration without rendering or opening file contents.
use std::{path::Path, time::Instant};
fn main() {
    for path in std::env::args().skip(1) {
        let mut elapsed = Vec::new();
        let mut count = 0;
        for _ in 0..5 {
            let started = Instant::now();
            count = winfinder_core::list_dir(Path::new(&path)).unwrap().len();
            elapsed.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        println!("entries={count} milliseconds={elapsed:.2?}");
    }
}
