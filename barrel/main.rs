fn main() {
    if let Err(err) = rum_compiler::barrel::cli(std::env::args().skip(1).collect()) {
        eprintln!("barrel: {err}");
        std::process::exit(1);
    }
}
