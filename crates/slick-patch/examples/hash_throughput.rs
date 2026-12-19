//! Throughput probe for the library hash: `cargo run -p slick-patch
//! --example hash_throughput --release -- [MiB]`. Used to confirm hardware
//! acceleration is active, not as a gate.

use std::time::Instant;

use sha2::{Digest, Sha256};

fn main() {
    let mib: usize = std::env::args().nth(1).and_then(|arg| arg.parse().ok()).unwrap_or(512);
    let block = vec![0x5Au8; 1 << 20];
    let mut hash = Sha256::new();
    let started = Instant::now();
    for _ in 0..mib {
        hash.update(&block);
    }
    let digest = hash.finalize();
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "sha256: {mib} MiB in {seconds:.2}s = {:.0} MiB/s (digest {})",
        mib as f64 / seconds,
        hex(&digest[..8])
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
