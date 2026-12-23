//! End-to-end tests for the CLI — exercises commands against a simulator.
//!
//! These tests call the command handlers directly rather than spawning a process,
//! which is faster and avoids binary path issues in CI.

use std::net::SocketAddr;
use std::process::Stdio;
use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_sim::{ModbusSimulator, SimConfig, generic_io};
use rusty_modbus_types::UnitId;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::time;

async fn start_sim() -> (ModbusSimulator, std::net::SocketAddr) {
    let mut sim = ModbusSimulator::from_config(SimConfig::device(generic_io(UnitId(1)))).unwrap();
    let addr = sim.start().await.unwrap();
    (sim, addr)
}

fn config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    }
}

#[tokio::test]
async fn read_holding_registers_human() {
    let (mut sim, addr) = start_sim().await;
    let unit = sim.unit(UnitId(1)).unwrap();
    unit.set_holding_register(0, 100).unwrap();
    unit.set_holding_register(1, 200).unwrap();

    let client = ModbusClient::connect(addr, config()).await.unwrap();
    let regs = client
        .read_holding_registers(UnitId(1), 0, 2)
        .await
        .unwrap();
    assert_eq!(regs, vec![100, 200]);

    sim.stop().await;
}

#[tokio::test]
async fn write_single_register_via_client() {
    let (mut sim, addr) = start_sim().await;

    let client = ModbusClient::connect(addr, config()).await.unwrap();
    client
        .write_single_register(UnitId(1), 0, 42)
        .await
        .unwrap();

    let regs = client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap();
    assert_eq!(regs, vec![42]);

    sim.stop().await;
}

#[tokio::test]
async fn write_multiple_registers_via_client() {
    let (mut sim, addr) = start_sim().await;

    let client = ModbusClient::connect(addr, config()).await.unwrap();
    client
        .write_multiple_registers(UnitId(1), 0, &[10, 20, 30])
        .await
        .unwrap();

    let regs = client
        .read_holding_registers(UnitId(1), 0, 3)
        .await
        .unwrap();
    assert_eq!(regs, vec![10, 20, 30]);

    sim.stop().await;
}

#[tokio::test]
async fn read_coils_via_client() {
    let (mut sim, addr) = start_sim().await;
    let unit = sim.unit(UnitId(1)).unwrap();
    unit.set_coil(0, true).unwrap();
    unit.set_coil(1, false).unwrap();
    unit.set_coil(2, true).unwrap();

    let client = ModbusClient::connect(addr, config()).await.unwrap();
    let coils = client.read_coils(UnitId(1), 0, 3).await.unwrap();
    assert_eq!(coils, vec![true, false, true]);

    sim.stop().await;
}

#[tokio::test]
async fn write_coil_via_client() {
    let (mut sim, addr) = start_sim().await;

    let client = ModbusClient::connect(addr, config()).await.unwrap();
    client.write_single_coil(UnitId(1), 5, true).await.unwrap();

    let coils = client.read_coils(UnitId(1), 5, 1).await.unwrap();
    assert_eq!(coils, vec![true]);

    sim.stop().await;
}

#[tokio::test]
async fn read_input_registers_via_client() {
    let (mut sim, addr) = start_sim().await;
    let unit = sim.unit(UnitId(1)).unwrap();
    unit.set_input_register(0, 999).unwrap();

    let client = ModbusClient::connect(addr, config()).await.unwrap();
    let regs = client.read_input_registers(UnitId(1), 0, 1).await.unwrap();
    assert_eq!(regs, vec![999]);

    sim.stop().await;
}

#[tokio::test]
async fn connection_refused_returns_error() {
    // Connecting to a port with no server should fail.
    let result = ModbusClient::connect(
        "127.0.0.1:1".parse().unwrap(),
        ClientConfig {
            timeout: Duration::from_millis(500),
            ..ClientConfig::default()
        },
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn json_logging_goes_to_stderr_without_polluting_stdout() {
    let (mut sim, addr) = start_sim().await;
    let unit = sim.unit(UnitId(1)).unwrap();
    unit.set_holding_register(0, 100).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_modbus"))
        .args([
            "--host",
            &addr.to_string(),
            "--unit-id",
            "1",
            "--timeout",
            "1",
            "--format",
            "json",
            "--log-filter",
            "rusty_modbus_client=debug,rusty_modbus_tcp=debug",
            "--log-format",
            "json",
            "read",
            "hr",
            "0",
            "1",
        ])
        .output()
        .await
        .unwrap();

    sim.stop().await;

    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout["function"], "read_registers");
    assert_eq!(stdout["values"], serde_json::json!([100]));

    let stderr = String::from_utf8(output.stderr).unwrap();
    let first_log = stderr
        .lines()
        .find(|line| !line.trim().is_empty())
        .expect("expected at least one structured log line");
    let log: Value = serde_json::from_str(first_log).unwrap();
    assert_eq!(log["level"], "DEBUG");
    assert!(
        log["target"]
            .as_str()
            .is_some_and(|target| target.starts_with("rusty_modbus_"))
    );
}

#[tokio::test]
async fn server_command_serves_seeded_memory_store() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_modbus"))
        .args([
            "--unit-id",
            "1",
            "server",
            "--listen",
            "127.0.0.1:0",
            "--holding",
            "0=0xBEEF",
            "--coil",
            "5=on",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stderr = child.stderr.take().unwrap();
    let mut lines = BufReader::new(stderr).lines();
    let startup = match time::timeout(Duration::from_secs(30), lines.next_line()).await {
        Ok(Ok(Some(line))) => line,
        Ok(Ok(None)) => {
            let _ = child.kill().await;
            panic!("server exited before writing startup line");
        }
        Ok(Err(error)) => {
            let _ = child.kill().await;
            panic!("failed to read server startup line: {error}");
        }
        Err(_) => {
            let _ = child.kill().await;
            panic!("timed out waiting for server startup line");
        }
    };
    let addr = parse_server_listen_addr(&startup);

    let client = ModbusClient::connect(addr, config()).await.unwrap();
    let regs = client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap();
    let coils = client.read_coils(UnitId(1), 5, 1).await.unwrap();
    client.shutdown().await;

    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .args(["-TERM", &child.id().unwrap().to_string()])
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let shutdown = time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("server exited before reporting shutdown");
        assert!(
            shutdown.starts_with("Modbus server shutdown drained:"),
            "unexpected shutdown report: {shutdown}"
        );
        assert!(shutdown.contains("active_connections=0, active_requests=0"));
        assert!(child.wait().await.unwrap().success());
    }
    #[cfg(not(unix))]
    {
        child.kill().await.unwrap();
        let _ = child.wait().await;
    }

    assert_eq!(regs, vec![0xBEEF]);
    assert_eq!(coils, vec![true]);
}

/// The first connection takes a read and its retry, and closes without an answer.
#[tokio::test]
async fn shell_reconnects_if_the_connection_closes_after_a_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut request = [0; 12];
        let (mut first, _) = listener.accept().await.unwrap();
        for _ in 0..2 {
            first.read_exact(&mut request).await.unwrap();
        }
        drop(first);

        let (mut second, _) = listener.accept().await.unwrap();
        second.read_exact(&mut request).await.unwrap();
        let [id_high, id_low, ..] = request;
        let answer = [id_high, id_low, 0, 0, 0, 5, 1, 3, 2, 0x12, 0x34];
        second.write_all(&answer).await.unwrap();
        // The shell closes the connection.
        let _ = second.read(&mut request).await;
    });

    let (stdout, stderr) = run_shell(addr, 1, "read holding-registers 0 1\nexit\n").await;
    server.abort();

    assert!(stdout.contains("Reconnected."), "{stdout}\n{stderr}");
    assert!(stdout.contains("4660"), "{stdout}\n{stderr}");
}

/// The first connection takes a write and closes without an answer. The device may have
/// done the write, so the shell must not send it again by itself.
#[tokio::test]
async fn shell_does_not_repeat_a_write_after_a_lost_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut write = [0; 12];
        let (mut first, _) = listener.accept().await.unwrap();
        first.read_exact(&mut write).await.unwrap();
        drop(first);

        let (mut second, _) = listener.accept().await.unwrap();
        let mut rest = Vec::new();
        second.read_to_end(&mut rest).await.unwrap();
        (write, rest)
    });

    let (stdout, stderr) = run_shell(addr, 20, "write register 7 5\nexit\n").await;
    let (write, rest) = time::timeout(Duration::from_secs(30), server)
        .await
        .expect("the shell did not reconnect")
        .unwrap();

    assert_eq!(write[7..], [6, 0, 7, 0, 5]);
    assert_eq!(rest, b"", "{stdout}\n{stderr}");
    assert!(stdout.contains("Reconnected."), "{stdout}\n{stderr}");
    assert!(stderr.contains("may have been carried out"), "{stderr}");
}

/// Runs the shell with a timeout in seconds and these lines as its input. Returns what it
/// wrote to both outputs.
async fn run_shell(addr: SocketAddr, timeout: u8, input: &str) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_modbus"))
        .args(["--host", &addr.to_string(), "--unit-id", "1"])
        .args(["--timeout", &timeout.to_string()])
        .args(["--format", "json", "shell"])
        // The shell keeps its history there.
        .env("HOME", env!("CARGO_TARGET_TMPDIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).await.unwrap();
    drop(stdin);

    let output = time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("the shell did not end")
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr))
}

fn parse_server_listen_addr(line: &str) -> SocketAddr {
    line.strip_prefix("Modbus server listening on ")
        .and_then(|rest| rest.split_once(" (unit ").map(|(addr, _)| addr))
        .expect("unexpected server startup line")
        .parse()
        .unwrap()
}
