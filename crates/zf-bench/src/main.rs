use clap::Parser;
use zf_bench::{format_ablation_markdown, run_ablation_suite};

#[derive(Parser, Debug)]
#[command(
    name = "zf-bench",
    about = "ZenForge cross-layer Swarm & AI Infra ablation benchmark (Baseline -> E)"
)]
struct Args {
    /// Number of concurrent Swarm agents to simulate (e.g. 100, 500, 1000).
    #[arg(short, long, default_value_t = 100)]
    agents: usize,

    /// Emit JSON instead of a Markdown table.
    #[arg(long, default_value_t = false)]
    json: bool,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let rows = run_ablation_suite(args.agents).await;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&rows).unwrap());
    } else {
        println!("# ZenForge Swarm Ablation Benchmark ({} agents)\n", args.agents);
        print!("{}", format_ablation_markdown(&rows));
    }
}
