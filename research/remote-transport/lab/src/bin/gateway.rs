//! Host-side gateway. `stdio` needs only the runtime; `quic` and `iroh` are optional.
use kajo_transport_lab::net::{self, Ctx};
#[cfg(any(feature = "quic", feature = "iroh"))]
use std::io::Write;
use std::{path::PathBuf, sync::Arc};

fn opt<'a>(args: &'a [String], k: &str) -> Option<&'a str> {
    args.iter()
        .find_map(|a| a.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = "kt-gateway stdio ROOT DEVICE | quic ROOT BIND IDENTITY_DIR | iroh ROOT IDENTITY_DIR  [prio=1] [idle=MS] [early=1] [relay=n0|URL] [relay-only=1]";
    if args.len() < 4 {
        eprintln!("{usage}");
        std::process::exit(2)
    }
    let ctx = Arc::new(Ctx {
        root: PathBuf::from(&args[2]),
        prioritize: opt(&args, "prio") == Some("1"),
    });
    let rt = net::runtime().expect("runtime");
    #[cfg(any(feature = "quic", feature = "iroh"))]
    let idle = std::time::Duration::from_millis(
        opt(&args, "idle")
            .and_then(|v| v.parse().ok())
            .unwrap_or(30_000),
    );
    let r = rt.block_on(async {
        match args[1].as_str() {
            "stdio" => net::serve_stdio(ctx, args[3].as_str().into()).await,
            #[cfg(feature = "quic")]
            "quic" => {
                use kajo_transport_lab::quic;
                let id = quic::Identity::load_or_create(std::path::Path::new(&args[4]))?;
                let host = id.id();
                let tuning = quic::Tuning {
                    idle,
                    keep_alive: None,
                    early_data: opt(&args, "early") == Some("1"),
                };
                let bind = args[3].parse().expect("bind address");
                quic::gateway(ctx, bind, id, tuning, |a| {
                    println!("ready quic addr={a} host={host}");
                    std::io::stdout().flush().ok();
                })
                .await
            }
            #[cfg(feature = "iroh")]
            "iroh" => {
                use kajo_transport_lab::iroh_link as il;
                let key = il::secret(std::path::Path::new(&args[3]))?;
                let reach = il::Reach {
                    relay: opt(&args, "relay").map(str::to_string),
                    relay_only: opt(&args, "relay-only") == Some("1"),
                    idle,
                    keep_alive: None,
                };
                il::gateway(ctx, key, reach, |ep| {
                    println!("ready iroh ticket={}", il::ticket(&ep.addr()));
                    std::io::stdout().flush().ok();
                })
                .await
            }
            _ => {
                eprintln!("{usage}");
                std::process::exit(2)
            }
        }
    });
    if let Err(e) = r {
        eprintln!("kt-gateway: {e}");
        std::process::exit(2)
    }
}
