use std::io::{self, BufReader};
use std::process::ExitCode;
use zgis_mcp_bridge::bridge::{BridgeClient, BridgeConfig, CliOptions};

fn print_help() {
    println!(
        "zgis-mcp {}\n\
         Lightweight stdio-to-loopback MCP bridge for zGIS desktop.\n\n\
         USAGE:\n\
         \tzgis-mcp [OPTIONS]\n\n\
         OPTIONS:\n\
         \t--mode <adaptive|full>     Forward X-Zgis-Mcp-Mode header\n\
         \t--connection-file <PATH>   Override connection.json path\n\
         \t--self-test                Probe running zGIS MCP server and print JSON summary\n\
         \t-V, --version              Print version\n\
         \t-h, --help                 Print this help message",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() -> ExitCode {
    let opts = match CliOptions::parse_from(std::env::args()) {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("zgis-mcp: {err}");
            return ExitCode::from(2);
        }
    };

    if opts.show_help {
        print_help();
        return ExitCode::SUCCESS;
    }

    if opts.show_version {
        println!("zgis-mcp {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    let config = match BridgeConfig::from_cli(&opts) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("zgis-mcp: {err}");
            return ExitCode::from(1);
        }
    };

    let client = BridgeClient::new(config);

    if opts.self_test {
        let report = client.self_test();
        match serde_json::to_string_pretty(&report) {
            Ok(json_str) => println!("{json_str}"),
            Err(err) => eprintln!("zgis-mcp: 无法序列化自检报告：{err}"),
        }
        return if report.ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    if let Err(err) = client.run_stdio(BufReader::new(stdin.lock()), stdout) {
        eprintln!("zgis-mcp: stdio 桥接异常退出：{err}");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}
