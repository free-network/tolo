//! tolo: file sharing over libp2p-rtc. See DESIGN.md.

mod invite;
mod node;
mod proto;
mod recv;
mod send;

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "Send files and directories peer to peer over libp2p-rtc")]
struct Cli {
    /// The rtc-node to use
    #[arg(long, global = true, default_value = "ws://127.0.0.1:7700")]
    node: String,
    /// A token for rtc-node, for one that isn't on this machine
    #[arg(long, global = true)]
    token: Option<String>,
    /// Use a Tor-only identity: the peer never learns our IP
    #[arg(long, global = true)]
    onion: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Share files and directories; prints the invite and its link
    Send {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Receivers that may download
        #[arg(long, default_value_t = 1)]
        downloads: usize,
        /// How long the invite is valid, e.g. 30m, 24h, 7d
        #[arg(long, default_value = "24h", value_parser = humantime::parse_duration)]
        expires: Duration,
        /// Put our node's addresses in the invite: a faster first connection, ~600 characters
        #[arg(long)]
        long: bool,
    },
    /// Download an invite
    Recv {
        /// The invite code or link
        invite: String,
        /// Where to put the files
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
        /// Overwrite files that exist and differ
        #[arg(long)]
        force: bool,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let token = cli.token.as_deref();
    let result = match cli.command {
        Command::Send { paths, downloads, expires, long } => {
            send::run(&cli.node, token, cli.onion, send::Options { paths, downloads, expires, long }).await
        }
        Command::Recv { invite, out, force } => recv::run(&cli.node, token, cli.onion, recv::Options { invite, out, force }).await,
    };
    if let Err(e) = result {
        eprintln!("tolo: {e:#}");
        std::process::exit(1);
    }
}
