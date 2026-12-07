use std::env;
use std::process;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = nova::cli::execute(&args);
    process::exit(code);
}
