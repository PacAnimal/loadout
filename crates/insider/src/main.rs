mod dump;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--dump") {
        if let Err(e) = dump::dump() {
            eprintln!("insider: {e}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = insider::run(insider::Args::parse(std::env::args())) {
        eprintln!("insider: {e}");
        std::process::exit(1);
    }
}
