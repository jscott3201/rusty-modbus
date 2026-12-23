//! Serial ports, with the `serial` feature.

use tokio_serial::{SerialPortBuilder, SerialPortBuilderExt};

pub use tokio_serial::SerialStream;

use crate::config::{Parity, ResolvedRtuConfig, RtuConfig, StopBits};
use crate::error::RtuError;

/// Opens serial ports for Modbus RTU.
pub struct SerialTransport;

impl SerialTransport {
    /// Opens a serial port with the baud rate and the character format of `config`.
    ///
    /// `ModbusClient::from_serial_port` of `rusty-modbus-client` takes the port, and the same
    /// `config` for its times.
    ///
    /// After a fault, wait at least as long as the slowest device takes to answer before
    /// you open the port again. A new client knows nothing of the request that failed, and its
    /// first request can take that answer for its own.
    ///
    /// # Errors
    ///
    /// Returns [`RtuError::SerialPort`] if the port cannot be opened or does not take
    /// the configuration.
    pub fn open(path: &str, config: &RtuConfig) -> Result<SerialStream, RtuError> {
        port_builder(path, &config.resolve())
            .open_native_async()
            .map_err(|error| RtuError::SerialPort(error.to_string()))
    }
}

fn port_builder(path: &str, config: &ResolvedRtuConfig) -> SerialPortBuilder {
    tokio_serial::new(path, config.baud_rate())
        .data_bits(tokio_serial::DataBits::Eight)
        .parity(match config.parity() {
            Parity::None => tokio_serial::Parity::None,
            Parity::Even => tokio_serial::Parity::Even,
            Parity::Odd => tokio_serial::Parity::Odd,
        })
        .stop_bits(match config.stop_bits() {
            StopBits::One => tokio_serial::StopBits::One,
            StopBits::Two => tokio_serial::StopBits::Two,
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::RtuSerialFormat;

    #[test]
    fn the_port_gets_the_configured_rate_and_format() {
        use tokio_serial::{Parity, StopBits};

        for (format, parity, stop_bits) in [
            (RtuSerialFormat::EightEvenOne, Parity::Even, StopBits::One),
            (RtuSerialFormat::EightOddOne, Parity::Odd, StopBits::One),
            (RtuSerialFormat::EightNoneTwo, Parity::None, StopBits::Two),
            (RtuSerialFormat::EightNoneOne, Parity::None, StopBits::One),
        ] {
            let config = RtuConfig::new(57_600, format, Duration::from_millis(400)).unwrap();
            assert_eq!(
                port_builder("port", &config.resolve()),
                tokio_serial::new("port", 57_600)
                    .data_bits(tokio_serial::DataBits::Eight)
                    .parity(parity)
                    .stop_bits(stop_bits)
            );
        }
    }
}
