use kajo::{machines, transport, work, Error, Locations, Request, Result, Selection, OUTPUT_LIMIT};
use std::{
    env,
    io::{self, IsTerminal, Read},
    path::PathBuf,
    process::{Command, ExitCode},
};

/// How long `kajo open` waits for the app to accept publications.
#[cfg(target_os = "macos")]
const OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

const USAGE: &str = "Usage: kajo [open]  (open the desktop app)\n       kajo --version\n       kajo view json < file.json\n       kajo view log < build.log  (show the last 20 lines when input ends)\n       kajo inspect commit HEX [DIRECTORY]\n       kajo inspect path PATH [DIRECTORY]\n       kajo plugin add ID LABEL [--worktree|--selection|--worktree-selection] [--confirm] -- EXECUTABLE [ARG ...]\n       kajo plugin import MANIFEST [--apply]\n       kajo plugin run MANIFEST|ID [COMMAND] [--worktree PATH] [--input JSON] [--confirm]\n       kajo plugin list\n       kajo plugin remove ID\n       kajo plugin disable|enable ID\n       kajo preferences export\n       kajo preferences import FILE [--apply]\nRun the Kajo desktop app before publishing. Inspection is local and read-only.";

#[cfg(target_os = "macos")]
fn open_desktop() -> Result<()> {
    let executable = env::current_exe()?;
    let mut bundles = vec![executable.with_file_name("Kajo.app")];
    if let Some(home) = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        bundles.push(home.join("Applications/Kajo.app"));
    }
    bundles.push(PathBuf::from("/Applications/Kajo.app"));
    let mut open = Command::new("/usr/bin/open");
    let bundle = bundles
        .into_iter()
        .find(|path| path.join("Contents/MacOS/kajo").is_file());
    if let Some(path) = &bundle {
        open.arg("-a").arg(path);
    } else {
        open.args(["-b", "app.kajo.instrument"]);
    }
    let directory = Locations::resolve()?.runtime;
    if env::var_os("KAJO_DATA_DIR").is_some() {
        check_workshop_available(&directory)?;
        let mut setting = std::ffi::OsString::from("KAJO_DATA_DIR=");
        setting.push(&directory);
        open.args(["-n", "--env"]).arg(setting);
    }
    if open.status()?.success() {
        // `open` returns once macOS launches the app, before it listens.
        return transport::wait_until_listening(&directory, OPEN_TIMEOUT);
    }
    Err(Error::new(match bundle {
        Some(path) => format!("macOS could not open {}.", path.display()),
        None => {
            "Could not open Kajo. Put Kajo.app in ~/Applications or next to the kajo binary.".into()
        }
    }))
}

#[cfg(target_os = "macos")]
fn check_workshop_available(directory: &std::path::Path) -> Result<()> {
    use std::{
        fs::{OpenOptions, TryLockError},
        os::unix::fs::OpenOptionsExt,
    };
    let lock = match OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join("socket.lock"))
    {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if !lock.metadata()?.is_file() {
        return Err(Error::new("Kajo's instance lock is not a regular file."));
    }
    match lock.try_lock() {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => Err(Error::new(format!(
            "Kajo is already using {}. Switch to its window or choose another KAJO_DATA_DIR.",
            directory.display()
        ))),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn open_desktop() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let desktop = env::current_exe()?.with_file_name("kajo-desktop");
    if !desktop.is_file() {
        return Err(Error::new("Install kajo-desktop next to the kajo binary."));
    }
    let error = Command::new(&desktop).exec();
    Err(Error::new(format!(
        "Could not start {}: {error}",
        desktop.display()
    )))
}

const WORK_USAGE: &str = "Usage: kajo work [--json] [--all | --ssh MACHINE ...]";

/// `kajo machine`: the machines that `kajo work --all` and the app's Machines page ask.
fn manage_machines(args: &[String]) -> Result<()> {
    match args {
        [add, name] if add == "add" => {
            machines::add(&Locations::resolve()?.data, name)?;
            println!("Added {name}. kajo work --all asks it too.");
        }
        [remove, name] if remove == "remove" => {
            machines::remove(&Locations::resolve()?.data, name)?;
            println!("Removed {name}, and what was seen there.");
        }
        [list] if list == "list" => {
            for name in machines::list(&machines::folder()?)? {
                println!("{name}");
            }
        }
        _ => {
            return Err(Error::new(
                "Usage: kajo machine add NAME\n       kajo machine remove NAME\n       kajo machine list\nNAME is a machine you reach with ssh: a name from your SSH settings, or user@address.",
            ))
        }
    }
    Ok(())
}

/// `kajo work`: what is open on this machine, on each one named with `--ssh`, and with `--all`
/// on every machine in the list. Without them it asks nobody else: this is also how another
/// machine asks this one, which must not go on asking from there.
fn show_work(args: &[String]) -> Result<()> {
    let mut json = false;
    let mut all = false;
    let mut machines = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match (arg.as_str(), rest.clone().next()) {
            ("--json", _) => json = true,
            ("--all", _) => all = true,
            ("--ssh", Some(machine)) => {
                machines.push(machine.clone());
                rest.next();
            }
            _ => return Err(Error::new(WORK_USAGE)),
        }
    }
    if all && !machines.is_empty() {
        return Err(Error::new(WORK_USAGE));
    }
    let answers = if all {
        machines::ask_all(&machines::folder()?, work::ANSWER)?
    } else {
        machines::ask(&machines, work::ANSWER)
    };
    let complete = (answers.iter()).all(|it| it.open.as_ref().is_ok_and(|open| !open.partial));
    if json {
        let machines: Vec<_> = (answers.iter())
            .map(|it| match (&it.open, &it.before) {
                (Ok(open), _) => serde_json::json!({"machine": it.machine, "open": open}),
                (Err(error), before) => serde_json::json!({
                    "machine": it.machine, "error": error.to_string(), "before": before,
                }),
            })
            .collect();
        println!("{}", serde_json::json!({ "machines": machines }));
    } else {
        let now = machines::now();
        for (at, it) in answers.iter().enumerate() {
            let gap = if at > 0 { "\n" } else { "" };
            println!("{gap}{}", it.title());
            match &it.open {
                Ok(open) => open.lines(now).iter().for_each(|line| println!("  {line}")),
                Err(error) => {
                    println!("  Not known: {}", error.sentence());
                    if let (Some(seen), Some(before)) = (it.last_seen(now), &it.before) {
                        println!("  When it was {seen}:");
                        let lines = before.open.lines(before.at);
                        lines.iter().for_each(|line| println!("    {line}"));
                    }
                }
            }
        }
    }
    if !complete {
        // As the other tools do: an answer that lacks something is not a success.
        std::process::exit(4);
    }
    Ok(())
}

fn publish(args: &[String]) -> Result<()> {
    if args.is_empty() || args == ["open"] {
        Locations::check_desktop_launch()?;
        return open_desktop();
    }
    let (mut request, name) = match args {
        [terminal, operation, path] if terminal == "terminal" && operation == "context" => {
            let root = kajo::resolve_worktree(&PathBuf::from(path))?;
            let root = std::fs::canonicalize(root)?;
            let workspace = kajo::Workspace::load(&Locations::resolve()?.workspace())?;
            let projects: Vec<_> = workspace
                .projects
                .iter()
                .filter(|p| {
                    p.repositories
                        .iter()
                        .any(|repo| std::fs::canonicalize(repo).is_ok_and(|r| r == root))
                })
                .map(|p| p.id.as_str())
                .collect();
            println!(
                "{}",
                serde_json::json!({"worktree":root,"projects":projects})
            );
            return Ok(());
        }
        [terminal, args @ ..] if terminal == "terminal" => {
            use std::os::unix::process::CommandExt;
            let host = env::current_exe()?.with_file_name("kajo-host");
            if !host.is_file() {
                return Err(Error::new("Persistent terminals are experimental. Build kajo-host next to this CLI; ordinary shells do not need it."));
            }
            return Err(Command::new(host).args(args).exec().into());
        }
        [work, args @ ..] if work == "work" => return show_work(args),
        [machine, args @ ..] if machine == "machine" => return manage_machines(args),
        [plugin, action, rest @ ..] if plugin == "plugin" => return manage_plugin(action, rest),
        [result, action, rest @ ..] if result == "result" => return manage_result(action, rest),
        [preferences, action, rest @ ..] if preferences == "preferences" => {
            return manage_preferences(action, rest)
        }
        [version] if version == "--version" || version == "version" => {
            println!("kajo {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        [help] if help == "help" || help == "--help" => {
            println!("{USAGE}");
            println!(
                "Experimental persistent terminals: kajo terminal --help (optional kajo-host)."
            );
            println!("Everything open here, and on machines you reach with ssh: kajo work [--json] [--all] [--ssh MACHINE ...]");
            println!(
                "The machines that --all asks: kajo machine add|remove NAME, kajo machine list"
            );
            println!("From a Kajo terminal: kajo attention REASON");
            println!("Hand off the current worktree from a Kajo terminal: kajo review SUMMARY [SAVED_DIAGNOSTIC]");
            println!("Save and share a diagnostic: kajo result save PATH:LINE[:COLUMN] MESSAGE [DIRECTORY]\n       kajo result show REFERENCE\n       kajo result open REFERENCE");
            return Ok(());
        }
        [attention, reason] if attention == "attention" => {
            send_attention(reason, None)?;
            println!("Requested attention in Kajo.");
            return Ok(());
        }
        [review, summary, diagnostic @ ..] if review == "review" && diagnostic.len() <= 1 => {
            send_attention(
                summary,
                Some(kajo::context::ReviewHandoff {
                    worktree: kajo::resolve_worktree(&env::current_dir()?)?,
                    diagnostic: diagnostic.first().cloned(),
                }),
            )?;
            println!("Requested review in Kajo.");
            return Ok(());
        }
        [view, log] if view == "view" && log == "log" => {
            let input = io::stdin();
            if input.is_terminal() {
                return Err(Error::new(
                    "Pipe output into Kajo: build 2>&1 | kajo view log",
                ));
            }
            let value = kajo::workbench::log_tail(input.lock())?;
            (Request::new(Selection::Log, value, None), "log")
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
    request.pane = env::var(kajo::PANE_TOKEN_ENV)
        .ok()
        .filter(|token| token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    transport::publish(&Locations::resolve()?.runtime, &request)?;
    println!("Opened {name} in Kajo.");
    Ok(())
}

fn send_attention(reason: &str, review: Option<kajo::context::ReviewHandoff>) -> Result<()> {
    use kajo::attention::{AttentionSignal, ATTENTION_TOKEN_ENV};
    let token = env::var(ATTENTION_TOKEN_ENV)
        .map_err(|_| Error::new("Run this command from a Kajo terminal."))?;
    let request = AttentionSignal::request_with_review(&token, reason, review)?;
    transport::publish(&Locations::resolve()?.runtime, &request)
}

fn manage_result(action: &str, args: &[String]) -> Result<()> {
    let locations = Locations::resolve()?;
    match (action, args) {
        ("save", [reference, message, directory @ ..]) if directory.len() <= 1 => {
            let directory = match directory.first() {
                Some(dir) if PathBuf::from(dir).is_absolute() => PathBuf::from(dir),
                Some(dir) => env::current_dir()?.join(dir),
                None => env::current_dir()?,
            };
            let worktree = kajo::resolve_worktree(&directory)?;
            let view = kajo::workbench::diagnostic(std::path::Path::new(&worktree), &directory, reference, message)?;
            let reference = kajo::context::save_result(&locations.data, &worktree, &view)?;
            println!("{reference}");
        }
        ("show", [reference]) => {
            let view = kajo::context::result(&locations.data, reference)?;
            println!("{}", serde_json::to_string(&view)?);
        }
        ("open", [reference]) => {
            let request = Request::new(Selection::Saved, reference.clone(), None);
            transport::publish(&locations.runtime, &request)?;
            println!("Opened saved result in Kajo.");
        }
        _ => return Err(Error::new("Usage: kajo result save PATH:LINE[:COLUMN] MESSAGE [DIRECTORY]\n       kajo result show REFERENCE\n       kajo result open REFERENCE")),
    }
    Ok(())
}

fn manage_preferences(action: &str, args: &[String]) -> Result<()> {
    use kajo::preferences::PortablePreferences;
    use std::path::Path;

    match (action, args) {
        ("export", []) => {
            PortablePreferences::from_local(&Locations::resolve()?.data)?.write(io::stdout().lock())
        }
        ("import", [path, rest @ ..]) if rest.is_empty() || rest == ["--apply"] => {
            let preferences = PortablePreferences::read(Path::new(path))?;
            if rest.is_empty() {
                preferences.write(io::stdout().lock())?;
                eprintln!("Preview only. Repeat with --apply to replace terminal preferences; your local shell settings will be kept.");
            } else {
                preferences.apply(&Locations::resolve()?.data)?;
                println!("Imported terminal preferences. Reload Terminal Settings or restart Kajo to use them.");
            }
            Ok(())
        }
        _ => Err(Error::new(USAGE)),
    }
}

fn manage_plugin(action: &str, args: &[String]) -> Result<()> {
    use kajo::plugin::{self, Context};
    match (action, args) {
        ("import", [path, rest @ ..]) if rest.is_empty() || rest == ["--apply"] => {
            let manifest = plugin::read_manifest(std::path::Path::new(path))?;
            println!("{}", manifest.registration_summary());
            if rest.is_empty() {
                println!("Preview only. Repeat with --apply to register this plugin.");
            } else {
                plugin::register(&Locations::resolve()?.data, manifest)?;
                println!("Registered. Open Plugins in Kajo to use it.");
            }
        }
        ("list", []) => {
            let kajo = std::fs::canonicalize(env::current_exe()?)?;
            let (listings, problems) = plugin::list(&Locations::resolve()?.data, &kajo)?;
            // ID, name, where it comes from, on or off, then what it offers
            // and what Kajo could not find.
            for listing in listings {
                let mut line = format!(
                    "{}\t{}\t{}\t{}",
                    listing.manifest.id,
                    listing.manifest.label,
                    if listing.bundled { "bundled" } else { "yours" },
                    if listing.enabled { "on" } else { "off" },
                );
                if !listing.offered.is_empty() {
                    line.push_str(&format!("\tcommands: {}", listing.offered.join(", ")));
                }
                if !listing.missing.is_empty() {
                    line.push_str(&format!("\tnot found: {}", listing.missing.join(", ")));
                }
                println!("{line}");
            }
            // Listed in part: say which manifests could not be read, and exit 4.
            if !problems.is_empty() {
                for problem in &problems {
                    eprintln!("kajo: {problem}");
                }
                std::process::exit(4);
            }
        }
        ("disable" | "enable", [id]) => {
            let enabled = action == "enable";
            plugin::set_enabled(&Locations::resolve()?.data, id, enabled)?;
            let state = if enabled { "on" } else { "off" };
            println!("{id} is {state}. Open Plugins in Kajo to refresh the list.");
        }
        ("run", [target, rest @ ..]) => run_plugin(target, rest)?,
        ("remove", [id]) => {
            plugin::remove_plugin(&Locations::resolve()?.data, id)?;
            println!("Removed {id}. Open Plugins in Kajo to refresh the list.");
        }
        ("add", [id, label, options @ ..]) => {
            let split = options
                .iter()
                .position(|arg| arg == "--")
                .ok_or_else(|| Error::new(USAGE))?;
            let (flags, command) = options.split_at(split);
            let [_, program, argv @ ..] = command else {
                return Err(Error::new(USAGE));
            };
            let mut context = Context::None;
            let mut confirm = false;
            for flag in flags {
                match flag.as_str() {
                    "--confirm" if !confirm => confirm = true,
                    "--worktree" if context == Context::None => context = Context::Worktree,
                    "--selection" if context == Context::None => context = Context::Selection,
                    "--worktree-selection" if context == Context::None => {
                        context = Context::WorktreeSelection
                    }
                    _ => return Err(Error::new(USAGE)),
                }
            }
            // An absolute path, or a program name Kajo finds as it runs it.
            let program = PathBuf::from(program);
            plugin::add_text_plugin(
                &Locations::resolve()?.data,
                id,
                label,
                program,
                argv.to_vec(),
                context,
                confirm,
            )?;
            println!("Added {label}. Open Plugins in Kajo to use it.");
        }
        _ => return Err(Error::new(USAGE)),
    }
    Ok(())
}

/// Run one plugin command as the app would and print the validated reply.
/// Nothing is registered or written.
fn run_plugin(target: &str, args: &[String]) -> Result<()> {
    use kajo::plugin::{self, Reply};
    use serde_json::Value;
    use std::path::Path;

    let (command, mut flags) = match args {
        [first, rest @ ..] if !first.starts_with("--") => (Some(first.as_str()), rest),
        _ => (None, args),
    };
    let (mut worktree, mut input, mut confirm) = (None, None, false);
    while let Some(flag) = flags.first() {
        match (flag.as_str(), flags.get(1)) {
            ("--worktree", Some(path)) if worktree.is_none() => {
                worktree = Some(env::current_dir()?.join(path));
                flags = &flags[2..];
            }
            ("--input", Some(json)) if input.is_none() => {
                input = Some(serde_json::from_str(json).map_err(|error| {
                    Error::new(format!(
                        "--input must be one JSON value, such as '\"text\"' or '{{\"id\":7}}': {error}"
                    ))
                })?);
                flags = &flags[2..];
            }
            ("--confirm", _) if !confirm => {
                confirm = true;
                flags = &flags[1..];
            }
            _ => return Err(Error::new(USAGE)),
        }
    }
    // A path or a .json name is a manifest file; any other word is a
    // registered ID, never a file in the current folder.
    let manifest = if target.contains('/') || target.ends_with(".json") {
        plugin::read_manifest(Path::new(target))?
    } else {
        let executable = std::fs::canonicalize(env::current_exe()?)?;
        // Read the registrations where they are, creating nothing: an absent
        // data folder holds none.
        let data = Locations::data_path()?;
        if data.exists() {
            kajo::check_private_dir(&data)?;
        }
        let loaded = plugin::load(&data, &executable)?;
        // A registration Kajo could not read says why, not that it is absent.
        let known = plugin::is_bundled(target)
            || (data.exists()
                && plugin::registered_plugins(&data)?
                    .iter()
                    .any(|plugin| plugin.id == target));
        // A registration Kajo could not read says why, unless a plugin it
        // does offer has that ID.
        let offered = loaded.plugins.iter().any(|manifest| manifest.id == target);
        let broken = format!("plugins/{target}.json:");
        if let Some(problem) = loaded
            .problems
            .iter()
            .find(|problem| !offered && problem.starts_with(&broken))
        {
            return Err(Error::new(problem.clone()));
        }
        loaded
            .plugins
            .into_iter()
            .find(|manifest| manifest.id == target)
            .ok_or_else(|| {
                Error::new(if known {
                    format!("{target} is off, or Kajo could not find what it needs. See kajo plugin list.")
                } else {
                    format!("No plugin has the ID {target}. Pass a manifest file or register it first.")
                })
            })?
    };
    let command = match command {
        Some(id) => manifest.command(id)?,
        None => manifest
            .commands
            .iter()
            .find(|command| !command.hidden)
            .ok_or_else(|| Error::new("This plugin offers no command to run."))?,
    };
    if command.confirm && !confirm {
        return Err(Error::new(
            "Confirm this plugin action first. Repeat with --confirm.",
        ));
    }
    if command.context.needs_worktree() {
        let folder = match worktree {
            Some(path) => path,
            None => env::current_dir()?,
        };
        if kajo::resolve_worktree(&folder).is_err() {
            return Err(Error::new(format!(
                "{} is not in a Git worktree. Run this from a checkout or pass --worktree PATH.",
                folder.display()
            )));
        }
        worktree = Some(folder);
    }
    let worktree = worktree
        .map(|path| path.into_os_string().into_string())
        .transpose()
        .map_err(|_| Error::new("The worktree path is not valid UTF-8."))?;
    let view = manifest.invoke(
        &command.id,
        worktree.as_deref(),
        input.unwrap_or(Value::Null),
        confirm,
        &format!("cli-{}", std::process::id()),
    )?;
    // A result in part is printed, and exits 4 like the tools it reads.
    let partial = view.partial.is_some();
    let reply = Reply {
        version: plugin::VERSION,
        view: Some(view),
        error: None,
    };
    println!("{}", serde_json::to_string_pretty(&reply)?);
    if partial {
        std::process::exit(4);
    }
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
