use simple_toy_payment_engine::process_csv;
use std::env;
use std::error::Error;
use std::fs::File;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let input_path = input_path()?;
    let input = File::open(&input_path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("could not open `{}`: {error}", input_path.display()),
        )
    })?;
    let metadata = input.metadata().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("could not inspect `{}`: {error}", input_path.display()),
        )
    })?;
    if metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("input path `{}` is a directory", input_path.display()),
        )
        .into());
    }
    let stdout = io::stdout();
    let mut output = stdout.lock();
    process_csv(input, &mut output)?;

    Ok(())
}

fn input_path() -> io::Result<PathBuf> {
    let mut arguments = env::args_os().skip(1);
    let Some(input_path) = arguments.next() else {
        return Err(usage_error());
    };

    if arguments.next().is_some() {
        return Err(usage_error());
    }

    Ok(input_path.into())
}

fn usage_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "usage: simple_toy_payment_engine <transactions.csv>",
    )
}
