//! `ferrgate-bundle DIR OUT`: build the sealed site bundle of `DIR` into
//! `OUT`, and print the `digest = "..."` line a `[[service]]` of kind
//! `static` takes.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let arguments: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [dir, out] = arguments.as_slice() else {
        eprintln!("usage: ferrgate-bundle DIR OUT");
        return ExitCode::from(2);
    };
    match ferrgate_bundle_tool::run(dir, out) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("ferrgate-bundle: {error}");
            ExitCode::FAILURE
        }
    }
}
