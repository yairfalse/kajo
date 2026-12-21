fn main() {
    if let Err(e) = kajo_host::run_host() {
        eprintln!("kajo terminal: {e}");
        std::process::exit(1)
    }
}
