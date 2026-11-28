use kajo::{transport, Error, Locations, Request, Result, Selection, OUTPUT_LIMIT};
use std::{
    env,
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
};

const USAGE: &str = "Usage: kajo view json < file.json\n       kajo inspect commit HEX [DIRECTORY]\n       kajo inspect path PATH [DIRECTORY]\nRun the Kajo desktop app before publishing. Inspection is local and read-only.";

fn publish(args: &[String]) -> Result<()> {
    let (request, name) = match args {
        [help] if help == "help" || help == "--help" => {
            println!("{USAGE}");
            #[cfg(target_os = "linux")]
            println!("From a Kajo agent tab: kajo attention REASON");
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        [attention, reason] if attention == "attention" => {
            use kajo::attention::{AttentionSignal, ATTENTION_TOKEN_ENV};
            let token = env::var(ATTENTION_TOKEN_ENV)
                .map_err(|_| Error::new("Run this command from a Kajo agent tab."))?;
            let request = AttentionSignal::request(&token, reason)?;
            transport::publish(&Locations::resolve()?.runtime, &request)?;
            println!("Requested attention in Kajo.");
            return Ok(());
        }
        [view, json] if view == "view" && json == "json" => {
            let mut data = Vec::new();
            io::stdin()
                .take((OUTPUT_LIMIT + 1) as u64)
                .read_to_end(&mut data)?;
            let value = String::from_utf8(data)
                .ok()
                .filter(|text| text.len() <= OUTPUT_LIMIT)
                .ok_or_else(|| Error::new("Expected at most 512 KiB of UTF-8 JSON."))?;
            (Request::new(Selection::Json, value, None), "json")
        }
        [inspect, kind, value, rest @ ..] if inspect == "inspect" && rest.len() <= 1 => {
            let mode = match kind.as_str() {
                "commit" => Selection::Commit,
                "path" => Selection::Path,
                _ => return Err(Error::new(USAGE)),
            };
            let directory = match rest.first() {
                Some(dir) if PathBuf::from(dir).is_absolute() => PathBuf::from(dir),
                Some(dir) => env::current_dir()?.join(dir),
                None => env::current_dir()?,
            };
            let directory = directory
                .into_os_string()
                .into_string()
                .map_err(|_| Error::new("The repository directory is not valid UTF-8."))?;
            (
                Request::new(mode, value.clone(), Some(directory)),
                kind.as_str(),
            )
        }
        _ => return Err(Error::new(USAGE)),
    };
    transport::publish(&Locations::resolve()?.runtime, &request)?;
    println!("Opened {name} in Kajo.");
    Ok(())
}

fn main() -> ExitCode {
    let args = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect::<std::result::Result<Vec<_>, _>>();
    let result = args
        .map_err(|_| Error::new("Kajo arguments must be valid UTF-8."))
        .and_then(|args| publish(&args));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let message: String = error
                .to_string()
                .chars()
                .map(|ch| {
                    if ch.is_control() && ch != '\n' && ch != '\t' {
                        '�'
                    } else {
                        ch
                    }
                })
                .collect();
            eprintln!("kajo: {message}");
            ExitCode::FAILURE
        }
    }
}
