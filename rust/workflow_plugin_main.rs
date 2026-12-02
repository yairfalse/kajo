use kajo::{
    plugin::{Invocation, Reply, INPUT_LIMIT, VERSION},
    workflow::{self, Tools},
};
use std::io::{self, Read};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    io::stdin()
        .take((INPUT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let result = if bytes.len() > INPUT_LIMIT {
        Err(kajo::Error::new("Workflow plugin request is too large."))
    } else {
        Tools::from_arguments(&arguments).and_then(|tools| {
            serde_json::from_slice::<Invocation>(&bytes)
                .map_err(kajo::Error::from)
                .and_then(|request| workflow::invoke(request, &tools))
        })
    };
    // An error is a reply too: exit 0 so Kajo shows the message.
    let reply = match result {
        Ok(view) => Reply {
            version: VERSION,
            view: Some(view),
            error: None,
        },
        Err(error) => Reply {
            version: VERSION,
            view: None,
            error: Some(error.to_string()),
        },
    };
    serde_json::to_writer(io::stdout().lock(), &reply)?;
    println!();
    Ok(())
}
