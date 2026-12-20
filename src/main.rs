use clap::Parser;

fn main() {
    if let Err(error) = run() {
        eprintln!("agentpane: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let Some(cli) = agentpane::cli::Cli::parse().dispatch_internal_launch()? else {
        return Ok(());
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(agentpane::cli::run(cli))
}
