use std::{env, fs, time::Duration};

use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::filter::LevelFilter;
use vnest_mcp::{Config, Pairing, Server, System, Way};

fn pairing() -> Result<Option<Pairing>, String> {
    let code = match (env::var("VNEST_PAIR"), env::var_os("VNEST_PAIR_FILE")) {
        (Ok(code), _) if !code.is_empty() => code,
        (_, Some(file)) => fs::read_to_string(&file)
            .map_err(|e| format!("VNEST_PAIR_FILE {}: {e}", file.display()))?,
        _ => return Ok(None),
    };
    Pairing::parse(&code).map(Some)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(LevelFilter::WARN)
        .init();
    let shots = env::var_os("VNEST_SHOTS")
        .map(Into::into)
        .unwrap_or_else(|| env::temp_dir().join("vnest-shots"));
    let (io, way) = match pairing()? {
        Some(pairing) => {
            let way = Way::Wifi(pairing.place());
            (System::paired(pairing)?, way)
        }
        None => (System::new()?, Way::Adb),
    };
    let config = Config { shots, pace: Duration::from_secs(1), way };
    Server::new(io, config).serve(stdio()).await?.waiting().await?;
    Ok(())
}
