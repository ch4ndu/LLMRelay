use clap::Parser;

fn main() {
    if let Err(error) = run() {
        eprintln!("llmrelay: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let Some(cli) = agenticjira::cli::Cli::parse().dispatch_internal_launch()? else {
        return Ok(());
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(agenticjira::cli::run(cli))
}
