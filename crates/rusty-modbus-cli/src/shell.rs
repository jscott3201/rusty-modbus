//! Interactive Modbus shell — REPL with persistent connection.

use std::net::SocketAddr;
use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient};
use rusty_modbus_types::UnitId;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::discover::{self, DiscoverConfig};
use crate::output::{self, OutputFormat};
use crate::shell_parser::{self, ShellCommand};

const DISCOVERY_CONCURRENCY: usize = 64;

/// Shell session configuration (from CLI args).
pub struct ShellConfig {
    /// Target address.
    pub addr: SocketAddr,
    /// Initial unit ID.
    pub unit_id: u8,
    /// Request timeout in seconds.
    pub timeout: u64,
    /// Output format.
    pub format: OutputFormat,
}

/// Run the interactive shell.
///
/// # Errors
///
/// Returns an error if the initial connection fails or readline encounters
/// an unrecoverable error.
pub async fn run(config: ShellConfig) -> Result<(), Box<dyn std::error::Error>> {
    let mut unit_id = UnitId(config.unit_id);

    println!("Connecting to {}...", config.addr);
    let mut client = connect(&config, unit_id).await?;
    println!("Connected. Type 'help' for commands, 'exit' to quit.\n");

    let mut rl = DefaultEditor::new()?;
    let history_path = std::env::var("HOME")
        .ok()
        .map(|h| std::path::PathBuf::from(h).join(".modbus_history"));
    if let Some(ref path) = history_path {
        let _ = rl.load_history(path);
    }

    loop {
        let prompt = format!("modbus[{}]> ", unit_id.0);
        let line = match rl.readline(&prompt) {
            Ok(line) => line,
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(e) => {
                eprintln!("Error: {e}");
                break;
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let _ = rl.add_history_entry(trimmed);

        let cmd = match shell_parser::parse_command(trimmed) {
            Ok(cmd) => cmd,
            Err(e) => {
                eprintln!("{e}");
                continue;
            }
        };

        match cmd {
            ShellCommand::Exit => break,
            ShellCommand::Empty => continue,
            ShellCommand::Help => print_help(),
            ShellCommand::Status => {
                println!("Host:      {}", config.addr);
                println!("Unit ID:   {}", unit_id.0);
                println!("Connected: {}", client.is_connected());
            }
            ShellCommand::SetUnitId(id) => {
                unit_id = UnitId(id);
                println!("Unit ID set to {id}");
            }
            ShellCommand::DiscoverUnits { unit_id_range } => {
                let discover_config = DiscoverConfig {
                    range: None,
                    host: Some(config.addr.ip().to_string()),
                    port: config.addr.port(),
                    unit_id_range,
                    timeout: config.timeout,
                    concurrency: DISCOVERY_CONCURRENCY,
                    format: config.format,
                };
                if let Err(e) = discover::run(discover_config).await {
                    eprintln!("Error: {e}");
                }
            }
            _ => match execute_command(&client, unit_id, &cmd, config.format).await {
                Ok(()) => {}
                Err(error) if connection_lost(&error, client.is_connected()) => {
                    let repeat = may_repeat(&cmd, &error);
                    if !repeat {
                        eprintln!("Error: {error}");
                        // `RetriesExhausted` means for a write that the device refused every
                        // attempt as busy.
                        if !matches!(error, ClientError::RetriesExhausted { .. }) {
                            eprintln!(
                                "The write may have been carried out. Check before you repeat it."
                            );
                        }
                    }
                    eprintln!("Connection lost. Reconnecting...");
                    match connect(&config, unit_id).await {
                        Ok(new_client) => {
                            client = new_client;
                            println!("Reconnected.");
                            if repeat
                                && let Err(e) =
                                    execute_command(&client, unit_id, &cmd, config.format).await
                            {
                                eprintln!("Error: {e}");
                            }
                        }
                        Err(e) => eprintln!("Reconnect failed: {e}"),
                    }
                }
                Err(e) => eprintln!("Error: {e}"),
            },
        }
    }

    if let Some(ref path) = history_path {
        let _ = rl.save_history(path);
    }
    println!("Goodbye.");
    Ok(())
}

/// Whether the shell has to reconnect.
///
/// An error that has nothing to do with the connection is only shown.
fn connection_lost(error: &ClientError, connected: bool) -> bool {
    let is_about_connection = matches!(
        error,
        ClientError::Closed { .. }
            | ClientError::NotConnected
            | ClientError::RetriesExhausted { .. }
            | ClientError::SendFailed(_)
            | ClientError::Timeout
    );
    is_about_connection && !connected
}

/// Whether the shell runs the command again after it has reconnected.
///
/// If sending had begun, the device may have carried out a write, so only the user can
/// repeat it.
fn may_repeat(command: &ShellCommand, error: &ClientError) -> bool {
    !error.sending_began()
        || matches!(
            command,
            ShellCommand::ReadCoils { .. }
                | ShellCommand::ReadDiscreteInputs { .. }
                | ShellCommand::ReadHoldingRegisters { .. }
                | ShellCommand::ReadInputRegisters { .. }
        )
}

async fn connect(
    config: &ShellConfig,
    unit_id: UnitId,
) -> Result<ModbusClient, Box<dyn std::error::Error>> {
    let client_config = ClientConfig {
        unit_id,
        timeout: Duration::from_secs(config.timeout),
        ..ClientConfig::default()
    };
    Ok(ModbusClient::connect(config.addr, client_config).await?)
}

async fn execute_command(
    client: &ModbusClient,
    unit_id: UnitId,
    cmd: &ShellCommand,
    fmt: OutputFormat,
) -> Result<(), ClientError> {
    match cmd {
        ShellCommand::ReadCoils { address, quantity } => {
            let coils = client.read_coils(unit_id, *address, *quantity).await?;
            output::print_coils(*address, &coils, "Coil", fmt);
        }
        ShellCommand::ReadDiscreteInputs { address, quantity } => {
            let inputs = client
                .read_discrete_inputs(unit_id, *address, *quantity)
                .await?;
            output::print_coils(*address, &inputs, "Discrete", fmt);
        }
        ShellCommand::ReadHoldingRegisters { address, quantity } => {
            let regs = client
                .read_holding_registers(unit_id, *address, *quantity)
                .await?;
            output::print_registers(*address, &regs, fmt);
        }
        ShellCommand::ReadInputRegisters { address, quantity } => {
            let regs = client
                .read_input_registers(unit_id, *address, *quantity)
                .await?;
            output::print_registers(*address, &regs, fmt);
        }
        ShellCommand::WriteCoil { address, value } => {
            client.write_single_coil(unit_id, *address, *value).await?;
            output::print_write_ok(fmt);
        }
        ShellCommand::WriteCoils { address, values } => {
            client
                .write_multiple_coils(unit_id, *address, values)
                .await?;
            output::print_write_ok(fmt);
        }
        ShellCommand::WriteRegister { address, value } => {
            client
                .write_single_register(unit_id, *address, *value)
                .await?;
            output::print_write_ok(fmt);
        }
        ShellCommand::WriteRegisters { address, values } => {
            client
                .write_multiple_registers(unit_id, *address, values)
                .await?;
            output::print_write_ok(fmt);
        }
        ShellCommand::Help
        | ShellCommand::Status
        | ShellCommand::Exit
        | ShellCommand::Empty
        | ShellCommand::DiscoverUnits { .. }
        | ShellCommand::SetUnitId(_) => {
            // Handled in run() directly.
        }
    }
    Ok(())
}

fn print_help() {
    println!("Commands:");
    for line in shell_parser::HELP_LINES {
        println!("  {line}");
    }
}

#[cfg(test)]
mod tests {
    use rusty_modbus::codec::response::ExceptionResponse;
    use rusty_modbus_client::CloseReason;
    use rusty_modbus_types::{ExceptionCode, FunctionCode};

    use super::*;

    #[test]
    fn a_write_is_repeated_only_if_the_device_cannot_have_done_it() {
        let (address, quantity) = (0, 1);
        let reads = [
            ShellCommand::ReadCoils { address, quantity },
            ShellCommand::ReadDiscreteInputs { address, quantity },
            ShellCommand::ReadHoldingRegisters { address, quantity },
            ShellCommand::ReadInputRegisters { address, quantity },
        ];
        let writes = [
            ShellCommand::WriteCoil {
                address,
                value: true,
            },
            ShellCommand::WriteCoils {
                address,
                values: vec![true],
            },
            ShellCommand::WriteRegister { address, value: 1 },
            ShellCommand::WriteRegisters {
                address,
                values: vec![1],
            },
        ];
        let closed = |sending_began| ClientError::Closed {
            reason: CloseReason::Ended,
            sending_began,
        };
        let retried = ClientError::RetriesExhausted {
            attempts: 2,
            last_error: Box::new(ClientError::Timeout),
        };
        let failed = ClientError::SendFailed(std::io::ErrorKind::BrokenPipe.into());
        for (error, was_sent) in [
            (closed(true), true),
            (retried, true),
            (failed, true),
            (ClientError::Timeout, true),
            (closed(false), false),
            (ClientError::NotConnected, false),
        ] {
            assert!(connection_lost(&error, false), "{error:?}");
            assert!(!connection_lost(&error, true), "{error:?}");
            for read in &reads {
                assert!(may_repeat(read, &error), "{read:?} after {error:?}");
            }
            for write in &writes {
                assert_eq!(
                    may_repeat(write, &error),
                    !was_sent,
                    "{write:?} after {error:?}"
                );
            }
        }
    }

    #[test]
    fn an_exception_is_an_answer_even_if_the_connection_ends_after_it() {
        let exception = ClientError::Exception(ExceptionResponse {
            function_code: FunctionCode::from_exception_raw(0x03),
            exception_code: ExceptionCode::IllegalDataAddress,
        });
        assert!(!connection_lost(&exception, false));
    }
}
