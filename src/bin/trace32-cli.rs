//! trace32-cli — headless placeholder CLI (FR-9.3).
//!
//! M1: `--version` prints the version; `--one "<text>"` prints a placeholder
//! response and exits 0 (CI smoke). Real command execution lands in M2+.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("trace32-cli {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if let Some(pos) = args.iter().position(|a| a == "--one") {
        let text = args.get(pos + 1).cloned().unwrap_or_default();
        println!("[m1] would run: {text}");
        return;
    }
    println!("trace32-cli {}", env!("CARGO_PKG_VERSION"));
}
