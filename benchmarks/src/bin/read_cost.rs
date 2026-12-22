//! One side of a register-read exchange, for counting what a read costs.
//!
//! The measured side runs in this process on a single-threaded runtime. The
//! other side runs in a child process with plain blocking sockets, so a tool
//! that counts this process does not count the peer. `scripts/read-cost.py`
//! runs it under Valgrind.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};

use clap::{Parser, ValueEnum};
use rusty_modbus_benchmarks::helpers::{make_store, make_tcp_client, make_tcp_server_with_store};
use rusty_modbus_types::UnitId;

const REQUEST_LEN: usize = 12;
const RESPONSE_HEADER_LEN: usize = 9;

#[derive(Parser)]
#[command(name = "read-cost", about = "Run one side of a register-read exchange")]
struct Args {
    /// Side to run in this process.
    side: Side,

    /// Holding registers per read.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=125))]
    registers: u16,

    /// Reads to complete before exiting.
    #[arg(long)]
    requests: u32,

    /// Address that `peer-client` connects to.
    #[arg(long, hide = true)]
    addr: Option<SocketAddr>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Side {
    /// Measure `ModbusClient`.
    Client,
    /// Measure `ModbusServer` with the in-memory store.
    Server,
    /// Answer the measured client.
    #[value(hide = true)]
    PeerServer,
    /// Drive the measured server.
    #[value(hide = true)]
    PeerClient,
}

fn main() {
    let args = Args::parse();
    match args.side {
        Side::Client => measure(run_client(&args)),
        Side::Server => measure(run_server(&args)),
        Side::PeerServer => peer_server(&args),
        Side::PeerClient => peer_client(&args),
    }
}

fn measure(work: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work);
}

async fn run_client(args: &Args) {
    let mut peer = spawn_peer("peer-server", args, None);
    let mut line = String::new();
    BufReader::new(peer.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let client = make_tcp_client(line.trim().parse().unwrap()).await;
    for _ in 0..args.requests {
        let values = client
            .read_holding_registers(UnitId(1), 0, args.registers)
            .await
            .unwrap();
        assert_eq!(values.last(), Some(&0x1234));
    }
    drop(client);
    wait_for(peer);
}

async fn run_server(args: &Args) {
    let store = make_store();
    store
        .set_holding_register(args.registers - 1, 0x1234)
        .unwrap();
    let (server, addr) = make_tcp_server_with_store(store).await;
    let peer = spawn_peer("peer-client", args, Some(addr));
    tokio::task::spawn_blocking(move || wait_for(peer))
        .await
        .unwrap();
    server.stop().await;
}

fn spawn_peer(side: &str, args: &Args, addr: Option<SocketAddr>) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .arg(side)
        .args(["--registers", &args.registers.to_string()])
        .args(["--requests", &args.requests.to_string()])
        .stdout(Stdio::piped());
    if let Some(addr) = addr {
        command.args(["--addr", &addr.to_string()]);
    }
    command.spawn().unwrap()
}

fn wait_for(mut peer: Child) {
    assert!(peer.wait().unwrap().success(), "peer failed");
}

fn peer_server(args: &Args) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{}", listener.local_addr().unwrap());
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_nodelay(true).unwrap();
    let mut request = [0u8; REQUEST_LEN];
    let mut response = response_frame(args.registers);
    for _ in 0..args.requests {
        stream.read_exact(&mut request).unwrap();
        response[..2].copy_from_slice(&request[..2]);
        stream.write_all(&response).unwrap();
    }
}

fn peer_client(args: &Args) {
    let mut stream = TcpStream::connect(args.addr.expect("--addr")).unwrap();
    stream.set_nodelay(true).unwrap();
    let mut expected = response_frame(args.registers);
    let mut response = vec![0u8; expected.len()];
    for id in 0..args.requests {
        let id = (id as u16).to_be_bytes();
        let quantity = args.registers.to_be_bytes();
        let request = [
            id[0],
            id[1],
            0,
            0,
            0,
            6,
            1,
            0x03,
            0,
            0,
            quantity[0],
            quantity[1],
        ];
        stream.write_all(&request).unwrap();
        stream.read_exact(&mut response).unwrap();
        expected[..2].copy_from_slice(&id);
        let data_end = expected.len() - 2;
        assert_eq!(
            response[..RESPONSE_HEADER_LEN],
            expected[..RESPONSE_HEADER_LEN]
        );
        assert_eq!(response[data_end..], expected[data_end..]);
    }
}

/// A read response with transaction 0 whose last register is `0x1234`.
fn response_frame(registers: u16) -> Vec<u8> {
    let data_len = u8::try_from(registers * 2).unwrap();
    let mut frame = vec![0, 0, 0, 0, 0, data_len + 3, 1, 0x03, data_len];
    frame.resize(RESPONSE_HEADER_LEN + usize::from(data_len), 0);
    let last = frame.len() - 2;
    frame[last..].copy_from_slice(&[0x12, 0x34]);
    frame
}
